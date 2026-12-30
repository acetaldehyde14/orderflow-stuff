//! Retain the single authoritative execution stream in arrival order. Sequence
//! numbers identify venue messages and can repeat across and within events.
use flow_core::{engine::AnalyticsEngine, types::MarketEvent};
use std::collections::{HashMap, VecDeque};

// Historical TBBO uses an exclusive receipt-time end. Candle bucketing
// and the per-instrument execution ordering still use exchange time.
pub fn history_timestamp(event: &MarketEvent) -> u64 {
    match event {
        MarketEvent::Trade(t) if t.ts_recv != 0 && t.ts_recv != u64::MAX => t.ts_recv,
        MarketEvent::Book(b) if b.ts_recv != 0 && b.ts_recv != u64::MAX => b.ts_recv,
        _ => event.ts_event(),
    }
}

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
            if let MarketEvent::DefinitionDelete { instrument_id, .. } = event {
                self.definitions.remove(instrument_id);
            }
            self.events.push_back(event.clone());
            if self.events.len() > 250_000 {
                let ts = history_timestamp(&self.events.pop_front().unwrap());
                self.evicted_through = Some(self.evicted_through.unwrap_or(0).max(ts));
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
            if history_timestamp(e) >= end {
                engine.on_event(e);
            }
        }
        Ok(())
    }

    pub fn events_since(&self, end: u64) -> impl Iterator<Item = &MarketEvent> {
        self.events
            .iter()
            .filter(move |event| history_timestamp(event) >= end)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct AppliedMark {
    ts: u64,
    count: u32,
    skip_remaining: u32,
    replaying: bool,
}

/// Remembers the last applied live record per instrument and record type.
/// The watermark is consulted only while a reconnect replay overlaps records
/// that were already applied. Definitions never move it.
#[derive(Default)]
pub struct LiveWatermark {
    marks: HashMap<(u32, u8), AppliedMark>,
}

impl LiveWatermark {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn replay_start(&self) -> Option<u64> {
        self.marks
            .iter()
            .filter(|((_, kind), _)| *kind != 4)
            .map(|(_, mark)| mark.ts)
            .min()
    }

    pub fn begin_replay(&mut self) {
        // replay_start includes illiquid contracts. Keep their skip counts
        // for the whole replay, even when a busier contract is hours ahead.
        for mark in self.marks.values_mut() {
            mark.replaying = true;
            mark.skip_remaining = mark.count;
        }
    }

    pub fn should_skip(&mut self, event: &MarketEvent) -> bool {
        let Some(key) = record_key(event) else {
            return false;
        };
        let Some(mark) = self.marks.get_mut(&key) else {
            return false;
        };
        if !mark.replaying {
            return false;
        }
        let ts = event.ts_event();
        if ts < mark.ts {
            return true;
        }
        if ts == mark.ts && mark.skip_remaining > 0 {
            mark.skip_remaining -= 1;
            return true;
        }
        false
    }

    pub fn observe(&mut self, event: &MarketEvent) {
        let Some(key) = record_key(event) else {
            return;
        };
        let ts = event.ts_event();
        let mark = self.marks.entry(key).or_default();
        if mark.replaying && ts > mark.ts {
            mark.replaying = false;
        }
        if ts > mark.ts {
            mark.ts = ts;
            mark.count = 1;
        } else if ts == mark.ts {
            mark.count = mark.count.saturating_add(1);
        }
    }
}

fn record_key(event: &MarketEvent) -> Option<(u32, u8)> {
    match event {
        MarketEvent::Definition(_) | MarketEvent::DefinitionDelete { .. } => None,
        MarketEvent::Trade(trade) => Some((trade.instrument_id, 1)),
        MarketEvent::Book(book) => Some((book.instrument_id, 2)),
        MarketEvent::Quote { instrument_id, .. } => Some((*instrument_id, 3)),
        MarketEvent::OpenInterest(oi) => Some((oi.instrument_id, 4)),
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
    fn replay_keeps_a_contract_redefined_after_an_earlier_delete() {
        let mut journal = Journal::default();
        let def = MarketEvent::Definition(Instrument::future(1002, "NQZ6", "NQ", 0.25, 20.));
        journal.record(&[def.clone()]);
        journal.record(&[MarketEvent::DefinitionDelete {
            instrument_id: 1002,
            ts_event: 100,
        }]);
        journal.record(&[def]);
        let print = live_tick(1, 200, 6100., 22000.)
            .into_iter()
            .find(|event| matches!(event, MarketEvent::Trade(t) if t.instrument_id == 1002))
            .unwrap();
        journal.record(std::slice::from_ref(&print));
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        journal.replay(&mut engine, 150).unwrap();
        let snap = engine.snapshot("NQ", 1).unwrap();
        assert_eq!(snap.candles[0].trade_count, 1);
    }

    fn trade(instrument_id: u32, ts: u64) -> MarketEvent {
        MarketEvent::Trade(flow_core::types::Trade {
            ts_event: ts,
            ts_recv: ts,
            instrument_id,
            price: 1,
            size: 1,
            side: flow_core::types::Side::Buy,
            flags: 0,
            sequence: 0,
            bid_px: None,
            ask_px: None,
            bid_sz: None,
            ask_sz: None,
        })
    }

    #[test]
    fn replay_stays_per_instrument_and_ignores_open_interest() {
        let mut marks = LiveWatermark::default();
        marks.observe(&trade(1, 100));
        marks.observe(&trade(2, 40));
        marks.observe(&MarketEvent::OpenInterest(flow_core::types::OpenInterest {
            ts_event: 1,
            instrument_id: 9,
            quantity: 10,
        }));
        assert_eq!(marks.replay_start(), Some(40));
        marks.begin_replay();
        marks.observe(&trade(1, 101));
        assert!(marks.should_skip(&trade(2, 40)));
        marks.observe(&trade(2, 41));
        assert!(!marks.should_skip(&trade(2, 41)));
    }

    #[test]
    fn inclusive_replay_keeps_illiquid_marks() {
        let mut marks = LiveWatermark::default();
        let earlier = trade(1, 100);
        marks.observe(&earlier);
        marks.observe(&trade(2, 100 + 7 * 3600 * 1_000_000_000));
        assert_eq!(marks.replay_start(), Some(100));
        marks.begin_replay();
        assert!(marks.should_skip(&earlier));
        assert!(!marks.should_skip(&earlier));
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
}
