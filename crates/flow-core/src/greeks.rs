use crate::types::{InstrumentKind, PricingModel};

#[derive(Debug, Clone, Copy)]
pub struct PriceInputs {
    pub spot_or_future: f64,
    pub strike: f64,
    pub rate: f64,
    pub dividend: f64,
    pub vol: f64,
    pub time_years: f64,
    pub is_call: bool,
    pub model: PricingModel,
}

pub fn norm_pdf(x: f64) -> f64 {
    (-0.5 * x * x).exp() / (2.0 * std::f64::consts::PI).sqrt()
}

pub fn norm_cdf(x: f64) -> f64 {
    0.5 * (1.0 + erf(x / std::f64::consts::SQRT_2))
}

/// Abramowitz and Stegun 7.1.26.
fn erf(x: f64) -> f64 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let y = 1.0
        - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t
            + 0.254829592)
            * t
            * (-ax * ax).exp();
    sign * y
}

pub fn price(inp: PriceInputs) -> f64 {
    if inp.time_years <= 0.0 || inp.vol <= 0.0 || inp.spot_or_future <= 0.0 || inp.strike <= 0.0 {
        return intrinsic(inp);
    }
    let (d1, d2) = d1_d2(inp);
    match inp.model {
        PricingModel::Black76 => {
            let df = (-inp.rate * inp.time_years).exp();
            if inp.is_call {
                df * (inp.spot_or_future * norm_cdf(d1) - inp.strike * norm_cdf(d2))
            } else {
                df * (inp.strike * norm_cdf(-d2) - inp.spot_or_future * norm_cdf(-d1))
            }
        }
        PricingModel::BlackScholes => {
            let df_r = (-inp.rate * inp.time_years).exp();
            let df_q = (-inp.dividend * inp.time_years).exp();
            if inp.is_call {
                inp.spot_or_future * df_q * norm_cdf(d1) - inp.strike * df_r * norm_cdf(d2)
            } else {
                inp.strike * df_r * norm_cdf(-d2) - inp.spot_or_future * df_q * norm_cdf(-d1)
            }
        }
    }
}

pub fn gamma(inp: PriceInputs) -> f64 {
    if inp.time_years <= 0.0 || inp.vol <= 0.0 || inp.spot_or_future <= 0.0 {
        return 0.0;
    }
    let (d1, _) = d1_d2(inp);
    let sqrt_t = inp.time_years.sqrt();
    match inp.model {
        PricingModel::Black76 => {
            (-inp.rate * inp.time_years).exp() * norm_pdf(d1)
                / (inp.spot_or_future * inp.vol * sqrt_t)
        }
        PricingModel::BlackScholes => {
            (-inp.dividend * inp.time_years).exp() * norm_pdf(d1)
                / (inp.spot_or_future * inp.vol * sqrt_t)
        }
    }
}

pub fn vega(inp: PriceInputs) -> f64 {
    if inp.time_years <= 0.0 || inp.vol <= 0.0 || inp.spot_or_future <= 0.0 {
        return 0.0;
    }
    let (d1, _) = d1_d2(inp);
    let sqrt_t = inp.time_years.sqrt();
    match inp.model {
        PricingModel::Black76 => {
            (-inp.rate * inp.time_years).exp() * inp.spot_or_future * norm_pdf(d1) * sqrt_t
        }
        PricingModel::BlackScholes => {
            (-inp.dividend * inp.time_years).exp() * inp.spot_or_future * norm_pdf(d1) * sqrt_t
        }
    }
}

pub fn implied_vol(market: f64, mut inp: PriceInputs) -> Option<f64> {
    if market <= 0.0 || inp.time_years <= 0.0 {
        return None;
    }
    let intrinsic_px = intrinsic(inp);
    if market + 1e-10 < intrinsic_px {
        return None;
    }

    // Brenner-Subrahmanyam ATM seed, floored away from zero.
    let seed = (2.0 * std::f64::consts::PI / inp.time_years).sqrt() * market / inp.spot_or_future;
    let mut sigma = seed.clamp(0.05, 1.5);
    let mut lo = 1e-4;
    let mut hi = 5.0;

    for _ in 0..40 {
        inp.vol = sigma;
        let model = price(inp);
        let diff = model - market;
        if diff.abs() < 1e-8 {
            return Some(sigma);
        }
        if diff > 0.0 {
            hi = sigma;
        } else {
            lo = sigma;
        }
        let v = vega(inp);
        if v < 1e-10 {
            sigma = 0.5 * (lo + hi);
            continue;
        }
        let next = sigma - diff / v;
        if next <= lo || next >= hi || !next.is_finite() {
            sigma = 0.5 * (lo + hi);
        } else {
            sigma = next;
        }
    }
    inp.vol = sigma;
    if (price(inp) - market).abs() < 1e-4 {
        Some(sigma)
    } else {
        None
    }
}

fn d1_d2(inp: PriceInputs) -> (f64, f64) {
    let sqrt_t = inp.time_years.sqrt();
    let d1 = match inp.model {
        PricingModel::Black76 => {
            ((inp.spot_or_future / inp.strike).ln() + 0.5 * inp.vol * inp.vol * inp.time_years)
                / (inp.vol * sqrt_t)
        }
        PricingModel::BlackScholes => {
            ((inp.spot_or_future / inp.strike).ln()
                + (inp.rate - inp.dividend + 0.5 * inp.vol * inp.vol) * inp.time_years)
                / (inp.vol * sqrt_t)
        }
    };
    (d1, d1 - inp.vol * sqrt_t)
}

fn intrinsic(inp: PriceInputs) -> f64 {
    let fwd = match inp.model {
        PricingModel::Black76 => inp.spot_or_future,
        PricingModel::BlackScholes => {
            inp.spot_or_future * ((inp.rate - inp.dividend) * inp.time_years.max(0.0)).exp()
        }
    };
    let raw = if inp.is_call {
        (fwd - inp.strike).max(0.0)
    } else {
        (inp.strike - fwd).max(0.0)
    };
    raw * (-inp.rate * inp.time_years.max(0.0)).exp()
}

pub fn year_fraction(now_ns: u64, expiration_ns: u64) -> f64 {
    if expiration_ns <= now_ns {
        return 0.0;
    }
    (expiration_ns - now_ns) as f64 / (365.25 * 86_400.0 * 1_000_000_000.0)
}

pub fn model_for_dataset(dataset: &str) -> PricingModel {
    if dataset.eq_ignore_ascii_case("OPRA.PILLAR") {
        PricingModel::BlackScholes
    } else {
        PricingModel::Black76
    }
}

pub fn is_call(kind: InstrumentKind) -> bool {
    matches!(kind, InstrumentKind::Call)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b76_call() -> PriceInputs {
        PriceInputs {
            spot_or_future: 100.0,
            strike: 100.0,
            rate: 0.05,
            dividend: 0.0,
            vol: 0.20,
            time_years: 1.0,
            is_call: true,
            model: PricingModel::Black76,
        }
    }

    #[test]
    fn black76_atm_call_matches_put_via_parity() {
        let call = b76_call();
        let mut put = call;
        put.is_call = false;
        let c = price(call);
        let p = price(put);
        // Black-76 put-call parity: C - P = e^{-rT} (F - K)
        let parity = (-0.05_f64).exp() * (100.0 - 100.0);
        assert!((c - p - parity).abs() < 1e-10);
        assert!(c > 7.0 && c < 9.0);
    }

    #[test]
    fn black76_gamma_positive_and_iv_round_trip() {
        let inp = b76_call();
        let g = gamma(inp);
        assert!(g > 0.0);
        let px = price(inp);
        let iv = implied_vol(px, inp).unwrap();
        assert!((iv - 0.20).abs() < 1e-4);
    }

    #[test]
    fn black_scholes_call_exceeds_discounted_intrinsic_bounds() {
        let inp = PriceInputs {
            spot_or_future: 100.0,
            strike: 100.0,
            rate: 0.03,
            dividend: 0.01,
            vol: 0.25,
            time_years: 0.5,
            is_call: true,
            model: PricingModel::BlackScholes,
        };
        let c = price(inp);
        assert!(c > 0.0 && c < 100.0);
        let iv = implied_vol(c, inp).unwrap();
        assert!((iv - 0.25).abs() < 1e-4);
        assert!(gamma(inp) > 0.0);
    }
}
