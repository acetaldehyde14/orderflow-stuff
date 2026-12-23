use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::profile::value_area;
use crate::types::{tick_index, tick_price, Side, Trade};

const DAY_NS: u64 = 86_400_000_000_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeLevel {
    pub price: f64,
    pub volume: u64,
    pub buy_volume: u64,
    pub sell_volume: u64,
    pub delta: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeProfile {
    pub window_days: u32,
    pub tick_size: f64,
    pub total_volume: u64,
    pub poc: f64,
    pub vah: f64,
    pub val: f64,
    pub value_area_fraction: f64,
    pub levels: Vec<VolumeLevel>,
}

#[derive(Debug, Clone)]
pub struct RollingVolumeProfile {
    tick_size: f64,
    window_days: u32,
    fraction: f64,
    days: BTreeMap<u64, BTreeMap<i64, (u64, u64)>>,
}

impl RollingVolumeProfile {
    pub fn new(tick_size: f64, window_days: u32, fraction: f64) -> Self {
        Self {
            tick_size,
            window_days,
            fraction,
            days: BTreeMap::new(),
        }
    }

    pub fn on_trade(&mut self, trade: &Trade, side: Side) {
        if !trade.valid_for(self.tick_size) {
            return;
        }
        let day = trade.ts_event / DAY_NS;
        let tick = tick_index(trade.price, self.tick_size);
        let entry = self
            .days
            .entry(day)
            .or_default()
            .entry(tick)
            .or_insert((0, 0));
        match side {
            Side::Buy => entry.0 += trade.size as u64,
            Side::Sell => entry.1 += trade.size as u64,
            Side::None => {
                entry.0 += trade.size as u64 / 2;
                entry.1 += trade.size as u64 - trade.size as u64 / 2;
            }
        }
        self.evict(*self.days.keys().next_back().unwrap());
    }

    fn evict(&mut self, latest_day: u64) {
        let min_day = latest_day.saturating_sub(self.window_days.saturating_sub(1) as u64);
        self.days.retain(|d, _| *d >= min_day);
    }

    pub fn snapshot(&self) -> VolumeProfile {
        let mut merged: BTreeMap<i64, (u64, u64)> = BTreeMap::new();
        for day in self.days.values() {
            for (tick, (buy, sell)) in day {
                let e = merged.entry(*tick).or_insert((0, 0));
                e.0 += buy;
                e.1 += sell;
            }
        }
        if merged.is_empty() {
            return VolumeProfile {
                window_days: self.window_days,
                tick_size: self.tick_size,
                total_volume: 0,
                poc: 0.0,
                vah: 0.0,
                val: 0.0,
                value_area_fraction: self.fraction,
                levels: Vec::new(),
            };
        }

        let min_tick = *merged.keys().next().unwrap();
        let max_tick = *merged.keys().next_back().unwrap();
        let mut levels = Vec::new();
        let mut weights = Vec::new();
        // Avoid allocating billions of empty levels across malformed gaps.
        let ticks: Box<dyn Iterator<Item = i64> + '_> = if max_tick.abs_diff(min_tick) > 100_000 {
            Box::new(merged.keys().copied())
        } else {
            Box::new(min_tick..=max_tick)
        };
        for tick in ticks {
            let (buy, sell) = merged.get(&tick).copied().unwrap_or((0, 0));
            let volume = buy + sell;
            weights.push(volume as f64);
            levels.push(VolumeLevel {
                price: tick_price(tick, self.tick_size),
                volume,
                buy_volume: buy,
                sell_volume: sell,
                delta: buy as i64 - sell as i64,
            });
        }
        let total_volume: u64 = levels.iter().map(|l| l.volume).sum();
        let va = value_area(&weights, self.fraction).unwrap();
        VolumeProfile {
            window_days: self.window_days,
            tick_size: self.tick_size,
            total_volume,
            poc: levels[va.poc_index].price,
            vah: levels[va.vah_index].price,
            val: levels[va.val_index].price,
            value_area_fraction: self.fraction,
            levels,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::f64_to_price;

    fn trade(day: u64, px: f64, size: u32, side: Side) -> Trade {
        let ts = day * DAY_NS + 1_000;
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
    fn rolling_window_drops_old_days_and_finds_poc() {
        let mut vp = RollingVolumeProfile::new(0.25, 7, 0.70);
        vp.on_trade(&trade(10, 100.00, 50, Side::Buy), Side::Buy);
        vp.on_trade(&trade(18, 100.25, 10, Side::Sell), Side::Sell);
        vp.on_trade(&trade(18, 100.50, 80, Side::Buy), Side::Buy);
        vp.on_trade(&trade(18, 100.75, 20, Side::Sell), Side::Sell);
        let snap = vp.snapshot();
        // Day 10 is outside the trailing 7-day window that ends on day 18.
        assert_eq!(snap.total_volume, 110);
        assert!((snap.poc - 100.50).abs() < 1e-9);
        assert!(snap.val <= snap.poc && snap.poc <= snap.vah);
        let poc_level = snap
            .levels
            .iter()
            .find(|l| (l.price - 100.50).abs() < 1e-9)
            .unwrap();
        assert_eq!(poc_level.buy_volume, 80);
        assert_eq!(poc_level.delta, 80);
    }
}
