//! Deterministic ES/NQ futures and options sample tape.
//!
//! The generator plants sweeps, absorption/reload, big prints, footprint
//! imbalances, and an options chain so the UI is useful with no API key.

use chrono::{TimeZone, Timelike};
use chrono_tz::America::New_York;

use crate::f64_to_price;
use crate::greeks::{price, year_fraction, PriceInputs};
use crate::types::{
    Action, BookLevel, BookUpdate, Instrument, InstrumentKind, MarketEvent, OpenInterest,
    PricingModel, Quote, Side, Trade,
};
use crate::F_LAST;

const ES_ID: u32 = 1001;
const NQ_ID: u32 = 1002;

#[derive(Clone)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }
    fn range_u32(&mut self, lo: u32, hi: u32) -> u32 {
        lo + (self.next_u64() as u32 % (hi - lo + 1))
    }
    fn chance(&mut self, p: f64) -> bool {
        self.f64() < p
    }
}

#[derive(Debug, Clone)]
pub struct SampleTape {
    pub events: Vec<MarketEvent>,
    pub start_ns: u64,
    pub end_ns: u64,
}

pub fn generate_sample() -> SampleTape {
    let mut events = Vec::new();
    let sessions = session_days();
    let start_ns = rth_open(sessions[0]);
    let end_ns = rth_close(*sessions.last().unwrap());

    events.push(MarketEvent::Definition(Instrument::future(
        ES_ID, "ESZ6", "ES", 0.25, 50.0,
    )));
    events.push(MarketEvent::Definition(Instrument::future(
        NQ_ID, "NQZ6", "NQ", 0.25, 20.0,
    )));

    let mut es = FutureSim::new(ES_ID, 6125.00, 0.25, 11);
    let mut nq = FutureSim::new(NQ_ID, 22140.00, 0.25, 29);

    for (i, day) in sessions.iter().enumerate() {
        let last = i + 1 == sessions.len();
        es.session(*day, last, &mut events);
        nq.session(*day, last, &mut events);
        emit_options_day(
            *day,
            OptionChain {
                future_id: ES_ID,
                future_symbol: "ESZ6",
                root: "ES",
                multiplier: 50.0,
                strike_step: 25.0,
                id_base: 10_000,
            },
            es.last_px,
            last,
            &mut events,
        );
        emit_options_day(
            *day,
            OptionChain {
                future_id: NQ_ID,
                future_symbol: "NQZ6",
                root: "NQ",
                multiplier: 20.0,
                strike_step: 50.0,
                id_base: 200_000,
            },
            nq.last_px,
            last,
            &mut events,
        );
    }

    events.sort_by_key(|e| event_sort_key(e));
    SampleTape {
        events,
        start_ns,
        end_ns,
    }
}

/// Continue the sample process from the last historical print for live demo mode.
pub fn live_tick(seq: u64, ts_event: u64, es_px: f64, nq_px: f64) -> Vec<MarketEvent> {
    let mut rng = Rng::new(seq.wrapping_mul(0x9E3779B97F4A7C15) ^ ts_event);
    let mut out = Vec::new();
    out.extend(one_live_future(ES_ID, es_px, 0.25, ts_event, seq, &mut rng));
    out.extend(one_live_future(
        NQ_ID,
        nq_px,
        0.25,
        ts_event + 50_000,
        seq,
        &mut rng,
    ));
    if seq % 8 == 0 {
        out.extend(one_live_option(
            ts_event + 80_000,
            es_px,
            seq,
            &mut rng,
            OptionChain {
                future_id: ES_ID,
                future_symbol: "ESZ6",
                root: "ES",
                multiplier: 50.0,
                strike_step: 25.0,
                id_base: 10_000,
            },
        ));
        out.extend(one_live_option(
            ts_event + 90_000,
            nq_px,
            seq,
            &mut rng,
            OptionChain {
                future_id: NQ_ID,
                future_symbol: "NQZ6",
                root: "NQ",
                multiplier: 20.0,
                strike_step: 50.0,
                id_base: 200_000,
            },
        ));
    }
    out
}

struct FutureSim {
    id: u32,
    last_px: f64,
    tick: f64,
    rng: Rng,
    seq: u32,
}

impl FutureSim {
    fn new(id: u32, px: f64, tick: f64, seed: u64) -> Self {
        Self {
            id,
            last_px: px,
            tick,
            rng: Rng::new(seed),
            seq: 1,
        }
    }

    fn session(&mut self, day: (i32, u32, u32), plant: bool, out: &mut Vec<MarketEvent>) {
        let open = rth_open(day);
        let close = rth_close(day);
        let mut ts = open;
        let mut planted_sweep = false;
        let mut planted_absorb = false;
        let mut planted_big = false;
        while ts < close {
            // Occasional quiet gap so candles are not perfectly uniform.
            let step = 1_800_000_000 + (self.rng.next_u64() % 2_400_000_000);
            ts = ts.saturating_add(step);
            if ts >= close {
                break;
            }
            let local_min = minutes_from_open(ts);
            // Plant near the close so the default 15s chart window includes the events.
            if plant && !planted_sweep && local_min >= 360 {
                self.emit_sweep_absorption(ts, out);
                planted_sweep = true;
                continue;
            }
            if plant && !planted_absorb && local_min >= 375 {
                self.emit_absorption(ts, out);
                planted_absorb = true;
                continue;
            }
            if plant && !planted_big && local_min >= 388 {
                self.emit_big(ts, out);
                planted_big = true;
                continue;
            }
            self.emit_normal(ts, out);
        }
    }

    fn emit_normal(&mut self, ts: u64, out: &mut Vec<MarketEvent>) {
        let drift = (self.rng.f64() - 0.49) * self.tick * 2.0;
        self.last_px = round_tick(self.last_px + drift, self.tick);
        let side = if self.rng.chance(0.52) {
            Side::Buy
        } else {
            Side::Sell
        };
        let size = if self.rng.chance(0.08) {
            self.rng.range_u32(8, 18)
        } else {
            self.rng.range_u32(1, 6)
        };
        self.push_book(ts, out);
        self.push_trade(ts + 20_000, self.last_px, size, side, true, out);
    }

    fn emit_sweep_absorption(&mut self, ts: u64, out: &mut Vec<MarketEvent>) {
        let side = Side::Buy;
        let start = self.last_px;
        self.push_book(ts, out);
        for i in 0..4 {
            let px = round_tick(start + self.tick * i as f64, self.tick);
            let last = i == 3;
            self.push_trade(ts + i as u64 * 40_000, px, 6 + i as u32, side, last, out);
        }
        let extreme = round_tick(start + self.tick * 3.0, self.tick);
        // Resting offers hold; the sweep fails to extend and price rejects one tick.
        self.push_book_custom(ts + 180_000, extreme - self.tick, extreme, 42, 24, out);
        self.push_trade(ts + 220_000, extreme - self.tick, 3, Side::Sell, true, out);
        self.last_px = extreme - self.tick;
    }

    fn emit_absorption(&mut self, ts: u64, out: &mut Vec<MarketEvent>) {
        let px = self.last_px;
        // Resting ask holds and reloads while aggressive buys fail to lift the offer.
        self.push_book_custom(ts, px - self.tick, px, 40, 18, out);
        for i in 0..5 {
            self.push_trade(ts + 30_000 + i * 25_000, px, 8, Side::Buy, i == 4, out);
        }
        self.push_book_custom(ts + 200_000, px - self.tick, px, 38, 16, out);
        self.push_trade(ts + 260_000, px - self.tick, 3, Side::Sell, true, out);
        self.last_px = px - self.tick;
    }

    fn emit_big(&mut self, ts: u64, out: &mut Vec<MarketEvent>) {
        self.push_book(ts, out);
        self.push_trade(ts + 10_000, self.last_px, 55, Side::Sell, true, out);
    }

    fn push_book(&mut self, ts: u64, out: &mut Vec<MarketEvent>) {
        let bid = round_tick(self.last_px - self.tick, self.tick);
        let ask = round_tick(self.last_px, self.tick);
        let bid_sz = self.rng.range_u32(20, 80);
        let ask_sz = self.rng.range_u32(20, 80);
        self.push_book_custom(ts, bid, ask, bid_sz, ask_sz, out);
    }

    fn push_book_custom(
        &mut self,
        ts: u64,
        bid: f64,
        ask: f64,
        bid_sz: u32,
        ask_sz: u32,
        out: &mut Vec<MarketEvent>,
    ) {
        let mut bids = Vec::new();
        let mut asks = Vec::new();
        for i in 0..10 {
            bids.push(BookLevel {
                price: f64_to_price(bid - self.tick * i as f64),
                size: bid_sz.saturating_sub(i * 2).max(4),
                count: 3,
            });
            asks.push(BookLevel {
                price: f64_to_price(ask + self.tick * i as f64),
                size: ask_sz.saturating_sub(i * 2).max(4),
                count: 3,
            });
        }
        out.push(MarketEvent::Book(BookUpdate {
            ts_event: ts,
            ts_recv: ts + 800,
            instrument_id: self.id,
            action: Action::Modify,
            side: Side::None,
            price: f64_to_price(ask),
            size: ask_sz,
            flags: F_LAST,
            order_id: None,
            bids,
            asks,
        }));
    }

    fn push_trade(
        &mut self,
        ts: u64,
        px: f64,
        size: u32,
        side: Side,
        last: bool,
        out: &mut Vec<MarketEvent>,
    ) {
        let bid = round_tick(px - self.tick, self.tick);
        let ask = round_tick(px, self.tick);
        self.seq += 1;
        out.push(MarketEvent::Trade(Trade {
            ts_event: ts,
            ts_recv: ts + 1_200,
            instrument_id: self.id,
            price: f64_to_price(px),
            size,
            side,
            flags: if last { F_LAST } else { 0 },
            sequence: self.seq,
            bid_px: Some(f64_to_price(bid)),
            ask_px: Some(f64_to_price(ask)),
            bid_sz: Some(25),
            ask_sz: Some(25),
        }));
    }
}

#[derive(Clone, Copy)]
struct OptionChain {
    future_id: u32,
    future_symbol: &'static str,
    root: &'static str,
    multiplier: f64,
    strike_step: f64,
    id_base: u32,
}

fn emit_options_day(
    day: (i32, u32, u32),
    chain: OptionChain,
    spot: f64,
    dense: bool,
    out: &mut Vec<MarketEvent>,
) {
    let exp = option_expiry(day);
    let strikes = option_strikes(spot, chain.strike_step);
    let open = rth_open(day);
    // Definitions cover a fixed ladder so later sessions still join after spot drifts.
    for (i, strike) in strikes.iter().enumerate() {
        for (j, kind) in [InstrumentKind::Call, InstrumentKind::Put]
            .iter()
            .enumerate()
        {
            let id = option_id(*strike, *kind, chain.id_base);
            out.push(MarketEvent::Definition(Instrument {
                instrument_id: id,
                symbol: format!(
                    "{} {}{:.0}",
                    chain.future_symbol,
                    if *kind == InstrumentKind::Call {
                        "C"
                    } else {
                        "P"
                    },
                    strike
                ),
                root: chain.root.into(),
                kind: *kind,
                tick_size: 0.05,
                multiplier: chain.multiplier,
                strike: Some(*strike),
                expiration_ns: Some(exp),
                underlying: Some(chain.future_symbol.into()),
                underlying_id: Some(chain.future_id),
            }));
            let oi = 800
                + ((i * 137 + j * 91) % 4200) as i64
                + if (*strike - spot).abs() < 15.0 {
                    2500
                } else {
                    0
                };
            out.push(MarketEvent::OpenInterest(OpenInterest {
                ts_event: open + 1_000_000,
                instrument_id: id,
                quantity: oi,
            }));
        }
    }

    let step = if dense {
        15 * 60_000_000_000
    } else {
        45 * 60_000_000_000
    };
    let mut ts = open + 5 * 60_000_000_000;
    let close = rth_close(day);
    let mut n = 0u64;
    while ts < close {
        for strike in &strikes {
            for kind in [InstrumentKind::Call, InstrumentKind::Put] {
                let id = option_id(*strike, kind, chain.id_base);
                let t = year_fraction(ts, exp).max(1.0 / 365.25);
                let inp = PriceInputs {
                    spot_or_future: spot,
                    strike: *strike,
                    rate: 0.04,
                    dividend: 0.0,
                    vol: 0.16 + ((*strike - spot).abs() / spot) * 0.8,
                    time_years: t,
                    is_call: kind == InstrumentKind::Call,
                    model: PricingModel::Black76,
                };
                let mid = price(inp).max(0.05);
                let bid = round_tick(mid * 0.98, 0.05).max(0.05);
                let ask = round_tick(mid * 1.02 + 0.05, 0.05);
                out.push(MarketEvent::Quote {
                    ts_event: ts,
                    instrument_id: id,
                    quote: Quote {
                        bid_px: f64_to_price(bid),
                        ask_px: f64_to_price(ask),
                        bid_sz: 20,
                        ask_sz: 18,
                    },
                });
                // A few classified prints on the dense last session.
                if dense && n % 3 == 0 && (*strike - spot).abs() <= chain.strike_step {
                    let buy = n % 2 == 0;
                    let px = if buy { ask } else { bid };
                    let size = if n % 11 == 0 { 60 } else { 4 + (n % 7) as u32 };
                    out.push(MarketEvent::Trade(Trade {
                        ts_event: ts + 2_000_000,
                        ts_recv: ts + 2_001_000,
                        instrument_id: id,
                        price: f64_to_price(px),
                        size,
                        side: if buy { Side::Buy } else { Side::Sell },
                        flags: F_LAST,
                        sequence: n as u32,
                        bid_px: Some(f64_to_price(bid)),
                        ask_px: Some(f64_to_price(ask)),
                        bid_sz: Some(20),
                        ask_sz: Some(18),
                    }));
                }
            }
        }
        ts += step;
        n += 1;
    }

    // Notable prints near the close so the 15s chart window always has options-flow markers.
    if dense {
        let ts = close - 25 * 60_000_000_000;
        for (k, strike) in strikes.iter().enumerate() {
            if (*strike - spot).abs() > chain.strike_step {
                continue;
            }
            for kind in [InstrumentKind::Call, InstrumentKind::Put] {
                let id = option_id(*strike, kind, chain.id_base);
                let t = year_fraction(ts, exp).max(1.0 / 365.25);
                let inp = PriceInputs {
                    spot_or_future: spot,
                    strike: *strike,
                    rate: 0.04,
                    dividend: 0.0,
                    vol: 0.16 + ((*strike - spot).abs() / spot) * 0.8,
                    time_years: t,
                    is_call: kind == InstrumentKind::Call,
                    model: PricingModel::Black76,
                };
                let mid = price(inp).max(0.05);
                let bid = round_tick(mid * 0.98, 0.05).max(0.05);
                let ask = round_tick(mid * 1.02 + 0.05, 0.05);
                let buy = kind == InstrumentKind::Call;
                let px = if buy { ask } else { bid };
                out.push(MarketEvent::Quote {
                    ts_event: ts,
                    instrument_id: id,
                    quote: Quote {
                        bid_px: f64_to_price(bid),
                        ask_px: f64_to_price(ask),
                        bid_sz: 20,
                        ask_sz: 18,
                    },
                });
                out.push(MarketEvent::Trade(Trade {
                    ts_event: ts + 2_000_000 + k as u64 * 10_000,
                    ts_recv: ts + 2_001_000,
                    instrument_id: id,
                    price: f64_to_price(px),
                    size: 60,
                    side: if buy { Side::Buy } else { Side::Sell },
                    flags: F_LAST,
                    sequence: 9_000 + k as u32,
                    bid_px: Some(f64_to_price(bid)),
                    ask_px: Some(f64_to_price(ask)),
                    bid_sz: Some(20),
                    ask_sz: Some(18),
                }));
            }
        }
    }
}

fn one_live_future(
    id: u32,
    last: f64,
    tick: f64,
    ts: u64,
    seq: u64,
    rng: &mut Rng,
) -> Vec<MarketEvent> {
    let mut px = last;
    let mut out = Vec::new();
    if seq % 37 == 0 {
        // Live sweep through three offer levels.
        out.push(book_snapshot(id, px, tick, ts, rng));
        for i in 0..3 {
            let p = round_tick(px + tick * i as f64, tick);
            out.push(MarketEvent::Trade(Trade {
                ts_event: ts,
                ts_recv: ts + 500 + i * 20_000,
                instrument_id: id,
                price: f64_to_price(p),
                size: 10,
                side: Side::Buy,
                flags: if i == 2 { F_LAST } else { 0 },
                sequence: seq as u32,
                bid_px: Some(f64_to_price(p - tick)),
                ask_px: Some(f64_to_price(p)),
                bid_sz: Some(20),
                ask_sz: Some(28),
            }));
        }
        return out;
    }
    if seq % 37 == 1 {
        // Rejection one tick off the sweep extreme so live mode prints sweep-absorption.
        let extreme = round_tick(px, tick);
        let reject = round_tick(extreme - tick, tick);
        out.push(book_snapshot(id, extreme, tick, ts, rng));
        out.push(MarketEvent::Trade(Trade {
            ts_event: ts + 15_000,
            ts_recv: ts + 16_000,
            instrument_id: id,
            price: f64_to_price(reject),
            size: 3,
            side: Side::Sell,
            flags: F_LAST,
            sequence: seq as u32,
            bid_px: Some(f64_to_price(reject)),
            ask_px: Some(f64_to_price(extreme)),
            bid_sz: Some(24),
            ask_sz: Some(26),
        }));
        return out;
    }
    let side = if rng.chance(0.5) {
        Side::Buy
    } else {
        Side::Sell
    };
    px = round_tick(px + (rng.f64() - 0.5) * tick * 2.0, tick);
    let size = if seq % 23 == 0 {
        48
    } else {
        rng.range_u32(1, 7)
    };
    out.push(book_snapshot(id, px, tick, ts, rng));
    out.push(MarketEvent::Trade(Trade {
        ts_event: ts + 15_000,
        ts_recv: ts + 16_000,
        instrument_id: id,
        price: f64_to_price(px),
        size,
        side,
        flags: F_LAST,
        sequence: seq as u32,
        bid_px: Some(f64_to_price(px - tick)),
        ask_px: Some(f64_to_price(px)),
        bid_sz: Some(22),
        ask_sz: Some(19),
    }));
    out
}

fn one_live_option(
    ts: u64,
    spot: f64,
    seq: u64,
    rng: &mut Rng,
    chain: OptionChain,
) -> Vec<MarketEvent> {
    let strike = (spot / chain.strike_step).round() * chain.strike_step;
    let kind = if rng.chance(0.5) {
        InstrumentKind::Call
    } else {
        InstrumentKind::Put
    };
    let id = option_id(strike, kind, chain.id_base);
    let mid: f64 = 12.0 + rng.f64() * 8.0;
    let bid = round_tick(mid - 0.25, 0.05);
    let ask = round_tick(mid + 0.25, 0.05);
    let buy = rng.chance(0.55);
    vec![
        MarketEvent::Quote {
            ts_event: ts,
            instrument_id: id,
            quote: Quote {
                bid_px: f64_to_price(bid),
                ask_px: f64_to_price(ask),
                bid_sz: 15,
                ask_sz: 14,
            },
        },
        MarketEvent::Trade(Trade {
            ts_event: ts + 1_000,
            ts_recv: ts + 1_500,
            instrument_id: id,
            price: f64_to_price(if buy { ask } else { bid }),
            size: if seq % 5 == 0 { 55 } else { 6 },
            side: if buy { Side::Buy } else { Side::Sell },
            flags: F_LAST,
            sequence: seq as u32,
            bid_px: Some(f64_to_price(bid)),
            ask_px: Some(f64_to_price(ask)),
            bid_sz: Some(15),
            ask_sz: Some(14),
        }),
    ]
}

fn book_snapshot(id: u32, px: f64, tick: f64, ts: u64, rng: &mut Rng) -> MarketEvent {
    let bid = round_tick(px - tick, tick);
    let ask = round_tick(px, tick);
    let mut bids = Vec::new();
    let mut asks = Vec::new();
    for i in 0..10 {
        bids.push(BookLevel {
            price: f64_to_price(bid - tick * i as f64),
            size: rng.range_u32(15, 70),
            count: 2,
        });
        asks.push(BookLevel {
            price: f64_to_price(ask + tick * i as f64),
            size: rng.range_u32(15, 70),
            count: 2,
        });
    }
    MarketEvent::Book(BookUpdate {
        ts_event: ts,
        ts_recv: ts + 400,
        instrument_id: id,
        action: Action::Modify,
        side: Side::None,
        price: f64_to_price(ask),
        size: 20,
        flags: F_LAST,
        order_id: None,
        bids,
        asks,
    })
}

fn option_id(strike: f64, kind: InstrumentKind, id_base: u32) -> u32 {
    let k = strike.round() as u32;
    let base = id_base + k;
    if kind == InstrumentKind::Call {
        base
    } else {
        base + 50_000
    }
}

fn option_strikes(spot: f64, step: f64) -> Vec<f64> {
    let atm = (spot / step).round() * step;
    (-8..=8).map(|i| atm + i as f64 * step).collect()
}

fn option_expiry(day: (i32, u32, u32)) -> u64 {
    // Friday after the sample week.
    let _ = day;
    New_York
        .with_ymd_and_hms(2026, 12, 18, 16, 0, 0)
        .unwrap()
        .timestamp_nanos_opt()
        .unwrap() as u64
        + 7 * 86_400_000_000_000
}

fn session_days() -> [(i32, u32, u32); 7] {
    [
        (2026, 12, 10),
        (2026, 12, 11),
        (2026, 12, 14),
        (2026, 12, 15),
        (2026, 12, 16),
        (2026, 12, 17),
        (2026, 12, 18),
    ]
}

fn rth_open(day: (i32, u32, u32)) -> u64 {
    New_York
        .with_ymd_and_hms(day.0, day.1, day.2, 9, 30, 0)
        .unwrap()
        .timestamp_nanos_opt()
        .unwrap() as u64
}

fn rth_close(day: (i32, u32, u32)) -> u64 {
    New_York
        .with_ymd_and_hms(day.0, day.1, day.2, 16, 15, 0)
        .unwrap()
        .timestamp_nanos_opt()
        .unwrap() as u64
}

fn minutes_from_open(ts: u64) -> u32 {
    let secs = (ts / 1_000_000_000) as i64;
    let utc = chrono::DateTime::from_timestamp(secs, 0).unwrap();
    let local = utc.with_timezone(&New_York);
    let minutes = local.hour() * 60 + local.minute();
    minutes.saturating_sub(9 * 60 + 30)
}

fn round_tick(px: f64, tick: f64) -> f64 {
    (px / tick).round() * tick
}

fn event_sort_key(event: &MarketEvent) -> (u64, u8) {
    match event {
        MarketEvent::Definition(_) => (0, 0),
        MarketEvent::OpenInterest(o) => (o.ts_event, 1),
        MarketEvent::Book(b) => (b.ts_event, 2),
        MarketEvent::Quote { ts_event, .. } => (*ts_event, 3),
        MarketEvent::Trade(t) => (t.ts_event, 4),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{AnalyticsEngine, EngineConfig};

    #[test]
    fn sample_tape_drives_every_analytics_surface() {
        let tape = generate_sample();
        assert!(tape.events.len() > 5_000);
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        engine.on_events(&tape.events);
        let snap = engine.snapshot("ES", 45_000).expect("ES snapshot");
        assert!(
            snap.candles.len() > 8_000,
            "7-day sample should expose every RTH session"
        );
        assert!(snap.volume_profile.total_volume > 0);
        assert!(snap.volume_profile.poc > 0.0);
        assert!(snap.tpo.is_some());
        assert!(!snap.sweeps.is_empty(), "planted sweep missing");
        assert!(!snap.big_trades.is_empty(), "planted big trade missing");
        assert!(!snap.absorptions.is_empty(), "planted absorption missing");
        assert!(
            !snap.sweep_absorptions.is_empty(),
            "planted sweep absorption missing"
        );
        assert!(!snap.options_flow.is_empty(), "options tape missing");
        assert!(
            snap.options_flow
                .iter()
                .any(|p| p.underlying_price.is_some()),
            "options prints missing underlying price"
        );
        assert!(!snap.gex.strikes.is_empty(), "GEX strikes missing");
        assert!(
            snap.gex.levels.iter().any(|l| l.kind == "call_wall"),
            "GEX call wall level missing"
        );
        assert!(
            snap.gex.call_wall.is_some() && snap.gex.put_wall.is_some(),
            "GEX walls missing"
        );
        let nq = engine.snapshot("NQ", 45_000).expect("NQ snapshot");
        assert!(nq.last_price.unwrap() > 10_000.0);
        assert!(
            !nq.sweep_absorptions.is_empty(),
            "NQ planted sweep absorption missing"
        );
        assert!(!nq.options_flow.is_empty(), "NQ options tape missing");
        assert!(
            nq.options_flow.iter().any(|p| p.underlying_price.is_some()),
            "NQ options prints missing underlying price"
        );
        assert!(!nq.gex.strikes.is_empty(), "NQ GEX strikes missing");
        assert!(
            nq.gex.strikes.iter().all(|s| s.strike > 10_000.0),
            "NQ snapshot should not inherit ES option GEX"
        );
    }

    #[test]
    fn live_ticks_link_sweep_rejection_to_absorption() {
        let tape = generate_sample();
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        engine.on_events(&tape.events);
        let before = engine.snapshot("ES", 20).unwrap().sweep_absorptions.len();
        let mut es = engine.snapshot("ES", 1).and_then(|s| s.last_price).unwrap();
        let mut nq = engine.snapshot("NQ", 1).and_then(|s| s.last_price).unwrap();
        let start = tape.end_ns + 1_000_000_000;
        for seq in 1..=40 {
            let ts = start + seq * 400_000_000;
            let batch = live_tick(seq, ts, es, nq);
            engine.on_events(&batch);
            if let Some(px) = engine.snapshot("ES", 1).and_then(|s| s.last_price) {
                es = px;
            }
            if let Some(px) = engine.snapshot("NQ", 1).and_then(|s| s.last_price) {
                nq = px;
            }
        }
        let after = engine.snapshot("ES", 40).unwrap();
        assert!(
            after.sweep_absorptions.len() > before,
            "live sweep rejection should emit a linked absorption"
        );
        assert!(after.options_flow.iter().any(|p| p.notable));
        assert!(!after.gex.levels.is_empty());
    }
}
