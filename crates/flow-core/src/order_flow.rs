//! Bounded time-and-sales tape and top-of-book snapshot for DOM views.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::book::RestingBook;
use crate::price_to_f64;
use crate::types::Side;

pub const FUTURES_TAPE_CAPACITY: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TapeSide {
    Buy,
    Sell,
    #[serde(rename = "none")]
    None,
}

impl From<Side> for TapeSide {
    fn from(side: Side) -> Self {
        match side {
            Side::Buy => TapeSide::Buy,
            Side::Sell => TapeSide::Sell,
            Side::None => TapeSide::None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TapePrint {
    pub ts: u64,
    pub price: f64,
    pub size: u32,
    pub side: TapeSide,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderFlowView {
    pub root: String,
    pub symbol: String,
    pub tick_size: f64,
    pub last_price: Option<f64>,
    pub last_ts: u64,
    /// `[price, size]` best (highest) bid first.
    pub bids: Vec<[f64; 2]>,
    /// `[price, size]` best (lowest) ask first.
    pub asks: Vec<[f64; 2]>,
    /// Newest trade first.
    pub trades: Vec<TapePrint>,
    /// True when the book has only top-of-book depth.
    pub l1_only: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FuturesTape {
    entries: VecDeque<TapePrint>,
}

impl FuturesTape {
    pub fn record(&mut self, ts: u64, price: i64, size: u32, side: Side) {
        if self.entries.len() >= FUTURES_TAPE_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back(TapePrint {
            ts,
            price: price_to_f64(price),
            size,
            side: side.into(),
        });
    }

    pub fn newest_first(&self, limit: usize) -> Vec<TapePrint> {
        let take = limit.min(self.entries.len());
        self.entries.iter().rev().take(take).cloned().collect()
    }
}

pub fn book_depth(book: &RestingBook, depth: usize) -> (Vec<[f64; 2]>, Vec<[f64; 2]>) {
    let bids = book
        .bids
        .iter()
        .rev()
        .take(depth)
        .map(|(px, sz)| [price_to_f64(*px), *sz as f64])
        .collect();
    let asks = book
        .asks
        .iter()
        .take(depth)
        .map(|(px, sz)| [price_to_f64(*px), *sz as f64])
        .collect();
    (bids, asks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::f64_to_price;

    #[test]
    fn tape_keeps_newest_bounded() {
        let mut tape = FuturesTape::default();
        for i in 0..(FUTURES_TAPE_CAPACITY + 10) {
            tape.record(i as u64, f64_to_price(100.0 + i as f64), 1, Side::Buy);
        }
        assert_eq!(tape.entries.len(), FUTURES_TAPE_CAPACITY);
        let tail = tape.newest_first(3);
        assert_eq!(tail.len(), 3);
        assert_eq!(tail[0].ts, (FUTURES_TAPE_CAPACITY + 9) as u64);
    }

    #[test]
    fn book_depth_orders_sides() {
        let mut book = RestingBook::default();
        book.bids.insert(f64_to_price(100.0), 5);
        book.bids.insert(f64_to_price(100.25), 7);
        book.asks.insert(f64_to_price(100.5), 4);
        book.asks.insert(f64_to_price(100.75), 2);
        let (bids, asks) = book_depth(&book, 10);
        assert_eq!(bids[0][0], 100.25);
        assert_eq!(asks[0][0], 100.5);
    }

    #[test]
    fn tape_side_serializes_lowercase() {
        let p = TapePrint {
            ts: 1,
            price: 100.0,
            size: 2,
            side: TapeSide::Buy,
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["side"], "buy");
    }
}
