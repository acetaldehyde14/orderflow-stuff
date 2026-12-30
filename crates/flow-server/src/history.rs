//! Weekend-aware Databento lookback windows and snapshot range parsing.

use chrono::{Datelike, Duration, TimeZone, Timelike, Utc, Weekday};
use chrono_tz::America::New_York;
use time::OffsetDateTime;

pub const MAX_CANDLES: usize = 45_000;
pub const MIN_CANDLES: usize = 20;
pub const DEFAULT_VISIBLE_BARS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lookback {
    pub hours: u32,
}

impl Lookback {
    pub const fn hours(hours: u32) -> Self {
        Self { hours }
    }

    pub const fn days(days: u32) -> Self {
        Self { hours: days.saturating_mul(24) }
    }

    pub fn default_serve() -> Self {
        Self::hours(1)
    }

    pub fn clamp(self) -> Self {
        Self {
            hours: self.hours.clamp(1, 24 * 7),
        }
    }

    pub fn from_hours(hours: u32) -> Self {
        Self::hours(hours).clamp()
    }

    pub fn candle_limit(self) -> usize {
        match self.clamp().hours {
            0..=1 => 400,
            2..=6 => 2_000,
            7..=24 => 8_000,
            25..=72 => 24_000,
            _ => MAX_CANDLES,
        }
    }

    pub fn label(self) -> String {
        let hours = self.clamp().hours;
        if hours % 24 == 0 {
            format!("{}d", hours / 24)
        } else {
            format!("{hours}h")
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let raw = value.trim().to_ascii_lowercase();
        if raw.is_empty() {
            return None;
        }
        if let Some(days) = raw.strip_suffix('d') {
            return days.parse::<u32>().ok().map(Self::days).map(Self::clamp);
        }
        if let Some(hours) = raw.strip_suffix('h') {
            return hours.parse::<u32>().ok().map(Self::hours).map(Self::clamp);
        }
        raw.parse::<u32>().ok().map(Self::days).map(Self::clamp)
    }
}

pub fn clamp_candles(requested: Option<usize>, lookback: Lookback) -> usize {
    requested
        .unwrap_or_else(|| lookback.candle_limit())
        .clamp(MIN_CANDLES, MAX_CANDLES)
}

pub fn candle_limit_for(lookback: Lookback, bar_secs: u32) -> usize {
    let bar_secs = bar_secs.max(1) as usize;
    let needed = (lookback.clamp().hours as usize)
        .saturating_mul(3_600)
        .saturating_div(bar_secs)
        .saturating_add(32);
    lookback.candle_limit().max(needed).clamp(MIN_CANDLES, MAX_CANDLES)
}

/// Prefer `lookback_hours` when present, otherwise parse `range`.
/// Invalid or missing values fall back to the 1-day serve default.
pub fn resolve_lookback(range: Option<&str>, lookback_hours: Option<u32>) -> Lookback {
    if let Some(hours) = lookback_hours {
        return Lookback::from_hours(hours);
    }
    range
        .and_then(Lookback::parse)
        .unwrap_or_else(Lookback::default_serve)
}

/// Snap `end` out of the CME Globex weekend closure (Friday 17:00 – Sunday 18:00 New York).
pub fn snap_globex_end(end: OffsetDateTime) -> OffsetDateTime {
    let utc = offset_to_utc(end);
    let ny = utc.with_timezone(&New_York);
    let weekday = ny.weekday();
    let minutes = ny.hour() * 60 + ny.minute();
    let close_minutes = 17 * 60;
    let open_minutes = 18 * 60;
    let in_weekend = match weekday {
        Weekday::Fri => minutes >= close_minutes,
        Weekday::Sat => true,
        Weekday::Sun => minutes < open_minutes,
        _ => false,
    };
    if !in_weekend {
        let in_daily_halt = matches!(
            weekday,
            Weekday::Mon | Weekday::Tue | Weekday::Wed | Weekday::Thu
        ) && minutes >= close_minutes
            && minutes < open_minutes;
        if !in_daily_halt {
            return end;
        }
        let snapped = New_York
            .from_local_datetime(&ny.date_naive().and_hms_opt(17, 0, 0).expect("17:00"))
            .single()
            .expect("17:00 New York is unambiguous");
        return utc_to_offset(snapped.with_timezone(&Utc));
    }
    let friday = match weekday {
        Weekday::Fri => ny.date_naive(),
        Weekday::Sat => ny.date_naive() - Duration::days(1),
        Weekday::Sun => ny.date_naive() - Duration::days(2),
        _ => ny.date_naive(),
    };
    let snapped = New_York
        .from_local_datetime(&friday.and_hms_opt(17, 0, 0).expect("Friday 17:00"))
        .single()
        .expect("Friday 17:00 New York is unambiguous");
    utc_to_offset(snapped.with_timezone(&Utc))
}

pub fn globex_history_window(
    now: OffsetDateTime,
    lookback: Lookback,
) -> (OffsetDateTime, OffsetDateTime) {
    let end = snap_globex_end(now);
    let start = end - time::Duration::hours(i64::from(lookback.clamp().hours));
    (start, end)
}

pub fn lookback_from_flags(days: Option<u32>, hours: Option<u32>) -> Lookback {
    if let Some(hours) = hours {
        return Lookback::hours(hours).clamp();
    }
    if let Some(days) = days {
        return Lookback::days(days).clamp();
    }
    Lookback::default_serve()
}

pub fn lookback_start_ns(last_ns: u64, lookback: Lookback) -> u64 {
    let span = u64::from(lookback.clamp().hours) * 3_600 * 1_000_000_000;
    last_ns.saturating_sub(span)
}

fn offset_to_utc(ts: OffsetDateTime) -> chrono::DateTime<Utc> {
    Utc.timestamp_opt(ts.unix_timestamp(), ts.nanosecond())
        .single()
        .unwrap_or_else(Utc::now)
}

fn utc_to_offset(ts: chrono::DateTime<Utc>) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp_nanos(ts.timestamp_nanos_opt().unwrap_or(0) as i128)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn sunday_morning_rewinds_to_friday_close() {
        let now = datetime!(2026-12-20 14:51:00 UTC); // Sunday 09:51 New York
        let (start, end) = globex_history_window(now, Lookback::hours(6));
        assert_eq!(end, datetime!(2026-12-18 22:00:00 UTC)); // Friday 17:00 New York
        assert_eq!(start, datetime!(2026-12-18 16:00:00 UTC));
    }

    #[test]
    fn weekday_session_keeps_current_end() {
        let now = datetime!(2026-12-18 20:00:00 UTC); // Friday 15:00 New York
        let end = snap_globex_end(now);
        assert_eq!(end, now);
    }

    #[test]
    fn daily_maintenance_halt_rewinds_to_seventeen_hundred() {
        let now = datetime!(2026-12-16 22:55:00 UTC); // Wednesday 17:55 New York
        let end = snap_globex_end(now);
        assert_eq!(end, datetime!(2026-12-16 22:00:00 UTC));
    }

    #[test]
    fn parse_range_labels() {
        assert_eq!(Lookback::parse("1h").unwrap().hours, 1);
        assert_eq!(Lookback::parse("6h").unwrap().hours, 6);
        assert_eq!(Lookback::parse("1d").unwrap().hours, 24);
        assert_eq!(Lookback::hours(1).candle_limit(), 400);
        assert_eq!(Lookback::hours(1).label(), "1h");
        assert_eq!(Lookback::parse("7D").unwrap().hours, 168);
        assert_eq!(Lookback::parse("30d").unwrap().hours, 168);
        assert_eq!(Lookback::days(7).candle_limit(), MAX_CANDLES);
    }

    #[test]
    fn parse_custom_lookback_and_clamp_bounds() {
        assert_eq!(Lookback::parse("12h").unwrap().hours, 12);
        assert_eq!(Lookback::parse("36h").unwrap().hours, 36);
        assert_eq!(Lookback::parse("2d").unwrap().hours, 48);
        assert_eq!(Lookback::parse("5d").unwrap().hours, 120);
        assert_eq!(Lookback::from_hours(12).hours, 12);
        assert_eq!(Lookback::from_hours(0).hours, 1);
        assert_eq!(Lookback::from_hours(400).hours, 168);
        assert!(Lookback::parse("").is_none());
        assert!(Lookback::parse("custom").is_none());
        assert!(Lookback::parse("nope").is_none());
        assert_eq!(Lookback::parse("200h").unwrap().hours, 168);
        assert_eq!(resolve_lookback(Some("12h"), None).hours, 12);
        assert_eq!(resolve_lookback(None, Some(36)).hours, 36);
        assert_eq!(resolve_lookback(Some("2d"), Some(12)).hours, 12);
        assert_eq!(resolve_lookback(Some("bogus"), None).hours, 1);
    }
}
