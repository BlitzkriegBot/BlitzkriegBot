//! Shared helpers for native Rust dual-track implementations of canonical 5m
//! strategies. Every calculation, window boundary, retention rule, and price
//! rounding formula matches the corresponding Lua strategy line-for-line.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use arc_swap::ArcSwap;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

use crate::model::{CryptoMarket, SignalDirection};
use crate::signal::TradeSignal;
use crate::strategies::{BookSummary, HeldPosition, StrategyCtx, StrategyExitIntent};
use strategy_logic::params::StrategyParams;

/// Exact Lua `math.floor(x * 100.0 + 0.5) / 100.0` clamped to `[0.01, 0.99]`.
#[inline]
pub fn round_cent_f64(px: f64) -> f64 {
    (px * 100.0 + 0.5).floor() / 100.0
}

/// Convert rounded cents (`0.01..=0.99`) to exact `Decimal` without string parsing.
#[inline]
pub fn clamped_cent_decimal(px: f64) -> Decimal {
    let clamped = px.clamp(0.01, 0.99);
    let cents = (clamped * 100.0 + 0.5).floor() as i64;
    Decimal::new(cents.clamp(1, 99), 2)
}

/// Exact Lua `marketable_taker_px(ba, px_max, slip_ticks)`.
#[inline]
pub fn marketable_taker_px_dec(ba: f64, px_max: f64, slip_ticks: i64) -> Decimal {
    let ceil_c = (ba * 100.0 - 1e-9).ceil() / 100.0;
    let ticks = slip_ticks.clamp(0, 5) as f64;
    let mut lim = ceil_c + ticks * 0.01;
    if lim > px_max {
        lim = px_max;
    }
    clamped_cent_decimal(lim)
}

/// Exact Lua `strict_taker_px(ask, max_px, slip_ticks)`.
#[inline]
pub fn strict_taker_px_dec(ask: f64, max_px: f64, slip_ticks: i64) -> Decimal {
    let cap = max_px.min(0.99);
    let p = cap.min(ask + 0.01 * (slip_ticks.max(0) as f64));
    clamped_cent_decimal(p)
}

#[inline]
pub fn norm_cdf(mut x: f64) -> f64 {
    let sign = if x < 0.0 {
        x = -x;
        -1.0
    } else {
        1.0
    };
    let t = 1.0 / (1.0 + 0.2316419 * x);
    let poly = t
        * (0.319381530
            + t * (-0.356563782 + t * (1.781477937 + t * (-1.821255978 + t * 1.330274429))));
    let pdf = 0.3989422804014327 * (-0.5 * x * x).exp();
    let cdf = 1.0 - pdf * poly;
    if sign > 0.0 { cdf } else { 1.0 - cdf }
}

#[inline]
pub fn pm_taker_fee(p: f64) -> f64 {
    0.07 * p * (1.0 - p)
}

#[inline]
pub fn bs_fair_prob(signed_sop_bps: f64, v60_range_bps: f64, tl_sec: f64) -> f64 {
    if tl_sec <= 0.0 {
        return if signed_sop_bps > 0.0 { 1.0 } else { 0.0 };
    }
    let sigma_1m = (v60_range_bps / 1.67).max(3.0);
    let sigma_rem = sigma_1m * (tl_sec / 60.0).sqrt();
    norm_cdf(signed_sop_bps / sigma_rem.max(1e-6))
}

/// Asset allow-list parsed from comma-separated `assets` tunable.
#[derive(Debug, Clone)]
pub struct AssetFilter {
    allow_all: bool,
    allowed: Vec<String>,
}

impl AssetFilter {
    pub fn from_csv(csv: &str, star_is_all: bool) -> Self {
        let trimmed = csv.trim();
        if trimmed.is_empty() {
            return Self {
                allow_all: false,
                allowed: Vec::new(),
            };
        }
        let mut allow_all = false;
        let mut allowed = Vec::new();
        for part in trimmed.split(',') {
            let clean = part.trim().to_ascii_uppercase();
            if clean == "ALL" || (star_is_all && clean == "*") {
                allow_all = true;
            } else if !clean.is_empty() && !allowed.contains(&clean) {
                allowed.push(clean);
            }
        }
        Self { allow_all, allowed }
    }

    #[inline]
    pub fn allows(&self, asset: &str) -> bool {
        if self.allow_all {
            return true;
        }
        self.allowed.iter().any(|a| a.eq_ignore_ascii_case(asset))
    }
}

/// Parameter bag combining manifest defaults, `--backtest-knob` string
/// overrides, and optional lock-free `ParamRegistry` hot-param overlay.
#[derive(Debug)]
pub struct ParamBag {
    defaults: HashMap<String, String>,
    cell: Option<Arc<ArcSwap<StrategyParams>>>,
    last_ptr: Option<usize>,
    dirty: bool,
    effective: HashMap<String, String>,
    f64_cache: HashMap<String, f64>,
    string_names: Vec<String>,
    knob_specs: Vec<strategy_logic::params::KnobSpec>,
}

impl ParamBag {
    pub fn new(defaults: HashMap<String, String>, string_names: Vec<String>) -> Self {
        let mut f64_cache = HashMap::with_capacity(defaults.len());
        for (k, v) in &defaults {
            if let Ok(n) = v.trim().parse::<f64>() {
                f64_cache.insert(k.clone(), n);
            }
        }
        let effective = defaults.clone();
        Self {
            defaults,
            cell: None,
            last_ptr: None,
            dirty: false,
            effective,
            f64_cache,
            string_names,
            knob_specs: Vec::new(),
        }
    }

    pub fn with_knob_specs(mut self, specs: Vec<strategy_logic::params::KnobSpec>) -> Self {
        self.knob_specs = specs;
        self
    }

    pub fn evolvable_knobs(&self) -> Vec<strategy_logic::params::KnobSpec> {
        self.knob_specs.clone()
    }

    pub fn set_hot_params(&mut self, cell: Option<Arc<ArcSwap<StrategyParams>>>) {
        self.cell = cell;
        self.last_ptr = None;
        self.dirty = true;
    }

    pub fn set_string_params(&mut self, overrides: &[(String, String)]) {
        for (k, v) in overrides {
            self.defaults.insert(k.clone(), v.clone());
        }
        self.dirty = true;
    }

    pub fn string_tunable_names(&self) -> Vec<String> {
        self.string_names.clone()
    }

    pub fn input_revision(&self) -> u64 {
        self.cell
            .as_ref()
            .map(|c| Arc::as_ptr(&c.load_full()) as usize as u64)
            .unwrap_or(0)
    }

    /// Refresh cached effective params if dirty or hot-param pointer changed.
    /// Returns `true` if any param changed.
    pub fn sync(&mut self) -> bool {
        let changed = match &self.cell {
            Some(c) => {
                let loaded = c.load();
                let ptr = Arc::as_ptr(&*loaded) as usize;
                if self.dirty || self.last_ptr != Some(ptr) {
                    self.last_ptr = Some(ptr);
                    self.dirty = false;
                    self.effective.clear();
                    for (k, v) in &self.defaults {
                        self.effective.insert(k.clone(), v.clone());
                    }
                    for (k, v) in loaded.iter() {
                        self.effective.insert(k.to_string(), v.to_string());
                    }
                    true
                } else {
                    false
                }
            }
            None if self.dirty => {
                self.dirty = false;
                self.effective.clear();
                for (k, v) in &self.defaults {
                    self.effective.insert(k.clone(), v.clone());
                }
                true
            }
            None => false,
        };
        if changed {
            self.f64_cache.clear();
            for (k, v) in &self.effective {
                if let Ok(n) = v.trim().parse::<f64>() {
                    self.f64_cache.insert(k.clone(), n);
                }
            }
        }
        changed
    }

    #[inline]
    pub fn num(&self, key: &str, fallback: f64) -> f64 {
        self.f64_cache.get(key).copied().unwrap_or(fallback)
    }

    #[inline]
    pub fn int_round(&self, key: &str, fallback: i64) -> i64 {
        match self.f64_cache.get(key) {
            Some(v) => (v + 0.5).floor() as i64,
            None => fallback,
        }
    }

    #[inline]
    pub fn int_floor(&self, key: &str, fallback: i64) -> i64 {
        match self.f64_cache.get(key) {
            Some(v) => v.floor() as i64,
            None => fallback,
        }
    }

    #[inline]
    pub fn str_or<'a>(&'a self, key: &str, fallback: &'a str) -> &'a str {
        match self.effective.get(key) {
            Some(s) if !s.is_empty() => s.as_str(),
            _ => fallback,
        }
    }

    #[inline]
    pub fn dec(&self, key: &str, fallback: Decimal) -> Decimal {
        self.effective
            .get(key)
            .and_then(|s| Decimal::from_str_exact(s.trim()).ok())
            .unwrap_or(fallback)
    }
}

/// Live spot feed mirror tracking exact latest `(price, ts_ms)` and freshness
/// budget, identical to `BkState::spots` + `bk.spot(sym)`.
///
/// Split into dedicated `raw` (`"{asset}:RAW"`) and `base` (`"{asset}"`) maps
/// so hot-path lookups never allocate a temporary `"{asset}:RAW"` `String`.
#[derive(Debug, Default)]
pub struct SpotFeed {
    raw: HashMap<String, (f64, i64)>,
    base: HashMap<String, (f64, i64)>,
    raw_dec: HashMap<String, (Decimal, i64)>,
    base_dec: HashMap<String, (Decimal, i64)>,
    freshness_max_ms: Option<i64>,
}

impl SpotFeed {
    #[inline]
    pub fn on_spot(&mut self, asset: &str, price: Decimal, ts_ms: i64) {
        let f = price.to_f64().unwrap_or(0.0);
        let (f_map, d_map, key) = match asset.strip_suffix(":RAW") {
            Some(base_key) => (&mut self.raw, &mut self.raw_dec, base_key),
            None => (&mut self.base, &mut self.base_dec, asset),
        };
        if let Some(slot) = f_map.get_mut(key) {
            *slot = (f, ts_ms);
        } else {
            f_map.insert(key.to_string(), (f, ts_ms));
        }
        if let Some(slot) = d_map.get_mut(key) {
            *slot = (price, ts_ms);
        } else {
            d_map.insert(key.to_string(), (price, ts_ms));
        }
    }

    pub fn set_freshness_max_ms(&mut self, max_ms: Option<i64>) {
        self.freshness_max_ms = max_ms;
    }

    #[inline]
    pub fn read_raw_or_base(&self, asset: &str, now_ms: i64) -> Option<f64> {
        let check = |(p, ts): (f64, i64)| -> Option<f64> {
            if p <= 0.0 {
                return None;
            }
            if let Some(max_ms) = self.freshness_max_ms
                && now_ms.saturating_sub(ts) > max_ms
            {
                return None;
            }
            Some(p)
        };
        if let Some(pair) = self.raw.get(asset).copied()
            && let Some(p) = check(pair)
        {
            return Some(p);
        }
        self.base.get(asset).copied().and_then(check)
    }

    #[inline]
    pub fn read_raw_or_base_dec(&self, asset: &str, now_ms: i64) -> Option<Decimal> {
        let check = |(p, ts): (Decimal, i64)| -> Option<Decimal> {
            if p <= Decimal::ZERO {
                return None;
            }
            if let Some(max_ms) = self.freshness_max_ms
                && now_ms.saturating_sub(ts) > max_ms
            {
                return None;
            }
            Some(p)
        };
        if let Some(pair) = self.raw_dec.get(asset).copied()
            && let Some(p) = check(pair)
        {
            return Some(p);
        }
        self.base_dec.get(asset).copied().and_then(check)
    }
}

/// Zero-allocation uppercase helper for asset symbols (borrows when already
/// ASCII uppercase, which is true for all canonical venue symbols).
#[inline]
pub fn asset_upper_cow(asset: &str) -> std::borrow::Cow<'_, str> {
    if asset.bytes().all(|b| !b.is_ascii_lowercase()) {
        std::borrow::Cow::Borrowed(asset)
    } else {
        std::borrow::Cow::Owned(asset.to_ascii_uppercase())
    }
}

/// Per-asset spot history matching the exact Lua sampling/retention modes.
#[derive(Debug, Clone, Copy)]
pub enum SpotRetention {
    /// Sample >= `min_dt_ms`, drop oldest when `len > max_len`, update tail in place when within window.
    MaxLenUpdateTail { min_dt_ms: i64, max_len: usize },
    /// Sample >= `min_dt_ms`, drop oldest while `len > 2 && front.t < now_ms - cutoff_ms`, update tail in place.
    CutoffUpdateTail { min_dt_ms: i64, cutoff_ms: i64 },
    /// Sample >= `min_dt_ms`, drop oldest while `len > 2 && front.t < now_ms - cutoff_ms`, do NOT update tail.
    CutoffNoUpdateTail { min_dt_ms: i64, cutoff_ms: i64 },
    /// Sample >= `min_dt_ms`, drop oldest while `len > 1 && now_ms - front.t > cutoff_ms`, do NOT update tail.
    AgeNoUpdateTail { min_dt_ms: i64, cutoff_ms: i64 },
}

#[derive(Debug, Default)]
pub struct SpotHistory {
    pub open: HashMap<String, f64>,
    pub hist: HashMap<String, VecDeque<(i64, f64)>>,
}

impl SpotHistory {
    pub fn reset_round(&mut self) {
        self.open.clear();
    }

    pub fn record(&mut self, asset: &str, sp: f64, now_ms: i64, mode: SpotRetention) {
        if sp <= 0.0 || now_ms <= 0 {
            return;
        }
        if !self.open.contains_key(asset) {
            self.open.insert(asset.to_string(), sp);
        }
        let h = match self.hist.get_mut(asset) {
            Some(v) => v,
            None => self.hist.entry(asset.to_string()).or_default(),
        };
        match mode {
            SpotRetention::MaxLenUpdateTail { min_dt_ms, max_len } => {
                if h.is_empty() || (now_ms - h.back().unwrap().0) >= min_dt_ms {
                    h.push_back((now_ms, sp));
                    if h.len() > max_len {
                        h.pop_front();
                    }
                } else {
                    h.back_mut().unwrap().1 = sp;
                }
            }
            SpotRetention::CutoffUpdateTail {
                min_dt_ms,
                cutoff_ms,
            } => {
                if h.is_empty() || (now_ms - h.back().unwrap().0) >= min_dt_ms {
                    h.push_back((now_ms, sp));
                    let cutoff = now_ms - cutoff_ms;
                    while h.len() > 2 && h.front().unwrap().0 < cutoff {
                        h.pop_front();
                    }
                } else {
                    h.back_mut().unwrap().1 = sp;
                }
            }
            SpotRetention::CutoffNoUpdateTail {
                min_dt_ms,
                cutoff_ms,
            } => {
                if h.is_empty() || (now_ms - h.back().unwrap().0) >= min_dt_ms {
                    h.push_back((now_ms, sp));
                    let cutoff = now_ms - cutoff_ms;
                    while h.len() > 2 && h.front().unwrap().0 < cutoff {
                        h.pop_front();
                    }
                }
            }
            SpotRetention::AgeNoUpdateTail {
                min_dt_ms,
                cutoff_ms,
            } => {
                if h.is_empty() || (now_ms - h.back().unwrap().0) >= min_dt_ms {
                    h.push_back((now_ms, sp));
                    while h.len() > 1 && (now_ms - h.front().unwrap().0) > cutoff_ms {
                        h.pop_front();
                    }
                }
            }
        }
    }

    #[inline]
    pub fn from_open_bps(&self, asset: &str) -> Option<f64> {
        let &op = self.open.get(asset)?;
        if op <= 0.0 {
            return None;
        }
        let cur = self.hist.get(asset)?.back()?.1;
        if cur <= 0.0 {
            return None;
        }
        Some(((cur - op) / op) * 10_000.0)
    }

    #[inline]
    pub fn open_ret_bps(&self, asset: &str, cur_sp: f64) -> Option<f64> {
        let &op = self.open.get(asset)?;
        if op <= 0.0 || cur_sp <= 0.0 {
            return None;
        }
        Some(((cur_sp - op) / op) * 10_000.0)
    }

    #[inline]
    pub fn ret_bps_default0(&self, asset: &str, now_ms: i64, win_ms: i64) -> f64 {
        let Some(h) = self.hist.get(asset) else {
            return 0.0;
        };
        if h.len() < 2 {
            return 0.0;
        }
        let cur = h.back().unwrap().1;
        let mut reference = h.front().unwrap().1;
        for &(t, p) in h.iter().rev() {
            if (now_ms - t) >= win_ms {
                reference = p;
                break;
            }
        }
        if reference <= 0.0 || cur <= 0.0 {
            return 0.0;
        }
        ((cur - reference) / reference) * 10_000.0
    }

    #[inline]
    pub fn ret_bps_for_cur(&self, asset: &str, cur_sp: f64, now_ms: i64, win_ms: i64) -> f64 {
        let Some(h) = self.hist.get(asset) else {
            return 0.0;
        };
        if h.len() < 2 || cur_sp <= 0.0 {
            return 0.0;
        }
        let mut reference = h.front().unwrap().1;
        for &(t, p) in h.iter().rev() {
            if (now_ms - t) >= win_ms {
                reference = p;
                break;
            }
        }
        if reference <= 0.0 {
            return 0.0;
        }
        ((cur_sp - reference) / reference) * 10_000.0
    }

    #[inline]
    pub fn ret_bps_fallback_60pct(&self, asset: &str, now_ms: i64, win_ms: i64) -> Option<f64> {
        let h = self.hist.get(asset)?;
        if h.len() < 2 {
            return None;
        }
        let cur = h.back().unwrap().1;
        let mut reference = None;
        for &(t, p) in h.iter().rev() {
            if (now_ms - t) >= win_ms {
                reference = Some(p);
                break;
            }
        }
        let reference = match reference {
            Some(r) => r,
            None => {
                if (now_ms - h.front().unwrap().0) as f64 >= (win_ms as f64) * 0.6 {
                    h.front().unwrap().1
                } else {
                    return None;
                }
            }
        };
        if reference <= 0.0 || cur <= 0.0 {
            return None;
        }
        Some(((cur - reference) / reference) * 10_000.0)
    }

    #[inline]
    pub fn spot_at(&self, asset: &str, target_ms: i64, max_stale_ms: i64) -> Option<f64> {
        let h = self.hist.get(asset)?;
        for &(t, p) in h.iter().rev() {
            if t <= target_ms {
                if (target_ms - t) > max_stale_ms {
                    return None;
                }
                return Some(p);
            }
        }
        None
    }

    #[inline]
    pub fn ret_bps_stale(&self, asset: &str, now_ms: i64, win_ms: i64) -> Option<f64> {
        let h = self.hist.get(asset)?;
        if h.len() < 2 {
            return None;
        }
        let cur = h.back().unwrap().1;
        let prev = self.spot_at(asset, now_ms - win_ms, 25_000)?;
        if prev <= 0.0 {
            return None;
        }
        Some(((cur - prev) / prev) * 10_000.0)
    }

    #[inline]
    pub fn vol_range_bps(&self, asset: &str, now_ms: i64, win_ms: i64) -> f64 {
        let Some(h) = self.hist.get(asset) else {
            return 0.0;
        };
        if h.len() < 2 {
            return 0.0;
        }
        let cutoff = now_ms - win_ms;
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let mut found = false;
        for &(t, p) in h {
            if t >= cutoff && p > 0.0 {
                lo = lo.min(p);
                hi = hi.max(p);
                found = true;
            }
        }
        if !found || lo <= 0.0 {
            return 0.0;
        }
        ((hi - lo) / lo) * 10_000.0
    }

    #[inline]
    pub fn vol_range_bps_rev3(&self, asset: &str, now_ms: i64, win_ms: i64) -> f64 {
        let Some(h) = self.hist.get(asset) else {
            return 0.0;
        };
        if h.len() < 3 {
            return 0.0;
        }
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let mut found = false;
        for &(t, p) in h.iter().rev() {
            if (now_ms - t) <= win_ms {
                lo = lo.min(p);
                hi = hi.max(p);
                found = true;
            } else {
                break;
            }
        }
        if !found || lo <= 0.0 {
            return 0.0;
        }
        ((hi - lo) / lo) * 10_000.0
    }

    #[inline]
    pub fn vol30_bps(&self, asset: &str, now_ms: i64, vol_floor_bps: f64) -> f64 {
        let mut samples = [0.0f64; 7];
        let mut n = 0usize;
        for k in (0..=6).rev() {
            if let Some(p) = self.spot_at(asset, now_ms - k * 30_000, 25_000)
                && p > 0.0
            {
                samples[n] = p;
                n += 1;
            }
        }
        if n < 3 {
            return 4.0;
        }
        let mut sum_abs = 0.0;
        for i in 1..n {
            sum_abs += ((samples[i] - samples[i - 1]) / samples[i - 1]).abs() * 10_000.0;
        }
        (sum_abs / ((n - 1) as f64)).max(vol_floor_bps)
    }

    pub fn bs_fair_value(&self, asset: &str, dir_sign: f64, tl_sec: f64) -> Option<f64> {
        let &op = self.open.get(asset)?;
        if op <= 0.0 || tl_sec <= 0.0 {
            return None;
        }
        let h = self.hist.get(asset)?;
        if h.len() < 15 {
            return None;
        }
        let cur = h.back()?.1;
        if cur <= 0.0 {
            return None;
        }
        let len = h.len();
        let start_i = if len > 121 { len - 121 } else { 1 };
        let mut sq_sum = 0.0;
        let mut cnt = 0usize;
        for i in start_i..len {
            let (t0, p0) = h[i - 1];
            let (t1, p1) = h[i];
            let dt = (t1 - t0) as f64 / 1000.0;
            if dt >= 0.5 && p0 > 0.0 && p1 > 0.0 {
                let lr = (p1 / p0).ln();
                sq_sum += (lr * lr) / dt;
                cnt += 1;
            }
        }
        if cnt < 10 {
            return None;
        }
        let sig_per_s = (sq_sum / (cnt as f64)).max(1e-12).sqrt();
        let rem_vol = sig_per_s * tl_sec.max(1.0).sqrt();
        let log_m = (cur / op).ln() * dir_sign;
        Some(norm_cdf(log_m / rem_vol.max(1e-6)))
    }
}

/// Per-token mid-price history buffer matching Lua `tok_mid_hist`.
#[derive(Debug, Default)]
pub struct TokMidHistory {
    pub hist: HashMap<String, VecDeque<(i64, f64)>>,
}

impl TokMidHistory {
    pub fn clear(&mut self) {
        self.hist.clear();
    }

    pub fn record_maxlen(&mut self, tok: &str, now_ms: i64, bb: f64, ba: f64, max_len: usize) {
        if bb <= 0.0 || ba < bb {
            return;
        }
        let mid = 0.5 * (bb + ba);
        let h = match self.hist.get_mut(tok) {
            Some(v) => v,
            None => self.hist.entry(tok.to_string()).or_default(),
        };
        if h.is_empty() || (now_ms - h.back().unwrap().0) >= 1000 {
            h.push_back((now_ms, mid));
            if h.len() > max_len {
                h.pop_front();
            }
        } else {
            h.back_mut().unwrap().1 = mid;
        }
    }

    pub fn record_cutoff(&mut self, tok: &str, now_ms: i64, bb: f64, ba: f64, cutoff_ms: i64) {
        if bb <= 0.0 || ba < bb {
            return;
        }
        let mid = 0.5 * (bb + ba);
        let h = match self.hist.get_mut(tok) {
            Some(v) => v,
            None => self.hist.entry(tok.to_string()).or_default(),
        };
        if h.is_empty() || (now_ms - h.back().unwrap().0) >= 1000 {
            h.push_back((now_ms, mid));
            let cutoff = now_ms - cutoff_ms;
            while h.len() > 2 && h.front().unwrap().0 < cutoff {
                h.pop_front();
            }
        } else {
            h.back_mut().unwrap().1 = mid;
        }
    }

    #[inline]
    pub fn record_on_book(&mut self, tok: &str, mid: f64, now_ms: i64) {
        if now_ms <= 0 || mid <= 0.0 {
            return;
        }
        let h = match self.hist.get_mut(tok) {
            Some(v) => v,
            None => self.hist.entry(tok.to_string()).or_default(),
        };
        if let Some(&(last_t, _)) = h.back() {
            if now_ms < last_t {
                return;
            }
            if (now_ms - last_t) < 500 {
                return;
            }
        }
        h.push_back((now_ms, mid));
        while h.len() > 1 && (now_ms - h.front().unwrap().0) > 35_000 {
            h.pop_front();
        }
    }

    #[inline]
    pub fn mad_default0(&self, tok: &str, now_ms: i64, win_ms: i64, min_len: usize) -> f64 {
        let Some(h) = self.hist.get(tok) else {
            return 0.0;
        };
        if h.len() < min_len {
            return 0.0;
        }
        let cutoff = now_ms - win_ms;
        let mut prev: Option<f64> = None;
        let mut sum_d = 0.0;
        let mut cnt = 0usize;
        for &(t, p) in h {
            if t >= cutoff {
                if let Some(pv) = prev {
                    sum_d += (p - pv).abs();
                    cnt += 1;
                }
                prev = Some(p);
            }
        }
        if cnt < 2 { 0.0 } else { sum_d / (cnt as f64) }
    }

    #[inline]
    pub fn mad_opt(&self, tok: &str, now_ms: i64, win_ms: i64, min_samples: i64) -> Option<f64> {
        let h = self.hist.get(tok)?;
        let cutoff = now_ms - win_ms;
        let mut prev: Option<f64> = None;
        let mut path = 0.0;
        let mut cnt = 0i64;
        for &(t, p) in h {
            if t >= cutoff {
                if let Some(pv) = prev {
                    path += (p - pv).abs();
                }
                prev = Some(p);
                cnt += 1;
            }
        }
        if cnt < min_samples || cnt < 2 {
            return None;
        }
        Some(path / ((cnt - 1) as f64))
    }

    #[inline]
    pub fn volatile_stats(
        &self,
        tok: &str,
        now_ms: i64,
        win_ms: i64,
        min_samples: i64,
    ) -> Option<(f64, f64, f64)> {
        let h = self.hist.get(tok)?;
        let cutoff = now_ms - win_ms;
        let mut first_p: Option<f64> = None;
        let mut last_p: Option<f64> = None;
        let mut prev_p: Option<f64> = None;
        let mut path = 0.0;
        let mut cnt = 0i64;
        let mut hi_p = f64::NEG_INFINITY;
        for &(t, p) in h {
            if t >= cutoff {
                if first_p.is_none() {
                    first_p = Some(p);
                }
                if let Some(pv) = prev_p {
                    path += (p - pv).abs();
                }
                if p > hi_p {
                    hi_p = p;
                }
                prev_p = Some(p);
                last_p = Some(p);
                cnt += 1;
            }
        }
        if cnt < min_samples || cnt < 2 {
            return None;
        }
        let first = first_p?;
        let last = last_p?;
        let net = last - first;
        let mad = path / ((cnt - 1) as f64);
        let eff = if path > 1e-12 { net / path } else { 0.0 };
        let pullback = hi_p - last;
        Some((mad, eff, pullback))
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn book_regime_ok(
        &self,
        tok: &str,
        now_ms: i64,
        win_ms: i64,
        min_samples: i64,
        max_tok_mad: f64,
        trend_net: f64,
        trend_eff: f64,
    ) -> bool {
        let Some(h) = self.hist.get(tok) else {
            return false;
        };
        let cutoff = now_ms - win_ms;
        let mut first_p: Option<f64> = None;
        let mut last_p: Option<f64> = None;
        let mut prev_p: Option<f64> = None;
        let mut path = 0.0;
        let mut cnt = 0i64;
        for &(t, p) in h {
            if t >= cutoff {
                if first_p.is_none() {
                    first_p = Some(p);
                }
                if let Some(pv) = prev_p {
                    path += (p - pv).abs();
                }
                prev_p = Some(p);
                last_p = Some(p);
                cnt += 1;
            }
        }
        if cnt < min_samples {
            return false;
        }
        let (Some(first), Some(last)) = (first_p, last_p) else {
            return false;
        };
        let steps = cnt - 1;
        if steps <= 0 {
            return false;
        }
        let net = last - first;
        let mad = path / (steps as f64);
        let eff = if path > 1e-12 { net / path } else { 0.0 };
        if net <= -trend_net && eff <= -trend_eff {
            return false;
        }
        if net < -0.01 {
            return false;
        }
        mad < max_tok_mad
    }

    #[inline]
    pub fn pullback_25s(&self, tok: &str, now_ms: i64, cur_mid: f64) -> (f64, f64) {
        let Some(h) = self.hist.get(tok) else {
            return (0.0, 0.0);
        };
        if h.len() < 2 || cur_mid <= 0.0 {
            return (0.0, 0.0);
        }
        let cutoff = now_ms - 25_000;
        let mut hi = cur_mid;
        let mut sum_d = 0.0;
        let mut cnt = 0usize;
        let mut prev: Option<f64> = None;
        for &(t, p) in h {
            if t >= cutoff {
                if p > hi {
                    hi = p;
                }
                if let Some(pv) = prev {
                    sum_d += (p - pv).abs();
                    cnt += 1;
                }
                prev = Some(p);
            }
        }
        let mad = if cnt >= 2 { sum_d / (cnt as f64) } else { 0.0 };
        (hi - cur_mid, mad)
    }
}

/// Shared expiry/rollover guard matching `LuaStrategy::force_thesis_death_exits`.
#[inline]
pub fn holding_is_active_for_thesis_death(
    h: &HeldPosition,
    markets: &[CryptoMarket],
    round_slot: i64,
    now_ms: i64,
) -> bool {
    if h.round_slot > 0 && round_slot > 0 && h.round_slot < round_slot {
        return false;
    }
    if let Some(m) = markets.iter().find(|m| m.condition_id == h.condition_id) {
        if m.expires_at_ms > 0 && now_ms >= m.expires_at_ms {
            return false;
        }
        return true;
    }
    false
}

/// Resolve fresh `BookSummary` for `(market_idx, is_up)` in O(1) using host-precomputed
/// summaries, falling back to `fresh_book_summary` when summaries were not attached.
#[inline]
pub fn fresh_market_book_summary(
    ctx: &StrategyCtx<'_>,
    market_idx: usize,
    is_up: bool,
    token_id: &str,
) -> Option<BookSummary> {
    if let Some(opt) = ctx.market_book_summary(market_idx, is_up) {
        return opt;
    }
    fresh_book_summary(ctx, token_id)
}

/// Resolve fresh `BookSummary` via the host's zero-allocation closure, falling
/// back to `fresh_book` when a caller didn't attach one.
#[inline]
pub fn fresh_book_summary(ctx: &StrategyCtx<'_>, token_id: &str) -> Option<BookSummary> {
    if let Some(s) = ctx.book_summary(token_id) {
        return Some(s);
    }
    ctx.fresh_book(token_id).map(|snap| {
        let bid_opt = snap.bids.first().map(|(p, _)| *p);
        let ask_opt = snap.asks.first().map(|(p, _)| *p);
        BookSummary {
            best_bid: bid_opt.and_then(|d| d.to_f64()).unwrap_or(0.0),
            best_ask: ask_opt.and_then(|d| d.to_f64()).unwrap_or(1.0),
            best_bid_dec: bid_opt,
            best_ask_dec: ask_opt,
            mid: snap.mid_price.to_f64().unwrap_or(0.0),
            ask_depth: snap.ask_depth.to_f64().unwrap_or(0.0),
            bid_depth: snap.bid_depth.to_f64().unwrap_or(0.0),
            ask_depth_dec: snap.ask_depth,
            has_bid: bid_opt.is_some(),
            has_ask: ask_opt.is_some(),
            fresh: true,
        }
    })
}

/// Reusable round-tracking + attempt/fill bookkeeping common to all 14 strategies.
#[derive(Debug, Default)]
pub struct RoundState {
    pub slot_seen: Option<i64>,
    pub filled_cond: std::collections::HashSet<String>,
    pub attempt_cond: HashMap<String, (i64, i64)>,
}

impl RoundState {
    #[inline]
    pub fn maybe_reset(&mut self, slot: i64) -> bool {
        if self.slot_seen != Some(slot) {
            self.slot_seen = Some(slot);
            self.filled_cond.clear();
            self.attempt_cond.clear();
            true
        } else {
            false
        }
    }

    #[inline]
    pub fn record_attempt(&mut self, cid: &str, now_ms: i64) {
        let entry = self
            .attempt_cond
            .entry(cid.to_string())
            .or_insert((0, now_ms));
        entry.0 += 1;
        entry.1 = now_ms;
    }

    #[inline]
    pub fn retry_ok(&self, cid: &str, now_ms: i64, max_attempts: i64, cooldown_ms: i64) -> bool {
        match self.attempt_cond.get(cid) {
            None => true,
            Some(&(count, last_ms)) => count < max_attempts && (now_ms - last_ms) >= cooldown_ms,
        }
    }
}

#[inline]
pub fn bump(rej: &mut BTreeMap<String, u64>, key: &str) {
    if let Some(v) = rej.get_mut(key) {
        *v += 1;
    } else {
        rej.insert(key.to_string(), 1);
    }
}

#[inline]
pub fn make_signal(
    strategy: &str,
    account_id: &str,
    market: &CryptoMarket,
    is_up: bool,
    price: Decimal,
    reason: &'static str,
) -> TradeSignal {
    TradeSignal {
        strategy: strategy.to_string(),
        account_id: account_id.to_string(),
        asset: market.asset.clone(),
        direction: if is_up {
            SignalDirection::Up
        } else {
            SignalDirection::Down
        },
        token_id: if is_up {
            market.up_token_id.clone()
        } else {
            market.down_token_id.clone()
        },
        condition_id: market.condition_id.clone(),
        price,
        reason: reason.to_string(),
        shares: None,
        pair: None,
    }
}

#[inline]
pub fn make_thesis_death_exit(account_id: &str, token_id: &str) -> StrategyExitIntent {
    StrategyExitIntent {
        account_id: account_id.to_string(),
        token_id: token_id.to_string(),
        reason: "thesis_death_exit".to_string(),
        use_maker: false,
        exit_price: None,
    }
}

/// Resolve upper-case asset + direction sign (`+1.0` up, `-1.0` down) for a holding.
#[inline]
pub fn holding_asset_dir<'a>(
    h: &HeldPosition,
    markets: &'a [CryptoMarket],
) -> Option<(&'a str, f64)> {
    let m = markets.iter().find(|m| m.condition_id == h.condition_id)?;
    let dir_sign = if m.up_token_id == h.token_id {
        1.0
    } else if m.down_token_id == h.token_id {
        -1.0
    } else {
        return None;
    };
    Some((m.asset.as_str(), dir_sign))
}
