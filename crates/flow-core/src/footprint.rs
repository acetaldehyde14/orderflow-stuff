use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::profile::value_area;
use crate::types::{tick_price, Side};

/// Snapshot schema for per-bar footprint payloads. Bump when the cached or
/// streamed candle shape changes so stale files rebuild instead of rendering
/// empty imprints.
pub const FOOTPRINT_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FootprintConfig {
    pub imbalance_ratio: f64,
    pub min_volume: u32,
    pub stack_len: usize,
    pub hvn_multiple: f64,
}

impl Default for FootprintConfig {
    fn default() -> Self {
        Self {
            imbalance_ratio: 3.0,
            min_volume: 6,
            stack_len: 3,
            hvn_multiple: 2.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FootprintLevel {
    pub price: f64,
    pub bid_volume: u64,
    pub ask_volume: u64,
    pub delta: i64,
    pub buy_imbalance: bool,
    pub sell_imbalance: bool,
    pub high_volume_node: bool,
}

/// Compact `[price, bid_volume, ask_volume]` row used by snapshots and caches.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FootprintRow(pub f64, pub u64, pub u64);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FootprintBar {
    pub tick_size: f64,
    #[serde(default)]
    pub levels: Vec<FootprintLevel>,
    /// Compact sorted `[price, bid_vol, ask_vol]` tuples. Clients may rebuild
    /// `levels` from these rows when the verbose objects are omitted.
    #[serde(default)]
    pub rows: Vec<FootprintRow>,
    #[serde(default)]
    pub unfinished_high: bool,
    #[serde(default)]
    pub unfinished_low: bool,
    #[serde(default)]
    pub stacked_buy: Vec<(f64, f64)>,
    #[serde(default)]
    pub stacked_sell: Vec<(f64, f64)>,
    #[serde(default)]
    pub poc: Option<f64>,
    #[serde(default)]
    pub vah: Option<f64>,
    #[serde(default)]
    pub val: Option<f64>,
    #[serde(skip)]
    cfg: FootprintConfig,
    #[serde(skip)]
    raw: BTreeMap<i64, (u64, u64)>,
}

impl FootprintBar {
    pub fn new(tick_size: f64, cfg: FootprintConfig) -> Self {
        Self {
            tick_size,
            levels: Vec::new(),
            rows: Vec::new(),
            unfinished_high: false,
            unfinished_low: false,
            stacked_buy: Vec::new(),
            stacked_sell: Vec::new(),
            poc: None,
            vah: None,
            val: None,
            cfg,
            raw: BTreeMap::new(),
        }
    }

    pub fn add(&mut self, tick: i64, side: Side, size: u32) {
        let entry = self.raw.entry(tick).or_insert((0, 0));
        match side {
            // Bid volume = sell aggressor hitting the bid.
            Side::Sell => entry.0 += size as u64,
            // Ask volume = buy aggressor lifting the ask.
            Side::Buy => entry.1 += size as u64,
            Side::None => {
                entry.0 += size as u64 / 2;
                entry.1 += size as u64 - size as u64 / 2;
            }
        }
    }

    pub fn finalize(&mut self) {
        self.levels.clear();
        self.rows.clear();
        self.stacked_buy.clear();
        self.stacked_sell.clear();
        self.unfinished_high = false;
        self.unfinished_low = false;
        self.poc = None;
        self.vah = None;
        self.val = None;
        if self.raw.is_empty() {
            self.hydrate_from_rows();
            return;
        }

        let total: u64 = self.raw.values().map(|(b, a)| b + a).sum();
        let avg = total as f64 / self.raw.len() as f64;
        let ticks: Vec<i64> = self.raw.keys().copied().collect();

        for &tick in &ticks {
            let (bid, ask) = self.raw[&tick];
            let below = self.raw.get(&(tick - 1)).map(|v| v.0).unwrap_or(0);
            let above = self.raw.get(&(tick + 1)).map(|v| v.1).unwrap_or(0);
            let buy_imbalance = ask >= self.cfg.min_volume as u64
                && below > 0
                && (ask as f64) >= self.cfg.imbalance_ratio * below as f64;
            let sell_imbalance = bid >= self.cfg.min_volume as u64
                && above > 0
                && (bid as f64) >= self.cfg.imbalance_ratio * above as f64;
            let vol = bid + ask;
            let price = tick_price(tick, self.tick_size);
            self.levels.push(FootprintLevel {
                price,
                bid_volume: bid,
                ask_volume: ask,
                delta: ask as i64 - bid as i64,
                buy_imbalance,
                sell_imbalance,
                high_volume_node: avg > 0.0 && vol as f64 >= self.cfg.hvn_multiple * avg,
            });
            self.rows.push(FootprintRow(price, bid, ask));
        }

        if let (Some(low), Some(high)) = (self.levels.first(), self.levels.last()) {
            self.unfinished_low = low.bid_volume > 0 && low.ask_volume > 0;
            self.unfinished_high = high.bid_volume > 0 && high.ask_volume > 0;
        }

        self.stacked_buy = stacked_ranges(&self.levels, true, self.cfg.stack_len);
        self.stacked_sell = stacked_ranges(&self.levels, false, self.cfg.stack_len);
        self.apply_value_area();
    }

    /// Rebuild verbose `levels` from compact `rows` after a cache/JSON load.
    pub fn hydrate_from_rows(&mut self) {
        if !self.levels.is_empty() || self.rows.is_empty() {
            if self.poc.is_none() {
                self.apply_value_area();
            }
            return;
        }
        self.levels = self
            .rows
            .iter()
            .map(|row| FootprintLevel {
                price: row.0,
                bid_volume: row.1,
                ask_volume: row.2,
                delta: row.2 as i64 - row.1 as i64,
                buy_imbalance: false,
                sell_imbalance: false,
                high_volume_node: false,
            })
            .collect();
        self.apply_value_area();
    }

    fn apply_value_area(&mut self) {
        if self.levels.is_empty() {
            return;
        }
        let weights: Vec<f64> = self
            .levels
            .iter()
            .map(|lvl| (lvl.bid_volume + lvl.ask_volume) as f64)
            .collect();
        if let Some(va) = value_area(&weights, 0.70) {
            self.poc = Some(self.levels[va.poc_index].price);
            self.vah = Some(self.levels[va.vah_index].price);
            self.val = Some(self.levels[va.val_index].price);
        }
    }
}

/// Aggregate raw tick levels into `interval`-tick buckets. `interval` of 1
/// returns the original rows. Bucket price is the lowest tick in the group.
pub fn bucket_levels(levels: &[FootprintLevel], tick_size: f64, interval: u32) -> Vec<FootprintLevel> {
    let step = interval.max(1) as i64;
    if step == 1 || levels.is_empty() {
        return levels.to_vec();
    }
    let tick = tick_size.max(1e-9);
    let mut grouped: BTreeMap<i64, (u64, u64)> = BTreeMap::new();
    for lvl in levels {
        let ticks = (lvl.price / tick).round() as i64;
        let bucket = ticks.div_euclid(step) * step;
        let entry = grouped.entry(bucket).or_insert((0, 0));
        entry.0 += lvl.bid_volume;
        entry.1 += lvl.ask_volume;
    }
    grouped
        .into_iter()
        .map(|(bucket, (bid, ask))| FootprintLevel {
            price: tick_price(bucket, tick),
            bid_volume: bid,
            ask_volume: ask,
            delta: ask as i64 - bid as i64,
            buy_imbalance: false,
            sell_imbalance: false,
            high_volume_node: false,
        })
        .collect()
}

fn stacked_ranges(levels: &[FootprintLevel], buy: bool, stack_len: usize) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut run_start: Option<usize> = None;
    for (i, lvl) in levels.iter().enumerate() {
        let hit = if buy {
            lvl.buy_imbalance
        } else {
            lvl.sell_imbalance
        };
        if hit {
            if run_start.is_none() {
                run_start = Some(i);
            }
        } else if let Some(start) = run_start.take() {
            if i - start >= stack_len {
                out.push((levels[start].price, levels[i - 1].price));
            }
        }
    }
    if let Some(start) = run_start {
        if levels.len() - start >= stack_len {
            out.push((levels[start].price, levels[levels.len() - 1].price));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagonal_buy_imbalance_and_unfinished_auction() {
        let mut bar = FootprintBar::new(0.25, FootprintConfig {
            imbalance_ratio: 3.0,
            min_volume: 10,
            stack_len: 3,
            hvn_multiple: 2.0,
        });
        // tick 400 = 100.00, 401 = 100.25, 402 = 100.50
        bar.add(400, Side::Sell, 10); // bid vol at 100.00
        bar.add(400, Side::Buy, 4);
        bar.add(401, Side::Buy, 40); // ask vol at 100.25 vs bid 10 below → 4.0x
        bar.add(401, Side::Sell, 5);
        bar.add(402, Side::Buy, 8);
        bar.add(402, Side::Sell, 8);
        bar.finalize();

        let mid = bar.levels.iter().find(|l| (l.price - 100.25).abs() < 1e-9).unwrap();
        assert!(mid.buy_imbalance);
        assert_eq!(mid.delta, 35);
        assert!(bar.unfinished_high);
        assert!(bar.unfinished_low);
        assert_eq!(bar.rows.len(), 3);
        assert_eq!(bar.rows[1], FootprintRow(100.25, 5, 40));
        assert_eq!(bar.poc, Some(100.25));
    }

    #[test]
    fn stacked_sell_imbalances() {
        let mut bar = FootprintBar::new(1.0, FootprintConfig {
            imbalance_ratio: 3.0,
            min_volume: 5,
            stack_len: 3,
            hvn_multiple: 10.0,
        });
        // Sell imbalance at P compares bid_vol(P) to ask_vol(P+1).
        for tick in 10..13 {
            bar.add(tick, Side::Sell, 30);
            bar.add(tick + 1, Side::Buy, 5);
        }
        bar.finalize();
        assert!(!bar.stacked_sell.is_empty());
    }

    #[test]
    fn tick_interval_groups_adjacent_prices() {
        let mut bar = FootprintBar::new(0.25, FootprintConfig::default());
        bar.add(400, Side::Sell, 4); // 100.00
        bar.add(401, Side::Buy, 6); // 100.25
        bar.add(402, Side::Sell, 3); // 100.50
        bar.add(403, Side::Buy, 9); // 100.75
        bar.finalize();

        let grouped = bucket_levels(&bar.levels, 0.25, 4);
        assert_eq!(grouped.len(), 1);
        assert!((grouped[0].price - 100.00).abs() < 1e-9);
        assert_eq!(grouped[0].bid_volume, 7);
        assert_eq!(grouped[0].ask_volume, 15);
        assert_eq!(grouped[0].delta, 8);
    }

    #[test]
    fn compact_rows_round_trip_rebuilds_levels() {
        let mut bar = FootprintBar::new(0.25, FootprintConfig::default());
        bar.add(400, Side::Sell, 8);
        bar.add(401, Side::Buy, 12);
        bar.finalize();

        let json = serde_json::to_value(&bar).unwrap();
        assert!(json.get("rows").and_then(|v| v.as_array()).unwrap().len() == 2);
        assert_eq!(json["rows"][0][1], 8);
        assert_eq!(json["rows"][0][2], 0);

        let mut compact = json.clone();
        compact.as_object_mut().unwrap().remove("levels");
        let mut restored: FootprintBar = serde_json::from_value(compact).unwrap();
        restored.hydrate_from_rows();
        assert_eq!(restored.levels.len(), 2);
        assert_eq!(restored.levels[0].bid_volume, 8);
        assert_eq!(restored.levels[1].ask_volume, 12);
        assert_eq!(restored.poc, bar.poc);
    }
}
