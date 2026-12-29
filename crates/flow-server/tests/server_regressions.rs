use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn http_request(port: u16, method: &str, path: &str, body: Option<&str>) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    if let Some(body) = body {
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    } else {
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
        )
    }
    .unwrap();
    let mut buf = String::new();
    stream.read_to_string(&mut buf).unwrap();
    buf
}

fn json_after_headers(raw: &str) -> &str {
    raw.split("\r\n\r\n").nth(1).unwrap_or(raw)
}

fn parse_last_ts(body: &str) -> Option<u64> {
    let marker = "\"last_ts\":";
    let start = body.find(marker)? + marker.len();
    let tail = &body[start..];
    let end = tail
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(tail.len());
    tail[..end].parse().ok()
}

struct KillOnDrop(Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_ready(port: u16) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(25) {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            let status = http_request(port, "GET", "/api/status", None);
            if (status.contains("\"loading\":false") || status.contains("\"loading\": false"))
                && (status.contains("\"source\":\"sample\"")
                    || status.contains("\"source\": \"sample\""))
            {
                return;
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    panic!("server did not become ready in time");
}

#[test]
fn historical_mode_discards_live_ticks_after_toggle() {
    let port = free_port();
    let exe = env!("CARGO_BIN_EXE_flowline");
    let child = Command::new(exe)
        .args([
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--sample",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start flowline serve");
    let _guard = KillOnDrop(child);
    wait_ready(port);

    let mut live_ts = parse_last_ts(json_after_headers(&http_request(
        port,
        "GET",
        "/api/snapshot?symbol=NQ&candles=40",
        None,
    )))
    .unwrap_or(0);
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(8) {
        thread::sleep(Duration::from_millis(400));
        let snap = http_request(port, "GET", "/api/snapshot?symbol=NQ&candles=40", None);
        if let Some(ts) = parse_last_ts(json_after_headers(&snap)) {
            if ts > live_ts {
                live_ts = ts;
                break;
            }
        }
    }
    assert!(live_ts > 0, "live ticks should advance last_ts");

    http_request(
        port,
        "POST",
        "/api/mode",
        Some("{\"mode\":\"historical\",\"symbol\":\"NQ\"}"),
    );
    let hist_ts = parse_last_ts(json_after_headers(&http_request(
        port,
        "GET",
        "/api/snapshot?symbol=NQ&candles=40",
        None,
    )))
    .expect("historical snapshot last_ts");
    assert!(
        hist_ts < live_ts,
        "historical mode should discard live-only ticks (hist {hist_ts}, live peak {live_ts})"
    );

    http_request(
        port,
        "POST",
        "/api/mode",
        Some("{\"mode\":\"live\",\"symbol\":\"NQ\"}"),
    );
    let mut resumed = hist_ts;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(8) {
        thread::sleep(Duration::from_millis(400));
        let snap = http_request(port, "GET", "/api/snapshot?symbol=NQ&candles=40", None);
        if let Some(ts) = parse_last_ts(json_after_headers(&snap)) {
            if ts > resumed {
                resumed = ts;
                break;
            }
        }
    }
    assert!(
        resumed > hist_ts,
        "sample live ticks should resume after switching back from historical"
    );
}

#[test]
fn orderflow_endpoint_returns_book_and_trades() {
    let port = free_port();
    let exe = env!("CARGO_BIN_EXE_flowline");
    let child = Command::new(exe)
        .args([
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--sample",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start flowline serve");
    let _guard = KillOnDrop(child);
    wait_ready(port);

    let raw = http_request(
        port,
        "GET",
        "/api/orderflow?symbol=NQ&depth=5&trades=20",
        None,
    );
    let body = json_after_headers(&raw);
    assert!(
        body.contains("\"root\":\"NQ\"") || body.contains("\"root\": \"NQ\""),
        "orderflow body: {}",
        &body[..body.len().min(500)]
    );
    assert!(body.contains("\"trades\""));
    assert!(body.contains("\"bids\"") || body.contains("\"asks\""));
}
