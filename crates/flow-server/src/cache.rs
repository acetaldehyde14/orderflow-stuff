//! Compressed on-disk cache for Databento historical chunks.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use flow_core::types::MarketEvent;
use serde::{Deserialize, Serialize};

const CACHE_MAGIC: &[u8] = b"FLC1";

#[derive(Debug, Clone)]
pub struct CacheConfig {
    pub enabled: bool,
    pub dir: PathBuf,
    pub ttl_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheFile {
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
        self.cfg.dir.join(format!("{key}.json.zst"))
    }

    pub fn read_chunk(&self, key: &str, allow_stale_intraday: bool) -> Result<Option<Vec<MarketEvent>>> {
        if !self.cfg.enabled {
            return Ok(None);
        }
        let path = self.chunk_path(key);
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&path).with_context(|| format!("reading cache {}", path.display()))?;
        let decoded = decode_cache_bytes(&bytes)?;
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
        fs::create_dir_all(&self.cfg.dir)
            .with_context(|| format!("creating cache dir {}", self.cfg.dir.display()))?;
        let payload = CacheFile {
            schema_version: 1,
            stored_unix: now_unix(),
            complete_day,
            events: events.to_vec(),
        };
        let json = serde_json::to_vec(&payload)?;
        let compressed = zstd::encode_all(json.as_slice(), 3).context("zstd compress cache chunk")?;
        let mut out = Vec::with_capacity(CACHE_MAGIC.len() + compressed.len());
        out.extend_from_slice(CACHE_MAGIC);
        out.extend_from_slice(&compressed);
        let path = self.chunk_path(key);
        let tmp = path.with_extension("json.zst.tmp");
        fs::write(&tmp, out)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn clear(&self) -> Result<usize> {
        if !self.cfg.dir.exists() {
            return Ok(0);
        }
        let mut removed = 0;
        for entry in fs::read_dir(&self.cfg.dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("zst")
                || path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.ends_with(".json.zst"))
            {
                fs::remove_file(&path)?;
                removed += 1;
            }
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
    format!("{dataset}_{schema}_{joined}_{start}_{end}")
        .replace([':', '+'], "")
}

fn decode_cache_bytes(bytes: &[u8]) -> Result<CacheFile> {
    let payload = if bytes.starts_with(CACHE_MAGIC) {
        zstd::decode_all(&bytes[CACHE_MAGIC.len()..]).context("zstd decompress cache chunk")?
    } else {
        zstd::decode_all(bytes).context("zstd decompress cache chunk")?
    };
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
pub fn chunk_is_complete_day(end_unix_secs: i64, now_unix_secs: i64) -> bool {
    let day = 86_400;
    end_unix_secs.div_euclid(day) < now_unix_secs.div_euclid(day)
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
    fn clear_removes_compressed_files() {
        let dir = tempdir();
        let cache = DiskCache::new(CacheConfig {
            enabled: true,
            dir: dir.clone(),
            ttl_secs: 300,
        });
        cache.write_chunk("demo", &sample_events(), true).unwrap();
        assert_eq!(cache.clear().unwrap(), 1);
        assert!(cache.read_chunk("demo", false).unwrap().is_none());
    }
}
