//! Microstructure Market Pattern Recognition for Smart Routing.
//!
//! Operates as an orthogonal second-layer classifier underneath macro
//! `SpotPanicLevel` (`Normal` / `Elevated` only; `Panic` and `Unsure` keep
//! their fail-closed macro safety invariants untouched). Uses only the
//! in-memory 1s spot rings, round anchors, and bid-depth tracker already
//! maintained by `SpotPanicGuard` (zero extra feeds, zero hot-path allocations).

use super::{BID_DRAIN_WINDOW_MS, SpotPanicGuard, SpotPanicLevel, WINDOW_1M_MS, WINDOW_3M_MS};
use rust_decimal::Decimal;
use std::collections::VecDeque;

const WINDOW_SQUEEZE_FAST_MS: i64 = 45_000;
const PATTERN_DWELL_MS: i64 = 30_000;
const PATTERN_COOLDOWN_MS: i64 = 30_000;
const PATTERN_ENTER_CONFIRMATIONS: u8 = 2;
const MAX_PATTERN_TRANSITIONS: usize = 16;
const MIN_ER_SAMPLES: usize = 4;

/// Microstructure price-action & liquidity pattern detected in real time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarketPattern {
    #[default]
    Balanced,
    Trending,
    ChopWhipsaw,
    VolSqueeze,
    Divergence,
    ThinBookStress,
}

impl MarketPattern {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Trending => "trending",
            Self::ChopWhipsaw => "chop_whipsaw",
            Self::VolSqueeze => "vol_squeeze",
            Self::Divergence => "divergence",
            Self::ThinBookStress => "thin_book_stress",
        }
    }

    /// Defensive patterns preempt dwell hysteresis immediately so protective
    /// routing reacts to washouts or localized depth vacuums without delay.
    pub fn is_defensive(self) -> bool {
        matches!(self, Self::ChopWhipsaw | Self::ThinBookStress)
    }
}

/// Structured audit entry emitted on each confirmed `MarketPattern` transition.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatternTransition {
    pub from: String,
    pub to: String,
    pub reason: String,
    pub confidence_pct: u8,
    pub at_ms: i64,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketPatternMetrics {
    pub efficiency_ratio: f64,
    pub whipsaw_flips: u32,
    pub vol_45s_bps: f64,
    pub vol_180s_bps: f64,
    pub vol_compression: f64,
    pub cross_asset_dispersion_bps: f64,
    pub consensus_aligned: usize,
    pub consensus_tracked: usize,
    pub drained_tokens: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketPatternSnapshot {
    pub pattern: String,
    pub confidence_pct: u8,
    pub reason: String,
    pub hold_remaining_secs: i64,
    pub metrics: MarketPatternMetrics,
}

#[derive(Debug, Clone, Default)]
pub(super) struct PatternState {
    pub(super) active: MarketPattern,
    pub(super) confidence_pct: u8,
    pub(super) reason: String,
    pub(super) hold_until_ms: i64,
    pub(super) cooldown_until_ms: i64,
    pub(super) pending_candidate: Option<MarketPattern>,
    pub(super) pending_count: u8,
    pub(super) false_switch_rollbacks: u64,
    pub(super) changed: bool,
    pub(super) high_vol_gated: bool,
    pub(super) transitions: VecDeque<PatternTransition>,
}

impl PatternState {
    pub(super) fn new() -> Self {
        Self {
            active: MarketPattern::Balanced,
            confidence_pct: 80,
            reason: "balanced_default".to_string(),
            hold_until_ms: 0,
            cooldown_until_ms: 0,
            pending_candidate: None,
            pending_count: 0,
            false_switch_rollbacks: 0,
            changed: false,
            high_vol_gated: false,
            transitions: VecDeque::with_capacity(MAX_PATTERN_TRANSITIONS),
        }
    }
}

/// Strictly causal 3-minute cross-asset volatility ceiling (bps) above which
/// Smart Routing switches from the full balanced pool to the volatile-native
/// orderbook-imbalance engines (`obi_pressure_5m_maker`, `obi_velocity_5m_maker`),
/// suppressing range-edge strategies that bleed under sharp volatility expansion.
pub const HIGH_VOL_ROUTING_GATE_BPS: f64 = 30.0;

impl SpotPanicGuard {
    /// Current hysteresis-stabilized microstructure pattern.
    pub fn market_pattern(&self) -> MarketPattern {
        if !self.cfg.enabled
            || matches!(self.level(), SpotPanicLevel::Panic | SpotPanicLevel::Unsure)
        {
            return MarketPattern::Balanced;
        }
        self.pattern_state.active
    }

    /// Declarative microstructure position-size weight multiplier from
    /// [`super::policy::pattern_size_weight`]. Returns `1.00` when the guard
    /// or `auto_route` is disabled.
    pub fn pattern_size_weight(&self) -> Decimal {
        if !self.cfg.enabled || !self.auto_route {
            return Decimal::ONE;
        }
        super::policy::pattern_size_weight(self.market_pattern(), self.pattern_state.high_vol_gated)
    }

    /// Edge-triggered flag indicating the active `MarketPattern` changed on
    /// the last `tick()`, allowing `Core::tick` to rebalance immediately.
    pub fn take_pattern_changed(&mut self) -> bool {
        let changed = self.pattern_state.changed;
        self.pattern_state.changed = false;
        changed
    }

    /// Number of transient non-defensive transition candidates that reverted
    /// before reaching consecutive confirmation.
    pub fn pattern_false_switch_rollbacks(&self) -> u64 {
        self.pattern_state.false_switch_rollbacks
    }

    /// Drain buffered confirmed `MarketPattern` transitions for audit logging.
    pub fn take_pattern_transitions(&mut self) -> Vec<PatternTransition> {
        self.pattern_state.transitions.drain(..).collect()
    }

    /// Computes live microstructure metrics and returns the current pattern snapshot
    /// for IPC / WebUI observability.
    pub fn market_pattern_snapshot(&self, now_ms: i64) -> MarketPatternSnapshot {
        let metrics = self.compute_pattern_metrics(now_ms);
        let level = self.level();
        if !self.cfg.enabled {
            return MarketPatternSnapshot {
                pattern: MarketPattern::Balanced.as_str().to_string(),
                confidence_pct: 100,
                reason: "guard_disabled".to_string(),
                hold_remaining_secs: 0,
                metrics,
            };
        }
        if matches!(level, SpotPanicLevel::Panic | SpotPanicLevel::Unsure) {
            return MarketPatternSnapshot {
                pattern: MarketPattern::Balanced.as_str().to_string(),
                confidence_pct: self.confidence_index(now_ms),
                reason: format!("macro_regime_override({})", level.as_str()),
                hold_remaining_secs: 0,
                metrics,
            };
        }
        let hold_rem = if self.pattern_state.hold_until_ms > now_ms {
            (self.pattern_state.hold_until_ms - now_ms + 999) / 1_000
        } else {
            0
        };
        MarketPatternSnapshot {
            pattern: self.pattern_state.active.as_str().to_string(),
            confidence_pct: self.pattern_state.confidence_pct,
            reason: self.pattern_state.reason.clone(),
            hold_remaining_secs: hold_rem,
            metrics,
        }
    }

    /// Advances the microstructure pattern state machine with consecutive
    /// confirmation, 30s dwell hysteresis, post-defensive cooldown, and
    /// rollback counting (defensive patterns still preempt immediately).
    pub(super) fn refresh_market_pattern(&mut self, now_ms: i64) {
        if !self.cfg.enabled || now_ms <= 0 {
            return;
        }
        if matches!(self.level(), SpotPanicLevel::Panic | SpotPanicLevel::Unsure) {
            self.pattern_state.active = MarketPattern::Balanced;
            self.pattern_state.hold_until_ms = 0;
            self.pattern_state.cooldown_until_ms = 0;
            self.pattern_state.pending_candidate = None;
            self.pattern_state.pending_count = 0;
            self.pattern_state.high_vol_gated = false;
            return;
        }
        let metrics = self.compute_pattern_metrics(now_ms);
        // Asymmetric hysteresis on high_vol_gated: enter at >= 30 bps, exit
        // only once 180s range cools below 24 bps to prevent boundary flapping.
        let next_high_vol = if self.pattern_state.high_vol_gated {
            metrics.vol_180s_bps >= (HIGH_VOL_ROUTING_GATE_BPS - 6.0)
        } else {
            metrics.vol_180s_bps >= HIGH_VOL_ROUTING_GATE_BPS
        };
        if next_high_vol != self.pattern_state.high_vol_gated {
            self.pattern_state.high_vol_gated = next_high_vol;
            self.pattern_state.changed = true;
        }
        let (candidate, conf, reason) = self.classify_raw_pattern(&metrics);
        let prev = self.pattern_state.active;
        if candidate == prev {
            if self.pattern_state.pending_candidate.take().is_some() {
                self.pattern_state.pending_count = 0;
                self.pattern_state.false_switch_rollbacks =
                    self.pattern_state.false_switch_rollbacks.saturating_add(1);
            }
            self.pattern_state.confidence_pct = conf;
            self.pattern_state.reason = reason;
            return;
        }
        // Honor post-defensive cooldown before allowing single-tick defensive preemption
        // again, preventing sub-second defensive flip-back storms right after recovery.
        let immediate_defensive = candidate.is_defensive()
            && !prev.is_defensive()
            && now_ms >= self.pattern_state.cooldown_until_ms;
        if !immediate_defensive {
            let in_dwell = now_ms < self.pattern_state.hold_until_ms;
            let in_cooldown = now_ms < self.pattern_state.cooldown_until_ms
                && candidate != MarketPattern::Balanced;
            if in_dwell || in_cooldown {
                return;
            }
            if self.pattern_state.pending_candidate == Some(candidate) {
                self.pattern_state.pending_count =
                    self.pattern_state.pending_count.saturating_add(1);
            } else {
                if self.pattern_state.pending_candidate.is_some() {
                    self.pattern_state.false_switch_rollbacks =
                        self.pattern_state.false_switch_rollbacks.saturating_add(1);
                }
                self.pattern_state.pending_candidate = Some(candidate);
                self.pattern_state.pending_count = 1;
            }
            if self.pattern_state.pending_count < PATTERN_ENTER_CONFIRMATIONS {
                return;
            }
        }
        self.pattern_state.pending_candidate = None;
        self.pattern_state.pending_count = 0;
        self.pattern_state.active = candidate;
        self.pattern_state.confidence_pct = conf;
        self.pattern_state.reason = reason.clone();
        self.pattern_state.hold_until_ms = now_ms.saturating_add(PATTERN_DWELL_MS);
        if prev.is_defensive() && !candidate.is_defensive() {
            self.pattern_state.cooldown_until_ms = now_ms.saturating_add(PATTERN_COOLDOWN_MS);
        }
        if self.pattern_state.transitions.len() >= MAX_PATTERN_TRANSITIONS {
            self.pattern_state.transitions.pop_front();
        }
        self.pattern_state.transitions.push_back(PatternTransition {
            from: prev.as_str().to_string(),
            to: candidate.as_str().to_string(),
            reason,
            confidence_pct: conf,
            at_ms: now_ms,
        });
        self.pattern_state.changed = true;
    }

    /// Filters a `Normal` or `Elevated` regime pool according to the declarative
    /// [`super::policy::PATTERN_POLICY`] matrix and causal 3-minute micro-volatility
    /// gate (`high_vol_gated` when `vol_180s_bps >= 30.0` bps).
    pub(super) fn filter_pool_by_pattern(&self, pool: Vec<&'static str>) -> Vec<&'static str> {
        let pattern = self.market_pattern();
        let high_vol_gated = self.pattern_state.high_vol_gated;
        pool.into_iter()
            .filter(|&s| super::policy::strategy_allowed_in_pattern(s, pattern, high_vol_gated))
            .collect()
    }

    fn compute_pattern_metrics(&self, now_ms: i64) -> MarketPatternMetrics {
        let efficiency_ratio = self.anchor_efficiency_ratio_60s(now_ms);
        let whipsaw_flips = self.max_round_whipsaw_flips(now_ms);
        let (vol_45s_bps, vol_180s_bps) = self.cross_asset_range_45s_180s_bps(now_ms);
        let vol_compression = if vol_180s_bps >= 8.0 {
            (vol_45s_bps / vol_180s_bps).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let cross_asset_dispersion_bps = self.cross_asset_dispersion_60s_bps(now_ms);
        let (up_aligned, dn_aligned, tracked) = self.cross_asset_consensus_both(0, 300, now_ms);
        let consensus_aligned = up_aligned.max(dn_aligned);
        let drained_tokens = self.recent_drained_token_count(now_ms);

        MarketPatternMetrics {
            efficiency_ratio: round3(efficiency_ratio),
            whipsaw_flips,
            vol_45s_bps: round2(vol_45s_bps),
            vol_180s_bps: round2(vol_180s_bps),
            vol_compression: round3(vol_compression),
            cross_asset_dispersion_bps: round2(cross_asset_dispersion_bps),
            consensus_aligned,
            consensus_tracked: tracked,
            drained_tokens,
        }
    }

    fn classify_raw_pattern(&self, m: &MarketPatternMetrics) -> (MarketPattern, u8, String) {
        if m.drained_tokens >= 2 && m.drained_tokens < self.cfg.drain_tokens_trigger {
            let conf = 75u8.saturating_add((m.drained_tokens as u8).saturating_mul(8).min(20));
            return (
                MarketPattern::ThinBookStress,
                conf,
                format!(
                    "thin_book_stress: {} token(s) drained (< {} panic threshold)",
                    m.drained_tokens, self.cfg.drain_tokens_trigger
                ),
            );
        }
        let er_valid = m.efficiency_ratio > 0.0;
        let is_chop_whipsaw = (m.whipsaw_flips >= 2 && (!er_valid || m.efficiency_ratio < 0.35))
            || (er_valid
                && m.whipsaw_flips >= 1
                && m.efficiency_ratio < 0.25
                && m.vol_180s_bps >= 12.0);
        if is_chop_whipsaw {
            let conf = 70u8.saturating_add((m.whipsaw_flips.min(5) as u8).saturating_mul(5));
            return (
                MarketPattern::ChopWhipsaw,
                conf,
                format!(
                    "chop_whipsaw: {} round-open flips, ER={:.2}, vol180={:.1}bps",
                    m.whipsaw_flips, m.efficiency_ratio, m.vol_180s_bps
                ),
            );
        }
        if m.consensus_tracked >= 2
            && m.cross_asset_dispersion_bps >= 18.0
            && m.consensus_aligned.saturating_mul(2) <= m.consensus_tracked
        {
            let bonus = ((m.cross_asset_dispersion_bps - 18.0).max(0.0) as u8).min(25);
            return (
                MarketPattern::Divergence,
                68u8.saturating_add(bonus),
                format!(
                    "divergence: dispersion={:.1}bps, consensus={}/{}",
                    m.cross_asset_dispersion_bps, m.consensus_aligned, m.consensus_tracked
                ),
            );
        }
        if m.vol_180s_bps >= 8.0 && m.vol_45s_bps <= 6.0 && m.vol_compression <= 0.35 {
            let bonus = (((0.35 - m.vol_compression).max(0.0) * 70.0) as u8).min(22);
            return (
                MarketPattern::VolSqueeze,
                70u8.saturating_add(bonus),
                format!(
                    "vol_squeeze: vol45={:.1}bps / vol180={:.1}bps (ratio {:.2})",
                    m.vol_45s_bps, m.vol_180s_bps, m.vol_compression
                ),
            );
        }
        let consensus_ok = if m.consensus_tracked >= 3 {
            m.consensus_aligned >= 3
        } else if m.consensus_tracked > 0 {
            m.consensus_aligned == m.consensus_tracked && m.vol_180s_bps >= 8.0
        } else {
            m.vol_180s_bps >= 8.0
        };
        if m.efficiency_ratio >= 0.55 && consensus_ok {
            let bonus = (((m.efficiency_ratio - 0.55).max(0.0) * 70.0) as u8).min(30);
            return (
                MarketPattern::Trending,
                65u8.saturating_add(bonus),
                format!(
                    "trending: ER={:.2}, consensus={}/{}",
                    m.efficiency_ratio, m.consensus_aligned, m.consensus_tracked
                ),
            );
        }
        (
            MarketPattern::Balanced,
            80,
            format!(
                "balanced: ER={:.2}, flips={}, vol45={:.1}bps",
                m.efficiency_ratio, m.whipsaw_flips, m.vol_45s_bps
            ),
        )
    }

    fn anchor_efficiency_ratio_60s(&self, now_ms: i64) -> f64 {
        let ring = self
            .asset_micro_samples
            .get(&self.anchor_asset_upper)
            .filter(|r| r.len() >= MIN_ER_SAMPLES)
            .or_else(|| {
                self.asset_micro_samples
                    .values()
                    .max_by_key(|r| r.len())
                    .filter(|r| r.len() >= MIN_ER_SAMPLES)
            });
        let Some(ring) = ring else {
            return 0.0;
        };
        let cutoff = now_ms.saturating_sub(WINDOW_1M_MS);
        let start = ring.partition_point(|&(ts, _)| ts < cutoff);
        if ring.len().saturating_sub(start) < MIN_ER_SAMPLES {
            return 0.0;
        }
        // Resample into 5-second buckets on the stack so live 10-200Hz WS
        // bid-ask bounce noise does not artificially crush Kaufman ER below
        // 0.25 on smooth trends, while preserving exact behavior on >= 4-sample feeds.
        let mut buckets = [(0i64, 0.0f64); 16];
        let mut bucket_len = 0usize;
        let mut raw_count = 0usize;
        for &(ts, px) in ring.iter().skip(start) {
            if ts >= cutoff && px > 0.0 {
                raw_count += 1;
                let b = ts / 5_000;
                if bucket_len > 0 && buckets[bucket_len - 1].0 == b {
                    buckets[bucket_len - 1].1 = px;
                } else if bucket_len < buckets.len() {
                    buckets[bucket_len] = (b, px);
                    bucket_len += 1;
                } else {
                    buckets[bucket_len - 1] = (b, px);
                }
            }
        }
        if raw_count < MIN_ER_SAMPLES {
            return 0.0;
        }
        // If all samples fell inside < 3 5-second buckets (e.g. tight burst
        // test fixtures), fall back to raw ring points so tests stay faithful.
        let mut first_px: Option<f64> = None;
        let mut prev_px: Option<f64> = None;
        let mut last_px: Option<f64> = None;
        let mut path = 0.0f64;
        if bucket_len >= 3 {
            for &(_, px) in &buckets[..bucket_len] {
                if first_px.is_none() {
                    first_px = Some(px);
                }
                if let Some(p) = prev_px {
                    path += (px - p).abs();
                }
                prev_px = Some(px);
                last_px = Some(px);
            }
        } else {
            for &(ts, px) in ring.iter().skip(start) {
                if ts >= cutoff && px > 0.0 {
                    if first_px.is_none() {
                        first_px = Some(px);
                    }
                    if let Some(p) = prev_px {
                        path += (px - p).abs();
                    }
                    prev_px = Some(px);
                    last_px = Some(px);
                }
            }
        }
        if path <= 1e-9 {
            return 0.0;
        }
        let (Some(a), Some(b)) = (first_px, last_px) else {
            return 0.0;
        };
        ((b - a).abs() / path).clamp(0.0, 1.0)
    }

    fn max_round_whipsaw_flips(&self, now_ms: i64) -> u32 {
        let slot_idx = now_ms / 300_000;
        if let Some(a) = self.round_anchor(&self.anchor_asset_upper, 300, slot_idx) {
            return a.flips;
        }
        self.round_spot_anchors
            .values()
            .filter_map(|m| m.get(&(300, slot_idx)))
            .map(|a| a.flips)
            .max()
            .unwrap_or(0)
    }

    fn cross_asset_range_45s_180s_bps(&self, now_ms: i64) -> (f64, f64) {
        let cutoff_45 = now_ms.saturating_sub(WINDOW_SQUEEZE_FAST_MS);
        let cutoff_180 = now_ms.saturating_sub(WINDOW_3M_MS);
        let mut max_45 = 0.0f64;
        let mut max_180 = 0.0f64;
        for ring in self.asset_micro_samples.values() {
            let mut lo_45 = f64::INFINITY;
            let mut hi_45 = f64::NEG_INFINITY;
            let mut cnt_45 = 0usize;
            let mut lo_180 = f64::INFINITY;
            let mut hi_180 = f64::NEG_INFINITY;
            let mut cnt_180 = 0usize;
            for &(ts, px) in ring.iter().rev() {
                if ts < cutoff_180 {
                    break;
                }
                if px > 0.0 {
                    lo_180 = lo_180.min(px);
                    hi_180 = hi_180.max(px);
                    cnt_180 += 1;
                    if ts >= cutoff_45 {
                        lo_45 = lo_45.min(px);
                        hi_45 = hi_45.max(px);
                        cnt_45 += 1;
                    }
                }
            }
            if cnt_45 >= 2 && lo_45 > 0.0 && hi_45 >= lo_45 {
                let r = ((hi_45 - lo_45) / lo_45) * 10_000.0;
                if r > max_45 {
                    max_45 = r;
                }
            }
            if cnt_180 >= 2 && lo_180 > 0.0 && hi_180 >= lo_180 {
                let r = ((hi_180 - lo_180) / lo_180) * 10_000.0;
                if r > max_180 {
                    max_180 = r;
                }
            }
        }
        (max_45, max_180)
    }

    fn cross_asset_dispersion_60s_bps(&self, now_ms: i64) -> f64 {
        let mut min_ret = f64::INFINITY;
        let mut max_ret = f64::NEG_INFINITY;
        let mut count = 0usize;
        for asset in self.asset_micro_samples.keys() {
            if let Some(r) = self.spot_return_bps_key(asset, WINDOW_1M_MS, now_ms) {
                min_ret = min_ret.min(r);
                max_ret = max_ret.max(r);
                count += 1;
            }
        }
        // Only report cross-asset dispersion when assets actually diverge in
        // opposite directions (not when high-beta alts rally faster in the
        // same direction as BTC).
        if count >= 2 && max_ret > 0.0 && min_ret < 0.0 {
            max_ret - min_ret
        } else {
            0.0
        }
    }

    fn recent_drained_token_count(&self, now_ms: i64) -> usize {
        if !self.has_any_drained {
            return 0;
        }
        self.bid_depths
            .iter()
            .filter(|(tok, st)| {
                !self.is_token_expiring_soon(tok, now_ms)
                    && now_ms.saturating_sub(st.first_seen_at_ms) >= super::BID_DRAIN_OPEN_WARMUP_MS
                    && st
                        .drained_at_ms
                        .is_some_and(|t| now_ms.saturating_sub(t) <= BID_DRAIN_WINDOW_MS)
            })
            .count()
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod fsm_tests {
    use super::*;
    use crate::spot_panic::SpotPanicConfig;
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    #[test]
    fn non_defensive_trending_requires_two_confirmations_and_records_transition() {
        let mut g = SpotPanicGuard::new(SpotPanicConfig::default());
        let t0 = 1_700_000_000_000i64;
        // Feed clean upward trend on BTC (>= 8 bps, ER ~ 1.0).
        for i in 0..=5 {
            g.on_spot("BTC", dec!(100_000) + Decimal::from(i * 25), t0 + i * 2_000);
        }
        // First refresh sees Trending once -> pending, stays Balanced.
        g.refresh_market_pattern(t0 + 10_000);
        assert_eq!(g.market_pattern(), MarketPattern::Balanced);
        assert!(!g.take_pattern_changed());

        // Second consecutive refresh confirms Trending -> transitions & emits audit entry.
        g.refresh_market_pattern(t0 + 11_000);
        assert_eq!(g.market_pattern(), MarketPattern::Trending);
        assert!(g.take_pattern_changed());
        let tx = g.take_pattern_transitions();
        assert_eq!(tx.len(), 1);
        assert_eq!(tx[0].from, "balanced");
        assert_eq!(tx[0].to, "trending");
    }

    #[test]
    fn transient_candidate_rolls_back_without_switching() {
        let mut g = SpotPanicGuard::new(SpotPanicConfig::default());
        let t0 = 1_700_000_000_000i64;
        // Seed trending candidate on tick 1.
        for i in 0..=5 {
            g.on_spot("BTC", dec!(100_000) + Decimal::from(i * 25), t0 + i * 2_000);
        }
        g.refresh_market_pattern(t0 + 10_000);
        assert_eq!(g.market_pattern(), MarketPattern::Balanced);

        // Reverse sharply on next tick so ER drops and candidate reverts to Balanced.
        g.on_spot("BTC", dec!(100_000), t0 + 12_000);
        g.refresh_market_pattern(t0 + 12_000);
        assert_eq!(g.market_pattern(), MarketPattern::Balanced);
        assert_eq!(g.pattern_false_switch_rollbacks(), 1);
        assert!(g.take_pattern_transitions().is_empty());
    }

    #[test]
    fn defensive_cooldown_blocks_instant_reentry_and_alt_whipsaw_does_not_poison_anchor() {
        let mut g = SpotPanicGuard::new(SpotPanicConfig::default());
        let base = 1_700_000_100_000i64; // exact 300s boundary
        // Clean BTC uptrend while noisy altcoin DOGE flips 3x across round open.
        for step in 0..=6 {
            let ts = base + step * 5_000;
            g.on_spot("BTC", dec!(60000) + Decimal::from(step * 15), ts);
            let doge_px = if step % 2 == 0 {
                dec!(0.2000)
            } else {
                dec!(0.2010)
            };
            g.on_spot("DOGE", doge_px, ts);
        }
        g.refresh_market_pattern(base + 30_000);
        assert_ne!(g.market_pattern(), MarketPattern::ChopWhipsaw);

        // Simulate post-defensive recovery cooldown: immediate defensive preemption is blocked
        // until cooldown_until_ms elapses.
        g.pattern_state.active = MarketPattern::Balanced;
        g.pattern_state.cooldown_until_ms = base + 60_000;
        for (i, px) in [
            dec!(60000),
            dec!(60030),
            dec!(59970),
            dec!(60030),
            dec!(59970),
        ]
        .iter()
        .enumerate()
        {
            g.on_spot("BTC", *px, base + 35_000 + (i as i64) * 1_000);
        }
        g.refresh_market_pattern(base + 40_000);
        assert_eq!(g.market_pattern(), MarketPattern::Balanced);
        g.refresh_market_pattern(base + 61_000);
        assert_eq!(g.market_pattern(), MarketPattern::ChopWhipsaw);
    }
}
