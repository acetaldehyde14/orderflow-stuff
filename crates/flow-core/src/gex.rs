use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::greeks::{gamma, implied_vol, year_fraction, PriceInputs};
use crate::price_to_f64;
use crate::types::{Instrument, InstrumentKind, PricingModel, Quote};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DealerConvention {
    /// Public GEX default: dealers long calls, short puts.
    CallsPositivePutsNegative,
    DealersShortAll,
    DealersLongAll,
}

impl Default for DealerConvention {
    fn default() -> Self {
        Self::CallsPositivePutsNegative
    }
}

impl DealerConvention {
    pub fn sign(self, kind: InstrumentKind) -> f64 {
        match (self, kind) {
            (DealerConvention::CallsPositivePutsNegative, InstrumentKind::Call) => 1.0,
            (DealerConvention::CallsPositivePutsNegative, InstrumentKind::Put) => -1.0,
            (DealerConvention::DealersShortAll, InstrumentKind::Call | InstrumentKind::Put) => -1.0,
            (DealerConvention::DealersLongAll, InstrumentKind::Call | InstrumentKind::Put) => 1.0,
            _ => 0.0,
        }
    }

    pub fn note(self) -> &'static str {
        match self {
            DealerConvention::CallsPositivePutsNegative => {
                "Assumption: dealers are long calls and short puts. Open interest does not identify the holder; this is the standard public GEX sign convention."
            }
            DealerConvention::DealersShortAll => {
                "Assumption: dealers are short both calls and puts, so every contract contributes negative gamma."
            }
            DealerConvention::DealersLongAll => {
                "Assumption: dealers are long both calls and puts, so every contract contributes positive gamma."
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrikeGex {
    pub strike: f64,
    pub call_gex: f64,
    pub put_gex: f64,
    pub net_gex: f64,
    pub call_oi: i64,
    pub put_oi: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GexProfile {
    pub model: PricingModel,
    pub convention: DealerConvention,
    pub assumption: String,
    pub spot: f64,
    pub total_net_gex: f64,
    pub zero_gamma: Option<f64>,
    pub call_wall: Option<f64>,
    pub put_wall: Option<f64>,
    pub strikes: Vec<StrikeGex>,
    /// Labelled horizontal levels for the main price chart.
    #[serde(default)]
    pub levels: Vec<GexLevel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GexLevel {
    pub kind: String,
    pub price: f64,
    pub net_gex: Option<f64>,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct OptionState {
    pub def: Instrument,
    pub quote: Option<Quote>,
    pub last: Option<f64>,
    pub open_interest: i64,
    pub iv: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct IvCacheKey {
    mark_bits: u64,
    spot_bits: u64,
    now_ns: u64,
    strike_bits: u64,
    expiration_ns: u64,
    open_interest: i64,
    model: u8,
    rate_bits: u64,
    dividend_bits: u64,
    is_call: bool,
    iv_seed_bits: u64,
}

#[derive(Debug)]
pub struct GexEngine {
    pub model: PricingModel,
    pub convention: DealerConvention,
    pub rate: f64,
    pub dividend: f64,
    pub options: BTreeMap<u32, OptionState>,
    iv_cache: Mutex<HashMap<u32, (IvCacheKey, f64)>>,
}

impl Clone for GexEngine {
    fn clone(&self) -> Self {
        Self {
            model: self.model,
            convention: self.convention,
            rate: self.rate,
            dividend: self.dividend,
            options: self.options.clone(),
            iv_cache: Mutex::new(HashMap::new()),
        }
    }
}

impl GexEngine {
    pub fn new(model: PricingModel, convention: DealerConvention) -> Self {
        Self {
            model,
            convention,
            rate: 0.04,
            dividend: 0.015,
            options: BTreeMap::new(),
            iv_cache: Mutex::new(HashMap::new()),
        }
    }

    fn drop_iv_cache(&mut self, instrument_id: u32) {
        if let Ok(mut guard) = self.iv_cache.lock() {
            guard.remove(&instrument_id);
        }
    }

    pub fn remove_definition(&mut self, instrument_id: u32) {
        self.options.remove(&instrument_id);
        self.drop_iv_cache(instrument_id);
    }

    pub fn upsert_definition(&mut self, def: Instrument) {
        if !def.kind.is_option() {
            return;
        }
        let instrument_id = def.instrument_id;
        self.options
            .entry(instrument_id)
            .and_modify(|s| s.def = def.clone())
            .or_insert(OptionState {
                def,
                quote: None,
                last: None,
                open_interest: 0,
                iv: None,
            });
        self.drop_iv_cache(instrument_id);
    }

    pub fn set_quote(&mut self, instrument_id: u32, quote: Quote) {
        if let Some(state) = self.options.get_mut(&instrument_id) {
            state.quote = Some(quote);
        }
    }

    pub fn set_last(&mut self, instrument_id: u32, price: f64) {
        if let Some(state) = self.options.get_mut(&instrument_id) {
            state.last = Some(price);
        }
    }

    pub fn set_open_interest(&mut self, instrument_id: u32, qty: i64) {
        if let Some(state) = self.options.get_mut(&instrument_id) {
            state.open_interest = qty.max(0);
        }
    }

    pub fn profile(&self, spot: f64, now_ns: u64) -> GexProfile {
        self.profile_for(None, spot, now_ns)
    }

    fn solved_iv(&self, state: &OptionState, spot: f64, now_ns: u64) -> Option<f64> {
        let strike = state.def.strike?;
        let t = year_fraction(now_ns, state.def.expiration_ns?);
        if !spot.is_finite() || spot <= 0. || !strike.is_finite() || strike <= 0. || t <= 0. {
            return None;
        }
        implied_vol(
            mark_price(state)?,
            PriceInputs {
                spot_or_future: spot,
                strike,
                rate: self.rate,
                dividend: self.dividend,
                vol: state.iv.unwrap_or(0.20),
                time_years: t,
                is_call: state.def.kind == InstrumentKind::Call,
                model: self.model,
            },
        )
        .filter(|iv| iv.is_finite() && *iv > 0.)
    }

    // Persist at input time so fallback never depends on how often clients poll.
    pub fn update_iv(&mut self, id: u32, spot: f64, ts: u64) {
        if let Some(iv) = self
            .options
            .get(&id)
            .and_then(|s| self.solved_iv(s, spot, ts))
        {
            self.options.get_mut(&id).unwrap().iv = Some(iv);
        }
    }

    pub fn profile_for(&self, root: Option<&str>, spot: f64, now_ns: u64) -> GexProfile {
        self.build_profile_for(root, spot, now_ns)
    }

    fn iv_cache_key(
        &self,
        state: &OptionState,
        spot: f64,
        now_ns: u64,
        mark: f64,
    ) -> Option<IvCacheKey> {
        let strike = state.def.strike?;
        let expiration_ns = state.def.expiration_ns?;
        let model = match self.model {
            PricingModel::Black76 => 0,
            PricingModel::BlackScholes => 1,
        };
        Some(IvCacheKey {
            mark_bits: mark.to_bits(),
            spot_bits: spot.to_bits(),
            // One-second buckets keep live IV reusable while time-to-expiry stays accurate.
            now_ns: now_ns / 1_000_000_000,
            strike_bits: strike.to_bits(),
            expiration_ns,
            open_interest: state.open_interest,
            model,
            rate_bits: self.rate.to_bits(),
            dividend_bits: self.dividend.to_bits(),
            is_call: state.def.kind == InstrumentKind::Call,
            iv_seed_bits: state.iv.unwrap_or(0.20).to_bits(),
        })
    }

    fn contract_iv(&self, state: &OptionState, spot: f64, now_ns: u64) -> f64 {
        let Some(mark) = mark_price(state) else {
            return self
                .solved_iv(state, spot, now_ns)
                .or(state.iv)
                .unwrap_or(0.20);
        };
        if let Some(key) = self.iv_cache_key(state, spot, now_ns, mark) {
            if let Ok(guard) = self.iv_cache.lock() {
                if let Some((cached_key, iv)) = guard.get(&state.def.instrument_id) {
                    if *cached_key == key {
                        return *iv;
                    }
                }
            }
            let iv = self
                .solved_iv(state, spot, now_ns)
                .or(state.iv)
                .unwrap_or(0.20);
            if let Ok(mut guard) = self.iv_cache.lock() {
                guard.insert(state.def.instrument_id, (key, iv));
            }
            return iv;
        }
        self.solved_iv(state, spot, now_ns)
            .or(state.iv)
            .unwrap_or(0.20)
    }

    fn build_profile_for(&self, root: Option<&str>, spot: f64, now_ns: u64) -> GexProfile {
        let mut by_strike: BTreeMap<i64, StrikeGex> = BTreeMap::new();
        let mut chain = Vec::new();
        for state in self.options.values() {
            if let Some(root) = root {
                let underlying_ok = state
                    .def
                    .underlying
                    .as_deref()
                    .map(|u| crate::roots::matches_parent_root(u, root) || u.starts_with(root))
                    .unwrap_or(false);
                let root_ok = crate::roots::matches_parent_root(&state.def.root, root)
                    || crate::roots::matches_parent_root(&state.def.symbol, root)
                    || state.def.root == root;
                if !root_ok && !underlying_ok {
                    continue;
                }
            }
            let Some(strike) = state.def.strike else {
                continue;
            };
            let Some(exp) = state.def.expiration_ns else {
                continue;
            };
            let t = year_fraction(now_ns, exp);
            if t <= 0.0 || state.open_interest <= 0 || spot <= 0.0 {
                continue;
            }
            if !spot.is_finite()
                || strike <= 0.0
                || !strike.is_finite()
                || !state.def.multiplier.is_finite()
                || state.def.multiplier <= 0.0
            {
                continue;
            }
            let iv = self.contract_iv(state, spot, now_ns);
            let g = gamma(PriceInputs {
                spot_or_future: spot,
                strike,
                rate: self.rate,
                dividend: self.dividend,
                vol: iv,
                time_years: t,
                is_call: state.def.kind == InstrumentKind::Call,
                model: self.model,
            });
            let dollar = g * state.open_interest as f64 * state.def.multiplier * spot * spot * 0.01;
            if !dollar.is_finite() {
                continue;
            }
            chain.push((state, iv));
            let signed = dollar * self.convention.sign(state.def.kind);
            let key = (strike * 100.0).round() as i64;
            let row = by_strike.entry(key).or_insert(StrikeGex {
                strike,
                call_gex: 0.0,
                put_gex: 0.0,
                net_gex: 0.0,
                call_oi: 0,
                put_oi: 0,
            });
            match state.def.kind {
                InstrumentKind::Call => {
                    row.call_gex += signed;
                    row.call_oi = row.call_oi.saturating_add(state.open_interest);
                }
                InstrumentKind::Put => {
                    row.put_gex += signed;
                    row.put_oi = row.put_oi.saturating_add(state.open_interest);
                }
                _ => {}
            }
            row.net_gex = row.call_gex + row.put_gex;
        }

        let strikes: Vec<StrikeGex> = by_strike.into_values().collect();
        let total_net_gex: f64 = strikes.iter().map(|s| s.net_gex).sum();
        let call_wall = strikes
            .iter()
            .filter(|s| s.call_gex != 0.0 && s.strike + 1e-9 >= spot)
            .max_by(|a, b| a.call_gex.abs().partial_cmp(&b.call_gex.abs()).unwrap())
            .map(|s| s.strike);
        let put_wall = strikes
            .iter()
            .filter(|s| s.put_gex != 0.0 && s.strike <= spot + 1e-9)
            .max_by(|a, b| a.put_gex.abs().partial_cmp(&b.put_gex.abs()).unwrap())
            .map(|s| s.strike);
        let zero_gamma = self.zero_gamma(spot, now_ns, &chain);
        let levels = chart_levels(&strikes, zero_gamma, call_wall, put_wall);

        GexProfile {
            model: self.model,
            convention: self.convention,
            assumption: self.convention.note().to_string(),
            spot,
            total_net_gex,
            zero_gamma,
            call_wall,
            put_wall,
            strikes,
            levels,
        }
    }

    fn zero_gamma(&self, spot: f64, now_ns: u64, chain: &[(&OptionState, f64)]) -> Option<f64> {
        if spot <= 0.0 || chain.is_empty() {
            return None;
        }
        let lo = spot * 0.90;
        let hi = spot * 1.10;
        let steps = 80;
        let mut prev_s = lo;
        let mut prev_g = self.net_at(lo, now_ns, chain);
        let mut best: Option<(f64, f64)> = None;
        for i in 1..=steps {
            let s = lo + (hi - lo) * (i as f64) / (steps as f64);
            let g = self.net_at(s, now_ns, chain);
            if g == 0.0 || !g.is_finite() {
                continue;
            }
            if prev_g != 0.0 && prev_g.signum() != g.signum() {
                let root = bisect_root(prev_s, s, prev_g, |x| self.net_at(x, now_ns, chain));
                let dist = (root - spot).abs();
                if best.map(|(d, _)| dist < d).unwrap_or(true) {
                    best = Some((dist, root));
                }
            }
            prev_s = s;
            prev_g = g;
        }
        best.map(|(_, r)| r)
    }

    fn net_at(&self, spot: f64, now_ns: u64, chain: &[(&OptionState, f64)]) -> f64 {
        let mut net = 0.0;
        for &(state, iv) in chain {
            let Some(strike) = state.def.strike else {
                continue;
            };
            let Some(exp) = state.def.expiration_ns else {
                continue;
            };
            let t = year_fraction(now_ns, exp);
            if t <= 0.0 || state.open_interest <= 0 {
                continue;
            }

            let g = gamma(PriceInputs {
                spot_or_future: spot,
                strike,
                rate: self.rate,
                dividend: self.dividend,
                vol: iv,
                time_years: t,
                is_call: state.def.kind == InstrumentKind::Call,
                model: self.model,
            });
            let dollar = g * state.open_interest as f64 * state.def.multiplier * spot * spot * 0.01;
            net += dollar * self.convention.sign(state.def.kind);
        }
        net
    }
}

fn format_gex_dollars(value: f64) -> String {
    let sign = if value >= 0.0 { "+" } else { "-" };
    let abs = value.abs();
    if abs >= 1_000_000_000.0 {
        format!("{sign}${:.1}B", abs / 1_000_000_000.0)
    } else if abs >= 1_000_000.0 {
        format!("{sign}${:.1}M", abs / 1_000_000.0)
    } else if abs >= 1_000.0 {
        format!("{sign}${:.1}K", abs / 1_000.0)
    } else {
        format!("{sign}${:.0}", abs)
    }
}

fn chart_levels(
    strikes: &[StrikeGex],
    zero_gamma: Option<f64>,
    call_wall: Option<f64>,
    put_wall: Option<f64>,
) -> Vec<GexLevel> {
    let mut levels = Vec::new();
    if let Some(px) = call_wall {
        let net = strikes
            .iter()
            .find(|s| (s.strike - px).abs() < 1e-9)
            .map(|s| s.call_gex)
            .unwrap_or(0.0);
        levels.push(GexLevel {
            kind: "call_wall".into(),
            price: px,
            net_gex: Some(net),
            label: format!("CALL WALL · {:.0} · {}", px, format_gex_dollars(net)),
        });
    }
    if let Some(px) = put_wall {
        let net = strikes
            .iter()
            .find(|s| (s.strike - px).abs() < 1e-9)
            .map(|s| s.put_gex)
            .unwrap_or(0.0);
        levels.push(GexLevel {
            kind: "put_wall".into(),
            price: px,
            net_gex: Some(net),
            label: format!("PUT WALL · {:.0} · {}", px, format_gex_dollars(net)),
        });
    }
    if let Some(px) = zero_gamma {
        levels.push(GexLevel {
            kind: "gamma_flip".into(),
            price: px,
            net_gex: Some(0.0),
            label: format!("GAMMA FLIP · {:.0}", px),
        });
    }
    let mut ranked: Vec<&StrikeGex> = strikes
        .iter()
        .filter(|row| row.net_gex.abs() > 0.0)
        .collect();
    ranked.sort_by(|a, b| {
        b.net_gex
            .abs()
            .partial_cmp(&a.net_gex.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for row in ranked {
        let is_wall = call_wall
            .map(|w| (w - row.strike).abs() < 1e-9)
            .unwrap_or(false)
            || put_wall
                .map(|w| (w - row.strike).abs() < 1e-9)
                .unwrap_or(false);
        if is_wall {
            continue;
        }
        levels.push(GexLevel {
            kind: "major".into(),
            price: row.strike,
            net_gex: Some(row.net_gex),
            label: format!(
                "GEX · {:.0} · {}",
                row.strike,
                format_gex_dollars(row.net_gex)
            ),
        });
    }
    levels
}

fn mark_price(state: &OptionState) -> Option<f64> {
    if let Some(q) = &state.quote {
        if let Some(mid) = q.mid() {
            if mid > 0.0 {
                return Some(mid);
            }
        }
    }
    state.last.filter(|p| *p > 0.0)
}

fn bisect_root(mut lo: f64, mut hi: f64, mut f_lo: f64, f: impl Fn(f64) -> f64) -> f64 {
    for _ in 0..40 {
        let mid = 0.5 * (lo + hi);
        let f_mid = f(mid);
        if f_mid.abs() < 1e-6 {
            return mid;
        }
        if f_lo.signum() == f_mid.signum() {
            lo = mid;
            f_lo = f_mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

#[allow(dead_code)]
fn _px(raw: i64) -> f64 {
    price_to_f64(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::f64_to_price;
    use crate::greeks::{price, PriceInputs};
    use crate::types::Quote;

    fn opt(id: u32, kind: InstrumentKind, strike: f64, exp: u64) -> Instrument {
        Instrument {
            ts_event: 0,
            instrument_id: id,
            symbol: format!("T{id}"),
            root: "ES".into(),
            kind,
            tick_size: 0.05,
            multiplier: 50.0,
            strike: Some(strike),
            expiration_ns: Some(exp),
            underlying: Some("ESZ6".into()),
            underlying_id: Some(1),
        }
    }

    #[test]
    fn net_gex_walls_and_flip_under_default_convention() {
        let now = 1_700_000_000_000_000_000;
        let exp = now + 30 * 86_400_000_000_000;
        let mut gex = GexEngine::new(
            PricingModel::Black76,
            DealerConvention::CallsPositivePutsNegative,
        );
        // Heavy call OI above spot, heavy put OI below spot.
        for (id, kind, strike, oi) in [
            (1, InstrumentKind::Call, 105.0, 8_000),
            (2, InstrumentKind::Call, 110.0, 2_000),
            (3, InstrumentKind::Put, 95.0, 9_000),
            (4, InstrumentKind::Put, 90.0, 1_000),
            (5, InstrumentKind::Call, 100.0, 1_500),
            (6, InstrumentKind::Put, 100.0, 1_500),
        ] {
            gex.upsert_definition(opt(id, kind, strike, exp));
            let inp = PriceInputs {
                spot_or_future: 100.0,
                strike,
                rate: 0.04,
                dividend: 0.0,
                vol: 0.20,
                time_years: year_fraction(now, exp),
                is_call: kind == InstrumentKind::Call,
                model: PricingModel::Black76,
            };
            let px = price(inp);
            gex.set_quote(
                id,
                Quote {
                    bid_px: f64_to_price(px * 0.99),
                    ask_px: f64_to_price(px * 1.01),
                    bid_sz: 10,
                    ask_sz: 10,
                },
            );
            gex.set_open_interest(id, oi);
        }
        let profile = gex.profile(100.0, now);
        assert!(!profile.strikes.is_empty());
        assert_eq!(profile.call_wall, Some(105.0));
        assert_eq!(profile.put_wall, Some(95.0));
        assert!(profile.assumption.contains("long calls"));
        assert!(profile
            .levels
            .iter()
            .any(|l| l.kind == "call_wall" && l.label.starts_with("CALL WALL")));
        assert!(profile
            .levels
            .iter()
            .any(|l| l.kind == "put_wall" && l.label.starts_with("PUT WALL")));
        if profile.zero_gamma.is_some() {
            assert!(profile.levels.iter().any(|l| l.kind == "gamma_flip"));
        }
        // Call-heavy book above and put-heavy book below should produce a finite profile.
        assert!(profile.total_net_gex.is_finite());
        if let Some(flip) = profile.zero_gamma {
            assert!(flip > 90.0 && flip < 110.0);
        }
        let major_count = profile.levels.iter().filter(|l| l.kind == "major").count();
        let wall_strikes = [profile.call_wall, profile.put_wall]
            .into_iter()
            .flatten()
            .count();
        assert_eq!(
            major_count + wall_strikes,
            profile
                .strikes
                .iter()
                .filter(|s| s.net_gex.abs() > 0.0)
                .count(),
            "chart levels should include every strike with net GEX, not a six-strike cap"
        );
    }

    #[test]
    fn chart_levels_are_not_capped_at_six_majors() {
        let now = 1_700_000_000_000_000_000;
        let exp = now + 30 * 86_400_000_000_000;
        let mut gex = GexEngine::new(
            PricingModel::Black76,
            DealerConvention::CallsPositivePutsNegative,
        );
        for i in 0..12 {
            let strike = 90.0 + i as f64 * 5.0;
            let call_id = 100 + i;
            let put_id = 200 + i;
            for (id, kind, oi) in [
                (call_id, InstrumentKind::Call, 2_000 + i as i64 * 50),
                (put_id, InstrumentKind::Put, 1_800 + i as i64 * 40),
            ] {
                gex.upsert_definition(opt(id, kind, strike, exp));
                let inp = PriceInputs {
                    spot_or_future: 115.0,
                    strike,
                    rate: 0.04,
                    dividend: 0.0,
                    vol: 0.20,
                    time_years: year_fraction(now, exp),
                    is_call: kind == InstrumentKind::Call,
                    model: PricingModel::Black76,
                };
                let px = price(inp);
                gex.set_quote(
                    id,
                    Quote {
                        bid_px: f64_to_price(px * 0.99),
                        ask_px: f64_to_price(px * 1.01),
                        bid_sz: 10,
                        ask_sz: 10,
                    },
                );
                gex.set_open_interest(id, oi);
            }
        }
        let profile = gex.profile(115.0, now);
        assert!(profile.strikes.len() >= 12);
        let majors = profile.levels.iter().filter(|l| l.kind == "major").count();
        assert!(
            majors > 6,
            "expected more than six major GEX strikes, got {majors}"
        );
        for strike in &profile.strikes {
            let listed = profile
                .levels
                .iter()
                .any(|lvl| (lvl.price - strike.strike).abs() < 1e-9);
            assert!(listed, "missing chart level for strike {}", strike.strike);
        }
    }

    #[test]
    fn empty_and_one_sided_chains_have_no_flip() {
        let mut g = GexEngine::new(
            PricingModel::Black76,
            DealerConvention::CallsPositivePutsNegative,
        );
        let exp = 30 * 86_400_000_000_000;
        g.upsert_definition(opt(1, InstrumentKind::Call, 100., exp));
        assert!(g.profile(100., 1).zero_gamma.is_none());
        let mut other = opt(2, InstrumentKind::Put, 100., exp);
        other.root = "NQ".into();
        other.underlying = Some("NQZ6".into());
        g.upsert_definition(other);
        for id in [1, 2] {
            g.set_open_interest(id, 100);
        }
        let p = g.profile_for(Some("ES"), 100., 1);
        assert!(p.put_wall.is_none() && p.zero_gamma.is_none());
        assert_eq!(p.call_wall, Some(100.));
        g.set_last(1, 3.);
        g.update_iv(1, 100., 1);
        let iv = g.options[&1].iv.unwrap();
        g.set_last(1, 1000.);
        g.update_iv(1, 100., 2);
        assert_eq!(g.options[&1].iv, Some(iv));
    }
}
