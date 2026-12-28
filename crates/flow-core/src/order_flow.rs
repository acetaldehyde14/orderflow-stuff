use serde::{Deserialize, Serialize};

use crate::price_to_f64;
use crate::types::Side;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderFlowLevel {
    pub price: f64,
    pub size: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderFlowPrint {
    pub ts_event: u64,
    pub price: f64,
    pub size: u32,
    pub side: Side,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderFlowView {
    pub root: String,
    pub symbol: String,
    pub last_price: Option<f64>,
    pub last_ts: u64,
    pub bids: Vec<OrderFlowLevel>,
    pub asks: Vec<OrderFlowLevel>,
    pub trades: Vec<OrderFlowPrint>,
}

pub(crate) fn book_levels(
    bids: &std::collections::BTreeMap<i64, u32>,
    asks: &std::collections::BTreeMap<i64, u32>,
    depth: usize,
) -> (Vec<OrderFlowLevel>, Vec<OrderFlowLevel>) {
    let bids = bids
        .iter()
        .rev()
        .take(depth)
        .map(|(p, s)| OrderFlowLevel {
            price: price_to_f64(*p),
            size: *s,
        })
        .collect();
    let asks = asks
        .iter()
        .take(depth)
        .map(|(p, s)| OrderFlowLevel {
            price: price_to_f64(*p),
            size: *s,
        })
        .collect();
    (bids, asks)
}