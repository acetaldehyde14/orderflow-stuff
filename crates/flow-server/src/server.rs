use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use flow_core::engine::{AnalyticsEngine, EngineConfig, Snapshot};
use flow_core::types::MarketEvent;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::sync::{broadcast, Mutex, RwLock};
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

use crate::history::{
    clamp_candles, globex_history_window, lookback_start_ns, Lookback, DEFAULT_VISIBLE_BARS,
    MAX_CANDLES,
};
use crate::ingest::{
    api_key_present, fetch_historical_bundle, load_dbn_files, load_sample, simulated_live_batch,
    LiveFeed,
};

#[derive(Clone)]
struct AppState {
    inner: Arc<RwLock<Runtime>>,
    tx: broadcast::Sender<String>,
    control: Arc<Mutex<()>>,
}

struct Runtime {
    engine: AnalyticsEngine,
    mode: String,
    source: String,
    live_seq: u64,
    es_px: f64,
    nq_px: f64,
    sample_events: Vec<MarketEvent>,
    note: String,
    lookback: Lookback,
    loaded_lookback: Lookback,
    loading: bool,
}

#[derive(Serialize)]
struct Status {
    mode: String,
    source: String,
    databento_configured: bool,
    note: String,
    symbols: Vec<String>,
    last_ts: u64,
    range: String,
    loading: bool,
    candle_limit: usize,
}

#[derive(Deserialize)]
struct SnapshotQuery {
    symbol: Option<String>,
    candles: Option<usize>,
    range: Option<String>,
}

#[derive(Deserialize)]
struct HistoryQuery {
    symbol: Option<String>,
    candles: Option<usize>,
    range: Option<String>,
}

#[derive(Deserialize)]
struct ModeBody {
    mode: String,
    symbol: Option<String>,
}

pub async fn serve(
    addr: SocketAddr,
    dbn: Vec<PathBuf>,
    force_sample: bool,
    lookback: Lookback,
) -> Result<()> {
    let runtime = bootstrap(dbn, force_sample, lookback).await?;
    let (tx, _) = broadcast::channel(64);
    let state = AppState {
        inner: Arc::new(RwLock::new(runtime)),
        tx,
        control: Arc::new(Mutex::new(())),
    };
    spawn_live_loop(state.clone());

    let static_dir = static_dir();
    let index = static_dir.join("index.html");
    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/status", get(status))
        .route("/api/snapshot", get(snapshot))
        .route("/api/history", get(history))
        .route("/api/mode", post(set_mode))
        .route("/api/ws", get(ws_handler))
        .route_service("/", ServeFile::new(index))
        .fallback_service(ServeDir::new(static_dir))
        .layer(CorsLayer::permissive())
        .with_state(state);

    tracing::info!("Flowline listening on http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn bootstrap(dbn: Vec<PathBuf>, force_sample: bool, lookback: Lookback) -> Result<Runtime> {
    let mut engine = AnalyticsEngine::new(EngineConfig::default());
    let (source, note, events) = if !dbn.is_empty() {
        let events = load_dbn_files(&dbn)?;
        (
            "dbn".to_string(),
            format!("Replayed {} local DBN file(s).", dbn.len()),
            events,
        )
    } else if !force_sample && api_key_present() {
        match load_databento_history(lookback).await {
            Ok(events) if !events.is_empty() => (
                "databento".to_string(),
                format!(
                    "Loaded {} of GLBX.MDP3 history from Databento.",
                    lookback.label()
                ),
                events,
            ),
            Ok(_) => {
                let tape = load_sample();
                (
                    "sample".to_string(),
                    "Databento returned no rows; using the built-in sample tape.".to_string(),
                    tape.events,
                )
            }
            Err(err) => {
                tracing::warn!("Databento historical fetch failed, falling back to sample: {err:#}");
                let tape = load_sample();
                (
                    "sample".to_string(),
                    format!("Databento historical fetch failed ({err}); using sample data."),
                    tape.events,
                )
            }
        }
    } else {
        let tape = load_sample();
        (
            "sample".to_string(),
            "Built-in ES/NQ sample tape. Set DATABENTO_API_KEY to use Databento.".to_string(),
            tape.events,
        )
    };
    engine.on_events(&events);
    let es_px = engine
        .snapshot("ES", 1)
        .and_then(|s| s.last_price)
        .unwrap_or(6125.0);
    let nq_px = engine
        .snapshot("NQ", 1)
        .and_then(|s| s.last_price)
        .unwrap_or(22140.0);
    Ok(Runtime {
        engine,
        mode: "historical".into(),
        source,
        live_seq: 1,
        es_px,
        nq_px,
        sample_events: events,
        note,
        lookback,
        loaded_lookback: lookback,
        loading: false,
    })
}

async fn load_databento_history(lookback: Lookback) -> Result<Vec<MarketEvent>> {
    let (start, end) = globex_history_window(OffsetDateTime::now_utc(), lookback);
    fetch_historical_bundle(
        "GLBX.MDP3",
        &["ES".into(), "NQ".into()],
        start,
        end,
    )
    .await
}

fn snapshot_for(rt: &mut Runtime, symbol: &str, candles: usize) -> Option<Snapshot> {
    let mut snap = rt.engine.snapshot(symbol, MAX_CANDLES)?;
    if rt.mode == "historical" {
        let last = snap
            .candles
            .last()
            .map(|c| c.start_ns)
            .unwrap_or(snap.last_ts);
        let start_ns = lookback_start_ns(last, rt.lookback);
        snap.candles.retain(|c| c.start_ns >= start_ns);
        snap.sweeps.retain(|e| e.ts_event >= start_ns);
        snap.absorptions.retain(|e| e.ts_event >= start_ns);
        snap.sweep_absorptions.retain(|e| e.ts_event >= start_ns);
        snap.big_trades.retain(|e| e.ts_event >= start_ns);
        snap.options_flow.retain(|p| p.ts_event >= start_ns);
    }
    if snap.candles.len() > candles {
        snap.candles = snap.candles.split_off(snap.candles.len() - candles);
    }
    Some(snap)
}

fn spawn_live_loop(state: AppState) {
    tokio::spawn(async move {
        let mut databento: Option<LiveFeed> = None;
        loop {
            tokio::time::sleep(Duration::from_millis(350)).await;
            let mode = { state.inner.read().await.mode.clone() };
            if mode != "live" {
                databento = None;
                continue;
            }
            let source = { state.inner.read().await.source.clone() };
            if source == "databento" && api_key_present() {
                if databento.is_none() {
                    match LiveFeed::connect(
                        "GLBX.MDP3",
                        &[
                            "ES.FUT".into(),
                            "NQ.FUT".into(),
                            "ES.OPT".into(),
                            "NQ.OPT".into(),
                        ],
                        &[
                            databento::dbn::Schema::Tbbo,
                            databento::dbn::Schema::Mbp10,
                            databento::dbn::Schema::Definition,
                            databento::dbn::Schema::Statistics,
                        ],
                    )
                    .await
                    {
                        Ok(feed) => databento = Some(feed),
                        Err(err) => {
                            tracing::warn!("live Databento connect failed: {err:#}");
                            let mut rt = state.inner.write().await;
                            rt.source = "sample".into();
                            rt.note = format!("Live Databento unavailable ({err}); simulating ticks.");
                            continue;
                        }
                    }
                }
                if let Some(feed) = databento.as_mut() {
                    match tokio::time::timeout(Duration::from_millis(200), feed.next_event()).await {
                        Ok(Ok(Some(event))) => apply_events(&state, &[event]).await,
                        Ok(Ok(None)) => databento = None,
                        Ok(Err(err)) => {
                            tracing::warn!("live read error: {err:#}");
                            databento = None;
                        }
                        Err(_) => {}
                    }
                }
            } else {
                let batch = {
                    let mut rt = state.inner.write().await;
                    rt.live_seq += 1;
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos() as u64)
                        .unwrap_or(rt.engine.last_ts() + 350_000_000);
                    let batch = simulated_live_batch(rt.live_seq, now, rt.es_px, rt.nq_px);
                    rt.engine.on_events(&batch);
                    refresh_prices(&mut rt);
                    batch
                };
                if !batch.is_empty() {
                    broadcast_snapshot(&state).await;
                }
            }
        }
    });
}

async fn apply_events(state: &AppState, events: &[MarketEvent]) {
    {
        let mut rt = state.inner.write().await;
        rt.engine.on_events(events);
        refresh_prices(&mut rt);
    }
    broadcast_snapshot(state).await;
}

fn refresh_prices(rt: &mut Runtime) {
    if let Some(px) = rt.engine.snapshot("ES", 1).and_then(|s| s.last_price) {
        rt.es_px = px;
    }
    if let Some(px) = rt.engine.snapshot("NQ", 1).and_then(|s| s.last_price) {
        rt.nq_px = px;
    }
}

async fn broadcast_snapshot(state: &AppState) {
    let payload = {
        let mut rt = state.inner.write().await;
        let limit = rt.lookback.candle_limit();
        let snap = snapshot_for(&mut rt, "ES", limit);
        serde_json::json!({
            "type": "snapshot",
            "mode": rt.mode,
            "source": rt.source,
            "note": rt.note,
            "data": snap,
        })
        .to_string()
    };
    let _ = state.tx.send(payload);
}

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({"ok": true}))
}

async fn status(State(state): State<AppState>) -> impl IntoResponse {
    let rt = state.inner.read().await;
    Json(Status {
        mode: rt.mode.clone(),
        source: rt.source.clone(),
        databento_configured: api_key_present(),
        note: rt.note.clone(),
        symbols: rt.engine.roots(),
        last_ts: rt.engine.last_ts(),
        range: rt.lookback.label(),
        loading: rt.loading,
        candle_limit: rt.lookback.candle_limit(),
    })
}

async fn snapshot(State(state): State<AppState>, Query(q): Query<SnapshotQuery>) -> impl IntoResponse {
    let symbol = q.symbol.unwrap_or_else(|| "ES".into());
    if let Some(range) = q.range.as_deref().and_then(Lookback::parse) {
        if let Err(err) = ensure_lookback(&state, range).await {
            tracing::warn!("history range expand failed: {err:#}");
        }
    }
    let mut rt = state.inner.write().await;
    if let Some(range) = q.range.as_deref().and_then(Lookback::parse) {
        rt.lookback = range;
    }
    let candles = clamp_candles(q.candles, rt.lookback);
    match snapshot_for(&mut rt, &symbol, candles) {
        Some(snap) => Json(serde_json::json!({
            "mode": rt.mode,
            "source": rt.source,
            "note": rt.note,
            "range": rt.lookback.label(),
            "loading": rt.loading,
            "visible_bars": DEFAULT_VISIBLE_BARS,
            "schema_version": snap.schema_version,
            "snapshot": snap,
        }))
        .into_response(),
        None => (
            axum::http::StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("unknown symbol {symbol}")})),
        )
            .into_response(),
    }
}

async fn set_mode(State(state): State<AppState>, Json(body): Json<ModeBody>) -> impl IntoResponse {
    let _guard = state.control.lock().await;
    let mode = if body.mode.eq_ignore_ascii_case("live") {
        "live"
    } else {
        "historical"
    };
    {
        let mut rt = state.inner.write().await;
        rt.mode = mode.to_string();
        if mode == "historical" {
            // Rebuild from the loaded tape so historical view is stable.
            let events = rt.sample_events.clone();
            rt.engine = AnalyticsEngine::new(EngineConfig::default());
            rt.engine.on_events(&events);
            refresh_prices(&mut rt);
            rt.note = if rt.source == "sample" {
                "Historical replay of the built-in sample tape.".into()
            } else {
                rt.note.clone()
            };
        } else if rt.source != "databento" || !api_key_present() {
            rt.source = if api_key_present() && rt.source == "databento" {
                "databento".into()
            } else {
                "sample".into()
            };
            rt.note = if api_key_present() {
                "Live mode: Databento stream when the gateway accepts the session, otherwise simulated ticks.".into()
            } else {
                "Live simulated tick stream on the built-in sample. No DATABENTO_API_KEY is set.".into()
            };
        }
    }
    let symbol = body.symbol.unwrap_or_else(|| "ES".into());
    let mut rt = state.inner.write().await;
    let limit = rt.lookback.candle_limit();
    let snap = snapshot_for(&mut rt, &symbol, limit);
    Json(serde_json::json!({
        "mode": rt.mode,
        "source": rt.source,
        "note": rt.note,
        "range": rt.lookback.label(),
        "snapshot": snap,
    }))
}

async fn history(State(state): State<AppState>, Query(q): Query<HistoryQuery>) -> impl IntoResponse {
    let lookback = q
        .range
        .as_deref()
        .and_then(Lookback::parse)
        .unwrap_or(Lookback::default_serve());
    if let Err(err) = ensure_lookback(&state, lookback).await {
        return (
            axum::http::StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"error": format!("history load failed: {err:#}")})),
        )
            .into_response();
    }
    let symbol = q.symbol.unwrap_or_else(|| "ES".into());
    let mut rt = state.inner.write().await;
    rt.lookback = lookback;
    let candles = clamp_candles(q.candles, rt.lookback);
    match snapshot_for(&mut rt, &symbol, candles) {
        Some(snap) => Json(serde_json::json!({
            "mode": rt.mode,
            "source": rt.source,
            "note": rt.note,
            "range": rt.lookback.label(),
            "loading": rt.loading,
            "visible_bars": DEFAULT_VISIBLE_BARS,
            "schema_version": snap.schema_version,
            "snapshot": snap,
        }))
        .into_response(),
        None => (
            axum::http::StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("unknown symbol {symbol}")})),
        )
            .into_response(),
    }
}

async fn ensure_lookback(state: &AppState, lookback: Lookback) -> Result<()> {
    let lookback = lookback.clamp();
    let (source, loaded) = {
        let rt = state.inner.read().await;
        (rt.source.clone(), rt.loaded_lookback)
    };
    if source != "databento" || lookback.hours <= loaded.hours {
        let mut rt = state.inner.write().await;
        rt.lookback = lookback;
        return Ok(());
    }
    {
        let mut rt = state.inner.write().await;
        rt.loading = true;
        rt.note = format!("Loading {} of GLBX.MDP3 history from Databento…", lookback.label());
    }
    let fetched = load_databento_history(lookback).await;
    let mut rt = state.inner.write().await;
    rt.loading = false;
    match fetched {
        Ok(events) if !events.is_empty() => {
            rt.engine = AnalyticsEngine::new(EngineConfig::default());
            rt.engine.on_events(&events);
            rt.sample_events = events;
            rt.loaded_lookback = lookback;
            rt.lookback = lookback;
            rt.note = format!("Loaded {} of GLBX.MDP3 history from Databento.", lookback.label());
            refresh_prices(&mut rt);
            Ok(())
        }
        Ok(_) => {
            rt.note = "Databento returned no rows for the requested range.".into();
            Ok(())
        }
        Err(err) => {
            rt.note = format!("Databento history fetch failed ({err}).");
            Err(err)
        }
    }
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| client_ws(socket, state))
}

async fn client_ws(socket: WebSocket, state: AppState) {
    let (mut sink, mut stream) = socket.split();
    let mut rx = state.tx.subscribe();
    if let Ok(text) = current_payload(&state, "ES").await {
        let _ = sink.send(Message::Text(text.into())).await;
    }
    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Ok(text) => {
                        if sink.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                            if let Some(symbol) = v.get("symbol").and_then(|s| s.as_str()) {
                                if let Ok(payload) = current_payload(&state, symbol).await {
                                    let _ = sink.send(Message::Text(payload.into())).await;
                                }
                            }
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

async fn current_payload(state: &AppState, symbol: &str) -> Result<String> {
    let mut rt = state.inner.write().await;
    let limit = rt.lookback.candle_limit();
    let snap = snapshot_for(&mut rt, symbol, limit);
    Ok(serde_json::json!({
        "type": "snapshot",
        "mode": rt.mode,
        "source": rt.source,
        "note": rt.note,
        "data": snap,
    })
    .to_string())
}

pub async fn run_historical(
    symbol: String,
    dbn: Vec<PathBuf>,
    dataset: String,
    start: Option<String>,
    end: Option<String>,
    sample: bool,
    lookback: Lookback,
) -> Result<()> {
    let mut engine = AnalyticsEngine::new(EngineConfig::default());
    let events = if !dbn.is_empty() {
        load_dbn_files(&dbn)?
    } else if !sample && api_key_present() {
        let end_raw = parse_time(end.as_deref())?.unwrap_or_else(OffsetDateTime::now_utc);
        let end_ts = if end.is_some() {
            end_raw
        } else {
            crate::history::snap_globex_end(end_raw)
        };
        let start_ts = parse_time(start.as_deref())?
            .unwrap_or(end_ts - time::Duration::hours(i64::from(lookback.clamp().hours)));
        fetch_historical_bundle(&dataset, &[symbol.clone(), "NQ".into()], start_ts, end_ts).await?
    } else {
        load_sample().events
    };
    engine.on_events(&events);
    let snap = engine
        .snapshot(&symbol, lookback.candle_limit())
        .with_context(|| format!("no analytics for {symbol}"))?;
    println!("{}", serde_json::to_string_pretty(&summary(&snap))?);
    Ok(())
}

pub async fn run_live(symbol: String, dataset: String, sample: bool, limit: usize) -> Result<()> {
    let mut engine = AnalyticsEngine::new(EngineConfig::default());
    let tape = load_sample();
    engine.on_events(&tape.events);
    if !sample && api_key_present() {
        let mut feed = LiveFeed::connect(
            &dataset,
            &[format!("{symbol}.FUT")],
            &[databento::dbn::Schema::Tbbo],
        )
        .await?;
        for _ in 0..limit {
            if let Some(event) = feed.next_event().await? {
                engine.on_event(&event);
            }
        }
    } else {
        let mut es = engine.snapshot("ES", 1).and_then(|s| s.last_price).unwrap_or(6125.0);
        let mut nq = engine.snapshot("NQ", 1).and_then(|s| s.last_price).unwrap_or(22140.0);
        for seq in 1..=limit as u64 {
            let now = tape.end_ns + seq * 400_000_000;
            let batch = simulated_live_batch(seq, now, es, nq);
            engine.on_events(&batch);
            if let Some(px) = engine.snapshot("ES", 1).and_then(|s| s.last_price) {
                es = px;
            }
            if let Some(px) = engine.snapshot("NQ", 1).and_then(|s| s.last_price) {
                nq = px;
            }
        }
    }
    let snap = engine.snapshot(&symbol, 20).context("snapshot")?;
    println!("{}", serde_json::to_string_pretty(&summary(&snap))?);
    Ok(())
}

fn summary(snap: &Snapshot) -> serde_json::Value {
    serde_json::json!({
        "symbol": snap.symbol,
        "last_price": snap.last_price,
        "cvd": snap.cvd,
        "candles": snap.candles.len(),
        "poc": snap.volume_profile.poc,
        "vah": snap.volume_profile.vah,
        "val": snap.volume_profile.val,
        "sweeps": snap.sweeps.len(),
        "absorptions": snap.absorptions.len(),
        "sweep_absorptions": snap.sweep_absorptions.len(),
        "big_trades": snap.big_trades.len(),
        "options_flow": snap.options_flow.len(),
        "gex_strikes": snap.gex.strikes.len(),
        "gex_levels": snap.gex.levels.len(),
        "zero_gamma": snap.gex.zero_gamma,
        "call_wall": snap.gex.call_wall,
        "put_wall": snap.gex.put_wall,
    })
}

fn parse_time(value: Option<&str>) -> Result<Option<OffsetDateTime>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let parsed = OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .with_context(|| format!("expected RFC3339 timestamp, got {value}"))?;
    Ok(Some(parsed))
}

fn static_dir() -> PathBuf {
    let candidates = [
        PathBuf::from("public"),
        PathBuf::from("crates/flow-server/static"),
        PathBuf::from("static"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("static"),
    ];
    candidates
        .into_iter()
        .find(|p| p.join("index.html").exists())
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("static"))
}
