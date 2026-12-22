use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use flow_core::candles::{aggregate_candles, clamp_bar_secs, parse_bar_secs, DEFAULT_BAR_SECS};
use flow_core::engine::{AnalyticsEngine, EngineConfig, Snapshot};
use flow_core::types::MarketEvent;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::sync::{broadcast, Mutex, RwLock};
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

use crate::cache::{CacheConfig, DiskCache};
use crate::history::{
    candle_limit_for, clamp_candles, globex_history_window, lookback_start_ns, resolve_lookback,
    Lookback, DEFAULT_VISIBLE_BARS, MAX_CANDLES,
};
use crate::live_delta::{
    init_cursor, maybe_live_delta, snapshot_message, EnvelopeMeta, LiveCursor,
};
use crate::live_merge::{merge_live_buffer, TradeDeduper};
use crate::ingest::{
    api_key_present, fetch_historical_bundle, history_chunk_count, is_mbp10_unauthorized,
    live_depth_from_env, live_depth_schema, live_reconnect_backoff, live_schemas, load_dbn_files,
    load_sample, simulated_live_batch, stream_historical_bundle, LiveFeed,
};
use crate::loader::{LoadCoordinator, LoadProgress, RangeLru};

const RANGE_LRU_CAP: usize = 2;
const LIVE_LRU_CAP: usize = 1;
const DEFAULT_SYMBOL: &str = "NQ";

#[derive(Clone)]
pub struct ServeOptions {
    pub dbn: Vec<PathBuf>,
    pub force_sample: bool,
    pub lookback: Lookback,
    pub cache: CacheConfig,
}

#[derive(Clone)]
struct AppState {
    inner: Arc<RwLock<Runtime>>,
    tx: broadcast::Sender<String>,
    control: Arc<Mutex<()>>,
    loads: Arc<LoadCoordinator>,
}

#[derive(Clone)]
struct LoadedRange {
    engine: Arc<AnalyticsEngine>,
    source: String,
    note: String,
    cache_hit: bool,
    bar_secs: u32,
}

struct Runtime {
    ranges: RangeLru<LoadedRange>,
    engine: Arc<AnalyticsEngine>,
    live_engine: Arc<AnalyticsEngine>,
    live_buffer: Vec<MarketEvent>,
    backfilling: bool,
    history_end_ns: u64,
    trade_deduper: TradeDeduper,
    mode: String,
    source: String,
    live_seq: u64,
    live_cursors: HashMap<String, LiveCursor>,
    live_feed: String,
    live_error: Option<String>,
    last_live_recv: Option<Instant>,
    es_px: f64,
    nq_px: f64,
    note: String,
    lookback: Lookback,
    loaded_lookback: Lookback,
    bar_secs: u32,
    loading: bool,
    progress: LoadProgress,
    cache: DiskCache,
    dbn: Vec<PathBuf>,
    force_sample: bool,
    replay: ReplayKind,
}

#[derive(Clone)]
enum ReplayKind {
    Sample,
    Dbn,
    Databento,
    Empty,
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
    progress_stage: String,
    chunks_completed: u32,
    chunks_total: u32,
    cache_hit: bool,
    cache_enabled: bool,
    cache_dir: String,
    error: Option<String>,
    live_feed: String,
    live_error: Option<String>,
    last_live_age_ms: Option<u64>,
    loads: Vec<LoadProgress>,
}

#[derive(Deserialize)]
struct SnapshotQuery {
    symbol: Option<String>,
    candles: Option<usize>,
    range: Option<String>,
    lookback_hours: Option<u32>,
    bar_secs: Option<String>,
    refresh: Option<bool>,
    cache: Option<bool>,
}

#[derive(Deserialize)]
struct HistoryQuery {
    symbol: Option<String>,
    candles: Option<usize>,
    range: Option<String>,
    lookback_hours: Option<u32>,
    bar_secs: Option<String>,
    refresh: Option<bool>,
    cache: Option<bool>,
}

#[derive(Deserialize)]
struct ModeBody {
    mode: String,
    symbol: Option<String>,
}

#[derive(Deserialize)]
struct CacheBody {
    enabled: Option<bool>,
    clear: Option<bool>,
}

pub async fn serve(addr: SocketAddr, opts: ServeOptions) -> Result<()> {
    let runtime = empty_runtime(&opts);
    let (tx, _) = broadcast::channel(64);
    let state = AppState {
        inner: Arc::new(RwLock::new(runtime)),
        tx,
        control: Arc::new(Mutex::new(())),
        loads: Arc::new(LoadCoordinator::new()),
    };
    spawn_live_loop(state.clone());
    spawn_bootstrap(state.clone(), opts.clone());

    let static_dir = static_dir();
    let index = static_dir.join("index.html");
    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/status", get(status))
        .route("/api/snapshot", get(snapshot))
        .route("/api/history", get(history))
        .route("/api/mode", post(set_mode))
        .route("/api/cache", get(cache_status).post(cache_control))
        .route("/api/ws", get(ws_handler))
        .route_service("/", ServeFile::new(index))
        .fallback_service(ServeDir::new(static_dir))
        .layer(CompressionLayer::new())
        .layer(CorsLayer::permissive())
        .with_state(state);

    tracing::info!("Flowline listening on http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

fn empty_runtime(opts: &ServeOptions) -> Runtime {
    Runtime {
        ranges: RangeLru::new(RANGE_LRU_CAP),
        engine: Arc::new(AnalyticsEngine::new(EngineConfig::default())),
        live_engine: Arc::new(AnalyticsEngine::new(EngineConfig::default())),
        live_buffer: Vec::new(),
        backfilling: true,
        history_end_ns: 0,
        trade_deduper: TradeDeduper::default(),
        mode: "live".into(),
        source: "loading".into(),
        live_seq: 1,
        live_cursors: HashMap::new(),
        live_feed: "connecting".into(),
        live_error: None,
        last_live_recv: None,
        es_px: 6125.0,
        nq_px: 22140.0,
        note: "Starting Flowline…".into(),
        lookback: opts.lookback,
        loaded_lookback: Lookback::hours(0),
        bar_secs: DEFAULT_BAR_SECS,
        loading: true,
        progress: LoadProgress::loading(DEFAULT_SYMBOL, &opts.lookback.label(), "startup", 0, 1),
        cache: DiskCache::new(opts.cache.clone()),
        dbn: opts.dbn.clone(),
        force_sample: opts.force_sample,
        replay: ReplayKind::Empty,
    }
}

fn spawn_bootstrap(state: AppState, opts: ServeOptions) {
    tokio::spawn(async move {
        maybe_simulate_delay().await;
        {
            let tape = load_sample();
            let mut rt = state.inner.write().await;
            let engine = live_engine_mut(&mut rt);
            for event in &tape.events {
                if matches!(event, MarketEvent::Definition(_)) {
                    engine.on_event(event);
                }
            }
            rt.engine = Arc::clone(&rt.live_engine);
        }
        if let Err(err) = ensure_range(&state, DEFAULT_SYMBOL, opts.lookback, false, None, true).await {
            tracing::warn!("background bootstrap failed: {err:#}");
        }
    });
}

async fn maybe_simulate_delay() {
    if let Ok(ms) = std::env::var("FLOWLINE_SIMULATE_FETCH_MS") {
        if let Ok(ms) = ms.parse::<u64>() {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
    }
}

fn snapshot_for(rt: &mut Runtime, symbol: &str, candles: usize) -> Option<Snapshot> {
    snapshot_for_bars(rt, symbol, candles, rt.bar_secs)
}

fn snapshot_for_bars(
    rt: &mut Runtime,
    symbol: &str,
    candles: usize,
    bar_secs: u32,
) -> Option<Snapshot> {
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
    let engine_bar = clamp_bar_secs(rt.engine.config().bar_secs);
    let bar_secs = clamp_bar_secs(bar_secs);
    if bar_secs != engine_bar && bar_secs > engine_bar && bar_secs % engine_bar == 0 {
        snap.candles = aggregate_candles(&snap.candles, bar_secs);
    }
    if snap.candles.len() > candles {
        snap.candles = snap.candles.split_off(snap.candles.len() - candles);
    }
    Some(snap)
}

fn engine_config(bar_secs: u32) -> EngineConfig {
    let mut cfg = EngineConfig::default();
    cfg.bar_secs = clamp_bar_secs(bar_secs);
    cfg
}

fn parse_requested_bar_secs(value: Option<&str>) -> Option<u32> {
    value.and_then(parse_bar_secs)
}

fn native_bar_secs(requested: u32) -> u32 {
    let requested = clamp_bar_secs(requested);
    if requested >= DEFAULT_BAR_SECS && requested % DEFAULT_BAR_SECS == 0 {
        DEFAULT_BAR_SECS
    } else {
        requested
    }
}

fn wants_databento_live(rt: &Runtime) -> bool {
    rt.mode == "live" && api_key_present() && !rt.force_sample && rt.dbn.is_empty()
}

fn live_age_ms(rt: &Runtime) -> Option<u64> {
    rt.last_live_recv
        .map(|at| at.elapsed().as_millis() as u64)
}

fn refresh_live_note(rt: &mut Runtime) {
    if rt.mode != "live" {
        return;
    }
    rt.note = match rt.live_feed.as_str() {
        "connecting" => "LIVE · connecting...".into(),
        "streaming" => {
            let age = live_age_ms(rt)
                .map(|ms| format!("{:.1}s ago", ms as f64 / 1000.0))
                .unwrap_or_else(|| "waiting for first tick".into());
            format!("LIVE · streaming (last tick {age})")
        }
        "simulated" => {
            if let Some(err) = rt.live_error.as_deref() {
                format!("LIVE · simulated after Databento error: {err}")
            } else if !api_key_present() {
                "LIVE · simulated tick stream on the built-in sample. No DATABENTO_API_KEY is set.".into()
            } else {
                "LIVE · simulated tick stream".into()
            }
        }
        "error" => format!(
            "LIVE · {}",
            rt.live_error
                .as_deref()
                .unwrap_or("Databento live feed error")
        ),
        _ => rt.note.clone(),
    };
}

fn spawn_live_loop(state: AppState) {
    tokio::spawn(async move {
        let mut databento: Option<LiveFeed> = None;
        let mut last_broadcast = Instant::now() - Duration::from_millis(350);
        let mut use_mbp1 = live_depth_from_env();
        let mut reconnect_failures = 0u32;
        if use_mbp1 {
            tracing::info!("FLOWLINE_LIVE_DEPTH=mbp-1; live depth schema is mbp-1");
        }
        loop {
            let (mode, use_databento) = {
                let rt = state.inner.read().await;
                (rt.mode.clone(), wants_databento_live(&rt))
            };
            if mode != "live" {
                databento = None;
                reconnect_failures = 0;
                let mut rt = state.inner.write().await;
                if rt.live_feed != "idle" {
                    rt.live_feed = "idle".into();
                    rt.live_error = None;
                }
                drop(rt);
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            if use_databento {
                if databento.is_none() {
                    {
                        let mut rt = state.inner.write().await;
                        rt.source = "databento".into();
                        rt.live_feed = "connecting".into();
                        rt.live_error = None;
                        refresh_live_note(&mut rt);
                    }
                    let depth = live_depth_schema(use_mbp1);
                    match LiveFeed::connect(
                        "GLBX.MDP3",
                        &[
                            "ES.FUT".into(),
                            "NQ.FUT".into(),
                            "ES.OPT".into(),
                            "NQ.OPT".into(),
                        ],
                        &live_schemas(depth),
                    )
                    .await
                    {
                        Ok(feed) => {
                            databento = Some(feed);
                            let mut rt = state.inner.write().await;
                            rt.live_feed = "streaming".into();
                            rt.live_error = None;
                            refresh_live_note(&mut rt);
                        }
                        Err(err) => {
                            let message = format!("{err:#}");
                            tracing::warn!("live Databento connect failed: {message}");
                            if !use_mbp1 && is_mbp10_unauthorized(&message) {
                                tracing::warn!(
                                    "Databento live mbp-10 unauthorized ({message}); falling back to mbp-1 for the rest of this run"
                                );
                                use_mbp1 = true;
                                continue;
                            }
                            let mut rt = state.inner.write().await;
                            rt.live_feed = "error".into();
                            rt.live_error = Some(message);
                            refresh_live_note(&mut rt);
                            drop(rt);
                            tokio::time::sleep(live_reconnect_backoff(reconnect_failures)).await;
                            reconnect_failures = reconnect_failures.saturating_add(1);
                            continue;
                        }
                    }
                }
                let mut disconnect: Option<String> = None;
                if let Some(feed) = databento.as_mut() {
                    let mut batch = Vec::new();
                    match tokio::time::timeout(Duration::from_millis(50), feed.next_event()).await {
                        Ok(Ok(Some(event))) => {
                            batch.push(event);
                            let drain_until = tokio::time::Instant::now() + Duration::from_millis(20);
                            while tokio::time::Instant::now() < drain_until {
                                match tokio::time::timeout(Duration::from_millis(1), feed.next_event()).await {
                                    Ok(Ok(Some(event))) => batch.push(event),
                                    Ok(Ok(None)) => {
                                        disconnect = Some("Databento live session closed".into());
                                        break;
                                    }
                                    Ok(Err(err)) => {
                                        tracing::warn!("live read error: {err:#}");
                                        disconnect = Some(format!("{err:#}"));
                                        break;
                                    }
                                    Err(_) => break,
                                }
                            }
                        }
                        Ok(Ok(None)) => {
                            disconnect = Some("Databento live session closed".into());
                        }
                        Ok(Err(err)) => {
                            tracing::warn!("live read error: {err:#}");
                            disconnect = Some(format!("{err:#}"));
                        }
                        Err(_) => {}
                    }
                    if !batch.is_empty() {
                        apply_events(&state, &batch).await;
                        reconnect_failures = 0;
                        let mut rt = state.inner.write().await;
                        rt.last_live_recv = Some(Instant::now());
                        rt.live_feed = "streaming".into();
                        refresh_live_note(&mut rt);
                    } else {
                        let mut rt = state.inner.write().await;
                        if rt.live_feed == "streaming" {
                            refresh_live_note(&mut rt);
                        }
                    }
                }
                if let Some(message) = disconnect {
                    databento = None;
                    if !use_mbp1 && is_mbp10_unauthorized(&message) {
                        tracing::warn!(
                            "Databento live mbp-10 unauthorized ({message}); falling back to mbp-1 for the rest of this run"
                        );
                        use_mbp1 = true;
                    } else {
                        let mut rt = state.inner.write().await;
                        rt.live_feed = "error".into();
                        rt.live_error = Some(message);
                        refresh_live_note(&mut rt);
                        drop(rt);
                        tokio::time::sleep(live_reconnect_backoff(reconnect_failures)).await;
                        reconnect_failures = reconnect_failures.saturating_add(1);
                    }
                }
                if last_broadcast.elapsed() >= Duration::from_millis(50) {
                    broadcast_live_deltas(&state).await;
                    last_broadcast = Instant::now();
                }
            } else {
                databento = None;
                {
                    let mut rt = state.inner.write().await;
                    if rt.backfilling || rt.engine.roots().is_empty() {
                        drop(rt);
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                    rt.live_seq += 1;
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos() as u64)
                        .unwrap_or(rt.engine.last_ts() + 350_000_000);
                    let batch = simulated_live_batch(rt.live_seq, now, rt.es_px, rt.nq_px);
                    apply_live_batch(&mut rt, &batch);
                    refresh_prices(&mut rt);
                    rt.last_live_recv = Some(Instant::now());
                    rt.live_feed = "simulated".into();
                    if !api_key_present() || rt.force_sample {
                        rt.live_error = None;
                    }
                    refresh_live_note(&mut rt);
                }
                broadcast_live_deltas(&state).await;
                tokio::time::sleep(Duration::from_millis(350)).await;
            }
        }
    });
}

async fn apply_events(state: &AppState, events: &[MarketEvent]) {
    let mut rt = state.inner.write().await;
    apply_live_batch(&mut rt, events);
    refresh_prices(&mut rt);
    rt.last_live_recv = Some(Instant::now());
}

fn live_engine_mut(rt: &mut Runtime) -> &mut AnalyticsEngine {
    if Arc::get_mut(&mut rt.live_engine).is_none() {
        rt.live_engine = Arc::new((*rt.live_engine).clone());
    }
    Arc::get_mut(&mut rt.live_engine).expect("live engine is uniquely owned")
}

fn apply_live_batch(rt: &mut Runtime, events: &[MarketEvent]) {
    let mut accepted = Vec::with_capacity(events.len());
    for event in events {
        if rt.trade_deduper.accept(event) {
            accepted.push(event.clone());
        }
    }
    if accepted.is_empty() {
        return;
    }
    if rt.backfilling {
        rt.live_buffer.extend(accepted.iter().cloned());
        if rt.live_buffer.len() > 250_000 {
            let drop = rt.live_buffer.len() - 250_000;
            rt.live_buffer.drain(0..drop);
        }
    }
    live_engine_mut(rt).on_events(&accepted);
    if rt.mode == "live" {
        rt.engine = Arc::clone(&rt.live_engine);
    }
}

fn refresh_prices(rt: &mut Runtime) {
    if let Some(px) = rt.engine.last_price_for("ES") {
        rt.es_px = px;
    }
    if let Some(px) = rt.engine.last_price_for("NQ") {
        rt.nq_px = px;
    }
}

fn envelope_meta(rt: &Runtime) -> EnvelopeMeta {
    EnvelopeMeta {
        mode: rt.mode.clone(),
        source: rt.source.clone(),
        note: rt.note.clone(),
        range: rt.lookback.label(),
        loading: rt.loading,
        progress_stage: rt.progress.progress_stage.clone(),
        chunks_completed: rt.progress.chunks_completed,
        chunks_total: rt.progress.chunks_total,
        cache_hit: rt.progress.cache_hit,
        cache_enabled: rt.cache.enabled(),
        error: rt.progress.error.clone(),
        visible_bars: DEFAULT_VISIBLE_BARS,
        live_feed: rt.live_feed.clone(),
        live_error: rt.live_error.clone(),
        last_live_age_ms: live_age_ms(rt),
    }
}

fn reset_live_cursors(rt: &mut Runtime) {
    rt.live_cursors.clear();
}

fn ensure_cursor(rt: &mut Runtime, symbol: &str) -> u64 {
    if let Some(cursor) = rt.live_cursors.get(symbol) {
        if cursor.initialized {
            return cursor.seq;
        }
    }
    let seq = rt
        .live_cursors
        .get(symbol)
        .map(|c| c.seq)
        .unwrap_or(0)
        .max(1);
    if let Some(cursor) = init_cursor(&rt.engine, symbol, seq, Instant::now()) {
        let seq = cursor.seq;
        rt.live_cursors.insert(symbol.to_string(), cursor);
        seq
    } else {
        seq
    }
}

async fn broadcast_snapshot(state: &AppState) {
    let payloads = {
        let mut rt = state.inner.write().await;
        reset_live_cursors(&mut rt);
        let mut out = Vec::new();
        for symbol in ["ES", "NQ"] {
            if let Some(payload) = ws_snapshot_payload(&mut rt, symbol) {
                out.push(payload);
            }
        }
        out
    };
    for payload in payloads {
        let _ = state.tx.send(payload);
    }
}

async fn broadcast_live_deltas(state: &AppState) {
    if state.tx.receiver_count() == 0 {
        return;
    }
    let payloads = {
        let mut rt = state.inner.write().await;
        if rt.mode != "live" {
            return;
        }
        let meta = envelope_meta(&rt);
        let now = Instant::now();
        let symbols: Vec<String> = rt.engine.roots();
        let mut out = Vec::new();
        for symbol in symbols {
            if !rt
                .live_cursors
                .get(&symbol)
                .map(|c| c.initialized)
                .unwrap_or(false)
            {
                let _ = ensure_cursor(&mut rt, &symbol);
            }
            let Some(cursor) = rt.live_cursors.get(&symbol).cloned() else {
                continue;
            };
            if let Some((next, payload)) = maybe_live_delta(&rt.engine, &symbol, &cursor, &meta, now)
            {
                rt.live_cursors.insert(symbol, next);
                out.push(payload);
            }
        }
        out
    };
    for payload in payloads {
        let _ = state.tx.send(payload);
    }
}

fn ws_snapshot_payload(rt: &mut Runtime, symbol: &str) -> Option<String> {
    let limit = candle_limit_for(rt.lookback, rt.engine.config().bar_secs);
    let snap = snapshot_for_bars(rt, symbol, limit, rt.engine.config().bar_secs)?;
    let seq = ensure_cursor(rt, symbol);
    Some(snapshot_message(&envelope_meta(rt), &snap, seq))
}

fn envelope_json(rt: &mut Runtime, symbol: &str, ws: bool) -> String {
    if ws {
        return ws_snapshot_payload(rt, symbol).unwrap_or_else(|| {
            serde_json::json!({
                "type": "snapshot",
                "symbol": symbol,
                "mode": rt.mode,
                "source": rt.source,
                "note": rt.note,
                "loading": rt.loading,
                "data": serde_json::Value::Null,
            })
            .to_string()
        });
    }
    let limit = candle_limit_for(rt.lookback, rt.bar_secs);
    let snap = snapshot_for(rt, symbol, limit);
    serde_json::json!({
        "mode": rt.mode,
        "source": rt.source,
        "note": rt.note,
        "range": rt.lookback.label(),
        "bar_secs": rt.bar_secs,
        "loading": rt.loading,
        "progress_stage": rt.progress.progress_stage,
        "chunks_completed": rt.progress.chunks_completed,
        "chunks_total": rt.progress.chunks_total,
        "cache_hit": rt.progress.cache_hit,
        "cache_enabled": rt.cache.enabled(),
        "error": rt.progress.error,
        "visible_bars": DEFAULT_VISIBLE_BARS,
        "live_feed": rt.live_feed,
        "live_error": rt.live_error,
        "last_live_age_ms": live_age_ms(rt),
        "schema_version": snap.as_ref().map(|s| s.schema_version).unwrap_or(2),
        "snapshot": snap,
    })
    .to_string()
}

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({"ok": true}))
}

async fn status(State(state): State<AppState>) -> impl IntoResponse {
    let loads = state.loads.snapshot_progress().await;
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
        candle_limit: candle_limit_for(rt.lookback, rt.bar_secs),
        progress_stage: rt.progress.progress_stage.clone(),
        chunks_completed: rt.progress.chunks_completed,
        chunks_total: rt.progress.chunks_total,
        cache_hit: rt.progress.cache_hit,
        cache_enabled: rt.cache.enabled(),
        cache_dir: rt.cache.dir().display().to_string(),
        error: rt.progress.error.clone(),
        live_feed: rt.live_feed.clone(),
        live_error: rt.live_error.clone(),
        last_live_age_ms: live_age_ms(&rt),
        loads,
    })
}

async fn snapshot(State(state): State<AppState>, Query(q): Query<SnapshotQuery>) -> impl IntoResponse {
    let symbol = q.symbol.clone().unwrap_or_else(|| DEFAULT_SYMBOL.into());
    let refresh = q.refresh.unwrap_or(false);
    let requested_lookback = if q.range.is_some() || q.lookback_hours.is_some() {
        Some(resolve_lookback(q.range.as_deref(), q.lookback_hours))
    } else {
        None
    };
    if let Some(bar_secs) = parse_requested_bar_secs(q.bar_secs.as_deref()) {
        if let Err(err) = ensure_bar_secs(&state, &symbol, bar_secs).await {
            tracing::warn!("bar timeframe rebuild failed: {err:#}");
        }
    }
    if let Some(range) = requested_lookback {
        if let Err(err) = ensure_range(&state, &symbol, range, refresh, q.cache, false).await {
            tracing::warn!("history range expand failed: {err:#}");
        }
    } else {
        let lookback = { state.inner.read().await.lookback };
        if let Err(err) = ensure_range(&state, &symbol, lookback, refresh, q.cache, false).await {
            tracing::warn!("history load failed: {err:#}");
        }
    }
    let mut rt = state.inner.write().await;
    if let Some(range) = requested_lookback {
        rt.lookback = range;
    }
    if let Some(bar_secs) = parse_requested_bar_secs(q.bar_secs.as_deref()) {
        rt.bar_secs = bar_secs;
    } else {
        rt.bar_secs = clamp_bar_secs(rt.engine.config().bar_secs);
    }
    let candles = q
        .candles
        .map(|n| clamp_candles(Some(n), rt.lookback))
        .unwrap_or_else(|| candle_limit_for(rt.lookback, rt.bar_secs));
    snapshot_response(&mut rt, &symbol, candles)
}

async fn set_mode(State(state): State<AppState>, Json(body): Json<ModeBody>) -> impl IntoResponse {
    let _guard = state.control.lock().await;
    let mode = if body.mode.eq_ignore_ascii_case("live") {
        "live"
    } else {
        "historical"
    };
        if mode == "historical" {
        let lookback = { state.inner.read().await.lookback };
        let symbol = body.symbol.clone().unwrap_or_else(|| DEFAULT_SYMBOL.into());
        let _ = ensure_range(&state, &symbol, lookback, false, None, true).await;
        let mut rt = state.inner.write().await;
        rt.ranges.set_capacity(RANGE_LRU_CAP);
        if let Some(hours) = rt.ranges.longest_at_least(lookback.hours) {
            if let Some(loaded) = rt.ranges.get_cloned(hours) {
                rt.engine = loaded.engine;
                rt.source = loaded.source;
                rt.note = loaded.note;
                refresh_prices(&mut rt);
            }
        }
    }
    {
        let mut rt = state.inner.write().await;
        rt.mode = mode.to_string();
        if mode == "live" {
            rt.engine = Arc::clone(&rt.live_engine);
            rt.ranges.set_capacity(LIVE_LRU_CAP);
            if wants_databento_live(&rt) {
                rt.source = "databento".into();
                rt.live_feed = "connecting".into();
                rt.live_error = None;
                refresh_live_note(&mut rt);
            } else if rt.source == "loading" {
                rt.live_feed = "connecting".into();
                refresh_live_note(&mut rt);
            } else {
                rt.source = "sample".into();
                rt.live_feed = "simulated".into();
                rt.live_error = None;
                refresh_live_note(&mut rt);
            }
        } else {
            rt.live_feed = "idle".into();
            rt.live_error = None;
            if rt.source == "sample" {
                rt.note = "Historical replay of the built-in sample tape.".into();
            }
        }
    }
    let symbol = body.symbol.unwrap_or_else(|| DEFAULT_SYMBOL.into());
    let mut rt = state.inner.write().await;
    let candles = candle_limit_for(rt.lookback, rt.bar_secs);
    snapshot_response(&mut rt, &symbol, candles)
}

async fn history(State(state): State<AppState>, Query(q): Query<HistoryQuery>) -> impl IntoResponse {
    let lookback = if q.range.is_some() || q.lookback_hours.is_some() {
        resolve_lookback(q.range.as_deref(), q.lookback_hours)
    } else {
        Lookback::default_serve()
    };
    let symbol = q.symbol.clone().unwrap_or_else(|| DEFAULT_SYMBOL.into());
    let refresh = q.refresh.unwrap_or(false) || q.cache == Some(false);
    if let Some(bar_secs) = parse_requested_bar_secs(q.bar_secs.as_deref()) {
        if let Err(err) = ensure_bar_secs(&state, &symbol, bar_secs).await {
            tracing::warn!("bar timeframe rebuild failed: {err:#}");
        }
        let mut rt = state.inner.write().await;
        rt.bar_secs = bar_secs;
    }
    if let Err(err) = ensure_range(&state, &symbol, lookback, refresh, q.cache, true).await {
        return (
            axum::http::StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"error": format!("history load failed: {err:#}")})),
        )
            .into_response();
    }
    let mut rt = state.inner.write().await;
    rt.lookback = lookback;
    if let Some(bar_secs) = parse_requested_bar_secs(q.bar_secs.as_deref()) {
        rt.bar_secs = bar_secs;
    } else {
        rt.bar_secs = clamp_bar_secs(rt.engine.config().bar_secs);
    }
    let candles = q
        .candles
        .map(|n| clamp_candles(Some(n), rt.lookback))
        .unwrap_or_else(|| candle_limit_for(rt.lookback, rt.bar_secs));
    snapshot_response(&mut rt, &symbol, candles)
}

fn snapshot_response(rt: &mut Runtime, symbol: &str, candles: usize) -> axum::response::Response {
    match snapshot_for(rt, symbol, candles) {
        Some(snap) => Json(serde_json::json!({
            "mode": rt.mode,
            "source": rt.source,
            "note": rt.note,
            "range": rt.lookback.label(),
            "bar_secs": rt.bar_secs,
            "loading": rt.loading,
            "progress_stage": rt.progress.progress_stage,
            "chunks_completed": rt.progress.chunks_completed,
            "chunks_total": rt.progress.chunks_total,
            "cache_hit": rt.progress.cache_hit,
            "cache_enabled": rt.cache.enabled(),
            "error": rt.progress.error,
            "visible_bars": DEFAULT_VISIBLE_BARS,
            "live_feed": rt.live_feed,
            "live_error": rt.live_error,
            "last_live_age_ms": live_age_ms(rt),
            "schema_version": snap.schema_version,
            "snapshot": snap,
        }))
        .into_response(),
        None if rt.loading => Json(serde_json::json!({
            "mode": rt.mode,
            "source": rt.source,
            "note": rt.note,
            "range": rt.lookback.label(),
            "bar_secs": rt.bar_secs,
            "loading": true,
            "progress_stage": rt.progress.progress_stage,
            "chunks_completed": rt.progress.chunks_completed,
            "chunks_total": rt.progress.chunks_total,
            "cache_hit": rt.progress.cache_hit,
            "cache_enabled": rt.cache.enabled(),
            "error": rt.progress.error,
            "live_feed": rt.live_feed,
            "live_error": rt.live_error,
            "last_live_age_ms": live_age_ms(rt),
            "visible_bars": DEFAULT_VISIBLE_BARS,
            "schema_version": flow_core::FOOTPRINT_SCHEMA_VERSION,
            "snapshot": serde_json::Value::Null,
        }))
        .into_response(),
        None => (
            axum::http::StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("unknown symbol {symbol}")})),
        )
            .into_response(),
    }
}

async fn cache_status(State(state): State<AppState>) -> impl IntoResponse {
    let rt = state.inner.read().await;
    Json(serde_json::json!({
        "enabled": rt.cache.enabled(),
        "dir": rt.cache.dir().display().to_string(),
        "ttl_secs": rt.cache.config().ttl_secs,
    }))
}

async fn cache_control(State(state): State<AppState>, Json(body): Json<CacheBody>) -> impl IntoResponse {
    let mut rt = state.inner.write().await;
    if let Some(enabled) = body.enabled {
        rt.cache.set_enabled(enabled);
    }
    let mut cleared = 0;
    if body.clear.unwrap_or(false) {
        cleared = rt.cache.clear().unwrap_or(0);
    }
    Json(serde_json::json!({
        "enabled": rt.cache.enabled(),
        "dir": rt.cache.dir().display().to_string(),
        "cleared": cleared,
    }))
}

async fn ensure_bar_secs(state: &AppState, symbol: &str, requested: u32) -> Result<()> {
    let requested = clamp_bar_secs(requested);
    let native = native_bar_secs(requested);
    let (lookback, current_native) = {
        let mut rt = state.inner.write().await;
        rt.bar_secs = requested;
        (rt.lookback, clamp_bar_secs(rt.engine.config().bar_secs))
    };
    if current_native == native {
        return Ok(());
    }
    ensure_range(state, symbol, lookback, false, None, false).await
}

async fn ensure_range(
    state: &AppState,
    symbol: &str,
    lookback: Lookback,
    refresh: bool,
    cache_override: Option<bool>,
    wait: bool,
) -> Result<()> {
    let lookback = lookback.clamp();
    {
        let mut rt = state.inner.write().await;
        let _ = cache_override;
        if !refresh {
            if let Some(hours) = rt.ranges.longest_at_least(lookback.hours) {
                if let Some(loaded) = rt.ranges.get_cloned(hours) {
                    if loaded.bar_secs == native_bar_secs(rt.bar_secs) {
                        rt.lookback = lookback;
                        rt.loaded_lookback = Lookback::hours(hours);
                        if rt.mode == "live" {
                            // Never replace the live engine with a stale history LRU entry.
                            rt.engine = Arc::clone(&rt.live_engine);
                            rt.loading = rt.backfilling;
                            return Ok(());
                        }
                        rt.engine = loaded.engine;
                        rt.source = loaded.source.clone();
                        rt.note = loaded.note;
                        rt.loading = false;
                        rt.progress = LoadProgress {
                            cache_hit: loaded.cache_hit,
                            source: loaded.source.clone(),
                            ..LoadProgress::idle(symbol, &lookback.label(), &loaded.source)
                        };
                        return Ok(());
                    }
                }
            }
        }
        if rt.mode == "live" {
            rt.backfilling = true;
        }
        rt.lookback = lookback;
    }

    let (mut rx, started) = state
        .loads
        .join_or_start(
            symbol,
            &lookback.label(),
            LoadProgress::loading(symbol, &lookback.label(), "queued", 0, 1),
        )
        .await;
    if started {
        let state = state.clone();
        let symbol = symbol.to_string();
        tokio::spawn(async move {
            let result = load_range(&state, &symbol, lookback, refresh).await;
            let progress = match &result {
                Ok(()) => {
                    let rt = state.inner.read().await;
                    rt.progress.clone()
                }
                Err(err) => LoadProgress {
                    loading: false,
                    error: Some(err.to_string()),
                    source: "sample".into(),
                    ..LoadProgress::idle(&symbol, &lookback.label(), "sample")
                },
            };
            state.loads.finish(&symbol, &lookback.label(), progress).await;
        });
    }
    if !wait {
        let progress = rx.borrow().clone();
        let mut rt = state.inner.write().await;
        if !progress.loading && !rt.engine.roots().is_empty() {
            return Ok(());
        }
        if rt.engine.roots().is_empty() || progress.loading {
            rt.progress = progress.clone();
            rt.loading = true;
            rt.note = format_progress_note(&progress);
            rt.source = "loading".into();
        }
        return Ok(());
    }
    loop {
        let progress = rx.borrow().clone();
        {
            let mut rt = state.inner.write().await;
            rt.progress = progress.clone();
            rt.loading = progress.loading;
            if progress.loading {
                rt.note = format_progress_note(&progress);
                rt.source = "loading".into();
            }
        }
        let _ = broadcast_progress(state).await;
        if !progress.loading {
            if let Some(err) = progress.error {
                anyhow::bail!(err);
            }
            break;
        }
        if rx.changed().await.is_err() {
            break;
        }
    }
    Ok(())
}

fn format_progress_note(progress: &LoadProgress) -> String {
    let source = match progress.progress_stage.as_str() {
        "sample" => "sample tape",
        "dbn" => "DBN files",
        "cache" => "cache",
        "queued" | "starting" | "startup" => "history",
        _ if progress.cache_hit => "cache",
        _ => "Databento",
    };
    if progress.chunks_total > 0 {
        format!(
            "Loading {} {} from {} ({}/{} chunks)…",
            progress.symbol,
            progress.range.to_uppercase(),
            source,
            progress.chunks_completed,
            progress.chunks_total
        )
    } else {
        format!(
            "Loading {} {} ({})…",
            progress.symbol,
            progress.range.to_uppercase(),
            progress.progress_stage
        )
    }
}

async fn broadcast_progress(state: &AppState) -> Result<()> {
    let payload = {
        let mut rt = state.inner.write().await;
        envelope_json(&mut rt, DEFAULT_SYMBOL, true)
    };
    let _ = state.tx.send(payload);
    Ok(())
}

async fn load_range(state: &AppState, symbol: &str, lookback: Lookback, refresh: bool) -> Result<()> {
    maybe_simulate_delay().await;
    let (dbn, force_sample, cache) = {
        let rt = state.inner.read().await;
        (rt.dbn.clone(), rt.force_sample, rt.cache.clone())
    };
    publish(state, symbol, lookback, "starting", 0, 1).await;

    if !dbn.is_empty() {
        publish(state, symbol, lookback, "dbn", 0, 1).await;
        let events = load_dbn_files(&dbn)?;
        return finish_engine(
            state,
            symbol,
            lookback,
            events,
            "dbn",
            format!("Replayed {} local DBN file(s).", dbn.len()),
            false,
            ReplayKind::Dbn,
        )
        .await;
    }

    if !force_sample && api_key_present() {
        match load_databento_streaming(state, symbol, lookback, &cache, refresh).await {
            Ok((engine, cache_hit, note)) => {
                return finish_loaded(
                    state,
                    symbol,
                    lookback,
                    engine,
                    if cache_hit { "cache" } else { "databento" },
                    note,
                    cache_hit,
                    ReplayKind::Databento,
                )
                .await;
            }
            Err(err) => {
                tracing::warn!("Databento historical fetch failed, falling back to sample: {err:#}");
                let tape = load_sample();
                return finish_engine(
                    state,
                    symbol,
                    lookback,
                    tape.events,
                    "sample",
                    format!("Databento historical fetch failed ({err}); using sample data."),
                    false,
                    ReplayKind::Sample,
                )
                .await;
            }
        }
    }

    publish(state, symbol, lookback, "sample", 0, 1).await;
    let tape = load_sample();
    finish_engine(
        state,
        symbol,
        lookback,
        tape.events,
        "sample",
        "Built-in ES/NQ sample tape. Set DATABENTO_API_KEY to use Databento.".into(),
        false,
        ReplayKind::Sample,
    )
    .await
}

async fn load_databento_streaming(
    state: &AppState,
    symbol: &str,
    lookback: Lookback,
    cache: &DiskCache,
    refresh: bool,
) -> Result<(AnalyticsEngine, bool, String)> {
    let (start, end) = globex_history_window(OffsetDateTime::now_utc(), lookback);
    let (start, end) = crate::ingest::clamp_historical_window("GLBX.MDP3", start, end).await;
    let roots = preferred_roots(symbol);
    let total = history_chunk_count(start, end);
    publish(state, symbol, lookback, "databento", 0, total).await;
    state.loads.fetches.bump();

    let cache = if refresh {
        let mut bypass = cache.clone();
        bypass.set_enabled(false);
        bypass
    } else {
        cache.clone()
    };

    let native = {
        let rt = state.inner.read().await;
        native_bar_secs(rt.bar_secs)
    };
    let mut engine = AnalyticsEngine::new(engine_config(native));
    let state_progress = state.clone();
    let symbol_owned = symbol.to_string();
    let cache_hit = stream_historical_bundle(
        "GLBX.MDP3",
        &roots,
        start,
        end,
        Some(&cache),
        |chunk, done, total| {
            engine.on_events(&chunk);
            let progress = LoadProgress::loading(
                &symbol_owned,
                &lookback.label(),
                "databento",
                done,
                total,
            );
            let state_progress = state_progress.clone();
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    state_progress
                        .loads
                        .publish(&symbol_owned, &lookback.label(), progress.clone())
                        .await;
                    let mut rt = state_progress.inner.write().await;
                    rt.loading = true;
                    rt.backfilling = true;
                    rt.source = "loading".into();
                    rt.progress = progress;
                    rt.note = format_progress_note(&rt.progress);
                    if rt.mode == "live" {
                        rt.engine = Arc::clone(&rt.live_engine);
                    }
                    refresh_prices(&mut rt);
                });
            });
            Ok(())
        },
    )
    .await?;

    if engine.roots().is_empty() {
        anyhow::bail!("Databento returned no rows");
    }

    // Load the other parent in the background of this same range so ES/NQ stay aligned.
    let other: Vec<String> = ["ES", "NQ"]
        .into_iter()
        .filter(|root| !roots.iter().any(|r| r == root))
        .map(|s| s.to_string())
        .collect();
    if !other.is_empty() {
        let _ = stream_historical_bundle(
            "GLBX.MDP3",
            &other,
            start,
            end,
            Some(&cache),
            |chunk, done, total| {
                engine.on_events(&chunk);
                let _ = done;
                let _ = total;
                Ok(())
            },
        )
        .await;
    }

    let note = if cache_hit {
        format!("Loaded {} of GLBX.MDP3 history from cache.", lookback.label())
    } else {
        format!(
            "Loaded {} of GLBX.MDP3 history from Databento.",
            lookback.label()
        )
    };
    Ok((engine, cache_hit, note))
}

fn preferred_roots(symbol: &str) -> Vec<String> {
    let root = symbol.trim().to_ascii_uppercase();
    if root.starts_with("NQ") {
        vec!["NQ".into()]
    } else {
        vec!["ES".into()]
    }
}

async fn finish_engine(
    state: &AppState,
    symbol: &str,
    lookback: Lookback,
    events: Vec<MarketEvent>,
    source: &str,
    note: String,
    cache_hit: bool,
    replay: ReplayKind,
) -> Result<()> {
    let native = {
        let rt = state.inner.read().await;
        native_bar_secs(rt.bar_secs)
    };
    let mut engine = AnalyticsEngine::new(engine_config(native));
    engine.on_events(&events);
    drop(events);
    finish_loaded(state, symbol, lookback, engine, source, note, cache_hit, replay).await
}

async fn finish_loaded(
    state: &AppState,
    symbol: &str,
    lookback: Lookback,
    engine: AnalyticsEngine,
    source: &str,
    note: String,
    cache_hit: bool,
    replay: ReplayKind,
) -> Result<()> {
    let mut rt = state.inner.write().await;
    let history_end = engine.last_ts();
    let history_arc = Arc::new(engine.clone());
    rt.ranges.insert(
        lookback.hours,
        LoadedRange {
            engine: history_arc,
            source: source.to_string(),
            note: note.clone(),
            cache_hit,
            bar_secs: clamp_bar_secs(engine.config().bar_secs),
        },
    );
    if rt.mode == "live" {
        rt.ranges.set_capacity(LIVE_LRU_CAP);
        let mut merged = engine;
        let buffered = std::mem::take(&mut rt.live_buffer);
        merge_live_buffer(&mut merged, buffered, history_end);
        rt.live_engine = Arc::new(merged);
        rt.engine = Arc::clone(&rt.live_engine);
        rt.history_end_ns = history_end;
        rt.backfilling = false;
    } else {
        rt.engine = Arc::new(engine);
        rt.backfilling = false;
    }
    rt.lookback = lookback;
    rt.loaded_lookback = lookback;
    rt.loading = false;
    rt.replay = replay;
    if rt.mode == "live" {
        if wants_databento_live(&rt) {
            rt.source = "databento".into();
            if rt.live_feed == "idle" {
                rt.live_feed = "connecting".into();
            }
        } else {
            rt.source = "sample".into();
            rt.live_feed = "simulated".into();
        }
        refresh_live_note(&mut rt);
    } else {
        rt.source = source.to_string();
        rt.note = note;
    }
    rt.progress = LoadProgress {
        cache_hit,
        ..LoadProgress::idle(symbol, &lookback.label(), source)
    };
    refresh_prices(&mut rt);
    drop(rt);
    broadcast_snapshot(state).await;
    Ok(())
}

async fn publish(state: &AppState, symbol: &str, lookback: Lookback, stage: &str, done: u32, total: u32) {
    let progress = LoadProgress::loading(symbol, &lookback.label(), stage, done, total);
    state
        .loads
        .publish(symbol, &lookback.label(), progress.clone())
        .await;
    let mut rt = state.inner.write().await;
    rt.loading = true;
    rt.source = "loading".into();
    rt.progress = progress;
    rt.note = format_progress_note(&rt.progress);
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| client_ws(socket, state))
}

fn ws_payload_symbol(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    value
        .get("symbol")
        .and_then(|s| s.as_str())
        .map(|s| s.to_string())
}

async fn client_ws(socket: WebSocket, state: AppState) {
    let (mut sink, mut stream) = socket.split();
    let mut rx = state.tx.subscribe();
    let mut symbol = DEFAULT_SYMBOL.to_string();
    if let Ok(text) = current_payload(&state, &symbol).await {
        let _ = sink.send(Message::Text(text.into())).await;
    }
    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Ok(text) => {
                        if ws_payload_symbol(&text).is_some_and(|s| s != symbol) {
                            continue;
                        }
                        if sink.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if let Ok(text) = current_payload(&state, &symbol).await {
                            if sink.send(Message::Text(text.into())).await.is_err() {
                                break;
                            }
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
                            if let Some(next) = v.get("symbol").and_then(|s| s.as_str()) {
                                symbol = next.to_string();
                                if let Ok(payload) = current_payload(&state, &symbol).await {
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
    Ok(envelope_json(&mut rt, symbol, true))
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

#[cfg(test)]
mod tests {
    use super::ws_payload_symbol;

    #[test]
    fn ws_payload_symbol_reads_envelope_root_not_nested_contract() {
        let payload = r#"{"data":{"options_flow":[{"symbol":"ESZ6 C6350"}],"root":"ES"},"symbol":"ES","type":"delta"}"#;
        assert_eq!(ws_payload_symbol(payload).as_deref(), Some("ES"));
        let nq = r#"{"symbol":"NQ","type":"snapshot","data":{"symbol":"NQZ6"}}"#;
        assert_eq!(ws_payload_symbol(nq).as_deref(), Some("NQ"));
    }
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
