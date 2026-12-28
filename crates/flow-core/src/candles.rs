use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::footprint::{FootprintBar, FootprintConfig};
use crate::price_to_f64;
use crate::types::{tick_index, Side, Trade};

pub const CANDLE_NS: u64 = 15_000_000_000;
pub const DEFAULT_BAR_SECS: u32 = 15;
pub const MIN_BAR_SECS: u32 = 1;
pub const MAX_BAR_SECS: u32 = 3_600;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candle {
    pub start_ns: u64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: u64,
    pub buy_volume: u64,
    pub sell_volume: u64,
    pub delta: i64,
    pub trade_count: u32,
    pub cvd: i64,
    /// Lowest running delta reached while the bar was open.
    #[serde(default)]
    pub min_delta: i64,
    /// Highest running delta reached while the bar was open.
    #[serde(default)]
    pub max_delta: i64,
    pub footprint: FootprintBar,
}

#[derive(Debug, Clone)]
pub struct CandleBuilder {
    tick_size: f64,
    footprint_cfg: FootprintConfig,
    current: Option<WorkingCandle>,
    finished: VecDeque<Candle>,
    retained_volume: u64,
    cvd: i64,
    max_bars: usize,
    bar_ns: u64,
}

#[derive(Debug, Clone)]
struct WorkingCandle {
    start_ns: u64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: u64,
    buy_volume: u64,
    sell_volume: u64,
    trade_count: u32,
    running_delta: i64,
    min_delta: i64,
    max_delta: i64,
    footprint: FootprintBar,
}

impl CandleBuilder {
    pub fn new(tick_size: f64, footprint_cfg: FootprintConfig, max_bars: usize) -> Self {
        Self::with_bar_ns(tick_size, footprint_cfg, max_bars, CANDLE_NS)
    }

    pub fn with_bar_ns(
        tick_size: f64,
        footprint_cfg: FootprintConfig,
        max_bars: usize,
        bar_ns: u64,
    ) -> Self {
        Self {
            tick_size,
            footprint_cfg,
            current: None,
            finished: VecDeque::new(),
            retained_volume: 0,
            cvd: 0,
            max_bars,
            bar_ns: bar_ns.max(1),
        }
    }

    pub fn cvd(&self) -> i64 {
        self.cvd
    }

    pub fn total_volume(&self) -> u64 {
        self.retained_volume
    }

    pub fn on_trade(&mut self, trade: &Trade, side: Side) {
        if !trade.valid_for(self.tick_size) {
            return;
        }
        let start = trade.ts_event / self.bar_ns * self.bar_ns;
        if let Some(cur) = &self.current {
            if start > cur.start_ns {
                self.close_current();
            } else if start < cur.start_ns {
                self.apply_late_trade(start, trade, side);
                return;
            }
        } else if let Some(last) = self.finished.back() {
            if start <= last.start_ns {
                self.apply_late_trade(start, trade, side);
                return;
            }
        }
        if self.current.is_none() {
            let px = trade.price_f64();
            self.current = Some(WorkingCandle {
                start_ns: start,
                open: px,
                high: px,
                low: px,
                close: px,
                volume: 0,
                buy_volume: 0,
                sell_volume: 0,
                trade_count: 0,
                running_delta: 0,
                min_delta: 0,
                max_delta: 0,
                footprint: FootprintBar::new(self.tick_size, self.footprint_cfg),
            });
        }
        let px = trade.price_f64();
        let size = trade.size as u64;
        let cur = self.current.as_mut().unwrap();
        cur.high = cur.high.max(px);
        cur.low = cur.low.min(px);
        cur.close = px;
        self.retained_volume += size;
        cur.volume += size;
        cur.trade_count += 1;
        match side {
            Side::Buy => {
                cur.buy_volume += size;
                cur.running_delta += size as i64;
                self.cvd += size as i64;
            }
            Side::Sell => {
                cur.sell_volume += size;
                cur.running_delta -= size as i64;
                self.cvd -= size as i64;
            }
            Side::None => {}
        }
        cur.min_delta = cur.min_delta.min(cur.running_delta);
        cur.max_delta = cur.max_delta.max(cur.running_delta);
        cur.footprint
            .add(tick_index(trade.price, self.tick_size), side, trade.size);
    }

    pub fn flush(&mut self) {
        self.close_current();
    }

    fn close_current(&mut self) {
        if let Some(cur) = self.current.take() {
            let mut footprint = cur.footprint;
            footprint.finalize();
            let candle = Candle {
                start_ns: cur.start_ns,
                open: cur.open,
                high: cur.high,
                low: cur.low,
                close: cur.close,
                volume: cur.volume,
                buy_volume: cur.buy_volume,
                sell_volume: cur.sell_volume,
                delta: cur.buy_volume as i64 - cur.sell_volume as i64,
                trade_count: cur.trade_count,
                cvd: self.cvd,
                min_delta: cur.min_delta,
                max_delta: cur.max_delta,
                footprint,
            };
            self.finished.push_back(candle);
            while self.finished.len() > self.max_bars {
                if let Some(old) = self.finished.pop_front() {
                    self.retained_volume -= old.volume;
                }
            }
        }
    }

    pub fn candles(&self) -> Vec<Candle> {
        self.candles_tail(self.finished.len() + usize::from(self.current.is_some()))
    }

    pub fn len(&self) -> usize {
        self.finished.len() + usize::from(self.current.is_some())
    }

    /// Clone only the newest `limit` bars. Historical candles stay compact in
    /// the builder; callers that need API `levels`/`rows` serialize the result.
    pub fn candles_tail(&self, limit: usize) -> Vec<Candle> {
        let extra = usize::from(self.current.is_some());
        let total = self.finished.len() + extra;
        let take = limit.min(total);
        if take == 0 {
            return Vec::new();
        }
        let finished_take = take.saturating_sub(extra).min(self.finished.len());
        let skip_finished = self.finished.len().saturating_sub(finished_take);
        let mut out = Vec::with_capacity(take);
        if extra == 1 && take > self.finished.len() {
            out.extend(self.finished.iter().cloned());
        } else {
            out.extend(self.finished.iter().skip(skip_finished).cloned());
        }
        if extra == 1 && out.len() < take {
            if let Some(cur) = &self.current {
                let mut footprint = cur.footprint.clone();
                footprint.finalize();
                out.push(Candle {
                    start_ns: cur.start_ns,
                    open: cur.open,
                    high: cur.high,
                    low: cur.low,
                    close: cur.close,
                    volume: cur.volume,
                    buy_volume: cur.buy_volume,
                    sell_volume: cur.sell_volume,
                    delta: cur.buy_volume as i64 - cur.sell_volume as i64,
                    trade_count: cur.trade_count,
                    cvd: self.cvd,
                    min_delta: cur.min_delta,
                    max_delta: cur.max_delta,
                    footprint,
                });
            }
        }
        out
    }

    pub fn last_close(&self) -> Option<f64> {
        self.current
            .as_ref()
            .map(|c| c.close)
            .or_else(|| self.finished.back().map(|c| c.close))
    }

    fn apply_late_trade(&mut self, start: u64, trade: &Trade, side: Side) {
        // Late / out-of-order print: keep it on the matching finished bar when
        // that bar is still the latest closed bucket; otherwise ignore so the
        // active live candle is not rewritten backward.
        let Some(last) = self.finished.back_mut() else {
            return;
        };
        if last.start_ns != start {
            return;
        }
        self.retained_volume += u64::from(trade.size);
        Self::apply_trade_to_finished(last, trade, side, self.tick_size);
        match side {
            Side::Buy => {
                self.cvd += trade.size as i64;
                last.cvd += trade.size as i64;
            }
            Side::Sell => {
                self.cvd -= trade.size as i64;
                last.cvd -= trade.size as i64;
            }
            Side::None => {}
        }
    }

    fn apply_trade_to_finished(candle: &mut Candle, trade: &Trade, side: Side, tick_size: f64) {
        let px = trade.price_f64();
        let size = trade.size as u64;
        candle.high = candle.high.max(px);
        candle.low = candle.low.min(px);
        candle.close = px;
        candle.volume += size;
        candle.trade_count += 1;
        match side {
            Side::Buy => {
                candle.buy_volume += size;
                candle.delta += size as i64;
            }
            Side::Sell => {
                candle.sell_volume += size;
                candle.delta -= size as i64;
            }
            Side::None => {}
        }
        candle.min_delta = candle.min_delta.min(candle.delta);
        candle.max_delta = candle.max_delta.max(candle.delta);
        candle
            .footprint
            .add(tick_index(trade.price, tick_size), side, trade.size);
        candle.footprint.finalize();
    }
}

pub fn bucket_start(ts_event: u64) -> u64 {
    bucket_start_ns(ts_event, CANDLE_NS)
}

pub fn bucket_start_ns(ts_event: u64, bar_ns: u64) -> u64 {
    let bar_ns = bar_ns.max(1);
    ts_event / bar_ns * bar_ns
}

pub fn clamp_bar_secs(bar_secs: u32) -> u32 {
    bar_secs.clamp(MIN_BAR_SECS, MAX_BAR_SECS)
}

pub fn parse_bar_secs(value: &str) -> Option<u32> {
    let raw = value.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    let secs = if let Some(hours) = raw.strip_suffix('h') {
        hours.parse::<u32>().ok()?.saturating_mul(3_600)
    } else if let Some(mins) = raw.strip_suffix('m') {
        mins.parse::<u32>().ok()?.saturating_mul(60)
    } else if let Some(secs) = raw.strip_suffix('s') {
        secs.parse::<u32>().ok()?
    } else {
        raw.parse::<u32>().ok()?
    };
    if secs == 0 {
        None
    } else {
        Some(clamp_bar_secs(secs))
    }
}

/// Re-bucket finished candles into `bar_secs` bars by summing OHLCV, delta,
/// CVD, and footprint bid/ask cells. Sub-source intervals cannot be split, so
/// the original series is returned when `bar_secs` is finer than the input.
fn infer_native_bar_ns(candles: &[Candle]) -> Option<u64> {
    if candles.len() < 2 {
        return None;
    }
    let mut min_gap = u64::MAX;
    for pair in candles.windows(2) {
        let gap = pair[1].start_ns.saturating_sub(pair[0].start_ns);
        if gap > 0 {
            min_gap = min_gap.min(gap);
        }
    }
    (min_gap < u64::MAX).then_some(min_gap)
}

pub fn aggregate_candles(candles: &[Candle], bar_secs: u32) -> Vec<Candle> {
    if candles.is_empty() {
        return Vec::new();
    }
    let bar_secs = clamp_bar_secs(bar_secs);
    let bar_ns = u64::from(bar_secs) * 1_000_000_000;
    if let Some(native_ns) = infer_native_bar_ns(candles) {
        if bar_ns < native_ns {
            return candles.to_vec();
        }
    }
    let mut out: Vec<Candle> = Vec::new();
    for candle in candles {
        let start = bucket_start_ns(candle.start_ns, bar_ns);
        if let Some(last) = out.last_mut() {
            if last.start_ns == start {
                merge_candle(last, candle);
                continue;
            }
        }
        let mut next = candle.clone();
        next.start_ns = start;
        next.footprint.hydrate_from_rows();
        out.push(next);
    }
    out
}

fn merge_candle(into: &mut Candle, next: &Candle) {
    let offset = into.delta;
    into.high = into.high.max(next.high);
    into.low = into.low.min(next.low);
    into.close = next.close;
    into.volume = into.volume.saturating_add(next.volume);
    into.buy_volume = into.buy_volume.saturating_add(next.buy_volume);
    into.sell_volume = into.sell_volume.saturating_add(next.sell_volume);
    into.delta = into.buy_volume as i64 - into.sell_volume as i64;
    into.trade_count = into.trade_count.saturating_add(next.trade_count);
    into.cvd = next.cvd;
    into.min_delta = into.min_delta.min(offset + next.min_delta);
    into.max_delta = into.max_delta.max(offset + next.max_delta);
    into.footprint.absorb(&next.footprint);
}

#[allow(dead_code)]
fn _px(raw: i64) -> f64 {
    price_to_f64(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::f64_to_price;
    use crate::footprint::FootprintConfig;

    fn trade(ts: u64, px: f64, size: u32, side: Side) -> Trade {
        Trade {
            ts_event: ts,
            ts_recv: ts,
            instrument_id: 1,
            price: f64_to_price(px),
            size,
            side,
            flags: crate::F_LAST,
            sequence: 1,
            bid_px: None,
            ask_px: None,
            bid_sz: None,
            ask_sz: None,
        }
    }

    #[test]
    fn builds_fifteen_second_ohlcv_and_cvd() {
        let mut b = CandleBuilder::new(0.25, FootprintConfig::default(), 100);
        let t0 = 1_700_000_000_000_000_000;
        b.on_trade(&trade(t0, 100.00, 2, Side::Buy), Side::Buy);
        b.on_trade(
            &trade(t0 + 1_000_000_000, 100.50, 3, Side::Sell),
            Side::Sell,
        );
        b.on_trade(&trade(t0 + 2_000_000_000, 100.25, 1, Side::Buy), Side::Buy);
        b.on_trade(&trade(t0 + CANDLE_NS, 100.75, 4, Side::Buy), Side::Buy);
        let bars = b.candles();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].open, 100.00);
        assert_eq!(bars[0].high, 100.50);
        assert_eq!(bars[0].low, 100.00);
        assert_eq!(bars[0].close, 100.25);
        assert_eq!(bars[0].volume, 6);
        assert_eq!(
            bars[0]
                .footprint
                .rows()
                .iter()
                .map(|r| r.1 + r.2)
                .sum::<u64>(),
            6
        );
        assert_eq!(bars[0].buy_volume, 3);
        assert_eq!(bars[0].sell_volume, 3);
        assert_eq!(bars[0].delta, 0);
        assert_eq!(bars[0].cvd, 0);
        assert_eq!(bars[0].trade_count, 3);
        assert_eq!(bars[0].min_delta, -1);
        assert_eq!(bars[0].max_delta, 2);
        assert_eq!(bars[0].footprint.levels().len(), 3);
        assert_eq!(bars[0].footprint.rows().len(), 3);
        assert!(bars[0].footprint.cells.len() == 3);
        assert_eq!(bars[1].volume, 4);
        assert_eq!(bars[1].cvd, 4);
        assert_eq!(bars[1].min_delta, 0);
        assert_eq!(bars[1].max_delta, 4);
    }

    #[test]
    fn builder_honors_custom_five_second_buckets() {
        let mut b =
            CandleBuilder::with_bar_ns(0.25, FootprintConfig::default(), 100, 5_000_000_000);
        let t0 = 1_700_000_000_000_000_000;
        b.on_trade(&trade(t0, 100.00, 2, Side::Buy), Side::Buy);
        b.on_trade(
            &trade(t0 + 5_000_000_000, 100.25, 3, Side::Sell),
            Side::Sell,
        );
        let bars = b.candles();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].start_ns, t0 / 5_000_000_000 * 5_000_000_000);
        assert_eq!(bars[1].volume, 3);
        assert_eq!(bars[1].delta, -3);
    }

    #[test]
    fn aggregate_thirty_second_bars_sums_ohlcv_delta_cvd_and_footprint() {
        let mut b = CandleBuilder::new(0.25, FootprintConfig::default(), 100);
        let t0 = 1_700_000_000_000_000_000 / 30_000_000_000 * 30_000_000_000;
        b.on_trade(&trade(t0, 100.00, 4, Side::Buy), Side::Buy);
        b.on_trade(
            &trade(t0 + 1_000_000_000, 100.50, 2, Side::Sell),
            Side::Sell,
        );
        b.on_trade(&trade(t0 + CANDLE_NS, 100.25, 5, Side::Buy), Side::Buy);
        b.on_trade(
            &trade(t0 + CANDLE_NS + 1_000_000_000, 99.75, 1, Side::Sell),
            Side::Sell,
        );
        let base = b.candles();
        assert_eq!(base.len(), 2);
        let merged = aggregate_candles(&base, 30);
        assert_eq!(merged.len(), 1);
        let bar = &merged[0];
        assert_eq!(bar.start_ns, t0);
        assert_eq!(bar.open, 100.00);
        assert_eq!(bar.high, 100.50);
        assert_eq!(bar.low, 99.75);
        assert_eq!(bar.close, 99.75);
        assert_eq!(bar.volume, 12);
        assert_eq!(bar.buy_volume, 9);
        assert_eq!(bar.sell_volume, 3);
        assert_eq!(bar.delta, 6);
        assert_eq!(bar.trade_count, 4);
        assert_eq!(bar.cvd, 6);
        assert_eq!(bar.min_delta, 0);
        assert_eq!(bar.max_delta, 7);
        let rows = bar.footprint.rows();
        let at = |px: f64| {
            rows.iter()
                .find(|r| (r.0 - px).abs() < 1e-9)
                .copied()
                .unwrap()
        };
        assert_eq!(at(100.00), crate::footprint::FootprintRow(100.00, 0, 4));
        assert_eq!(at(100.50), crate::footprint::FootprintRow(100.50, 2, 0));
        assert_eq!(at(100.25), crate::footprint::FootprintRow(100.25, 0, 5));
        assert_eq!(at(99.75), crate::footprint::FootprintRow(99.75, 1, 0));
    }

    #[test]
    fn parse_bar_secs_accepts_presets_and_custom_units() {
        assert_eq!(parse_bar_secs("15s"), Some(15));
        assert_eq!(parse_bar_secs("1m"), Some(60));
        assert_eq!(parse_bar_secs("2m"), Some(120));
        assert_eq!(parse_bar_secs("1h"), Some(3600));
        assert_eq!(parse_bar_secs("45"), Some(45));
        assert_eq!(parse_bar_secs("5s"), Some(5));
        assert_eq!(parse_bar_secs("0s"), None);
        assert_eq!(parse_bar_secs("nope"), None);
    }

    #[test]
    fn candle_json_round_trip_keeps_footprint_rows_and_delta_extremes() {
        let mut b = CandleBuilder::new(0.25, FootprintConfig::default(), 100);
        let t0 = 1_700_000_000_000_000_000;
        b.on_trade(&trade(t0, 100.00, 5, Side::Buy), Side::Buy);
        b.on_trade(&trade(t0 + 1, 100.25, 2, Side::Sell), Side::Sell);
        let candle = b.candles().pop().unwrap();
        let json = serde_json::to_string(&candle).unwrap();
        let restored: Candle = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.min_delta, candle.min_delta);
        assert_eq!(restored.max_delta, candle.max_delta);
        assert_eq!(restored.footprint.rows(), candle.footprint.rows());
        assert_eq!(restored.footprint.levels().len(), 2);
        assert!(json.contains("\"rows\""));
        assert!(json.contains("\"min_delta\""));
        assert!(!json.contains("\"levels\""));
    }

    #[test]
    fn late_trade_updates_matching_closed_bar_and_ignores_older_bucket() {
        let mut b = CandleBuilder::new(0.25, FootprintConfig::default(), 100);
        let t0 = 1_700_000_000_000_000_000 / CANDLE_NS * CANDLE_NS;
        b.on_trade(&trade(t0, 100.00, 2, Side::Buy), Side::Buy);
        b.on_trade(&trade(t0 + CANDLE_NS, 100.50, 3, Side::Sell), Side::Sell);
        b.on_trade(&trade(t0 + 1_000_000_000, 100.25, 4, Side::Buy), Side::Buy);
        b.on_trade(&trade(t0 - CANDLE_NS, 99.00, 50, Side::Buy), Side::Buy);
        let bars = b.candles();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].volume, 6);
        assert_eq!(bars[0].high, 100.25);
        assert_eq!(bars[1].volume, 3);
        assert_eq!(bars[1].close, 100.50);
        assert_eq!(b.cvd(), 2 + 4 - 3);
    }

    #[test]
    fn sparse_aggregation_uses_requested_width() {
        let mut b = CandleBuilder::new(0.25, FootprintConfig::default(), 10);
        for ts in [0, 120, 135] {
            b.on_trade(&trade(ts * 1_000_000_000, 100., 1, Side::Buy), Side::Buy);
        }
        let merged = aggregate_candles(&b.candles(), 60);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[1].volume, 2);
    }

    #[test]
    fn aggregate_returns_input_when_target_is_finer_than_native_spacing() {
        let mut b = CandleBuilder::new(0.25, FootprintConfig::default(), 10);
        let t0 = 15_000_000_000u64;
        b.on_trade(&trade(t0, 100., 5, Side::Buy), Side::Buy);
        b.on_trade(&trade(t0 + 5_000_000_000, 100.25, 10, Side::Sell), Side::Sell);
        let native = b.candles();
        assert_eq!(native.len(), 1);
        let finer = aggregate_candles(&native, 5);
        assert_eq!(finer.len(), native.len());
        assert_eq!(finer[0].volume, native[0].volume);
    }
}
