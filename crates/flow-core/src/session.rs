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
    if map.is_empty() {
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

pub fn build_session_map(candles: &[Candle], last_ts: u64) -> SessionMap {
    let mut map = SessionMap::default();
    if candles.is_empty() {
        return map;
    }
    let anchor = if last_ts > 0 {
        last_ts
    } else {
        candles.last().map(|c| c.start_ns).unwrap_or(0)
    };
    let Some(mut today) = ny_date(anchor) else {
        return map;
    };
    let rth_dates: Vec<String> = candles
        .iter()
        .filter(|c| in_rth(c.start_ns))
        .filter_map(|c| ny_date(c.start_ns))
        .collect();
    if !rth_dates.iter().any(|d| d == &today) {
        if let Some(last_rth) = rth_dates.last() {
            today = last_rth.clone();
        }
    }
    map.session_date = today.clone();
    let prior = rth_dates
        .iter()
        .rev()
        .find(|d| d.as_str() < today.as_str())
        .cloned()
        .or_else(|| previous_weekday_date(anchor));
    if let Some(prior) = prior.as_deref() {
        map.prior_date = prior.to_string();
    }
    let mut pdh = f64::NEG_INFINITY;
    let mut pdl = f64::INFINITY;
    let mut pdc = None;
    let mut onh = f64::NEG_INFINITY;
    let mut onl = f64::INFINITY;
    let mut vwap_num = 0.0;
    let mut vwap_den = 0.0;
    for candle in candles {
        let Some(date) = ny_date(candle.start_ns) else {
            continue;
        };
        if let Some(prior) = prior.as_deref() {
            if date == prior && in_rth(candle.start_ns) {
                pdh = pdh.max(candle.high);
                pdl = pdl.min(candle.low);
                pdc = Some(candle.close);
            }
        }
        if in_overnight_for_session(candle.start_ns, &today, prior.as_deref()) {
            onh = onh.max(candle.high);
            onl = onl.min(candle.low);
        }
        if date == today && in_rth(candle.start_ns) {
            let typical = (candle.high + candle.low + candle.close) / 3.0;
            vwap_num += typical * candle.volume as f64;
            vwap_den += candle.volume as f64;
        }
    }
    if pdh.is_finite() {
        map.pdh = Some(pdh);
    }
    if pdl.is_finite() {
        map.pdl = Some(pdl);
    }
    map.pdc = pdc;
    if onh.is_finite() {
        map.onh = Some(onh);
    }
    if onl.is_finite() {
        map.onl = Some(onl);
    }
    if vwap_den > 0.0 {
        map.vwap = Some(vwap_num / vwap_den);
    }
    if let Some(prior) = prior {
        let profile = prior_day_profile(candles, candles[0].footprint.tick_size, &prior);
        if profile.total_volume > 0 {
            map.pd_poc = Some(profile.poc);
            map.pd_vah = Some(profile.vah);
            map.pd_val = Some(profile.val);
        }
    }
    map.ny_open_start_ns = ny_clock_ns(anchor, 9, 30);
    map.ny_open_end_ns = ny_clock_ns(anchor, 11, 0);
    map
}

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
    for (ts, price, kind) in prints {
        if let Some((level, level_price)) = levels
            .iter()
            .find(|(_, lp)| (*price - *lp).abs() <= tol)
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
    out.truncate(80);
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

fn in_overnight_for_session(ts_event: u64, today: &str, prior: Option<&str>) -> bool {
    let Some(local) = ny_local(ts_event) else {
        return false;
    };
    let minutes = local.hour() * 60 + local.minute();
    let date = local.format("%Y-%m-%d").to_string();
    if date == today {
        return minutes < 9 * 60 + 30;
    }
    prior.is_some_and(|prev| date == prev && minutes >= 18 * 60)
}

fn previous_weekday_date(ts_event: u64) -> Option<String> {
    let local = ny_local(ts_event)?;
    let mut date = local.date_naive().pred_opt()?;
    while matches!(date.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun) {
        date = date.pred_opt()?;
    }
    Some(date.format("%Y-%m-%d").to_string())
}

fn ny_clock_ns(ts_event: u64, hour: u32, min: u32) -> Option<u64> {
    let local = ny_local(ts_event)?;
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
        assert!(hvn.iter().any(|n| (n.price - 100.50).abs() < 0.3 || (n.price - 100.75).abs() < 0.3));
        assert!(!lvn.is_empty(), "expected an LVN band");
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
