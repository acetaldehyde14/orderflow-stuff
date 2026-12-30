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

use tower_http::services::{ServeDir, ServeFile};

use crate::cache::{CacheConfig, DiskCache};
use crate::history::{
    candle_limit_for, clamp_candles, globex_history_window, lookback_start_ns, resolve_lookback,
    Lookback, DEFAULT_VISIBLE_BARS, MAX_CANDLES,
};
use crate::ingest::{
    api_key_present, is_mbp10_unauthorized, live_depth_from_env, live_depth_schema,
    live_reconnect_backoff, live_schemas, load_dbn_files, load_sample, simulated_live_batch,
    stream_historical_bundle, LiveFeed,
};
use crate::live_delta::{init_cursor, snapshot_message, EnvelopeMeta, LiveCursor};
use crate::live_merge::{history_timestamp, Journal, LiveWatermark};
use crate::loader::{LoadCoordinator, LoadProgress, RangeLru};

const RANGE_LRU_CAP: usize = 2;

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
    // Coalescible wake-ups only. Each connection tracks its own root and offsets.
    tx: broadcast::Sender<()>,
    control: Arc<Mutex<()>>,
    loads: Arc<LoadCoordinator>,
}

struct LoadedRange {
    history: AnalyticsEngine,
    live: Option<AnalyticsEngine>,
    lookback: Lookback,
    source: String,
    note: String,
    warning: Option<String>,
    cache_hit: bool,
    generation: u64,
    end: u64,
    complete: bool,
}
impl LoadedRange {
    fn view(&self) -> &AnalyticsEngine {
        self.live.as_ref().unwrap_or(&self.history)
    }
}

struct Runtime {
    ranges: RangeLru<LoadedRange>,
    // Terminal errors for (native bar seconds, lookback hours). Passive REST
    // polls and WebSocket wake-ups must not initiate another paid fetch.
    failed_ranges: HashMap<(u32, u32), String>,
    journal: Journal,
    generation: u64,
    mode: String,
    source: String,
    live_seq: u64,
    sim_clock: u64,
    live_feed: String,
    live_error: Option<String>,
    last_live_recv: Option<Instant>,
    live_watermark: LiveWatermark,
    live_mbp1: bool,
    live_resubscribe: bool,
    live_catchup_from: Option<u64>,
    live_session_gen: u64,
    staging: Option<(u32, LoadedRange)>,
    staging_published_at: Option<Instant>,
    es_px: f64,
    nq_px: f64,
    note: String,
    lookback: Lookback,
    bar_secs: u32,
    loading: bool,
    progress: LoadProgress,
    cache: DiskCache,
    dbn: Vec<PathBuf>,
    force_sample: bool,
}

impl Runtime {
    fn current(&self) -> Option<&LoadedRange> {
        self.ranges.peek(native_bar_secs(self.bar_secs))
    }
    fn ready(&self, native: u32, range: Lookback) -> Option<&LoadedRange> {
        self.ranges
            .peek(native)
            .filter(|v| v.complete && v.lookback.hours >= range.hours)
    }
    fn has_complete_history(&self) -> bool {
        self.ranges.values().any(|view| view.complete)
    }

    fn update_feed(&mut self) {
        self.live_error = None;
        self.last_live_recv = None;
        self.live_feed = match (self.mode.as_str(), self.source.as_str()) {
            ("historical", _) | (_, "dbn") => "idle",
            (_, "sample") => "simulated",
            _ => "connecting",
        }
        .into();
        refresh_live_note(self);
    }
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
    retry: Option<bool>,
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

#[derive(Deserialize)]
struct OrderFlowQuery {
    symbol: Option<String>,
    depth: Option<usize>,
    trades: Option<usize>,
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
        .route("/api/orderflow", get(order_flow))
        .route("/api/ws", get(ws_handler))
        .route_service("/", ServeFile::new(index))
        .fallback_service(ServeDir::new(static_dir))
        .layer(CompressionLayer::new())
        .layer(axum::middleware::from_fn(check_origin))
        .with_state(state);

    tracing::info!("Flowline listening on http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

fn empty_runtime(opts: &ServeOptions) -> Runtime {
    Runtime {
        ranges: RangeLru::new(RANGE_LRU_CAP),
        failed_ranges: HashMap::new(),
        journal: Journal::default(),
        generation: 0,
        mode: "live".into(),
        source: "loading".into(),
        live_seq: 0,
        sim_clock: 0,
        live_feed: "connecting".into(),
        live_error: None,
        last_live_recv: None,
        live_watermark: LiveWatermark::default(),
        live_mbp1: live_depth_from_env(),
        live_resubscribe: false,
        live_catchup_from: None,
        live_session_gen: 0,
        staging: None,
        staging_published_at: None,
        es_px: 6125.,
        nq_px: 22140.,
        note: "Starting Flowline…".into(),
        lookback: opts.lookback,
        bar_secs: DEFAULT_BAR_SECS,
        loading: true,
        progress: LoadProgress::loading(DEFAULT_SYMBOL, &opts.lookback.label(), "startup", 0, 1),
        cache: DiskCache::new(opts.cache.clone()),
        dbn: opts.dbn.clone(),
        force_sample: opts.force_sample,
    }
}

fn spawn_bootstrap(state: AppState, opts: ServeOptions) {
    tokio::spawn(async move {
        if let Err(err) = ensure_range(
            &state,
            DEFAULT_SYMBOL,
            opts.lookback,
            DEFAULT_BAR_SECS,
            false,
            true,
        )
        .await
        {
            tracing::warn!("background bootstrap failed: {err:#}");
        }
    });
}

async fn check_origin(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let headers = req.headers();
    let host = headers
        .get("host")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let foreign = headers.get("origin").is_some_and(|o| {
        o.to_str()
            .ok()
            .and_then(|s| s.split_once("://"))
            .is_none_or(|(_, origin)| origin != host)
    }) || headers
        .get("sec-fetch-site")
        .is_some_and(|site| site == "cross-site");
    let remote_allowed = std::env::var("FLOWLINE_ALLOW_REMOTE").as_deref() == Ok("1");
    if req.uri().path().starts_with("/api/")
        && (foreign || (!peer.ip().is_loopback() && !remote_allowed))
    {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

async fn maybe_simulate_delay() {
    if let Ok(ms) = std::env::var("FLOWLINE_SIMULATE_FETCH_MS") {
        if let Ok(ms) = ms.parse::<u64>() {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
    }
}

fn snapshot_for(
    engine: &AnalyticsEngine,
    symbol: &str,
    range: Lookback,
    bar_secs: u32,
    limit: usize,
) -> Option<Snapshot> {
    let native = engine.config().bar_secs;
    let factor = usize::try_from(bar_secs / native).ok()?;
    if factor == 0 || bar_secs % native != 0 {
        return None;
    }
    let fetch = limit
        .saturating_mul(factor)
        .saturating_add(factor)
        .min(MAX_CANDLES);
    let mut snap = engine.snapshot(symbol, fetch)?;
    let raw_start = lookback_start_ns(snap.last_ts, range);
    let bar_ns = u64::from(bar_secs.max(1)) * 1_000_000_000;
    let start = flow_core::candles::bucket_start_ns(raw_start, bar_ns);
    snap.candles.retain(|c| c.start_ns >= start);
    snap.sweeps.retain(|e| e.ts_event >= start);
    snap.absorptions.retain(|e| e.ts_event >= start);
    snap.sweep_absorptions
        .retain(|e| e.ts_event >= start || e.zone_end_ns.is_none_or(|end| end >= start));
    snap.big_trades.retain(|e| e.ts_event >= start);
    snap.options_flow.retain(|e| e.ts_event >= start);
    snap.confluence.retain(|e| e.ts_event >= start);
    if factor > 1 {
        snap.candles = aggregate_candles(&snap.candles, bar_secs);
    }
    if snap.candles.len() > limit {
        snap.candles = snap.candles.split_off(snap.candles.len() - limit);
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
    rt.mode == "live"
        && matches!(rt.source.as_str(), "databento" | "cache" | "loading")
        && api_key_present()
        && !rt.force_sample
        && rt.dbn.is_empty()
}

fn live_replay_start(rt: &Runtime) -> Option<OffsetDateTime> {
    let ts = if let Some(start) = rt.live_catchup_from {
        start
    } else if let Some(start) = rt.live_watermark.replay_start() {
        start
    } else {
        rt.ranges.values().map(|view| view.end).min()?
    };
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ts)).ok()
}

fn collapse_live_books(rt: &mut Runtime) {
    for view in rt.ranges.values_mut() {
        if let Some(engine) = view.live.as_mut() {
            engine.collapse_books_to_l1();
        }
        view.history.collapse_books_to_l1();
    }
}

fn live_age_ms(rt: &Runtime) -> Option<u64> {
    rt.last_live_recv.map(|at| at.elapsed().as_millis() as u64)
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
                "LIVE · simulated tick stream on the built-in sample. No DATABENTO_API_KEY is set."
                    .into()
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
                let resubscribe = {
                    let mut rt = state.inner.write().await;
                    let flag = rt.live_resubscribe;
                    rt.live_resubscribe = false;
                    flag
                };
                if resubscribe {
                    databento = None;
                }
                if databento.is_none() {
                    {
                        let mut rt = state.inner.write().await;

                        rt.live_feed = "connecting".into();
                        rt.live_error = None;
                        refresh_live_note(&mut rt);
                    }
                    let _ = state.tx.send(());
                    let depth = live_depth_schema(use_mbp1);
                    let session_gen = state.inner.read().await.live_session_gen;
                    match LiveFeed::connect(
                        "GLBX.MDP3",
                        &[
                            "ES.FUT".into(),
                            "NQ.FUT".into(),
                            "ES.OPT".into(),
                            "NQ.OPT".into(),
                        ],
                        &live_schemas(depth),
                        {
                            let rt = state.inner.read().await;
                            live_replay_start(&rt)
                        },
                    )
                    .await
                    {
                        Ok(feed) => {
                            let mut rt = state.inner.write().await;
                            if rt.live_session_gen != session_gen {
                                continue;
                            }
                            databento = Some(feed);
                            rt.live_watermark.begin_replay();
                            rt.live_catchup_from = None;
                            if use_mbp1 {
                                rt.live_mbp1 = true;
                                collapse_live_books(&mut rt);
                            }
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
                                let mut rt = state.inner.write().await;
                                rt.live_mbp1 = true;
                                continue;
                            }
                            let mut rt = state.inner.write().await;
                            rt.live_feed = "error".into();
                            rt.live_error = Some(message);
                            refresh_live_note(&mut rt);
                            drop(rt);
                            let _ = state.tx.send(());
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
                            let drain_until =
                                tokio::time::Instant::now() + Duration::from_millis(20);
                            while tokio::time::Instant::now() < drain_until {
                                match tokio::time::timeout(
                                    Duration::from_millis(1),
                                    feed.next_event(),
                                )
                                .await
                                {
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
                        if !wants_databento_live(&rt) {
                            databento = None;
                            continue;
                        }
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
                        let mut rt = state.inner.write().await;
                        rt.live_mbp1 = true;
                    } else {
                        let mut rt = state.inner.write().await;
                        rt.live_feed = "error".into();
                        rt.live_error = Some(message);
                        refresh_live_note(&mut rt);
                        drop(rt);
                        let _ = state.tx.send(());
                        tokio::time::sleep(live_reconnect_backoff(reconnect_failures)).await;
                        reconnect_failures = reconnect_failures.saturating_add(1);
                    }
                }
                if last_broadcast.elapsed() >= Duration::from_millis(50) {
                    let _ = state.tx.send(());
                    last_broadcast = Instant::now();
                }
            } else {
                databento = None;
                {
                    let mut rt = state.inner.write().await;
                    if rt.mode != "live" || rt.source != "sample" {
                        drop(rt);
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                    rt.live_seq += 1;
                    rt.sim_clock += 350_000_000;
                    let now = rt.sim_clock;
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
                let _ = state.tx.send(());
                tokio::time::sleep(Duration::from_millis(350)).await;
            }
        }
    });
}

async fn apply_events(state: &AppState, events: &[MarketEvent]) {
    let mut rt = state.inner.write().await;
    if !wants_databento_live(&rt) || rt.live_resubscribe {
        return;
    }
    apply_live_batch(&mut rt, events);
    refresh_prices(&mut rt);
    rt.last_live_recv = Some(Instant::now());
}

fn apply_live_batch(rt: &mut Runtime, events: &[MarketEvent]) {
    let min_end = rt
        .ranges
        .values()
        .filter(|view| view.live.is_some())
        .map(|view| view.end)
        .min()
        .unwrap_or(0);
    let mut accepted = vec![false; events.len()];
    for (index, event) in events.iter().enumerate() {
        if matches!(
            event,
            MarketEvent::Definition(_) | MarketEvent::DefinitionDelete { .. }
        ) {
            accepted[index] = true;
            continue;
        }
        if history_timestamp(event) < min_end || rt.live_watermark.should_skip(event) {
            continue;
        }
        accepted[index] = true;
        rt.live_watermark.observe(event);
    }
    let kept: Vec<_> = events
        .iter()
        .zip(accepted.iter())
        .filter(|(_, keep)| **keep)
        .map(|(event, _)| event.clone())
        .collect();
    rt.journal.record(&kept);
    for view in rt.ranges.values_mut() {
        if let Some(engine) = &mut view.live {
            for (event, keep) in events.iter().zip(accepted.iter()) {
                if *keep
                    && (matches!(
                        event,
                        MarketEvent::Definition(_) | MarketEvent::DefinitionDelete { .. }
                    ) || history_timestamp(event) >= view.end)
                {
                    engine.on_event(event);
                }
            }
        }
    }
}

fn refresh_prices(rt: &mut Runtime) {
    if let Some(view) = rt.current() {
        let engine = view.view();
        let (es, nq) = (engine.last_price_for("ES"), engine.last_price_for("NQ"));
        rt.es_px = es.unwrap_or(rt.es_px);
        rt.nq_px = nq.unwrap_or(rt.nq_px);
    }
}

fn envelope_meta(rt: &Runtime, native: u32, range: Lookback) -> EnvelopeMeta {
    let view = rt.ready(native, range);
    let failure = rt.failed_ranges.get(&(native, range.hours));
    let loading = failure.is_none() && (rt.loading || (view.is_none() && rt.staging.is_some()));
    let note = if loading {
        rt.progress.progress_stage.clone()
    } else if rt.mode == "live" && rt.source != "dbn" {
        rt.note.clone()
    } else {
        view.map_or_else(|| rt.note.clone(), |v| v.note.clone())
    };
    EnvelopeMeta {
        generation: view.map_or(rt.generation, |v| v.generation),
        native_bar_secs: native,
        mode: rt.mode.clone(),
        source: view.map_or_else(|| rt.source.clone(), |v| v.source.clone()),
        note,
        range: range.label(),
        loading,
        progress_stage: rt.progress.progress_stage.clone(),
        chunks_completed: rt.progress.chunks_completed,
        chunks_total: rt.progress.chunks_total,
        cache_hit: view.is_some_and(|v| v.cache_hit),
        cache_enabled: rt.cache.enabled(),
        error: failure
            .cloned()
            .or_else(|| view.and_then(|v| v.warning.clone())),
        visible_bars: DEFAULT_VISIBLE_BARS,
        live_feed: rt.live_feed.clone(),
        live_error: rt.live_error.clone(),
        last_live_age_ms: live_age_ms(rt),
    }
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
        symbols: rt.current().map(|v| v.view().roots()).unwrap_or_default(),
        last_ts: rt.current().map_or(0, |v| v.view().last_ts()),
        range: rt.lookback.label(),
        loading: rt.loading,
        candle_limit: candle_limit_for(rt.lookback, rt.bar_secs),
        progress_stage: rt.progress.progress_stage.clone(),
        chunks_completed: rt.progress.chunks_completed,
        chunks_total: rt.progress.chunks_total,
        cache_hit: rt.progress.cache_hit,
        cache_enabled: rt.cache.enabled(),
        cache_dir: rt.cache.dir().display().to_string(),
        error: rt
            .progress
            .error
            .clone()
            .or_else(|| rt.current().and_then(|v| v.warning.clone())),
        live_feed: rt.live_feed.clone(),
        live_error: rt.live_error.clone(),
        last_live_age_ms: live_age_ms(&rt),
        loads,
    })
}

async fn snapshot(
    State(state): State<AppState>,
    Query(q): Query<SnapshotQuery>,
) -> impl IntoResponse {
    request_view(&state, q, false).await
}

async fn history(
    State(state): State<AppState>,
    Query(q): Query<SnapshotQuery>,
) -> impl IntoResponse {
    request_view(&state, q, true).await
}

fn failure(error: impl std::fmt::Display) -> axum::response::Response {
    (
        axum::http::StatusCode::BAD_GATEWAY,
        Json(serde_json::json!({"error":error.to_string()})),
    )
        .into_response()
}

async fn request_view(state: &AppState, q: SnapshotQuery, wait: bool) -> axum::response::Response {
    let symbol = q
        .symbol
        .unwrap_or_else(|| DEFAULT_SYMBOL.into())
        .to_uppercase();
    let range = if q.range.is_some() || q.lookback_hours.is_some() {
        resolve_lookback(q.range.as_deref(), q.lookback_hours)
    } else {
        state.inner.read().await.lookback
    };
    let width = parse_requested_bar_secs(q.bar_secs.as_deref()).unwrap_or(DEFAULT_BAR_SECS);
    let refresh = q.refresh.unwrap_or(false) || q.cache == Some(false);
    let native = native_bar_secs(width);
    if refresh || wait || q.retry.unwrap_or(false) {
        state
            .inner
            .write()
            .await
            .failed_ranges
            .remove(&(native, range.hours));
    }
    if let Err(e) = ensure_range(state, &symbol, range, native, refresh, wait || refresh).await {
        return failure(e);
    }
    let limit = q
        .candles
        .map(|n| clamp_candles(Some(n), range))
        .unwrap_or_else(|| candle_limit_for(range, width));
    snapshot_response(state, &symbol, range, width, limit).await
}

async fn set_mode(State(state): State<AppState>, Json(body): Json<ModeBody>) -> impl IntoResponse {
    if !matches!(body.mode.as_str(), "live" | "historical") {
        return axum::http::StatusCode::BAD_REQUEST.into_response();
    }
    let _guard = state.control.lock().await;
    let (range, width) = {
        let mut rt = state.inner.write().await;
        if rt.mode != body.mode {
            rt.mode = body.mode;
            rt.journal = Journal::default();
            rt.live_watermark.reset();
            rt.live_seq = 0;
            rt.generation += 1;
            let generation = rt.generation;
            let live = rt.mode == "live" && rt.source != "dbn";
            for view in rt.ranges.values_mut() {
                view.generation = generation;
                view.live = live.then(|| view.history.clone());
            }
            if let Some(view) = rt.current() {
                let (note, end) = (view.note.clone(), view.end);
                rt.note = note;
                rt.sim_clock = end;
            }
            refresh_prices(&mut rt);
            rt.update_feed();
        }
        (rt.lookback, rt.bar_secs)
    };
    let _ = state.tx.send(());
    let symbol = body.symbol.unwrap_or_else(|| DEFAULT_SYMBOL.into());
    snapshot_response(
        &state,
        &symbol,
        range,
        width,
        candle_limit_for(range, width),
    )
    .await
}

#[derive(Serialize)]
struct ResponseBody {
    #[serde(flatten)]
    meta: EnvelopeMeta,
    bar_secs: u32,
    schema_version: u32,
    snapshot: Option<Snapshot>,
}

async fn snapshot_response(
    state: &AppState,
    symbol: &str,
    range: Lookback,
    width: u32,
    limit: usize,
) -> axum::response::Response {
    let native = native_bar_secs(width);
    let (meta, snapshot) = {
        let rt = state.inner.read().await;
        let snapshot = rt
            .ready(native, range)
            .or_else(|| {
                rt.staging.as_ref().and_then(|(staged_native, view)| {
                    (*staged_native == native && view.lookback.hours >= range.hours).then_some(view)
                })
            })
            .and_then(|v| snapshot_for(v.view(), symbol, range, width, limit));
        (envelope_meta(&rt, native, range), snapshot)
    };
    if snapshot.is_none() && !meta.loading {
        if let Some(err) = meta.error {
            return failure(err);
        }
        return (
            axum::http::StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":format!("unknown symbol {symbol}")})),
        )
            .into_response();
    }
    Json(ResponseBody {
        meta,
        bar_secs: width,
        schema_version: flow_core::FOOTPRINT_SCHEMA_VERSION,
        snapshot,
    })
    .into_response()
}

async fn cache_status(State(state): State<AppState>) -> impl IntoResponse {
    let rt = state.inner.read().await;
    Json(serde_json::json!({
        "enabled": rt.cache.enabled(),
        "dir": rt.cache.dir().display().to_string(),
        "ttl_secs": rt.cache.config().ttl_secs,
    }))
}

async fn order_flow(
    State(state): State<AppState>,
    Query(q): Query<OrderFlowQuery>,
) -> impl IntoResponse {
    let symbol = q
        .symbol
        .unwrap_or_else(|| DEFAULT_SYMBOL.into())
        .to_uppercase();
    let depth = q.depth.unwrap_or(10).clamp(1, 50);
    let trades = q.trades.unwrap_or(100).clamp(0, 200);
    let body = {
        let rt = state.inner.read().await;
        if rt.loading && rt.current().is_none() {
            return (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error":"loading"})),
            )
                .into_response();
        }
        let Some(view) = rt.current() else {
            return (
                axum::http::StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error":format!("unknown symbol {symbol}")})),
            )
                .into_response();
        };
        view.view().order_flow(&symbol, depth, trades)
    };
    match body {
        Some(body) => Json(body).into_response(),
        None => (
            axum::http::StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":format!("unknown symbol {symbol}")})),
        )
            .into_response(),
    }
}

async fn cache_control(
    State(state): State<AppState>,
    Json(body): Json<CacheBody>,
) -> impl IntoResponse {
    let _guard = state.control.lock().await;
    let cache = state.inner.read().await.cache.clone();
    let cleared = if body.clear.unwrap_or(false) {
        match tokio::task::spawn_blocking(move || cache.clear()).await {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return failure(e),
            Err(e) => return failure(e),
        }
    } else {
        0
    };
    let mut rt = state.inner.write().await;
    if let Some(enabled) = body.enabled {
        rt.cache.set_enabled(enabled);
    }
    Json(serde_json::json!({"enabled":rt.cache.enabled(),"dir":rt.cache.dir().display().to_string(),"cleared":cleared})).into_response()
}

async fn ensure_range(
    state: &AppState,
    symbol: &str,
    range: Lookback,
    native: u32,
    refresh: bool,
    wait: bool,
) -> Result<()> {
    let range = range.clamp();
    let key = format!("{}-{native}-{refresh}", range.label());
    let initial = LoadProgress::loading(symbol, &range.label(), "queued", 0, 1);
    {
        let mut rt = state.inner.write().await;
        if !refresh && rt.ready(native, range).is_some() {
            rt.ranges.touch_if_present(native);
            rt.lookback = range;
            rt.bar_secs = native;
            return Ok(());
        }
        if let Some(error) = rt.failed_ranges.get(&(native, range.hours)) {
            anyhow::bail!("{error}");
        }
    }
    let (mut rx, started) = state.loads.join_or_start("*", &key, initial.clone()).await;
    if started {
        let mut rt = state.inner.write().await;
        if !rt.loading {
            rt.loading = true;
            rt.progress = initial;
        }
    }
    if started {
        let state = state.clone();
        let symbol = symbol.to_owned();
        tokio::spawn(async move {
            // Serialize publication and mode changes. Live ingestion continues while building.
            let _guard = state.control.lock().await;
            let result = if !refresh && state.inner.read().await.ready(native, range).is_some() {
                Ok(())
            } else {
                load_range(&state, &symbol, range, native, refresh, &key).await
            };
            {
                let mut rt = state.inner.write().await;
                rt.loading = false;
                rt.staging = None;
                rt.staging_published_at = None;
                if let Err(e) = result {
                    rt.progress = LoadProgress::idle(&symbol, &range.label(), &rt.source);
                    let message = format!("{e:#}");
                    rt.progress.error = Some(message.clone());
                    if rt.ready(native, range).is_none() {
                        rt.failed_ranges.insert((native, range.hours), message);
                    }
                    if !rt.has_complete_history() {
                        rt.source = "error".into();
                    }
                }
                let progress = rt.progress.clone();
                state.loads.finish("*", &key, progress).await;
            };
            let _ = state.tx.send(());
        });
    }
    if wait {
        loop {
            let p = rx.borrow_and_update().clone();
            if !p.loading {
                if let Some(err) = p.error {
                    anyhow::bail!(err);
                }
                break;
            }
            rx.changed().await.context("load cancelled")?;
        }
    }
    Ok(())
}

async fn load_range(
    state: &AppState,
    symbol: &str,
    range: Lookback,
    native: u32,
    refresh: bool,
    key: &str,
) -> Result<()> {
    let (dbn, force_sample, mut cache) = {
        let mut rt = state.inner.write().await;
        rt.loading = true;
        rt.progress = LoadProgress::loading(symbol, &range.label(), "starting", 0, 1);
        (rt.dbn.clone(), rt.force_sample, rt.cache.clone())
    };
    maybe_simulate_delay().await;
    if refresh {
        cache.set_enabled(false);
    }
    let mut warning = None;
    let mut hit = false;
    let mut source = "sample";
    let mut note = "Built-in ES/NQ sample tape.".to_string();
    let mut end = 0;
    let mut history = AnalyticsEngine::new(engine_config(native));
    let mut coverage_range = range;
    let had_complete = state.inner.read().await.has_complete_history();
    if !dbn.is_empty() {
        source = "dbn";
        note = format!("Replayed {} local DBN file(s).", dbn.len());
        history = tokio::task::spawn_blocking(move || -> Result<_> {
            history.on_events(&load_dbn_files(&dbn)?);
            Ok(history)
        })
        .await??;
        anyhow::ensure!(
            history
                .roots()
                .iter()
                .any(|r| history.last_price_for(r).is_some()),
            "DBN replay contains no usable futures trades"
        );
        coverage_range = Lookback::days(7);
    } else if !force_sample && api_key_present() {
        let (a, b) = globex_history_window(OffsetDateTime::now_utc(), range);
        let (a, b) = crate::ingest::clamp_historical_window("GLBX.MDP3", a, b).await;
        state.loads.fetches.bump();
        // Both roots share one ordered window, including the same exclusive
        // watermark. An options failure is never cached as a complete schema.
        let result = stream_historical_bundle(
            "GLBX.MDP3",
            &["ES".into(), "NQ".into()],
            a,
            b,
            Some(&cache),
            |chunk, done, total| {
                tokio::task::block_in_place(|| history.on_events(&chunk));
                let progress =
                    LoadProgress::loading(symbol, &range.label(), "databento", done, total);
                if let Ok(mut rt) = state.inner.try_write() {
                    rt.progress = progress.clone();
                    // Show candles from the chunks already ingested instead of
                    // waiting for the rest of the lookback.
                    let due = rt
                        .staging_published_at
                        .is_none_or(|at| at.elapsed() >= Duration::from_secs(1));
                    if due
                        && history.last_price_for(&symbol).is_some()
                        && rt.ready(native, range).is_none()
                    {
                        let end = history.last_ts();
                        let generation = rt.generation;
                        rt.staging = Some((
                            native,
                            LoadedRange {
                                history: history.clone(),
                                live: None,
                                lookback: range,
                                source: "databento".into(),
                                note: format!(
                                    "Loading {} history ({done}/{total} chunks)…",
                                    range.label()
                                ),
                                warning: None,
                                cache_hit: false,
                                generation,
                                end,
                                complete: false,
                            },
                        ));
                        rt.staging_published_at = Some(Instant::now());
                    }
                }
                let loads = state.loads.clone();
                let key = key.to_owned();
                tokio::spawn(async move {
                    loads.publish("*", &key, progress).await;
                });
                Ok(())
            },
        )
        .await
        .and_then(|c| {
            anyhow::ensure!(
                history.last_price_for(symbol).is_some(),
                "no usable {symbol} futures trades"
            );
            Ok(c)
        });
        match result {
            Ok(mut c) => {
                end = u64::try_from(c.end.unix_timestamp_nanos())?;
                let mut incomplete = c.end < b;
                for root in ["NQ", "ES"] {
                    if history.last_price_for(root).is_none() {
                        incomplete = true;
                        c.warnings.push(format!("{root} history unavailable"));
                    }
                }
                if !c.warnings.is_empty() {
                    warning = Some(c.warnings.join(". "));
                    anyhow::ensure!(
                        !had_complete || !incomplete,
                        "Incomplete reload. Keeping previous data. {}",
                        warning.as_deref().unwrap_or_default()
                    );
                }
                hit = c.cache_hit;
                source = if hit { "cache" } else { "databento" };
                note = format!(
                    "Loaded {} of GLBX.MDP3 history from {source}.",
                    range.label()
                );
            }
            Err(e) => {
                anyhow::ensure!(
                    !had_complete,
                    "History reload failed. Keeping previous data. {e:#}"
                );
                warning = Some(format!(
                    "Databento history failed ({e}). Using sample data."
                ));
                history = AnalyticsEngine::new(engine_config(native));
                source = "sample";
            }
        }
    }
    if source == "sample" {
        (history, end) = tokio::task::spawn_blocking(move || {
            let tape = load_sample();
            history.on_events(&tape.events);
            (history, tape.end_ns)
        })
        .await?;
        coverage_range = Lookback::days(7);
    }
    let live_mode = state.inner.read().await.mode == "live" && source != "dbn";
    let mut live = live_mode.then(|| history.clone());
    let mut rt = state.inner.write().await;
    let source_changed = rt.source != source
        && !matches!(
            (rt.source.as_str(), source),
            ("databento", "cache")
                | ("cache", "databento")
                | ("loading", "databento")
                | ("loading", "cache")
        );
    if source_changed {
        rt.journal = Journal::default();
        rt.ranges = RangeLru::new(RANGE_LRU_CAP);
        rt.sim_clock = end;
        rt.live_seq = 0;
        rt.live_watermark.reset();
    }
    let catch_up = live.is_some() && matches!(source, "databento" | "cache");
    if catch_up {
        // The live session may have started before this history end was known.
        // Rebuild every live engine from its history and replay from the oldest end.
        live = Some(history.clone());
        rt.journal = Journal::default();
        rt.live_watermark.reset();
        let replay_from = rt
            .ranges
            .values()
            .map(|view| view.end)
            .min()
            .unwrap_or(end)
            .min(end);
        rt.live_catchup_from = Some(replay_from);
        rt.live_resubscribe = true;
        rt.live_session_gen = rt.live_session_gen.saturating_add(1);
        for view in rt.ranges.values_mut() {
            view.live = Some(view.history.clone());
        }
    } else if let Some(engine) = live.as_mut() {
        rt.journal.replay(engine, end)?;
        let replayed: Vec<_> = rt.journal.events_since(end).cloned().collect();
        for event in &replayed {
            rt.live_watermark.observe(event);
        }
    }
    if rt.live_mbp1 {
        if let Some(engine) = live.as_mut() {
            engine.collapse_books_to_l1();
        }
        history.collapse_books_to_l1();
    }
    rt.staging = None;
    rt.staging_published_at = None;
    rt.failed_ranges
        .retain(|&(bar, hours), _| bar != native || hours > coverage_range.hours);
    rt.generation += 1;
    let generation = rt.generation;
    rt.ranges.insert(
        native,
        LoadedRange {
            history,
            live,
            source: source.into(),
            note: note.clone(),
            warning,
            lookback: coverage_range,
            cache_hit: hit,
            generation,
            end,
            complete: true,
        },
    );
    rt.bar_secs = native;
    rt.lookback = range;
    rt.source = source.into();
    rt.note = note;
    rt.progress = LoadProgress {
        cache_hit: hit,
        ..LoadProgress::idle(symbol, &range.label(), source)
    };
    if source_changed {
        rt.update_feed();
    } else {
        refresh_live_note(&mut rt);
    }
    refresh_prices(&mut rt);
    Ok(())
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| client_ws(socket, state))
}

async fn client_ws(socket: WebSocket, state: AppState) {
    let (mut sink, mut stream) = socket.split();
    let mut rx = state.tx.subscribe();
    let mut symbol = DEFAULT_SYMBOL.to_owned();
    let (mut range, mut native) = {
        let rt = state.inner.read().await;
        (rt.lookback, rt.bar_secs)
    };
    let mut cursor: Option<LiveCursor> = None;
    let mut full = true;
    let mut seq = 0;
    loop {
        if !full {
            tokio::select! {
                msg=rx.recv()=>match msg{
                    Err(broadcast::error::RecvError::Closed)=>break,
                    Err(broadcast::error::RecvError::Lagged(_))=>full=true,
                    Ok(())=>{}
                },
                incoming=stream.next()=>match incoming{
                    Some(Ok(Message::Text(text)))=>{
                        let Ok(q)=serde_json::from_str::<SnapshotQuery>(&text) else{continue};
                        if let Some(s)=q.symbol{symbol=s.to_uppercase();}
                        if q.range.is_some()||q.lookback_hours.is_some(){range=resolve_lookback(q.range.as_deref(),q.lookback_hours);}
                        if let Some(w)=parse_requested_bar_secs(q.bar_secs.as_deref()){native=native_bar_secs(w);}
                        full=true;
                    }
                    Some(Ok(Message::Close(_)))|None|Some(Err(_))=>break,
                    _=>continue,
                }
            }
        }
        let needs_load = {
            let rt = state.inner.read().await;
            rt.ready(native, range).is_none()
                && rt.staging.is_none()
                && !rt.failed_ranges.contains_key(&(native, range.hours))
        };
        if needs_load {
            let _ = ensure_range(&state, &symbol, range, native, false, false).await;
        }
        let rt = state.inner.read().await;
        let meta = envelope_meta(&rt, native, range);
        let view = rt.ready(native, range).or_else(|| {
            rt.staging.as_ref().and_then(|(staged_native, view)| {
                (*staged_native == native && view.lookback.hours >= range.hours).then_some(view)
            })
        });
        let Some(view) = view else {
            drop(rt);
            if full || cursor.is_some() || meta.error.is_some() {
                let mut body = serde_json::json!(meta);
                body["type"] = "snapshot".into();
                body["symbol"] = symbol.clone().into();
                body["data"] = serde_json::Value::Null;
                if sink
                    .send(Message::Text(body.to_string().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            cursor = None;
            full = false;
            continue;
        };
        let now = Instant::now();
        let engine = view.view();
        if !full {
            if let Some(prev) = cursor.as_mut() {
                if let Some(head) = prev.head(engine, &symbol, now) {
                    if !prev.needs_snapshot(&head, &meta) {
                        drop(rt);
                        if let Some(payload) = prev.delta(head, &meta, now) {
                            seq = prev.seq;
                            if sink.send(Message::Text(payload.into())).await.is_err() {
                                break;
                            }
                        }
                        continue;
                    }
                }
            }
        }
        full = false;
        let Some(snap) = snapshot_for(
            engine,
            &symbol,
            range,
            native,
            candle_limit_for(range, native),
        ) else {
            let mut body = serde_json::json!(meta);
            body["type"] = "snapshot".into();
            body["symbol"] = symbol.clone().into();
            body["data"] = serde_json::Value::Null;
            body["error"] = format!("unknown symbol {symbol}").into();
            drop(rt);
            if sink
                .send(Message::Text(body.to_string().into()))
                .await
                .is_err()
            {
                break;
            }
            full = false;
            continue;
        };
        seq += 1;
        cursor = init_cursor(engine, &symbol, seq, now, &meta);
        drop(rt);
        if let Some(c) = cursor.as_mut() {
            c.seed_heavy(&snap);
        }
        let payload = snapshot_message(&meta, &snap, seq);
        if sink.send(Message::Text(payload.into())).await.is_err() {
            break;
        }
    }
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
    if !dbn.is_empty() {
        engine.on_events(&load_dbn_files(&dbn)?);
    } else if !sample && api_key_present() {
        let end_raw = parse_time(end.as_deref())?.unwrap_or_else(OffsetDateTime::now_utc);
        let end_ts = if end.is_some() {
            end_raw
        } else {
            crate::history::snap_globex_end(end_raw)
        };
        let start_ts = parse_time(start.as_deref())?
            .unwrap_or(end_ts - time::Duration::hours(i64::from(lookback.clamp().hours)));
        anyhow::ensure!(start_ts < end_ts, "start must be earlier than end");
        let (a, b) = crate::ingest::clamp_historical_window(&dataset, start_ts, end_ts).await;
        anyhow::ensure!(
            end.is_none() || b == end_ts,
            "explicit end exceeds available history"
        );
        let coverage = stream_historical_bundle(
            &dataset,
            std::slice::from_ref(&symbol),
            a,
            b,
            None,
            |chunk, _, _| {
                engine.on_events(&chunk);
                Ok(())
            },
        )
        .await?;
        anyhow::ensure!(coverage.end == b, "incomplete historical window");
    } else {
        engine.on_events(&load_sample().events);
    }
    anyhow::ensure!(
        engine.last_price_for(&symbol).is_some(),
        "no usable trades for {symbol}"
    );
    let snap = engine
        .snapshot(&symbol, lookback.candle_limit())
        .with_context(|| format!("no analytics for {symbol}"))?;
    println!("{}", serde_json::to_string_pretty(&summary(&snap))?);
    Ok(())
}

pub async fn run_live(symbol: String, dataset: String, sample: bool, limit: usize) -> Result<()> {
    let mut engine = AnalyticsEngine::new(EngineConfig::default());

    if !sample && api_key_present() {
        let mut feed = LiveFeed::connect(
            &dataset,
            &[format!("{symbol}.FUT")],
            &[
                databento::dbn::Schema::Definition,
                databento::dbn::Schema::Tbbo,
            ],
            None,
        )
        .await?;
        let mut accepted = 0;
        while accepted < limit {
            let event = tokio::time::timeout(Duration::from_secs(60), feed.next_event())
                .await??
                .context("live stream ended")?;
            if matches!(&event,MarketEvent::Trade(t) if engine.accepts_trade(t)) {
                accepted += 1;
            }
            engine.on_event(&event);
        }
    } else {
        let tape = load_sample();
        engine.on_events(&tape.events);
        let mut es = engine
            .snapshot("ES", 1)
            .and_then(|s| s.last_price)
            .unwrap_or(6125.0);
        let mut nq = engine
            .snapshot("NQ", 1)
            .and_then(|s| s.last_price)
            .unwrap_or(22140.0);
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
    Ok(Some(parsed.to_offset(time::UtcOffset::UTC)))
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

#[cfg(test)]
mod live_watermark_tests {
    use super::*;
    use flow_core::types::{Instrument, Side, Trade};
    use flow_core::{f64_to_price, F_LAST};

    fn runtime_with_live() -> Runtime {
        let mut rt = empty_runtime(&ServeOptions {
            dbn: Vec::new(),
            force_sample: true,
            lookback: Lookback::days(1),
            cache: crate::cache::CacheConfig {
                enabled: false,
                dir: std::env::temp_dir().join("flowline-watermark-test"),
                ttl_secs: 1,
            },
        });
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        let mut def = Instrument::future(1002, "NQZ6", "NQ", 0.25, 20.0);
        def.expiration_ns = Some(1_800_000_000_000_000_000);
        engine.on_event(&MarketEvent::Definition(def));
        rt.source = "sample".into();
        rt.mode = "live".into();
        rt.ranges.insert(
            15,
            LoadedRange {
                history: engine.clone(),
                live: Some(engine),
                lookback: Lookback::days(1),
                source: "sample".into(),
                note: String::new(),
                warning: None,
                cache_hit: false,
                generation: 1,
                end: 1_000,
                complete: true,
            },
        );
        rt
    }

    fn trade(ts: u64, sequence: u32) -> MarketEvent {
        MarketEvent::Trade(Trade {
            ts_event: ts,
            ts_recv: ts,
            instrument_id: 1002,
            price: f64_to_price(22_140.0),
            size: 1,
            side: Side::Buy,
            flags: F_LAST,
            sequence,
            bid_px: None,
            ask_px: None,
            bid_sz: None,
            ask_sz: None,
        })
    }

    fn applied_trades(rt: &Runtime) -> u64 {
        rt.current()
            .and_then(|view| view.live.as_ref())
            .and_then(|engine| engine.snapshot("NQ", 20))
            .map(|snap| {
                snap.candles
                    .iter()
                    .map(|candle| u64::from(candle.trade_count))
                    .sum()
            })
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn failed_expansion_stays_failed_until_explicit_retry() {
        let mut rt = runtime_with_live();
        rt.loading = false;
        rt.dbn = vec![PathBuf::from("missing-flowline-test-file.dbn")];
        assert!(rt.has_complete_history());
        assert!(rt.ranges.peek(5).is_none());
        let state = AppState {
            inner: Arc::new(RwLock::new(rt)),
            tx: broadcast::channel(8).0,
            control: Arc::new(Mutex::new(())),
            loads: Arc::new(LoadCoordinator::new()),
        };
        let mut notifications = state.tx.subscribe();
        let range = Lookback::days(3);
        assert!(ensure_range(&state, "NQ", range, 15, false, true)
            .await
            .is_err());
        notifications.recv().await.unwrap();
        for _ in 0..3 {
            assert!(ensure_range(&state, "NQ", range, 15, false, false)
                .await
                .is_err());
        }
        assert!(notifications.try_recv().is_err());
        {
            let rt = state.inner.read().await;
            let meta = envelope_meta(&rt, 15, range);
            assert!(!meta.loading && meta.error.is_some());
            assert!(rt.ready(15, Lookback::days(1)).is_some());
            assert!(envelope_meta(&rt, 15, Lookback::days(1)).error.is_none());
        }
        let query = serde_json::from_str(r#"{"range":"3d","retry":true}"#).unwrap();
        request_view(&state, query, false).await;
        notifications.recv().await.unwrap();
    }

    #[test]
    fn definition_expiry_does_not_drop_later_trades() {
        let mut rt = runtime_with_live();
        let mut def = Instrument::future(1002, "NQZ6", "NQ", 0.25, 20.0);
        def.expiration_ns = Some(1_900_000_000_000_000_000);
        apply_live_batch(&mut rt, &[MarketEvent::Definition(def)]);
        let trades: Vec<_> = (0..30).map(|i| trade(2_000 + i, i as u32)).collect();
        apply_live_batch(&mut rt, &trades);
        assert_eq!(applied_trades(&rt), 30);
    }

    #[test]
    fn shared_timestamps_across_batches_are_kept() {
        let mut rt = runtime_with_live();
        let first: Vec<_> = (0..10).map(|i| trade(5_000, i)).collect();
        apply_live_batch(&mut rt, &first);
        let second: Vec<_> = (10..30).map(|i| trade(5_000, i)).collect();
        apply_live_batch(&mut rt, &second);
        assert_eq!(applied_trades(&rt), 30);
        // A slightly older trade must not raise a watermark that drops the next print.
        apply_live_batch(&mut rt, &[trade(4_990, 30), trade(5_000, 31)]);
        assert_eq!(applied_trades(&rt), 31);
    }

    #[test]
    fn switching_back_to_live_keeps_accepting_trades() {
        let mut rt = runtime_with_live();
        apply_live_batch(&mut rt, &[trade(8_000, 1)]);
        assert_eq!(applied_trades(&rt), 1);
        rt.mode = "historical".into();
        rt.live_watermark.reset();
        if let Some(view) = rt.ranges.values_mut().next() {
            view.live = Some(view.history.clone());
        }
        rt.mode = "live".into();
        apply_live_batch(&mut rt, &[trade(8_100, 2), trade(8_100, 3)]);
        assert_eq!(applied_trades(&rt), 2);
    }

    #[test]
    fn receipt_boundary_keeps_late_print_once_across_replay() {
        let mut rt = runtime_with_live();
        let mut late = trade(999, 1);
        if let MarketEvent::Trade(t) = &mut late {
            t.ts_recv = 1000;
        }
        apply_live_batch(&mut rt, &[trade(998, 0), late.clone()]);
        assert_eq!(applied_trades(&rt), 1);
        rt.live_watermark.begin_replay();
        apply_live_batch(&mut rt, &[late, trade(1001, 2)]);
        assert_eq!(applied_trades(&rt), 2);
        let snap = rt.current().unwrap().view().snapshot("NQ", 10).unwrap();
        assert_eq!(snap.candles[0].volume, 2);
        assert_eq!(snap.cvd, 2);
    }

    #[test]
    fn reconnect_replay_skips_only_the_already_applied_overlap() {
        let mut rt = runtime_with_live();
        apply_live_batch(&mut rt, &[trade(9_000, 1), trade(9_000, 2)]);
        assert_eq!(applied_trades(&rt), 2);
        rt.live_watermark.begin_replay();
        apply_live_batch(
            &mut rt,
            &[trade(9_000, 1), trade(9_000, 2), trade(9_100, 3)],
        );
        assert_eq!(applied_trades(&rt), 3);
    }
}
