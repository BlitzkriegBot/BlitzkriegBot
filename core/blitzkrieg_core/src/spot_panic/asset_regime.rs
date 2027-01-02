//! Per-asset causal microstructure regime and normalized 3-minute volatility
//! classifier for Smart Routing v3.
//!
//! Replaces the single global BTC-only pattern + cross-asset max volatility
//! switch with per-asset independent modeling so volatility or whipsaw on one
//! altcoin (e.g., DOGE/HYPE) never falsely halts calm majors (e.g., BTC/ETH).
//!
//! All metrics are computed strictly from the bounded in-memory spot rings,
//! round anchors, and bid-depth maps already maintained by [`SpotPanicGuard`]
//! (zero extra feeds, zero lookahead, zero mode branching).

use super::{BID_DRAIN_WINDOW_MS, SpotPanicGuard, SpotPanicLevel, WINDOW_1M_MS, WINDOW_3M_MS};
use serde::{Deserialize, Serialize};

/// Normalized 3-minute spot range (bps) threshold separating dead-calm books
/// from healthy active trading conditions.
pub const ASSET_VOL_ACTIVE_BPS: f64 = 8.0;
/// Normalized 3-minute spot range (bps) threshold entering asset-level high
/// volatility expansion (~top decile of 60h normalized 180s spot volatility).
pub const ASSET_VOL_HIGH_BPS: f64 = 24.0;
/// Normalized 3-minute spot range (bps) threshold triggering single-asset shock
/// halt without halting unaffected assets (sits between 1% macro Elevated and
/// 2% macro Panic / 2.5% per-asset 1m spike so Elevated specialists stay live).
pub const ASSET_VOL_SHOCK_BPS: f64 = 180.0;

const ASSET_VOL_STEP_DOWN_HOLD_MS: i64 = 60_000;
const ASSET_VOL_WARMUP_SPAN_MS: i64 = 30_000;
const ASSET_DWELL_NORMAL_MS: i64 = 20_000;
const ASSET_DWELL_EXPANSION_MS: i64 = 30_000;
const ASSET_DEFENSIVE_COOLDOWN_MS: i64 = 30_000;
const ASSET_ENTER_CONFIRMATIONS: u8 = 2;
const ASSET_MIN_ER_SAMPLES: usize = 4;

/// Asset-relative baseline volatility multiplier derived from 60h real 5m L2
/// realized 180s range quantiles (`BTC/BNB` ~11-12 bps median, `ETH/SOL/XRP`
/// ~13-14 bps, `DOGE/HYPE` ~15 bps).
pub fn asset_vol_beta(asset: &str) -> f64 {
    match asset.trim().to_ascii_uppercase().as_str() {
        "BTC" | "BNB" => 1.00,
        "ETH" | "SOL" | "XRP" => 1.15,
        "DOGE" | "HYPE" => 1.30,
        _ => 1.15,
    }
}

/// Per-asset normalized 3-minute realized micro-volatility tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AssetVolTier {
    /// Sub-8 bps normalized 180s range after warmup (flat / dead-calm tape).
    DeadCalm,
    /// Healthy 8..24 bps normalized 180s range (primary operating regime).
    #[default]
    Active,
    /// Elevated 24..180 bps normalized 180s range (isolated to this asset).
    HighVol,
    /// Single-asset >=180 bps 180s range or active 1m shock cooldown.
    Shock,
}

impl AssetVolTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeadCalm => "dead_calm",
            Self::Active => "active",
            Self::HighVol => "high_vol",
            Self::Shock => "shock",
        }
    }

    pub fn severity(self) -> u8 {
        match self {
            Self::DeadCalm => 0,
            Self::Active => 1,
            Self::HighVol => 2,
            Self::Shock => 3,
        }
    }
}

/// Five mutually exclusive per-asset spot microstructure regimes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AssetSpotRegime {
    /// Calm balanced tape without whipsaw or liquidity drain.
    #[default]
    CalmRange,
    /// Clean directional trend (`ER >= 0.50`, `flips <= 1`, no strong BTC opposition).
    TrendClean,
    /// Directional volatility expansion (`HighVol` with `ER >= 0.40`).
    VolExpansion,
    /// Repeated round-open whipsaw flips or directionless high-vol chop (defensive).
    ChopWhipsaw,
    /// Local token bid-depth drain or single-asset shock (defensive).
    LiquidityStress,
}

impl AssetSpotRegime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CalmRange => "calm_range",
            Self::TrendClean => "trend_clean",
            Self::VolExpansion => "vol_expansion",
            Self::ChopWhipsaw => "chop_whipsaw",
            Self::LiquidityStress => "liquidity_stress",
        }
    }

    /// Defensive regimes preempt dwell hysteresis immediately with zero delay.
    pub fn is_defensive(self) -> bool {
        matches!(self, Self::ChopWhipsaw | Self::LiquidityStress)
    }

    /// Maximum concurrent correlated same-direction entries permitted per round
    /// when trading an asset in this spot regime.
    pub fn same_direction_round_cap(self) -> usize {
        match self {
            Self::TrendClean | Self::CalmRange => 2,
            Self::VolExpansion => 2,
            Self::ChopWhipsaw => 1,
            Self::LiquidityStress => 1,
        }
    }
}

/// Per-asset online regime FSM state held inside [`SpotPanicGuard`].
#[derive(Debug, Clone)]
pub(super) struct AssetRegimeState {
    pub(super) active: AssetSpotRegime,
    pub(super) vol_tier: AssetVolTier,
    pub(super) vol_hold_until_ms: i64,
    pub(super) confidence_pct: u8,
    pub(super) reason: String,
    pub(super) hold_until_ms: i64,
    pub(super) cooldown_until_ms: i64,
    pub(super) pending_candidate: Option<AssetSpotRegime>,
    pub(super) pending_count: u8,
    pub(super) last_eval_ms: i64,
    pub(super) vol_180s_bps: f64,
    pub(super) norm_vol_180s_bps: f64,
    pub(super) efficiency_ratio: f64,
    pub(super) whipsaw_flips: u32,
    pub(super) drained_tokens: usize,
}

impl Default for AssetRegimeState {
    fn default() -> Self {
        Self {
            active: AssetSpotRegime::CalmRange,
            vol_tier: AssetVolTier::Active,
            vol_hold_until_ms: 0,
            confidence_pct: 80,
            reason: "calm_range_default".to_string(),
            hold_until_ms: 0,
            cooldown_until_ms: 0,
            pending_candidate: None,
            pending_count: 0,
            last_eval_ms: 0,
            vol_180s_bps: 0.0,
            norm_vol_180s_bps: 0.0,
            efficiency_ratio: 0.0,
            whipsaw_flips: 0,
            drained_tokens: 0,
        }
    }
}

/// Per-asset Smart Routing v3 observability snapshot returned over IPC and WebUI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetRegimeSnapshot {
    pub asset: String,
    pub spot_regime: String,
    pub vol_tier: String,
    pub vol_180s_bps: f64,
    pub norm_vol_180s_bps: f64,
    pub efficiency_ratio: f64,
    pub whipsaw_flips: u32,
    pub drained_tokens: usize,
    pub confidence_pct: u8,
    pub reason: String,
    pub up_token_regime: Option<String>,
    pub down_token_regime: Option<String>,
    pub allowed_strategies: Vec<String>,
}

impl SpotPanicGuard {
    /// Associate a binary market token with its underlying asset symbol so
    /// bid-depth drain feeds per-asset `LiquidityStress` accurately.
    pub fn register_token_asset(&mut self, token_id: &str, asset: &str) {
        if token_id.is_empty() || asset.trim().is_empty() {
            return;
        }
        self.tick_dirty = true;
        let key = asset.trim().to_ascii_uppercase();
        if !self.token_assets.contains_key(token_id)
            && self.token_assets.len() >= super::MAX_TRACKED_TOKENS * 2
        {
            self.token_assets.retain(|tok, _| {
                self.token_expiries.contains_key(tok) || self.bid_depths.contains_key(tok)
            });
        }
        self.token_assets.insert(token_id.to_string(), key);
    }

    /// Current hysteresis-stabilized `(AssetSpotRegime, AssetVolTier)` for `asset`.
    /// Returns `(CalmRange, Active)` when the guard is disabled or the asset has
    /// not yet accumulated spot history.
    pub fn asset_regime(&self, asset: &str) -> (AssetSpotRegime, AssetVolTier) {
        if !self.cfg.enabled || asset.trim().is_empty() {
            return (AssetSpotRegime::CalmRange, AssetVolTier::Active);
        }
        let key = asset.trim().to_ascii_uppercase();
        self.asset_regimes
            .get(&key)
            .map(|st| (st.active, st.vol_tier))
            .unwrap_or((AssetSpotRegime::CalmRange, AssetVolTier::Active))
    }

    /// Snapshot of all tracked per-asset Smart Routing v3 states sorted by asset name.
    pub fn asset_regime_snapshots(&self) -> Vec<AssetRegimeSnapshot> {
        let macro_level = self.level();
        let mut assets: Vec<String> = self.asset_regimes.keys().cloned().collect();
        assets.sort();
        let mut out = Vec::with_capacity(assets.len());
        for asset in assets {
            let Some(st) = self.asset_regimes.get(&asset) else {
                continue;
            };
            let allowed_strategies: Vec<String> =
                if matches!(macro_level, SpotPanicLevel::Panic | SpotPanicLevel::Unsure) {
                    Vec::new()
                } else {
                    self.active_strategy_pool()
                        .into_iter()
                        .filter(|s| {
                            super::policy::strategy_allowed_for_asset_state(
                                s,
                                macro_level,
                                st.active,
                                st.vol_tier,
                            )
                        })
                        .collect()
                };
            out.push(AssetRegimeSnapshot {
                asset,
                spot_regime: st.active.as_str().to_string(),
                vol_tier: st.vol_tier.as_str().to_string(),
                vol_180s_bps: round2(st.vol_180s_bps),
                norm_vol_180s_bps: round2(st.norm_vol_180s_bps),
                efficiency_ratio: round3(st.efficiency_ratio),
                whipsaw_flips: st.whipsaw_flips,
                drained_tokens: st.drained_tokens,
                confidence_pct: st.confidence_pct,
                reason: st.reason.clone(),
                up_token_regime: None,
                down_token_regime: None,
                allowed_strategies,
            });
        }
        out
    }

    /// Refresh all tracked per-asset regime state machines (called on `tick`).
    pub(super) fn refresh_asset_regimes(&mut self, now_ms: i64) {
        if !self.cfg.enabled || now_ms <= 0 {
            return;
        }
        let keys: Vec<String> = self.asset_micro_samples.keys().cloned().collect();
        for key in keys {
            self.refresh_single_asset_regime(&key, now_ms);
        }
    }

    /// Refresh one asset's regime FSM (throttled to <= 1Hz when called from `on_spot`).
    pub(super) fn refresh_single_asset_regime_throttled(&mut self, asset_key: &str, now_ms: i64) {
        if !self.cfg.enabled || now_ms <= 0 {
            return;
        }
        let should_eval = self
            .asset_regimes
            .get(asset_key)
            .is_none_or(|st| now_ms.saturating_sub(st.last_eval_ms) >= 1_000);
        if should_eval {
            self.refresh_single_asset_regime(asset_key, now_ms);
        }
    }

    fn refresh_single_asset_regime(&mut self, asset_key: &str, now_ms: i64) {
        let vol_180s_bps = self.micro_vol_180s_bps_key(asset_key, now_ms);
        let beta = asset_vol_beta(asset_key);
        let norm_vol_180s_bps = vol_180s_bps / beta;
        let span_ms = self
            .asset_micro_samples
            .get(asset_key)
            .and_then(|ring| match (ring.front(), ring.back()) {
                (Some(&(t0, _)), Some(&(t1, _))) => Some(t1.saturating_sub(t0)),
                _ => None,
            })
            .unwrap_or(0);
        let shock_active = self
            .asset_spike_until_ms
            .get(asset_key)
            .is_some_and(|&until| now_ms < until);
        let raw_vol_tier = if shock_active || norm_vol_180s_bps >= ASSET_VOL_SHOCK_BPS {
            AssetVolTier::Shock
        } else if norm_vol_180s_bps >= ASSET_VOL_HIGH_BPS {
            AssetVolTier::HighVol
        } else if span_ms >= ASSET_VOL_WARMUP_SPAN_MS && norm_vol_180s_bps < ASSET_VOL_ACTIVE_BPS {
            AssetVolTier::DeadCalm
        } else {
            AssetVolTier::Active
        };

        let er_opt = self.asset_efficiency_ratio_60s(asset_key, now_ms);
        let er = er_opt.unwrap_or(0.0);
        let flips = self.asset_round_whipsaw_flips(asset_key, now_ms);
        let drained = self.asset_drained_token_count(asset_key, now_ms);
        let btc_opposes = self.asset_opposed_by_btc(asset_key, now_ms);

        let st = if self.asset_regimes.contains_key(asset_key) {
            self.asset_regimes
                .get_mut(asset_key)
                .expect("asset regime key verified")
        } else {
            self.asset_regimes.entry(asset_key.to_string()).or_default()
        };
        st.last_eval_ms = now_ms;
        st.vol_180s_bps = vol_180s_bps;
        st.norm_vol_180s_bps = norm_vol_180s_bps;
        st.efficiency_ratio = er;
        st.whipsaw_flips = flips;
        st.drained_tokens = drained;

        // Asymmetric volatility tier hysteresis: escalate immediately, hold high
        // tiers for 60s before stepping down.
        let prev_vol = st.vol_tier;
        if raw_vol_tier.severity() >= prev_vol.severity() {
            st.vol_tier = raw_vol_tier;
            if matches!(raw_vol_tier, AssetVolTier::HighVol | AssetVolTier::Shock) {
                st.vol_hold_until_ms = st
                    .vol_hold_until_ms
                    .max(now_ms.saturating_add(ASSET_VOL_STEP_DOWN_HOLD_MS));
            }
        } else if now_ms >= st.vol_hold_until_ms
            || !matches!(prev_vol, AssetVolTier::HighVol | AssetVolTier::Shock)
        {
            st.vol_tier = raw_vol_tier;
        }
        let eff_vol = st.vol_tier;

        let (candidate, conf, reason) = classify_raw_asset_regime(
            asset_key,
            eff_vol,
            norm_vol_180s_bps,
            er_opt,
            flips,
            drained,
            btc_opposes,
        );
        let prev = st.active;
        if candidate == prev {
            st.pending_candidate = None;
            st.pending_count = 0;
            st.confidence_pct = conf;
            st.reason = reason;
            return;
        }

        let immediate_defensive =
            candidate.is_defensive() && !prev.is_defensive() && now_ms >= st.cooldown_until_ms;
        if !immediate_defensive {
            let in_dwell = now_ms < st.hold_until_ms
                && !(candidate == AssetSpotRegime::VolExpansion
                    && eff_vol == AssetVolTier::HighVol);
            let in_cooldown =
                now_ms < st.cooldown_until_ms && candidate != AssetSpotRegime::CalmRange;
            if in_dwell || in_cooldown {
                return;
            }
            if st.pending_candidate == Some(candidate) {
                st.pending_count = st.pending_count.saturating_add(1);
            } else {
                st.pending_candidate = Some(candidate);
                st.pending_count = 1;
            }
            if st.pending_count < ASSET_ENTER_CONFIRMATIONS {
                return;
            }
        }

        st.pending_candidate = None;
        st.pending_count = 0;
        st.active = candidate;
        st.confidence_pct = conf;
        st.reason = reason;
        let dwell_ms = if candidate == AssetSpotRegime::VolExpansion {
            ASSET_DWELL_EXPANSION_MS
        } else {
            ASSET_DWELL_NORMAL_MS
        };
        st.hold_until_ms = now_ms.saturating_add(dwell_ms);
        if prev.is_defensive() && !candidate.is_defensive() {
            st.cooldown_until_ms = now_ms.saturating_add(ASSET_DEFENSIVE_COOLDOWN_MS);
        }
    }

    fn asset_efficiency_ratio_60s(&self, asset_key: &str, now_ms: i64) -> Option<f64> {
        let ring = self.asset_micro_samples.get(asset_key)?;
        if ring.len() < ASSET_MIN_ER_SAMPLES {
            return None;
        }
        let cutoff = now_ms.saturating_sub(WINDOW_1M_MS);
        let start = ring.partition_point(|&(ts, _)| ts < cutoff);
        if ring.len().saturating_sub(start) < ASSET_MIN_ER_SAMPLES {
            return None;
        }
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
        if raw_count < ASSET_MIN_ER_SAMPLES {
            return None;
        }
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
            return None;
        }
        let (a, b) = (first_px?, last_px?);
        Some(((b - a).abs() / path).clamp(0.0, 1.0))
    }

    fn asset_round_whipsaw_flips(&self, asset_key: &str, now_ms: i64) -> u32 {
        let slot_idx = now_ms / 300_000;
        self.round_anchor(asset_key, 300, slot_idx)
            .map(|a| a.flips)
            .unwrap_or(0)
    }

    fn asset_drained_token_count(&self, asset_key: &str, now_ms: i64) -> usize {
        if !self.has_any_drained {
            return 0;
        }
        self.bid_depths
            .iter()
            .filter(|(tok, st)| {
                self.token_assets
                    .get(tok.as_str())
                    .is_some_and(|a| a == asset_key)
                    && !self.is_token_expiring_soon(tok, now_ms)
                    && now_ms.saturating_sub(st.first_seen_at_ms) >= super::BID_DRAIN_OPEN_WARMUP_MS
                    && st
                        .drained_at_ms
                        .is_some_and(|t| now_ms.saturating_sub(t) <= BID_DRAIN_WINDOW_MS)
            })
            .count()
    }

    fn asset_opposed_by_btc(&self, asset_key: &str, now_ms: i64) -> bool {
        if asset_key == "BTC" {
            return false;
        }
        let slot_idx = now_ms / 300_000;
        let Some(asset_ring) = self.asset_micro_samples.get(asset_key) else {
            return false;
        };
        let Some(btc_ring) = self.asset_micro_samples.get("BTC") else {
            return false;
        };
        let (Some(&(a_ts, a_px)), Some(&(b_ts, b_px))) = (asset_ring.back(), btc_ring.back())
        else {
            return false;
        };
        if now_ms.saturating_sub(a_ts) > 30_000 || now_ms.saturating_sub(b_ts) > 30_000 {
            return false;
        }
        let Some(a_anc) = self.round_anchor(asset_key, 300, slot_idx) else {
            return false;
        };
        let Some(b_anc) = self.round_anchor("BTC", 300, slot_idx) else {
            return false;
        };
        if a_anc.open_price <= 0.0 || b_anc.open_price <= 0.0 {
            return false;
        }
        let a_bps = ((a_px - a_anc.open_price) / a_anc.open_price) * 10_000.0;
        let b_bps = ((b_px - b_anc.open_price) / b_anc.open_price) * 10_000.0;
        // Strongly opposing macro anchor: asset moved >= 4 bps in one direction
        // while BTC moved >= 4 bps in the opposite direction.
        a_bps.abs() >= 4.0 && b_bps.abs() >= 4.0 && (a_bps * b_bps) < 0.0
    }
}

fn classify_raw_asset_regime(
    asset: &str,
    vol_tier: AssetVolTier,
    norm_vol_180s_bps: f64,
    er_opt: Option<f64>,
    flips: u32,
    drained_tokens: usize,
    btc_opposes: bool,
) -> (AssetSpotRegime, u8, String) {
    let er = er_opt.unwrap_or(0.0);
    if drained_tokens >= 1 || vol_tier == AssetVolTier::Shock {
        let conf = if vol_tier == AssetVolTier::Shock {
            95
        } else {
            85
        };
        return (
            AssetSpotRegime::LiquidityStress,
            conf,
            format!(
                "{asset} liquidity_stress: drained={drained_tokens}, vol_tier={}, norm_v180={norm_vol_180s_bps:.1}bps",
                vol_tier.as_str()
            ),
        );
    }
    let is_chop = (flips >= 2 && er_opt.is_none_or(|e| e < 0.35))
        || (er_opt.is_some_and(|e| e < 0.25) && flips >= 1 && norm_vol_180s_bps >= 12.0)
        || (vol_tier == AssetVolTier::HighVol && er_opt.is_some_and(|e| e < 0.35));
    if is_chop {
        let conf = 72u8.saturating_add((flips.min(4) as u8).saturating_mul(6));
        return (
            AssetSpotRegime::ChopWhipsaw,
            conf,
            format!(
                "{asset} chop_whipsaw: flips={flips}, ER={er:.2}, norm_v180={norm_vol_180s_bps:.1}bps"
            ),
        );
    }
    if vol_tier == AssetVolTier::HighVol && er_opt.is_none_or(|e| e >= 0.40) {
        let bonus = ((norm_vol_180s_bps - ASSET_VOL_HIGH_BPS).max(0.0) as u8).min(20);
        return (
            AssetSpotRegime::VolExpansion,
            72u8.saturating_add(bonus),
            format!("{asset} vol_expansion: norm_v180={norm_vol_180s_bps:.1}bps, ER={er:.2}"),
        );
    }
    if er_opt.is_some_and(|e| e >= 0.50) && flips <= 1 && norm_vol_180s_bps >= 6.0 && !btc_opposes {
        let bonus = (((er - 0.50).max(0.0) * 60.0) as u8).min(25);
        return (
            AssetSpotRegime::TrendClean,
            70u8.saturating_add(bonus),
            format!(
                "{asset} trend_clean: ER={er:.2}, flips={flips}, norm_v180={norm_vol_180s_bps:.1}bps"
            ),
        );
    }
    (
        AssetSpotRegime::CalmRange,
        80,
        format!(
            "{asset} calm_range: tier={}, ER={er:.2}, flips={flips}, norm_v180={norm_vol_180s_bps:.1}bps",
            vol_tier.as_str()
        ),
    )
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// Keep `WINDOW_3M_MS` explicitly referenced for compile-time alignment with
/// `SpotPanicGuard::micro_vol_180s_bps`.
#[allow(dead_code)]
const _ASSERT_MICRO_WINDOW_3M: i64 = WINDOW_3M_MS;
