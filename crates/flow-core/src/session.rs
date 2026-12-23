//! Session map, HVN/LVN bands, and order-flow × options-flow confluence.

use chrono::{Datelike, TimeZone, Timelike};
use chrono_tz::America::New_York;
use serde::{Deserialize, Serialize};

use crate::candles::Candle;
use crate::gex::GexProfile;
use crate::profile::value_area;
use crate::volume_profile::VolumeProfile;

const NS: u64 = 1_000_000_000;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VolumeNode {
    pub price: f64,
    pub low: f64,
    pub high: f64,
    pub volume: u64,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionMap {
    pub session_date: String,
    #[serde(default)]
    pub prior_date: String,
    pub pdh: Option<f64>,
    pub pdl: Option<f64>,
    pub pdc: Option<f64>,
    pub onh: Option<f64>,
    pub onl: Option<f64>,
    pub pd_poc: Option<f64>,
    pub pd_vah: Option<f64>,
    pub pd_val: Option<f64>,
    pub vwap: Option<f64>,
    pub ny_open_start_ns: Option<u64>,
    pub ny_open_end_ns: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConfluenceHit {
    pub ts_event: u64,
    pub price: f64,
    pub kind: String,
    pub level: String,
    pub level_price: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionAnalytics {
    pub session: SessionMap,
    pub hvn: Vec<VolumeNode>,
    pub lvn: Vec<VolumeNode>,
    pub old_hvn: Vec<VolumeNode>,
    pub confluence: Vec<ConfluenceHit>,
}

pub fn volume_nodes(profile: &VolumeProfile) -> (Vec<VolumeNode>, Vec<VolumeNode>) {
    let levels = &profile.levels;
    if levels.len() < 3 {
        return (Vec::new(), Vec::new());
    }
    let nonzero: Vec<u64> = levels.iter().map(|l| l.volume).filter(|v| *v > 0).collect();
    if nonzero.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let avg = nonzero.iter().sum::<u64>() as f64 / nonzero.len() as f64;
    let hvn_cut = avg * 1.35;
    let lvn_cut = avg * 0.45;
    let mut hvn = Vec::new();
    let mut lvn = Vec::new();
    let mut i = 0;
    while i < levels.len() {
        let vol = levels[i].volume as f64;
        if vol >= hvn_cut && vol > 0.0 {
            let start = i;
            let mut peak = levels[i].volume;
            let mut peak_px = levels[i].price;
            i += 1;
            while i < levels.len() && levels[i].volume as f64 >= hvn_cut {
                if levels[i].volume > peak {
                    peak = levels[i].volume;
                    peak_px = levels[i].price;
                }
                i += 1;
            }
            hvn.push(VolumeNode {
                price: peak_px,
                low: levels[start].price,
                high: levels[i - 1].price,
                volume: peak,
                kind: "hvn".into(),
            });
            continue;
        }
        if vol > 0.0 && vol <= lvn_cut {
            let start = i;
            i += 1;
            while i < levels.len() && levels[i].volume as f64 <= lvn_cut {
                i += 1;
            }
            lvn.push(VolumeNode {
                price: (levels[start].price + levels[i - 1].price) / 2.0,
                low: levels[start].price,
                high: levels[i - 1].price,
                volume: levels[start].volume,
                kind: "lvn".into(),
            });
            continue;
        }
        i += 1;
    }
    hvn.sort_by(|a, b| b.volume.cmp(&a.volume));
    hvn.truncate(8);
    lvn.truncate(8);
    (hvn, lvn)
}

pub fn prior_day_profile(candles: &[Candle], tick_size: f64, session_date: &str) -> VolumeProfile {
    let mut weights_map = std::collections::BTreeMap::<i64, u64>::new();
    for candle in candles {
        let Some(date) = ny_date(candle.start_ns) else {
            continue;
        };
        if date != session_date {
            continue;
        }
        if !in_rth(candle.start_ns) {
            continue;
        }
        for cell in &candle.footprint.cells {
            *weights_map.entry(cell.tick as i64).or_insert(0) += cell.bid as u64 + cell.ask as u64;
        }
    }
    profile_from_ticks(&weights_map, tick_size)
}

fn profile_from_ticks(map: &std::collections::BTreeMap<i64, u64>, tick_size: f64) -> VolumeProfile {
    if map.is_empty()
        || map
            .last_key_value()
            .unwrap()
            .0
            .abs_diff(*map.first_key_value().unwrap().0)
            > 100_000
    {
        return VolumeProfile {
            window_days: 1,
            tick_size,
            total_volume: 0,
            poc: 0.0,
            vah: 0.0,
            val: 0.0,
            value_area_fraction: 0.70,
            levels: Vec::new(),
        };
    }
    let min_tick = *map.keys().next().unwrap();
    let max_tick = *map.keys().next_back().unwrap();
    let mut levels = Vec::new();
    let mut weights = Vec::new();
    for tick in min_tick..=max_tick {
        let volume = map.get(&tick).copied().unwrap_or(0);
        weights.push(volume as f64);
        levels.push(crate::volume_profile::VolumeLevel {
            price: tick as f64 * tick_size,
            volume,
            buy_volume: 0,
            sell_volume: 0,
            delta: 0,
        });
    }
    let total_volume = levels.iter().map(|l| l.volume).sum();
    let va = value_area(&weights, 0.70);
    VolumeProfile {
        window_days: 1,
        tick_size,
        total_volume,
        poc: va.map(|v| levels[v.poc_index].price).unwrap_or(0.0),
        vah: va.map(|v| levels[v.vah_index].price).unwrap_or(0.0),
        val: va.map(|v| levels[v.val_index].price).unwrap_or(0.0),
        value_area_fraction: 0.70,
        levels,
    }
}

#[derive(Clone, Default)]
struct Day {
    high: Option<f64>,
    low: Option<f64>,
    close: Option<f64>,
    on_high: Option<f64>,
    on_low: Option<f64>,
    weighted: f64,
    volume: u64,
    ticks: std::collections::BTreeMap<i64, u64>,
}

#[derive(Clone, Default)]
pub(crate) struct SessionTracker(std::collections::BTreeMap<chrono::NaiveDate, Day>);

fn trading_date(local: chrono::DateTime<chrono_tz::Tz>) -> chrono::NaiveDate {
    let mut d = local.date_naive();
    if local.hour() >= 18 {
        d = d.succ_opt().unwrap();
    }
    while matches!(d.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun) {
        d = d.succ_opt().unwrap();
    }
    d
}

impl SessionTracker {
    fn update(&mut self, ts: u64, high: f64, low: f64, close: f64) -> Option<&mut Day> {
        let local = ny_local(ts)?;
        let date = trading_date(local);
        self.0.entry(date).or_default();
        if self.0.len() > 10 {
            self.0.pop_first();
        }
        let day = self.0.get_mut(&date)?;
        let minute = local.hour() * 60 + local.minute();
        if (local.date_naive() == date && minute < 570)
            || (local.date_naive().succ_opt() == Some(date) && minute >= 1080)
        {
            day.on_high = Some(day.on_high.unwrap_or(high).max(high));
            day.on_low = Some(day.on_low.unwrap_or(low).min(low));
        }
        if local.date_naive() != date || !(570..975).contains(&minute) {
            return None;
        }
        day.high = Some(day.high.unwrap_or(high).max(high));
        day.low = Some(day.low.unwrap_or(low).min(low));
        day.close = Some(close);
        Some(day)
    }

    pub fn on_trade(&mut self, t: &crate::types::Trade, tick: f64) {
        let px = t.price_f64();
        if let Some(day) = self.update(t.ts_event, px, px, px) {
            day.volume += u64::from(t.size);
            day.weighted += px * f64::from(t.size);
            *day.ticks
                .entry(crate::types::tick_index(t.price, tick))
                .or_default() += u64::from(t.size);
        }
    }

    pub fn snapshot(&self, ts: u64, tick: f64) -> (SessionMap, Vec<VolumeNode>) {
        let mut map = SessionMap::default();
        let Some(local) = ny_local(ts) else {
            return (map, vec![]);
        };
        let date = trading_date(local);
        map.session_date = date.to_string();
        map.ny_open_start_ns = ny_clock_ns(date, 9, 30);
        map.ny_open_end_ns = ny_clock_ns(date, 11, 0);
        if let Some(day) = self.0.get(&date) {
            map.onh = day.on_high;
            map.onl = day.on_low;
            map.vwap = (day.volume > 0).then(|| day.weighted / day.volume as f64);
        }
        let mut old = Vec::new();
        if let Some((prior, day)) = self.0.range(..date).rev().find(|(_, d)| d.close.is_some()) {
            map.prior_date = prior.to_string();
            map.pdh = day.high;
            map.pdl = day.low;
            map.pdc = day.close;
            let profile = profile_from_ticks(&day.ticks, tick);
            if profile.total_volume > 0 {
                map.pd_poc = Some(profile.poc);
                map.pd_vah = Some(profile.vah);
                map.pd_val = Some(profile.val);
                old = volume_nodes(&profile).0;
            }
        }
        (map, old)
    }
}

pub fn build_session_map(candles: &[Candle], last_ts: u64) -> SessionMap {
    let Some(last) = candles.last() else {
        return SessionMap::default();
    };
    let mut tracker = SessionTracker::default();
    for c in candles {
        if let Some(day) = tracker.update(c.start_ns, c.high, c.low, c.close) {
            for cell in &c.footprint.cells {
                let vol = u64::from(cell.bid) + u64::from(cell.ask);
                day.volume += vol;
                day.weighted += vol as f64 * f64::from(cell.tick) * c.footprint.tick_size;
                *day.ticks.entry(i64::from(cell.tick)).or_default() += vol;
            }
        }
    }
    tracker
        .snapshot(last_ts.max(last.start_ns), last.footprint.tick_size)
        .0
}

/// Retrospective matches against current levels, newest first.
pub fn confluence_hits(
    prints: &[(u64, f64, &str)],
    session: &SessionMap,
    hvn: &[VolumeNode],
    gex: &GexProfile,
    tick: f64,
) -> Vec<ConfluenceHit> {
    let mut levels: Vec<(String, f64)> = Vec::new();
    for node in hvn {
        levels.push(("HVN".into(), node.price));
        levels.push(("HVN".into(), node.low));
        levels.push(("HVN".into(), node.high));
    }
    if let Some(px) = gex.call_wall {
        levels.push(("CALL WALL".into(), px));
    }
    if let Some(px) = gex.put_wall {
        levels.push(("PUT WALL".into(), px));
    }
    if let Some(px) = gex.zero_gamma {
        levels.push(("GAMMA FLIP".into(), px));
    }
    if let Some(px) = session.pd_poc {
        levels.push(("PD POC".into(), px));
    }
    if let Some(px) = session.pd_vah {
        levels.push(("PD VAH".into(), px));
    }
    if let Some(px) = session.pd_val {
        levels.push(("PD VAL".into(), px));
    }
    let tol = tick.max(0.25) * 4.0;
    let mut out = Vec::new();
    let mut newest = prints.to_vec();
    newest.sort_by_key(|p| std::cmp::Reverse(p.0));
    for (ts, price, kind) in &newest {
        if out.len() == 80 {
            break;
        }
        if let Some((level, level_price)) =
            levels.iter().find(|(_, lp)| (*price - *lp).abs() <= tol)
        {
            out.push(ConfluenceHit {
                ts_event: *ts,
                price: *price,
                kind: (*kind).to_string(),
                level: level.clone(),
                level_price: *level_price,
            });
        }
    }

    out
}

pub fn ny_date(ts_event: u64) -> Option<String> {
    let local = ny_local(ts_event)?;
    Some(local.format("%Y-%m-%d").to_string())
}

fn ny_local(ts_event: u64) -> Option<chrono::DateTime<chrono_tz::Tz>> {
    let secs = (ts_event / NS) as i64;
    let nsec = (ts_event % NS) as u32;
    let utc = chrono::DateTime::from_timestamp(secs, nsec)?;
    Some(utc.with_timezone(&New_York))
}

fn in_rth(ts_event: u64) -> bool {
    let Some(local) = ny_local(ts_event) else {
        return false;
    };
    let minutes = local.hour() * 60 + local.minute();
    minutes >= 9 * 60 + 30 && minutes < 16 * 60 + 15
}

fn ny_clock_ns(local: chrono::NaiveDate, hour: u32, min: u32) -> Option<u64> {
    let stamped = New_York
        .with_ymd_and_hms(local.year(), local.month(), local.day(), hour, min, 0)
        .single()?;
    Some(stamped.timestamp_nanos_opt()? as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::footprint::{FootprintBar, FootprintConfig};
    use crate::gex::GexProfile;
    use crate::types::Side;

    fn ts_et(year: i32, month: u32, day: u32, hour: u32, min: u32) -> u64 {
        New_York
            .with_ymd_and_hms(year, month, day, hour, min, 0)
            .unwrap()
            .timestamp_nanos_opt()
            .unwrap() as u64
    }

    fn candle(ts: u64, high: f64, low: f64, close: f64, volume: u64) -> Candle {
        let mut footprint = FootprintBar::new(0.25, FootprintConfig::default());
        let tick = (close / 0.25).round() as i64;
        footprint.add(tick, Side::Buy, volume as u32);
        footprint.finalize();
        Candle {
            start_ns: ts,
            open: close,
            high,
            low,
            close,
            volume,
            buy_volume: volume,
            sell_volume: 0,
            delta: volume as i64,
            trade_count: 1,
            cvd: volume as i64,
            min_delta: 0,
            max_delta: volume as i64,
            footprint,
        }
    }

    #[test]
    fn hvn_and_lvn_bands_from_profile() {
        let mut levels = Vec::new();
        for i in 0..9 {
            let volume = match i {
                2 | 3 => 80,
                6 => 5,
                _ => 20,
            };
            levels.push(crate::volume_profile::VolumeLevel {
                price: 100.0 + i as f64 * 0.25,
                volume,
                buy_volume: volume,
                sell_volume: 0,
                delta: volume as i64,
            });
        }
        let profile = VolumeProfile {
            window_days: 1,
            tick_size: 0.25,
            total_volume: levels.iter().map(|l| l.volume).sum(),
            poc: 100.50,
            vah: 101.0,
            val: 100.0,
            value_area_fraction: 0.7,
            levels,
        };
        let (hvn, lvn) = volume_nodes(&profile);
        assert!(!hvn.is_empty(), "expected an HVN band");
        assert!(hvn
            .iter()
            .any(|n| (n.price - 100.50).abs() < 0.3 || (n.price - 100.75).abs() < 0.3));
        assert!(!lvn.is_empty(), "expected an LVN band");
    }

    #[test]
    fn sunday_evening_belongs_to_monday() {
        let mut bars = vec![
            candle(ts_et(2026, 12, 18, 10, 0), 100., 100., 100., 1),
            candle(ts_et(2026, 12, 20, 18, 1), 110., 110., 110., 1),
            candle(ts_et(2026, 12, 21, 8, 0), 102., 102., 102., 1),
        ];
        let map = build_session_map(&bars, 0);
        assert_eq!(map.session_date, "2026-12-21");
        assert_eq!(map.prior_date, "2026-12-18");
        assert_eq!(map.ny_open_start_ns, Some(ts_et(2026, 12, 21, 9, 30)));
        bars.push(candle(ts_et(2026, 12, 21, 10, 0), 101., 101., 101., 9));
        bars.push(candle(ts_et(2026, 12, 21, 10, 1), 111., 111., 111., 1));
        let map = build_session_map(&bars, 0);
        assert_eq!(map.onh, Some(110.));
        assert_eq!(map.vwap, Some(102.));
    }

    #[test]
    fn session_map_pdh_pdl_onh_vwap() {
        let candles = vec![
            candle(ts_et(2026, 12, 17, 10, 0), 110.0, 100.0, 108.0, 10),
            candle(ts_et(2026, 12, 17, 15, 0), 112.0, 107.0, 111.0, 12),
            candle(ts_et(2026, 12, 17, 19, 0), 113.0, 109.0, 110.0, 4),
            candle(ts_et(2026, 12, 18, 8, 0), 114.0, 108.5, 109.0, 5),
            candle(ts_et(2026, 12, 18, 10, 0), 115.0, 109.0, 114.0, 20),
        ];
        let map = build_session_map(&candles, ts_et(2026, 12, 18, 10, 0));
        assert_eq!(map.pdh, Some(112.0));
        assert_eq!(map.pdl, Some(100.0));
        assert_eq!(map.pdc, Some(111.0));
        assert_eq!(map.onh, Some(114.0));
        assert_eq!(map.onl, Some(108.5));
        assert!(map.vwap.unwrap() > 110.0);
        assert!(map.pd_poc.is_some());
    }

    #[test]
    fn confluence_flags_print_on_hvn() {
        let session = SessionMap {
            pd_poc: Some(100.0),
            ..SessionMap::default()
        };
        let hvn = vec![VolumeNode {
            price: 101.0,
            low: 100.75,
            high: 101.25,
            volume: 90,
            kind: "hvn".into(),
        }];
        let gex = GexProfile {
            model: crate::types::PricingModel::Black76,
            convention: crate::gex::DealerConvention::CallsPositivePutsNegative,
            assumption: String::new(),
            spot: 101.0,
            total_net_gex: 0.0,
            zero_gamma: None,
            call_wall: None,
            put_wall: None,
            strikes: Vec::new(),
            levels: Vec::new(),
        };
        let hits = confluence_hits(&[(1, 101.0, "big_trade")], &session, &hvn, &gex, 0.25);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].level, "HVN");
    }
}
