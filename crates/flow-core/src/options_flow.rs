use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::price_to_f64;
use crate::types::{Instrument, InstrumentKind, Quote, Side, Trade};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct OptionsFlowConfig {
    pub block_size: u32,
    pub sweep_window_ns: u64,
    pub sweep_min_size: u32,
}

impl Default for OptionsFlowConfig {
    fn default() -> Self {
        Self {
            block_size: 50,
            sweep_window_ns: 50_000_000,
            sweep_min_size: 20,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggressorClass {
    AtOrAboveAsk,
    AtOrBelowBid,
    Mid,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptionsPrint {
    pub ts_event: u64,
    pub instrument_id: u32,
    pub symbol: Arc<str>,
    pub underlying: Arc<str>,
    /// Parent future root (`ES` / `NQ`) after CME weekly/EOM mapping.
    #[serde(default)]
    pub parent_root: Arc<str>,
    pub kind: InstrumentKind,
    pub strike: f64,
    pub expiration_ns: u64,
    pub price: f64,
    pub size: u32,
    pub bid: Option<f64>,
    pub ask: Option<f64>,
    pub aggressor: Side,
    pub classification: AggressorClass,
    pub premium: f64,
    pub block: bool,
    pub sweep: bool,
    /// Underlying futures last price at the option print, used to plot the trade on the 15s chart.
    #[serde(default)]
    pub underlying_price: Option<f64>,
    /// True for blocks, sweeps, or prints with elevated premium — the chart overlay set.
    #[serde(default)]
    pub notable: bool,
}

#[derive(Debug, Clone)]
struct LastPrint {
    ts: u64,
    side: Side,
    size: u32,
}

#[derive(Debug, Clone)]
pub struct OptionsFlowEngine {
    cfg: OptionsFlowConfig,
    last_trade_px: HashMap<u32, i64>,
    last_print: HashMap<u32, LastPrint>,
    intern: HashMap<String, Arc<str>>,
    pub tape: Vec<OptionsPrint>,
    max_tape: usize,
}

impl OptionsFlowEngine {
    pub fn new(cfg: OptionsFlowConfig, max_tape: usize) -> Self {
        Self {
            cfg,
            last_trade_px: HashMap::new(),
            last_print: HashMap::new(),
            intern: HashMap::new(),
            tape: Vec::new(),
            max_tape,
        }
    }

    pub fn on_trade(
        &mut self,
        trade: &Trade,
        def: &Instrument,
        quote: Option<&Quote>,
        underlying_price: Option<f64>,
    ) -> Option<OptionsPrint> {
        if !def.kind.is_option() {
            return None;
        }
        let (aggressor, class) = classify(trade, quote, self.last_trade_px.get(&trade.instrument_id).copied());
        self.last_trade_px.insert(trade.instrument_id, trade.price);

        let mut sweep = false;
        if let Some(prev) = self.last_print.get(&trade.instrument_id) {
            if aggressor != Side::None
                && prev.side == aggressor
                && trade.ts_event.saturating_sub(prev.ts) <= self.cfg.sweep_window_ns
                && prev.size + trade.size >= self.cfg.sweep_min_size
            {
                sweep = true;
            }
        }
        if matches!(class, AggressorClass::AtOrAboveAsk | AggressorClass::AtOrBelowBid)
            && trade.size >= self.cfg.sweep_min_size
        {
            // A large print that takes the displayed quote is treated as a sweep-style lift/hit.
            if let Some(q) = quote {
                let take_ask = aggressor == Side::Buy && trade.size >= q.ask_sz.max(1);
                let take_bid = aggressor == Side::Sell && trade.size >= q.bid_sz.max(1);
                sweep = sweep || take_ask || take_bid;
            }
        }
        self.last_print.insert(
            trade.instrument_id,
            LastPrint {
                ts: trade.ts_event,
                side: aggressor,
                size: trade.size,
            },
        );

        let px = price_to_f64(trade.price);
        let underlying = def
            .underlying
            .clone()
            .unwrap_or_else(|| def.root.clone());
        let parent_root = crate::roots::parent_future_root(
            def.underlying.as_deref().unwrap_or(""),
        )
        .or_else(|| crate::roots::parent_future_root(&def.root))
        .or_else(|| crate::roots::parent_future_root(&def.symbol))
        .unwrap_or(def.root.as_str())
        .to_string();
        let print = OptionsPrint {
            ts_event: trade.ts_event,
            instrument_id: trade.instrument_id,
            symbol: self.intern(&def.symbol),
            underlying: self.intern(&underlying),
            parent_root: self.intern(&parent_root),
            kind: def.kind,
            strike: def.strike.unwrap_or(0.0),
            expiration_ns: def.expiration_ns.unwrap_or(0),
            price: px,
            size: trade.size,
            bid: quote.and_then(|q| {
                if q.bid_px == crate::UNDEF_PRICE {
                    None
                } else {
                    Some(price_to_f64(q.bid_px))
                }
            }),
            ask: quote.and_then(|q| {
                if q.ask_px == crate::UNDEF_PRICE {
                    None
                } else {
                    Some(price_to_f64(q.ask_px))
                }
            }),
            aggressor,
            classification: class,
            premium: px * trade.size as f64 * def.multiplier,
            block: trade.size >= self.cfg.block_size,
            sweep,
            underlying_price,
            notable: trade.size >= self.cfg.block_size
                || sweep
                || px * trade.size as f64 * def.multiplier >= 25_000.0,
        };
        self.tape.push(print.clone());
        if self.tape.len() > self.max_tape {
            let drop = self.tape.len() - self.max_tape;
            self.tape.drain(0..drop);
        }
        Some(print)
    }

    fn intern(&mut self, value: &str) -> Arc<str> {
        if let Some(existing) = self.intern.get(value) {
            return existing.clone();
        }
        let shared: Arc<str> = Arc::from(value);
        self.intern.insert(value.to_string(), shared.clone());
        shared
    }
}

pub fn classify(
    trade: &Trade,
    quote: Option<&Quote>,
    prev_px: Option<i64>,
) -> (Side, AggressorClass) {
    if trade.side != Side::None {
        let class = quote
            .map(|q| quote_class(trade.price, q))
            .unwrap_or(AggressorClass::Unknown);
        return (trade.side, class);
    }
    if let Some(q) = quote {
        let class = quote_class(trade.price, q);
        let side = match class {
            AggressorClass::AtOrAboveAsk => Side::Buy,
            AggressorClass::AtOrBelowBid => Side::Sell,
            AggressorClass::Mid => tick_test(trade.price, prev_px),
            AggressorClass::Unknown => tick_test(trade.price, prev_px),
        };
        return (side, class);
    }
    (tick_test(trade.price, prev_px), AggressorClass::Unknown)
}

fn quote_class(price: i64, quote: &Quote) -> AggressorClass {
    if quote.bid_px == crate::UNDEF_PRICE || quote.ask_px == crate::UNDEF_PRICE {
        return AggressorClass::Unknown;
    }
    if price >= quote.ask_px {
        AggressorClass::AtOrAboveAsk
    } else if price <= quote.bid_px {
        AggressorClass::AtOrBelowBid
    } else {
        let mid = (quote.bid_px + quote.ask_px) / 2;
        if price == mid {
            AggressorClass::Mid
        } else if price > mid {
            AggressorClass::AtOrAboveAsk
        } else {
            AggressorClass::AtOrBelowBid
        }
    }
}

fn tick_test(price: i64, prev: Option<i64>) -> Side {
    match prev {
        Some(p) if price > p => Side::Buy,
        Some(p) if price < p => Side::Sell,
        _ => Side::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::f64_to_price;
    use crate::types::Instrument;
    use crate::F_LAST;

    fn def() -> Instrument {
        Instrument {
            instrument_id: 9,
            symbol: "ESZ6 C6100".into(),
            root: "ES".into(),
            kind: InstrumentKind::Call,
            tick_size: 0.05,
            multiplier: 50.0,
            strike: Some(6100.0),
            expiration_ns: Some(1),
            underlying: Some("ESZ6".into()),
            underlying_id: Some(1),
        }
    }

    fn trade(px: f64, size: u32, side: Side) -> Trade {
        Trade {
            ts_event: 100,
            ts_recv: 100,
            instrument_id: 9,
            price: f64_to_price(px),
            size,
            side,
            flags: F_LAST,
            sequence: 1,
            bid_px: Some(f64_to_price(10.00)),
            ask_px: Some(f64_to_price(10.50)),
            bid_sz: Some(12),
            ask_sz: Some(8),
        }
    }

    #[test]
    fn quote_rule_classifies_ask_bid_and_mid() {
        let q = Quote {
            bid_px: f64_to_price(10.00),
            ask_px: f64_to_price(10.50),
            bid_sz: 10,
            ask_sz: 10,
        };
        let (side, class) = classify(&trade(10.50, 1, Side::None), Some(&q), None);
        assert_eq!(side, Side::Buy);
        assert_eq!(class, AggressorClass::AtOrAboveAsk);
        let (side, class) = classify(&trade(10.00, 1, Side::None), Some(&q), None);
        assert_eq!(side, Side::Sell);
        assert_eq!(class, AggressorClass::AtOrBelowBid);
        let (side, class) = classify(&trade(10.25, 1, Side::None), Some(&q), Some(f64_to_price(10.00)));
        assert_eq!(class, AggressorClass::Mid);
        assert_eq!(side, Side::Buy);
    }

    #[test]
    fn premium_block_and_sweep_flags() {
        let mut eng = OptionsFlowEngine::new(OptionsFlowConfig::default(), 20);
        let q = Quote {
            bid_px: f64_to_price(10.00),
            ask_px: f64_to_price(10.50),
            bid_sz: 12,
            ask_sz: 8,
        };
        let print = eng
            .on_trade(&trade(10.50, 60, Side::Buy), &def(), Some(&q), Some(6100.0))
            .unwrap();
        assert!(print.block);
        assert!(print.sweep);
        assert!(print.notable);
        assert_eq!(print.underlying_price, Some(6100.0));
        assert!((print.premium - 10.50 * 60.0 * 50.0).abs() < 1e-6);
        assert_eq!(print.aggressor, Side::Buy);
    }
}
