use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::absorption::{
    AbsorptionConfig, AbsorptionDetector, AbsorptionEvent, SweepAbsorptionEvent,
};
use crate::big_trades::{BigTrade, BigTradeConfig, BigTradeDetector};
use crate::book::RestingBook;
use crate::candles::{Candle, CandleBuilder};
use crate::footprint::{FootprintConfig, FOOTPRINT_SCHEMA_VERSION};
use crate::gex::{DealerConvention, GexEngine, GexProfile};
use crate::options_flow::{OptionsFlowConfig, OptionsFlowEngine, OptionsPrint};
use crate::order_flow::{book_depth, FuturesTape, OrderFlowView};
use crate::price_to_f64;
use crate::roots::parent_future_root;
use crate::sweeps::{SweepConfig, SweepDetector, SweepEvent};
use crate::tpo::{TpoEngine, TpoProfile};
use crate::types::{
    tick_index, Instrument, InstrumentKind, MarketEvent, PricingModel, Quote, Side, Trade,
};
use crate::volume_profile::{RollingVolumeProfile, VolumeProfile};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineConfig {
    pub candle_capacity: usize,
    pub volume_window_days: u32,
    pub value_area_fraction: f64,
    pub footprint: FootprintConfig,
    pub sweeps: SweepConfig,
    pub absorption: AbsorptionConfig,
    pub big_trades: BigTradeConfig,
    pub options_flow: OptionsFlowConfig,
    pub dealer_convention: DealerConvention,
    pub pricing_model: PricingModel,
    pub event_capacity: usize,
    pub options_tape_capacity: usize,
    /// Candle bucket width in seconds. Default 15. Values that are not a
    /// multiple of 15 rebuild native bars from trades.
    #[serde(default = "default_bar_secs")]
    pub bar_secs: u32,
}

fn default_bar_secs() -> u32 {
    crate::candles::DEFAULT_BAR_SECS
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            candle_capacity: 45_000,
            volume_window_days: 7,
            value_area_fraction: 0.70,
            footprint: FootprintConfig::default(),
            sweeps: SweepConfig::default(),
            absorption: AbsorptionConfig::default(),
            big_trades: BigTradeConfig::default(),
            options_flow: OptionsFlowConfig::default(),
            dealer_convention: DealerConvention::CallsPositivePutsNegative,
            pricing_model: PricingModel::Black76,
            event_capacity: 5_000,
            options_tape_capacity: 50_000,
            bar_secs: crate::candles::DEFAULT_BAR_SECS,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolInfo {
    pub root: String,
    pub symbol: String,
    pub instrument_id: u32,
    pub tick_size: f64,
    pub last_price: Option<f64>,
    pub cvd: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    /// Footprint/cache schema. Version 3 serializes compact rows without verbose levels.
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub symbol: String,
    pub root: String,
    pub last_price: Option<f64>,
    pub last_ts: u64,
    pub cvd: i64,
    pub candles: Vec<Candle>,
    pub volume_profile: VolumeProfile,
    pub tpo: Option<TpoProfile>,
    pub sweeps: Vec<SweepEvent>,
    pub absorptions: Vec<AbsorptionEvent>,
    pub sweep_absorptions: Vec<SweepAbsorptionEvent>,
    pub big_trades: Vec<BigTrade>,
    pub options_flow: Vec<OptionsPrint>,
    pub gex: GexProfile,
    pub symbols: Vec<SymbolInfo>,
    #[serde(default)]
    pub session: crate::session::SessionMap,
    #[serde(default)]
    pub hvn: Vec<crate::session::VolumeNode>,
    #[serde(default)]
    pub lvn: Vec<crate::session::VolumeNode>,
    #[serde(default)]
    pub old_hvn: Vec<crate::session::VolumeNode>,
    #[serde(default)]
    pub confluence: Vec<crate::session::ConfluenceHit>,
    /// Append counters: sweeps, absorptions, big trades, options prints.
    #[serde(default)]
    pub offsets: [u64; 4],
}

/// Cheap live-update view: tail candles and recent events, with optional heavy sections.
#[derive(Debug, Clone)]
pub struct LiveHead {
    pub offsets: [u64; 4],
    pub zone_revision: u64,
    pub analytics: Option<crate::session::SessionAnalytics>,
    pub schema_version: u32,
    pub symbol: String,
    pub root: String,
    pub last_price: Option<f64>,
    pub last_ts: u64,
    pub cvd: i64,
    pub poc: f64,
    pub candles: Vec<Candle>,
    pub candle_count: usize,
    pub volume_profile: Option<VolumeProfile>,
    pub tpo: Option<TpoProfile>,
    pub sweeps: Vec<SweepEvent>,
    pub absorptions: Vec<AbsorptionEvent>,
    pub sweep_absorptions: Vec<SweepAbsorptionEvent>,
    pub big_trades: Vec<BigTrade>,
    pub options_flow: Vec<OptionsPrint>,
    pub gex: Option<GexProfile>,
    pub symbols: Vec<SymbolInfo>,
    pub sweeps_len: usize,
    pub absorptions_len: usize,
    pub sweep_absorptions_len: usize,
    pub big_trades_len: usize,
    pub options_flow_len: usize,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LiveHeadParts {
    pub volume_profile: bool,
    pub tpo: bool,
    pub gex: bool,
}

fn default_schema_version() -> u32 {
    FOOTPRINT_SCHEMA_VERSION
}

#[derive(Clone)]
struct FutureState {
    session: crate::session::SessionTracker,
    def: Instrument,
    candles: CandleBuilder,
    volume: RollingVolumeProfile,
    tpo: TpoEngine,
    sweeps: SweepDetector,
    absorption: AbsorptionDetector,
    big_trades: BigTradeDetector,
    book: RestingBook,
    quote: Option<Quote>,
    last_price: Option<i64>,
    last_side_px: Option<i64>,
    last_ts: u64,
    tape: Option<FuturesTape>,
}

impl FutureState {
    fn new(def: Instrument, cfg: &EngineConfig) -> Self {
        let tick = def.tick_size;
        Self {
            session: Default::default(),
            candles: CandleBuilder::with_bar_ns(
                tick,
                cfg.footprint,
                cfg.candle_capacity,
                u64::from(crate::candles::clamp_bar_secs(cfg.bar_secs)) * 1_000_000_000,
            ),
            volume: RollingVolumeProfile::new(
                tick,
                cfg.volume_window_days,
                cfg.value_area_fraction,
            ),
            tpo: TpoEngine::new(tick),
            sweeps: SweepDetector::new(cfg.sweeps, cfg.event_capacity),
            absorption: AbsorptionDetector::new(tick, cfg.absorption, cfg.event_capacity),
            big_trades: BigTradeDetector::new(cfg.big_trades, cfg.event_capacity),
            book: RestingBook::default(),
            quote: None,
            last_price: None,
            last_side_px: None,
            last_ts: 0,
            tape: None,
            def,
        }
    }
}

#[derive(Clone)]
pub struct AnalyticsEngine {
    last_trade: HashMap<u32, u64>,
    cfg: EngineConfig,
    instruments: HashMap<u32, Instrument>,
    futures: HashMap<u32, FutureState>,
    root_to_future: HashMap<String, u32>,
    options: OptionsFlowEngine,
    gex: GexEngine,
    option_quotes: HashMap<u32, Quote>,
    last_ts: u64,
}

impl AnalyticsEngine {
    pub fn new(cfg: EngineConfig) -> Self {
        let gex = GexEngine::new(cfg.pricing_model, cfg.dealer_convention);
        let options = OptionsFlowEngine::new(cfg.options_flow, cfg.options_tape_capacity);
        Self {
            cfg,
            last_trade: HashMap::new(),
            instruments: HashMap::new(),
            futures: HashMap::new(),
            root_to_future: HashMap::new(),
            options,
            gex,
            option_quotes: HashMap::new(),
            last_ts: 0,
        }
    }

    pub fn config(&self) -> &EngineConfig {
        &self.cfg
    }

    pub fn last_ts(&self) -> u64 {
        self.last_ts
    }

    pub fn last_price_for(&self, root: &str) -> Option<f64> {
        self.front_month_price(root)
    }

    #[cfg(test)]
    pub fn future_book(&self, instrument_id: u32) -> Option<&RestingBook> {
        self.futures.get(&instrument_id).map(|fut| &fut.book)
    }

    pub fn on_event(&mut self, event: &MarketEvent) {
        match event {
            MarketEvent::Definition(def) => self.on_definition(def.clone()),
            MarketEvent::DefinitionDelete { instrument_id, .. } => {
                self.on_definition_delete(*instrument_id)
            }
            MarketEvent::Trade(trade) => self.on_trade(trade),
            MarketEvent::Book(book) => {
                self.last_ts = self.last_ts.max(book.ts_event);
                if !self.instruments.contains_key(&book.instrument_id) {
                    return;
                }
                if let Some(fut) = self.futures.get_mut(&book.instrument_id) {
                    fut.book.apply(book);
                    fut.last_ts = fut.last_ts.max(book.ts_event);
                    let (bid_px, bid_sz) = fut.book.best_bid().unwrap_or((crate::UNDEF_PRICE, 0));
                    let (ask_px, ask_sz) = fut.book.best_ask().unwrap_or((crate::UNDEF_PRICE, 0));
                    fut.quote = fut.book.has_depth().then_some(Quote {
                        bid_px,
                        bid_sz,
                        ask_px,
                        ask_sz,
                    });
                }
            }
            MarketEvent::Quote {
                ts_event,
                instrument_id,
                quote,
            } => {
                self.last_ts = self.last_ts.max(*ts_event);
                if !self.instruments.contains_key(instrument_id) {
                    return;
                }
                if let Some(fut) = self.futures.get_mut(instrument_id) {
                    fut.quote = Some(quote.clone());
                    fut.book.apply_quote(quote);
                    fut.last_ts = fut.last_ts.max(*ts_event);
                } else {
                    self.option_quotes.insert(*instrument_id, quote.clone());
                    self.gex.set_quote(*instrument_id, quote.clone());
                    if let Some(spot) = self
                        .instruments
                        .get(instrument_id)
                        .and_then(|d| self.resolve_underlying_price(d))
                    {
                        self.gex.update_iv(*instrument_id, spot, *ts_event);
                    }
                }
            }
            MarketEvent::OpenInterest(oi) => {
                self.last_ts = self.last_ts.max(oi.ts_event);
                self.gex.set_open_interest(oi.instrument_id, oi.quantity);
            }
        }
    }

    pub fn on_events(&mut self, events: &[MarketEvent]) {
        for event in events {
            self.on_event(event);
        }
    }

    fn on_definition_delete(&mut self, instrument_id: u32) {
        self.instruments.remove(&instrument_id);
        // Retain traded candles for historical queries, but retire the contract
        // from live selection and stop accepting further executions.
        self.option_quotes.remove(&instrument_id);
        if let Some(fut) = self.futures.get_mut(&instrument_id) {
            fut.book = Default::default();
            fut.quote = None;
        }
        self.gex.remove_definition(instrument_id);
    }

    fn on_definition(&mut self, def: Instrument) {
        self.instruments.insert(def.instrument_id, def.clone());
        match def.kind {
            InstrumentKind::Future => {
                self.root_to_future
                    .entry(def.root.clone())
                    .or_insert(def.instrument_id);
                self.futures
                    .entry(def.instrument_id)
                    .or_insert_with(|| FutureState::new(def, &self.cfg));
            }
            InstrumentKind::Call | InstrumentKind::Put => {
                self.gex.upsert_definition(def);
            }
            InstrumentKind::Other => {}
        }
    }

    // Sequence-sensitive detectors cannot rewind independently. Equal-time fills
    // are distinct executions and are always accepted in feed order.
    pub fn accepts_trade(&self, trade: &Trade) -> bool {
        self.instruments
            .get(&trade.instrument_id)
            .is_some_and(|d| d.kind != InstrumentKind::Other && trade.valid_for(d.tick_size))
            && self
                .last_trade
                .get(&trade.instrument_id)
                .is_none_or(|ts| trade.ts_event >= *ts)
    }

    fn on_trade(&mut self, trade: &Trade) {
        if !self.accepts_trade(trade) {
            return;
        }
        self.last_trade.insert(trade.instrument_id, trade.ts_event);
        self.last_ts = self.last_ts.max(trade.ts_event);
        let instrument_id = trade.instrument_id;
        let kind = self
            .instruments
            .get(&instrument_id)
            .map(|def| def.kind)
            .unwrap_or(InstrumentKind::Other);
        if kind.is_option() {
            let quote =
                trade_quote(trade).or_else(|| self.option_quotes.get(&instrument_id).cloned());
            if let Some(q) = &quote {
                self.gex.set_quote(instrument_id, q.clone());
            }
            self.gex.set_last(instrument_id, trade.price_f64());
            let underlying_price = self
                .instruments
                .get(&instrument_id)
                .and_then(|def| self.resolve_underlying_price(def));
            if let Some(spot) = underlying_price {
                self.gex.update_iv(instrument_id, spot, trade.ts_event);
            }
            if let Some(def) = self.instruments.get(&instrument_id) {
                self.options
                    .on_trade(trade, def, quote.as_ref(), underlying_price);
            }
            return;
        }
        if kind != InstrumentKind::Future {
            return;
        }
        let Some(fut) = self.futures.get_mut(&instrument_id) else {
            return;
        };
        if let Some(q) = trade_quote(trade) {
            fut.book.apply_quote(&q);
            fut.quote = Some(q);
        }
        let side = classify_future(trade, fut.quote.as_ref(), fut.last_side_px);
        if side != Side::None {
            fut.last_side_px = Some(trade.price);
        }
        fut.last_price = Some(trade.price);
        fut.last_ts = fut.last_ts.max(trade.ts_event);
        fut.session.on_trade(trade, fut.def.tick_size);
        fut.candles.on_trade(trade, side);
        if fut.tape.is_none() {
            fut.tape = Some(FuturesTape::default());
        }
        if let Some(tape) = fut.tape.as_mut() {
            tape.record(trade.ts_event, trade.price, trade.size, side);
        }
        fut.volume.on_trade(trade, side);
        fut.tpo.on_trade(trade);
        fut.big_trades.on_trade(trade, side);
        fut.absorption.on_trade(trade, side, &fut.book);
        if let Some(sweep) = fut.sweeps.on_trade(trade, side) {
            fut.absorption.on_sweep(&sweep, &fut.book);
        }
        fut.absorption.evaluate(trade, &fut.book);
    }

    pub fn order_flow(&self, root: &str, depth: usize, trades: usize) -> Option<OrderFlowView> {
        let fut_id = self.front_month_id(root)?;
        let fut = self.futures.get(&fut_id)?;
        let (bids, asks) = book_depth(&fut.book, depth);
        let trade_list = fut
            .tape
            .as_ref()
            .map(|tape| tape.newest_first(trades))
            .unwrap_or_default();
        Some(OrderFlowView {
            root: fut.def.root.clone(),
            symbol: fut.def.symbol.clone(),
            tick_size: fut.def.tick_size,
            last_price: fut.last_price.map(price_to_f64),
            last_ts: fut.last_ts,
            bids,
            asks,
            trades: trade_list,
            l1_only: !fut.book.has_l2_depth(),
        })
    }

    /// Collapse every futures book to top-of-book after live depth falls back to MBP-1.
    pub fn collapse_books_to_l1(&mut self) {
        for fut in self.futures.values_mut() {
            fut.book.collapse_to_l1();
        }
    }

    pub fn snapshot(&self, root: &str, candle_limit: usize) -> Option<Snapshot> {
        let fut_id = self.front_month_id(root)?;
        let symbols = self.symbol_infos();
        let fut = self.futures.get(&fut_id)?;
        let mut candles = fut.candles.candles_tail(candle_limit);
        for candle in &mut candles {
            candle.footprint.hydrate_from_rows();
        }
        let last_price = fut.last_price.map(price_to_f64);
        let spot = last_price.unwrap_or(0.0);

        let gex = self.gex.profile_for(Some(root), spot, self.last_ts.max(1));
        let fut = self.futures.get(&fut_id)?;
        let volume_profile = fut.volume.snapshot();
        let crate::session::SessionAnalytics {
            session,
            hvn,
            lvn,
            old_hvn,
            confluence,
        } = session_analytics(fut, &volume_profile, &gex);
        Some(Snapshot {
            schema_version: FOOTPRINT_SCHEMA_VERSION,
            symbol: fut.def.symbol.clone(),
            root: fut.def.root.clone(),
            last_price,
            last_ts: fut.last_ts,
            cvd: fut.candles.cvd(),
            candles,
            volume_profile,
            tpo: fut.tpo.snapshot(),
            sweeps: fut.sweeps.events.clone(),
            absorptions: fut.absorption.events.clone(),
            sweep_absorptions: fut.absorption.sweep_absorptions.clone(),
            big_trades: fut.big_trades.events.clone(),
            options_flow: self.options.tail(root, usize::MAX),
            gex,
            symbols,
            session,
            hvn,
            lvn,
            old_hvn,
            confluence,
            offsets: [
                fut.sweeps.emitted,
                fut.absorption.emitted,
                fut.big_trades.emitted,
                self.options.count(root),
            ],
        })
    }

    /// Live tail used for incremental WebSocket deltas. Avoids cloning the full
    /// candle history, options tape, and GEX surface on every tick.
    pub fn live_head(
        &self,
        root: &str,
        candle_tail: usize,
        event_tail: usize,
        parts: LiveHeadParts,
    ) -> Option<LiveHead> {
        self.live_head_since(root, candle_tail, event_tail, parts, None)
    }

    /// Limit copies to new events when a subscriber already holds a snapshot.
    pub fn live_head_since(
        &self,
        root: &str,
        candle_tail: usize,
        event_tail: usize,
        parts: LiveHeadParts,
        previous: Option<([u64; 4], u64)>,
    ) -> Option<LiveHead> {
        let fut_id = self.front_month_id(root)?;
        let symbols = self.symbol_infos();
        let fut = self.futures.get(&fut_id)?;
        let offsets = [
            fut.sweeps.emitted,
            fut.absorption.emitted,
            fut.big_trades.emitted,
            self.options.count(root),
        ];
        let tail = |i: usize| {
            previous.map_or(event_tail, |(old, _)| {
                event_tail.min(offsets[i].saturating_sub(old[i]) as usize)
            })
        };
        let mut candles = fut.candles.candles_tail(candle_tail.max(1));
        for candle in &mut candles {
            candle.footprint.hydrate_from_rows();
        }
        let last_price = fut.last_price.map(price_to_f64);
        let candle_count = fut.candles.len();
        let volume_profile = parts.volume_profile.then(|| fut.volume.snapshot());
        let poc = volume_profile.as_ref().map(|vp| vp.poc).unwrap_or(0.0);
        let tpo = if parts.tpo { fut.tpo.snapshot() } else { None };
        let gex = if parts.gex {
            Some(
                self.gex
                    .profile_for(Some(root), last_price.unwrap_or(0.0), self.last_ts.max(1)),
            )
        } else {
            None
        };
        let fut = self.futures.get(&fut_id)?;
        Some(LiveHead {
            offsets,
            zone_revision: fut.absorption.zone_revision,
            analytics: volume_profile
                .as_ref()
                .zip(gex.as_ref())
                .map(|(vp, g)| session_analytics(fut, vp, g)),
            schema_version: FOOTPRINT_SCHEMA_VERSION,
            symbol: fut.def.symbol.clone(),
            root: fut.def.root.clone(),
            last_price,
            last_ts: fut.last_ts,
            cvd: fut.candles.cvd(),
            poc,
            candles,
            candle_count,
            volume_profile,
            tpo,
            sweeps: tail_clone(&fut.sweeps.events, tail(0)),
            absorptions: tail_clone(&fut.absorption.events, tail(1)),
            sweep_absorptions: if previous
                .is_some_and(|(_, rev)| rev == fut.absorption.zone_revision)
            {
                vec![]
            } else {
                fut.absorption.sweep_absorptions.clone()
            },
            big_trades: tail_clone(&fut.big_trades.events, tail(2)),
            options_flow: self.options.tail(root, tail(3)),
            gex,
            symbols,
            sweeps_len: fut.sweeps.events.len(),
            absorptions_len: fut.absorption.events.len(),
            sweep_absorptions_len: fut.absorption.sweep_absorptions.len(),
            big_trades_len: fut.big_trades.events.len(),
            options_flow_len: (self.options.count(root) as usize)
                .min(self.cfg.options_tape_capacity),
        })
    }

    pub fn roots(&self) -> Vec<String> {
        let mut roots: Vec<String> = self.root_to_future.keys().cloned().collect();
        roots.sort();
        roots
    }

    fn symbol_infos(&self) -> Vec<SymbolInfo> {
        let mut out: Vec<SymbolInfo> = self
            .roots()
            .into_iter()
            .filter_map(|root| {
                let fut = self.futures.get(&self.front_month_id(&root)?)?;
                Some(SymbolInfo {
                    root: fut.def.root.clone(),
                    symbol: fut.def.symbol.clone(),
                    instrument_id: fut.def.instrument_id,
                    tick_size: fut.def.tick_size,
                    last_price: fut.last_price.map(price_to_f64),
                    cvd: fut.candles.cvd(),
                })
            })
            .collect();
        out.sort_by(|a, b| a.root.cmp(&b.root));
        out
    }

    fn front_month_id(&self, root: &str) -> Option<u32> {
        let pick = |require_live: bool| {
            self.futures
                .values()
                .filter(|fut| fut.def.root == root && !fut.def.symbol.contains('-'))
                .filter(|fut| {
                    let active = self.instruments.contains_key(&fut.def.instrument_id);
                    if !active {
                        return !require_live && fut.last_price.is_some();
                    }
                    !require_live
                        || fut
                            .def
                            .expiration_ns
                            .is_none_or(|exp| self.last_ts == 0 || exp > self.last_ts)
                })
                .max_by(|a, b| {
                    a.candles
                        .total_volume()
                        .cmp(&b.candles.total_volume())
                        .then_with(|| {
                            b.def
                                .expiration_ns
                                .unwrap_or(u64::MAX)
                                .cmp(&a.def.expiration_ns.unwrap_or(u64::MAX))
                        })
                        .then_with(|| b.def.instrument_id.cmp(&a.def.instrument_id))
                })
                .map(|fut| fut.def.instrument_id)
        };
        pick(true).or_else(|| pick(false)).or_else(|| {
            self.root_to_future
                .get(root)
                .copied()
                .filter(|id| self.instruments.contains_key(id))
        })
    }

    fn resolve_underlying_price(&self, def: &Instrument) -> Option<f64> {
        if let Some(px) = def
            .underlying_id
            .filter(|id| self.instruments.contains_key(id))
            .and_then(|id| self.futures.get(&id))
            .and_then(|f| f.last_price)
            .map(price_to_f64)
        {
            return Some(px);
        }
        if let Some(sym) = def.underlying.as_deref() {
            if let Some(px) = self
                .futures
                .values()
                .find(|f| {
                    f.def.symbol.eq_ignore_ascii_case(sym)
                        && f.last_price.is_some()
                        && self.instruments.contains_key(&f.def.instrument_id)
                })
                .and_then(|f| f.last_price.map(price_to_f64))
            {
                return Some(px);
            }
            if let Some(px) = self.front_month_price(sym) {
                return Some(px);
            }
            if let Some(parent) = parent_future_root(sym) {
                if let Some(px) = self.front_month_price(parent) {
                    return Some(px);
                }
            }
        }
        parent_future_root(&def.root)
            .or_else(|| parent_future_root(&def.symbol))
            .and_then(|parent| self.front_month_price(parent))
    }

    fn front_month_price(&self, root: &str) -> Option<f64> {
        self.front_month_id(root)
            .and_then(|id| self.futures.get(&id))
            .and_then(|f| f.last_price.map(price_to_f64))
    }
}

fn tail_clone<T: Clone>(items: &[T], n: usize) -> Vec<T> {
    let start = items.len().saturating_sub(n);
    items[start..].to_vec()
}

fn session_analytics(
    fut: &FutureState,
    vp: &VolumeProfile,
    gex: &GexProfile,
) -> crate::session::SessionAnalytics {
    let (session, old_hvn) = fut.session.snapshot(fut.last_ts, fut.def.tick_size);
    let (hvn, lvn) = crate::session::volume_nodes(vp);
    let mut prints: Vec<(u64, f64, &str)> = fut
        .big_trades
        .events
        .iter()
        .map(|e| (e.ts_event, e.price, "big_trade"))
        .collect();
    prints.extend(
        fut.absorption
            .events
            .iter()
            .map(|e| (e.ts_event, e.price, "absorption")),
    );

    let confluence =
        crate::session::confluence_hits(&prints, &session, &hvn, gex, fut.def.tick_size);
    crate::session::SessionAnalytics {
        session,
        hvn,
        lvn,
        old_hvn,
        confluence,
    }
}

fn trade_quote(trade: &Trade) -> Option<Quote> {
    match (trade.bid_px, trade.ask_px) {
        (None, None) => None,
        (bid, ask) => Some(Quote {
            bid_px: bid.unwrap_or(crate::UNDEF_PRICE),
            ask_px: ask.unwrap_or(crate::UNDEF_PRICE),
            bid_sz: trade.bid_sz.unwrap_or(0),
            ask_sz: trade.ask_sz.unwrap_or(0),
        }),
    }
}

fn classify_future(trade: &Trade, quote: Option<&Quote>, prev: Option<i64>) -> Side {
    if trade.side != Side::None {
        return trade.side;
    }
    if let Some(q) = quote {
        if q.ask_px != crate::UNDEF_PRICE && trade.price >= q.ask_px {
            return Side::Buy;
        }
        if q.bid_px != crate::UNDEF_PRICE && trade.price <= q.bid_px {
            return Side::Sell;
        }
    }
    match prev {
        Some(p) if trade.price > p => Side::Buy,
        Some(p) if trade.price < p => Side::Sell,
        _ => Side::None,
    }
}

#[allow(dead_code)]
fn _tick(price: i64, tick: f64) -> i64 {
    tick_index(price, tick)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Trade;
    use crate::{f64_to_price, F_LAST};

    fn future(id: u32, symbol: &str, expiration_ns: u64) -> Instrument {
        let mut def = Instrument::future(id, symbol, "NQ", 0.25, 20.0);
        def.expiration_ns = Some(expiration_ns);
        def
    }

    fn trade(id: u32, ts: u64, price: f64, size: u32) -> Trade {
        Trade {
            ts_event: ts,
            ts_recv: ts,
            instrument_id: id,
            price: f64_to_price(price),
            size,
            side: Side::Buy,
            flags: F_LAST,
            sequence: 1,
            bid_px: None,
            ask_px: None,
            bid_sz: None,
            ask_sz: None,
        }
    }

    #[test]
    fn live_head_returns_tail_candles_without_full_history() {
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        engine.on_event(&MarketEvent::Definition(future(2, "NQZ6", 1_000)));
        for i in 0..8 {
            engine.on_event(&MarketEvent::Trade(trade(
                2,
                1_000 + i * 15_000_000_000,
                22_140.0 + i as f64 * 0.25,
                2,
            )));
        }
        let full = engine.snapshot("NQ", 20).unwrap();
        let head = engine
            .live_head("NQ", 3, 8, LiveHeadParts::default())
            .unwrap();
        assert_eq!(full.candles.len(), 8);
        assert_eq!(head.candle_count, 8);
        assert_eq!(head.candles.len(), 3);
        assert_eq!(
            head.candles.last().unwrap().start_ns,
            full.candles.last().unwrap().start_ns
        );
        assert!(head.volume_profile.is_none());
        assert!(head.gex.is_none());
        assert_eq!(head.last_price, full.last_price);
    }

    #[test]
    fn snapshot_selects_front_month_by_volume_then_expiration() {
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        engine.on_event(&MarketEvent::Definition(future(1, "NQZ7", 2_000)));
        engine.on_event(&MarketEvent::Definition(future(2, "NQZ6", 1_000)));
        let before = engine.snapshot("NQ", 20).unwrap();
        assert_eq!(before.symbol, "NQZ6");

        engine.on_event(&MarketEvent::Trade(trade(2, 100, 22_140.0, 4)));
        let after = engine.snapshot("NQ", 20).unwrap();
        assert_eq!(after.symbol, "NQZ6");
        assert_eq!(after.candles.len(), 1);
        assert_eq!(after.last_price, Some(22_140.0));
    }

    #[test]
    fn option_print_matching_root_uses_front_month_underlying_price() {
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        // Deferred month is defined first and also trades, so a HashMap scan
        // could otherwise attach the option print to the inactive contract.
        engine.on_event(&MarketEvent::Definition(future(1, "NQZ7", 2_000)));
        engine.on_event(&MarketEvent::Definition(future(2, "NQZ6", 1_000)));
        engine.on_event(&MarketEvent::Trade(trade(1, 100, 22_200.0, 1)));
        engine.on_event(&MarketEvent::Trade(trade(2, 110, 22_140.0, 8)));

        let mut opt = Instrument::future(9, "NQZ6 C22150", "NQ", 0.05, 20.0);
        opt.kind = InstrumentKind::Call;
        opt.strike = Some(22_150.0);
        opt.expiration_ns = Some(3_000);
        opt.underlying = Some("NQ".into());
        opt.underlying_id = None;
        engine.on_event(&MarketEvent::Definition(opt));
        engine.on_event(&MarketEvent::Trade(trade(9, 120, 85.0, 60)));

        let snap = engine.snapshot("NQ", 20).unwrap();
        assert_eq!(snap.symbol, "NQZ6");
        let print = snap
            .options_flow
            .iter()
            .find(|p| p.instrument_id == 9)
            .expect("option print");
        assert_eq!(print.underlying_price, Some(22_140.0));
        assert_ne!(print.underlying_price, Some(22_200.0));
    }

    #[test]
    fn weekly_cme_option_roots_map_to_parent_future_and_resolve_price() {
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        engine.on_event(&MarketEvent::Definition(future(2, "NQZ6", 1_000)));
        engine.on_event(&MarketEvent::Trade(trade(2, 110, 22_140.0, 8)));

        let mut weekly = Instrument::future(11, "QN1Z6 C22150", "QN1", 0.05, 20.0);
        weekly.kind = InstrumentKind::Call;
        weekly.strike = Some(22_150.0);
        weekly.expiration_ns = Some(3_000);
        weekly.underlying = Some("QN1".into());
        weekly.underlying_id = None;
        engine.on_event(&MarketEvent::Definition(weekly));
        engine.on_event(&MarketEvent::Trade(trade(11, 120, 42.0, 3)));

        let mut eom = Instrument::future(12, "QNEZ6 P22000", "QNE", 0.05, 20.0);
        eom.kind = InstrumentKind::Put;
        eom.strike = Some(22_000.0);
        eom.expiration_ns = Some(3_000);
        eom.underlying = Some("NQZ6".into());
        eom.underlying_id = None;
        engine.on_event(&MarketEvent::Definition(eom));
        engine.on_event(&MarketEvent::Trade(trade(12, 130, 18.0, 2)));

        let snap = engine.snapshot("NQ", 20).unwrap();
        let weekly_print = snap
            .options_flow
            .iter()
            .find(|p| p.instrument_id == 11)
            .expect("QN1 weekly print should appear on the NQ snapshot");
        assert_eq!(weekly_print.underlying_price, Some(22_140.0));
        let eom_print = snap
            .options_flow
            .iter()
            .find(|p| p.instrument_id == 12)
            .expect("QNE print with NQZ6 underlying should appear on the NQ snapshot");
        assert_eq!(eom_print.underlying_price, Some(22_140.0));

        let es = engine.snapshot("ES", 20);
        assert!(
            es.is_none()
                || es
                    .unwrap()
                    .options_flow
                    .iter()
                    .all(|p| p.instrument_id != 11 && p.instrument_id != 12)
        );
    }

    #[test]
    fn es_weekly_option_root_ew1_resolves_front_month_price() {
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        let mut es = Instrument::future(1, "ESZ6", "ES", 0.25, 50.0);
        es.expiration_ns = Some(1_000);
        engine.on_event(&MarketEvent::Definition(es));
        engine.on_event(&MarketEvent::Trade(trade(1, 100, 6_125.0, 5)));

        let mut opt = Instrument::future(21, "EW1Z6 C6125", "EW1", 0.05, 50.0);
        opt.kind = InstrumentKind::Call;
        opt.strike = Some(6_125.0);
        opt.expiration_ns = Some(3_000);
        opt.underlying = Some("EW1".into());
        opt.underlying_id = None;
        engine.on_event(&MarketEvent::Definition(opt));
        engine.on_event(&MarketEvent::Trade(trade(21, 120, 12.5, 4)));

        let snap = engine.snapshot("ES", 20).unwrap();
        let print = snap
            .options_flow
            .iter()
            .find(|p| p.instrument_id == 21)
            .expect("EW1 weekly print should appear on the ES snapshot");
        assert_eq!(print.underlying_price, Some(6_125.0));
    }

    fn quote(bid: f64, ask: f64, bid_sz: u32, ask_sz: u32) -> Quote {
        Quote {
            bid_px: f64_to_price(bid),
            ask_px: f64_to_price(ask),
            bid_sz,
            ask_sz,
        }
    }

    fn book_level(price: f64, size: u32) -> crate::types::BookLevel {
        crate::types::BookLevel {
            price: f64_to_price(price),
            size,
            count: 1,
        }
    }

    #[test]
    fn quote_populates_one_level_futures_book_depth() {
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        engine.on_event(&MarketEvent::Definition(future(2, "NQZ6", 1_000)));
        engine.on_event(&MarketEvent::Quote {
            ts_event: 50,
            instrument_id: 2,
            quote: quote(22_140.0, 22_140.25, 12, 9),
        });
        let book = engine.future_book(2).expect("futures book");
        assert!(book.has_depth());
        assert_eq!(book.best_bid(), Some((f64_to_price(22_140.0), 12)));
        assert_eq!(book.best_ask(), Some((f64_to_price(22_140.25), 9)));
        assert_eq!(book.bids.len(), 1);
        assert_eq!(book.asks.len(), 1);
    }

    #[test]
    fn quote_does_not_clobber_multi_level_book_depth() {
        use crate::types::{Action, BookUpdate, Side};

        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        engine.on_event(&MarketEvent::Definition(future(2, "NQZ6", 1_000)));
        engine.on_event(&MarketEvent::Book(BookUpdate {
            ts_event: 40,
            ts_recv: 40,
            instrument_id: 2,
            action: Action::Add,
            side: Side::None,
            price: f64_to_price(22_140.0),
            size: 12,
            flags: F_LAST,
            order_id: None,
            bids: vec![
                book_level(22_140.0, 12),
                book_level(22_139.75, 20),
                book_level(22_139.50, 8),
            ],
            asks: vec![
                book_level(22_140.25, 9),
                book_level(22_140.50, 15),
                book_level(22_140.75, 4),
            ],
        }));
        engine.on_event(&MarketEvent::Quote {
            ts_event: 50,
            instrument_id: 2,
            quote: quote(22_139.75, 22_140.50, 3, 2),
        });
        let book = engine.future_book(2).expect("futures book");
        assert_eq!(book.bids.len(), 3);
        assert_eq!(book.asks.len(), 3);
        assert_eq!(book.best_bid(), Some((f64_to_price(22_140.0), 12)));
        assert_eq!(book.best_ask(), Some((f64_to_price(22_140.25), 9)));
        assert_eq!(book.size_at(Side::Buy, f64_to_price(22_139.50)), 8);
        assert_eq!(book.size_at(Side::Sell, f64_to_price(22_140.75)), 4);
    }

    #[test]
    fn invalid_and_out_of_order_trades_have_no_side_effects() {
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        engine.on_event(&MarketEvent::Definition(future(2, "NQZ6", 1000)));
        let mut first = trade(2, 100, 100., 1);
        first.side = Side::None;
        first.bid_px = Some(crate::UNDEF_PRICE);
        first.ask_px = Some(f64_to_price(101.));
        engine.on_event(&MarketEvent::Trade(first));
        for t in [
            trade(2, 99, 103., 2),
            trade(2, 200, 105., 0),
            trade(2, 300, 2_000_000_000., 1),
        ] {
            engine.on_event(&MarketEvent::Trade(t));
        }
        let snap = engine.snapshot("NQ", 1).unwrap();
        assert_eq!(snap.last_price, Some(100.));
        assert_eq!(snap.last_ts, 100);
        assert_eq!(snap.cvd, 0);
        assert_eq!(snap.volume_profile.total_volume, 1);
        assert_eq!(snap.candles[0].footprint.rows()[0].1, 1);
    }
    #[test]
    fn sweep_absorption_keeps_actual_volume_once() {
        for size in [3, 10] {
            let mut engine = AnalyticsEngine::new(EngineConfig::default());
            engine.on_event(&MarketEvent::Definition(future(2, "NQZ6", 1000)));
            for (i, px) in [100., 100.25, 100.5].into_iter().enumerate() {
                let mut t = trade(2, 100, px, size);
                if i < 2 {
                    t.flags = 0;
                }
                engine.on_event(&MarketEvent::Trade(t));
            }
            engine.on_event(&MarketEvent::Trade(trade(2, 101, 100.25, 1)));
            let s = engine.snapshot("NQ", 1).unwrap();
            assert_eq!(s.sweep_absorptions.len(), 1);
            assert_eq!(
                s.absorptions
                    .iter()
                    .filter(|e| e.from_sweep)
                    .map(|e| e.aggressive_volume)
                    .collect::<Vec<_>>(),
                vec![3 * size]
            );
        }
    }

    #[test]
    fn order_flow_matches_front_month_and_serializes_tape() {
        use crate::types::Quote;
        let mut engine = AnalyticsEngine::new(EngineConfig::default());
        engine.on_event(&MarketEvent::Definition(future(2, "NQZ6", 1_000)));
        engine.on_event(&MarketEvent::Trade(trade(2, 100, 22_140.0, 3)));
        let mut sell = trade(2, 110, 22_139.75, 2);
        sell.side = Side::Sell;
        engine.on_event(&MarketEvent::Trade(sell));
        engine.on_event(&MarketEvent::Quote {
            ts_event: 110,
            instrument_id: 2,
            quote: Quote {
                bid_px: f64_to_price(22_139.75),
                ask_px: f64_to_price(22_140.25),
                bid_sz: 8,
                ask_sz: 4,
            },
        });
        let flow = engine.order_flow("NQ", 5, 10).expect("order flow");
        assert_eq!(flow.root, "NQ");
        assert_eq!(flow.symbol, "NQZ6");
        assert_eq!(flow.last_price, Some(22_139.75));
        assert_eq!(flow.trades.len(), 2);
        assert_eq!(flow.trades[0].side, crate::order_flow::TapeSide::Sell);
        assert!(!flow.bids.is_empty() && !flow.asks.is_empty());
        let json = serde_json::to_value(&flow).unwrap();
        assert_eq!(json["trades"][0]["side"], "sell");
        assert!(engine.order_flow("XX", 5, 10).is_none());
    }
}
