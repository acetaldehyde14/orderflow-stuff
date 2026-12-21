//! Incremental live WebSocket payloads.
//!
//! Full snapshots stay on connect / resync. Subsequent live ticks send only the
//! changed tail so a remote tunnel is not flooded with multi-megabyte JSON.

use std::time::{Duration, Instant};

use flow_core::engine::{AnalyticsEngine, LiveHead, LiveHeadParts, Snapshot};
use serde_json::{json, Value};

pub const DELTA_CANDLE_TAIL: usize = 3;
pub const DELTA_EVENT_TAIL: usize = 12;
pub const HEAVY_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct LiveCursor {
    pub seq: u64,
    pub last_ts: u64,
    pub last_price_bits: u64,
    pub cvd: i64,
    pub poc_bits: u64,
    pub candle_start: u64,
    pub candle_volume: u64,
    pub candle_close_bits: u64,
    pub candle_trades: u32,
    pub candle_count: usize,
    pub sweeps_len: usize,
    pub absorptions_len: usize,
    pub sweep_abs_sig: u64,
    pub big_trades_len: usize,
    pub options_len: usize,
    pub last_heavy: Option<Instant>,
    pub vp_sig: u64,
    pub gex_sig: u64,
    pub tpo_sig: u64,
    pub initialized: bool,
}

impl Default for LiveCursor {
    fn default() -> Self {
        Self {
            seq: 0,
            last_ts: 0,
            last_price_bits: 0,
            cvd: 0,
            poc_bits: 0,
            candle_start: 0,
            candle_volume: 0,
            candle_close_bits: 0,
            candle_trades: 0,
            candle_count: 0,
            sweeps_len: 0,
            absorptions_len: 0,
            sweep_abs_sig: 0,
            big_trades_len: 0,
            options_len: 0,
            last_heavy: None,
            vp_sig: 0,
            gex_sig: 0,
            tpo_sig: 0,
            initialized: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EnvelopeMeta {
    pub mode: String,
    pub source: String,
    pub note: String,
    pub range: String,
    pub loading: bool,
    pub progress_stage: String,
    pub chunks_completed: u32,
    pub chunks_total: u32,
    pub cache_hit: bool,
    pub cache_enabled: bool,
    pub error: Option<String>,
    pub visible_bars: usize,
    pub live_feed: String,
    pub live_error: Option<String>,
    pub last_live_age_ms: Option<u64>,
}

pub fn snapshot_message(meta: &EnvelopeMeta, snap: &Snapshot, seq: u64) -> String {
    json!({
        "type": "snapshot",
        "seq": seq,
        "symbol": snap.root,
        "mode": meta.mode,
        "source": meta.source,
        "note": meta.note,
        "range": meta.range,
        "loading": meta.loading,
        "progress_stage": meta.progress_stage,
        "chunks_completed": meta.chunks_completed,
        "chunks_total": meta.chunks_total,
        "cache_hit": meta.cache_hit,
        "cache_enabled": meta.cache_enabled,
        "error": meta.error,
        "visible_bars": meta.visible_bars,
        "live_feed": meta.live_feed,
        "live_error": meta.live_error,
        "last_live_age_ms": meta.last_live_age_ms,
        "schema_version": snap.schema_version,
        "data": snap,
    })
    .to_string()
}

#[allow(dead_code)]
pub fn cursor_from_snapshot(snap: &Snapshot, seq: u64, now: Instant) -> LiveCursor {
    let last = snap.candles.last();
    LiveCursor {
        seq,
        last_ts: snap.last_ts,
        last_price_bits: price_bits(snap.last_price),
        cvd: snap.cvd,
        poc_bits: snap.volume_profile.poc.to_bits(),
        candle_start: last.map(|c| c.start_ns).unwrap_or(0),
        candle_volume: last.map(|c| c.volume).unwrap_or(0),
        candle_close_bits: last.map(|c| c.close.to_bits()).unwrap_or(0),
        candle_trades: last.map(|c| c.trade_count).unwrap_or(0),
        candle_count: snap.candles.len(),
        sweeps_len: snap.sweeps.len(),
        absorptions_len: snap.absorptions.len(),
        sweep_abs_sig: sweep_abs_sig(&snap.sweep_absorptions),
        big_trades_len: snap.big_trades.len(),
        options_len: snap.options_flow.len(),
        last_heavy: Some(now),
        vp_sig: volume_sig(&snap.volume_profile),
        gex_sig: gex_sig(&snap.gex),
        tpo_sig: tpo_sig(snap.tpo.as_ref()),
        initialized: true,
    }
}

pub fn cursor_from_head(head: &LiveHead, seq: u64, now: Instant) -> LiveCursor {
    let last = head.candles.last();
    LiveCursor {
        seq,
        last_ts: head.last_ts,
        last_price_bits: price_bits(head.last_price),
        cvd: head.cvd,
        poc_bits: head
            .volume_profile
            .as_ref()
            .map(|vp| vp.poc.to_bits())
            .unwrap_or(head.poc.to_bits()),
        candle_start: last.map(|c| c.start_ns).unwrap_or(0),
        candle_volume: last.map(|c| c.volume).unwrap_or(0),
        candle_close_bits: last.map(|c| c.close.to_bits()).unwrap_or(0),
        candle_trades: last.map(|c| c.trade_count).unwrap_or(0),
        candle_count: head.candle_count,
        sweeps_len: head.sweeps_len,
        absorptions_len: head.absorptions_len,
        sweep_abs_sig: sweep_abs_sig(&head.sweep_absorptions),
        big_trades_len: head.big_trades_len,
        options_len: head.options_flow_len,
        last_heavy: Some(now),
        vp_sig: head
            .volume_profile
            .as_ref()
            .map(volume_sig)
            .unwrap_or(0),
        gex_sig: head.gex.as_ref().map(gex_sig).unwrap_or(0),
        tpo_sig: tpo_sig(head.tpo.as_ref()),
        initialized: true,
    }
}

pub fn init_cursor(engine: &AnalyticsEngine, symbol: &str, seq: u64, now: Instant) -> Option<LiveCursor> {
    let head = engine.live_head(
        symbol,
        DELTA_CANDLE_TAIL,
        DELTA_EVENT_TAIL,
        LiveHeadParts {
            volume_profile: true,
            tpo: true,
            gex: true,
        },
    )?;
    Some(cursor_from_head(&head, seq, now))
}

pub fn maybe_live_delta(
    engine: &AnalyticsEngine,
    symbol: &str,
    cursor: &LiveCursor,
    meta: &EnvelopeMeta,
    now: Instant,
) -> Option<(LiveCursor, String)> {
    if !cursor.initialized {
        return None;
    }
    let heavy_due = cursor
        .last_heavy
        .map(|prev| now.duration_since(prev) >= HEAVY_INTERVAL)
        .unwrap_or(true);
    let parts = LiveHeadParts {
        volume_profile: heavy_due,
        tpo: heavy_due,
        gex: heavy_due,
    };
    let head = engine.live_head(symbol, DELTA_CANDLE_TAIL, DELTA_EVENT_TAIL, parts)?;
    let changed = head_changed(cursor, &head);
    if !changed && !heavy_sections_changed(cursor, &head) {
        return None;
    }

    let mut next = cursor.clone();
    next.seq = cursor.seq.saturating_add(1);
    apply_head_to_cursor(&mut next, &head);

    let mut body = json!({
        "type": "delta",
        "seq": next.seq,
        "symbol": head.root,
        "mode": meta.mode,
        "source": meta.source,
        "note": meta.note,
        "range": meta.range,
        "loading": meta.loading,
        "progress_stage": meta.progress_stage,
        "chunks_completed": meta.chunks_completed,
        "chunks_total": meta.chunks_total,
        "cache_hit": meta.cache_hit,
        "cache_enabled": meta.cache_enabled,
        "error": meta.error,
        "live_feed": meta.live_feed,
        "live_error": meta.live_error,
        "last_live_age_ms": meta.last_live_age_ms,
        "schema_version": head.schema_version,
        "last_price": head.last_price,
        "last_ts": head.last_ts,
        "cvd": head.cvd,
        "candle_count": head.candle_count,
        "candles": head.candles,
        "symbols": head.symbols,
        "sweeps": head.sweeps,
        "absorptions": head.absorptions,
        "sweep_absorptions": head.sweep_absorptions,
        "big_trades": head.big_trades,
        "options_flow": head.options_flow,
        "sweeps_len": head.sweeps_len,
        "absorptions_len": head.absorptions_len,
        "sweep_absorptions_len": head.sweep_absorptions_len,
        "big_trades_len": head.big_trades_len,
        "options_flow_len": head.options_flow_len,
    });

    if let Some(vp) = head.volume_profile.as_ref() {
        let sig = volume_sig(vp);
        body["poc"] = json!(vp.poc);
        if sig != cursor.vp_sig {
            body["volume_profile"] = serde_json::to_value(vp).unwrap_or(Value::Null);
            next.vp_sig = sig;
            next.poc_bits = vp.poc.to_bits();
        }
    } else {
        body["poc"] = json!(f64::from_bits(cursor.poc_bits));
    }
    if let Some(gex) = head.gex.as_ref() {
        let sig = gex_sig(gex);
        if sig != cursor.gex_sig {
            body["gex"] = serde_json::to_value(gex).unwrap_or(Value::Null);
            next.gex_sig = sig;
        }
    }
    if heavy_due {
        let sig = tpo_sig(head.tpo.as_ref());
        if sig != cursor.tpo_sig {
            body["tpo"] = serde_json::to_value(&head.tpo).unwrap_or(Value::Null);
            next.tpo_sig = sig;
        }
        next.last_heavy = Some(now);
    }

    if !changed && body.get("volume_profile").is_none() && body.get("gex").is_none() && body.get("tpo").is_none()
    {
        return None;
    }

    Some((next, body.to_string()))
}

fn head_changed(cursor: &LiveCursor, head: &LiveHead) -> bool {
    let last = head.candles.last();
    cursor.last_price_bits != price_bits(head.last_price)
        || cursor.cvd != head.cvd
        || cursor.candle_count != head.candle_count
        || cursor.candle_start != last.map(|c| c.start_ns).unwrap_or(0)
        || cursor.candle_volume != last.map(|c| c.volume).unwrap_or(0)
        || cursor.candle_close_bits != last.map(|c| c.close.to_bits()).unwrap_or(0)
        || cursor.candle_trades != last.map(|c| c.trade_count).unwrap_or(0)
        || cursor.sweeps_len != head.sweeps_len
        || cursor.absorptions_len != head.absorptions_len
        || cursor.sweep_abs_sig != sweep_abs_sig(&head.sweep_absorptions)
        || cursor.big_trades_len != head.big_trades_len
        || cursor.options_len != head.options_flow_len
}

fn heavy_sections_changed(cursor: &LiveCursor, head: &LiveHead) -> bool {
    if let Some(vp) = head.volume_profile.as_ref() {
        if volume_sig(vp) != cursor.vp_sig {
            return true;
        }
    }
    if let Some(gex) = head.gex.as_ref() {
        if gex_sig(gex) != cursor.gex_sig {
            return true;
        }
    }
    if head.volume_profile.is_some() || head.gex.is_some() || head.tpo.is_some() {
        if tpo_sig(head.tpo.as_ref()) != cursor.tpo_sig {
            return true;
        }
    }
    false
}

fn apply_head_to_cursor(cursor: &mut LiveCursor, head: &LiveHead) {
    let last = head.candles.last();
    cursor.last_ts = head.last_ts;
    cursor.last_price_bits = price_bits(head.last_price);
    cursor.cvd = head.cvd;
    cursor.candle_start = last.map(|c| c.start_ns).unwrap_or(0);
    cursor.candle_volume = last.map(|c| c.volume).unwrap_or(0);
    cursor.candle_close_bits = last.map(|c| c.close.to_bits()).unwrap_or(0);
    cursor.candle_trades = last.map(|c| c.trade_count).unwrap_or(0);
    cursor.candle_count = head.candle_count;
    cursor.sweeps_len = head.sweeps_len;
    cursor.absorptions_len = head.absorptions_len;
    cursor.sweep_abs_sig = sweep_abs_sig(&head.sweep_absorptions);
    cursor.big_trades_len = head.big_trades_len;
    cursor.options_len = head.options_flow_len;
    cursor.initialized = true;
}

fn price_bits(px: Option<f64>) -> u64 {
    px.map(|v| v.to_bits()).unwrap_or(0)
}

fn volume_sig(vp: &flow_core::volume_profile::VolumeProfile) -> u64 {
    vp.total_volume
        ^ vp.poc.to_bits()
        ^ vp.vah.to_bits().rotate_left(7)
        ^ vp.val.to_bits().rotate_left(13)
        ^ (vp.levels.len() as u64).rotate_left(21)
}

fn gex_sig(gex: &flow_core::gex::GexProfile) -> u64 {
    gex.total_net_gex.to_bits()
        ^ gex.spot.to_bits().rotate_left(5)
        ^ gex.call_wall.unwrap_or(0.0).to_bits().rotate_left(11)
        ^ gex.put_wall.unwrap_or(0.0).to_bits().rotate_left(17)
        ^ gex.zero_gamma.unwrap_or(0.0).to_bits().rotate_left(23)
        ^ (gex.strikes.len() as u64).rotate_left(3)
        ^ (gex.levels.len() as u64).rotate_left(9)
}

fn tpo_sig(tpo: Option<&flow_core::tpo::TpoProfile>) -> u64 {
    match tpo {
        Some(t) => {
            t.total_tpos as u64
                ^ t.poc.to_bits()
                ^ t.vah.to_bits().rotate_left(8)
                ^ t.val.to_bits().rotate_left(16)
                ^ (t.levels.len() as u64).rotate_left(4)
                ^ (t.session_date.len() as u64)
        }
        None => 0,
    }
}

fn sweep_abs_sig(events: &[flow_core::absorption::SweepAbsorptionEvent]) -> u64 {
    let mut sig = events.len() as u64;
    for ev in events.iter().rev().take(24) {
        sig ^= ev.ts_event.rotate_left(3);
        sig ^= (ev.mitigated as u64).rotate_left(11);
        sig ^= ev.zone_end_ns.unwrap_or(0).rotate_left(19);
        sig = sig.rotate_left(1);
    }
    sig
}

#[cfg(test)]
mod tests {
    use super::*;
    use flow_core::engine::EngineConfig;
    use flow_core::sample::{generate_sample, live_tick};

    fn sample_engine() -> AnalyticsEngine {
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        engine.on_events(&generate_sample().events);
        engine
    }

    fn meta() -> EnvelopeMeta {
        EnvelopeMeta {
            mode: "live".into(),
            source: "sample".into(),
            note: "test".into(),
            range: "1d".into(),
            loading: false,
            progress_stage: "ready".into(),
            chunks_completed: 0,
            chunks_total: 0,
            cache_hit: false,
            cache_enabled: true,
            error: None,
            visible_bars: 80,
            live_feed: "simulated".into(),
            live_error: None,
            last_live_age_ms: Some(0),
        }
    }

    #[test]
    fn live_delta_is_tiny_compared_with_full_snapshot_and_skips_idle() {
        let mut engine = sample_engine();
        let snap = engine.snapshot("ES", 45_000).expect("ES snapshot");
        let full = snapshot_message(&meta(), &snap, 1);
        let now = Instant::now();
        let mut cursor = init_cursor(&engine, "ES", 1, now).expect("cursor");

        let idle = maybe_live_delta(&engine, "ES", &cursor, &meta(), now);
        assert!(idle.is_none(), "unchanged engine must skip the broadcast");

        let last_px = snap.last_price.unwrap_or(6125.0);
        let ts = snap.last_ts + 400_000_000;
        engine.on_events(&live_tick(1, ts, last_px, 22_140.0));

        let (next, delta) = maybe_live_delta(&engine, "ES", &cursor, &meta(), now)
            .expect("tick should produce a delta");
        cursor = next;

        let parsed: Value = serde_json::from_str(&delta).unwrap();
        assert_eq!(parsed["type"], "delta");
        assert_eq!(parsed["seq"], 2);
        let candles = parsed["candles"].as_array().expect("tail candles");
        assert!(
            candles.len() <= DELTA_CANDLE_TAIL,
            "delta must send only the live tail, got {}",
            candles.len()
        );
        assert!(
            parsed.get("volume_profile").is_none(),
            "volume profile stays off the 350ms path until the heavy cadence"
        );
        assert!(
            parsed.get("gex").is_none(),
            "GEX stays off the 350ms path until the heavy cadence"
        );
        assert!(
            delta.len() * 20 < full.len(),
            "delta {} bytes should be far smaller than full snapshot {} bytes",
            delta.len(),
            full.len()
        );
        assert!(
            delta.len() < 250_000,
            "delta payload should stay well under 250KB, got {}",
            delta.len()
        );

        let idle_again = maybe_live_delta(&engine, "ES", &cursor, &meta(), now);
        assert!(idle_again.is_none(), "second idle poll must skip");
    }

    #[test]
    fn live_tick_updates_candle_rolls_over_and_emits_delta() {
        let mut engine = sample_engine();
        let before = engine.snapshot("ES", 8).expect("ES snapshot");
        let last = before.candles.last().cloned().expect("candle");
        let start = Instant::now();
        let cursor = init_cursor(&engine, "ES", 1, start).expect("cursor");

        let same_bucket = last.start_ns + 1_000_000_000;
        engine.on_events(&live_tick(11, same_bucket, last.close, 22_140.0));
        let updated = engine.snapshot("ES", 8).expect("updated snapshot");
        let updated_last = updated.candles.last().expect("updated candle");
        assert_eq!(updated_last.start_ns, last.start_ns);
        assert!(updated_last.volume > last.volume);
        assert!(updated_last.trade_count > last.trade_count);
        assert_ne!(updated.cvd, before.cvd);
        assert!(updated.last_price.is_some());
        assert!(!updated_last.footprint.cells.is_empty() || updated_last.footprint.rows().len() > 0);

        let (_cursor, delta) = maybe_live_delta(&engine, "ES", &cursor, &meta(), start)
            .expect("in-place candle update should emit a delta");
        let parsed: Value = serde_json::from_str(&delta).unwrap();
        assert_eq!(parsed["type"], "delta");
        assert!(parsed["candles"].as_array().unwrap().len() <= DELTA_CANDLE_TAIL);
        assert_eq!(
            parsed["candles"].as_array().unwrap().last().unwrap()["start_ns"],
            last.start_ns
        );

        let next_bucket = last.start_ns + 15_000_000_000;
        engine.on_events(&live_tick(12, next_bucket, updated.last_price.unwrap_or(last.close), 22_140.0));
        let rolled = engine.snapshot("ES", 8).expect("rolled snapshot");
        let rolled_last = rolled.candles.last().expect("rolled candle");
        assert!(
            rolled_last.start_ns > last.start_ns,
            "a tick in the next 15s bucket must open a new candle"
        );
        let cursor = init_cursor(&engine, "ES", 2, start).expect("cursor");
        engine.on_events(&live_tick(
            13,
            next_bucket + 400_000_000,
            rolled.last_price.unwrap_or(last.close),
            22_140.0,
        ));
        let (_cursor, roll_delta) = maybe_live_delta(&engine, "ES", &cursor, &meta(), start)
            .expect("rollover tick should emit a delta");
        let parsed: Value = serde_json::from_str(&roll_delta).unwrap();
        let starts: Vec<u64> = parsed["candles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["start_ns"].as_u64().unwrap())
            .collect();
        assert!(starts.iter().any(|ts| *ts == rolled_last.start_ns));
    }

    #[test]
    fn heavy_sections_are_included_after_the_slow_cadence() {
        let mut engine = sample_engine();
        let snap = engine.snapshot("ES", 45_000).expect("ES snapshot");
        let start = Instant::now();
        let cursor = init_cursor(&engine, "ES", 1, start).expect("cursor");
        let last_px = snap.last_price.unwrap_or(6125.0);
        engine.on_events(&live_tick(2, snap.last_ts + 400_000_000, last_px, 22_140.0));

        let later = start + HEAVY_INTERVAL + Duration::from_millis(10);
        let (_next, delta) = maybe_live_delta(&engine, "ES", &cursor, &meta(), later)
            .expect("tick after cadence should emit");
        let parsed: Value = serde_json::from_str(&delta).unwrap();
        assert_eq!(parsed["type"], "delta");
        assert!(parsed.get("volume_profile").is_some() || parsed.get("gex").is_some());
        assert!(parsed["candles"].as_array().unwrap().len() <= DELTA_CANDLE_TAIL);
    }
}
