use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::price_to_f64;
use crate::types::{Side, Trade};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SweepConfig {
    pub min_levels: u32,
    pub min_size: u32,
    pub burst_ns: u64,
}

impl Default for SweepConfig {
    fn default() -> Self {
        Self {
            min_levels: 3,
            min_size: 8,
            burst_ns: 5_000_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SweepEvent {
    pub ts_event: u64,
    pub ts_recv: u64,
    pub instrument_id: u32,
    pub direction: Side,
    pub start_price: f64,
    pub end_price: f64,
    pub levels_swept: u32,
    pub total_size: u32,
    pub duration_ns: u64,
    pub grouped_by_f_last: bool,
}

#[derive(Debug, Clone)]
struct OpenSweep {
    instrument_id: u32,
    side: Side,
    ts_event: u64,
    first_recv: u64,
    last_recv: u64,
    start_price: i64,
    end_price: i64,
    price_set: HashSet<i64>,
    total_size: u32,
    saw_last: bool,
}

#[derive(Debug, Clone)]
pub struct SweepDetector {
    cfg: SweepConfig,
    open: Option<OpenSweep>,
    pub emitted: u64,
    pub events: Vec<SweepEvent>,
    max_events: usize,
}

impl SweepDetector {
    pub fn new(cfg: SweepConfig, max_events: usize) -> Self {
        Self {
            cfg,
            open: None,
            emitted: 0,
            events: Vec::new(),
            max_events,
        }
    }

    pub fn on_trade(&mut self, trade: &Trade, side: Side) -> Option<SweepEvent> {
        if side == Side::None {
            return self.flush();
        }
        let continue_group = if let Some(open) = &self.open {
            let same_inst = open.instrument_id == trade.instrument_id;
            let same_side = open.side == side;
            let same_event = open.ts_event == trade.ts_event;
            let burst = trade.ts_recv.saturating_sub(open.last_recv) <= self.cfg.burst_ns;
            same_inst && same_side && (same_event || (!open.saw_last && burst))
        } else {
            false
        };

        let mut finished = None;
        if !continue_group {
            finished = self.flush();
        }
        if self.open.is_none() {
            let mut price_set = HashSet::new();
            price_set.insert(trade.price);
            self.open = Some(OpenSweep {
                instrument_id: trade.instrument_id,
                side,
                ts_event: trade.ts_event,
                first_recv: trade.ts_recv,
                last_recv: trade.ts_recv,
                start_price: trade.price,
                end_price: trade.price,
                price_set,
                total_size: trade.size,
                saw_last: trade.is_last(),
            });
        } else if let Some(open) = self.open.as_mut() {
            open.last_recv = trade.ts_recv;
            open.end_price = if side == Side::Buy {
                open.end_price.max(trade.price)
            } else {
                open.end_price.min(trade.price)
            };
            open.total_size = open.total_size.saturating_add(trade.size);
            open.price_set.insert(trade.price);
            if trade.is_last() {
                open.saw_last = true;
            }
        }

        if trade.is_last() {
            let closed = self.flush();
            return closed.or(finished);
        }
        finished
    }

    pub fn flush(&mut self) -> Option<SweepEvent> {
        let open = self.open.take()?;
        let levels = open.price_set.len() as u32;
        if levels < self.cfg.min_levels || open.total_size < self.cfg.min_size {
            return None;
        }
        let event = SweepEvent {
            ts_event: open.ts_event,
            ts_recv: open.last_recv,
            instrument_id: open.instrument_id,
            direction: open.side,
            start_price: price_to_f64(open.start_price),
            end_price: price_to_f64(open.end_price),
            levels_swept: levels,
            total_size: open.total_size,
            duration_ns: open.last_recv.saturating_sub(open.first_recv),
            grouped_by_f_last: open.saw_last,
        };
        self.emitted += 1;
        self.events.push(event.clone());
        if self.events.len() > self.max_events {
            let drop = self.events.len() - self.max_events;
            self.events.drain(0..drop);
        }
        Some(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::f64_to_price;
    use crate::F_LAST;

    fn tr(ts: u64, px: f64, size: u32, last: bool) -> Trade {
        Trade {
            ts_event: ts,
            ts_recv: ts,
            instrument_id: 1,
            price: f64_to_price(px),
            size,
            side: Side::Buy,
            flags: if last { F_LAST } else { 0 },
            sequence: 1,
            bid_px: None,
            ask_px: None,
            bid_sz: None,
            ask_sz: None,
        }
    }

    #[test]
    fn groups_multi_level_event_on_f_last() {
        let mut d = SweepDetector::new(SweepConfig::default(), 20);
        let ts = 1_000_000;
        assert!(d.on_trade(&tr(ts, 100.00, 4, false), Side::Buy).is_none());
        assert!(d.on_trade(&tr(ts, 100.25, 5, false), Side::Buy).is_none());
        let ev = d
            .on_trade(&tr(ts, 100.50, 6, true), Side::Buy)
            .expect("sweep");
        assert_eq!(ev.levels_swept, 3);
        assert_eq!(ev.total_size, 15);
        assert_eq!(ev.direction, Side::Buy);
        assert!(ev.grouped_by_f_last);
        assert!((ev.start_price - 100.00).abs() < 1e-9);
        assert!((ev.end_price - 100.50).abs() < 1e-9);
    }

    #[test]
    fn single_level_prints_are_not_sweeps() {
        let mut d = SweepDetector::new(SweepConfig::default(), 20);
        assert!(d.on_trade(&tr(1, 100.00, 20, true), Side::Buy).is_none());
        assert!(d.events.is_empty());
    }
}
