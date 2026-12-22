//! In-flight historical load coalescing and bounded in-memory range cache.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde::Serialize;
use tokio::sync::{watch, Mutex};

#[derive(Debug, Clone, Serialize)]
pub struct LoadProgress {
    pub symbol: String,
    pub range: String,
    pub loading: bool,
    pub progress_stage: String,
    pub chunks_completed: u32,
    pub chunks_total: u32,
    pub source: String,
    pub cache_hit: bool,
    pub error: Option<String>,
}

impl LoadProgress {
    pub fn idle(symbol: &str, range: &str, source: &str) -> Self {
        Self {
            symbol: symbol.to_string(),
            range: range.to_string(),
            loading: false,
            progress_stage: "ready".into(),
            chunks_completed: 0,
            chunks_total: 0,
            source: source.to_string(),
            cache_hit: false,
            error: None,
        }
    }

    pub fn loading(symbol: &str, range: &str, stage: &str, done: u32, total: u32) -> Self {
        Self {
            symbol: symbol.to_string(),
            range: range.to_string(),
            loading: true,
            progress_stage: stage.to_string(),
            chunks_completed: done,
            chunks_total: total,
            source: "loading".into(),
            cache_hit: false,
            error: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct FetchCounter {
    inner: Arc<AtomicU64>,
}

impl FetchCounter {
    pub fn bump(&self) -> u64 {
        self.inner.fetch_add(1, Ordering::SeqCst) + 1
    }

    #[cfg(test)]
    pub fn get(&self) -> u64 {
        self.inner.load(Ordering::SeqCst)
    }
}

struct Inflight {
    progress: watch::Sender<LoadProgress>,
}

#[derive(Default)]
pub struct LoadCoordinator {
    inflight: Mutex<HashMap<(String, String), Arc<Inflight>>>,
    pub fetches: FetchCounter,
}

impl LoadCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Join an existing load for `(symbol, range)` or start a new one.
    /// Returns `(receiver, started_new)`.
    pub async fn join_or_start(
        &self,
        symbol: &str,
        range: &str,
        initial: LoadProgress,
    ) -> (watch::Receiver<LoadProgress>, bool) {
        let key = (symbol.to_string(), range.to_string());
        let mut inflight = self.inflight.lock().await;
        if let Some(existing) = inflight.get(&key) {
            return (existing.progress.subscribe(), false);
        }
        let (tx, rx) = watch::channel(initial);
        inflight.insert(key, Arc::new(Inflight { progress: tx }));
        (rx, true)
    }

    pub async fn publish(&self, symbol: &str, range: &str, progress: LoadProgress) {
        let inflight = self.inflight.lock().await;
        if let Some(slot) = inflight.get(&(symbol.to_string(), range.to_string())) {
            let _ = slot.progress.send(progress);
        }
    }

    pub async fn finish(&self, symbol: &str, range: &str, progress: LoadProgress) {
        let mut inflight = self.inflight.lock().await;
        if let Some(slot) = inflight.remove(&(symbol.to_string(), range.to_string())) {
            let _ = slot.progress.send(progress);
        }
    }

    pub async fn snapshot_progress(&self) -> Vec<LoadProgress> {
        let inflight = self.inflight.lock().await;
        inflight
            .values()
            .map(|slot| slot.progress.borrow().clone())
            .collect()
    }
}

/// Keep at most `capacity` lookback engines in RAM. Oldest unused keys are dropped.
#[derive(Debug)]
pub struct RangeLru<T> {
    capacity: usize,
    order: VecDeque<u32>,
    items: HashMap<u32, T>,
}

impl<T> RangeLru<T> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            order: VecDeque::new(),
            items: HashMap::new(),
        }
    }

    pub fn get(&mut self, key: u32) -> Option<&T> {
        if self.items.contains_key(&key) {
            self.touch(key);
            self.items.get(&key)
        } else {
            None
        }
    }

    pub fn get_cloned(&mut self, key: u32) -> Option<T>
    where
        T: Clone,
    {
        self.get(key).cloned()
    }

    pub fn set_capacity(&mut self, capacity: usize) -> Vec<u32> {
        self.capacity = capacity.max(1);
        let mut evicted = Vec::new();
        while self.items.len() > self.capacity {
            if let Some(old) = self.order.pop_front() {
                self.items.remove(&old);
                evicted.push(old);
            } else {
                break;
            }
        }
        evicted
    }

    pub fn insert(&mut self, key: u32, value: T) -> Vec<u32> {
        if self.items.contains_key(&key) {
            self.items.insert(key, value);
            self.touch(key);
            return Vec::new();
        }
        self.items.insert(key, value);
        self.order.push_back(key);
        let mut evicted = Vec::new();
        while self.items.len() > self.capacity {
            if let Some(old) = self.order.pop_front() {
                if old == key {
                    self.order.push_back(old);
                    break;
                }
                self.items.remove(&old);
                evicted.push(old);
            } else {
                break;
            }
        }
        evicted
    }

    #[cfg(test)]
    pub fn contains(&self, key: u32) -> bool {
        self.items.contains_key(&key)
    }

    pub fn longest_at_least(&self, hours: u32) -> Option<u32> {
        self.items
            .keys()
            .copied()
            .filter(|k| *k >= hours)
            .min()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    fn touch(&mut self, key: u32) {
        self.order.retain(|k| *k != key);
        self.order.push_back(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[tokio::test]
    async fn concurrent_requests_coalesce_onto_one_fetch() {
        let coord = Arc::new(LoadCoordinator::new());
        let fetches = Arc::new(AtomicUsize::new(0));
        let start = |coord: Arc<LoadCoordinator>, fetches: Arc<AtomicUsize>| async move {
            let (_rx, started) = coord
                .join_or_start("ES", "1d", LoadProgress::loading("ES", "1d", "fetch", 0, 4))
                .await;
            if started {
                fetches.fetch_add(1, Ordering::SeqCst);
                coord.fetches.bump();
                tokio::time::sleep(Duration::from_millis(80)).await;
                coord
                    .finish(
                        "ES",
                        "1d",
                        LoadProgress::idle("ES", "1d", "databento"),
                    )
                    .await;
            } else {
                let mut rx = coord
                    .join_or_start("ES", "1d", LoadProgress::loading("ES", "1d", "fetch", 0, 4))
                    .await
                    .0;
                let _ = rx.changed().await;
            }
        };
        let a = start(coord.clone(), fetches.clone());
        let b = start(coord.clone(), fetches.clone());
        tokio::join!(a, b);
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        assert_eq!(coord.fetches.get(), 1);
    }

    #[test]
    fn lru_evicts_oldest_range() {
        let mut lru = RangeLru::new(2);
        assert!(lru.insert(6, "6h").is_empty());
        assert!(lru.insert(24, "1d").is_empty());
        let evicted = lru.insert(168, "7d");
        assert_eq!(evicted, vec![6]);
        assert!(!lru.contains(6));
        assert!(lru.contains(24));
        assert!(lru.contains(168));
        assert_eq!(lru.len(), 2);
        assert_eq!(lru.longest_at_least(12), Some(24));
    }
}
