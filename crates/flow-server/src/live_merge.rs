//! Live-first history merge helpers.
//!
//! Historical backfill builds a temporary engine. Live ticks that arrive while
//! that load is running are buffered and replayed after history so the chart
//! never jumps backward and never drops prints.

use std::collections::HashSet;

use flow_core::engine::AnalyticsEngine;
use flow_core::types::MarketEvent;

/// Dedup key for a market event. Prefer `(instrument_id, sequence)` when the
/// venue sequence is present; otherwise fall back to `(ts_event, price, size)`.
pub fn event_dedup_key(event: &MarketEvent) -> (u32, u64, i64, u32, u32) {
    match event {
        MarketEvent::Trade(trade) => {
            if trade.sequence != 0 {
                (trade.instrument_id, 0, 0, 0, trade.sequence)
            } else {
                (
                    trade.instrument_id,
                    trade.ts_event,
                    trade.price,
                    trade.size,
                    0,
                )
            }
        }
        MarketEvent::Book(book) => (
            book.instrument_id,
            book.ts_event,
            book.price,
            book.size,
            book.flags as u32,
        ),
        MarketEvent::Quote {
            ts_event,
            instrument_id,
            quote,
        } => (*instrument_id, *ts_event, quote.bid_px, quote.bid_sz, quote.ask_sz),
        MarketEvent::OpenInterest(oi) => (oi.instrument_id, oi.ts_event, oi.quantity, 0, 0),
        MarketEvent::Definition(def) => (def.instrument_id, 0, 0, 0, 1),
    }
}

/// Drop duplicate trade prints that arrive from both TBBO and a depth schema.
#[derive(Debug, Default)]
pub struct TradeDeduper {
    seen: HashSet<(u32, u64, i64, u32, u32)>,
}

impl TradeDeduper {
    pub fn accept(&mut self, event: &MarketEvent) -> bool {
        match event {
            MarketEvent::Trade(_) => self.seen.insert(event_dedup_key(event)),
            _ => true,
        }
    }

}

/// Replay buffered live events with `ts > history_end` into `engine`.
/// Definitions always apply. Events are sorted by timestamp and deduped.
pub fn merge_live_buffer(
    engine: &mut AnalyticsEngine,
    buffered: Vec<MarketEvent>,
    history_end_ns: u64,
) -> usize {
    let mut events = buffered;
    events.sort_by_key(|event| match event {
        MarketEvent::Definition(_) => 0,
        other => other.ts_event().saturating_add(1),
    });
    let mut seen = HashSet::new();
    let mut applied = 0usize;
    for event in events {
        match &event {
            MarketEvent::Definition(_) => {}
            other if other.ts_event() <= history_end_ns => continue,
            _ => {}
        }
        if !seen.insert(event_dedup_key(&event)) {
            continue;
        }
        engine.on_event(&event);
        applied += 1;
    }
    applied
}

#[cfg(test)]
mod tests {
    use super::*;
    use flow_core::engine::EngineConfig;
    use flow_core::types::{Instrument, Side, Trade};
    use flow_core::{f64_to_price, F_LAST};

    fn trade(id: u32, ts: u64, seq: u32, px: f64, size: u32) -> MarketEvent {
        MarketEvent::Trade(Trade {
            ts_event: ts,
            ts_recv: ts,
            instrument_id: id,
            price: f64_to_price(px),
            size,
            side: Side::Buy,
            flags: F_LAST,
            sequence: seq,
            bid_px: None,
            ask_px: None,
            bid_sz: None,
            ask_sz: None,
        })
    }

    #[test]
    fn buffered_live_ticks_after_history_end_are_preserved_in_order() {
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        engine.on_event(&MarketEvent::Definition(Instrument::future(
            1002, "NQZ6", "NQ", 0.25, 20.0,
        )));
        engine.on_event(&trade(1002, 1_000, 1, 22_140.0, 2));
        let history_end = 1_000;
        let buffered = vec![
            trade(1002, 1_300, 4, 22_141.0, 3),
            trade(1002, 900, 2, 22_139.0, 9),
            trade(1002, 1_200, 3, 22_140.5, 1),
            trade(1002, 1_200, 3, 22_140.5, 1),
        ];
        let applied = merge_live_buffer(&mut engine, buffered, history_end);
        assert_eq!(applied, 2);
        let snap = engine.snapshot("NQ", 20).unwrap();
        assert_eq!(snap.last_ts, 1_300);
        assert!((snap.last_price.unwrap() - 22_141.0).abs() < 1e-9);
        let volume: u64 = snap.candles.iter().map(|c| c.volume).sum();
        assert_eq!(volume, 2 + 1 + 3);
    }

    #[test]
    fn duplicate_sequence_is_dropped_once() {
        let a = trade(1, 10, 7, 100.0, 2);
        let b = trade(1, 11, 7, 100.25, 2);
        assert_eq!(event_dedup_key(&a), event_dedup_key(&b));
    }
}
