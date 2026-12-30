use serde::{Deserialize, Serialize};

use crate::{f64_to_price, price_to_f64};

/// Aggressor or book side. Matches Databento `side` semantics on trades.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// `'B'`: bid / buy aggressor.
    Buy,
    /// `'A'`: ask / sell aggressor.
    Sell,
    /// `'N'`: no side specified.
    None,
}

impl Side {
    pub fn from_databento(c: char) -> Self {
        match c {
            'B' | 'b' => Side::Buy,
            'A' | 'a' => Side::Sell,
            _ => Side::None,
        }
    }

    pub fn as_databento(self) -> char {
        match self {
            Side::Buy => 'B',
            Side::Sell => 'A',
            Side::None => 'N',
        }
    }

    pub fn opposite(self) -> Self {
        match self {
            Side::Buy => Side::Sell,
            Side::Sell => Side::Buy,
            Side::None => Side::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Add,
    Cancel,
    Modify,
    Clear,
    Trade,
    Fill,
    None,
}

impl Action {
    pub fn from_databento(c: char) -> Self {
        match c {
            'A' | 'a' => Action::Add,
            'C' | 'c' => Action::Cancel,
            'M' | 'm' => Action::Modify,
            'R' | 'r' => Action::Clear,
            'T' | 't' => Action::Trade,
            'F' | 'f' => Action::Fill,
            _ => Action::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstrumentKind {
    Future,
    Call,
    Put,
    Other,
}

impl InstrumentKind {
    pub fn from_class(c: char) -> Self {
        match c {
            'F' | 'f' => InstrumentKind::Future,
            'C' | 'c' => InstrumentKind::Call,
            'P' | 'p' => InstrumentKind::Put,
            _ => InstrumentKind::Other,
        }
    }

    pub fn is_option(self) -> bool {
        matches!(self, InstrumentKind::Call | InstrumentKind::Put)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PricingModel {
    Black76,
    BlackScholes,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instrument {
    #[serde(default)]
    pub ts_event: u64,
    pub instrument_id: u32,
    pub symbol: String,
    pub root: String,
    pub kind: InstrumentKind,
    pub tick_size: f64,
    pub multiplier: f64,
    pub strike: Option<f64>,
    pub expiration_ns: Option<u64>,
    pub underlying: Option<String>,
    pub underlying_id: Option<u32>,
}

impl Instrument {
    pub fn future(
        instrument_id: u32,
        symbol: &str,
        root: &str,
        tick: f64,
        multiplier: f64,
    ) -> Self {
        Self {
            ts_event: 0,
            instrument_id,
            symbol: symbol.to_string(),
            root: root.to_string(),
            kind: InstrumentKind::Future,
            tick_size: tick,
            multiplier,
            strike: None,
            expiration_ns: None,
            underlying: None,
            underlying_id: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Quote {
    pub bid_px: i64,
    pub ask_px: i64,
    pub bid_sz: u32,
    pub ask_sz: u32,
}

impl Quote {
    pub fn mid_raw(&self) -> Option<i64> {
        if self.bid_px == crate::UNDEF_PRICE || self.ask_px == crate::UNDEF_PRICE {
            return None;
        }
        Some(self.bid_px.midpoint(self.ask_px))
    }

    pub fn mid(&self) -> Option<f64> {
        self.mid_raw().map(price_to_f64)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Trade {
    pub ts_event: u64,
    pub ts_recv: u64,
    pub instrument_id: u32,
    pub price: i64,
    pub size: u32,
    pub side: Side,
    pub flags: u8,
    pub sequence: u32,
    pub bid_px: Option<i64>,
    pub ask_px: Option<i64>,
    pub bid_sz: Option<u32>,
    pub ask_sz: Option<u32>,
}

impl Trade {
    pub fn valid_for(&self, tick: f64) -> bool {
        self.size > 0
            && self.size != u32::MAX
            && self.price != crate::UNDEF_PRICE
            && self.ts_event != u64::MAX
            && tick.is_finite()
            && tick > 0.0
            && i32::try_from(tick_index(self.price, tick)).is_ok()
    }

    pub fn price_f64(&self) -> f64 {
        price_to_f64(self.price)
    }

    pub fn is_last(&self) -> bool {
        crate::flags_is_last(self.flags)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookLevel {
    pub price: i64,
    pub size: u32,
    pub count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookUpdate {
    pub ts_event: u64,
    pub ts_recv: u64,
    pub instrument_id: u32,
    pub action: Action,
    pub side: Side,
    pub price: i64,
    pub size: u32,
    pub flags: u8,
    pub order_id: Option<u64>,
    pub bids: Vec<BookLevel>,
    pub asks: Vec<BookLevel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenInterest {
    pub ts_event: u64,
    pub instrument_id: u32,
    pub quantity: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MarketEvent {
    Definition(Instrument),
    Trade(Trade),
    Book(BookUpdate),
    Quote {
        ts_event: u64,
        instrument_id: u32,
        quote: Quote,
    },
    OpenInterest(OpenInterest),
    DefinitionDelete {
        instrument_id: u32,
        ts_event: u64,
    },
}

impl MarketEvent {
    pub fn ts_event(&self) -> u64 {
        match self {
            MarketEvent::Definition(d) => d.ts_event,
            MarketEvent::Trade(t) => t.ts_event,
            MarketEvent::Book(b) => b.ts_event,
            MarketEvent::Quote { ts_event, .. } => *ts_event,
            MarketEvent::OpenInterest(o) => o.ts_event,
            MarketEvent::DefinitionDelete { ts_event, .. } => *ts_event,
        }
    }
}

pub fn tick_index(price: i64, tick_size: f64) -> i64 {
    let tick_raw = f64_to_price(tick_size).max(1);
    price / tick_raw
}

pub fn tick_price(index: i64, tick_size: f64) -> f64 {
    index as f64 * tick_size
}

pub fn align_price(price: i64, tick_size: f64) -> i64 {
    let tick_raw = f64_to_price(tick_size).max(1);
    (price / tick_raw) * tick_raw
}
