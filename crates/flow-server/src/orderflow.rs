//! Read-only order-flow JSON for `/api/orderflow` until `flow_core::AnalyticsEngine::order_flow`
//! lands from the core branch. Shape matches the agreed wire format.
use flow_core::engine::AnalyticsEngine;
use flow_core::types::Side;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct OrderFlowView {
    pub root: String,
    pub symbol: String,
    pub tick_size: f64,
    pub bids: Vec<[f64; 2]>,
    pub asks: Vec<[f64; 2]>,
    pub trades: Vec<TradeRow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TradeRow {
    pub ts: u64,
    pub price: f64,
    pub size: u32,
    pub side: Side,
}

pub fn order_flow_view(
    engine: &AnalyticsEngine,
    root: &str,
    _depth: usize,
    trades: usize,
) -> Option<OrderFlowView> {
    let snap = engine.snapshot(root, 2)?;
    let tick_size = snap
        .symbols
        .iter()
        .find(|s| s.root == snap.root)
        .map(|s| s.tick_size)
        .unwrap_or(0.25);
    let trade_rows = snap
        .big_trades
        .iter()
        .rev()
        .take(trades.min(200))
        .map(|t| TradeRow {
            ts: t.ts_event,
            price: t.price,
            size: t.size,
            side: t.side,
        })
        .collect::<Vec<_>>();
    Some(OrderFlowView {
        root: snap.root,
        symbol: snap.symbol,
        tick_size,
        bids: Vec::new(),
        asks: Vec::new(),
        trades: trade_rows,
    })
}
