use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::types::{tick_price, Side};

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FootprintBar {
    pub tick_size: f64,
    pub levels: Vec<FootprintLevel>,
    pub unfinished_high: bool,
    pub unfinished_low: bool,
    pub stacked_buy: Vec<(f64, f64)>,
    pub stacked_sell: Vec<(f64, f64)>,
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
            unfinished_high: false,
            unfinished_low: false,
            stacked_buy: Vec::new(),
            stacked_sell: Vec::new(),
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
        self.stacked_buy.clear();
        self.stacked_sell.clear();
        self.unfinished_high = false;
        self.unfinished_low = false;
        if self.raw.is_empty() {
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
            self.levels.push(FootprintLevel {
                price: tick_price(tick, self.tick_size),
                bid_volume: bid,
                ask_volume: ask,
                delta: ask as i64 - bid as i64,
                buy_imbalance,
                sell_imbalance,
                high_volume_node: avg > 0.0 && vol as f64 >= self.cfg.hvn_multiple * avg,
            });
        }

        if let (Some(low), Some(high)) = (self.levels.first(), self.levels.last()) {
            self.unfinished_low = low.bid_volume > 0 && low.ask_volume > 0;
            self.unfinished_high = high.bid_volume > 0 && high.ask_volume > 0;
        }

        self.stacked_buy = stacked_ranges(&self.levels, true, self.cfg.stack_len);
        self.stacked_sell = stacked_ranges(&self.levels, false, self.cfg.stack_len);
    }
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
}
