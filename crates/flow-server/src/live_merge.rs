//! Retain the single authoritative execution stream in arrival order. Sequence
//! numbers identify venue messages and can repeat across and within events.
use flow_core::{engine::AnalyticsEngine, types::MarketEvent};
use std::collections::{HashMap, VecDeque};

#[derive(Default)]
pub struct Journal {
    definitions: HashMap<u32, MarketEvent>,
    events: VecDeque<MarketEvent>,
    evicted_through: Option<u64>,
}

impl Journal {
    pub fn record(&mut self, events: &[MarketEvent]) {
        for event in events {
            if let MarketEvent::Definition(d) = event {
                self.definitions.insert(d.instrument_id, event.clone());
                continue;
            }
            self.events.push_back(event.clone());
            if self.events.len() > 250_000 {
                let ts = self.events.pop_front().unwrap().ts_event();
                self.evicted_through = Some(self.evicted_through.unwrap_or(0).max(ts));
            }
        }
    }

    /// Drop events fully covered by a freshly loaded history tape. Definitions
    /// stay so replays after partial eviction can still resolve instruments.
    pub fn compact_through(&mut self, boundary: u64) {
        while let Some(front) = self.events.front() {
            if front.ts_event() < boundary {
                let ts = self.events.pop_front().unwrap().ts_event();
                self.evicted_through = Some(self.evicted_through.unwrap_or(0).max(ts));
            } else {
                break;
            }
        }
    }

    // History is requested for all roots over the same half-open window.
    // Its exclusive end, never a different instrument's last tick, is the boundary.
    pub fn replay(&self, engine: &mut AnalyticsEngine, end: u64) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.evicted_through.is_none_or(|ts| ts < end),
            "Live journal no longer covers this refresh. Keeping the current stream."
        );
        for def in self.definitions.values() {
            engine.on_event(def);
        }
        for e in &self.events {
            if e.ts_event() >= end {
                engine.on_event(e);
            }
        }
        Ok(())
    }

    /// Replay when possible; otherwise return a user-facing warning string.
    pub fn try_replay(&self, engine: &mut AnalyticsEngine, end: u64) -> Option<String> {
        self.replay(engine, end)
            .err()
            .map(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flow_core::{engine::EngineConfig, sample::live_tick, types::Instrument};
    #[test]
    fn same_sequence_and_identical_fills_survive_replay() {
        let mut j = Journal::default();
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        let batch = live_tick(37, 1_000_000, 6100., 22000.);
        j.record(&[MarketEvent::Definition(Instrument::future(
            1002, "NQZ6", "NQ", 0.25, 20.,
        ))]);
        j.record(&batch);
        j.replay(&mut engine, 1_000_000).unwrap();
        let snap = engine.snapshot("NQ", 1).unwrap();
        assert_eq!(snap.sweeps.len(), 1);
        assert_eq!(snap.sweeps[0].total_size, 30);
        assert_eq!(snap.candles[0].volume, 30);
        let mut j = Journal::default();
        let first = batch
            .iter()
            .find(|e| matches!(e,MarketEvent::Trade(t) if t.instrument_id==1002))
            .unwrap();
        j.record(&[first.clone(), first.clone()]);
        j.replay(&mut engine, first.ts_event()).unwrap();
        assert_eq!(engine.snapshot("NQ", 1).unwrap().candles[0].volume, 50);
    }

    #[test]
    fn overflow_does_not_replace_active_view() {
        let journal = Journal {
            evicted_through: Some(100),
            ..Default::default()
        };
        let mut e = AnalyticsEngine::new(EngineConfig::default());
        assert!(journal.replay(&mut e, 100).is_err());
        assert!(journal.replay(&mut e, 101).is_ok());
    }

    #[test]
    fn compact_through_drops_history_covered_events() {
        let mut j = Journal::default();
        let batch = live_tick(1, 5_000_000, 6100., 22000.);
        j.record(&batch);
        assert!(!j.events.is_empty());
        j.compact_through(10_000_000);
        assert!(j.events.is_empty());
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        assert!(j.replay(&mut engine, 5_000_001).is_err());
    }
}