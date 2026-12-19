use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::book::RestingBook;
use crate::price_to_f64;
use crate::types::{tick_index, Side, Trade};
use crate::sweeps::SweepEvent;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct AbsorptionConfig {
    pub min_aggressive: u32,
    pub reload_ratio: f64,
    pub reject_ticks: i64,
    pub window_ns: u64,
}

impl Default for AbsorptionConfig {
    fn default() -> Self {
        Self {
            min_aggressive: 25,
            reload_ratio: 0.6,
            reject_ticks: 1,
            window_ns: 2_000_000_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AbsorptionEvent {
    pub ts_event: u64,
    pub instrument_id: u32,
    pub price: f64,
    pub aggressor: Side,
    pub aggressive_volume: u32,
    pub displayed_before: u32,
    pub displayed_after: u32,
    pub reloaded: bool,
    pub iceberg: bool,
    pub mode: String,
    pub held: bool,
}

#[derive(Debug, Clone)]
struct Cluster {
    ts_event: u64,
    instrument_id: u32,
    price: i64,
    aggressor: Side,
    volume: u32,
    displayed_before: u32,
    last_ts: u64,
}

#[derive(Debug, Clone)]
pub struct AbsorptionDetector {
    cfg: AbsorptionConfig,
    tick_size: f64,
    clusters: HashMap<(u32, i64, Side), Cluster>,
    pub events: Vec<AbsorptionEvent>,
    max_events: usize,
}

impl AbsorptionDetector {
    pub fn new(tick_size: f64, cfg: AbsorptionConfig, max_events: usize) -> Self {
        Self {
            cfg,
            tick_size,
            clusters: HashMap::new(),
            events: Vec::new(),
            max_events,
        }
    }

    pub fn on_trade(&mut self, trade: &Trade, side: Side, book: &RestingBook) {
        if side == Side::None {
            return;
        }
        // Resting side that absorbed the aggression.
        let resting = side.opposite();
        let displayed = book.size_at(resting, trade.price);
        let key = (trade.instrument_id, trade.price, side);
        let cluster = self.clusters.entry(key).or_insert(Cluster {
            ts_event: trade.ts_event,
            instrument_id: trade.instrument_id,
            price: trade.price,
            aggressor: side,
            volume: 0,
            displayed_before: displayed,
            last_ts: trade.ts_event,
        });
        if trade.ts_event.saturating_sub(cluster.last_ts) > self.cfg.window_ns {
            cluster.ts_event = trade.ts_event;
            cluster.volume = 0;
            cluster.displayed_before = displayed;
        }
        cluster.volume = cluster.volume.saturating_add(trade.size);
        cluster.last_ts = trade.ts_event;
    }

    pub fn on_sweep(&mut self, sweep: &SweepEvent, book: &RestingBook) {
        // A sweep that fails to extend is evaluated by later rejection checks.
        let _ = (sweep, book);
    }

    pub fn evaluate(&mut self, trade: &Trade, book: &RestingBook) {
        let keys: Vec<_> = self.clusters.keys().copied().collect();
        for key in keys {
            let Some(cluster) = self.clusters.get(&key).cloned() else {
                continue;
            };
            if cluster.instrument_id != trade.instrument_id {
                continue;
            }
            if trade.ts_event.saturating_sub(cluster.last_ts) > self.cfg.window_ns {
                self.try_emit(&cluster, trade, book, false);
                self.clusters.remove(&key);
                continue;
            }
            if cluster.volume < self.cfg.min_aggressive {
                continue;
            }
            let moved = tick_index(trade.price, self.tick_size)
                - tick_index(cluster.price, self.tick_size);
            let rejected = match cluster.aggressor {
                Side::Buy => moved <= -self.cfg.reject_ticks,
                Side::Sell => moved >= self.cfg.reject_ticks,
                Side::None => false,
            };
            let broke = match cluster.aggressor {
                Side::Buy => moved >= self.cfg.reject_ticks + 1,
                Side::Sell => moved <= -(self.cfg.reject_ticks + 1),
                Side::None => false,
            };
            if broke {
                self.clusters.remove(&key);
                continue;
            }
            if rejected {
                self.try_emit(&cluster, trade, book, true);
                self.clusters.remove(&key);
            }
        }
    }

    fn try_emit(&mut self, cluster: &Cluster, trade: &Trade, book: &RestingBook, rejected: bool) {
        if cluster.volume < self.cfg.min_aggressive || !rejected {
            return;
        }
        let resting = cluster.aggressor.opposite();
        let after = book.size_at(resting, cluster.price);
        let book_mode = book.has_depth();
        let reloaded = book_mode
            && cluster.displayed_before > 0
            && after as f64 >= cluster.displayed_before as f64 * self.cfg.reload_ratio;
        let iceberg = book_mode
            && cluster.displayed_before > 0
            && cluster.volume > cluster.displayed_before.saturating_mul(2);
        let held = if book_mode {
            reloaded || after > 0 || iceberg
        } else {
            true
        };
        if !held {
            return;
        }
        let event = AbsorptionEvent {
            ts_event: cluster.ts_event,
            instrument_id: cluster.instrument_id,
            price: price_to_f64(cluster.price),
            aggressor: cluster.aggressor,
            aggressive_volume: cluster.volume,
            displayed_before: cluster.displayed_before,
            displayed_after: after,
            reloaded,
            iceberg,
            mode: if book_mode {
                "book_reload".into()
            } else {
                "tbbo_rejection".into()
            },
            held,
        };
        let _ = trade;
        self.events.push(event);
        if self.events.len() > self.max_events {
            let drop = self.events.len() - self.max_events;
            self.events.drain(0..drop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::f64_to_price;
    use crate::types::BookLevel;
    use crate::F_LAST;

    fn trade(ts: u64, px: f64, size: u32, side: Side) -> Trade {
        Trade {
            ts_event: ts,
            ts_recv: ts,
            instrument_id: 1,
            price: f64_to_price(px),
            size,
            side,
            flags: F_LAST,
            sequence: 1,
            bid_px: None,
            ask_px: None,
            bid_sz: None,
            ask_sz: None,
        }
    }

    #[test]
    fn tbbo_proxy_detects_rejection_after_heavy_buying() {
        let mut d = AbsorptionDetector::new(0.25, AbsorptionConfig::default(), 10);
        let book = RestingBook::default();
        let t1 = trade(1_000, 100.50, 30, Side::Buy);
        d.on_trade(&t1, Side::Buy, &book);
        let t2 = trade(2_000, 100.25, 2, Side::Sell);
        d.evaluate(&t2, &book);
        assert_eq!(d.events.len(), 1);
        assert_eq!(d.events[0].mode, "tbbo_rejection");
        assert_eq!(d.events[0].aggressive_volume, 30);
    }

    #[test]
    fn book_reload_marks_absorption_and_iceberg() {
        let mut d = AbsorptionDetector::new(0.25, AbsorptionConfig::default(), 10);
        let mut book = RestingBook::default();
        book.asks.insert(f64_to_price(100.50), 12);
        book.bids.insert(f64_to_price(100.25), 20);
        let t1 = trade(1_000, 100.50, 40, Side::Buy);
        d.on_trade(&t1, Side::Buy, &book);
        // Resting ask reloads after the hit.
        book.asks.insert(f64_to_price(100.50), 11);
        let t2 = trade(2_000, 100.25, 1, Side::Sell);
        d.evaluate(&t2, &book);
        assert_eq!(d.events.len(), 1);
        assert!(d.events[0].reloaded);
        assert!(d.events[0].iceberg);
        assert_eq!(d.events[0].mode, "book_reload");
        let _ = BookLevel {
            price: 0,
            size: 0,
            count: 0,
        };
    }
}
