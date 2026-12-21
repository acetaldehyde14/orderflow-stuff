use serde::{Deserialize, Serialize};

use crate::footprint::{FootprintBar, FootprintConfig};
use crate::types::{tick_index, Side, Trade};
use crate::price_to_f64;

pub const CANDLE_NS: u64 = 15_000_000_000;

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
    finished: Vec<Candle>,
    cvd: i64,
    max_bars: usize,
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
        Self {
            tick_size,
            footprint_cfg,
            current: None,
            finished: Vec::new(),
            cvd: 0,
            max_bars,
        }
    }

    pub fn cvd(&self) -> i64 {
        self.cvd
    }

    pub fn total_volume(&self) -> u64 {
        let finished: u64 = self.finished.iter().map(|c| c.volume).sum();
        finished + self.current.as_ref().map(|c| c.volume).unwrap_or(0)
    }

    pub fn on_trade(&mut self, trade: &Trade, side: Side) {
        let start = trade.ts_event / CANDLE_NS * CANDLE_NS;
        if let Some(cur) = &self.current {
            if start > cur.start_ns {
                self.close_current();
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
            self.finished.push(candle);
            if self.finished.len() > self.max_bars {
                let drop = self.finished.len() - self.max_bars;
                self.finished.drain(0..drop);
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
            .or_else(|| self.finished.last().map(|c| c.close))
    }
}

pub fn bucket_start(ts_event: u64) -> u64 {
    ts_event / CANDLE_NS * CANDLE_NS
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
        b.on_trade(&trade(t0 + 1_000_000_000, 100.50, 3, Side::Sell), Side::Sell);
        b.on_trade(&trade(t0 + 2_000_000_000, 100.25, 1, Side::Buy), Side::Buy);
        b.on_trade(
            &trade(t0 + CANDLE_NS, 100.75, 4, Side::Buy),
            Side::Buy,
        );
        let bars = b.candles();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].open, 100.00);
        assert_eq!(bars[0].high, 100.50);
        assert_eq!(bars[0].low, 100.00);
        assert_eq!(bars[0].close, 100.25);
        assert_eq!(bars[0].volume, 6);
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
    }
}
