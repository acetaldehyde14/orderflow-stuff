use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::price_to_f64;
use crate::types::{Side, Trade};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct BigTradeConfig {
    pub absolute_size: u32,
    pub percentile: f64,
    pub window: usize,
}

impl Default for BigTradeConfig {
    fn default() -> Self {
        Self {
            absolute_size: 40,
            percentile: 0.99,
            window: 500,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BigTrade {
    pub ts_event: u64,
    pub ts_recv: u64,
    pub instrument_id: u32,
    pub price: f64,
    pub size: u32,
    pub side: Side,
    pub aggregated: bool,
    pub threshold: u32,
}

#[derive(Debug, Clone)]
struct OpenPrint {
    ts_event: u64,
    ts_recv: u64,
    instrument_id: u32,
    price: i64,
    size: u32,
    side: Side,
    parts: u32,
}

#[derive(Debug, Clone)]
pub struct BigTradeDetector {
    cfg: BigTradeConfig,
    recent: VecDeque<u32>,
    open: Option<OpenPrint>,
    pub emitted: u64,
    pub events: Vec<BigTrade>,
    max_events: usize,
    percentile_scratch: Vec<u32>,
}

impl BigTradeDetector {
    pub fn new(cfg: BigTradeConfig, max_events: usize) -> Self {
        Self {
            cfg,
            recent: VecDeque::new(),
            open: None,
            emitted: 0,
            events: Vec::new(),
            max_events,
            percentile_scratch: Vec::new(),
        }
    }

    pub fn on_trade(&mut self, trade: &Trade, side: Side) -> Option<BigTrade> {
        let mut emitted = None;
        let same = self.open.as_ref().is_some_and(|o| {
            o.instrument_id == trade.instrument_id
                && o.ts_event == trade.ts_event
                && o.side == side
                && o.price == trade.price
        });
        if !same {
            emitted = self.close_open();
        }
        if let Some(open) = self.open.as_mut() {
            open.size = open.size.saturating_add(trade.size);
            open.ts_recv = trade.ts_recv;
            open.parts += 1;
        } else {
            self.open = Some(OpenPrint {
                ts_event: trade.ts_event,
                ts_recv: trade.ts_recv,
                instrument_id: trade.instrument_id,
                price: trade.price,
                size: trade.size,
                side,
                parts: 1,
            });
        }
        if trade.is_last() {
            let closed = self.close_open();
            return closed.or(emitted);
        }
        emitted
    }

    fn close_open(&mut self) -> Option<BigTrade> {
        let open = self.open.take()?;
        self.recent.push_back(open.size);
        if self.recent.len() > self.cfg.window {
            self.recent.pop_front();
        }
        let threshold = self.threshold();
        if open.size < threshold {
            return None;
        }
        let event = BigTrade {
            ts_event: open.ts_event,
            ts_recv: open.ts_recv,
            instrument_id: open.instrument_id,
            price: price_to_f64(open.price),
            size: open.size,
            side: open.side,
            aggregated: open.parts > 1,
            threshold,
        };
        self.emitted += 1;
        self.events.push(event.clone());
        if self.events.len() > self.max_events {
            let drop = self.events.len() - self.max_events;
            self.events.drain(0..drop);
        }
        Some(event)
    }

    fn threshold(&mut self) -> u32 {
        let pct = percentile(
            &self.recent,
            self.cfg.percentile,
            &mut self.percentile_scratch,
        )
        .unwrap_or(self.cfg.absolute_size);
        self.cfg.absolute_size.max(pct)
    }
}

fn percentile(values: &VecDeque<u32>, p: f64, scratch: &mut Vec<u32>) -> Option<u32> {
    if values.len() < 20 {
        return None;
    }
    scratch.clear();
    scratch.extend(values.iter().copied());
    let idx = ((scratch.len() as f64 - 1.0) * p).round() as usize;
    let idx = idx.min(scratch.len() - 1);
    scratch.select_nth_unstable_by(idx, |a, b| a.cmp(b));
    Some(scratch[idx])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::f64_to_price;
    use crate::F_LAST;

    fn tr(ts: u64, size: u32, last: bool) -> Trade {
        Trade {
            ts_event: ts,
            ts_recv: ts,
            instrument_id: 1,
            price: f64_to_price(100.0),
            size,
            side: Side::Sell,
            flags: if last { F_LAST } else { 0 },
            sequence: 1,
            bid_px: None,
            ask_px: None,
            bid_sz: None,
            ask_sz: None,
        }
    }

    #[test]
    fn aggregates_same_event_fills_and_flags_absolute_size() {
        let mut d = BigTradeDetector::new(
            BigTradeConfig {
                absolute_size: 40,
                percentile: 0.99,
                window: 50,
            },
            20,
        );
        assert!(d.on_trade(&tr(10, 15, false), Side::Sell).is_none());
        let ev = d.on_trade(&tr(10, 30, true), Side::Sell).unwrap();
        assert_eq!(ev.size, 45);
        assert!(ev.aggregated);
        assert_eq!(ev.side, Side::Sell);
    }

    #[test]
    fn small_prints_are_ignored() {
        let mut d = BigTradeDetector::new(BigTradeConfig::default(), 10);
        assert!(d.on_trade(&tr(1, 3, true), Side::Buy).is_none());
    }
}
