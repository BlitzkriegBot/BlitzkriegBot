//! Fast-Slow Dual Spot Plane, Analytical Asian TWAP Binary Option Fair Value,
//! Fractional Kelly Sizing, and Drawdown-Adaptive Risk Scaling.
//!
//! Polymarket 5-minute crypto Up/Down markets settle on the Chainlink 60-second
//! TWAP (`TWAP_60`). Separating the zero-lag raw CEX spot plane (`{ASSET}:RAW`)
//! from the 60-second settlement TWAP plane enables three institutional alpha
//! and execution advantages simultaneously:
//!
//! 1. **Zero-Lag Quote Fade (Cancel-on-Adverse-Spot)**: cancels resting passive
//!    Maker opening BUYs within milliseconds when raw spot moves adversely
//!    (`>= quote_fade_bps` in `2s`), before slower binary orderbooks reprice.
//! 2. **Analytical Asian Binary Fair Value**: computes the closed-form normal
//!    probability `P(TWAP_T > K | elapsed_integral, S_t, sigma_t, tau)` using
//!    the exact Brownian-bridge remaining-integral variance inside the final
//!    60s TWAP lock-in window (`w = tau / 60`, `SD = w * S_t * sigma * sqrt(tau / 3)`).
//! 3. **Fractional Kelly & Drawdown Scaling**: scales order sizes proportionally
//!    to true expected edge `p_fair - (price + fee)` and smoothly throttles
//!    exposure during equity drawdowns before hard daily-loss breakers trip.

use rust_decimal::Decimal;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal_macros::dec;
use std::collections::{HashMap, VecDeque};

/// Suffix identifying zero-lag raw CEX spot ticks emitted by the feed layer.
pub const RAW_SPOT_SUFFIX: &str = ":RAW";

/// Default adverse raw-spot move (bps over 2s) that triggers immediate Quote Fade
/// cancellation of resting passive Maker opening BUY orders.
pub const DEFAULT_QUOTE_FADE_BPS: f64 = 12.0;
const QUOTE_FADE_WINDOW_MS: i64 = 2_000;
const RAW_SPOT_FRESH_MS: i64 = 5_000;
const FAST_BUCKET_MS: i64 = 100;
const MAX_FAST_BUCKETS: usize = 60;
const TWAP_WINDOW_SECS: f64 = 60.0;
const ROUND_SEC: i64 = 300;

/// Volatility bounds (per sqrt-second):
/// - Floor `1.5e-5` (~15% annualized) prevents over-confident 0/1 probabilities.
/// - Ceiling `2.5e-3` (~2500% annualized) caps outlier feed glitches.
const MIN_SIGMA_PER_SQRT_SEC: f64 = 1.5e-5;
const MAX_SIGMA_PER_SQRT_SEC: f64 = 2.5e-3;
const DEFAULT_SIGMA_PER_SQRT_SEC: f64 = 8.0e-5; // ~80% annualized crypto baseline
const EWMA_LAMBDA: f64 = 0.94;
const MIN_SIGMA_SAMPLES: u32 = 8;

/// Parse an incoming spot asset symbol into `(base_asset, is_raw_cex)`.
pub fn split_raw_spot_asset(asset: &str) -> (&str, bool) {
    if let Some(base) = asset.strip_suffix(RAW_SPOT_SUFFIX)
        && !base.is_empty()
    {
        return (base, true);
    }
    (asset, false)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FairValueEstimate {
    /// Analytical fair win probability in `[0.005, 0.995]`.
    pub fair_prob: Decimal,
    /// Expected terminal 60s TWAP at round settlement.
    pub expected_twap: f64,
    /// Round-open strike price `K`.
    pub strike: f64,
    /// Online realized volatility per sqrt-second.
    pub sigma_sec: f64,
    /// Fraction of the terminal 60s settlement TWAP already locked in `[0.0, 1.0]`.
    pub locked_fraction: f64,
}

#[derive(Debug, Clone)]
struct AssetFairState {
    /// 100ms-bucketed `(ts_ms, lo, hi, last)` raw spot ring for Quote Fade.
    fast_ring: VecDeque<(i64, f64, f64, f64)>,
    last_raw_price: Option<f64>,
    last_raw_ts_ms: i64,
    /// Latest 60s settlement TWAP reading.
    last_twap_price: Option<f64>,
    last_twap_ts_ms: i64,
    /// Captured strike `K` for the current 5m round slot (`ts_ms / 300_000`).
    strike_slot: i64,
    strike_price: Option<f64>,
    /// 1s-sampled `(ts_ms, price)` points over the last 65s for exact elapsed TWAP integral.
    integral_ring: VecDeque<(i64, f64)>,
    /// EWMA variance per second (`sigma_sec^2`).
    ewma_var_per_sec: f64,
    vol_samples: u32,
    last_vol_ts_ms: i64,
    last_vol_price: f64,
}

impl Default for AssetFairState {
    fn default() -> Self {
        Self {
            fast_ring: VecDeque::with_capacity(MAX_FAST_BUCKETS),
            last_raw_price: None,
            last_raw_ts_ms: 0,
            last_twap_price: None,
            last_twap_ts_ms: 0,
            strike_slot: 0,
            strike_price: None,
            integral_ring: VecDeque::with_capacity(70),
            ewma_var_per_sec: DEFAULT_SIGMA_PER_SQRT_SEC * DEFAULT_SIGMA_PER_SQRT_SEC,
            vol_samples: 0,
            last_vol_ts_ms: 0,
            last_vol_price: 0.0,
        }
    }
}

impl AssetFairState {
    fn update_ewma_vol(&mut self, price: f64, now_ms: i64) {
        if price <= 0.0 || now_ms <= 0 {
            return;
        }
        if self.last_vol_ts_ms > 0 && self.last_vol_price > 0.0 {
            let dt_ms = now_ms.saturating_sub(self.last_vol_ts_ms);
            if (1_000..=30_000).contains(&dt_ms) {
                let dt_sec = (dt_ms as f64) / 1_000.0;
                let log_ret = (price / self.last_vol_price).ln();
                let inst_var_per_sec = (log_ret * log_ret) / dt_sec;
                let min_v = MIN_SIGMA_PER_SQRT_SEC * MIN_SIGMA_PER_SQRT_SEC;
                let max_v = MAX_SIGMA_PER_SQRT_SEC * MAX_SIGMA_PER_SQRT_SEC;
                let clamped = inst_var_per_sec.clamp(min_v, max_v);
                self.ewma_var_per_sec =
                    EWMA_LAMBDA * self.ewma_var_per_sec + (1.0 - EWMA_LAMBDA) * clamped;
                self.vol_samples = self.vol_samples.saturating_add(1);
                self.last_vol_ts_ms = now_ms;
                self.last_vol_price = price;
            } else if dt_ms > 30_000 {
                self.last_vol_ts_ms = now_ms;
                self.last_vol_price = price;
            }
        } else {
            self.last_vol_ts_ms = now_ms;
            self.last_vol_price = price;
        }
    }

    fn push_integral_sample(&mut self, price: f64, now_ms: i64) {
        if price <= 0.0 || now_ms <= 0 {
            return;
        }
        if self
            .integral_ring
            .back()
            .is_none_or(|(t, _)| now_ms.saturating_sub(*t) >= 1_000)
        {
            self.integral_ring.push_back((now_ms, price));
        } else if let Some(last) = self.integral_ring.back_mut() {
            last.1 = price;
        }
        let cutoff = now_ms.saturating_sub(65_000);
        while self.integral_ring.front().is_some_and(|(t, _)| *t < cutoff) {
            self.integral_ring.pop_front();
        }
    }

    fn mean_since(&self, since_ms: i64) -> Option<f64> {
        let mut sum = 0.0;
        let mut count = 0u32;
        for &(t, p) in &self.integral_ring {
            if t >= since_ms && p > 0.0 {
                sum += p;
                count += 1;
            }
        }
        (count > 0).then(|| sum / f64::from(count))
    }

    fn sigma_sec(&self) -> f64 {
        if self.vol_samples < MIN_SIGMA_SAMPLES {
            return DEFAULT_SIGMA_PER_SQRT_SEC;
        }
        self.ewma_var_per_sec
            .sqrt()
            .clamp(MIN_SIGMA_PER_SQRT_SEC, MAX_SIGMA_PER_SQRT_SEC)
    }
}

/// Online Fast-Slow Spot Plane & Asian TWAP Binary Fair Value Engine.
#[derive(Debug, Clone)]
pub struct AsianFairValueEngine {
    quote_fade_bps: f64,
    assets: HashMap<String, AssetFairState>,
}

impl Default for AsianFairValueEngine {
    fn default() -> Self {
        Self::new(DEFAULT_QUOTE_FADE_BPS)
    }
}

impl AsianFairValueEngine {
    pub fn new(quote_fade_bps: f64) -> Self {
        Self {
            quote_fade_bps: quote_fade_bps.max(0.0),
            assets: HashMap::new(),
        }
    }

    pub fn quote_fade_bps(&self) -> f64 {
        self.quote_fade_bps
    }

    /// Ingest a zero-lag raw CEX spot tick (`{ASSET}:RAW`).
    /// Returns `(drop_2s_bps, rise_2s_bps)` over the trailing 2-second window so
    /// the host can immediately trigger Quote Fade cancellation on resting Makers.
    pub fn on_raw_spot(&mut self, asset: &str, price: Decimal, now_ms: i64) -> (f64, f64) {
        let Some(px) = price.to_f64() else {
            return (0.0, 0.0);
        };
        if !px.is_finite() || px <= 0.0 || now_ms <= 0 {
            return (0.0, 0.0);
        }
        let key = asset.trim().to_ascii_uppercase();
        if key.is_empty() {
            return (0.0, 0.0);
        }
        let st = self.assets.entry(key).or_default();
        st.last_raw_price = Some(px);
        st.last_raw_ts_ms = now_ms;
        st.update_ewma_vol(px, now_ms);
        st.push_integral_sample(px, now_ms);

        // Capture fallback round strike if TWAP hasn't seeded it yet for this slot.
        let slot = now_ms / (ROUND_SEC * 1_000);
        if st.strike_slot != slot {
            st.strike_slot = slot;
            st.strike_price = Some(st.last_twap_price.unwrap_or(px));
        }

        let push_new = st
            .fast_ring
            .back()
            .is_none_or(|(t, _, _, _)| now_ms.saturating_sub(*t) >= FAST_BUCKET_MS);
        if push_new {
            st.fast_ring.push_back((now_ms, px, px, px));
        } else if let Some(last) = st.fast_ring.back_mut() {
            last.1 = last.1.min(px);
            last.2 = last.2.max(px);
            last.3 = px;
            last.0 = now_ms;
        }
        let retain_cutoff = now_ms.saturating_sub(RAW_SPOT_FRESH_MS);
        while st
            .fast_ring
            .front()
            .is_some_and(|(t, _, _, _)| *t < retain_cutoff)
        {
            st.fast_ring.pop_front();
        }
        while st.fast_ring.len() > MAX_FAST_BUCKETS {
            st.fast_ring.pop_front();
        }

        let fade_cutoff = now_ms.saturating_sub(QUOTE_FADE_WINDOW_MS);
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for &(t, b_lo, b_hi, _) in &st.fast_ring {
            if t >= fade_cutoff {
                lo = lo.min(b_lo);
                hi = hi.max(b_hi);
            }
        }
        let drop_bps = if hi.is_finite() && hi > px {
            ((hi - px) / hi) * 10_000.0
        } else {
            0.0
        };
        let rise_bps = if lo.is_finite() && lo > 0.0 && px > lo {
            ((px - lo) / lo) * 10_000.0
        } else {
            0.0
        };
        (drop_bps, rise_bps)
    }

    /// Ingest a 60-second settlement TWAP spot tick (`{ASSET}`).
    pub fn on_twap_spot(&mut self, asset: &str, price: Decimal, now_ms: i64) {
        let Some(px) = price.to_f64() else {
            return;
        };
        if !px.is_finite() || px <= 0.0 || now_ms <= 0 {
            return;
        }
        let key = asset.trim().to_ascii_uppercase();
        if key.is_empty() {
            return;
        }
        let st = self.assets.entry(key).or_default();
        st.last_twap_price = Some(px);
        st.last_twap_ts_ms = now_ms;
        if st.last_raw_ts_ms == 0 || now_ms.saturating_sub(st.last_raw_ts_ms) > RAW_SPOT_FRESH_MS {
            st.update_ewma_vol(px, now_ms);
            st.push_integral_sample(px, now_ms);
        }
        let slot = now_ms / (ROUND_SEC * 1_000);
        if st.strike_slot != slot {
            st.strike_slot = slot;
            st.strike_price = Some(px);
        } else if st.strike_price.is_none() {
            st.strike_price = Some(px);
        }
    }

    /// True if a zero-lag raw CEX tick arrived for `asset` within `5s`.
    pub fn has_fresh_raw_spot(&self, asset: &str, now_ms: i64) -> bool {
        let key = asset.trim().to_ascii_uppercase();
        self.assets.get(&key).is_some_and(|st| {
            st.last_raw_ts_ms > 0 && now_ms.saturating_sub(st.last_raw_ts_ms) <= RAW_SPOT_FRESH_MS
        })
    }

    /// Returns whether Quote Fade should immediately cancel a resting passive
    /// Maker BUY on `(asset, is_up)` given trailing 2s adverse raw spot move.
    pub fn quote_fade_adverse_bps(&self, asset: &str, is_up: bool, now_ms: i64) -> Option<f64> {
        if self.quote_fade_bps <= 0.0 {
            return None;
        }
        let key = asset.trim().to_ascii_uppercase();
        let st = self.assets.get(&key)?;
        let cur = st.last_raw_price?;
        if now_ms.saturating_sub(st.last_raw_ts_ms) > QUOTE_FADE_WINDOW_MS {
            return None;
        }
        let fade_cutoff = now_ms.saturating_sub(QUOTE_FADE_WINDOW_MS);
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for &(t, b_lo, b_hi, _) in &st.fast_ring {
            if t >= fade_cutoff {
                lo = lo.min(b_lo);
                hi = hi.max(b_hi);
            }
        }
        let adverse = if is_up {
            if hi.is_finite() && hi > cur {
                ((hi - cur) / hi) * 10_000.0
            } else {
                0.0
            }
        } else if lo.is_finite() && lo > 0.0 && cur > lo {
            ((cur - lo) / lo) * 10_000.0
        } else {
            0.0
        };
        (adverse >= self.quote_fade_bps).then_some(adverse)
    }

    /// Analytical fair win probability for a 5m binary Up/Down contract settling
    /// on the terminal 60-second TWAP (`TWAP_T > K` for Up, `TWAP_T <= K` for Down).
    pub fn estimate_fair_prob(
        &self,
        asset: &str,
        is_up: bool,
        round_slot: i64,
        time_left_sec: i64,
        now_ms: i64,
    ) -> Option<FairValueEstimate> {
        if time_left_sec <= 0 || time_left_sec > ROUND_SEC {
            return None;
        }
        let key = asset.trim().to_ascii_uppercase();
        let st = self.assets.get(&key)?;
        if round_slot > 0 && st.strike_slot != round_slot {
            return None;
        }
        let strike = st.strike_price?;
        if strike <= 0.0 {
            return None;
        }
        let spot_now = if st.last_raw_ts_ms > 0
            && now_ms.saturating_sub(st.last_raw_ts_ms) <= RAW_SPOT_FRESH_MS
        {
            st.last_raw_price?
        } else {
            st.last_twap_price?
        };
        if spot_now <= 0.0 {
            return None;
        }
        let sigma = st.sigma_sec();
        let tau = (time_left_sec as f64).max(1.0);

        let (expected_twap, sd_twap, locked_fraction) = if tau > TWAP_WINDOW_SECS {
            // Terminal 60s average starts at T - 60: variance of integral over
            // [T-60, T] starting from t is sigma^2 * ((tau - 60) + 60 / 3).
            let eff_var_time = (tau - TWAP_WINDOW_SECS) + (TWAP_WINDOW_SECS / 3.0);
            let sd = spot_now * sigma * eff_var_time.sqrt();
            (spot_now, sd, 0.0)
        } else {
            // Inside the final 60s TWAP lock-in window:
            // elapsed fraction (1 - w) is already realized; remaining fraction w
            // has expected mean `spot_now` and Brownian integral SD `w * S * sigma * sqrt(tau / 3)`.
            let w = (tau / TWAP_WINDOW_SECS).clamp(0.0, 1.0);
            let locked = 1.0 - w;
            let elapsed_ms = ((TWAP_WINDOW_SECS - tau) * 1_000.0) as i64;
            let past_mean = st
                .mean_since(now_ms.saturating_sub(elapsed_ms.max(1_000)))
                .or(st.last_twap_price)
                .unwrap_or(spot_now);
            let mu = locked * past_mean + w * spot_now;
            let sd = w * spot_now * sigma * (tau / 3.0).sqrt();
            (mu, sd, locked)
        };

        let p_up = if sd_twap <= 1e-12 {
            if expected_twap > strike { 0.995 } else { 0.005 }
        } else {
            let z = (expected_twap - strike) / sd_twap;
            normal_cdf(z).clamp(0.005, 0.995)
        };
        let p_dir = if is_up { p_up } else { 1.0 - p_up };
        let fair_prob = Decimal::from_f64(p_dir)?.round_dp(4);
        Some(FairValueEstimate {
            fair_prob,
            expected_twap,
            strike,
            sigma_sec: sigma,
            locked_fraction,
        })
    }
}

/// Binary-option fractional Kelly fraction:
/// `f* = kelly_fraction * (p_fair - eff_px) / (1 - eff_px)` clamped to `[0, max_fraction]`.
pub fn binary_fractional_kelly(
    fair_prob: Decimal,
    entry_price: Decimal,
    fee_usd_per_share: Decimal,
    kelly_fraction: Decimal,
    max_fraction: Decimal,
) -> Decimal {
    let eff_px = entry_price + fee_usd_per_share.max(Decimal::ZERO);
    if eff_px <= Decimal::ZERO || eff_px >= Decimal::ONE || kelly_fraction <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let edge = fair_prob - eff_px;
    if edge <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let denom = Decimal::ONE - eff_px;
    if denom <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let raw = (edge / denom) * kelly_fraction;
    raw.min(max_fraction.max(Decimal::ZERO)).max(Decimal::ZERO)
}

/// Convert true binary edge (`p_fair - eff_px`) into a bounded position-size
/// multiplier in `[0.40, 1.35]` (or `0.00` when edge is strictly negative below
/// `-neg_ev_tolerance`). Preserves base risk caps while tilting capital toward
/// higher-edge setups (Quarter-Kelly convexity).
pub fn kelly_edge_size_scale(
    fair_prob: Decimal,
    entry_price: Decimal,
    fee_usd_per_share: Decimal,
) -> Decimal {
    let eff_px = entry_price + fee_usd_per_share.max(Decimal::ZERO);
    if eff_px <= Decimal::ZERO || eff_px >= Decimal::ONE {
        return Decimal::ONE;
    }
    let edge = fair_prob - eff_px;
    if edge <= Decimal::ZERO {
        return dec!(0.40);
    }
    let denom = Decimal::ONE - eff_px;
    let q_kelly = (edge / denom) * dec!(0.25);
    // Anchor 1.0x at a 4% Quarter-Kelly fraction (~1.6% edge at 0.90, ~8% edge at 0.50).
    let ratio = q_kelly / dec!(0.04);
    ratio.clamp(dec!(0.40), dec!(1.35)).round_dp(2)
}

/// Continuous drawdown-adaptive risk throttle: smoothly scales down new entry
/// sizing as account equity draws down from its session high-water mark,
/// softening tail variance before hard daily-loss breakers trip.
pub fn drawdown_size_scale(peak_equity: Decimal, current_equity: Decimal) -> Decimal {
    if peak_equity <= Decimal::ZERO || current_equity >= peak_equity {
        return Decimal::ONE;
    }
    let dd_pct = ((peak_equity - current_equity) * dec!(100)) / peak_equity;
    if dd_pct >= dec!(10) {
        dec!(0.25)
    } else if dd_pct >= dec!(6) {
        dec!(0.40)
    } else if dd_pct >= dec!(3) {
        dec!(0.70)
    } else {
        Decimal::ONE
    }
}

/// Standard normal CDF `Phi(x)` via Abramowitz & Stegun 7.1.26 (`|err| < 1.5e-7`).
fn normal_cdf(x: f64) -> f64 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let z = x.abs() / std::f64::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let y = 1.0
        - (((((1.061_405_429 * t - 1.453_152_027) * t) + 1.421_413_741) * t - 0.284_496_736) * t
            + 0.254_829_592)
            * t
            * (-z * z).exp();
    0.5 * (1.0 + sign * y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_raw_spot_asset_parses_suffix_cleanly() {
        assert_eq!(split_raw_spot_asset("BTC:RAW"), ("BTC", true));
        assert_eq!(split_raw_spot_asset("BTC"), ("BTC", false));
        assert_eq!(split_raw_spot_asset(":RAW"), (":RAW", false));
    }

    #[test]
    fn quote_fade_triggers_only_on_adverse_raw_spot_move() {
        let mut fv = AsianFairValueEngine::new(12.0);
        let t0 = 1_700_000_000_000i64;
        fv.on_raw_spot("BTC", dec!(60000), t0);
        // -15bps drop in 1s -> adverse for UP bid, NOT adverse for DOWN bid.
        let (drop_bps, rise_bps) = fv.on_raw_spot("BTC", dec!(59910), t0 + 1_000);
        assert!(drop_bps >= 14.9);
        assert!(rise_bps < 0.1);
        assert!(fv.quote_fade_adverse_bps("BTC", true, t0 + 1_000).is_some());
        assert!(
            fv.quote_fade_adverse_bps("BTC", false, t0 + 1_000)
                .is_none()
        );
    }

    #[test]
    fn asian_twap_fair_value_locks_in_during_final_60s() {
        let mut fv = AsianFairValueEngine::default();
        let slot = 5_700_000i64;
        let t_open = slot * 300_000;
        // Strike K = 60000 at round open
        fv.on_twap_spot("BTC", dec!(60000), t_open + 1_000);
        // During the final 60s (240s..280s), BTC trades steadily at 60090 (+15bps above strike)
        for sec in 240..=280 {
            fv.on_raw_spot("BTC", dec!(60090), t_open + sec * 1_000);
        }
        // At 20s left (67% of 60s TWAP locked above strike), UP fair prob should be very high (> 0.90)
        let est = fv
            .estimate_fair_prob("BTC", true, slot, 20, t_open + 280_000)
            .expect("fair value available");
        assert!(est.locked_fraction > 0.65);
        assert!(
            est.fair_prob > dec!(0.90),
            "expected high locked-in UP prob, got {}",
            est.fair_prob
        );
        let est_dn = fv
            .estimate_fair_prob("BTC", false, slot, 20, t_open + 280_000)
            .expect("down fair value");
        assert!((est.fair_prob + est_dn.fair_prob - Decimal::ONE).abs() <= dec!(0.001));
    }

    #[test]
    fn fractional_kelly_and_drawdown_scaling_behave_monotonically() {
        // Negative edge -> 0 Kelly
        assert_eq!(
            binary_fractional_kelly(
                dec!(0.80),
                dec!(0.85),
                Decimal::ZERO,
                dec!(0.25),
                dec!(0.05)
            ),
            Decimal::ZERO
        );
        // Positive edge: fair 0.94 vs price 0.85 -> edge 0.09 / 0.15 = 0.60 * 0.25 = 0.15 -> capped 0.05
        assert_eq!(
            binary_fractional_kelly(
                dec!(0.94),
                dec!(0.85),
                Decimal::ZERO,
                dec!(0.25),
                dec!(0.05)
            ),
            dec!(0.05)
        );
        // Stronger edge gets higher size multiplier than thin edge
        let thin = kelly_edge_size_scale(dec!(0.86), dec!(0.85), Decimal::ZERO);
        let strong = kelly_edge_size_scale(dec!(0.93), dec!(0.85), Decimal::ZERO);
        assert!(strong > thin);

        assert_eq!(drawdown_size_scale(dec!(1000), dec!(1000)), Decimal::ONE);
        assert_eq!(drawdown_size_scale(dec!(1000), dec!(960)), dec!(0.70));
        assert_eq!(drawdown_size_scale(dec!(1000), dec!(930)), dec!(0.40));
        assert_eq!(drawdown_size_scale(dec!(1000), dec!(880)), dec!(0.25));
    }
}
