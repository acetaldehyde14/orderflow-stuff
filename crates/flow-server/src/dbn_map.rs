use std::ffi::c_char;

use databento::dbn::{
    InstrumentDefMsg, MboMsg, Mbp10Msg, Mbp1Msg, RecordRef, Schema, StatMsg, UNDEF_PRICE,
};
use flow_core::price_to_f64;
use flow_core::types::{
    Action, BookLevel, BookUpdate, Instrument, InstrumentKind, MarketEvent, OpenInterest, Quote,
    Side, Trade,
};

const STAT_OPEN_INTEREST: u16 = 9;

/// Trades come from TBBO (and the dedicated trades schema). Depth schemas
/// contribute book/quote updates only so the same print is not counted twice.
#[allow(dead_code)]
pub fn map_record(rec: RecordRef<'_>) -> Option<MarketEvent> {
    map_record_with_schema(rec, None)
}

pub fn map_record_with_schema(rec: RecordRef<'_>, schema: Option<Schema>) -> Option<MarketEvent> {
    let event = map_raw(rec, schema)?;
    match &event {
        MarketEvent::Trade(t) if t.price == UNDEF_PRICE || t.size == 0 || t.size == u32::MAX => {
            None
        }
        MarketEvent::Definition(_) => Some(event),
        _ if event.ts_event() == u64::MAX => None,
        _ => Some(event),
    }
}

fn map_raw(rec: RecordRef<'_>, schema: Option<Schema>) -> Option<MarketEvent> {
    if let Some(msg) = rec.get::<TradeMsgAlias>() {
        return Some(MarketEvent::Trade(trade_from_trade(msg)));
    }
    if let Some(msg) = rec.get::<Mbp1Msg>() {
        return map_mbp1(msg, mbp1_emits_trade(schema, msg.hd.rtype));
    }
    if let Some(msg) = rec.get::<Mbp10Msg>() {
        return map_mbp10(msg);
    }
    if let Some(msg) = rec.get::<MboMsg>() {
        return Some(map_mbo(msg));
    }
    if let Some(msg) = rec.get::<InstrumentDefMsg>() {
        if action_char(msg.security_update_action) == 'D' {
            return Some(MarketEvent::DefinitionDelete {
                ts_event: msg.hd.ts_event,
                instrument_id: msg.hd.instrument_id,
            });
        }
        return Some(MarketEvent::Definition(map_definition(msg)));
    }
    if let Some(msg) = rec.get::<StatMsg>() {
        return map_stat(msg);
    }
    None
}

type TradeMsgAlias = databento::dbn::TradeMsg;

fn trade_from_trade(msg: &TradeMsgAlias) -> Trade {
    Trade {
        ts_event: msg.hd.ts_event,
        ts_recv: msg.ts_recv,
        instrument_id: msg.hd.instrument_id,
        price: msg.price,
        size: msg.size,
        side: map_side(msg.side),
        flags: msg.flags.raw(),
        sequence: msg.sequence,
        bid_px: None,
        ask_px: None,
        bid_sz: None,
        ask_sz: None,
    }
}

/// TBBO records historically shared rtype 1 with MBP-1. Prefer the request
/// schema; fall back to rtype 197 (`Tbbo`) when the schema is unknown.
pub fn mbp1_emits_trade(schema: Option<Schema>, rtype: u8) -> bool {
    match schema {
        Some(Schema::Tbbo) => true,
        Some(Schema::Mbp1) => false,
        Some(_) => false,
        None => rtype == 197 || rtype == 1, // DBN TBBO historically used rtype 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_multiplier_uses_product_defaults() {
        let mut msg = InstrumentDefMsg::default();
        msg.instrument_class = b'C' as c_char;
        for (root, expected) in [(b"ES", 50.), (b"NQ", 20.), (b"ZZ", 1.)] {
            msg.asset[0] = root[0] as c_char;
            msg.asset[1] = root[1] as c_char;
            msg.contract_multiplier = i32::MAX;
            assert_eq!(map_definition(&msg).multiplier, expected);
            msg.contract_multiplier = 3;
            assert_eq!(map_definition(&msg).multiplier, 3.);
        }
    }

    #[test]
    fn tbbo_emits_trades_and_depth_schemas_do_not() {
        assert!(mbp1_emits_trade(Some(Schema::Tbbo), 1));
        assert!(!mbp1_emits_trade(Some(Schema::Mbp1), 1));
        assert!(!mbp1_emits_trade(Some(Schema::Mbp10), 10));
        assert!(mbp1_emits_trade(None, 197));
        assert!(mbp1_emits_trade(None, 1));
    }
}

fn map_mbp1(msg: &Mbp1Msg, emit_trade: bool) -> Option<MarketEvent> {
    let is_trade = emit_trade && action_char(msg.action) == 'T';
    if !is_trade && book_flags_unusable(msg.flags) {
        return None;
    }
    let level = &msg.levels[0];
    let quote = Quote {
        bid_px: level.bid_px,
        ask_px: level.ask_px,
        bid_sz: level.bid_sz,
        ask_sz: level.ask_sz,
    };
    if emit_trade && action_char(msg.action) == 'T' {
        Some(MarketEvent::Trade(Trade {
            ts_event: msg.hd.ts_event,
            ts_recv: msg.ts_recv,
            instrument_id: msg.hd.instrument_id,
            price: msg.price,
            size: msg.size,
            side: map_side(msg.side),
            flags: msg.flags.raw(),
            sequence: msg.sequence,
            bid_px: Some(level.bid_px),
            ask_px: Some(level.ask_px),
            bid_sz: Some(level.bid_sz),
            ask_sz: Some(level.ask_sz),
        }))
    } else {
        Some(MarketEvent::Quote {
            ts_event: msg.hd.ts_event,
            instrument_id: msg.hd.instrument_id,
            quote,
        })
    }
}

fn book_flags_unusable(flags: databento::dbn::FlagSet) -> bool {
    flags.is_maybe_bad_book() || flags.is_bad_ts_recv()
}

fn map_mbp10(msg: &Mbp10Msg) -> Option<MarketEvent> {
    if action_char(msg.action) == 'T' || book_flags_unusable(msg.flags) {
        return None;
    }
    Some(MarketEvent::Book(BookUpdate {
        ts_event: msg.hd.ts_event,
        ts_recv: msg.ts_recv,
        instrument_id: msg.hd.instrument_id,
        action: Action::from_databento(action_char(msg.action)),
        side: map_side(msg.side),
        price: msg.price,
        size: msg.size,
        flags: msg.flags.raw(),
        order_id: None,
        bids: msg
            .levels
            .iter()
            .filter(|l| l.bid_px != UNDEF_PRICE)
            .map(|l| BookLevel {
                price: l.bid_px,
                size: l.bid_sz,
                count: l.bid_ct,
            })
            .collect(),
        asks: msg
            .levels
            .iter()
            .filter(|l| l.ask_px != UNDEF_PRICE)
            .map(|l| BookLevel {
                price: l.ask_px,
                size: l.ask_sz,
                count: l.ask_ct,
            })
            .collect(),
    }))
}

fn map_mbo(msg: &MboMsg) -> MarketEvent {
    if action_char(msg.action) == 'T' {
        return MarketEvent::Trade(Trade {
            ts_event: msg.hd.ts_event,
            ts_recv: msg.ts_recv,
            instrument_id: msg.hd.instrument_id,
            price: msg.price,
            size: msg.size,
            side: map_side(msg.side),
            flags: msg.flags.raw(),
            sequence: msg.sequence,
            bid_px: None,
            ask_px: None,
            bid_sz: None,
            ask_sz: None,
        });
    }
    MarketEvent::Book(BookUpdate {
        ts_event: msg.hd.ts_event,
        ts_recv: msg.ts_recv,
        instrument_id: msg.hd.instrument_id,
        action: Action::from_databento(action_char(msg.action)),
        side: map_side(msg.side),
        price: msg.price,
        size: msg.size,
        flags: msg.flags.raw(),
        order_id: Some(msg.order_id),
        bids: Vec::new(),
        asks: Vec::new(),
    })
}

fn map_definition(msg: &InstrumentDefMsg) -> Instrument {
    let symbol = cstr(&msg.raw_symbol);
    let asset = cstr(&msg.asset);
    let underlying = cstr(&msg.underlying);
    let kind = InstrumentKind::from_class(action_char(msg.instrument_class));
    let tick = if msg.min_price_increment == UNDEF_PRICE || msg.min_price_increment <= 0 {
        0.25
    } else {
        price_to_f64(msg.min_price_increment)
    };
    let multiplier = if msg.contract_multiplier > 0 && msg.contract_multiplier != i32::MAX {
        msg.contract_multiplier as f64
    } else if kind.is_option() {
        match flow_core::roots::parent_future_root(&asset)
            .or_else(|| flow_core::roots::parent_future_root(&underlying))
            .or_else(|| flow_core::roots::parent_future_root(&symbol))
        {
            Some("NQ") => 20.,
            Some("ES") => 50.,
            _ => 1.,
        }
    } else {
        1.0
    };
    let raw_root = if !asset.is_empty() {
        asset
    } else {
        symbol.chars().take(2).collect()
    };
    let root = flow_core::roots::parent_future_root(&raw_root)
        .or_else(|| flow_core::roots::parent_future_root(&underlying))
        .or_else(|| flow_core::roots::parent_future_root(&symbol))
        .map(str::to_string)
        .unwrap_or(raw_root);
    Instrument {
        ts_event: if msg.hd.ts_event == u64::MAX { 0 } else { msg.hd.ts_event },
        instrument_id: msg.hd.instrument_id,
        symbol,
        root,
        kind,
        tick_size: tick,
        multiplier,
        strike: if msg.strike_price <= 0 || msg.strike_price == UNDEF_PRICE {
            None
        } else {
            Some(price_to_f64(msg.strike_price))
        },
        expiration_ns: if msg.expiration == u64::MAX {
            None
        } else {
            Some(msg.expiration)
        },
        underlying: if underlying.is_empty() {
            None
        } else {
            Some(underlying)
        },
        underlying_id: if msg.underlying_id == 0 {
            None
        } else {
            Some(msg.underlying_id)
        },
    }
}

fn map_stat(msg: &StatMsg) -> Option<MarketEvent> {
    if msg.stat_type != STAT_OPEN_INTEREST {
        return None;
    }
    if msg.update_action == 2 || msg.quantity == i64::MAX {
        return None;
    }
    Some(MarketEvent::OpenInterest(OpenInterest {
        ts_event: msg.hd.ts_event,
        instrument_id: msg.hd.instrument_id,
        quantity: msg.quantity,
    }))
}

fn map_side(side: c_char) -> Side {
    Side::from_databento(action_char(side))
}

fn action_char(value: c_char) -> char {
    value as u8 as char
}

fn cstr(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .copied()
        .map(|c| c as u8)
        .take_while(|b| *b != 0)
        .collect();
    String::from_utf8_lossy(&bytes).trim().to_string()
}
