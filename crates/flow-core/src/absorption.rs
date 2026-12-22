use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::book::RestingBook;
use crate::f64_to_price;
use crate::price_to_f64;
use crate::sweeps::SweepEvent;
use crate::types::{tick_index, Side, Trade};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbsorptionMode {
    BookReload,
    TbboRejection,
}

impl AbsorptionMode {
    pub fn from_book(has_depth: bool) -> Self {
        if has_depth {
            Self::BookReload
        } else {
            Self::TbboRejection
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbsorbedSide {
    Buyer,
    Seller,
    None,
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
    pub mode: AbsorptionMode,
    pub held: bool,
    #[serde(default)]
    pub from_sweep: bool,
}

/// Aggressive multi-level sweep that failed to extend and was absorbed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SweepAbsorptionEvent {
    pub ts_event: u64,
    pub sweep_ts: u64,
    pub instrument_id: u32,
    pub price: f64,
    pub start_price: f64,
    pub end_price: f64,
    pub levels_swept: u32,
    pub swept_size: u32,
    pub absorbed_contracts: u32,
    pub aggressor: Side,
    /// `buyer` when resting bids absorbed a sell sweep; `seller` when resting asks absorbed a buy sweep.
    pub absorbed_side: AbsorbedSide,
    pub mode: AbsorptionMode,
    pub reloaded: bool,
    pub iceberg: bool,
    pub zone_start_ns: u64,
    pub zone_end_ns: Option<u64>,
    pub mitigated: bool,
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
    from_sweep: bool,
}

#[derive(Debug, Clone)]
struct PendingSweep {
    sweep: SweepEvent,
    displayed_before: u32,
}

#[derive(Debug, Clone)]
pub struct AbsorptionDetector {
    cfg: AbsorptionConfig,
    tick_size: f64,
    clusters: HashMap<(u32, i64, Side), Cluster>,
    pending_sweeps: Vec<PendingSweep>,
    pub events: Vec<AbsorptionEvent>,
    pub sweep_absorptions: Vec<SweepAbsorptionEvent>,
    max_events: usize,
}

impl AbsorptionDetector {
    pub fn new(tick_size: f64, cfg: AbsorptionConfig, max_events: usize) -> Self {
        Self {
            cfg,
            tick_size,
            clusters: HashMap::new(),
            pending_sweeps: Vec::new(),
            events: Vec::new(),
            sweep_absorptions: Vec::new(),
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
            from_sweep: false,
        });
        if trade.ts_event.saturating_sub(cluster.last_ts) > self.cfg.window_ns {
            cluster.ts_event = trade.ts_event;
            cluster.volume = 0;
            cluster.displayed_before = displayed;
            cluster.from_sweep = false;
        }
        cluster.volume = cluster.volume.saturating_add(trade.size);
        cluster.last_ts = trade.ts_event;
    }

    pub fn on_sweep(&mut self, sweep: &SweepEvent, book: &RestingBook) {
        if sweep.direction == Side::None {
            return;
        }
        let extreme = f64_to_price(sweep.end_price);
        let resting = sweep.direction.opposite();
        let displayed = book.size_at(resting, extreme);
        let key = (sweep.instrument_id, extreme, sweep.direction);
        let cluster = self.clusters.entry(key).or_insert(Cluster {
            ts_event: sweep.ts_event,
            instrument_id: sweep.instrument_id,
            price: extreme,
            aggressor: sweep.direction,
            volume: 0,
            displayed_before: displayed,
            last_ts: sweep.ts_event,
            from_sweep: true,
        });
        cluster.from_sweep = true;
        cluster.volume = cluster.volume.max(sweep.total_size);
        cluster.last_ts = sweep.ts_event;
        if cluster.displayed_before == 0 {
            cluster.displayed_before = displayed;
        }
        self.pending_sweeps.push(PendingSweep {
            sweep: sweep.clone(),
            displayed_before: displayed,
        });
        if self.pending_sweeps.len() > self.max_events {
            let drop = self.pending_sweeps.len() - self.max_events;
            self.pending_sweeps.drain(0..drop);
        }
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
        self.evaluate_sweeps(trade, book);
        self.mitigate_zones(trade);
    }

    fn evaluate_sweeps(&mut self, trade: &Trade, book: &RestingBook) {
        let pending = std::mem::take(&mut self.pending_sweeps);
        for item in pending {
            if item.sweep.instrument_id != trade.instrument_id {
                self.pending_sweeps.push(item);
                continue;
            }
            if trade.ts_event < item.sweep.ts_event {
                self.pending_sweeps.push(item);
                continue;
            }
            if trade.ts_event.saturating_sub(item.sweep.ts_event) > self.cfg.window_ns {
                continue;
            }
            let extreme = f64_to_price(item.sweep.end_price);
            let moved =
                tick_index(trade.price, self.tick_size) - tick_index(extreme, self.tick_size);
            let rejected = match item.sweep.direction {
                Side::Buy => moved <= -self.cfg.reject_ticks,
                Side::Sell => moved >= self.cfg.reject_ticks,
                Side::None => false,
            };
            let broke = match item.sweep.direction {
                Side::Buy => moved >= self.cfg.reject_ticks + 1,
                Side::Sell => moved <= -(self.cfg.reject_ticks + 1),
                Side::None => false,
            };
            if broke {
                continue;
            }
            if !rejected {
                self.pending_sweeps.push(item);
                continue;
            }
            self.emit_sweep_absorption(&item, trade, book);
        }
    }

    fn emit_sweep_absorption(&mut self, pending: &PendingSweep, trade: &Trade, book: &RestingBook) {
        let sweep = &pending.sweep;
        if sweep.total_size < self.cfg.min_aggressive.min(8) {
            return;
        }
        let extreme = f64_to_price(sweep.end_price);
        let resting = sweep.direction.opposite();
        let after = book.size_at(resting, extreme);
        let book_mode = book.has_depth();
        let reloaded = book_mode
            && pending.displayed_before > 0
            && after as f64 >= pending.displayed_before as f64 * self.cfg.reload_ratio;
        let iceberg = book_mode
            && pending.displayed_before > 0
            && sweep.total_size > pending.displayed_before.saturating_mul(2);
        let held = if book_mode {
            reloaded || after > 0 || iceberg
        } else {
            true
        };
        if !held {
            return;
        }
        let absorbed_side = match sweep.direction {
            Side::Buy => AbsorbedSide::Seller,
            Side::Sell => AbsorbedSide::Buyer,
            Side::None => AbsorbedSide::None,
        };
        let event = SweepAbsorptionEvent {
            ts_event: trade.ts_event,
            sweep_ts: sweep.ts_event,
            instrument_id: sweep.instrument_id,
            price: sweep.end_price,
            start_price: sweep.start_price,
            end_price: sweep.end_price,
            levels_swept: sweep.levels_swept,
            swept_size: sweep.total_size,
            absorbed_contracts: sweep.total_size,
            aggressor: sweep.direction,
            absorbed_side,
            mode: AbsorptionMode::from_book(book_mode),
            reloaded,
            iceberg,
            zone_start_ns: sweep.ts_event,
            zone_end_ns: None,
            mitigated: false,
        };
        self.sweep_absorptions.push(event);
        if self.sweep_absorptions.len() > self.max_events {
            let drop = self.sweep_absorptions.len() - self.max_events;
            self.sweep_absorptions.drain(0..drop);
        }
        let cluster = Cluster {
            ts_event: sweep.ts_event,
            instrument_id: sweep.instrument_id,
            price: extreme,
            aggressor: sweep.direction,
            volume: sweep.total_size.max(self.cfg.min_aggressive),
            displayed_before: pending.displayed_before,
            last_ts: trade.ts_event,
            from_sweep: true,
        };
        self.try_emit(&cluster, trade, book, true);
    }

    fn mitigate_zones(&mut self, trade: &Trade) {
        for zone in &mut self.sweep_absorptions {
            if zone.mitigated || zone.instrument_id != trade.instrument_id {
                continue;
            }
            if trade.ts_event < zone.ts_event {
                continue;
            }
            let extreme = f64_to_price(zone.price);
            let moved =
                tick_index(trade.price, self.tick_size) - tick_index(extreme, self.tick_size);
            let broken = match zone.aggressor {
                Side::Buy => moved >= self.cfg.reject_ticks + 1,
                Side::Sell => moved <= -(self.cfg.reject_ticks + 1),
                Side::None => false,
            };
            if broken {
                zone.mitigated = true;
                zone.zone_end_ns = Some(trade.ts_event);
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
            mode: AbsorptionMode::from_book(book_mode),
            held,
            from_sweep: cluster.from_sweep,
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
        assert_eq!(d.events[0].mode, AbsorptionMode::TbboRejection);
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
        assert_eq!(d.events[0].mode, AbsorptionMode::BookReload);
        let _ = BookLevel {
            price: 0,
            size: 0,
            count: 0,
        };
    }

    #[test]
    fn sweep_that_rejects_emits_linked_absorption_zone() {
        let mut d = AbsorptionDetector::new(0.25, AbsorptionConfig::default(), 10);
        let mut book = RestingBook::default();
        book.asks.insert(f64_to_price(100.75), 20);
        let sweep = SweepEvent {
            ts_event: 1_000,
            ts_recv: 1_200,
            instrument_id: 1,
            direction: Side::Buy,
            start_price: 100.00,
            end_price: 100.75,
            levels_swept: 4,
            total_size: 30,
            duration_ns: 200,
            grouped_by_f_last: true,
        };
        d.on_sweep(&sweep, &book);
        let reject = trade(2_000, 100.50, 2, Side::Sell);
        d.evaluate(&reject, &book);
        assert_eq!(d.sweep_absorptions.len(), 1);
        let ev = &d.sweep_absorptions[0];
        assert_eq!(ev.absorbed_side, AbsorbedSide::Seller);
        assert_eq!(ev.levels_swept, 4);
        assert_eq!(ev.absorbed_contracts, 30);
        assert!((ev.price - 100.75).abs() < 1e-9);
        assert!(!ev.mitigated);
        assert!(d.events.iter().any(|e| e.from_sweep));

        let through = trade(3_000, 101.25, 4, Side::Buy);
        d.evaluate(&through, &book);
        assert!(d.sweep_absorptions[0].mitigated);
        assert_eq!(d.sweep_absorptions[0].zone_end_ns, Some(3_000));
    }

    #[test]
    fn sweep_that_extends_is_not_absorption() {
        let mut d = AbsorptionDetector::new(0.25, AbsorptionConfig::default(), 10);
        let book = RestingBook::default();
        let sweep = SweepEvent {
            ts_event: 1_000,
            ts_recv: 1_200,
            instrument_id: 1,
            direction: Side::Buy,
            start_price: 100.00,
            end_price: 100.75,
            levels_swept: 4,
            total_size: 30,
            duration_ns: 200,
            grouped_by_f_last: true,
        };
        d.on_sweep(&sweep, &book);
        let extend = trade(2_000, 101.25, 6, Side::Buy);
        d.evaluate(&extend, &book);
        assert!(d.sweep_absorptions.is_empty());
    }
}
