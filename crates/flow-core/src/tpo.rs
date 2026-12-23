use std::collections::{BTreeMap, BTreeSet};

use chrono::{TimeZone, Timelike};
use chrono_tz::America::New_York;
use serde::{Deserialize, Serialize};

use crate::profile::value_area;
use crate::types::{tick_index, tick_price, Trade};

const BRACKET_MINUTES: u32 = 30;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TpoLevel {
    pub price: f64,
    pub letters: String,
    pub count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TpoProfile {
    pub session_date: String,
    pub tick_size: f64,
    pub ib_high: Option<f64>,
    pub ib_low: Option<f64>,
    #[serde(default)]
    pub ib_complete: bool,
    pub poc: f64,
    pub vah: f64,
    pub val: f64,
    pub total_tpos: u32,
    pub levels: Vec<TpoLevel>,
}

#[derive(Debug, Clone)]
struct SessionTpo {
    date: String,
    brackets: BTreeMap<u32, (i64, i64)>,
}

#[derive(Debug, Clone)]
pub struct TpoEngine {
    tick_size: f64,
    sessions: BTreeMap<String, SessionTpo>,
    latest_session: Option<String>,
}

impl TpoEngine {
    pub fn new(tick_size: f64) -> Self {
        Self {
            tick_size,
            sessions: BTreeMap::new(),
            latest_session: None,
        }
    }

    pub fn on_trade(&mut self, trade: &Trade) {
        if !trade.valid_for(self.tick_size) {
            return;
        }
        let Some((date, bracket)) = session_bracket(trade.ts_event) else {
            return;
        };
        let tick = tick_index(trade.price, self.tick_size);
        let session = self
            .sessions
            .entry(date.clone())
            .or_insert_with(|| SessionTpo {
                date: date.clone(),
                brackets: BTreeMap::new(),
            });
        let range = session.brackets.entry(bracket).or_insert((tick, tick));
        range.0 = range.0.min(tick);
        range.1 = range.1.max(tick);
        if self.sessions.len() > 10 {
            self.sessions.pop_first();
        }
        self.latest_session = self.sessions.keys().next_back().cloned();
    }

    pub fn snapshot(&self) -> Option<TpoProfile> {
        let date = self.latest_session.as_ref()?;
        let session = self.sessions.get(date)?;
        if session.brackets.is_empty() {
            return None;
        }

        let low = session.brackets.values().map(|b| b.0).min()?;
        let high = session.brackets.values().map(|b| b.1).max()?;
        if high.abs_diff(low) > 100_000 {
            return None;
        }
        let mut letters_at: BTreeMap<i64, BTreeSet<char>> = BTreeMap::new();
        let mut ib_low = i64::MAX;
        let mut ib_high = i64::MIN;
        for (bracket, (lo, hi)) in &session.brackets {
            let letter = bracket_letter(*bracket);
            for tick in *lo..=*hi {
                letters_at.entry(tick).or_default().insert(letter);
            }
            if *bracket <= 1 {
                ib_low = ib_low.min(*lo);
                ib_high = ib_high.max(*hi);
            }
        }
        let min_tick = *letters_at.keys().next().unwrap();
        let max_tick = *letters_at.keys().next_back().unwrap();
        let mut levels = Vec::new();
        let mut weights = Vec::new();
        let mut total = 0u32;
        for tick in min_tick..=max_tick {
            let letters: String = letters_at
                .get(&tick)
                .map(|s| s.iter().collect())
                .unwrap_or_default();
            let count = letters.len() as u32;
            total += count;
            weights.push(count as f64);
            levels.push(TpoLevel {
                price: tick_price(tick, self.tick_size),
                letters,
                count,
            });
        }
        let va = value_area(&weights, 0.70)?;
        Some(TpoProfile {
            session_date: session.date.clone(),
            tick_size: self.tick_size,
            ib_complete: session.brackets.contains_key(&0)
                && session.brackets.contains_key(&1)
                && session.brackets.keys().any(|b| *b >= 2),
            ib_high: (ib_high != i64::MIN).then(|| tick_price(ib_high, self.tick_size)),
            ib_low: (ib_low != i64::MAX).then(|| tick_price(ib_low, self.tick_size)),
            poc: levels[va.poc_index].price,
            vah: levels[va.vah_index].price,
            val: levels[va.val_index].price,
            total_tpos: total,
            levels,
        })
    }
}

fn session_bracket(ts_event: u64) -> Option<(String, u32)> {
    let secs = (ts_event / 1_000_000_000) as i64;
    let nsec = (ts_event % 1_000_000_000) as u32;
    let utc = chrono::DateTime::from_timestamp(secs, nsec)?;
    let local = utc.with_timezone(&New_York);
    let minutes = local.hour() * 60 + local.minute();
    let open = 9 * 60 + 30;
    let close = 16 * 60 + 15;
    if minutes < open || minutes >= close {
        return None;
    }
    let bracket = (minutes - open) / BRACKET_MINUTES;
    Some((local.format("%Y-%m-%d").to_string(), bracket))
}

fn bracket_letter(bracket: u32) -> char {
    (b'A' + bracket as u8) as char
}

#[allow(dead_code)]
fn _tz_anchor() {
    let _ = New_York.with_ymd_and_hms(2026, 12, 18, 9, 30, 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::f64_to_price;

    fn ts_et(year: i32, month: u32, day: u32, hour: u32, min: u32) -> u64 {
        let local = New_York
            .with_ymd_and_hms(year, month, day, hour, min, 0)
            .unwrap();
        local.timestamp_nanos_opt().unwrap() as u64
    }

    fn trade(ts: u64, px: f64) -> Trade {
        Trade {
            ts_event: ts,
            ts_recv: ts,
            instrument_id: 1,
            price: f64_to_price(px),
            size: 1,
            side: crate::types::Side::Buy,
            flags: crate::F_LAST,
            sequence: 1,
            bid_px: None,
            ask_px: None,
            bid_sz: None,
            ask_sz: None,
        }
    }

    #[test]
    fn tpo_letters_ib_and_value_area() {
        let mut tpo = TpoEngine::new(0.25);
        // Bracket A 09:30
        tpo.on_trade(&trade(ts_et(2026, 12, 18, 9, 35), 100.00));
        tpo.on_trade(&trade(ts_et(2026, 12, 18, 9, 40), 100.50));
        // Bracket B 10:00
        tpo.on_trade(&trade(ts_et(2026, 12, 18, 10, 5), 100.25));
        tpo.on_trade(&trade(ts_et(2026, 12, 18, 10, 10), 100.75));
        // Bracket C 10:30 — outside IB
        tpo.on_trade(&trade(ts_et(2026, 12, 18, 10, 35), 101.00));
        // Overnight print is ignored
        tpo.on_trade(&trade(ts_et(2026, 12, 18, 8, 0), 99.00));

        let snap = tpo.snapshot().unwrap();
        assert_eq!(snap.session_date, "2026-12-18");
        assert!((snap.ib_low.unwrap() - 100.00).abs() < 1e-9);
        assert!((snap.ib_high.unwrap() - 100.75).abs() < 1e-9);
        let at_10025 = snap
            .levels
            .iter()
            .find(|l| (l.price - 100.25).abs() < 1e-9)
            .unwrap();
        assert!(at_10025.letters.contains('A'));
        assert!(at_10025.letters.contains('B'));
        assert!(snap.val <= snap.poc && snap.poc <= snap.vah);
        assert!(snap.total_tpos > 0);
    }

    #[test]
    fn midday_only_has_no_ib_and_late_day_does_not_displace_it() {
        let mut profile = TpoEngine::new(0.25);
        profile.on_trade(&trade(ts_et(2026, 12, 18, 12, 0), 101.));
        profile.on_trade(&trade(ts_et(2026, 12, 17, 9, 31), 100.));
        let p = profile.snapshot().unwrap();
        assert_eq!(p.session_date, "2026-12-18");
        assert!(p.ib_low.is_none() && p.ib_high.is_none() && !p.ib_complete);
    }
}
