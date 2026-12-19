use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::types::{Action, BookUpdate, Side};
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

        if !upd.bids.is_empty() || !upd.asks.is_empty() {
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
                if let Some(prev) = self.orders.remove(&order_id) {
                    self.remove_size(prev.side, prev.price, prev.size);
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
        *map.entry(price).or_insert(0) += size;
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
}
