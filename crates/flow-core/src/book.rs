use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::types::{Action, BookUpdate, Quote, Side};
use crate::UNDEF_PRICE;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RestingBook {
    pub bids: BTreeMap<i64, u32>,
    pub asks: BTreeMap<i64, u32>,
    pub orders: BTreeMap<u64, OrderState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderState {
    pub side: Side,
    pub price: i64,
    pub size: u32,
    pub filled: u32,
    pub displayed_peak: u32,
}

impl RestingBook {
    pub fn apply(&mut self, upd: &BookUpdate) {
        match upd.action {
            Action::Clear => {
                self.bids.clear();
                self.asks.clear();
                self.orders.clear();
            }
            Action::Add | Action::Modify | Action::Cancel => {
                if let Some(order_id) = upd.order_id {
                    self.apply_mbo(order_id, upd);
                }
            }
            Action::Fill => {
                if let Some(order_id) = upd.order_id {
                    if let Some(ord) = self.orders.get_mut(&order_id) {
                        ord.filled = ord.filled.saturating_add(upd.size);
                    }
                }
            }
            Action::Trade | Action::None => {}
        }

        if upd.order_id.is_none() {
            self.orders.clear();
            self.bids.clear();
            self.asks.clear();
            for lvl in &upd.bids {
                if lvl.price != UNDEF_PRICE && lvl.size > 0 {
                    self.bids.insert(lvl.price, lvl.size);
                }
            }
            for lvl in &upd.asks {
                if lvl.price != UNDEF_PRICE && lvl.size > 0 {
                    self.asks.insert(lvl.price, lvl.size);
                }
            }
        }
    }

    fn apply_mbo(&mut self, order_id: u64, upd: &BookUpdate) {
        match upd.action {
            Action::Add => {
                if let Some(prev) = self.orders.remove(&order_id) {
                    self.remove_size(prev.side, prev.price, prev.size);
                }
                self.orders.insert(
                    order_id,
                    OrderState {
                        side: upd.side,
                        price: upd.price,
                        size: upd.size,
                        filled: 0,
                        displayed_peak: upd.size,
                    },
                );
                self.add_size(upd.side, upd.price, upd.size);
            }
            Action::Modify => {
                if let Some(prev) = self.orders.get(&order_id).cloned() {
                    self.remove_size(prev.side, prev.price, prev.size);
                }
                let filled = self.orders.get(&order_id).map(|o| o.filled).unwrap_or(0);
                self.orders.insert(
                    order_id,
                    OrderState {
                        side: upd.side,
                        price: upd.price,
                        size: upd.size,
                        filled,
                        displayed_peak: upd.size,
                    },
                );
                self.add_size(upd.side, upd.price, upd.size);
            }
            Action::Cancel => {
                if let Some(mut prev) = self.orders.remove(&order_id) {
                    let removed = upd.size.min(prev.size);
                    self.remove_size(prev.side, prev.price, removed);
                    prev.size -= removed;
                    if prev.size > 0 {
                        self.orders.insert(order_id, prev);
                    }
                }
            }
            _ => {}
        }
    }

    fn add_size(&mut self, side: Side, price: i64, size: u32) {
        let map = match side {
            Side::Buy => &mut self.bids,
            Side::Sell => &mut self.asks,
            Side::None => return,
        };
        let entry = map.entry(price).or_insert(0);
        *entry = entry.saturating_add(size);
    }

    fn remove_size(&mut self, side: Side, price: i64, size: u32) {
        let map = match side {
            Side::Buy => &mut self.bids,
            Side::Sell => &mut self.asks,
            Side::None => return,
        };
        if let Some(cur) = map.get_mut(&price) {
            *cur = cur.saturating_sub(size);
            if *cur == 0 {
                map.remove(&price);
            }
        }
    }

    pub fn size_at(&self, side: Side, price: i64) -> u32 {
        match side {
            Side::Buy => self.bids.get(&price).copied().unwrap_or(0),
            Side::Sell => self.asks.get(&price).copied().unwrap_or(0),
            Side::None => 0,
        }
    }

    pub fn best_bid(&self) -> Option<(i64, u32)> {
        self.bids.iter().next_back().map(|(p, s)| (*p, *s))
    }

    pub fn best_ask(&self) -> Option<(i64, u32)> {
        self.asks.iter().next().map(|(p, s)| (*p, *s))
    }

    pub fn has_depth(&self) -> bool {
        !self.bids.is_empty() || !self.asks.is_empty()
    }

    /// True when the book holds more than top-of-book on either side.
    pub fn has_l2_depth(&self) -> bool {
        self.bids.len() > 1 || self.asks.len() > 1
    }

    /// Drop levels below the best bid and ask. Used when live depth falls back
    /// to MBP-1 so a historical MBP-10 book cannot stay frozen on screen.
    pub fn collapse_to_l1(&mut self) {
        self.orders.clear();
        if let Some((px, sz)) = self.best_bid() {
            self.bids.clear();
            self.bids.insert(px, sz);
        } else {
            self.bids.clear();
        }
        if let Some((px, sz)) = self.best_ask() {
            self.asks.clear();
            self.asks.insert(px, sz);
        } else {
            self.asks.clear();
        }
    }

    /// Apply an L1 quote as top-of-book depth. Leaves a multi-level book unchanged
    /// so MBP-10 snapshots keep levels 2–10.
    pub fn apply_quote(&mut self, quote: &Quote) {
        if !self.orders.is_empty() || self.has_l2_depth() {
            return;
        }
        self.bids.clear();
        self.asks.clear();
        if quote.bid_px != UNDEF_PRICE && quote.bid_sz > 0 {
            self.bids.insert(quote.bid_px, quote.bid_sz);
        }
        if quote.ask_px != UNDEF_PRICE && quote.ask_sz > 0 {
            self.asks.insert(quote.ask_px, quote.ask_sz);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Quote;
    use crate::{f64_to_price, UNDEF_PRICE};

    fn quote(bid: f64, ask: f64, bid_sz: u32, ask_sz: u32) -> Quote {
        Quote {
            bid_px: f64_to_price(bid),
            ask_px: f64_to_price(ask),
            bid_sz,
            ask_sz,
        }
    }

    #[test]
    fn apply_quote_sets_one_level_depth() {
        let mut book = RestingBook::default();
        book.apply_quote(&quote(100.25, 100.50, 7, 4));
        assert!(book.has_depth());
        assert_eq!(book.best_bid(), Some((f64_to_price(100.25), 7)));
        assert_eq!(book.best_ask(), Some((f64_to_price(100.50), 4)));
        assert_eq!(book.bids.len(), 1);
        assert_eq!(book.asks.len(), 1);
    }

    #[test]
    fn apply_quote_replaces_previous_top_of_book() {
        let mut book = RestingBook::default();
        book.apply_quote(&quote(100.25, 100.50, 7, 4));
        book.apply_quote(&quote(100.00, 100.25, 11, 6));
        assert_eq!(book.best_bid(), Some((f64_to_price(100.00), 11)));
        assert_eq!(book.best_ask(), Some((f64_to_price(100.25), 6)));
        assert_eq!(book.bids.len(), 1);
        assert_eq!(book.asks.len(), 1);
    }

    #[test]
    fn collapse_to_l1_keeps_only_the_best_level() {
        let mut book = RestingBook::default();
        book.bids.insert(f64_to_price(100.25), 7);
        book.bids.insert(f64_to_price(100.00), 10);
        book.asks.insert(f64_to_price(100.50), 4);
        book.asks.insert(f64_to_price(100.75), 9);
        book.collapse_to_l1();
        assert_eq!(book.bids.len(), 1);
        assert_eq!(book.asks.len(), 1);
        assert!(!book.has_l2_depth());
        book.apply_quote(&quote(100.00, 100.25, 3, 5));
        assert_eq!(book.best_bid(), Some((f64_to_price(100.00), 3)));
        assert_eq!(book.best_ask(), Some((f64_to_price(100.25), 5)));
    }

    #[test]
    fn apply_quote_leaves_multi_level_book_unchanged() {
        let mut book = RestingBook::default();
        book.bids.insert(f64_to_price(100.25), 7);
        book.bids.insert(f64_to_price(100.00), 10);
        book.asks.insert(f64_to_price(100.50), 4);
        book.asks.insert(f64_to_price(100.75), 9);
        book.apply_quote(&quote(100.00, 100.75, 1, 1));
        assert_eq!(book.bids.len(), 2);
        assert_eq!(book.asks.len(), 2);
        assert_eq!(book.best_bid(), Some((f64_to_price(100.25), 7)));
        assert_eq!(book.best_ask(), Some((f64_to_price(100.50), 4)));
    }

    #[test]
    fn apply_quote_ignores_undefined_prices() {
        let mut book = RestingBook::default();
        book.apply_quote(&Quote {
            bid_px: UNDEF_PRICE,
            ask_px: UNDEF_PRICE,
            bid_sz: 3,
            ask_sz: 3,
        });
        assert!(!book.has_depth());
    }

    #[test]
    fn partial_cancel_and_empty_snapshot() {
        let mut book = RestingBook::default();
        let mut u = BookUpdate {
            ts_event: 1,
            ts_recv: 1,
            instrument_id: 1,
            action: Action::Add,
            side: Side::Buy,
            price: f64_to_price(100.),
            size: 10,
            flags: 0,
            order_id: Some(1),
            bids: vec![],
            asks: vec![],
        };
        book.apply(&u);
        book.apply(&u);
        u.action = Action::Cancel;
        u.size = 3;
        book.apply(&u);
        assert_eq!(book.best_bid(), Some((u.price, 7)));
        assert_eq!(book.orders[&1].size, 7);
        u.order_id = None;
        book.apply(&u);
        assert!(!book.has_depth());
    }
}
