//! Flowline analytics engine: candles, profiles, order flow, and options risk.

pub mod absorption;
pub mod big_trades;
pub mod book;
pub mod candles;
pub mod engine;
pub mod footprint;
pub mod gex;
pub mod greeks;
pub mod options_flow;
pub mod order_flow;
pub mod profile;
pub mod roots;
pub mod sample;
pub mod session;
pub mod sweeps;
pub mod tpo;
pub mod types;
pub mod volume_profile;

pub use engine::{AnalyticsEngine, EngineConfig, LiveHead, LiveHeadParts, Snapshot};
pub use order_flow::{OrderFlowLevel, OrderFlowPrint, OrderFlowView};
pub use footprint::FOOTPRINT_SCHEMA_VERSION;
pub use types::*;

/// DBN fixed-price scale: one integer unit equals 1e-9.
pub const PRICE_SCALE: i64 = 1_000_000_000;
/// Sentinel used by DBN for an unset price.
pub const UNDEF_PRICE: i64 = i64::MAX;
/// `F_LAST`: last record of a venue event for one instrument.
pub const F_LAST: u8 = 1 << 7;

pub fn price_to_f64(raw: i64) -> f64 {
    raw as f64 / PRICE_SCALE as f64
}

pub fn f64_to_price(px: f64) -> i64 {
    (px * PRICE_SCALE as f64).round() as i64
}

pub fn flags_is_last(flags: u8) -> bool {
    flags & F_LAST != 0
}
