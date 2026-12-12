//! Fast-Slow Dual Spot Plane, Analytical Asian TWAP Binary Option Fair Value,
//! Fractional Kelly Sizing, and Drawdown-Adaptive Risk Scaling.
//!
//! Polymarket crypto Up/Down markets settle on the Chainlink 60-second TWAP
//! (`TWAP_60`). Separating the zero-lag raw CEX spot plane (`{ASSET}:RAW`)
//! from the 60-second settlement TWAP plane enables three institutional alpha
//! and execution advantages simultaneously:
//!
//! 1. **Zero-Lag Quote Fade (Cancel-on-Adverse-Spot)**: cancels resting passive
//!    Maker quotes within milliseconds when raw spot moves adversely
//!    (`>= quote_fade_bps` in `2s`), before slower binary orderbooks reprice.
//! 2. **Fat-Tailed Analytical Asian Binary Fair Value**: computes the closed-form
//!    Student-t (`df = 4`) probability `P(TWAP_T > K | elapsed_integral, S_t, sigma_t, tau)`
//!    using the time-weighted elapsed integral inside the final 60s TWAP lock-in
//!    window (`w = tau / 60`, `SD = w * S_t * sigma * sqrt(tau / 3)`), CEX-to-TWAP
//!    basis correction, continuous-time EWMA volatility, and multi-horizon strike
//!    provenance tracking.
//! 3. **Fractional Kelly & Drawdown Scaling**: scales order sizes proportionally
//!    to true expected edge `p_fair - (price + fee)` (returning `0` on non-positive
//!    edge) and smoothly throttles exposure during total-equity drawdowns before
//!    hard daily-loss breakers trip.

use rust_decimal::Decimal;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal_macros::dec;
use std::collections::{BTreeMap, HashMap, VecDeque};

/// Suffix identifying zero-lag raw CEX spot ticks emitted by the feed layer.
pub const RAW_SPOT_SUFFIX: &str = ":RAW";

/// Default adverse raw-spot move (bps over 2s) that triggers immediate Quote Fade
/// cancellation of resting passive Maker quotes.
pub const DEFAULT_QUOTE_FADE_BPS: f64 = 12.0;
const QUOTE_FADE_WINDOW_MS: i64 = 2_000;
const RAW_SPOT_FRESH_MS: i64 = 5_000;
const TWAP_BASIS_FRESH_MS: i64 = 15_000;
const FAST_BUCKET_MS: i64 = 100;
const MAX_FAST_BUCKETS: usize = 60;
const TWAP_WINDOW_SECS: f64 = 60.0;
/// Default Polymarket short-horizon binary round duration (seconds).
pub const DEFAULT_ROUND_SEC: i64 = 300;
/// Supported multi-horizon round durations tracked concurrently for strikes.
const TRACKED_ROUND_DURATIONS_SEC: [i64; 3] = [300, 900, 3_600];
/// Maximum elapsed time past a round open boundary during which a locally
/// observed tick may seed that round's strike price `K`. Booting mid-round
/// past this grace fails closed (`None`) instead of fabricating a wrong strike.
const MAX_STRIKE_CAPTURE_GRACE_MS: i64 = 15_000;
const MAX_STRIKES_PER_ASSET: usize = 16;

/// Volatility bounds (per sqrt-second; `sqrt(31_536_000) ~= 5615.69`):
/// - Floor `2.5e-5` (~14.0% annualized) prevents over-confident 0/1 probabilities.
/// - Default `1.0e-4` (~56.2% annualized crypto baseline) before warmup completes.
/// - Ceiling `2.5e-3` (~1404% annualized) caps outlier feed glitches.
const MIN_SIGMA_PER_SQRT_SEC: f64 = 2.5e-5;
const MAX_SIGMA_PER_SQRT_SEC: f64 = 2.5e-3;
const DEFAULT_SIGMA_PER_SQRT_SEC: f64 = 1.0e-4;
/// Continuous-time EWMA variance half-life (seconds).
const VOL_HALF_LIFE_SECS: f64 = 90.0;
const MIN_SIGMA_SAMPLES: u32 = 8;
/// Maximum smoothed CEX-vs-Chainlink basis adjustment (+/- 25 bps).
const MAX_BASIS_RATIO: f64 = 0.0025;
const BASIS_EWMA_ALPHA: f64 = 0.15;
/// Jump/kurtosis dispersion multiplier applied before Student-t (`df = 4`) CDF
/// so high-probability tails `[0.80, 0.99]` reflect leptokurtic crypto moves.
const STUDENT_T4_TAIL_SCALE: f64 = 1.15;

/// Parse an incoming spot asset symbol into `(base_asset, is_raw_cex)`.
pub fn split_raw_spot_asset(asset: &str) -> (&str, bool) {
    if let Some(base) = asset.strip_suffix(RAW_SPOT_SUFFIX)
        && !base.is_empty()
    {
        return (base, true);
    }
    (asset, false)
}

/// Provenance of a round's opening strike `K`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrikeProvenance {
    /// Captured from the authoritative Chainlink 60s TWAP stream near round open.
    OfficialTwap,
    /// Provisional fallback captured from raw CEX spot before the boundary TWAP arrived.
    FallbackRaw,
}

#[derive(Debug, Clone, Copy)]
struct StrikeRecord {
    price: f64,
    provenance: StrikeProvenance,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FairValueEstimate {
    /// Analytical fat-tailed fair win probability in `[0.005, 0.995]`.
    pub fair_prob: Decimal,
    /// Expected terminal 60s TWAP at round settlement.
    pub expected_twap: f64,
    /// Round-open strike price `K`.
    pub strike: f64,
    /// Online realized volatility per sqrt-second.
    pub sigma_sec: f64,
    /// Fraction of the terminal 60s settlement TWAP already locked in `[0.0, 1.0]`.
    pub locked_fraction: f64,
    /// True when the strike `K` came from the authoritative TWAP boundary feed.
    pub strike_official: bool,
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
    /// Smoothed relative basis `(twap - raw) / raw` clamped to `[-25bp, +25bp]`.
    basis_ewma: f64,
    /// Captured strikes keyed by `(round_duration_sec, slot_index)`.
    strikes: BTreeMap<(i64, i64), StrikeRecord>,
    /// Time-stamped `(ts_ms, price)` points over the last 65s for time-weighted integral.
    integral_ring: VecDeque<(i64, f64)>,
    /// Continuous-time EWMA variance per second (`sigma_sec^2`).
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
            basis_ewma: 0.0,
            strikes: BTreeMap::new(),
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
                // Do not floor zero-return ticks upward before EWMA accumulation;
                // cap only the upper outlier bound and clamp `sigma_sec()` at read time.
                let max_v = MAX_SIGMA_PER_SQRT_SEC * MAX_SIGMA_PER_SQRT_SEC;
                let inst_var_per_sec = ((log_ret * log_ret) / dt_sec).min(max_v);
                let decay = (-dt_sec * std::f64::consts::LN_2 / VOL_HALF_LIFE_SECS).exp();
                self.ewma_var_per_sec =
                    decay * self.ewma_var_per_sec + (1.0 - decay) * inst_var_per_sec;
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

    fn update_basis(&mut self, now_ms: i64) {
        if let (Some(raw), Some(twap)) = (self.last_raw_price, self.last_twap_price)
            && raw > 0.0
            && twap > 0.0
            && now_ms.saturating_sub(self.last_raw_ts_ms) <= RAW_SPOT_FRESH_MS
            && now_ms.saturating_sub(self.last_twap_ts_ms) <= TWAP_BASIS_FRESH_MS
        {
            let raw_basis = ((twap - raw) / raw).clamp(-MAX_BASIS_RATIO, MAX_BASIS_RATIO);
            self.basis_ewma =
                (1.0 - BASIS_EWMA_ALPHA) * self.basis_ewma + BASIS_EWMA_ALPHA * raw_basis;
        }
    }

    fn record_strike_if_near_open(
        &mut self,
        price: f64,
        now_ms: i64,
        provenance: StrikeProvenance,
    ) {
        if price <= 0.0 || now_ms <= 0 {
            return;
        }
        for dur_sec in TRACKED_ROUND_DURATIONS_SEC {
            let dur_ms = dur_sec * 1_000;
            let slot = now_ms / dur_ms;
            let slot_open_ms = slot * dur_ms;
            let elapsed_ms = now_ms.saturating_sub(slot_open_ms);
            if elapsed_ms > MAX_STRIKE_CAPTURE_GRACE_MS {
                continue;
            }
            let key = (dur_sec, slot);
            match self.strikes.get(&key).copied() {
                None => {
                    self.strikes.insert(key, StrikeRecord { price, provenance });
                }
                Some(existing)
                    if existing.provenance == StrikeProvenance::FallbackRaw
                        && provenance == StrikeProvenance::OfficialTwap =>
                {
                    // Authoritative boundary TWAP overwrites provisional raw fallback.
                    self.strikes.insert(key, StrikeRecord { price, provenance });
                }
                Some(_) => {}
            }
        }
        while self.strikes.len() > MAX_STRIKES_PER_ASSET {
            if let Some(oldest_key) = self
                .strikes
                .keys()
                .min_by_key(|(dur, slot)| dur.saturating_mul(*slot))
                .copied()
            {
                self.strikes.remove(&oldest_key);
            } else {
                break;
            }
        }
    }

    fn lookup_strike(
        &self,
        round_duration_sec: i64,
        round_slot: i64,
        now_ms: i64,
    ) -> Option<StrikeRecord> {
        let dur_sec = if round_duration_sec > 0 {
            round_duration_sec
        } else {
            DEFAULT_ROUND_SEC
        };
        let dur_ms = dur_sec.saturating_mul(1_000);
        let slot_idx = if round_slot <= 0 {
            now_ms / dur_ms
        } else if round_slot >= 1_000_000_000 {
            // Unix-seconds start timestamp -> convert to integer slot index.
            round_slot / dur_sec
        } else {
            round_slot
        };
        self.strikes.get(&(dur_sec, slot_idx)).copied()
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
            last.0 = now_ms;
            last.1 = price;
        }
        let cutoff = now_ms.saturating_sub(65_000);
        while self.integral_ring.front().is_some_and(|(t, _)| *t < cutoff) {
            self.integral_ring.pop_front();
        }
    }

    /// Time-weighted trapezoidal mean over `[since_ms, now_ms]` so irregular tick
    /// spacing or brief WS pauses cannot skew the elapsed 60s TWAP integral.
    fn time_weighted_mean(&self, since_ms: i64, now_ms: i64) -> Option<f64> {
        if now_ms <= since_ms {
            return None;
        }
        let mut pts: Vec<(i64, f64)> = Vec::new();
        let mut prior: Option<(i64, f64)> = None;
        for &(t, p) in &self.integral_ring {
            if p <= 0.0 {
                continue;
            }
            if t < since_ms {
                prior = Some((t, p));
            } else if t <= now_ms {
                pts.push((t, p));
            }
        }
        if pts.is_empty() {
            return prior.map(|(_, p)| p);
        }
        let mut weighted_sum = 0.0;
        let mut total_dt = 0.0;
        // Anchor left edge at `since_ms` using prior sample (or first in-window sample).
        let (mut prev_t, mut prev_p) = match prior {
            Some((_, p)) => (since_ms, p),
            None => (since_ms, pts[0].1),
        };
        for (t, p) in pts {
            let dt = (t - prev_t).max(0) as f64;
            if dt > 0.0 {
                weighted_sum += 0.5 * (prev_p + p) * dt;
                total_dt += dt;
            }
            prev_t = t;
            prev_p = p;
        }
        let tail_dt = (now_ms - prev_t).max(0) as f64;
        if tail_dt > 0.0 {
            weighted_sum += prev_p * tail_dt;
            total_dt += tail_dt;
        }
        if total_dt > 0.0 {
            Some(weighted_sum / total_dt)
        } else {
            Some(prev_p)
        }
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

/// Online Fast-Slow Spot Plane & Fat-Tailed Asian TWAP Binary Fair Value Engine.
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

    /// Explicitly seed an authoritative round-open strike `K` (e.g. fetched from
    /// Chainlink / PolyBolt round history on boot).
    pub fn seed_official_strike(
        &mut self,
        asset: &str,
        round_duration_sec: i64,
        round_slot: i64,
        strike: Decimal,
    ) {
        let Some(px) = strike.to_f64() else {
            return;
        };
        if !px.is_finite() || px <= 0.0 || round_duration_sec <= 0 || round_slot <= 0 {
            return;
        }
        let key = asset.trim().to_ascii_uppercase();
        if key.is_empty() {
            return;
        }
        let slot_idx = if round_slot >= 1_000_000_000 {
            round_slot / round_duration_sec
        } else {
            round_slot
        };
        let st = self.assets.entry(key).or_default();
        st.strikes.insert(
            (round_duration_sec, slot_idx),
            StrikeRecord {
                price: px,
                provenance: StrikeProvenance::OfficialTwap,
            },
        );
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
        st.update_basis(now_ms);
        let adj_px = px * (1.0 + st.basis_ewma);
        st.push_integral_sample(adj_px, now_ms);

        // Provisional fallback strike near round open; overwritten once boundary TWAP arrives.
        st.record_strike_if_near_open(adj_px, now_ms, StrikeProvenance::FallbackRaw);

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
        st.update_basis(now_ms);
        if st.last_raw_ts_ms == 0 || now_ms.saturating_sub(st.last_raw_ts_ms) > RAW_SPOT_FRESH_MS {
            st.update_ewma_vol(px, now_ms);
            st.push_integral_sample(px, now_ms);
        }
        st.record_strike_if_near_open(px, now_ms, StrikeProvenance::OfficialTwap);
    }

    /// True if a zero-lag raw CEX tick arrived for `asset` within `5s`.
    pub fn has_fresh_raw_spot(&self, asset: &str, now_ms: i64) -> bool {
        let key = asset.trim().to_ascii_uppercase();
        self.assets.get(&key).is_some_and(|st| {
            st.last_raw_ts_ms > 0 && now_ms.saturating_sub(st.last_raw_ts_ms) <= RAW_SPOT_FRESH_MS
        })
    }

    /// Returns whether Quote Fade should immediately cancel a resting passive
    /// Maker quote on `(asset, is_up)` given trailing 2s adverse raw spot move.
    pub fn quote_fade_adverse_bps(&self, asset: &str, is_up: bool, now_ms: i64) -> Option<f64> {
        self.quote_fade_adverse_bps_with_threshold(asset, is_up, self.quote_fade_bps, now_ms)
    }

    /// Evaluates 2-second adverse raw-spot move against a custom threshold (bps).
    /// Allows tighter adverse-selection cancellation on high-price favorite makers
    /// and fresh unpaired pair bids without changing the default `12 bps` threshold.
    pub fn quote_fade_adverse_bps_with_threshold(
        &self,
        asset: &str,
        is_up: bool,
        threshold_bps: f64,
        now_ms: i64,
    ) -> Option<f64> {
        if threshold_bps <= 0.0 {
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
        (adverse >= threshold_bps).then_some(adverse)
    }

    /// Analytical fat-tailed fair win probability for a default 5m binary Up/Down
    /// contract settling on the terminal 60-second TWAP.
    pub fn estimate_fair_prob(
        &self,
        asset: &str,
        is_up: bool,
        round_slot: i64,
        time_left_sec: i64,
        now_ms: i64,
    ) -> Option<FairValueEstimate> {
        self.estimate_fair_prob_for_duration(
            asset,
            is_up,
            round_slot,
            DEFAULT_ROUND_SEC,
            time_left_sec,
            now_ms,
        )
    }

    /// Analytical fat-tailed fair win probability parameterized by `round_duration_sec`
    /// (`300` for 5m, `900` for 15m, `3600` for 1h). Fails closed (`None`) if no
    /// valid round-open strike was observed for that `(asset, duration, slot)`.
    pub fn estimate_fair_prob_for_duration(
        &self,
        asset: &str,
        is_up: bool,
        round_slot: i64,
        round_duration_sec: i64,
        time_left_sec: i64,
        now_ms: i64,
    ) -> Option<FairValueEstimate> {
        let dur_sec = if round_duration_sec > 0 {
            round_duration_sec
        } else {
            DEFAULT_ROUND_SEC
        };
        if time_left_sec <= 0 || time_left_sec > dur_sec {
            return None;
        }
        let key = asset.trim().to_ascii_uppercase();
        let st = self.assets.get(&key)?;
        let strike_rec = st.lookup_strike(dur_sec, round_slot, now_ms)?;
        let strike = strike_rec.price;
        if strike <= 0.0 {
            return None;
        }
        let spot_now = if st.last_raw_ts_ms > 0
            && now_ms.saturating_sub(st.last_raw_ts_ms) <= RAW_SPOT_FRESH_MS
        {
            st.last_raw_price? * (1.0 + st.basis_ewma)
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
            let since_ms = now_ms.saturating_sub(elapsed_ms.max(1_000));
            let past_mean = st
                .time_weighted_mean(since_ms, now_ms)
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
            student_t4_cdf(z / STUDENT_T4_TAIL_SCALE).clamp(0.005, 0.995)
        };
        let p_dir = if is_up { p_up } else { 1.0 - p_up };
        let fair_prob = Decimal::from_f64(p_dir)?.round_dp(4);
        Some(FairValueEstimate {
            fair_prob,
            expected_twap,
            strike,
            sigma_sec: sigma,
            locked_fraction,
            strike_official: strike_rec.provenance == StrikeProvenance::OfficialTwap,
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
/// multiplier in `[0.40, 1.35]` when edge is positive, or `0.00` when edge is
/// non-positive (`edge <= 0`), eliminating negative-EV sizing leakage.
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
        return Decimal::ZERO;
    }
    let denom = Decimal::ONE - eff_px;
    let q_kelly = (edge / denom) * dec!(0.25);
    // Anchor 1.0x at a 4% Quarter-Kelly fraction (~1.6% edge at 0.90, ~8% edge at 0.50).
    let ratio = q_kelly / dec!(0.04);
    ratio.clamp(dec!(0.40), dec!(1.35)).round_dp(2)
}

/// Continuous drawdown-adaptive risk throttle: smoothly scales down new entry
/// sizing as total account equity draws down from its session high-water mark,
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

/// Closed-form Student-t CDF with `df = 4` degrees of freedom:
/// `F_4(x) = 0.5 + (x / (2 * sqrt(x^2 + 4))) * (1 + 2 / (x^2 + 4))`.
/// Exact to machine precision, strictly symmetric (`F(-x) = 1 - F(x)`), and
/// properly captures leptokurtic tail risk in short-horizon crypto returns.
fn student_t4_cdf(x: f64) -> f64 {
    let denom = x * x + 4.0;
    let term = (x / (2.0 * denom.sqrt())) * (1.0 + 2.0 / denom);
    (0.5 + term).clamp(0.0, 1.0)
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
        assert!(est.strike_official);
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
    fn official_twap_overwrites_raw_fallback_strike_and_midround_boot_fails_closed() {
        let mut fv = AsianFairValueEngine::default();
        let slot = 5_700_000i64;
        let t_open = slot * 300_000;
        // 10Hz raw spot arrives first at +100ms with a displaced price.
        fv.on_raw_spot("BTC", dec!(60050), t_open + 100);
        let prov = fv
            .estimate_fair_prob("BTC", true, slot, 298, t_open + 2_000)
            .expect("provisional strike available");
        assert!(!prov.strike_official);
        assert!((prov.strike - 60_050.0).abs() < 1e-6);

        // Authoritative boundary TWAP arrives at +2s -> overwrites provisional strike.
        fv.on_twap_spot("BTC", dec!(60000), t_open + 2_000);
        let official = fv
            .estimate_fair_prob("BTC", true, slot, 297, t_open + 3_000)
            .expect("official strike available");
        assert!(official.strike_official);
        assert!((official.strike - 60_000.0).abs() < 1e-6);

        // Booting mid-round (+90s past open) for an unseen asset fails closed (`None`).
        fv.on_twap_spot("ETH", dec!(3000), t_open + 90_000);
        assert!(
            fv.estimate_fair_prob("ETH", true, slot, 210, t_open + 90_000)
                .is_none(),
            "mid-round boot must not fabricate an open strike"
        );
    }

    #[test]
    fn multi_horizon_15m_round_pricing_works_and_student_t4_has_fatter_tails() {
        let mut fv = AsianFairValueEngine::default();
        let slot_15m = 1_900_000i64;
        let t_open = slot_15m * 900_000;
        fv.on_twap_spot("BTC", dec!(60000), t_open + 1_000);
        fv.on_raw_spot("BTC", dec!(60120), t_open + 300_000);
        let est = fv
            .estimate_fair_prob_for_duration("BTC", true, slot_15m, 900, 600, t_open + 300_000)
            .expect("15m fair value should be priced");
        assert!(est.strike_official);
        assert!(est.fair_prob > dec!(0.50) && est.fair_prob < dec!(0.99));

        // Verify Student-t4 fat-tail discipline: at z=2.5, Gaussian would be ~0.9938,
        // whereas scaled Student-t4 stays conservatively below 0.975.
        let p_t4 = student_t4_cdf(2.5 / STUDENT_T4_TAIL_SCALE);
        assert!(
            p_t4 < 0.975 && p_t4 > 0.93,
            "expected fat-tailed probability in (0.93, 0.975), got {p_t4}"
        );
        assert!((student_t4_cdf(0.0) - 0.5).abs() < 1e-12);
        assert!((student_t4_cdf(2.0) + student_t4_cdf(-2.0) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn fractional_kelly_and_drawdown_scaling_behave_monotonically() {
        // Negative or zero edge -> 0 Kelly and 0 Kelly size scale (no negative-EV leakage)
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
        assert_eq!(
            kelly_edge_size_scale(dec!(0.84), dec!(0.85), Decimal::ZERO),
            Decimal::ZERO
        );
        assert_eq!(
            kelly_edge_size_scale(dec!(0.85), dec!(0.85), Decimal::ZERO),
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
        // Stronger edge gets higher size multiplier than thin edge, and exceeds 1.0x up to 1.35x
        let thin = kelly_edge_size_scale(dec!(0.86), dec!(0.85), Decimal::ZERO);
        let strong = kelly_edge_size_scale(dec!(0.93), dec!(0.85), Decimal::ZERO);
        assert!(thin >= dec!(0.40));
        assert!(strong > Decimal::ONE && strong <= dec!(1.35));
        assert!(strong > thin);

        assert_eq!(drawdown_size_scale(dec!(1000), dec!(1000)), Decimal::ONE);
        assert_eq!(drawdown_size_scale(dec!(1000), dec!(960)), dec!(0.70));
        assert_eq!(drawdown_size_scale(dec!(1000), dec!(930)), dec!(0.40));
        assert_eq!(drawdown_size_scale(dec!(1000), dec!(880)), dec!(0.25));
    }
}
