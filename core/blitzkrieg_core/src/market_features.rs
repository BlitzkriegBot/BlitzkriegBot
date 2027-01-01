//! Deterministic, O(1)-hot-path Market Feature Engine (`bk.features(asset)`).
//!
//! Aggregates existing canonical spot ticks (`DataEvent::Spot`) and Polymarket
//! L2 orderbooks (`LocalBook`) into contract-style 1m/5m K-line structure
//! indicators and binary-option pricing / microstructure mismatch signals.
//!
//! Zero new external feeds, zero Dry-vs-Live forks, bounded per-asset ring
//! buffers, and guaranteed finite (no NaN/Inf) outputs across Live, Dry, and
//! Stone backtests.

use std::collections::{HashMap, VecDeque};

use blitzkrieg_lua_runtime::MarketFeatureView;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

use crate::marketdata::LocalBook;
use crate::model::CryptoMarket;

const BAR_1M_MS: i64 = 60_000;
const BAR_5M_MS: i64 = 300_000;
const BAR_1M_CAP: usize = 30; // 30 minutes of closed 1m bars
const BAR_5M_CAP: usize = 12; // 60 minutes of closed 5m bars
const SEC_RING_CAP: usize = 65; // 65s of 1s spot samples for 1m RV
const SQRT_5: f64 = 2.236_067_977_499_79;

#[derive(Debug, Clone, Copy)]
struct SynthBar {
    bucket: i64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    path_len: f64,
    ticks: u32,
}

impl SynthBar {
    #[inline]
    fn new(bucket: i64, price: f64) -> Self {
        Self {
            bucket,
            open: price,
            high: price,
            low: price,
            close: price,
            path_len: 0.0,
            ticks: 1,
        }
    }

    #[inline]
    fn update(&mut self, price: f64) {
        self.path_len += (price - self.close).abs();
        if price > self.high {
            self.high = price;
        }
        if price < self.low {
            self.low = price;
        }
        self.close = price;
        self.ticks = self.ticks.saturating_add(1);
    }

    #[inline]
    fn typical(&self) -> f64 {
        (self.high + self.low + self.close) / 3.0
    }

    #[inline]
    fn true_range(&self, prev_close: Option<f64>) -> f64 {
        let hl = (self.high - self.low).max(0.0);
        match prev_close {
            Some(pc) if pc > 0.0 => hl.max((self.high - pc).abs()).max((self.low - pc).abs()),
            _ => hl,
        }
    }

    #[inline]
    fn body_ratio(&self) -> f64 {
        let range = self.high - self.low;
        if range <= 1e-12 {
            0.0
        } else {
            ((self.close - self.open) / range).clamp(-1.0, 1.0)
        }
    }

    #[inline]
    fn upper_wick_ratio(&self) -> f64 {
        let range = self.high - self.low;
        if range <= 1e-12 {
            0.0
        } else {
            ((self.high - self.open.max(self.close)) / range).clamp(0.0, 1.0)
        }
    }

    #[inline]
    fn lower_wick_ratio(&self) -> f64 {
        let range = self.high - self.low;
        if range <= 1e-12 {
            0.0
        } else {
            ((self.open.min(self.close) - self.low) / range).clamp(0.0, 1.0)
        }
    }
}

#[derive(Debug, Default)]
struct AssetFeatureState {
    bars_1m: VecDeque<SynthBar>,
    cur_1m: Option<SynthBar>,
    bars_5m: VecDeque<SynthBar>,
    cur_5m: Option<SynthBar>,
    sec_prices: VecDeque<(i64, f64)>,
    last_spot: f64,
    last_ts_ms: i64,
    round_slot: i64,
    round_open_spot: f64,
}

impl AssetFeatureState {
    fn on_spot(&mut self, price: f64, ts_ms: i64) {
        if !price.is_finite() || price <= 0.0 {
            return;
        }
        // Ignore out-of-order timestamps older than latest seen.
        if self.last_ts_ms > 0 && ts_ms < self.last_ts_ms {
            return;
        }
        self.last_spot = price;
        self.last_ts_ms = ts_ms;
        if self.round_open_spot <= 0.0 {
            self.round_open_spot = price;
        }

        // Update 1m synthetic bar.
        let b1 = ts_ms.div_euclid(BAR_1M_MS);
        match self.cur_1m.as_mut() {
            Some(bar) if bar.bucket == b1 => bar.update(price),
            Some(bar) if b1 > bar.bucket => {
                let closed = *bar;
                if self.bars_1m.len() >= BAR_1M_CAP {
                    self.bars_1m.pop_front();
                }
                self.bars_1m.push_back(closed);
                self.cur_1m = Some(SynthBar::new(b1, price));
            }
            None => self.cur_1m = Some(SynthBar::new(b1, price)),
            _ => {}
        }

        // Update 5m synthetic bar.
        let b5 = ts_ms.div_euclid(BAR_5M_MS);
        match self.cur_5m.as_mut() {
            Some(bar) if bar.bucket == b5 => bar.update(price),
            Some(bar) if b5 > bar.bucket => {
                let closed = *bar;
                if self.bars_5m.len() >= BAR_5M_CAP {
                    self.bars_5m.pop_front();
                }
                self.bars_5m.push_back(closed);
                self.cur_5m = Some(SynthBar::new(b5, price));
            }
            None => self.cur_5m = Some(SynthBar::new(b5, price)),
            _ => {}
        }

        // Update 1-second downsampled ring for realized volatility.
        let sec = ts_ms.div_euclid(1_000);
        match self.sec_prices.back_mut() {
            Some((last_sec, last_px)) if *last_sec == sec => {
                *last_px = price;
            }
            Some((last_sec, _)) if sec > *last_sec => {
                if self.sec_prices.len() >= SEC_RING_CAP {
                    self.sec_prices.pop_front();
                }
                self.sec_prices.push_back((sec, price));
            }
            None => self.sec_prices.push_back((sec, price)),
            _ => {}
        }
    }

    fn on_round(&mut self, slot: i64) {
        if slot != 0 && self.round_slot != slot {
            self.round_slot = slot;
            if self.last_spot > 0.0 {
                self.round_open_spot = self.last_spot;
            }
        }
    }

    fn compute_base_view(&self, now_ms: i64) -> MarketFeatureView {
        let spot = self.last_spot;
        if spot <= 0.0 || !spot.is_finite() {
            return MarketFeatureView {
                ts_ms: now_ms,
                ..Default::default()
            };
        }

        let atr_1m_bps = compute_atr_bps(&self.bars_1m, 5, spot);
        let atr_5m_bps = compute_atr_bps(&self.bars_5m, 6, spot);
        let vol_squeeze_ratio = if atr_5m_bps > 1e-9 && atr_1m_bps > 0.0 {
            sanitize(atr_1m_bps / (atr_5m_bps / SQRT_5))
        } else {
            1.0
        };

        let (body_ratio_1m, upper_wick_ratio_1m, lower_wick_ratio_1m) = self
            .bars_1m
            .back()
            .map(|b| (b.body_ratio(), b.upper_wick_ratio(), b.lower_wick_ratio()))
            .unwrap_or((0.0, 0.0, 0.0));

        let cur_body_ratio_1m = self.cur_1m.map(|b| b.body_ratio()).unwrap_or(0.0);

        // 5-minute Kaufman Efficiency Ratio computed over 1-minute bar displacements
        // (immune to tick-level bid-ask bounce): |net 5m displacement| / sum(|1m close-open|).
        let trend_efficiency_5m = {
            let mut first_open: Option<f64> = None;
            let mut last_close: Option<f64> = None;
            let mut bar_path = 0.0;
            let skip = self.bars_1m.len().saturating_sub(4);
            for b in self.bars_1m.iter().skip(skip) {
                if first_open.is_none() {
                    first_open = Some(b.open);
                }
                last_close = Some(b.close);
                bar_path += (b.close - b.open).abs();
            }
            if let Some(cur) = self.cur_1m {
                if first_open.is_none() {
                    first_open = Some(cur.open);
                }
                last_close = Some(cur.close);
                bar_path += (cur.close - cur.open).abs();
            }
            match (first_open, last_close) {
                (Some(op), Some(cl)) if bar_path > 1e-12 => {
                    ((cl - op).abs() / bar_path).clamp(0.0, 1.0)
                }
                _ => 0.0,
            }
        };

        // 30-minute rolling typical-price mean (VWAP proxy).
        let mut tp_sum = 0.0;
        let mut tp_cnt = 0u32;
        for b in &self.bars_1m {
            tp_sum += b.typical();
            tp_cnt += 1;
        }
        if let Some(cur) = self.cur_1m {
            tp_sum += cur.typical();
            tp_cnt += 1;
        }
        let vwap_dist_bps = if tp_cnt > 0 && tp_sum > 0.0 {
            let vwap = tp_sum / f64::from(tp_cnt);
            sanitize((spot - vwap) / vwap * 10_000.0)
        } else {
            0.0
        };

        // 15-minute high/low distance (last 15 closed 1m bars + current bar).
        let mut hi_15m = spot;
        let mut lo_15m = spot;
        for b in self.bars_1m.iter().rev().take(15) {
            if b.high > hi_15m {
                hi_15m = b.high;
            }
            if b.low < lo_15m {
                lo_15m = b.low;
            }
        }
        if let Some(cur) = self.cur_1m {
            if cur.high > hi_15m {
                hi_15m = cur.high;
            }
            if cur.low < lo_15m {
                lo_15m = cur.low;
            }
        }
        let high_15m_dist_bps = if hi_15m > 0.0 {
            sanitize((spot - hi_15m) / hi_15m * 10_000.0)
        } else {
            0.0
        };
        let low_15m_dist_bps = if lo_15m > 0.0 {
            sanitize((spot - lo_15m) / lo_15m * 10_000.0)
        } else {
            0.0
        };

        // 1m and 5m returns.
        let ret_1m_bps = self
            .bars_1m
            .back()
            .filter(|b| b.open > 0.0)
            .map(|b| sanitize((spot - b.open) / b.open * 10_000.0))
            .or_else(|| {
                self.cur_1m
                    .filter(|b| b.open > 0.0)
                    .map(|b| sanitize((spot - b.open) / b.open * 10_000.0))
            })
            .unwrap_or(0.0);

        let ret_5m_bps = self
            .bars_5m
            .back()
            .filter(|b| b.open > 0.0)
            .map(|b| sanitize((spot - b.open) / b.open * 10_000.0))
            .or_else(|| {
                self.cur_5m
                    .filter(|b| b.open > 0.0)
                    .map(|b| sanitize((spot - b.open) / b.open * 10_000.0))
            })
            .unwrap_or(0.0);

        // 1-minute realized volatility from 1s log returns in the last 60s.
        let rv_1m_bps = self.compute_rv_1m_bps(now_ms);
        let rv_5m_bps = if rv_1m_bps > 0.0 {
            sanitize(rv_1m_bps * SQRT_5)
        } else if atr_5m_bps > 0.0 {
            sanitize(atr_5m_bps * 0.65)
        } else {
            0.0
        };

        let round_open = if self.round_open_spot > 0.0 {
            self.round_open_spot
        } else {
            spot
        };
        let spot_from_open_bps = if round_open > 0.0 {
            sanitize((spot - round_open) / round_open * 10_000.0)
        } else {
            0.0
        };

        MarketFeatureView {
            bar_count_1m: self.bars_1m.len() as u32,
            bar_count_5m: self.bars_5m.len() as u32,
            atr_1m_bps,
            atr_5m_bps,
            vol_squeeze_ratio,
            body_ratio_1m: sanitize(body_ratio_1m),
            upper_wick_ratio_1m: sanitize(upper_wick_ratio_1m),
            lower_wick_ratio_1m: sanitize(lower_wick_ratio_1m),
            cur_body_ratio_1m: sanitize(cur_body_ratio_1m),
            trend_efficiency_5m: sanitize(trend_efficiency_5m),
            vwap_dist_bps,
            high_15m_dist_bps,
            low_15m_dist_bps,
            ret_1m_bps,
            ret_5m_bps,
            spot_price: spot,
            round_open_spot: round_open,
            spot_from_open_bps,
            rv_1m_bps,
            rv_5m_bps,
            iv_5m_bps: 0.0,
            iv_minus_rv_bps: 0.0,
            iv_valid: false,
            fair_up_prob: 0.5,
            book_mispricing_bps: 0.0,
            up_obi: 0.0,
            down_obi: 0.0,
            obi_skew: 0.0,
            up_spread_bps: 0.0,
            down_spread_bps: 0.0,
            ts_ms: self.last_ts_ms.max(now_ms),
        }
    }

    fn compute_rv_1m_bps(&self, now_ms: i64) -> f64 {
        if self.sec_prices.len() < 3 {
            return 0.0;
        }
        let cutoff_sec = now_ms.div_euclid(1_000) - 60;
        let mut sum_sq = 0.0;
        let mut prev_px: Option<f64> = None;
        let mut n = 0u32;
        for &(sec, px) in &self.sec_prices {
            if sec < cutoff_sec {
                continue;
            }
            if let Some(p0) = prev_px
                && p0 > 0.0
                && px > 0.0
            {
                let r_bps = (px / p0).ln() * 10_000.0;
                sum_sq += r_bps * r_bps;
                n += 1;
            }
            prev_px = Some(px);
        }
        if n == 0 {
            return 0.0;
        }
        // Scale realized variance to a full 60-second horizon when partially filled.
        let scale = (60.0 / f64::from(n)).clamp(1.0, 4.0);
        sanitize((sum_sq * scale).sqrt())
    }
}

/// Host-owned per-asset Market Feature Engine.
#[derive(Debug, Default)]
pub struct MarketFeatureEngine {
    assets: HashMap<String, AssetFeatureState>,
    snapshot: HashMap<String, MarketFeatureView>,
    current_slot: i64,
}

impl MarketFeatureEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one canonical spot price tick into the synthetic K-line and RV rings.
    /// Raw duplicate feeds (`{ASSET}:RAW`) and non-positive prices are ignored.
    pub fn on_spot(&mut self, asset: &str, price: Decimal, ts_ms: i64) {
        let (base, is_raw) = crate::fair_value::split_raw_spot_asset(asset);
        if is_raw || price <= Decimal::ZERO {
            return;
        }
        let Some(px) = price.to_f64() else {
            return;
        };
        let key = base.to_ascii_uppercase();
        let current_slot = self.current_slot;
        let st = self.assets.entry(key).or_insert_with(|| AssetFeatureState {
            round_slot: current_slot,
            ..Default::default()
        });
        st.on_spot(px, ts_ms);
    }

    /// Snapshot round-open spot prices at a round rollover.
    pub fn on_round(&mut self, slot: i64) {
        if slot == 0 || self.current_slot == slot {
            return;
        }
        self.current_slot = slot;
        for st in self.assets.values_mut() {
            st.on_round(slot);
        }
    }

    /// Refresh the immutable per-tick feature snapshot for every tracked asset,
    /// enriching it with live binary L2 microstructure, fair probability, and
    /// implied-vs-realized volatility spread.
    pub fn refresh_tick(
        &mut self,
        markets: &[CryptoMarket],
        books: &HashMap<String, LocalBook>,
        slot: i64,
        time_left_sec: i64,
        now_ms: i64,
        max_stale_ms: i64,
    ) -> &HashMap<String, MarketFeatureView> {
        if slot != 0 && self.current_slot != slot {
            self.on_round(slot);
        }
        for (asset, st) in &mut self.assets {
            if slot != 0 && st.round_slot != slot {
                st.on_round(slot);
            }
            let view = st.compute_base_view(now_ms);
            self.snapshot.insert(asset.clone(), view);
        }

        // Enrich with L2 binary market microstructure & IV–RV pricing mismatch.
        let t_frac = (time_left_sec.max(1) as f64 / 300.0).clamp(0.005, 1.0);
        let sqrt_t = t_frac.sqrt();

        for m in markets {
            let key = m.asset.to_ascii_uppercase();
            let Some(view) = self.snapshot.get_mut(&key) else {
                continue;
            };
            let up_book = fresh_local_book(books, &m.up_token_id, now_ms, max_stale_ms);
            let dn_book = fresh_local_book(books, &m.down_token_id, now_ms, max_stale_ms);

            if let Some(b) = up_book {
                let s = b.book_summary(true);
                let tot = s.bid_depth + s.ask_depth;
                view.up_obi = if tot > 1e-9 {
                    sanitize((s.bid_depth - s.ask_depth) / tot)
                } else {
                    0.0
                };
                view.up_spread_bps = if s.has_bid && s.has_ask && s.mid > 1e-9 {
                    sanitize((s.best_ask - s.best_bid).max(0.0) * 10_000.0)
                } else {
                    0.0
                };

                if s.mid > 0.01 && s.mid < 0.99 {
                    // Model fair probability from realized 5m vol (floored at 5 bps).
                    let sigma_5m = view.rv_5m_bps.max(view.atr_5m_bps * 0.65).max(5.0);
                    let d_bps = if view.round_open_spot > 0.0 && view.spot_price > 0.0 {
                        (view.spot_price / view.round_open_spot).ln() * 10_000.0
                    } else {
                        0.0
                    };
                    let z_fair = d_bps / (sigma_5m * sqrt_t);
                    let fair = norm_cdf(z_fair).clamp(0.01, 0.99);
                    view.fair_up_prob = sanitize(fair);
                    view.book_mispricing_bps = sanitize((fair - s.mid) * 10_000.0);

                    // Invert binary implied volatility when well-conditioned:
                    // |d| >= 3 bps, mid in [0.05, 0.95], t_frac >= 0.03, and
                    // sign(d) matches sign(mid - 0.5).
                    let mid_dev = s.mid - 0.5;
                    if d_bps.abs() >= 3.0
                        && s.mid >= 0.05
                        && s.mid <= 0.95
                        && t_frac >= 0.03
                        && d_bps * mid_dev > 0.0
                    {
                        let z_mkt = norm_ppf(s.mid);
                        if z_mkt.abs() > 1e-4 {
                            let iv = (d_bps / (z_mkt * sqrt_t)).clamp(5.0, 500.0);
                            view.iv_5m_bps = sanitize(iv);
                            view.iv_minus_rv_bps = sanitize(iv - sigma_5m);
                            view.iv_valid = true;
                        }
                    }
                }
            }

            if let Some(b) = dn_book {
                let s = b.book_summary(true);
                let tot = s.bid_depth + s.ask_depth;
                view.down_obi = if tot > 1e-9 {
                    sanitize((s.bid_depth - s.ask_depth) / tot)
                } else {
                    0.0
                };
                view.down_spread_bps = if s.has_bid && s.has_ask && s.mid > 1e-9 {
                    sanitize((s.best_ask - s.best_bid).max(0.0) * 10_000.0)
                } else {
                    0.0
                };
            }

            view.obi_skew = sanitize(view.up_obi - view.down_obi);
        }

        &self.snapshot
    }

    /// Borrow the most recently computed feature map.
    pub fn current_snapshot(&self) -> &HashMap<String, MarketFeatureView> {
        &self.snapshot
    }
}

#[inline]
fn fresh_local_book<'a>(
    books: &'a HashMap<String, LocalBook>,
    token_id: &str,
    now_ms: i64,
    max_stale_ms: i64,
) -> Option<&'a LocalBook> {
    let b = books.get(token_id)?;
    if b.is_empty() || (max_stale_ms > 0 && now_ms - b.timestamp() > max_stale_ms) {
        return None;
    }
    Some(b)
}

#[inline]
fn sanitize(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

fn compute_atr_bps(bars: &VecDeque<SynthBar>, window: usize, ref_price: f64) -> f64 {
    if bars.is_empty() || ref_price <= 0.0 {
        return 0.0;
    }
    let start = bars.len().saturating_sub(window);
    let mut sum_tr = 0.0;
    let mut count = 0u32;
    for i in start..bars.len() {
        let prev_close = if i > 0 { Some(bars[i - 1].close) } else { None };
        sum_tr += bars[i].true_range(prev_close);
        count += 1;
    }
    if count == 0 {
        0.0
    } else {
        sanitize((sum_tr / f64::from(count)) / ref_price * 10_000.0)
    }
}

/// Standard normal CDF $\Phi(x)$ via Abramowitz & Stegun 7.1.26 (max error < 1.5e-7).
pub fn norm_cdf(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.5;
    }
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let z = x.abs() / std::f64::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let poly = t
        * (0.254_829_592
            + t * (-0.284_496_736
                + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
    let erf = 1.0 - poly * (-z * z).exp();
    0.5 * (1.0 + sign * erf)
}

/// Standard normal inverse CDF $\Phi^{-1}(p)$ via Acklam's rational approximation.
pub fn norm_ppf(p: f64) -> f64 {
    if !p.is_finite() || p <= 0.0 || p >= 1.0 {
        return 0.0;
    }
    const A: [f64; 6] = [
        -3.969_683_028_665_376e1,
        2.209_460_984_245_205e2,
        -2.759_285_104_469_687e2,
        1.383_577_518_672_69e2,
        -3.066_479_806_614_716e1,
        2.506_628_277_459_239,
    ];
    const B: [f64; 5] = [
        -5.447_609_879_822_406e1,
        1.615_858_368_580_409e2,
        -1.556_989_798_598_866e2,
        6.680_131_188_771_972e1,
        -1.328_068_155_288_572e1,
    ];
    const C: [f64; 6] = [
        -7.784_894_002_430_293e-3,
        -3.223_964_580_411_365e-1,
        -2.400_758_277_161_838,
        -2.549_732_539_343_734,
        4.374_664_141_464_968,
        2.938_163_982_698_783,
    ];
    const D: [f64; 4] = [
        7.784_695_709_041_462e-3,
        3.224_671_290_700_398e-1,
        2.445_134_137_142_996,
        3.754_408_661_907_416,
    ];
    const P_LOW: f64 = 0.02425;
    const P_HIGH: f64 = 1.0 - P_LOW;

    if p < P_LOW {
        let q = (-2.0 * p.ln()).sqrt();
        (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    } else if p <= P_HIGH {
        let q = p - 0.5;
        let r = q * q;
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
            / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    } else {
        let q = (-2.0 * (1.0 - p).ln()).sqrt();
        -(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn norm_cdf_and_ppf_round_trip() {
        for p in [0.05, 0.15, 0.30, 0.50, 0.70, 0.85, 0.95] {
            let z = norm_ppf(p);
            let p2 = norm_cdf(z);
            assert!((p - p2).abs() < 1e-6, "p={p} z={z} p2={p2}");
        }
    }

    #[test]
    fn synthetic_bars_atr_efficiency_and_binary_pricing_work_deterministically() {
        let mut eng = MarketFeatureEngine::new();
        let base_ms = 1_800_000_000_000i64; // divisible by 300_000
        let slot = base_ms / 300_000;
        eng.on_round(slot);

        // Feed 6 minutes of rising BTC spot prices (1 tick per 2s) + a `:RAW` duplicate that must be ignored.
        for sec in 0..360i64 {
            let ts = base_ms + sec * 1_000;
            let px = dec!(100_000) + Decimal::from(sec) * dec!(0.5);
            eng.on_spot("BTC", px, ts);
            eng.on_spot("BTC:RAW", px + dec!(500), ts);
        }

        let market = CryptoMarket {
            asset: "BTC".into(),
            condition_id: "cond".into(),
            question_id: "q".into(),
            up_token_id: "btc_up".into(),
            down_token_id: "btc_dn".into(),
            up_price: dec!(0.70),
            down_price: dec!(0.30),
            expires_at_ms: base_ms + 600_000,
            round_slot: slot + 1,
            round_duration_sec: 300,
            archive_verdict: false,
            venue: "polymarket".into(),
            neg_risk: false,
            question: "BTC Up or Down".into(),
        };
        let now_ms = base_ms + 360_000;
        let mut books = HashMap::new();
        let mut up_b = LocalBook::default();
        up_b.apply_snapshot(
            &[(dec!(0.69), dec!(300))],
            &[(dec!(0.71), dec!(100))],
            now_ms,
        );
        let mut dn_b = LocalBook::default();
        dn_b.apply_snapshot(
            &[(dec!(0.29), dec!(100))],
            &[(dec!(0.31), dec!(300))],
            now_ms,
        );
        books.insert("btc_up".into(), up_b);
        books.insert("btc_dn".into(), dn_b);

        // Advance round to slot + 1 at base_ms + 300_000 so round_open_spot is ~100,150,
        // and spot is 100,179.5 (+2.95 bps -> push a bit higher for IV validity).
        eng.on_spot("BTC", dec!(100_250), now_ms);
        let snap = eng.refresh_tick(&[market], &books, slot, 150, now_ms, 8_000);
        let f = snap.get("BTC").expect("BTC feature present");

        assert!(f.bar_count_1m >= 5, "bar_count_1m={}", f.bar_count_1m);
        assert!(f.bar_count_5m >= 1, "bar_count_5m={}", f.bar_count_5m);
        assert!(f.atr_1m_bps > 0.0, "atr_1m_bps={}", f.atr_1m_bps);
        assert!(f.atr_5m_bps > 0.0, "atr_5m_bps={}", f.atr_5m_bps);
        assert!(
            f.trend_efficiency_5m > 0.9,
            "clean monotonic trend should have efficiency ~1.0, got {}",
            f.trend_efficiency_5m
        );
        assert!(
            f.body_ratio_1m > 0.9,
            "bullish bar body_ratio={}",
            f.body_ratio_1m
        );
        assert!(f.vwap_dist_bps > 0.0, "above 30m vwap: {}", f.vwap_dist_bps);
        assert!(f.up_obi > 0.4, "up_obi={}", f.up_obi);
        assert!(f.down_obi < -0.4, "down_obi={}", f.down_obi);
        assert!(f.obi_skew > 0.8, "obi_skew={}", f.obi_skew);
        assert!(f.iv_valid, "IV should be valid for +25bps move & 0.70 mid");
        assert!(f.iv_5m_bps >= 5.0 && f.iv_5m_bps <= 500.0);
        assert!(f.fair_up_prob > 0.5 && f.fair_up_prob < 1.0);
        assert!(f.spot_price < 100_300.0, ":RAW duplicate must be ignored");
    }
}
