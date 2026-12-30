use std::collections::BTreeMap;

use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::profile::value_area;
use crate::types::{tick_price, Side};

/// Snapshot schema for per-bar footprint payloads. Bump when the cached or
/// streamed candle shape changes so stale files rebuild instead of rendering
/// empty imprints.
pub const FOOTPRINT_SCHEMA_VERSION: u32 = 3;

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

/// In-memory tick cell. One sorted vec replaces the old `levels` + `rows` +
/// `BTreeMap` triple that used to live on every finished candle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FootprintCell {
    pub tick: i32,
    pub bid: u32,
    pub ask: u32,
}

#[derive(Debug, Clone)]
pub struct FootprintBar {
    pub tick_size: f64,
    /// Compact sorted tick cells. API `levels` / `rows` are derived on serialize.
    pub cells: Vec<FootprintCell>,
    pub unfinished_high: bool,
    pub unfinished_low: bool,
    pub stacked_buy: Vec<(f64, f64)>,
    pub stacked_sell: Vec<(f64, f64)>,
    pub poc: Option<f64>,
    pub vah: Option<f64>,
    pub val: Option<f64>,
    cfg: FootprintConfig,
    raw: BTreeMap<i64, (u64, u64)>,
    /// Stacked imbalance ranges match the last `rebuild_from_cells` (may be empty).
    stacked_derived: bool,
}

fn merge_footprint_cells(
    left: Vec<FootprintCell>,
    right: Vec<FootprintCell>,
) -> Vec<FootprintCell> {
    let mut out = Vec::with_capacity(left.len() + right.len());
    let mut i = 0usize;
    let mut j = 0usize;
    while i < left.len() && j < right.len() {
        match left[i].tick.cmp(&right[j].tick) {
            std::cmp::Ordering::Less => {
                out.push(left[i]);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                out.push(right[j]);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                let mut cell = left[i];
                cell.bid = cell.bid.saturating_add(right[j].bid);
                cell.ask = cell.ask.saturating_add(right[j].ask);
                out.push(cell);
                i += 1;
                j += 1;
            }
        }
    }
    out.extend_from_slice(&left[i..]);
    out.extend_from_slice(&right[j..]);
    out
}

impl FootprintBar {
    pub fn new(tick_size: f64, cfg: FootprintConfig) -> Self {
        Self {
            tick_size,
            cells: Vec::new(),
            unfinished_high: false,
            unfinished_low: false,
            stacked_buy: Vec::new(),
            stacked_sell: Vec::new(),
            poc: None,
            vah: None,
            val: None,
            cfg,
            raw: BTreeMap::new(),
            stacked_derived: false,
        }
    }

    fn sort_cells(&mut self) {
        if !self.cells.windows(2).all(|w| w[0].tick <= w[1].tick) {
            self.cells.sort_unstable_by_key(|c| c.tick);
        }
    }

    pub fn add(&mut self, tick: i64, side: Side, size: u32) {
        if size == 0 || i32::try_from(tick).is_err() {
            return;
        }
        if self.raw.is_empty() {
            if !self.cells.is_empty() {
                self.stacked_derived = false;
            }
            for cell in self.cells.drain(..) {
                self.raw.insert(
                    i64::from(cell.tick),
                    (u64::from(cell.bid), u64::from(cell.ask)),
                );
            }
        }
        let entry = self.raw.entry(tick).or_insert((0, 0));
        match side {
            // Bid volume = sell aggressor hitting the bid.
            Side::Sell => entry.0 += size as u64,
            // Ask volume = buy aggressor lifting the ask.
            Side::Buy => entry.1 += size as u64,
            Side::None => {
                entry.1 += size as u64 / 2;
                entry.0 += size as u64 - size as u64 / 2;
            }
        }
    }

    pub fn finalize(&mut self) {
        if self.raw.is_empty() {
            return;
        }
        self.cells = self
            .raw
            .iter()
            .map(|(&tick, &(bid, ask))| FootprintCell {
                tick: tick as i32,
                bid: bid.min(u32::MAX as u64) as u32,
                ask: ask.min(u32::MAX as u64) as u32,
            })
            .collect();
        self.raw.clear();
        self.rebuild_from_cells();
    }

    /// Merge cells without recomputing imbalances. Call `rebuild_from_cells` once after a batch.
    pub fn absorb_cells(&mut self, other: &FootprintBar) {
        self.hydrate_from_rows();
        let mut other_cells = other.cells.clone();
        if other_cells.is_empty() {
            let mut hydrated = other.clone();
            hydrated.hydrate_from_rows();
            other_cells = hydrated.cells;
        }
        if other_cells.is_empty() {
            return;
        }
        self.cells = merge_footprint_cells(std::mem::take(&mut self.cells), other_cells);
        self.raw.clear();
        self.stacked_derived = false;
    }

    pub fn rebuild_from_cells(&mut self) {
        self.rebuild_derived();
    }

    /// Add another bar's bid/ask cells into this bar and recompute imbalances.
    pub fn absorb(&mut self, other: &FootprintBar) {
        self.hydrate_from_rows();
        let mut other_cells = other.cells.clone();
        if other_cells.is_empty() {
            let mut hydrated = other.clone();
            hydrated.hydrate_from_rows();
            other_cells = hydrated.cells;
        }
        if other_cells.is_empty() {
            return;
        }
        self.cells = merge_footprint_cells(std::mem::take(&mut self.cells), other_cells);
        self.raw.clear();
        self.rebuild_from_cells();
    }

    /// Rebuild derived fields from compact cells after a cache/JSON load.
    pub fn hydrate_from_rows(&mut self) {
        if self.cells.is_empty() {
            return;
        }
        self.sort_cells();
        if self.poc.is_none() {
            self.rebuild_from_cells();
        }
    }

    pub fn levels(&self) -> Vec<FootprintLevel> {
        self.materialize_levels()
    }

    pub fn rows(&self) -> Vec<FootprintRow> {
        self.cells
            .iter()
            .map(|cell| {
                FootprintRow(
                    tick_price(cell.tick as i64, self.tick_size),
                    cell.bid as u64,
                    cell.ask as u64,
                )
            })
            .collect()
    }

    fn rebuild_derived(&mut self) {
        let levels = self.materialize_levels();
        if let (Some(low), Some(high)) = (levels.first(), levels.last()) {
            self.unfinished_low = low.bid_volume > 0 && low.ask_volume > 0;
            self.unfinished_high = high.bid_volume > 0 && high.ask_volume > 0;
        } else {
            self.unfinished_low = false;
            self.unfinished_high = false;
        }
        self.stacked_buy = stacked_ranges(&levels, true, self.cfg.stack_len, self.tick_size);
        self.stacked_sell = stacked_ranges(&levels, false, self.cfg.stack_len, self.tick_size);
        self.stacked_derived = true;
        self.apply_value_area(&levels);
    }

    fn materialize_levels(&self) -> Vec<FootprintLevel> {
        if self.cells.is_empty() {
            return Vec::new();
        }
        let total: u64 = self.cells.iter().map(|c| c.bid as u64 + c.ask as u64).sum();
        let avg = total as f64 / self.cells.len() as f64;
        let cells = &self.cells;
        cells
            .iter()
            .enumerate()
            .map(|(i, cell)| {
                let below = if i > 0 {
                    let prev = &cells[i - 1];
                    match cell.tick.checked_sub(1) {
                        Some(want) if prev.tick == want => prev.bid as u64,
                        _ => 0,
                    }
                } else {
                    0
                };
                let above = cells
                    .get(i + 1)
                    .and_then(|next| {
                        cell.tick
                            .checked_add(1)
                            .filter(|&want| next.tick == want)
                            .map(|_| next.ask as u64)
                    })
                    .unwrap_or(0);
                let ask = cell.ask as u64;
                let bid = cell.bid as u64;
                let buy_imbalance = ask >= self.cfg.min_volume as u64
                    && below > 0
                    && (ask as f64) >= self.cfg.imbalance_ratio * below as f64;
                let sell_imbalance = bid >= self.cfg.min_volume as u64
                    && above > 0
                    && (bid as f64) >= self.cfg.imbalance_ratio * above as f64;
                let vol = bid + ask;
                FootprintLevel {
                    price: tick_price(cell.tick as i64, self.tick_size),
                    bid_volume: bid,
                    ask_volume: ask,
                    delta: ask as i64 - bid as i64,
                    buy_imbalance,
                    sell_imbalance,
                    high_volume_node: avg > 0.0 && vol as f64 >= self.cfg.hvn_multiple * avg,
                }
            })
            .collect()
    }

    fn apply_value_area(&mut self, levels: &[FootprintLevel]) {
        if levels.is_empty() {
            return;
        }
        let weights: Vec<f64> = levels
            .iter()
            .map(|lvl| (lvl.bid_volume + lvl.ask_volume) as f64)
            .collect();
        if let Some(va) = value_area(&weights, 0.70) {
            self.poc = Some(levels[va.poc_index].price);
            self.vah = Some(levels[va.vah_index].price);
            self.val = Some(levels[va.val_index].price);
        }
    }

    fn cells_from_rows(tick_size: f64, rows: &[FootprintRow]) -> Vec<FootprintCell> {
        let tick = tick_size.max(1e-9);
        let mut cells: Vec<FootprintCell> = rows
            .iter()
            .map(|row| FootprintCell {
                tick: (row.0 / tick).round() as i32,
                bid: row.1.min(u32::MAX as u64) as u32,
                ask: row.2.min(u32::MAX as u64) as u32,
            })
            .collect();
        cells.sort_by_key(|c| c.tick);
        cells
    }
}

impl Serialize for FootprintBar {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let rows = self.rows();
        let (stacked_buy, stacked_sell) = if self.stacked_derived {
            (self.stacked_buy.clone(), self.stacked_sell.clone())
        } else {
            let levels = self.materialize_levels();
            (
                stacked_ranges(&levels, true, self.cfg.stack_len, self.tick_size),
                stacked_ranges(&levels, false, self.cfg.stack_len, self.tick_size),
            )
        };
        let mut state = serializer.serialize_struct("FootprintBar", 9)?;
        state.serialize_field("tick_size", &self.tick_size)?;
        state.serialize_field("rows", &rows)?;
        state.serialize_field("unfinished_high", &self.unfinished_high)?;
        state.serialize_field("unfinished_low", &self.unfinished_low)?;
        state.serialize_field("stacked_buy", &stacked_buy)?;
        state.serialize_field("stacked_sell", &stacked_sell)?;
        state.serialize_field("poc", &self.poc)?;
        state.serialize_field("vah", &self.vah)?;
        state.serialize_field("val", &self.val)?;
        state.end()
    }
}

#[derive(Deserialize)]
struct FootprintBarDe {
    tick_size: f64,
    #[serde(default)]
    levels: Vec<FootprintLevel>,
    #[serde(default)]
    rows: Vec<FootprintRow>,
    #[serde(default)]
    unfinished_high: bool,
    #[serde(default)]
    unfinished_low: bool,
    #[serde(default)]
    stacked_buy: Vec<(f64, f64)>,
    #[serde(default)]
    stacked_sell: Vec<(f64, f64)>,
    #[serde(default)]
    poc: Option<f64>,
    #[serde(default)]
    vah: Option<f64>,
    #[serde(default)]
    val: Option<f64>,
}

impl<'de> Deserialize<'de> for FootprintBar {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = FootprintBarDe::deserialize(deserializer)?;
        let rows = if !raw.rows.is_empty() {
            raw.rows
        } else {
            raw.levels
                .iter()
                .map(|lvl| FootprintRow(lvl.price, lvl.bid_volume, lvl.ask_volume))
                .collect()
        };
        let mut bar = FootprintBar::new(raw.tick_size, FootprintConfig::default());
        bar.cells = FootprintBar::cells_from_rows(raw.tick_size, &rows);
        bar.sort_cells();
        bar.unfinished_high = raw.unfinished_high;
        bar.unfinished_low = raw.unfinished_low;
        bar.stacked_buy = raw.stacked_buy;
        bar.stacked_sell = raw.stacked_sell;
        bar.poc = raw.poc;
        bar.vah = raw.vah;
        bar.val = raw.val;
        bar.stacked_derived = raw.poc.is_some();
        if bar.poc.is_none() {
            bar.hydrate_from_rows();
        }
        Ok(bar)
    }
}

/// Aggregate raw tick levels into `interval`-tick buckets. `interval` of 1
/// returns the original rows. Bucket price is the lowest tick in the group.
pub fn bucket_levels(
    levels: &[FootprintLevel],
    tick_size: f64,
    interval: u32,
) -> Vec<FootprintLevel> {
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

fn stacked_ranges(
    levels: &[FootprintLevel],
    buy: bool,
    stack_len: usize,
    tick: f64,
) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut run_start: Option<usize> = None;
    for (i, lvl) in levels.iter().enumerate() {
        if i > 0 && (lvl.price - levels[i - 1].price - tick).abs() > tick * 1e-6 {
            if let Some(start) = run_start.take() {
                if i - start >= stack_len {
                    out.push((levels[start].price, levels[i - 1].price));
                }
            }
        }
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
        let mut bar = FootprintBar::new(
            0.25,
            FootprintConfig {
                imbalance_ratio: 3.0,
                min_volume: 10,
                stack_len: 3,
                hvn_multiple: 2.0,
            },
        );
        // tick 400 = 100.00, 401 = 100.25, 402 = 100.50
        bar.add(400, Side::Sell, 10); // bid vol at 100.00
        bar.add(400, Side::Buy, 4);
        bar.add(401, Side::Buy, 40); // ask vol at 100.25 vs bid 10 below → 4.0x
        bar.add(401, Side::Sell, 5);
        bar.add(402, Side::Buy, 8);
        bar.add(402, Side::Sell, 8);
        bar.finalize();

        let levels = bar.levels();
        let mid = levels
            .iter()
            .find(|l| (l.price - 100.25).abs() < 1e-9)
            .unwrap();
        assert!(mid.buy_imbalance);
        assert_eq!(mid.delta, 35);
        assert!(bar.unfinished_high);
        assert!(bar.unfinished_low);
        assert_eq!(bar.rows().len(), 3);
        assert_eq!(bar.rows()[1], FootprintRow(100.25, 5, 40));
        assert_eq!(bar.poc, Some(100.25));
        assert!(bar.raw.is_empty(), "raw map must be dropped after finalize");
        assert_eq!(bar.cells.len(), 3);
    }

    #[test]
    fn stacked_sell_imbalances() {
        let mut bar = FootprintBar::new(
            1.0,
            FootprintConfig {
                imbalance_ratio: 3.0,
                min_volume: 5,
                stack_len: 3,
                hvn_multiple: 10.0,
            },
        );
        // Sell imbalance at P compares bid_vol(P) to ask_vol(P+1).
        for tick in 10..13 {
            bar.add(tick, Side::Sell, 30);
            bar.add(tick + 1, Side::Buy, 5);
        }
        bar.finalize();
        let json = serde_json::to_value(&bar).unwrap();
        assert!(!json["stacked_sell"].as_array().unwrap().is_empty());
    }

    #[test]
    fn tick_interval_groups_adjacent_prices() {
        let mut bar = FootprintBar::new(0.25, FootprintConfig::default());
        bar.add(400, Side::Sell, 4); // 100.00
        bar.add(401, Side::Buy, 6); // 100.25
        bar.add(402, Side::Sell, 3); // 100.50
        bar.add(403, Side::Buy, 9); // 100.75
        bar.finalize();

        let grouped = bucket_levels(&bar.levels(), 0.25, 4);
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
        assert_eq!(restored.levels().len(), 2);
        assert_eq!(restored.levels()[0].bid_volume, 8);
        assert_eq!(restored.levels()[1].ask_volume, 12);
        assert_eq!(restored.poc, bar.poc);
        assert!(restored.raw.is_empty());
    }

    #[test]
    fn compact_cell_is_twelve_bytes() {
        assert_eq!(std::mem::size_of::<FootprintCell>(), 12);
        let verbose = std::mem::size_of::<FootprintLevel>();
        assert!(
            std::mem::size_of::<FootprintCell>() * 2 < verbose,
            "compact cell should be far smaller than a verbose level ({verbose} bytes)"
        );
    }
}
