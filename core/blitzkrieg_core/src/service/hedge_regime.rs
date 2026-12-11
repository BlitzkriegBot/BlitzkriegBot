//! Hedge Market Regime Guard — short-horizon microstructure & cross-asset trend
//! modeling for market-neutral `pair_*` strategies (paralleling `SpotPanicGuard`
//! for Smart Routing).
//!
//! Market-neutral pair makers thrive in range-bound/choppy markets (`Chop`) and
//! suffer correlated single-leg blowups during fast directional breakouts or
//! cross-asset macro-beta waves (`TrendShock`). This guard observes live spot
//! ticks across all monitored assets (`BTC`, `ETH`, `SOL`, `XRP`) plus live
//! unpaired-leg stress and gates ONLY fresh opening `pair_*` entries — never
//! blocking gap-fill completions, taker rescues, merges, or exits.

use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

const WINDOW_RETENTION_MS: i64 = 130_000;
const FAST_WINDOW_MS: i64 = 6_000;
const SHORT_WINDOW_MS: i64 = 30_000;
const MEDIUM_WINDOW_MS: i64 = 60_000;
const SAMPLE_BUCKET_MS: i64 = 1_000;

// Fast micro-impulse thresholds (5s-6s spot spike)
const ASSET_6S_BPS_IMPULSE: f64 = 10.0;
const BTC_6S_BPS_LEAD: f64 = 9.0;
const FAST_SYNC_6S_BPS: f64 = 7.0;
const FAST_SYNC_SHOCK_MIN_ASSETS: usize = 2;

// Polymarket orderbook mid-price jump shock thresholds (5s window)
const BOOK_WINDOW_MS: i64 = 5_000;
const BOOK_MID_JUMP_SHOCK: f64 = 0.06;
const BOOK_MID_ACTIVE_MIN: f64 = 0.15;
const BOOK_MID_ACTIVE_MAX: f64 = 0.85;
const MAX_TRACKED_BOOK_TOKENS: usize = 64;

// Single-asset directional breakout thresholds
const ASSET_30S_BPS_TREND: f64 = 18.0;
const ASSET_30S_ER_TREND: f64 = 0.65;
const ASSET_60S_BPS_TREND: f64 = 28.0;
const ASSET_60S_ER_TREND: f64 = 0.60;
const ASSET_30S_BPS_IMPULSE: f64 = 35.0;

// Single-asset caution thresholds
const ASSET_30S_BPS_CAUTION: f64 = 12.0;
const ASSET_30S_ER_CAUTION: f64 = 0.55;
const ASSET_60S_BPS_CAUTION: f64 = 18.0;
const ASSET_60S_ER_CAUTION: f64 = 0.50;

// Cross-asset macro-beta sync thresholds
const SYNC_30S_BPS: f64 = 10.0;
const SYNC_60S_BPS: f64 = 15.0;
const SYNC_SHOCK_MIN_ASSETS: usize = 3;

// BTC macro-beta leader breakout thresholds
const BTC_30S_BPS_LEAD: f64 = 20.0;
const BTC_30S_ER_LEAD: f64 = 0.62;
const BTC_60S_BPS_LEAD: f64 = 30.0;
const BTC_60S_ER_LEAD: f64 = 0.58;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HedgeMarketRegime {
    Chop,
    Transition,
    TrendShock,
}

impl HedgeMarketRegime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chop => "chop",
            Self::Transition => "transition",
            Self::TrendShock => "trend_shock",
        }
    }
}

#[derive(Debug, Clone)]
pub struct HedgeRegimeTransition {
    pub from: HedgeMarketRegime,
    pub to: HedgeMarketRegime,
    pub reason: String,
    pub at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HedgeAssetRegimeView {
    pub asset: String,
    pub ret30s_bps: f64,
    pub ret60s_bps: f64,
    pub er30s: f64,
    pub er60s: f64,
    pub trending: bool,
    pub caution: bool,
    pub blocked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HedgeRegimeView {
    pub enabled: bool,
    pub state: String,
    pub reason: String,
    pub cooldown_remaining_sec: i64,
    pub sync_direction: String,
    pub sync_count: usize,
    pub tracked_assets: usize,
    pub blocked_entries: u64,
    pub cancelled_resting: u64,
    pub assets: Vec<HedgeAssetRegimeView>,
}

#[derive(Debug, Clone, Default)]
struct AssetWindowMetrics {
    ret_6s_bps: f64,
    ret_30s_bps: f64,
    ret_60s_bps: f64,
    er_30s: f64,
    er_60s: f64,
    trending: bool,
    caution: bool,
    sync_dir: i8,
    fast_sync_dir: i8,
}

#[derive(Debug, Clone)]
pub struct HedgeRegimeGuard {
    enabled: bool,
    cooldown_sec: i64,
    state: HedgeMarketRegime,
    reason: String,
    cooldown_until_ms: i64,
    last_eval_ms: i64,
    sync_direction: &'static str,
    sync_count: usize,
    blocked_entries: u64,
    cancelled_resting: u64,
    samples: BTreeMap<String, VecDeque<(i64, f64)>>,
    book_mids: BTreeMap<String, VecDeque<(i64, f64)>>,
    metrics: BTreeMap<String, AssetWindowMetrics>,
    transitions: Vec<HedgeRegimeTransition>,
    pending_drain_reason: Option<String>,
}

impl Default for HedgeRegimeGuard {
    fn default() -> Self {
        Self::new(true, 90)
    }
}

impl HedgeRegimeGuard {
    pub fn new(enabled: bool, cooldown_sec: i64) -> Self {
        Self {
            enabled,
            cooldown_sec: cooldown_sec.clamp(15, 600),
            state: HedgeMarketRegime::Chop,
            reason: "震荡区间，允许双腿挂单".to_string(),
            cooldown_until_ms: 0,
            last_eval_ms: 0,
            sync_direction: "neutral",
            sync_count: 0,
            blocked_entries: 0,
            cancelled_resting: 0,
            samples: BTreeMap::new(),
            book_mids: BTreeMap::new(),
            metrics: BTreeMap::new(),
            transitions: Vec::new(),
            pending_drain_reason: None,
        }
    }

    pub fn set_config(&mut self, enabled: bool, cooldown_sec: i64) {
        self.enabled = enabled;
        self.cooldown_sec = cooldown_sec.clamp(15, 600);
        if !enabled {
            self.pending_drain_reason = None;
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn state(&self) -> HedgeMarketRegime {
        self.state
    }

    pub fn on_spot(&mut self, asset: &str, price: Decimal, now_ms: i64) {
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
        let ring = self.samples.entry(key.clone()).or_default();
        if let Some(last) = ring.back_mut() {
            if now_ms < last.0 {
                return;
            }
            if now_ms - last.0 < SAMPLE_BUCKET_MS {
                last.0 = now_ms;
                last.1 = px;
            } else {
                ring.push_back((now_ms, px));
            }
        } else {
            ring.push_back((now_ms, px));
        }
        let cutoff = now_ms.saturating_sub(WINDOW_RETENTION_MS);
        while ring.front().is_some_and(|(ts, _)| *ts < cutoff) {
            ring.pop_front();
        }
        let m = compute_asset_metrics(ring, now_ms);
        self.metrics.insert(key, m);
        self.recompute_global(now_ms, None);
    }

    /// Observe a Polymarket orderbook mid-price update. A sudden >= 0.06 jump
    /// within 5s inside the active trading band [0.15, 0.85] signals that the
    /// binary option is already repricing violently even before slower spot
    /// windows catch up.
    pub fn on_book_mid(&mut self, asset: &str, token_id: &str, mid: Decimal, now_ms: i64) {
        if !self.enabled || now_ms <= 0 || token_id.is_empty() {
            return;
        }
        let Some(px) = mid.to_f64() else {
            return;
        };
        if !px.is_finite() || !(BOOK_MID_ACTIVE_MIN..=BOOK_MID_ACTIVE_MAX).contains(&px) {
            return;
        }
        if !self.book_mids.contains_key(token_id)
            && self.book_mids.len() >= MAX_TRACKED_BOOK_TOKENS
            && let Some(oldest_key) = self
                .book_mids
                .iter()
                .min_by_key(|(_, q)| q.back().map(|(ts, _)| *ts).unwrap_or(0))
                .map(|(k, _)| k.clone())
        {
            self.book_mids.remove(&oldest_key);
        }
        let ring = self.book_mids.entry(token_id.to_string()).or_default();
        if let Some(last) = ring.back_mut() {
            if now_ms < last.0 {
                return;
            }
            if now_ms - last.0 < 500 {
                last.0 = now_ms;
                last.1 = px;
            } else {
                ring.push_back((now_ms, px));
            }
        } else {
            ring.push_back((now_ms, px));
        }
        let cutoff = now_ms.saturating_sub(BOOK_WINDOW_MS);
        while ring.front().is_some_and(|(ts, _)| *ts < cutoff) {
            ring.pop_front();
        }
        if ring.len() < 2 {
            return;
        }
        let mut min_px = f64::INFINITY;
        let mut max_px = f64::NEG_INFINITY;
        for &(_, v) in ring.iter() {
            min_px = min_px.min(v);
            max_px = max_px.max(v);
        }
        let jump = max_px - min_px;
        if jump >= BOOK_MID_JUMP_SHOCK {
            let label = if asset.trim().is_empty() {
                token_id
            } else {
                asset.trim()
            };
            let reason = format!(
                "盘口瞬时跳变：{label} 5s 内盘口中价波动 {jump:.2} (>= {BOOK_MID_JUMP_SHOCK:.2})，暂停新开对冲"
            );
            let cd_ms = self.cooldown_sec.min(60) * 1_000;
            self.recompute_global(now_ms, Some((reason, cd_ms)));
        }
    }

    pub fn is_asset_trending(&self, asset: &str) -> bool {
        let key = asset.trim().to_ascii_uppercase();
        self.metrics.get(&key).is_some_and(|m| m.trending)
    }

    pub fn is_regime_stressed(&self, asset: &str) -> bool {
        self.enabled
            && (self.state == HedgeMarketRegime::TrendShock || self.is_asset_trending(asset))
    }

    /// Live feedback from `Core`'s open hedge positions: if an active single-leg
    /// exposure is near force-hedge or multiple legs are simultaneously unpaired
    /// past grace, escalate to `TrendShock` so no additional fresh pairs open
    /// into the same wave.
    pub fn on_unpaired_stress(
        &mut self,
        aged_unpaired_count: usize,
        near_force_hedge_count: usize,
        now_ms: i64,
    ) {
        if !self.enabled || now_ms <= 0 {
            return;
        }
        let stress_reason = if near_force_hedge_count > 0 {
            Some(format!(
                "单腿风险反馈：{near_force_hedge_count} 笔未配对单腿逼近强对冲线，暂停新开对冲"
            ))
        } else if aged_unpaired_count >= 2 {
            Some(format!(
                "单腿级联保护：{aged_unpaired_count} 笔未配对单腿同时滞留，暂停新开对冲"
            ))
        } else {
            None
        };
        if let Some(reason) = stress_reason {
            // Shorter 45s cooldown for live unpaired stress so recovery is brisk once hedged.
            let stress_cd_ms = (self.cooldown_sec.min(45)) * 1_000;
            self.recompute_global(now_ms, Some((reason, stress_cd_ms)));
        }
    }

    pub fn tick(&mut self, now_ms: i64) {
        if now_ms <= 0 {
            return;
        }
        let cutoff = now_ms.saturating_sub(WINDOW_RETENTION_MS);
        for (asset, ring) in &mut self.samples {
            while ring.front().is_some_and(|(ts, _)| *ts < cutoff) {
                ring.pop_front();
            }
            let m = compute_asset_metrics(ring, now_ms);
            self.metrics.insert(asset.clone(), m);
        }
        let book_cutoff = now_ms.saturating_sub(BOOK_WINDOW_MS * 2);
        self.book_mids.retain(|_, ring| {
            while ring.front().is_some_and(|(ts, _)| *ts < book_cutoff) {
                ring.pop_front();
            }
            !ring.is_empty()
        });
        self.recompute_global(now_ms, None);
    }

    pub fn take_transitions(&mut self) -> Vec<HedgeRegimeTransition> {
        std::mem::take(&mut self.transitions)
    }

    pub fn take_due_drain(&mut self) -> Option<String> {
        if !self.enabled {
            self.pending_drain_reason = None;
            return None;
        }
        self.pending_drain_reason.take()
    }

    pub fn note_cancelled_resting(&mut self, count: usize) {
        self.cancelled_resting = self.cancelled_resting.saturating_add(count as u64);
    }

    /// Gate for FRESH opening `pair_*` BUY entries only.
    /// Callers MUST exempt exits, merges, `is_hedge_taker_rescue`, and
    /// `is_naked_leg_requote`.
    pub fn blocks_fresh_entry(&mut self, asset: &str, now_ms: i64) -> Option<String> {
        if !self.enabled {
            return None;
        }
        if now_ms > self.last_eval_ms {
            self.recompute_global(now_ms, None);
        }
        if self.state == HedgeMarketRegime::TrendShock {
            self.blocked_entries = self.blocked_entries.saturating_add(1);
            let cd = self.cooldown_remaining_sec(now_ms);
            return Some(format!(
                "hedge_regime_trend_shock: {} (cooldown {}s)",
                self.reason, cd
            ));
        }
        let key = asset.trim().to_ascii_uppercase();
        if let Some(m) = self.metrics.get(&key)
            && m.trending
        {
            self.blocked_entries = self.blocked_entries.saturating_add(1);
            return Some(format!(
                "hedge_regime_asset_trend: {key} 单币趋势突破 (6s {:+.1}bps, 30s {:+.1}bps ER {:.2}, 60s {:+.1}bps ER {:.2})",
                m.ret_6s_bps, m.ret_30s_bps, m.er_30s, m.ret_60s_bps, m.er_60s
            ));
        }
        None
    }

    pub fn cooldown_remaining_sec(&self, now_ms: i64) -> i64 {
        if self.state != HedgeMarketRegime::TrendShock || now_ms <= 0 {
            return 0;
        }
        self.cooldown_until_ms.saturating_sub(now_ms).max(0) / 1_000
    }

    pub fn status_view(&self, now_ms: i64) -> HedgeRegimeView {
        let ref_ms = if now_ms > 0 {
            now_ms
        } else {
            self.last_eval_ms
        };
        let global_blocked = self.enabled && self.state == HedgeMarketRegime::TrendShock;
        let assets = self
            .metrics
            .iter()
            .map(|(asset, m)| HedgeAssetRegimeView {
                asset: asset.clone(),
                ret30s_bps: round1(m.ret_30s_bps),
                ret60s_bps: round1(m.ret_60s_bps),
                er30s: round2(m.er_30s),
                er60s: round2(m.er_60s),
                trending: m.trending,
                caution: m.caution,
                blocked: global_blocked || (self.enabled && m.trending),
            })
            .collect();
        HedgeRegimeView {
            enabled: self.enabled,
            state: self.state.as_str().to_string(),
            reason: self.reason.clone(),
            cooldown_remaining_sec: self.cooldown_remaining_sec(ref_ms),
            sync_direction: self.sync_direction.to_string(),
            sync_count: self.sync_count,
            tracked_assets: self.metrics.len(),
            blocked_entries: self.blocked_entries,
            cancelled_resting: self.cancelled_resting,
            assets,
        }
    }

    fn recompute_global(&mut self, now_ms: i64, stress_trigger: Option<(String, i64)>) {
        self.last_eval_ms = now_ms;
        let mut sync_up = 0usize;
        let mut sync_down = 0usize;
        let mut fast_sync_up = 0usize;
        let mut fast_sync_down = 0usize;
        let mut any_trending = false;
        let mut any_caution = false;
        let mut trending_names: Vec<String> = Vec::new();

        for (asset, m) in &self.metrics {
            if m.sync_dir > 0 {
                sync_up += 1;
            } else if m.sync_dir < 0 {
                sync_down += 1;
            }
            if m.fast_sync_dir > 0 {
                fast_sync_up += 1;
            } else if m.fast_sync_dir < 0 {
                fast_sync_down += 1;
            }
            if m.trending {
                any_trending = true;
                trending_names.push(asset.clone());
            }
            if m.caution {
                any_caution = true;
            }
        }

        if sync_up > sync_down && sync_up > 0 {
            self.sync_direction = "up";
            self.sync_count = sync_up;
        } else if sync_down > sync_up && sync_down > 0 {
            self.sync_direction = "down";
            self.sync_count = sync_down;
        } else if sync_up > 0 {
            self.sync_direction = "neutral";
            self.sync_count = sync_up;
        } else {
            self.sync_direction = "neutral";
            self.sync_count = 0;
        }

        let mut shock_trigger: Option<(String, i64)> = stress_trigger;
        let full_cd_ms = self.cooldown_sec * 1_000;

        let fast_sync_count = fast_sync_up.max(fast_sync_down);
        if shock_trigger.is_none() && fast_sync_count >= FAST_SYNC_SHOCK_MIN_ASSETS {
            let dir_cn = if fast_sync_up >= fast_sync_down {
                "同向急拉"
            } else {
                "同向急砸"
            };
            shock_trigger = Some((
                format!(
                    "极速跨币共振：{fast_sync_count} 个币种 6s 内{dir_cn} (>={FAST_SYNC_6S_BPS:.0}bps)，立即暂停新开对冲"
                ),
                full_cd_ms,
            ));
        }

        if shock_trigger.is_none() && self.sync_count >= SYNC_SHOCK_MIN_ASSETS {
            let dir_cn = if self.sync_direction == "up" {
                "同向上冲"
            } else {
                "同向下杀"
            };
            shock_trigger = Some((
                format!(
                    "跨币种共振：{} 个主流币 30s–60s {dir_cn}，暂停新开对冲",
                    self.sync_count
                ),
                full_cd_ms,
            ));
        }

        if shock_trigger.is_none()
            && let Some(btc) = self.metrics.get("BTC")
        {
            let btc_lead = btc.ret_6s_bps.abs() >= BTC_6S_BPS_LEAD
                || (btc.ret_30s_bps.abs() >= BTC_30S_BPS_LEAD && btc.er_30s >= BTC_30S_ER_LEAD)
                || (btc.ret_60s_bps.abs() >= BTC_60S_BPS_LEAD && btc.er_60s >= BTC_60S_ER_LEAD)
                || btc.ret_30s_bps.abs() >= ASSET_30S_BPS_IMPULSE;
            if btc_lead {
                shock_trigger = Some((
                    format!(
                        "BTC 领涨/领跌突破 (6s {:+.1}bps, 30s {:+.1}bps ER {:.2}, 60s {:+.1}bps ER {:.2})",
                        btc.ret_6s_bps, btc.ret_30s_bps, btc.er_30s, btc.ret_60s_bps, btc.er_60s
                    ),
                    full_cd_ms,
                ));
            }
        }

        let prev = self.state;
        let (next_state, next_reason) = if let Some((reason, cd_ms)) = shock_trigger {
            self.cooldown_until_ms = self.cooldown_until_ms.max(now_ms.saturating_add(cd_ms));
            (HedgeMarketRegime::TrendShock, reason)
        } else if prev == HedgeMarketRegime::TrendShock && now_ms < self.cooldown_until_ms {
            (HedgeMarketRegime::TrendShock, self.reason.clone())
        } else if self.sync_count >= 2 {
            let dir_cn = if self.sync_direction == "up" {
                "偏多"
            } else if self.sync_direction == "down" {
                "偏空"
            } else {
                "分化"
            };
            (
                HedgeMarketRegime::Transition,
                format!("趋势预警：{} 个币种{dir_cn}联动，保持警惕", self.sync_count),
            )
        } else if any_trending {
            (
                HedgeMarketRegime::Transition,
                format!(
                    "单币趋势过滤：{} 出现单边突破（仅暂停对应币种开仓）",
                    trending_names.join("/")
                ),
            )
        } else if any_caution {
            (
                HedgeMarketRegime::Transition,
                "短时斜率抬升，观察是否演化为趋势突破".to_string(),
            )
        } else {
            (
                HedgeMarketRegime::Chop,
                "震荡区间，允许双腿挂单".to_string(),
            )
        };

        self.state = next_state;
        self.reason = next_reason.clone();

        if next_state != prev {
            if next_state == HedgeMarketRegime::TrendShock && self.enabled {
                self.pending_drain_reason = Some(next_reason.clone());
            }
            self.transitions.push(HedgeRegimeTransition {
                from: prev,
                to: next_state,
                reason: next_reason,
                at_ms: now_ms,
            });
        }
    }
}

fn compute_asset_metrics(ring: &VecDeque<(i64, f64)>, now_ms: i64) -> AssetWindowMetrics {
    if ring.len() < 2 {
        return AssetWindowMetrics::default();
    }
    let (ret_6s_bps, _) = window_ret_and_er(ring, now_ms, FAST_WINDOW_MS, 2);
    let (ret_30s_bps, er_30s) = window_ret_and_er(ring, now_ms, SHORT_WINDOW_MS, 3);
    let (ret_60s_bps, er_60s) = window_ret_and_er(ring, now_ms, MEDIUM_WINDOW_MS, 3);

    let trending = ret_6s_bps.abs() >= ASSET_6S_BPS_IMPULSE
        || (ret_30s_bps.abs() >= ASSET_30S_BPS_TREND && er_30s >= ASSET_30S_ER_TREND)
        || (ret_60s_bps.abs() >= ASSET_60S_BPS_TREND && er_60s >= ASSET_60S_ER_TREND)
        || ret_30s_bps.abs() >= ASSET_30S_BPS_IMPULSE;

    let caution = !trending
        && ((ret_30s_bps.abs() >= ASSET_30S_BPS_CAUTION && er_30s >= ASSET_30S_ER_CAUTION)
            || (ret_60s_bps.abs() >= ASSET_60S_BPS_CAUTION && er_60s >= ASSET_60S_ER_CAUTION));

    let sync_dir = if ret_30s_bps >= SYNC_30S_BPS || ret_60s_bps >= SYNC_60S_BPS {
        1
    } else if ret_30s_bps <= -SYNC_30S_BPS || ret_60s_bps <= -SYNC_60S_BPS {
        -1
    } else {
        0
    };

    let fast_sync_dir = if ret_6s_bps >= FAST_SYNC_6S_BPS {
        1
    } else if ret_6s_bps <= -FAST_SYNC_6S_BPS {
        -1
    } else {
        0
    };

    AssetWindowMetrics {
        ret_6s_bps,
        ret_30s_bps,
        ret_60s_bps,
        er_30s,
        er_60s,
        trending,
        caution,
        sync_dir,
        fast_sync_dir,
    }
}

fn window_ret_and_er(
    ring: &VecDeque<(i64, f64)>,
    now_ms: i64,
    window_ms: i64,
    min_samples: usize,
) -> (f64, f64) {
    let Some(&(_, latest)) = ring.back() else {
        return (0.0, 0.0);
    };
    let cutoff = now_ms.saturating_sub(window_ms);
    let mut start_idx: Option<usize> = None;
    for (idx, &(ts, _)) in ring.iter().enumerate() {
        if ts >= cutoff {
            start_idx = Some(idx);
            break;
        }
    }
    let Some(i0) = start_idx else {
        return (0.0, 0.0);
    };
    let count = ring.len().saturating_sub(i0);
    if count < min_samples.max(2) {
        return (0.0, 0.0);
    }
    let first = ring[i0].1;
    if first <= 0.0 {
        return (0.0, 0.0);
    }
    let net = latest - first;
    let ret_bps = (net / first) * 10_000.0;
    let mut path = 0.0;
    for i in (i0 + 1)..ring.len() {
        path += (ring[i].1 - ring[i - 1].1).abs();
    }
    let er = if path > 1e-12 {
        (net.abs() / path).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (ret_bps, er)
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn choppy_oscillation_stays_in_chop_and_allows_entries() {
        let mut guard = HedgeRegimeGuard::new(true, 90);
        let t0 = 1_700_000_000_000i64;
        // Oscillate BTC around 60000 +/- 0.05% every 2 seconds (low ER, small net)
        for i in 0..20 {
            let px = if i % 2 == 0 { dec!(60000) } else { dec!(60030) };
            guard.on_spot("BTC", px, t0 + i * 2_000);
        }
        assert_eq!(guard.state(), HedgeMarketRegime::Chop);
        assert!(guard.blocks_fresh_entry("BTC", t0 + 40_000).is_none());
        assert!(guard.blocks_fresh_entry("ETH", t0 + 40_000).is_none());
    }

    #[test]
    fn btc_monotonic_breakout_triggers_global_trend_shock_and_cooldown() {
        let mut guard = HedgeRegimeGuard::new(true, 60);
        let t0 = 1_700_000_000_000i64;
        // Monotonic +0.25% move over 20s (high ER ~ 1.0, ret_30s ~ +25bps)
        for i in 0..11 {
            let px = dec!(60000) + Decimal::from(i * 15);
            guard.on_spot("BTC", px, t0 + i * 2_000);
        }
        assert_eq!(guard.state(), HedgeMarketRegime::TrendShock);
        assert!(guard.take_due_drain().is_some());
        // Blocks not only BTC but also ETH/SOL/XRP due to BTC macro-beta lead
        assert!(guard.blocks_fresh_entry("BTC", t0 + 21_000).is_some());
        assert!(guard.blocks_fresh_entry("ETH", t0 + 21_000).is_some());

        // Still blocked during cooldown even if price goes flat
        for i in 1..15 {
            guard.on_spot("BTC", dec!(60150), t0 + 20_000 + i * 2_000);
        }
        assert_eq!(guard.state(), HedgeMarketRegime::TrendShock);
        assert!(guard.blocks_fresh_entry("ETH", t0 + 50_000).is_some());

        // Recovers to Chop after cooldown expires and 60s window is calm
        let t_calm = t0 + 160_000;
        guard.on_spot("BTC", dec!(60150), t_calm);
        guard.tick(t_calm);
        assert_eq!(guard.state(), HedgeMarketRegime::Chop);
        assert!(guard.blocks_fresh_entry("ETH", t_calm).is_none());
    }

    #[test]
    fn cross_asset_three_coin_sync_triggers_trend_shock() {
        let mut guard = HedgeRegimeGuard::new(true, 90);
        let t0 = 1_700_000_000_000i64;
        // 3 alts (ETH, SOL, XRP) each drop ~12 bps in 20s (below single-asset 18bps
        // threshold, but 3-coin cross-asset sync >= 3 triggers global TrendShock!)
        for i in 0..11 {
            let ts = t0 + i * 2_000;
            let f = Decimal::from(i);
            guard.on_spot("ETH", dec!(3000) - f * dec!(0.38), ts);
            guard.on_spot("SOL", dec!(150) - f * dec!(0.019), ts);
            guard.on_spot("XRP", dec!(2.000) - f * dec!(0.00026), ts);
        }
        assert_eq!(guard.state(), HedgeMarketRegime::TrendShock);
        let view = guard.status_view(t0 + 20_000);
        assert_eq!(view.state, "trend_shock");
        assert_eq!(view.sync_direction, "down");
        assert!(view.sync_count >= 3);
        assert!(guard.blocks_fresh_entry("BTC", t0 + 21_000).is_some());
    }

    #[test]
    fn single_alt_breakout_blocks_only_that_asset() {
        let mut guard = HedgeRegimeGuard::new(true, 90);
        let t0 = 1_700_000_000_000i64;
        // BTC & ETH are flat, only XRP rips +22bps monotonically
        for i in 0..11 {
            let ts = t0 + i * 2_000;
            guard.on_spot("BTC", dec!(60000), ts);
            guard.on_spot("ETH", dec!(3000), ts);
            guard.on_spot("XRP", dec!(2.000) + Decimal::from(i) * dec!(0.00045), ts);
        }
        assert_eq!(guard.state(), HedgeMarketRegime::Transition);
        assert!(guard.blocks_fresh_entry("XRP", t0 + 21_000).is_some());
        assert!(guard.blocks_fresh_entry("BTC", t0 + 21_000).is_none());
        assert!(guard.blocks_fresh_entry("ETH", t0 + 21_000).is_none());
    }

    #[test]
    fn unpaired_stress_escalates_to_trend_shock_and_disabled_gate_passes_all() {
        let mut guard = HedgeRegimeGuard::new(true, 90);
        let t0 = 1_700_000_000_000i64;
        guard.on_unpaired_stress(1, 1, t0);
        assert_eq!(guard.state(), HedgeMarketRegime::TrendShock);
        assert!(guard.blocks_fresh_entry("BTC", t0 + 1_000).is_some());

        guard.set_config(false, 90);
        assert!(guard.blocks_fresh_entry("BTC", t0 + 2_000).is_none());
    }

    #[test]
    fn fast_6s_spot_impulse_and_two_coin_sync_trigger_immediately() {
        let mut guard = HedgeRegimeGuard::new(true, 90);
        let t0 = 1_700_000_000_000i64;
        // 2-coin 6s sync >= 7bps (ETH +8bps, XRP +8bps in 3s)
        guard.on_spot("ETH", dec!(3000), t0);
        guard.on_spot("XRP", dec!(2.000), t0);
        guard.on_spot("ETH", dec!(3002.4), t0 + 3_000);
        guard.on_spot("XRP", dec!(2.0016), t0 + 3_000);
        assert_eq!(guard.state(), HedgeMarketRegime::TrendShock);
        assert!(guard.is_regime_stressed("ETH"));
        assert!(guard.blocks_fresh_entry("SOL", t0 + 3_500).is_some());

        // BTC 6s lead >= 9bps triggers global TrendShock immediately
        let mut btc_guard = HedgeRegimeGuard::new(true, 90);
        btc_guard.on_spot("BTC", dec!(60000), t0);
        btc_guard.on_spot("BTC", dec!(60060), t0 + 4_000);
        assert_eq!(btc_guard.state(), HedgeMarketRegime::TrendShock);
        assert!(btc_guard.blocks_fresh_entry("ETH", t0 + 4_500).is_some());
    }

    #[test]
    fn book_mid_jump_in_5s_triggers_trend_shock_and_ignores_extreme_wings() {
        let mut guard = HedgeRegimeGuard::new(true, 90);
        let t0 = 1_700_000_000_000i64;
        // Extreme wing prices outside [0.15, 0.85] are ignored
        guard.on_book_mid("ETH", "tok_wing", dec!(0.05), t0);
        guard.on_book_mid("ETH", "tok_wing", dec!(0.14), t0 + 2_000);
        assert_eq!(guard.state(), HedgeMarketRegime::Chop);

        // Active band mid jump >= 0.06 in 2s triggers TrendShock immediately
        guard.on_book_mid("ETH", "eth_down", dec!(0.48), t0);
        guard.on_book_mid("ETH", "eth_down", dec!(0.41), t0 + 2_000);
        assert_eq!(guard.state(), HedgeMarketRegime::TrendShock);
        assert!(guard.is_regime_stressed("ETH"));
        assert!(guard.blocks_fresh_entry("XRP", t0 + 2_500).is_some());
    }
}
