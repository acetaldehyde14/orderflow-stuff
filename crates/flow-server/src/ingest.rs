use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use databento::dbn::decode::{DecodeRecordRef, DynDecoder};
use databento::dbn::{SType, Schema, VersionUpgradePolicy};
use databento::historical::timeseries::GetRangeParams;
use databento::live::Subscription;
use databento::{HistoricalClient, LiveClient};
use flow_core::sample::{generate_sample, live_tick, SampleTape};
use flow_core::types::MarketEvent;
use time::{OffsetDateTime, Weekday};

use crate::dbn_map::map_record;

pub fn api_key_present() -> bool {
    std::env::var("DATABENTO_API_KEY")
        .map(|k| !k.trim().is_empty())
        .unwrap_or(false)
}

pub fn load_sample() -> SampleTape {
    generate_sample()
}

pub fn load_dbn_files(paths: &[PathBuf]) -> Result<Vec<MarketEvent>> {
    let mut events = Vec::new();
    for path in paths {
        events.extend(read_dbn(path)?);
    }
    events.sort_by_key(|e| match e {
        MarketEvent::Definition(_) => 0,
        other => other.ts_event(),
    });
    Ok(events)
}

fn read_dbn(path: &Path) -> Result<Vec<MarketEvent>> {
    let mut decoder = DynDecoder::from_file(path, VersionUpgradePolicy::default())
        .with_context(|| format!("opening DBN file {}", path.display()))?;
    let mut events = Vec::new();
    while let Some(rec) = decoder.decode_record_ref()? {
        if let Some(event) = map_record(rec) {
            events.push(event);
        }
    }
    Ok(events)
}

pub async fn fetch_historical(
    dataset: &str,
    symbols: &[String],
    start: OffsetDateTime,
    end: OffsetDateTime,
    schema: Schema,
) -> Result<Vec<MarketEvent>> {
    let mut client = HistoricalClient::builder()
        .key_from_env()
        .context("DATABENTO_API_KEY is required for Historical API access")?
        .build()?;
    let mut decoder = client
        .timeseries()
        .get_range(
            &GetRangeParams::builder()
                .dataset(dataset)
                .date_time_range(start..end)
                .symbols(symbols.to_vec())
                .stype_in(SType::Parent)
                .schema(schema)
                .build(),
        )
        .await?;
    let mut events = Vec::new();
    while let Some(rec) = decoder.decode_record_ref().await? {
        if let Some(event) = map_record(rec) {
            events.push(event);
        }
    }
    Ok(events)
}

/// Databento definition snapshots are published at UTC midnight Monday–Friday.
/// A historical window that starts later in the day misses those records, and
/// trades for unknown instruments are dropped.
fn day_chunks(start: OffsetDateTime, end: OffsetDateTime) -> Vec<(OffsetDateTime, OffsetDateTime)> {
    let mut chunks = Vec::new();
    let mut cursor = start;
    while cursor < end {
        let next_midnight = (cursor.date().next_day().unwrap_or(cursor.date()))
            .midnight()
            .assume_utc();
        let chunk_end = next_midnight.min(end);
        if chunk_end > cursor {
            chunks.push((cursor, chunk_end));
        }
        cursor = chunk_end;
        if chunks.len() > 16 {
            break;
        }
    }
    if chunks.is_empty() {
        chunks.push((start, end));
    }
    chunks
}

pub fn definition_fetch_start(start: OffsetDateTime) -> OffsetDateTime {
    let mut date = start.date();
    while matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday) {
        date = date.previous_day().expect("definition date underflow");
    }
    date.midnight().assume_utc()
}

pub async fn fetch_historical_bundle(
    dataset: &str,
    roots: &[String],
    start: OffsetDateTime,
    end: OffsetDateTime,
) -> Result<Vec<MarketEvent>> {
    let fut_symbols: Vec<String> = roots.iter().map(|r| format!("{r}.FUT")).collect();
    let opt_symbols: Vec<String> = roots.iter().map(|r| format!("{r}.OPT")).collect();
    let def_start = definition_fetch_start(start);
    let mut events = Vec::new();
    events.extend(fetch_historical(dataset, &fut_symbols, def_start, end, Schema::Definition).await?);
    match fetch_historical(dataset, &opt_symbols, def_start, end, Schema::Definition).await {
        Ok(mut chunk) => events.append(&mut chunk),
        Err(err) => tracing::warn!("options definition fetch skipped: {err:#}"),
    }
    for (chunk_start, chunk_end) in day_chunks(start, end) {
        tracing::info!("fetching GLBX history {chunk_start} .. {chunk_end}");
        for schema in [Schema::Tbbo, Schema::Mbp10, Schema::Statistics] {
            events.extend(fetch_historical(dataset, &fut_symbols, chunk_start, chunk_end, schema).await?);
        }
        for schema in [Schema::Tbbo, Schema::Statistics] {
            match fetch_historical(dataset, &opt_symbols, chunk_start, chunk_end, schema).await {
                Ok(mut chunk) => events.append(&mut chunk),
                Err(err) => tracing::warn!("options historical fetch skipped: {err:#}"),
            }
        }
    }
    events.sort_by_key(|e| match e {
        MarketEvent::Definition(_) => 0,
        other => other.ts_event(),
    });
    Ok(events)
}

pub struct LiveFeed {
    pub client: LiveClient,
}

impl LiveFeed {
    pub async fn connect(dataset: &str, symbols: &[String], schemas: &[Schema]) -> Result<Self> {
        let mut client = LiveClient::builder()
            .key_from_env()
            .context("DATABENTO_API_KEY is required for Live API access")?
            .dataset(dataset)
            .build()
            .await?;
        for schema in schemas {
            client
                .subscribe(
                    Subscription::builder()
                        .symbols(symbols.to_vec())
                        .schema(*schema)
                        .stype_in(SType::Parent)
                        .build(),
                )
                .await?;
        }
        client.start().await?;
        Ok(Self { client })
    }

    pub async fn next_event(&mut self) -> Result<Option<MarketEvent>> {
        loop {
            match self.client.next_record().await? {
                Some(rec) => {
                    if let Some(event) = map_record(rec) {
                        return Ok(Some(event));
                    }
                }
                None => return Ok(None),
            }
        }
    }
}

pub fn simulated_live_batch(seq: u64, ts_event: u64, es_px: f64, nq_px: f64) -> Vec<MarketEvent> {
    live_tick(seq, ts_event, es_px, nq_px)
}

#[cfg(test)]
mod tests {
    use super::definition_fetch_start;
    use time::macros::datetime;

    #[test]
    fn definition_start_rewinds_to_weekday_utc_midnight() {
        assert_eq!(
            definition_fetch_start(datetime!(2026-12-18 02:11:11 UTC)),
            datetime!(2026-12-18 00:00:00 UTC)
        );
        assert_eq!(
            definition_fetch_start(datetime!(2026-12-19 04:00:00 UTC)),
            datetime!(2026-12-18 00:00:00 UTC)
        );
        assert_eq!(
            definition_fetch_start(datetime!(2026-12-20 22:00:00 UTC)),
            datetime!(2026-12-18 00:00:00 UTC)
        );
        assert_eq!(
            definition_fetch_start(datetime!(2026-12-21 00:00:00 UTC)),
            datetime!(2026-12-21 00:00:00 UTC)
        );
    }
}

