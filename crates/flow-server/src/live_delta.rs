//! Each subscriber has a cursor. Sequence plus append offsets preserve identical
//! fills and allow recovery when any bounded tail no longer overlaps.
use flow_core::engine::{AnalyticsEngine, LiveHead, LiveHeadParts, Snapshot};
use serde::Serialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub const DELTA_CANDLE_TAIL: usize = 3;
const EVENT_TAIL: usize = 256;
pub const HEAVY_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct LiveCursor {
    pub seq: u64,
    generation: u64,
    contract: String,
    candle_start: Option<u64>,
    candle_volume: u64,
    last_ts: u64,
    offsets: [u64; 4],
    zone_revision: u64,
    heavy_at: Instant,
    heavy: Value,
    status: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnvelopeMeta {
    pub generation: u64,
    pub native_bar_secs: u32,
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

fn status(meta: &EnvelopeMeta) -> Value {
    json!([
        meta.mode,
        meta.source,
        meta.loading,
        meta.live_feed,
        meta.live_error,
        meta.error,
        meta.chunks_completed,
        meta.progress_stage,
        meta.cache_enabled
    ])
}

pub fn snapshot_message(meta: &EnvelopeMeta, snap: &Snapshot, seq: u64) -> String {
    #[derive(Serialize)]
    struct Frame<'a> {
        #[serde(flatten)]
        meta: &'a EnvelopeMeta,
        r#type: &'static str,
        seq: u64,
        symbol: &'a str,
        schema_version: u32,
        data: &'a Snapshot,
    }
    serde_json::to_string(&Frame {
        meta,
        r#type: "snapshot",
        seq,
        symbol: &snap.root,
        schema_version: snap.schema_version,
        data: snap,
    })
    .unwrap()
}

fn heavy_sections(head: &LiveHead) -> Value {
    let mut heavy = json!(head.analytics);
    if heavy.is_object() {
        heavy["volume_profile"] = json!(head.volume_profile);
        heavy["gex"] = json!(head.gex);
        heavy["tpo"] = json!(head.tpo);
    }
    heavy
}
fn parts(heavy: bool) -> LiveHeadParts {
    LiveHeadParts {
        volume_profile: heavy,
        tpo: heavy,
        gex: heavy,
    }
}

pub fn init_cursor(
    engine: &AnalyticsEngine,
    symbol: &str,
    seq: u64,
    now: Instant,
    meta: &EnvelopeMeta,
) -> Option<LiveCursor> {
    let head = engine.live_head(symbol, 1, 0, parts(false))?;
    let last = head.candles.last();
    Some(LiveCursor {
        seq,
        generation: meta.generation,
        contract: head.symbol,
        candle_start: last.map(|c| c.start_ns),
        candle_volume: last.map_or(0, |c| c.volume),
        last_ts: head.last_ts,
        offsets: head.offsets,
        zone_revision: head.zone_revision,
        heavy_at: now,
        heavy: Value::Null,
        status: status(meta),
    })
}

impl LiveCursor {
    pub fn same_generation(&self, meta: &EnvelopeMeta) -> bool {
        self.generation == meta.generation
    }

    pub fn seed_heavy(&mut self, snap: &Snapshot) {
        self.heavy = json!({"session":snap.session,"hvn":snap.hvn,"lvn":snap.lvn,"old_hvn":snap.old_hvn,"confluence":snap.confluence,
            "volume_profile":snap.volume_profile,"gex":snap.gex,"tpo":snap.tpo});
    }
    pub fn head(&self, engine: &AnalyticsEngine, symbol: &str, now: Instant) -> Option<LiveHead> {
        engine.live_head_since(
            symbol,
            DELTA_CANDLE_TAIL,
            EVENT_TAIL,
            parts(now.duration_since(self.heavy_at) >= HEAVY_INTERVAL),
            Some((self.offsets, self.zone_revision)),
        )
    }
    pub fn needs_snapshot(&self, head: &LiveHead, meta: &EnvelopeMeta) -> bool {
        let tails = [
            head.sweeps.len(),
            head.absorptions.len(),
            head.big_trades.len(),
            head.options_flow.len(),
        ];
        self.generation != meta.generation
            || self.contract != head.symbol
            || self
                .candle_start
                .is_some_and(|ts| !head.candles.iter().any(|c| c.start_ns == ts))
            || (0..4).any(|i| {
                head.offsets[i]
                    .checked_sub(self.offsets[i])
                    .is_none_or(|d| d > tails[i] as u64)
            })
    }
    pub fn delta(&mut self, head: LiveHead, meta: &EnvelopeMeta, now: Instant) -> Option<String> {
        let last = head.candles.last();
        let start = last.map(|c| c.start_ns);
        let volume = last.map_or(0, |c| c.volume);
        let new_status = status(meta);
        let zones = self.zone_revision != head.zone_revision;
        let changed = self.status != new_status
            || start != self.candle_start
            || volume != self.candle_volume
            || head.last_ts != self.last_ts
            || self.offsets != head.offsets
            || zones;
        let mut heavy_changed = false;
        let heavy = head.analytics.is_some().then(|| heavy_sections(&head));
        if let Some(heavy) = &heavy {
            heavy_changed = heavy
                .as_object()
                .into_iter()
                .flat_map(|o| o.iter())
                .any(|(k, v)| self.heavy.get(k) != Some(v));
        }
        if !changed && !heavy_changed {
            return None;
        }
        let mut body = serde_json::Map::new();
        body.insert("generation".into(), meta.generation.into());
        body.insert("native_bar_secs".into(), meta.native_bar_secs.into());
        body.insert("mode".into(), meta.mode.clone().into());
        body.insert("source".into(), meta.source.clone().into());
        body.insert("note".into(), meta.note.clone().into());
        body.insert("range".into(), meta.range.clone().into());
        body.insert("loading".into(), meta.loading.into());
        body.insert("progress_stage".into(), meta.progress_stage.clone().into());
        body.insert("chunks_completed".into(), meta.chunks_completed.into());
        body.insert("chunks_total".into(), meta.chunks_total.into());
        body.insert("cache_hit".into(), meta.cache_hit.into());
        body.insert("cache_enabled".into(), meta.cache_enabled.into());
        if let Some(error) = &meta.error {
            body.insert("error".into(), error.clone().into());
        }
        body.insert("visible_bars".into(), meta.visible_bars.into());
        body.insert("live_feed".into(), meta.live_feed.clone().into());
        if let Some(err) = &meta.live_error {
            body.insert("live_error".into(), err.clone().into());
        }
        if let Some(age) = meta.last_live_age_ms {
            body.insert("last_live_age_ms".into(), age.into());
        }
        if let Some(heavy) = heavy {
            for (k, v) in heavy.as_object().unwrap() {
                body.insert(k.clone(), v.clone());
            }
            self.heavy = heavy;
            self.heavy_at = now;
        }
        self.seq += 1;
        body.insert("type".into(), "delta".into());
        body.insert("seq".into(), self.seq.into());
        body.insert("symbol".into(), head.root.clone().into());
        body.insert("schema_version".into(), head.schema_version.into());
        body.insert("last_price".into(), json!(head.last_price));
        body.insert("last_ts".into(), head.last_ts.into());
        body.insert("cvd".into(), head.cvd.into());
        body.insert("candle_count".into(), head.candle_count.into());
        body.insert("candles".into(), json!(head.candles));
        body.insert("symbols".into(), json!(head.symbols));
        body.insert("offsets".into(), json!(head.offsets));
        body.insert("sweeps_len".into(), head.sweeps_len.into());
        body.insert("absorptions_len".into(), head.absorptions_len.into());
        body.insert("big_trades_len".into(), head.big_trades_len.into());
        body.insert("options_flow_len".into(), head.options_flow_len.into());
        let count = |i: usize| (head.offsets[i] - self.offsets[i]) as usize;
        body.insert(
            "sweeps".into(),
            json!(&head.sweeps[head.sweeps.len().saturating_sub(count(0))..]),
        );
        body.insert(
            "absorptions".into(),
            json!(&head.absorptions[head.absorptions.len().saturating_sub(count(1))..]),
        );
        body.insert(
            "big_trades".into(),
            json!(&head.big_trades[head.big_trades.len().saturating_sub(count(2))..]),
        );
        body.insert(
            "options_flow".into(),
            json!(&head.options_flow[head.options_flow.len().saturating_sub(count(3))..]),
        );
        if zones {
            body.insert("sweep_absorptions".into(), json!(head.sweep_absorptions));
        }
        self.offsets = head.offsets;
        self.zone_revision = head.zone_revision;
        self.status = new_status;
        self.candle_start = start;
        self.candle_volume = volume;
        self.last_ts = head.last_ts;
        Some(serde_json::Value::Object(body).to_string())
    }
}

#[cfg(test)]
fn maybe_live_delta(
    engine: &AnalyticsEngine,
    symbol: &str,
    cursor: &LiveCursor,
    meta: &EnvelopeMeta,
    now: Instant,
) -> Option<(LiveCursor, String)> {
    let head = cursor.head(engine, symbol, now)?;
    let mut next = cursor.clone();
    let payload = next.delta(head, meta, now)?;
    Some((next, payload))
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
            generation: 1,
            native_bar_secs: 15,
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
        let mut cursor = init_cursor(&engine, "ES", 1, now, &meta()).expect("cursor");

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
        let cursor = init_cursor(&engine, "ES", 1, start, &meta()).expect("cursor");

        let same_bucket = before.last_ts;
        engine.on_events(&live_tick(11, same_bucket, last.close, 22_140.0));
        let updated = engine.snapshot("ES", 8).expect("updated snapshot");
        let updated_last = updated.candles.last().expect("updated candle");
        assert_eq!(updated_last.start_ns, last.start_ns);
        assert!(updated_last.volume > last.volume);
        assert!(updated_last.trade_count > last.trade_count);
        assert_ne!(updated.cvd, before.cvd);
        assert!(updated.last_price.is_some());
        assert!(
            !updated_last.footprint.cells.is_empty() || updated_last.footprint.rows().len() > 0
        );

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
        engine.on_events(&live_tick(
            12,
            next_bucket,
            updated.last_price.unwrap_or(last.close),
            22_140.0,
        ));
        let rolled = engine.snapshot("ES", 8).expect("rolled snapshot");
        let rolled_last = rolled.candles.last().expect("rolled candle");
        assert!(
            rolled_last.start_ns > last.start_ns,
            "a tick in the next 15s bucket must open a new candle"
        );
        let cursor = init_cursor(&engine, "ES", 2, start, &meta()).expect("cursor");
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
        let cursor = init_cursor(&engine, "ES", 1, start, &meta()).expect("cursor");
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

    #[test]
    fn silent_feed_failure_is_published() {
        let engine = sample_engine();
        let now = Instant::now();
        let mut m = meta();
        let cursor = init_cursor(&engine, "ES", 1, now, &m).unwrap();
        m.live_feed = "error".into();
        m.live_error = Some("disconnected".into());
        let (_, frame) = maybe_live_delta(&engine, "ES", &cursor, &m, now).unwrap();
        assert!(frame.contains("disconnected"));
    }

    #[test]
    fn burst_and_rolling_capacity_keep_every_execution() {
        use flow_core::types::{Instrument, InstrumentKind, MarketEvent, Side, Trade};
        let mut e = AnalyticsEngine::new(EngineConfig {
            options_tape_capacity: 18,
            ..Default::default()
        });
        e.on_event(&MarketEvent::Definition(Instrument::future(
            1, "ESZ6", "ES", 0.25, 50.,
        )));
        let mut opt = Instrument::future(2, "ESZ6 C6100", "ES", 0.05, 50.);
        opt.kind = InstrumentKind::Call;
        e.on_event(&MarketEvent::Definition(opt));
        let tick = MarketEvent::Trade(Trade {
            ts_event: 1,
            ts_recv: 1,
            instrument_id: 2,
            price: 1_000_000_000,
            size: 1,
            side: Side::Buy,
            flags: flow_core::F_LAST,
            sequence: 1,
            bid_px: None,
            ask_px: None,
            bid_sz: None,
            ask_sz: None,
        });
        let now = Instant::now();
        let mut c = init_cursor(&e, "ES", 1, now, &meta()).unwrap();
        for count in [18, 1, 19] {
            for _ in 0..count {
                e.on_event(&tick);
            }
            let head = c.head(&e, "ES", now).unwrap();
            if count > 18 {
                assert!(c.needs_snapshot(&head, &meta()));
                break;
            }
            assert!(!c.needs_snapshot(&head, &meta()));
            let msg: Value = serde_json::from_str(&c.delta(head, &meta(), now).unwrap()).unwrap();
            assert_eq!(msg["options_flow"].as_array().unwrap().len(), count);
            assert_eq!(msg["options_flow_len"], 18);
        }
    }
}
