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

fn http_get(port: u16, path: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut buf = String::new();
    stream.read_to_string(&mut buf).unwrap();
    buf
}

struct KillOnDrop(Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn serve_binds_before_slow_history_finishes() {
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
        .env("FLOWLINE_SIMULATE_FETCH_MS", "2500")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start flowline serve");
    let _guard = KillOnDrop(child);

    let started = Instant::now();
    let mut health = String::new();
    while started.elapsed() < Duration::from_secs(2) {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
            let _ = write!(
                stream,
                "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            );
            let mut buf = String::new();
            if stream.read_to_string(&mut buf).is_ok() && buf.contains("\"ok\":true") {
                health = buf;
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        health.contains("\"ok\":true"),
        "health should respond before the simulated fetch delay"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "startup should bind in under 2s even with a 2.5s simulated fetch"
    );

    let status = http_get(port, "/api/status");
    assert!(status.contains("\"loading\":true") || status.contains("\"loading\": true"));
}

#[test]
fn history_refresh_and_cache_endpoints_exist() {
    let port = free_port();
    let exe = env!("CARGO_BIN_EXE_flowline");
    let cache_dir = std::env::temp_dir().join(format!("flowline-serve-cache-{}", port));
    let _ = std::fs::remove_dir_all(&cache_dir);
    let child = Command::new(exe)
        .args([
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--sample",
            "--cache-dir",
            cache_dir.to_str().unwrap(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start flowline serve");
    let _guard = KillOnDrop(child);

    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(20) {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            let status = http_get(port, "/api/status");
            if (status.contains("\"loading\":false") || status.contains("\"loading\": false"))
                && (status.contains("\"source\":\"sample\"") || status.contains("\"source\": \"sample\""))
            {
                break;
            }
        }
        thread::sleep(Duration::from_millis(100));
    }

    let cache = http_get(port, "/api/cache");
    assert!(cache.contains("\"enabled\":true") || cache.contains("\"enabled\": true"));
    let history = http_get(port, "/api/history?symbol=ES&range=1d&refresh=true");
    assert!(history.contains("\"snapshot\""));
    let bypass = http_get(port, "/api/history?symbol=ES&range=1d&cache=false");
    assert!(bypass.contains("\"snapshot\""));

    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect gzip");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    write!(
        stream,
        "GET /api/snapshot?symbol=ES&candles=400&range=1d HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http headers");
    let headers = String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
    assert!(
        headers.contains("content-encoding: gzip") || headers.contains("content-encoding: br"),
        "snapshot responses should be compressed, headers were: {headers}"
    );
}

#[test]
fn serve_defaults_to_nq_live_and_custom_range_bar_secs() {
    let port = free_port();
    let exe = env!("CARGO_BIN_EXE_flowline");
    let cache_dir = std::env::temp_dir().join(format!("flowline-nq-live-{}", port));
    let _ = std::fs::remove_dir_all(&cache_dir);
    let child = Command::new(exe)
        .args([
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--sample",
            "--cache-dir",
            cache_dir.to_str().unwrap(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start flowline serve");
    let _guard = KillOnDrop(child);

    let started = Instant::now();
    let mut status = String::new();
    while started.elapsed() < Duration::from_secs(20) {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            status = http_get(port, "/api/status");
            if (status.contains("\"loading\":false") || status.contains("\"loading\": false"))
                && (status.contains("\"source\":\"sample\"") || status.contains("\"source\": \"sample\""))
            {
                break;
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        status.contains("\"mode\":\"live\"") || status.contains("\"mode\": \"live\""),
        "serve should default to live mode, status was: {status}"
    );

    let snap = http_get(port, "/api/snapshot?candles=80&range=1d");
    assert!(
        snap.contains("\"root\":\"NQ\"") || snap.contains("\"root\": \"NQ\""),
        "default snapshot symbol should be NQ, body started: {}",
        &snap[..snap.len().min(400)]
    );
    assert!(
        snap.contains("\"mode\":\"live\"") || snap.contains("\"mode\": \"live\""),
        "snapshot envelope should report live mode"
    );

    let custom = http_get(port, "/api/snapshot?symbol=NQ&candles=400&range=12h&bar_secs=60");
    assert!(custom.contains("\"snapshot\""));
    assert!(
        custom.contains("\"range\":\"12h\"") || custom.contains("\"range\": \"12h\""),
        "custom 12h lookback should round-trip, body started: {}",
        &custom[..custom.len().min(400)]
    );
    assert!(
        custom.contains("\"bar_secs\":60") || custom.contains("\"bar_secs\": 60"),
        "aggregated 1m bars should report bar_secs=60"
    );

    let hours = http_get(port, "/api/history?symbol=NQ&lookback_hours=36&bar_secs=120");
    assert!(hours.contains("\"snapshot\""));
    assert!(
        hours.contains("\"range\":\"36h\"") || hours.contains("\"range\": \"36h\""),
        "lookback_hours=36 should label 36h"
    );
}
