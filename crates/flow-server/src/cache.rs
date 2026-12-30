//! Compressed on-disk cache for Databento historical chunks.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use flow_core::types::MarketEvent;
use serde::{Deserialize, Serialize};

const CACHE_MAGIC: &[u8] = b"FLC1";
pub const CACHE_SCHEMA_VERSION: u32 = 3;
static CACHE_IO: std::sync::Mutex<()> = std::sync::Mutex::new(());
static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn safe_path(path: &Path) -> Result<()> {
    for ancestor in path.ancestors().filter(|a| !a.as_os_str().is_empty()) {
        match fs::symlink_metadata(ancestor) {
            Ok(m) => {
                anyhow::ensure!(!m.file_type().is_symlink(), "cache link refused");
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    anyhow::ensure!(m.file_attributes() & 0x400 == 0, "cache junction refused");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

const HOUR_SECS: i64 = 3_600;
#[allow(dead_code)]
const DAY_SECS: i64 = 86_400;

#[derive(Debug, Clone)]
pub struct CacheConfig {
    pub enabled: bool,
    pub dir: PathBuf,
    pub ttl_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheFile {
    key: String,
    schema_version: u32,
    stored_unix: u64,
    complete_day: bool,
    events: Vec<MarketEvent>,
}

#[derive(Debug, Clone)]
pub struct DiskCache {
    cfg: CacheConfig,
}

impl DiskCache {
    pub fn new(cfg: CacheConfig) -> Self {
        Self { cfg }
    }

    pub fn config(&self) -> &CacheConfig {
        &self.cfg
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.cfg.enabled = enabled;
    }

    pub fn enabled(&self) -> bool {
        self.cfg.enabled
    }

    pub fn dir(&self) -> &Path {
        &self.cfg.dir
    }

    pub fn chunk_path(&self, key: &str) -> PathBuf {
        self.cfg
            .dir
            .join("flowline-v3")
            .join(format!("{key}.json.zst"))
    }

    pub fn read_chunk(
        &self,
        key: &str,
        allow_stale_intraday: bool,
    ) -> Result<Option<Vec<MarketEvent>>> {
        if !self.cfg.enabled {
            return Ok(None);
        }
        anyhow::ensure!(valid_key(key), "invalid cache key");
        let _guard = CACHE_IO.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.chunk_path(key);
        safe_path(&path)?;
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&path).with_context(|| format!("reading cache {}", path.display()))?;
        let Ok(decoded) = decode_cache_bytes(&bytes) else {
            return Ok(None);
        };
        if decoded.key != key || decoded.schema_version != CACHE_SCHEMA_VERSION {
            return Ok(None);
        }
        if !decoded.complete_day && !allow_stale_intraday {
            let age = now_unix().saturating_sub(decoded.stored_unix);
            if age >= self.cfg.ttl_secs {
                return Ok(None);
            }
        }
        Ok(Some(decoded.events))
    }

    pub fn write_chunk(&self, key: &str, events: &[MarketEvent], complete_day: bool) -> Result<()> {
        if !self.cfg.enabled {
            return Ok(());
        }
        anyhow::ensure!(valid_key(key), "invalid cache key");
        let path = self.chunk_path(key);
        safe_path(&path)?;
        fs::create_dir_all(self.cfg.dir.join("flowline-v3"))
            .with_context(|| format!("creating cache dir {}", self.cfg.dir.display()))?;
        let payload = CacheFile {
            key: key.to_owned(),
            schema_version: CACHE_SCHEMA_VERSION,
            stored_unix: now_unix(),
            complete_day,
            events: events.to_vec(),
        };
        let json = serde_json::to_vec(&payload)?;
        let compressed =
            zstd::encode_all(json.as_slice(), 3).context("zstd compress cache chunk")?;
        let mut out = Vec::with_capacity(CACHE_MAGIC.len() + compressed.len());
        out.extend_from_slice(CACHE_MAGIC);
        out.extend_from_slice(&compressed);
        let _guard = CACHE_IO.lock().unwrap_or_else(|e| e.into_inner());
        safe_path(&path)?;
        if path.exists() {
            let prior = fs::read(&path)
                .ok()
                .and_then(|bytes| decode_cache_bytes(&bytes).ok());
            if let Some(prior) = prior {
                anyhow::ensure!(prior.key == key, "cache key mismatch");
            }
        }
        replace_chunk(&path, |file| std::io::Write::write_all(file, &out))
    }

    pub fn clear(&self) -> Result<usize> {
        let _guard = CACHE_IO.lock().unwrap_or_else(|e| e.into_inner());
        let dir = self.cfg.dir.join("flowline-v3");
        safe_path(&dir)?;
        if !dir.try_exists()? {
            return Ok(0);
        }
        let mut removed = 0;
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_file() {
                continue;
            }
            let Some(_key) = path
                .file_name()
                .and_then(|f| f.to_str())
                .and_then(|n| n.strip_suffix(".json.zst"))
                .filter(|k| valid_key(k))
            else {
                continue;
            };
            safe_path(&path)?;
            let bytes = fs::read(&path)?;
            if !bytes.starts_with(CACHE_MAGIC) {
                continue;
            }
            fs::remove_file(&path).with_context(|| {
                format!(
                    "removed {removed} entries before failure at {}",
                    path.display()
                )
            })?;
            removed += 1;
        }
        Ok(removed)
    }
}

pub fn default_cache_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("FLOWLINE_CACHE_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".cache").join("flowline");
    }
    PathBuf::from(".flowline-cache")
}

pub fn cache_enabled_from_env() -> Option<bool> {
    match std::env::var("FLOWLINE_CACHE") {
        Ok(v) => match v.trim() {
            "0" | "false" | "off" | "no" => Some(false),
            "1" | "true" | "on" | "yes" => Some(true),
            _ => None,
        },
        Err(_) => None,
    }
}

pub fn chunk_key(
    dataset: &str,
    schema: &str,
    symbols: &[String],
    start: &str,
    end: &str,
) -> String {
    let mut symbols = symbols.to_vec();
    symbols.sort();
    let joined = symbols.join("-").replace('.', "_");
    let dataset = dataset.replace('.', "_");
    format!("{dataset}_{schema}_{joined}_{start}_{end}").replace([':', '+'], "")
}

/// Align a UTC timestamp down to the containing hour boundary.
pub fn align_hour_secs(unix_secs: i64) -> i64 {
    unix_secs.div_euclid(HOUR_SECS) * HOUR_SECS
}

/// Align a UTC timestamp down to the containing UTC day boundary.
#[allow(dead_code)]
pub fn align_day_secs(unix_secs: i64) -> i64 {
    unix_secs.div_euclid(DAY_SECS) * DAY_SECS
}

pub fn chunk_is_complete_hour(end_unix_secs: i64, now_unix_secs: i64) -> bool {
    end_unix_secs <= align_hour_secs(now_unix_secs)
}

// Same-directory rename replaces the destination only after the new file
// is complete. Never unlink a working cache entry on a failed refresh.
fn replace_chunk(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> std::io::Result<()>,
) -> Result<()> {
    let id = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}-{id}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&tmp)?;
    let result = write(&mut file);
    drop(file);
    if let Err(err) = result.and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

fn decode_cache_bytes(bytes: &[u8]) -> Result<CacheFile> {
    anyhow::ensure!(bytes.starts_with(CACHE_MAGIC), "missing cache magic");
    let payload =
        zstd::decode_all(&bytes[CACHE_MAGIC.len()..]).context("zstd decompress cache chunk")?;
    let file: CacheFile = serde_json::from_slice(&payload)?;
    Ok(file)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// True when the chunk ends before the current UTC day, so it is a completed session slice.
#[allow(dead_code)]
pub fn chunk_is_complete_day(end_unix_secs: i64, now_unix_secs: i64) -> bool {
    end_unix_secs <= align_day_secs(now_unix_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flow_core::types::{Instrument, MarketEvent};
    fn tempdir() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "flowline-cache-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_events() -> Vec<MarketEvent> {
        vec![MarketEvent::Definition(Instrument::future(
            1, "ESZ6", "ES", 0.25, 50.0,
        ))]
    }

    #[test]
    fn compressed_round_trip_and_cache_hit() {
        let dir = tempdir();
        let cache = DiskCache::new(CacheConfig {
            enabled: true,
            dir: dir.clone(),
            ttl_secs: 300,
        });
        let events = sample_events();
        cache.write_chunk("demo", &events, true).unwrap();
        let loaded = cache.read_chunk("demo", false).unwrap().expect("hit");
        assert_eq!(loaded.len(), 1);
        match &loaded[0] {
            MarketEvent::Definition(def) => assert_eq!(def.symbol, "ESZ6"),
            _ => panic!("unexpected event"),
        }
        let raw = fs::read(cache.chunk_path("demo")).unwrap();
        assert!(raw.starts_with(CACHE_MAGIC));
        assert!(raw.len() < serde_json::to_vec(&events).unwrap().len() + 32);
    }

    #[test]
    fn disabled_cache_is_a_miss_and_does_not_write() {
        let dir = tempdir();
        let cache = DiskCache::new(CacheConfig {
            enabled: false,
            dir: dir.clone(),
            ttl_secs: 300,
        });
        cache.write_chunk("demo", &sample_events(), true).unwrap();
        assert!(cache.read_chunk("demo", false).unwrap().is_none());
        assert!(!cache.chunk_path("demo").exists());
    }

    #[test]
    fn ttl_expires_intraday_chunk_but_keeps_complete_day() {
        let dir = tempdir();
        let cache = DiskCache::new(CacheConfig {
            enabled: true,
            dir: dir.clone(),
            ttl_secs: 1,
        });
        cache.write_chunk("today", &sample_events(), false).unwrap();
        cache.write_chunk("past", &sample_events(), true).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert!(cache.read_chunk("today", false).unwrap().is_none());
        assert!(cache.read_chunk("past", false).unwrap().is_some());
    }

    #[test]
    fn cache_identity_requires_exact_coverage() {
        let roots = vec!["NQ.FUT".to_owned(), "ES.FUT".to_owned()];
        for schema in ["definition", "tbbo", "mbp-10"] {
            let key = |a, b| chunk_key("GLBX.MDP3", schema, &roots, a, b);
            assert_ne!(key("100", "500"), key("100", "501"));
            assert_ne!(key("100", "500"), key("101", "500"));
            assert_eq!(
                key("100", "500"),
                chunk_key(
                    "GLBX.MDP3",
                    schema,
                    &[roots[1].clone(), roots[0].clone()],
                    "100",
                    "500"
                )
            );
        }
        assert_eq!(align_hour_secs(3_601), 3_600);
        assert_eq!(align_day_secs(86_401), 86_400);
    }

    #[test]
    fn stale_schema_version_is_a_cache_miss() {
        let dir = tempdir();
        let cache = DiskCache::new(CacheConfig {
            enabled: true,
            dir: dir.clone(),
            ttl_secs: 300,
        });
        cache.write_chunk("demo", &sample_events(), true).unwrap();
        let path = cache.chunk_path("demo");
        let bytes = fs::read(&path).unwrap();
        let payload = zstd::decode_all(&bytes[CACHE_MAGIC.len()..]).unwrap();
        let mut file: CacheFile = serde_json::from_slice(&payload).unwrap();
        file.schema_version = 1;
        let json = serde_json::to_vec(&file).unwrap();
        let compressed = zstd::encode_all(json.as_slice(), 3).unwrap();
        let mut out = Vec::from(CACHE_MAGIC);
        out.extend_from_slice(&compressed);
        fs::write(&path, out).unwrap();
        assert!(cache.read_chunk("demo", false).unwrap().is_none());
    }

    #[test]
    fn clear_removes_compressed_files() {
        let dir = tempdir();
        let cache = DiskCache::new(CacheConfig {
            enabled: true,
            dir: dir.clone(),
            ttl_secs: 300,
        });
        cache.write_chunk("demo", &sample_events(), true).unwrap();
        let recording = dir.join("capture.dbn.zst");
        let fake = cache.chunk_path("lookalike");
        fs::write(&recording, b"archive").unwrap();
        fs::write(&fake, b"not cache").unwrap();
        assert!(cache.write_chunk("../escape", &[], false).is_err());
        assert_eq!(cache.clear().unwrap(), 1);
        assert!(recording.exists() && fake.exists());
        assert!(chunk_is_complete_day(86400, 90000));
        assert!(cache.read_chunk("demo", false).unwrap().is_none());
    }

    #[test]
    fn failed_refresh_preserves_previous_chunk() {
        let cache = DiskCache::new(CacheConfig {
            enabled: true,
            dir: tempdir(),
            ttl_secs: 300,
        });
        cache
            .write_chunk("original", &sample_events(), true)
            .unwrap();
        let path = cache.chunk_path("original");
        let original = fs::read(&path).unwrap();
        let result = replace_chunk(&path, |file| {
            std::io::Write::write_all(file, b"partial")?;
            Err(std::io::Error::other("disk full"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(cache.read_chunk("original", false).unwrap().is_some());
    }

    #[test]
    fn corrupt_and_stale_files_can_be_replaced_and_cleared() {
        let dir = tempdir();
        let cache = DiskCache::new(CacheConfig {
            enabled: true,
            dir: dir.clone(),
            ttl_secs: 300,
        });
        cache.write_chunk("demo", &sample_events(), true).unwrap();
        let path = cache.chunk_path("demo");
        fs::write(&path, b"FLC1truncated").unwrap();
        assert!(cache.read_chunk("demo", false).unwrap().is_none());
        cache.write_chunk("demo", &sample_events(), true).unwrap();
        assert!(cache.read_chunk("demo", false).unwrap().is_some());
        fs::write(&path, b"FLC1truncated").unwrap();
        assert_eq!(cache.clear().unwrap(), 1);
        assert!(!path.exists());
    }
}
