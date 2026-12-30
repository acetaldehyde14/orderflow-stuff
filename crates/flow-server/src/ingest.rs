use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use databento::dbn::decode::{DbnMetadata, DecodeRecordRef, DynDecoder};
use databento::dbn::Record;
use databento::dbn::{
    compat::{ErrorMsgV1, SystemMsgV1},
    ErrorMsg, ErrorRec, RecordRef, SType, Schema, SystemMsg, SystemRec, VersionUpgradePolicy,
};
use databento::historical::metadata::DatasetRange;
use databento::historical::timeseries::GetRangeParams;
use databento::live::Subscription;
use databento::{HistoricalClient, LiveClient};
use flow_core::sample::{generate_sample, live_tick, SampleTape};
use flow_core::types::MarketEvent;
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, Weekday};

const DATASET_RANGE_TTL: Duration = Duration::from_secs(45);
#[allow(dead_code)]
pub(crate) const HISTORY_SCHEMAS: [Schema; 4] = [
    Schema::Definition,
    Schema::Tbbo,
    Schema::Mbp10,
    Schema::Statistics,
];

struct CachedDatasetRange {
    dataset: String,
    range: DatasetRange,
    fetched_at: Instant,
}

static DATASET_RANGE_CACHE: Mutex<Option<CachedDatasetRange>> = Mutex::new(None);

use crate::dbn_map::map_record_with_schema;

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
    let mut covered = std::collections::HashMap::<u32, Vec<(u64, u64)>>::new();
    for path in paths {
        let file = read_dbn(path)?;
        let mut bounds = std::collections::HashMap::new();
        for e in &file {
            if let MarketEvent::Trade(t) = e {
                let b = bounds
                    .entry(t.instrument_id)
                    .or_insert((t.ts_event, t.ts_event));
                b.0 = b.0.min(t.ts_event);
                b.1 = b.1.max(t.ts_event);
            }
        }
        for (id, (start, end)) in bounds {
            let windows = covered.entry(id).or_default();
            anyhow::ensure!(
                !windows.iter().any(|&(a, b)| a <= end && start <= b),
                "overlapping DBN trade streams for instrument {id} in {}",
                path.display()
            );
            windows.push((start, end));
        }
        events.extend(file);
    }
    sort_history(&mut events);
    Ok(events)
}

// A lifecycle update takes effect before executions at the same timestamp.
// Stable sorting preserves feed order among same-time executions.
fn sort_history(events: &mut [MarketEvent]) {
    events.sort_by_key(|e| {
        let lifecycle = matches!(
            e,
            MarketEvent::Definition(_) | MarketEvent::DefinitionDelete { .. }
        );
        (e.ts_event(), !lifecycle)
    });
}

fn merge_definitions(
    pending: &mut std::collections::VecDeque<MarketEvent>,
    chunk: &mut Vec<MarketEvent>,
    end: OffsetDateTime,
) {
    let count = pending.partition_point(|e| i128::from(e.ts_event()) < end.unix_timestamp_nanos());
    chunk.extend(pending.drain(..count));
    sort_history(chunk);
}

fn read_dbn(path: &Path) -> Result<Vec<MarketEvent>> {
    let mut decoder = DynDecoder::from_file(path, VersionUpgradePolicy::default())
        .with_context(|| format!("opening DBN file {}", path.display()))?;
    let schema = decoder.metadata().schema;
    let mut events = Vec::new();
    while let Some(rec) = decoder.decode_record_ref()? {
        if let Some(event) = map_record_with_schema(rec, schema) {
            events.push(event);
        }
    }
    Ok(events)
}

async fn fetch_historical_with_client(
    client: &mut HistoricalClient,
    dataset: &str,
    symbols: &[String],
    start: OffsetDateTime,
    end: OffsetDateTime,
    schema: Schema,
) -> Result<Vec<MarketEvent>> {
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
        if let Some(event) = map_record_with_schema(rec, Some(schema)) {
            events.push(event);
        }
    }
    Ok(events)
}

#[allow(dead_code)]
pub async fn fetch_historical(
    dataset: &str,
    symbols: &[String],
    start: OffsetDateTime,
    end: OffsetDateTime,
    schema: Schema,
) -> Result<(Vec<MarketEvent>, OffsetDateTime)> {
    let mut client = HistoricalClient::builder()
        .key_from_env()
        .context("DATABENTO_API_KEY is required for Historical API access")?
        .build()?;
    refresh_dataset_range(&mut client, dataset).await;
    let Some((start, end)) = clamp_request_to_available(dataset, schema, start, end) else {
        tracing::warn!(
            "skipping {schema:?} request {start}..{end}: starts at or after Databento available end"
        );
        anyhow::bail!("no available {schema:?} history for {start}..{end}");
    };
    match fetch_historical_with_client(&mut client, dataset, symbols, start, end, schema).await {
        Ok(events) => Ok((events, end)),
        Err(err) => {
            let message = format!("{err:#}");
            let Some(retry_end) = retry_end_after_available(start, end, &message) else {
                return Err(err);
            };
            tracing::warn!(
                "Databento {schema:?} end {end} is after available data; retrying once with end {retry_end}"
            );
            Ok((
                fetch_historical_with_client(
                    &mut client,
                    dataset,
                    symbols,
                    start,
                    retry_end,
                    schema,
                )
                .await?,
                retry_end,
            ))
        }
    }
}

/// Databento definition snapshots are published at UTC midnight Monday–Friday.
/// A historical window that starts later in the day misses those records, and
/// trades for unknown instruments are dropped.
#[cfg(test)]
fn day_chunks(start: OffsetDateTime, end: OffsetDateTime) -> Vec<(OffsetDateTime, OffsetDateTime)> {
    aligned_chunks(start, end, false)
}

fn hour_chunks(
    start: OffsetDateTime,
    end: OffsetDateTime,
) -> Vec<(OffsetDateTime, OffsetDateTime)> {
    aligned_chunks(start, end, true)
}

fn aligned_chunks(
    start: OffsetDateTime,
    end: OffsetDateTime,
    hourly: bool,
) -> Vec<(OffsetDateTime, OffsetDateTime)> {
    let mut chunks = Vec::new();
    let mut cursor = start.to_offset(time::UtcOffset::UTC);
    while cursor < end {
        let next = if hourly {
            let hour = crate::cache::align_hour_secs(cursor.unix_timestamp()) + 3_600;
            OffsetDateTime::from_unix_timestamp(hour).unwrap_or(end)
        } else {
            (cursor.date().next_day().unwrap_or(cursor.date()))
                .midnight()
                .assume_utc()
        };
        let chunk_end = next.min(end);
        if chunk_end <= cursor {
            chunks.push((cursor, end));
            break;
        }
        chunks.push((cursor, chunk_end));
        cursor = chunk_end;
    }
    chunks
}

/// Clamp a historical window so `end` does not pass Databento's available end.
/// When the requested end is later, shift `start` back by the same amount so the
/// lookback duration is preserved and `start` stays before `end`.
pub fn clamp_history_window(
    start: OffsetDateTime,
    end: OffsetDateTime,
    available_end: OffsetDateTime,
) -> (OffsetDateTime, OffsetDateTime) {
    if end <= available_end {
        return (start, end);
    }
    let duration = end - start;
    let clamped_end = available_end;
    let clamped_start = if duration.is_positive() {
        clamped_end - duration
    } else if start < clamped_end {
        start
    } else {
        clamped_end - time::Duration::seconds(1)
    };
    (clamped_start, clamped_end)
}

/// Earliest exclusive end across the dataset and any requested schema ranges.
pub fn available_end_for_schemas(range: &DatasetRange, schemas: &[Schema]) -> OffsetDateTime {
    let mut end = range.end;
    for schema in schemas {
        if let Some(schema_range) = range.range_by_schema.get(schema) {
            end = end.min(schema_range.end);
        }
    }
    end
}

fn schema_available_end(range: &DatasetRange, schema: Schema) -> OffsetDateTime {
    range
        .range_by_schema
        .get(&schema)
        .map(|schema_range| schema_range.end.min(range.end))
        .unwrap_or(range.end)
}

fn cache_guard() -> std::sync::MutexGuard<'static, Option<CachedDatasetRange>> {
    DATASET_RANGE_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn cached_dataset_range(dataset: &str) -> Option<DatasetRange> {
    let guard = cache_guard();
    let cached = guard.as_ref()?;
    if cached.dataset == dataset && cached.fetched_at.elapsed() < DATASET_RANGE_TTL {
        Some(cached.range.clone())
    } else {
        None
    }
}

fn store_dataset_range(dataset: &str, range: DatasetRange) {
    *cache_guard() = Some(CachedDatasetRange {
        dataset: dataset.to_string(),
        range,
        fetched_at: Instant::now(),
    });
}

async fn refresh_dataset_range(client: &mut HistoricalClient, dataset: &str) {
    if cached_dataset_range(dataset).is_some() {
        return;
    }
    match client.metadata().get_dataset_range(dataset).await {
        Ok(range) => store_dataset_range(dataset, range),
        Err(err) => tracing::warn!("Databento dataset range lookup failed for {dataset}: {err}"),
    }
}

/// Query Databento's dataset range (cached ~45s) and clamp the window to the
/// available end, preserving the requested lookback duration.
pub async fn clamp_historical_window(
    dataset: &str,
    start: OffsetDateTime,
    end: OffsetDateTime,
) -> (OffsetDateTime, OffsetDateTime) {
    if !api_key_present() {
        return (start, end);
    }
    let mut client = match HistoricalClient::builder()
        .key_from_env()
        .and_then(|builder| builder.build())
    {
        Ok(client) => client,
        Err(err) => {
            tracing::warn!("Databento dataset range lookup skipped: {err}");
            return (start, end);
        }
    };
    refresh_dataset_range(&mut client, dataset).await;
    let Some(range) = cached_dataset_range(dataset) else {
        return (start, end);
    };
    let available = available_end_for_schemas(&range, &[Schema::Tbbo, Schema::Mbp10]);
    let clamped = clamp_history_window(start, end, available);
    if clamped.1 != end {
        tracing::info!(
            "clamped Databento historical window {start}..{end} to {}..{} (available end {available})",
            clamped.0,
            clamped.1
        );
    }
    clamped
}

/// Clamp one schema request to the cached available end. `None` means the
/// request starts at or after that end, so the caller should skip it.
fn clamp_request_to_available(
    dataset: &str,
    schema: Schema,
    start: OffsetDateTime,
    end: OffsetDateTime,
) -> Option<(OffsetDateTime, OffsetDateTime)> {
    let Some(range) = cached_dataset_range(dataset) else {
        return Some((start, end));
    };
    let available = schema_available_end(&range, schema);
    let end = if end <= available { end } else { available };
    if start < end {
        Some((start, end))
    } else {
        None
    }
}

fn parse_databento_timestamp(raw: &str) -> Option<OffsetDateTime> {
    let raw = raw.trim();
    if let Ok(ts) = OffsetDateTime::parse(raw, &Rfc3339) {
        return Some(ts);
    }
    const SPACE_FRAC: &[time::format_description::BorrowedFormatItem<'_>] =
        time::macros::format_description!(
            "[year]-[month]-[day] [hour]:[minute]:[second].[subsecond][offset_hour sign:mandatory]:[offset_minute]"
        );
    const SPACE: &[time::format_description::BorrowedFormatItem<'_>] = time::macros::format_description!(
        "[year]-[month]-[day] [hour]:[minute]:[second][offset_hour sign:mandatory]:[offset_minute]"
    );
    if let Ok(ts) = OffsetDateTime::parse(raw, SPACE_FRAC) {
        return Some(ts);
    }
    OffsetDateTime::parse(raw, SPACE).ok()
}

/// Parse the available-end timestamp from a Databento `data_end_after_available_end` error.
pub fn parse_available_end(message: &str) -> Option<OffsetDateTime> {
    let lower = message.to_ascii_lowercase();
    let marker = "available up to '";
    let idx = lower.find(marker)?;
    let rest = &message[idx + marker.len()..];
    let quoted = rest.split('\'').next()?;
    parse_databento_timestamp(quoted)
}

fn is_available_end_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("data_end_after_available_end") || lower.contains("data available up to")
}

/// If `message` is a Databento available-end error and `start` is before that end,
/// return the clamped end to retry once. Otherwise return `None`.
pub fn retry_end_after_available(
    start: OffsetDateTime,
    end: OffsetDateTime,
    message: &str,
) -> Option<OffsetDateTime> {
    if !is_available_end_error(message) {
        return None;
    }
    let available = parse_available_end(message)?;
    if start < available && available < end {
        Some(available)
    } else {
        None
    }
}

pub fn definition_fetch_start(start: OffsetDateTime) -> OffsetDateTime {
    let mut date = start.to_offset(time::UtcOffset::UTC).date();
    while matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday) {
        date = date.previous_day().expect("definition date underflow");
    }
    date.midnight().assume_utc()
}

#[derive(Debug)]
pub struct Coverage {
    pub cache_hit: bool,
    pub end: OffsetDateTime,
    pub warnings: Vec<String>,
    pub fetch_failed: bool,
}

impl Coverage {
    fn record_limit(&mut self, schema: Schema, futures_side: bool, actual_end: OffsetDateTime) {
        // Optional feeds have independent publication delays. They must never
        // rewind the exclusive boundary used to replay futures executions.
        if futures_side && matches!(schema, Schema::Tbbo | Schema::Mbp10) {
            self.end = self.end.min(actual_end);
        }
        let side = if futures_side { "Futures" } else { "Options" };
        let warning = format!("{side} {schema} limited to {actual_end}");
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }
}

fn history_cache_key(
    dataset: &str,
    symbols: &[String],
    schema: Schema,
    start: OffsetDateTime,
    end: OffsetDateTime,
) -> String {
    crate::cache::chunk_key(
        dataset,
        &schema.to_string(),
        symbols,
        &start.unix_timestamp_nanos().to_string(),
        &end.unix_timestamp_nanos().to_string(),
    )
}

async fn schema_chunk(
    dataset: &str,
    symbols: &[String],
    schema: Schema,
    start: OffsetDateTime,
    end: OffsetDateTime,
    cache: Option<&crate::cache::DiskCache>,
    coverage: &mut Coverage,
    client: &mut HistoricalClient,
    futures_side: bool,
) -> Result<Vec<MarketEvent>> {
    if start >= end {
        return Ok(Vec::new());
    }
    let cacheable = if schema == Schema::Definition {
        true
    } else {
        start.unix_timestamp() == crate::cache::align_hour_secs(start.unix_timestamp())
            && end.unix_timestamp() == crate::cache::align_hour_secs(end.unix_timestamp())
    };
    let key = history_cache_key(dataset, symbols, schema, start, end);
    if cacheable {
        if let Some(cache) = cache.cloned() {
            let read_key = key.clone();
            match tokio::task::spawn_blocking(move || cache.read_chunk(&read_key, false)).await {
                Ok(Ok(Some(events))) => return Ok(events),
                Ok(Err(e)) => tracing::warn!("cache read skipped: {e:#}"),
                Err(e) => tracing::warn!("cache read skipped: {e}"),
                Ok(Ok(None)) => {}
            }
        }
    }
    coverage.cache_hit = false;
    refresh_dataset_range(client, dataset).await;
    let Some((req_start, req_end)) = clamp_request_to_available(dataset, schema, start, end) else {
        if futures_side && matches!(schema, Schema::Tbbo | Schema::Mbp10) {
            anyhow::bail!("No {schema} coverage for {start}..{end}");
        }
        coverage.record_limit(schema, futures_side, start);
        return Ok(Vec::new());
    };
    let (events, actual_end) =
        fetch_historical_with_retry(client, dataset, symbols, req_start, req_end, schema).await?;
    if actual_end < end {
        coverage.record_limit(schema, futures_side, actual_end);
    } else if cacheable {
        if let Some(cache) = cache.cloned() {
            let now = OffsetDateTime::now_utc().unix_timestamp();
            let complete = crate::cache::chunk_is_complete_hour(end.unix_timestamp(), now);
            let events_for_cache = events.clone();
            if let Err(e) = tokio::task::spawn_blocking(move || {
                cache.write_chunk(&key, &events_for_cache, complete)
            })
            .await
            .unwrap_or_else(|e| Err(e.into()))
            {
                tracing::warn!("cache write skipped: {e:#}");
            }
        }
    }
    Ok(events)
}

async fn fetch_historical_with_retry(
    client: &mut HistoricalClient,
    dataset: &str,
    symbols: &[String],
    start: OffsetDateTime,
    end: OffsetDateTime,
    schema: Schema,
) -> Result<(Vec<MarketEvent>, OffsetDateTime)> {
    match fetch_historical_with_client(client, dataset, symbols, start, end, schema).await {
        Ok(events) => Ok((events, end)),
        Err(err) => {
            let message = format!("{err:#}");
            let Some(retry_end) = retry_end_after_available(start, end, &message) else {
                return Err(err);
            };
            tracing::warn!(
                "Databento {schema:?} end {end} is after available data; retrying once with end {retry_end}"
            );
            Ok((
                fetch_historical_with_client(client, dataset, symbols, start, retry_end, schema)
                    .await?,
                retry_end,
            ))
        }
    }
}

#[cfg(test)]
pub fn history_chunk_count(start: OffsetDateTime, end: OffsetDateTime) -> u32 {
    let chunks = hour_chunks(start, end);
    (chunks.len() as u32).saturating_add(1)
}

/// Stream Databento history one definition snapshot plus hour-sized chunks.
/// Each callback receives a compact event vec that the caller should ingest
/// immediately; raw buffers are dropped after the callback returns.
pub async fn stream_historical_bundle<F>(
    dataset: &str,
    roots: &[String],
    start: OffsetDateTime,
    end: OffsetDateTime,
    cache: Option<&crate::cache::DiskCache>,
    mut on_chunk: F,
) -> Result<Coverage>
where
    F: FnMut(Vec<MarketEvent>, u32, u32) -> Result<()>,
{
    anyhow::ensure!(start < end, "history start must precede end");
    let mut client = HistoricalClient::builder()
        .key_from_env()
        .context("DATABENTO_API_KEY is required for Historical API access")?
        .build()?;
    refresh_dataset_range(&mut client, dataset).await;
    let futures: Vec<_> = roots.iter().map(|r| format!("{r}.FUT")).collect();
    let options: Vec<_> = roots.iter().map(|r| format!("{r}.OPT")).collect();
    // Hour chunks keep a day of MBP-10 from being decoded into one giant buffer.
    let hours = hour_chunks(start, end);
    let mut pending = std::collections::VecDeque::new();
    let total = hours.len() as u32 + 1;
    let mut coverage = Coverage {
        cache_hit: cache.is_some_and(|c| c.enabled()),
        end,
        warnings: vec![],
        fetch_failed: false,
    };
    // Cache independent, exact schema intervals. A partial result never commits
    // an entry for a longer request. Release each sorted chunk after ingestion.
    for (i, (a, b)) in std::iter::once((definition_fetch_start(start), end))
        .chain(hours)
        .enumerate()
    {
        if i != 0 && a >= coverage.end {
            break;
        }
        let mut chunk = Vec::new();
        for (symbols, schemas, futures_side) in [
            (
                &futures,
                // Fetch depth first so an earlier MBP end limits TBBO before decoding prints.
                &[Schema::Mbp10, Schema::Tbbo, Schema::Statistics][..],
                true,
            ),
            (&options, &[Schema::Tbbo, Schema::Statistics][..], false),
        ] {
            let schemas = if i == 0 {
                &[Schema::Definition][..]
            } else {
                schemas
            };
            for &schema in schemas {
                let chunk_end = b.min(coverage.end);
                match schema_chunk(
                    dataset,
                    symbols,
                    schema,
                    a,
                    chunk_end,
                    cache,
                    &mut coverage,
                    &mut client,
                    futures_side,
                )
                .await
                {
                    Ok(mut events) => chunk.append(&mut events),
                    Err(e) if !futures_side || schema == Schema::Statistics => {
                        let side = if futures_side { "Futures" } else { "Options" };
                        let msg = format!("{side} {schema} unavailable for {a}..{chunk_end} ({e})");
                        tracing::warn!("{msg}");
                        coverage.fetch_failed = true;
                        coverage.warnings.push(msg);
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        if i == 0 {
            sort_history(&mut chunk);
            pending = chunk.into();
            chunk = Vec::new();
            merge_definitions(&mut pending, &mut chunk, start);
        } else {
            // Received trades are already bounded by ts_recv. Only partition
            // the definition stream, never re-clip prints by event time.
            merge_definitions(&mut pending, &mut chunk, b.min(coverage.end));
        }
        on_chunk(chunk, i as u32 + 1, total)?;
    }
    Ok(coverage)
}

pub struct LiveFeed {
    pub client: LiveClient,
}

impl LiveFeed {
    pub async fn connect(
        dataset: &str,
        symbols: &[String],
        schemas: &[Schema],
        replay_start: Option<OffsetDateTime>,
    ) -> Result<Self> {
        let mut client = LiveClient::builder()
            .key_from_env()
            .context("DATABENTO_API_KEY is required for Live API access")?
            .dataset(dataset)
            .build()
            .await?;
        let futures: Vec<String> = symbols
            .iter()
            .filter(|symbol| symbol.ends_with(".FUT") || !symbol.ends_with(".OPT"))
            .cloned()
            .collect();
        let options: Vec<String> = symbols
            .iter()
            .filter(|symbol| symbol.ends_with(".OPT"))
            .cloned()
            .collect();
        let future_symbols = if futures.is_empty() {
            symbols.to_vec()
        } else {
            futures
        };
        subscribe_live(&mut client, &future_symbols, schemas, replay_start).await?;
        if !options.is_empty() {
            subscribe_live(&mut client, &options, &live_option_schemas(), replay_start).await?;
        }
        client.start().await?;
        Ok(Self { client })
    }
}

async fn subscribe_live(
    client: &mut LiveClient,
    symbols: &[String],
    schemas: &[Schema],
    replay_start: Option<OffsetDateTime>,
) -> Result<()> {
    for schema in schemas {
        let mut subscription = Subscription::builder()
            .symbols(symbols.to_vec())
            .schema(*schema)
            .stype_in(SType::Parent)
            .build();
        if *schema == Schema::Definition {
            subscription.start = Some(OffsetDateTime::UNIX_EPOCH);
        } else if let Some(start) = replay_start {
            subscription.start = clamp_live_replay_start(start, OffsetDateTime::now_utc());
        }
        client.subscribe(subscription).await?;
    }
    Ok(())
}

impl LiveFeed {
    pub async fn next_event(&mut self) -> Result<Option<MarketEvent>> {
        loop {
            match self.client.next_record().await? {
                Some(rec) => match classify_live_record(rec) {
                    LiveRecordAction::Event(event) => return Ok(Some(event)),
                    LiveRecordAction::Error(text) => return Err(anyhow!(text)),
                    LiveRecordAction::System { heartbeat, message } => {
                        if heartbeat {
                            tracing::debug!("Databento live heartbeat");
                        } else {
                            tracing::info!("Databento live system: {message}");
                        }
                    }
                    LiveRecordAction::Skip => {}
                },
                None => return Ok(None),
            }
        }
    }
}

#[derive(Debug)]
pub enum LiveRecordAction {
    Event(MarketEvent),
    Error(String),
    System { heartbeat: bool, message: String },
    Skip,
}

/// Classify a live DBN record. `ErrorMsg` becomes the exact Databento text;
/// heartbeats and subscription acks stay non-fatal.
pub fn classify_live_record(rec: RecordRef<'_>) -> LiveRecordAction {
    if let Some(text) = databento_error_text(rec) {
        return LiveRecordAction::Error(text);
    }
    if let Some((heartbeat, message)) = databento_system_text(rec) {
        return LiveRecordAction::System { heartbeat, message };
    }
    // Live TBBO historically shares rtype 1 with MBP-1. Treat L1 records as
    // TBBO so trades still emit; MBP-10 trades are dropped in `map_mbp10`.
    let schema = rec.rtype().ok().and_then(|rtype| match rtype {
        databento::dbn::RType::Mbp10 => Some(Schema::Mbp10),
        databento::dbn::RType::Tbbo | databento::dbn::RType::Mbp1 => Some(Schema::Tbbo),
        other => databento::dbn::RType::try_into_schema(other as u16),
    });
    if let Some(event) = map_record_with_schema(rec, schema) {
        return LiveRecordAction::Event(event);
    }
    LiveRecordAction::Skip
}

fn databento_error_text(rec: RecordRef<'_>) -> Option<String> {
    if let Ok(msg) = rec.try_get::<ErrorMsg>() {
        return Some(parsed_error_text(msg.err()));
    }
    if let Ok(msg) = rec.try_get::<ErrorMsgV1>() {
        return Some(parsed_error_text(msg.err()));
    }
    None
}

fn parsed_error_text(parsed: databento::dbn::Result<&str>) -> String {
    match parsed {
        Ok(text) if !text.is_empty() => text.to_string(),
        _ => "Databento live error".to_string(),
    }
}

fn databento_system_text(rec: RecordRef<'_>) -> Option<(bool, String)> {
    if let Ok(msg) = rec.try_get::<SystemMsg>() {
        return Some(system_text(msg.is_heartbeat(), msg.msg()));
    }
    if let Ok(msg) = rec.try_get::<SystemMsgV1>() {
        return Some(system_text(msg.is_heartbeat(), msg.msg()));
    }
    None
}

fn system_text(heartbeat: bool, parsed: databento::dbn::Result<&str>) -> (bool, String) {
    let message = parsed.unwrap_or("").to_string();
    let heartbeat = heartbeat || message.eq_ignore_ascii_case("Heartbeat");
    (heartbeat, message)
}

pub fn is_mbp10_unauthorized(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("mbp-10") && (lower.contains("not authorized") || lower.contains("unauthorized"))
}

pub fn live_depth_from_env() -> bool {
    std::env::var("FLOWLINE_LIVE_DEPTH")
        .map(|value| {
            let value = value.trim().to_ascii_lowercase();
            value == "mbp-1" || value == "mbp1"
        })
        .unwrap_or(false)
}

pub fn live_depth_schema(use_mbp1: bool) -> Schema {
    if use_mbp1 {
        Schema::Mbp1
    } else {
        Schema::Mbp10
    }
}

pub fn clamp_live_replay_start(
    start: OffsetDateTime,
    now: OffsetDateTime,
) -> Option<OffsetDateTime> {
    let floor = now - time::Duration::minutes(23 * 60 + 55);
    if start >= now {
        None
    } else {
        Some(start.max(floor))
    }
}

pub fn live_schemas(depth: Schema) -> Vec<Schema> {
    live_future_schemas(depth)
}

pub fn live_future_schemas(depth: Schema) -> Vec<Schema> {
    // MBP-1 already carries executions. Its wire records overlap TBBO.
    let mut schemas = vec![Schema::Definition, depth, Schema::Statistics];
    if depth != Schema::Mbp1 {
        schemas.push(Schema::Tbbo);
    }
    schemas
}

pub fn live_option_schemas() -> Vec<Schema> {
    vec![Schema::Definition, Schema::Tbbo, Schema::Statistics]
}

/// Exponential reconnect delay: 2s, 4s, 8s, then capped at 15s.
pub fn live_reconnect_backoff(failures: u32) -> Duration {
    let shift = failures.min(3);
    let secs = 2u64.saturating_mul(1u64 << shift).min(15);
    Duration::from_secs(secs)
}

pub fn simulated_live_batch(seq: u64, ts_event: u64, es_px: f64, nq_px: f64) -> Vec<MarketEvent> {
    live_tick(seq, ts_event, es_px, nq_px)
}

#[cfg(test)]
mod tests {
    use super::{
        available_end_for_schemas, clamp_history_window, definition_fetch_start,
        history_chunk_count, parse_available_end, retry_end_after_available,
    };
    use databento::dbn::Schema;
    use databento::historical::metadata::DatasetRange;
    use databento::historical::DateTimeRange;
    use std::collections::HashMap;
    use time::macros::datetime;

    const DATABENTO_422: &str = "Databento historical fetch failed (API error: 422 Unprocessable Entity The dataset GLBX.MDP3 has data available up to '2026-12-21 07:10:00+00:00'. The 'end' in the query ('2026-12-21 07:23:17.149208+00:00') is after the available range. Try requesting with an earlier 'end'. (case: data_end_after_available_end)); using sample data.";

    #[test]
    fn optional_limits_do_not_rewind_candle_replay() {
        let end = datetime!(2026-12-21 13:00 UTC);
        let mut coverage = super::Coverage {
            cache_hit: false,
            end,
            warnings: vec![],
            fetch_failed: false,
        };
        for minutes in [30, 90] {
            let early = end - time::Duration::minutes(minutes);
            coverage.record_limit(Schema::Statistics, true, early);
            coverage.record_limit(Schema::Definition, true, early);
            coverage.record_limit(Schema::Tbbo, false, early);
            assert_eq!(coverage.end, end);
        }
        assert!(!coverage.warnings.is_empty());
        let earlier = end - time::Duration::minutes(1);
        coverage.record_limit(Schema::Mbp10, true, earlier);
        assert_eq!(coverage.end, earlier);
    }

    #[test]
    fn same_day_definition_windows_have_distinct_keys() {
        let key = |hour| {
            super::history_cache_key(
                "GLBX.MDP3",
                &["NQ.FUT".into()],
                Schema::Definition,
                datetime!(2026-12-21 0:00 UTC),
                datetime!(2026-12-21 0:00 UTC) + time::Duration::hours(hour),
            )
        };
        assert_ne!(key(10), key(16));
    }

    #[test]
    fn deletion_preserves_prior_prints_in_dbn_and_hourly_history() {
        use flow_core::types::{Instrument, MarketEvent};
        use flow_core::{AnalyticsEngine, EngineConfig};
        let def = MarketEvent::Definition(Instrument::future(1002, "NQZ6", "NQ", 0.25, 20.0));
        let deleted = MarketEvent::DefinitionDelete {
            instrument_id: 1002,
            ts_event: 2_000_000_000,
        };
        let print = |ts: u64| {
            flow_core::sample::live_tick(1, ts * 1_000_000_000, 6100., 22000.)
                .into_iter()
                .find(|e| matches!(e, MarketEvent::Trade(t) if t.instrument_id == 1002))
                .unwrap()
        };
        let check = |events: &[MarketEvent]| {
            let mut engine = AnalyticsEngine::new(EngineConfig::default());
            engine.on_events(events);
            let snap = engine.snapshot("NQ", 10).unwrap();
            assert_eq!(snap.candles[0].trade_count, 1);
            assert_eq!(snap.candles.len(), 1);
        };
        let mut dbn = vec![print(1), print(3), def.clone(), deleted.clone()];
        super::sort_history(&mut dbn);
        check(&dbn);
        let mut pending = std::collections::VecDeque::from([def, deleted]);
        let mut first = vec![print(1)];
        let mut next = vec![print(3)];
        let at = |ts| time::OffsetDateTime::from_unix_timestamp_nanos(ts).unwrap();
        super::merge_definitions(&mut pending, &mut first, at(2_000_000_000));
        assert_eq!(pending.len(), 1);
        super::merge_definitions(&mut pending, &mut next, at(4_000_000_000));
        first.extend(next);
        check(&first);
    }

    #[test]
    fn clamp_preserves_lookback_when_end_passes_available_end() {
        let end = datetime!(2026-12-21 07:23:17.149208 UTC);
        let start = end - time::Duration::hours(24);
        let available = datetime!(2026-12-21 07:10:00 UTC);
        let (clamped_start, clamped_end) = clamp_history_window(start, end, available);
        assert_eq!(clamped_end, available);
        assert_eq!(clamped_end - clamped_start, end - start);
        assert!(clamped_start < clamped_end);
    }

    #[test]
    fn clamp_shifts_start_when_window_sits_past_available_end() {
        let start = datetime!(2026-12-21 07:15:00 UTC);
        let end = datetime!(2026-12-21 07:23:17 UTC);
        let available = datetime!(2026-12-21 07:10:00 UTC);
        let (clamped_start, clamped_end) = clamp_history_window(start, end, available);
        assert_eq!(clamped_end, available);
        assert_eq!(clamped_start, available - (end - start));
        assert!(clamped_start < clamped_end);
    }

    #[test]
    fn clamp_leaves_window_inside_available_range() {
        let start = datetime!(2026-12-20 07:23:17 UTC);
        let end = datetime!(2026-12-21 07:10:00 UTC);
        let available = datetime!(2026-12-21 07:10:00 UTC);
        assert_eq!(clamp_history_window(start, end, available), (start, end));
    }

    #[test]
    fn parses_exact_databento_422_available_end() {
        assert_eq!(
            parse_available_end(DATABENTO_422),
            Some(datetime!(2026-12-21 07:10:00 UTC))
        );
    }

    #[test]
    fn parses_rfc3339_available_end() {
        let message = "The dataset GLBX.MDP3 has data available up to '2026-12-21T07:10:00Z'. (case: data_end_after_available_end)";
        assert_eq!(
            parse_available_end(message),
            Some(datetime!(2026-12-21 07:10:00 UTC))
        );
        let fractional = "data available up to '2026-12-21T07:10:00.149208+00:00'";
        assert_eq!(
            parse_available_end(fractional),
            Some(datetime!(2026-12-21 07:10:00.149208 UTC))
        );
    }

    #[test]
    fn retries_exact_422_once_with_parsed_available_end() {
        let end = datetime!(2026-12-21 07:23:17.149208 UTC);
        let start = end - time::Duration::hours(24);
        assert_eq!(
            retry_end_after_available(start, end, DATABENTO_422),
            Some(datetime!(2026-12-21 07:10:00 UTC))
        );
    }

    #[test]
    fn does_not_retry_when_start_is_not_before_available_end() {
        let start = datetime!(2026-12-21 07:10:00 UTC);
        let end = datetime!(2026-12-21 07:23:17.149208 UTC);
        assert_eq!(retry_end_after_available(start, end, DATABENTO_422), None);
    }

    #[test]
    fn schema_ranges_tighten_dataset_available_end() {
        let mut range_by_schema = HashMap::new();
        range_by_schema.insert(
            Schema::Tbbo,
            DateTimeRange {
                start: datetime!(2026-12-01 00:00:00 UTC),
                end: datetime!(2026-12-21 07:09:00 UTC),
            },
        );
        range_by_schema.insert(
            Schema::Statistics,
            DateTimeRange {
                start: datetime!(2026-12-01 00:00:00 UTC),
                end: datetime!(2026-12-21 07:08:00 UTC),
            },
        );
        let range = DatasetRange {
            start: datetime!(2010-06-06 00:00:00 UTC),
            end: datetime!(2026-12-21 07:10:00 UTC),
            range_by_schema,
        };
        assert_eq!(
            available_end_for_schemas(&range, &[Schema::Tbbo, Schema::Mbp10]),
            datetime!(2026-12-21 07:09:00 UTC)
        );
    }

    #[test]
    fn does_not_retry_unrelated_errors() {
        let start = datetime!(2026-12-20 07:23:17 UTC);
        let end = datetime!(2026-12-21 07:23:17 UTC);
        assert_eq!(
            retry_end_after_available(start, end, "API error: 401 authentication failed"),
            None
        );
    }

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

    #[test]
    fn live_error_msg_returns_exact_databento_text() {
        use super::{classify_live_record, LiveRecordAction};
        use databento::dbn::{ErrorMsg, RecordRef};

        const MSG: &str = "Not authorized for mbp-10 schema";
        let err = ErrorMsg::new(1, None, MSG, true);
        let rec = RecordRef::from(&err);
        match classify_live_record(rec) {
            LiveRecordAction::Error(text) => assert_eq!(text, MSG),
            other => panic!("expected Databento ErrorMsg text, got {other:?}"),
        }
    }

    #[test]
    fn live_error_msg_v1_returns_exact_databento_text() {
        use super::{classify_live_record, LiveRecordAction};
        use databento::dbn::compat::ErrorMsgV1;
        use databento::dbn::RecordRef;

        const MSG: &str = "Not authorized for mbp-10 schema";
        let err = ErrorMsgV1::new(1, MSG);
        let rec = RecordRef::from(&err);
        match classify_live_record(rec) {
            LiveRecordAction::Error(text) => assert_eq!(text, MSG),
            other => panic!("expected Databento ErrorMsgV1 text, got {other:?}"),
        }
    }

    #[test]
    fn live_system_heartbeat_is_not_an_error() {
        use super::{classify_live_record, LiveRecordAction};
        use databento::dbn::{RecordRef, SystemMsg};

        let heartbeat = SystemMsg::heartbeat(1);
        let rec = RecordRef::from(&heartbeat);
        match classify_live_record(rec) {
            LiveRecordAction::System {
                heartbeat: true,
                message,
            } => {
                assert_eq!(message, "Heartbeat");
            }
            other => panic!("expected heartbeat SystemMsg, got {other:?}"),
        }
    }

    #[test]
    fn mbp10_authorization_error_falls_back_to_mbp1() {
        use super::{is_mbp10_unauthorized, live_depth_schema, live_schemas, HISTORY_SCHEMAS};
        use databento::dbn::Schema;

        assert!(is_mbp10_unauthorized("Not authorized for mbp-10 schema"));
        assert!(is_mbp10_unauthorized("NOT AUTHORIZED FOR MBP-10"));
        assert!(!is_mbp10_unauthorized("Not authorized for mbp-1 schema"));
        assert!(!is_mbp10_unauthorized("Databento live session closed"));

        assert_eq!(live_depth_schema(false), Schema::Mbp10);
        assert_eq!(live_depth_schema(true), Schema::Mbp1);
        assert_eq!(
            live_schemas(Schema::Mbp1),
            [Schema::Definition, Schema::Mbp1, Schema::Statistics]
        );
        assert!(HISTORY_SCHEMAS.contains(&Schema::Mbp10));
        assert!(!HISTORY_SCHEMAS.contains(&Schema::Mbp1));
        let start = datetime!(2026-12-18 14:30:00 UTC);
        let end = datetime!(2026-12-18 15:30:00 UTC);
        assert!(history_chunk_count(start, end) >= 2);
        let day_start = datetime!(2026-12-17 15:30:00 UTC);
        let day_end = datetime!(2026-12-18 15:30:00 UTC);
        assert!(history_chunk_count(day_start, day_end) >= 24);
    }

    #[test]
    fn exact_chunk_boundaries_and_utc_dates() {
        let a = datetime!(2026-12-18 14:30 UTC);
        let b = a + time::Duration::hours(1);
        let chunks = super::hour_chunks(a, b);
        assert_eq!(chunks[0].0, a);
        assert_eq!(chunks.last().unwrap().1, b);
        assert_eq!(
            super::day_chunks(
                a.replace_time(time::Time::MIDNIGHT),
                a.replace_time(time::Time::MIDNIGHT) + time::Duration::days(202)
            )
            .len(),
            202
        );
        assert_eq!(
            definition_fetch_start(datetime!(2026-12-18 02:00 +08)),
            datetime!(2026-12-17 00:00 UTC)
        );
    }

    #[test]
    fn live_replay_start_stays_inside_the_last_day() {
        let now = datetime!(2026-12-20 18:00:00 UTC);
        let stale = datetime!(2026-12-18 22:00:00 UTC);
        let clamped = super::clamp_live_replay_start(stale, now).unwrap();
        assert_eq!(clamped, datetime!(2026-12-19 18:05:00 UTC));
        assert_eq!(
            super::clamp_live_replay_start(datetime!(2026-12-20 17:00:00 UTC), now),
            Some(datetime!(2026-12-20 17:00:00 UTC))
        );
    }

    #[test]
    fn live_reconnect_backoff_doubles_until_fifteen_seconds() {
        use super::live_reconnect_backoff;
        use std::time::Duration;

        assert_eq!(live_reconnect_backoff(0), Duration::from_secs(2));
        assert_eq!(live_reconnect_backoff(1), Duration::from_secs(4));
        assert_eq!(live_reconnect_backoff(2), Duration::from_secs(8));
        assert_eq!(live_reconnect_backoff(3), Duration::from_secs(15));
        assert_eq!(live_reconnect_backoff(8), Duration::from_secs(15));
    }
}
