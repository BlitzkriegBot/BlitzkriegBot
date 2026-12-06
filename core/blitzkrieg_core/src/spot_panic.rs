//! Spot Panic & Market-Wide Liquidity Drain Circuit Breaker
//! (Regime Detector + Dynamic Strategy Router + Confidence Index).
//!
//! Protects short-volatility / confidence-driven strategies (such as
//! `late_favorite` and momentum strategies) during crypto crash cascades by
//! monitoring two orthogonal market-stress signals in real time:
//!
//! 1. **Macro Spot Crash / Volatility** (anchored on BTC by default):
//!    - 1-minute drop ≥ `BK_SPOT_PANIC_1M_DROP_PCT` (default `2.0%`) → `Panic` (`extreme_panic`)
//!    - 15-minute drop ≥ `BK_SPOT_PANIC_15M_DROP_PCT` (default `3.0%`) → `Panic`
//!    - 1-hour drop ≥ `BK_SPOT_PANIC_1H_DROP_PCT` (default `3.5%`) → `Panic`
//!    - 24-hour drop ≥ `BK_SPOT_PANIC_24H_DROP_PCT` (default `7.0%`) → `Panic`
//!    - 1-hour absolute move ≥ `BK_SPOT_PANIC_ELEVATED_1H_MOVE_PCT` (default `2.0%`)
//!      or 1m drop ≥ 1.0% → `Elevated` (`low_liquidity`, scales opening size by
//!      `BK_SPOT_PANIC_ELEVATED_SCALE`).
//! 2. **Market-Wide Bid-Depth Drain (Orderbook Liquidity Vacuum)**:
//!    - Tracks short-window peak top-3 bid depth per active token (bounded map).
//!    - When ≥ `BK_SPOT_PANIC_DRAIN_TOKENS` (default `2`) tokens simultaneously
//!      lose ≥ `BK_SPOT_PANIC_BID_DRAIN_PCT` (default `70%`) of their bid depth
//!      within 15 seconds, transitions directly into `Panic`.
//!
//! Safety doctrine:
//! - In `Panic` mode (when `auto_route` is enabled), all new opening BUY orders
//!   for non-exempt strategies are hard-rejected (`spot_panic_halt`).
//! - Closing / exit / stop-loss SELL orders are NEVER blocked.
//! - Transitioning into `Panic` fires a one-shot drain trigger so `Core::tick`
//!   immediately cancels resting opening BUY orders for non-exempt strategies.
//! - Strategies explicitly listed in `BK_SPOT_PANIC_EXEMPT_STRATEGIES` (default
//!   the 3 verified +EV `panic_*_maker` strategies) are routed through Regime
//!   Routing and may still trade during `Panic` when enabled by the operator.
//! - Recovery requires all triggers to clear AND the cooldown
//!   (`BK_SPOT_PANIC_COOLDOWN_SECS`, default `1800s`) to elapse.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::collections::{HashMap, HashSet, VecDeque};

pub const DEFAULT_ANCHOR_ASSET: &str = "BTC";
pub const DEFAULT_PANIC_1M_DROP_PCT: Decimal = dec!(2.0);
pub const DEFAULT_PANIC_15M_DROP_PCT: Decimal = dec!(3.0);
pub const DEFAULT_PANIC_1H_DROP_PCT: Decimal = dec!(3.5);
pub const DEFAULT_PANIC_24H_DROP_PCT: Decimal = dec!(7.0);
pub const DEFAULT_ELEVATED_1H_MOVE_PCT: Decimal = dec!(2.0);
pub const DEFAULT_ELEVATED_SIZE_SCALE: Decimal = dec!(0.50);
pub const DEFAULT_BID_DRAIN_PCT: Decimal = dec!(85.0);
pub const DEFAULT_BID_DRAIN_MIN_BASELINE: Decimal = dec!(200);
pub const DEFAULT_DRAIN_TOKENS_TRIGGER: usize = 4;
pub const DEFAULT_COOLDOWN_SECS: i64 = 300;
/// Minimum time (secs) spent in `Elevated` after stepping down from `Panic`
/// before `Normal` (`calm/*` strategies) may resume — prevents post-crash
/// dead-cat bounces from immediately re-enabling low-volatility strategies.
pub const DEFAULT_PANIC_RECOVERY_ELEVATED_SECS: i64 = 300;
/// Maximum opening BUY entry price permitted in `Elevated` / `Panic` regimes
/// (`0` or `>= 1` disables). Cuts poor risk/reward 0.86–0.92 entries during
/// high-volatility whipsaw while preserving the 0.70–0.85 sweet spot.
pub const DEFAULT_HIGH_VOL_MAX_ENTRY_PX: Decimal = dec!(0.85);
/// Tokens within this many seconds of round expiry are exempt from
/// `bid_depth_vacuum` detection so normal end-of-round market-maker
/// withdrawals do not false-trigger a 300s `Panic` lockdown.
pub const DEFAULT_EXPIRY_EXEMPT_SECS: i64 = 45;

const WINDOW_1M_MS: i64 = 60_000;
const WINDOW_15M_MS: i64 = 15 * 60_000;
const WINDOW_1H_MS: i64 = 60 * 60_000;
const WINDOW_24H_MS: i64 = 24 * 60 * 60_000;
const BID_DRAIN_WINDOW_MS: i64 = 15_000;
const BID_DRAIN_OPEN_WARMUP_MS: i64 = 20_000;
const BID_DRAIN_MIN_SPOT_MOVE_PCT: Decimal = dec!(0.30);
const MAX_FAST_SAMPLES: usize = 120;
const MAX_SLOW_SAMPLES: usize = 1_500;
const MAX_TRACKED_TOKENS: usize = 128;

/// Default confidence floor below which the regime classifier enters
/// first-class [`SpotPanicLevel::Unsure`] (fail-closed: close-only, no forced strategy).
pub const DEFAULT_UNSURE_CONFIDENCE_FLOOR: u8 = 60;
/// Maximum age (ms) of the anchor spot feed before the regime classifier
/// refuses to assert Normal/Elevated and reports [`SpotPanicLevel::Unsure`].
pub const DEFAULT_SPOT_STALE_UNSURE_MS: i64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpotPanicLevel {
    Normal,
    Elevated,
    Panic,
    /// v0.4.5 Step 2: explicit first-class uncertainty state.
    /// Behavior is fail-closed: reduce exposure / close-only (block all new
    /// entries, recommend zero strategies — never force a strategy pick).
    Unsure,
}

impl SpotPanicLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            SpotPanicLevel::Normal => "normal",
            SpotPanicLevel::Elevated => "elevated",
            SpotPanicLevel::Panic => "panic",
            SpotPanicLevel::Unsure => "unsure",
        }
    }
}

/// Structured regime classification output with explicit confidence (v0.4.5 Step 2).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegimeAssessment {
    pub level: String,
    pub wire_name: String,
    pub confidence_pct: u8,
    pub is_unsure: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotPanicTransition {
    pub from: SpotPanicLevel,
    pub to: SpotPanicLevel,
    pub reason: String,
    pub at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct SpotPanicConfig {
    pub enabled: bool,
    pub auto_route: bool,
    pub anchor_asset: String,
    pub panic_1m_drop_pct: Decimal,
    pub panic_15m_drop_pct: Decimal,
    pub panic_1h_drop_pct: Decimal,
    pub panic_24h_drop_pct: Decimal,
    pub elevated_1h_move_pct: Decimal,
    pub elevated_size_scale: Decimal,
    pub bid_drain_pct: Decimal,
    pub bid_drain_min_baseline: Decimal,
    pub drain_tokens_trigger: usize,
    pub cooldown_secs: i64,
    pub panic_recovery_elevated_secs: i64,
    pub us_session_floor_elevated: bool,
    pub high_vol_max_entry_px: Decimal,
    pub expiry_exempt_secs: i64,
    pub exempt_strategies: HashSet<String>,
}

impl Default for SpotPanicConfig {
    fn default() -> Self {
        let mut exempt_strategies = HashSet::new();
        for s in [
            "panic_flight_winner_maker",
            "panic_spot_crush_maker",
            "panic_v_reversal_maker",
            "panic_sharp_60s_trend_maker",
            "panic_open_shock_follow_maker",
            "panic_cascade_4asset_crush_maker",
            "panic_sharp_30s_flush_maker",
            "panic_range_break_snap_maker",
            "panic_alt_lag_catchup_maker",
            "panic_btc_60s_dominance_maker",
            "panic_4asset_8bps_swarm_maker",
            "panic_early_btc_eth_shock_maker",
            "panic_open_extreme_25bps_maker",
            "panic_eth_60s_flush_sync_maker",
            "panic_rebound_rocket_maker",
            "panic_5s_flash_impulse_maker",
            "panic_above_avg_disloc_maker",
            "panic_tri_30s_cascade_maker",
            "panic_btc_eth_crash_sync_maker",
        ] {
            exempt_strategies.insert(s.to_string());
        }
        Self {
            enabled: true,
            auto_route: true,
            anchor_asset: DEFAULT_ANCHOR_ASSET.to_string(),
            panic_1m_drop_pct: DEFAULT_PANIC_1M_DROP_PCT,
            panic_15m_drop_pct: DEFAULT_PANIC_15M_DROP_PCT,
            panic_1h_drop_pct: DEFAULT_PANIC_1H_DROP_PCT,
            panic_24h_drop_pct: DEFAULT_PANIC_24H_DROP_PCT,
            elevated_1h_move_pct: DEFAULT_ELEVATED_1H_MOVE_PCT,
            elevated_size_scale: DEFAULT_ELEVATED_SIZE_SCALE,
            bid_drain_pct: DEFAULT_BID_DRAIN_PCT,
            bid_drain_min_baseline: DEFAULT_BID_DRAIN_MIN_BASELINE,
            drain_tokens_trigger: DEFAULT_DRAIN_TOKENS_TRIGGER,
            cooldown_secs: DEFAULT_COOLDOWN_SECS,
            panic_recovery_elevated_secs: DEFAULT_PANIC_RECOVERY_ELEVATED_SECS,
            us_session_floor_elevated: true,
            high_vol_max_entry_px: DEFAULT_HIGH_VOL_MAX_ENTRY_PX,
            expiry_exempt_secs: DEFAULT_EXPIRY_EXEMPT_SECS,
            exempt_strategies,
        }
    }
}

impl SpotPanicConfig {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }

    pub fn from_env_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut cfg = Self::default();
        if let Some(raw) = lookup("BK_SPOT_PANIC_ENABLED") {
            let v = raw.trim().to_ascii_lowercase();
            cfg.enabled = !matches!(v.as_str(), "0" | "false" | "off" | "no");
        }
        if let Some(raw) = lookup("BK_AUTO_STRATEGY_ROUTE") {
            let v = raw.trim().to_ascii_lowercase();
            cfg.auto_route = !matches!(v.as_str(), "0" | "false" | "off" | "no");
        }
        if let Some(raw) = lookup("BK_SPOT_PANIC_ANCHOR_ASSET")
            && !raw.trim().is_empty()
        {
            cfg.anchor_asset = raw.trim().to_ascii_uppercase();
        }
        if let Some(v) = parse_pos_dec(lookup("BK_SPOT_PANIC_1M_DROP_PCT")) {
            cfg.panic_1m_drop_pct = v;
        }
        if let Some(v) = parse_pos_dec(lookup("BK_SPOT_PANIC_15M_DROP_PCT")) {
            cfg.panic_15m_drop_pct = v;
        }
        if let Some(v) = parse_pos_dec(lookup("BK_SPOT_PANIC_1H_DROP_PCT")) {
            cfg.panic_1h_drop_pct = v;
        }
        if let Some(v) = parse_pos_dec(lookup("BK_SPOT_PANIC_24H_DROP_PCT")) {
            cfg.panic_24h_drop_pct = v;
        }
        if let Some(v) = parse_pos_dec(lookup("BK_SPOT_PANIC_ELEVATED_1H_MOVE_PCT")) {
            cfg.elevated_1h_move_pct = v;
        }
        if let Some(v) = parse_pos_dec(lookup("BK_SPOT_PANIC_ELEVATED_SCALE"))
            && v <= Decimal::ONE
        {
            cfg.elevated_size_scale = v;
        }
        if let Some(v) = parse_pos_dec(lookup("BK_SPOT_PANIC_BID_DRAIN_PCT"))
            && v < dec!(100)
        {
            cfg.bid_drain_pct = v;
        }
        if let Some(v) = lookup("BK_SPOT_PANIC_DRAIN_TOKENS")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|&n| n >= 1)
        {
            cfg.drain_tokens_trigger = v;
        }
        if let Some(v) = lookup("BK_SPOT_PANIC_COOLDOWN_SECS")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&n| n >= 0)
        {
            cfg.cooldown_secs = v;
        }
        if let Some(v) = lookup("BK_SPOT_PANIC_RECOVERY_ELEVATED_SECS")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&n| n >= 0)
        {
            cfg.panic_recovery_elevated_secs = v;
        }
        if let Some(raw) = lookup("BK_SPOT_PANIC_US_SESSION_FLOOR_ELEVATED") {
            let v = raw.trim().to_ascii_lowercase();
            cfg.us_session_floor_elevated = !matches!(v.as_str(), "0" | "false" | "off" | "no");
        }
        if let Some(raw) = lookup("BK_SPOT_PANIC_HIGH_VOL_MAX_ENTRY_PX")
            && let Ok(v) = raw.trim().parse::<Decimal>()
            && v >= Decimal::ZERO
        {
            cfg.high_vol_max_entry_px = v;
        }
        if let Some(v) = lookup("BK_SPOT_PANIC_EXPIRY_EXEMPT_SEC")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&n| n >= 0)
        {
            cfg.expiry_exempt_secs = v;
        }
        if let Some(raw) = lookup("BK_SPOT_PANIC_EXEMPT_STRATEGIES") {
            cfg.exempt_strategies = raw
                .split([',', ';'])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        cfg
    }
}

fn parse_pos_dec(raw: Option<String>) -> Option<Decimal> {
    raw.and_then(|s| s.trim().parse::<Decimal>().ok())
        .filter(|d| *d > Decimal::ZERO)
}

#[derive(Debug, Clone)]
struct BidDepthState {
    first_seen_at_ms: i64,
    peak_depth: Decimal,
    peak_at_ms: i64,
    last_depth: Decimal,
    last_at_ms: i64,
    drained_at_ms: Option<i64>,
}

/// Bounded online Spot Panic & Liquidity Drain guard + Regime Router.
#[derive(Debug, Clone)]
pub struct SpotPanicGuard {
    cfg: SpotPanicConfig,
    /// 500ms-bucketed samples for 1m window (max 120 entries).
    fast_samples: VecDeque<(i64, Decimal)>,
    /// 1-minute downsampled samples for 15m/1h/24h windows (max 1500 entries).
    slow_samples: VecDeque<(i64, Decimal)>,
    /// Per-token recent bid-depth tracker (bounded to MAX_TRACKED_TOKENS).
    bid_depths: HashMap<String, BidDepthState>,
    /// Known round expiry timestamps per token (`expires_at_ms`, bounded).
    token_expiries: HashMap<String, i64>,
    level: SpotPanicLevel,
    auto_route: bool,
    last_reason: String,
    panic_until_ms: i64,
    elevated_until_ms: i64,
    drain_pending: bool,
    pending_transitions: VecDeque<SpotPanicTransition>,
}

impl Default for SpotPanicGuard {
    fn default() -> Self {
        Self::new(SpotPanicConfig::default())
    }
}

impl SpotPanicGuard {
    pub fn new(cfg: SpotPanicConfig) -> Self {
        let auto_route = cfg.auto_route;
        Self {
            cfg,
            fast_samples: VecDeque::with_capacity(MAX_FAST_SAMPLES),
            slow_samples: VecDeque::with_capacity(64),
            bid_depths: HashMap::new(),
            token_expiries: HashMap::new(),
            level: SpotPanicLevel::Normal,
            auto_route,
            last_reason: String::new(),
            panic_until_ms: 0,
            elevated_until_ms: 0,
            drain_pending: false,
            pending_transitions: VecDeque::new(),
        }
    }

    pub fn disabled() -> Self {
        Self::new(SpotPanicConfig::disabled())
    }

    pub fn from_env_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::new(SpotPanicConfig::from_env_lookup(lookup))
    }

    pub fn is_enabled(&self) -> bool {
        self.cfg.enabled
    }

    pub fn level(&self) -> SpotPanicLevel {
        if !self.cfg.enabled {
            return SpotPanicLevel::Normal;
        }
        self.level
    }

    pub fn is_panic(&self) -> bool {
        self.level() == SpotPanicLevel::Panic
    }

    pub fn is_elevated(&self) -> bool {
        self.level() == SpotPanicLevel::Elevated
    }

    pub fn last_reason(&self) -> &str {
        &self.last_reason
    }

    pub fn elevated_size_scale(&self) -> Decimal {
        self.cfg.elevated_size_scale
    }

    pub fn is_strategy_exempt(&self, strategy: &str) -> bool {
        self.cfg.exempt_strategies.contains(strategy)
    }

    pub fn auto_route_enabled(&self) -> bool {
        self.auto_route
    }

    pub fn set_auto_route(&mut self, enabled: bool) {
        self.auto_route = enabled;
    }

    pub fn is_unsure(&self) -> bool {
        self.level() == SpotPanicLevel::Unsure
    }

    pub fn regime_wire_name(&self) -> &'static str {
        match self.level() {
            SpotPanicLevel::Normal => "normal_confidence",
            SpotPanicLevel::Elevated => "low_liquidity",
            SpotPanicLevel::Panic => "extreme_panic",
            SpotPanicLevel::Unsure => "unsure",
        }
    }

    pub fn cooldown_remaining_secs(&self, now_ms: i64) -> i64 {
        match self.level() {
            SpotPanicLevel::Panic => (self.panic_until_ms.saturating_sub(now_ms) + 999) / 1_000,
            SpotPanicLevel::Elevated => {
                (self.elevated_until_ms.saturating_sub(now_ms) + 999) / 1_000
            }
            SpotPanicLevel::Normal | SpotPanicLevel::Unsure => 0,
        }
    }

    /// v0.4.5 Step 2: evaluate regime with explicit confidence & uncertainty.
    /// Returns `SpotPanicLevel::Unsure` (fail-closed) whenever the anchor feed
    /// is missing/stale or confidence drops below `DEFAULT_UNSURE_CONFIDENCE_FLOOR`
    /// outside an active confirmed `Panic`.
    pub fn assess_regime(&self, now_ms: i64) -> (SpotPanicLevel, RegimeAssessment) {
        if !self.cfg.enabled {
            let a = RegimeAssessment {
                level: "normal".to_string(),
                wire_name: "normal_confidence".to_string(),
                confidence_pct: 100,
                is_unsure: false,
                reason: "guard_disabled".to_string(),
            };
            return (SpotPanicLevel::Normal, a);
        }
        let conf = self.confidence_index(now_ms);
        let last_spot_ts = self.fast_samples.back().map(|(t, _)| *t);
        let spot_missing_or_stale = match last_spot_ts {
            None => true,
            Some(t) => now_ms > 0 && now_ms.saturating_sub(t) > DEFAULT_SPOT_STALE_UNSURE_MS,
        };
        let (eff_level, reason) = if self.level == SpotPanicLevel::Panic {
            (SpotPanicLevel::Panic, self.last_reason.clone())
        } else if self.level == SpotPanicLevel::Unsure {
            (SpotPanicLevel::Unsure, self.last_reason.clone())
        } else if spot_missing_or_stale {
            (
                SpotPanicLevel::Unsure,
                "anchor_spot_missing_or_stale".to_string(),
            )
        } else if self.level == SpotPanicLevel::Normal && conf < DEFAULT_UNSURE_CONFIDENCE_FLOOR {
            (
                SpotPanicLevel::Unsure,
                format!("low_confidence({conf}% < {DEFAULT_UNSURE_CONFIDENCE_FLOOR}%)"),
            )
        } else {
            (self.level, self.last_reason.clone())
        };
        let wire = match eff_level {
            SpotPanicLevel::Normal => "normal_confidence",
            SpotPanicLevel::Elevated => "low_liquidity",
            SpotPanicLevel::Panic => "extreme_panic",
            SpotPanicLevel::Unsure => "unsure",
        };
        let assessment = RegimeAssessment {
            level: eff_level.as_str().to_string(),
            wire_name: wire.to_string(),
            confidence_pct: if eff_level == SpotPanicLevel::Unsure && spot_missing_or_stale {
                0
            } else {
                conf
            },
            is_unsure: eff_level == SpotPanicLevel::Unsure,
            reason,
        };
        (eff_level, assessment)
    }

    /// Explicitly transition the classifier into fail-closed `Unsure` state.
    pub fn enter_unsure(&mut self, reason: String, now_ms: i64) {
        self.last_reason = reason.clone();
        if self.level != SpotPanicLevel::Unsure {
            self.transition_to(SpotPanicLevel::Unsure, reason, now_ms);
        }
    }

    pub fn exempt_strategies_sorted(&self) -> Vec<String> {
        let mut v: Vec<String> = self.cfg.exempt_strategies.iter().cloned().collect();
        v.sort();
        v
    }

    pub fn recommended_strategies(&self) -> Vec<&'static str> {
        match self.level() {
            SpotPanicLevel::Normal => vec![
                "late_favorite",
                "consensus_favorite",
                "whale_follow",
                "mid_dip_snapback_maker",
                "calm_mid_spot_drift_maker",
                "calm_range_breakout_maker",
                "mid_spot_accel_maker",
                "btc_eth_pair_sync_maker",
                "late_fav_lockin_maker",
                "open_dip_reclaim_maker",
                "calm_late_lockin_maker",
                "calm_open_15s_impulse_maker",
                "calm_mid_4asset_burst_maker",
                "calm_mid_dip_reclaim_30s_maker",
                "calm_mid_30s_breakout_maker",
                "calm_mid_btc_open_sync_maker",
                "calm_mid_60s_momentum_maker",
                "calm_btc_30s_lead_all_maker",
                "calm_tight_spread_30s_trend_maker",
                "calm_btc_5s_snap_maker",
                "calm_tight_spread_burst_maker",
                "calm_mid_30s_tri_sync_maker",
                "calm_range_rebound_mid_maker",
                "calm_eth_30s_lead_all_maker",
                "calm_btc_open_14bps_sync_maker",
                "calm_mid_8bps_swarm_maker",
                "calm_open_18bps_trend_maker",
                "calm_sol_open_lead_maker",
            ],
            SpotPanicLevel::Elevated => vec![
                "mid_dip_snapback_maker",
                "mid_spot_accel_maker",
                "btc_eth_pair_sync_maker",
                "late_fav_lockin_maker",
                "late_favorite",
                "consensus_favorite",
                "elevated_dual_major_sync_maker",
                "elevated_early_vol_jump_maker",
                "elevated_consensus_surge_maker",
                "elevated_vol_breakout_maker",
                "elevated_range_expand_maker",
                "elevated_rebound_snap_maker",
                "elevated_btc_30s_vol_lead_maker",
                "elevated_btc_5s_vol_snap_maker",
                "elevated_sol_eth_open_vol_maker",
                "elevated_btc_eth_open_vol_maker",
                "elevated_tri_30s_surge_maker",
                "elevated_8bps_swarm_vol_maker",
                "elevated_eth_30s_vol_lead_maker",
                "elevated_4asset_vol_sync_maker",
                "elevated_open_18bps_vol_maker",
                "elevated_tight_spread_vol_maker",
            ],
            SpotPanicLevel::Panic => vec![
                "panic_spot_crush_maker",
                "panic_flight_winner_maker",
                "panic_v_reversal_maker",
                "panic_sharp_60s_trend_maker",
                "panic_open_shock_follow_maker",
                "panic_cascade_4asset_crush_maker",
                "panic_sharp_30s_flush_maker",
                "panic_range_break_snap_maker",
                "panic_alt_lag_catchup_maker",
                "panic_btc_60s_dominance_maker",
                "panic_4asset_8bps_swarm_maker",
                "panic_early_btc_eth_shock_maker",
                "panic_open_extreme_25bps_maker",
                "panic_eth_60s_flush_sync_maker",
                "panic_rebound_rocket_maker",
                "panic_5s_flash_impulse_maker",
                "panic_above_avg_disloc_maker",
                "panic_tri_30s_cascade_maker",
                "panic_btc_eth_crash_sync_maker",
            ],
            // Fail-closed: never force a strategy pick when regime is unsure.
            SpotPanicLevel::Unsure => Vec::new(),
        }
    }

    /// Curated +EV strategy pool for the current regime (verified OOS-positive
    /// on 107-round 5m replay so auto-route / Shadow Engine 2.0 routes only
    /// proven +EV makers with high order coverage across all 3 regimes).
    pub fn eligible_pool_for_regime(&self) -> Vec<&'static str> {
        match self.level() {
            SpotPanicLevel::Normal => vec![
                "late_favorite",
                "consensus_favorite",
                "fresh_breakout",
                "whale_follow",
                "btc_eth_pair_sync_maker",
                "calm_late_lockin_maker",
                "calm_mid_spot_drift_maker",
                "calm_range_breakout_maker",
                "late_fav_lockin_maker",
                "mid_dip_snapback_maker",
                "mid_spot_accel_maker",
                "open_dip_reclaim_maker",
                "calm_open_15s_impulse_maker",
                "calm_mid_4asset_burst_maker",
                "calm_mid_dip_reclaim_30s_maker",
                "calm_mid_30s_breakout_maker",
                "calm_mid_btc_open_sync_maker",
                "calm_mid_60s_momentum_maker",
                "calm_btc_30s_lead_all_maker",
                "calm_tight_spread_30s_trend_maker",
                "calm_btc_5s_snap_maker",
                "calm_tight_spread_burst_maker",
                "calm_mid_30s_tri_sync_maker",
                "calm_range_rebound_mid_maker",
                "calm_eth_30s_lead_all_maker",
                "calm_btc_open_14bps_sync_maker",
                "calm_mid_8bps_swarm_maker",
                "calm_open_18bps_trend_maker",
                "calm_sol_open_lead_maker",
            ],
            SpotPanicLevel::Elevated => vec![
                "late_favorite",
                "consensus_favorite",
                "whale_follow",
                "btc_eth_pair_sync_maker",
                "late_fav_lockin_maker",
                "mid_dip_snapback_maker",
                "mid_spot_accel_maker",
                "elevated_dual_major_sync_maker",
                "elevated_early_vol_jump_maker",
                "elevated_consensus_surge_maker",
                "elevated_vol_breakout_maker",
                "elevated_range_expand_maker",
                "elevated_rebound_snap_maker",
                "elevated_btc_30s_vol_lead_maker",
                "elevated_btc_5s_vol_snap_maker",
                "elevated_sol_eth_open_vol_maker",
                "elevated_btc_eth_open_vol_maker",
                "elevated_tri_30s_surge_maker",
                "elevated_8bps_swarm_vol_maker",
                "elevated_eth_30s_vol_lead_maker",
                "elevated_4asset_vol_sync_maker",
                "elevated_open_18bps_vol_maker",
                "elevated_tight_spread_vol_maker",
            ],
            SpotPanicLevel::Panic => vec![
                "panic_flight_winner_maker",
                "panic_spot_crush_maker",
                "panic_v_reversal_maker",
                "panic_sharp_60s_trend_maker",
                "panic_open_shock_follow_maker",
                "panic_cascade_4asset_crush_maker",
                "panic_sharp_30s_flush_maker",
                "panic_range_break_snap_maker",
                "panic_alt_lag_catchup_maker",
                "panic_btc_60s_dominance_maker",
                "panic_4asset_8bps_swarm_maker",
                "panic_early_btc_eth_shock_maker",
                "panic_open_extreme_25bps_maker",
                "panic_eth_60s_flush_sync_maker",
                "panic_rebound_rocket_maker",
                "panic_5s_flash_impulse_maker",
                "panic_above_avg_disloc_maker",
                "panic_tri_30s_cascade_maker",
                "panic_btc_eth_crash_sync_maker",
            ],
            SpotPanicLevel::Unsure => Vec::new(),
        }
    }

    /// Full universe of built-in +EV strategies managed by automatic regime routing.
    pub fn managed_strategies(&self) -> &'static [&'static str] {
        &[
            "late_favorite",
            "consensus_favorite",
            "fresh_breakout",
            "whale_follow",
            "btc_eth_pair_sync_maker",
            "calm_late_lockin_maker",
            "calm_mid_spot_drift_maker",
            "calm_range_breakout_maker",
            "late_fav_lockin_maker",
            "mid_dip_snapback_maker",
            "mid_spot_accel_maker",
            "open_dip_reclaim_maker",
            "calm_open_15s_impulse_maker",
            "calm_mid_4asset_burst_maker",
            "calm_mid_dip_reclaim_30s_maker",
            "calm_mid_30s_breakout_maker",
            "calm_mid_btc_open_sync_maker",
            "calm_mid_60s_momentum_maker",
            "calm_btc_30s_lead_all_maker",
            "calm_tight_spread_30s_trend_maker",
            "calm_btc_5s_snap_maker",
            "calm_tight_spread_burst_maker",
            "calm_mid_30s_tri_sync_maker",
            "calm_range_rebound_mid_maker",
            "calm_eth_30s_lead_all_maker",
            "calm_btc_open_14bps_sync_maker",
            "calm_mid_8bps_swarm_maker",
            "calm_open_18bps_trend_maker",
            "calm_sol_open_lead_maker",
            "elevated_dual_major_sync_maker",
            "elevated_early_vol_jump_maker",
            "elevated_consensus_surge_maker",
            "elevated_vol_breakout_maker",
            "elevated_range_expand_maker",
            "elevated_rebound_snap_maker",
            "elevated_btc_30s_vol_lead_maker",
            "elevated_btc_5s_vol_snap_maker",
            "elevated_sol_eth_open_vol_maker",
            "elevated_btc_eth_open_vol_maker",
            "elevated_tri_30s_surge_maker",
            "elevated_8bps_swarm_vol_maker",
            "elevated_eth_30s_vol_lead_maker",
            "elevated_4asset_vol_sync_maker",
            "elevated_open_18bps_vol_maker",
            "elevated_tight_spread_vol_maker",
            "panic_flight_winner_maker",
            "panic_spot_crush_maker",
            "panic_v_reversal_maker",
            "panic_sharp_60s_trend_maker",
            "panic_open_shock_follow_maker",
            "panic_cascade_4asset_crush_maker",
            "panic_sharp_30s_flush_maker",
            "panic_range_break_snap_maker",
            "panic_alt_lag_catchup_maker",
            "panic_btc_60s_dominance_maker",
            "panic_4asset_8bps_swarm_maker",
            "panic_early_btc_eth_shock_maker",
            "panic_open_extreme_25bps_maker",
            "panic_eth_60s_flush_sync_maker",
            "panic_rebound_rocket_maker",
            "panic_5s_flash_impulse_maker",
            "panic_above_avg_disloc_maker",
            "panic_tri_30s_cascade_maker",
            "panic_btc_eth_crash_sync_maker",
        ]
    }

    /// Computes a 0..=100 Confidence Index from live spot drawdown & bid-depth drain.
    pub fn confidence_index(&self, now_ms: i64) -> u8 {
        if !self.cfg.enabled {
            return 100;
        }
        let mut score: i32 = match self.level {
            SpotPanicLevel::Normal => 95,
            SpotPanicLevel::Elevated => 58,
            SpotPanicLevel::Panic => 18,
            SpotPanicLevel::Unsure => 25,
        };
        if let Some((_, cur)) = self.fast_samples.back()
            && let Some(peak_1m) = self.max_price_since(&self.fast_samples, now_ms - WINDOW_1M_MS)
        {
            let drop = pct_drop(peak_1m, *cur);
            let pen = (drop * dec!(15)).to_string().parse::<f64>().unwrap_or(0.0) as i32;
            score -= pen.clamp(0, 40);
        }
        let drained = self
            .bid_depths
            .values()
            .filter(|st| {
                st.drained_at_ms
                    .is_some_and(|t| now_ms.saturating_sub(t) <= BID_DRAIN_WINDOW_MS)
            })
            .count() as i32;
        score -= (drained * 15).clamp(0, 30);
        score.clamp(0, 100) as u8
    }

    /// Feed a live spot tick. Only the configured anchor asset (default `BTC`)
    /// drives the macro crash detector.
    pub fn on_spot(&mut self, asset: &str, price: Decimal, now_ms: i64) {
        if !self.cfg.enabled || price <= Decimal::ZERO || now_ms <= 0 {
            return;
        }
        if !asset.eq_ignore_ascii_case(&self.cfg.anchor_asset) {
            return;
        }

        let push_fast = self
            .fast_samples
            .back()
            .is_none_or(|(t, _)| now_ms.saturating_sub(*t) >= 500);
        if push_fast {
            self.fast_samples.push_back((now_ms, price));
        } else if let Some(last) = self.fast_samples.back_mut()
            && price < last.1
        {
            last.1 = price;
            last.0 = now_ms;
        }
        let fast_cutoff = now_ms.saturating_sub(WINDOW_1M_MS);
        while self
            .fast_samples
            .front()
            .is_some_and(|(t, _)| *t < fast_cutoff)
        {
            self.fast_samples.pop_front();
        }
        while self.fast_samples.len() > MAX_FAST_SAMPLES {
            self.fast_samples.pop_front();
        }

        let push_slow = self
            .slow_samples
            .back()
            .is_none_or(|(t, _)| now_ms.saturating_sub(*t) >= 60_000);
        if push_slow {
            self.slow_samples.push_back((now_ms, price));
        }
        let slow_cutoff = now_ms.saturating_sub(WINDOW_24H_MS);
        while self
            .slow_samples
            .front()
            .is_some_and(|(t, _)| *t < slow_cutoff)
        {
            self.slow_samples.pop_front();
        }
        while self.slow_samples.len() > MAX_SLOW_SAMPLES {
            self.slow_samples.pop_front();
        }

        self.evaluate_spot_triggers(price, now_ms);
    }

    /// Record a round token's expiry timestamp (`expires_at_ms`) so normal
    /// end-of-round market-maker withdrawals within `expiry_exempt_secs` do
    /// not false-trigger `bid_depth_vacuum`.
    pub fn register_token_expiry(&mut self, token_id: &str, expires_at_ms: i64) {
        if expires_at_ms <= 0 || token_id.is_empty() {
            return;
        }
        if !self.token_expiries.contains_key(token_id)
            && self.token_expiries.len() >= MAX_TRACKED_TOKENS * 2
            && let Some(oldest) = self
                .token_expiries
                .iter()
                .min_by_key(|(_, exp)| **exp)
                .map(|(k, _)| k.clone())
        {
            self.token_expiries.remove(&oldest);
        }
        self.token_expiries
            .insert(token_id.to_string(), expires_at_ms);
    }

    fn is_token_expiring_soon(&self, token_id: &str, now_ms: i64) -> bool {
        if self.cfg.expiry_exempt_secs <= 0 {
            return false;
        }
        let exempt_ms = self.cfg.expiry_exempt_secs.saturating_mul(1_000);
        self.token_expiries
            .get(token_id)
            .is_some_and(|&exp| exp > 0 && exp.saturating_sub(now_ms) <= exempt_ms)
    }

    /// When live anchor spot samples are present, require at least `0.30%` 1m
    /// spot range before a bid-depth withdrawal may escalate to `Panic`.
    /// Prevents calm/weekend market-maker quote refreshes from locking the
    /// system in a 300s `Panic` loop when spot itself is flat.
    fn has_spot_stress_for_vacuum(&self, now_ms: i64) -> bool {
        let cutoff = now_ms.saturating_sub(WINDOW_1M_MS);
        let mut min_p: Option<Decimal> = None;
        let mut max_p: Option<Decimal> = None;
        let mut count = 0usize;
        for (t, p) in &self.fast_samples {
            if *t >= cutoff && *p > Decimal::ZERO {
                count += 1;
                min_p = Some(min_p.map_or(*p, |m| m.min(*p)));
                max_p = Some(max_p.map_or(*p, |m| m.max(*p)));
            }
        }
        if count < 2 {
            return true;
        }
        let (Some(lo), Some(hi)) = (min_p, max_p) else {
            return true;
        };
        hi > Decimal::ZERO && ((hi - lo) / hi) * dec!(100) >= BID_DRAIN_MIN_SPOT_MOVE_PCT
    }

    /// Feed a live orderbook snapshot's bid-side levels to detect market-wide
    /// bid-depth vacuum (sudden liquidity withdrawal across multiple tokens).
    pub fn on_book_bids(&mut self, token_id: &str, bids: &[(Decimal, Decimal)], now_ms: i64) {
        if !self.cfg.enabled || now_ms <= 0 {
            return;
        }
        if self.is_token_expiring_soon(token_id, now_ms) {
            if let Some(st) = self.bid_depths.get_mut(token_id) {
                st.drained_at_ms = None;
            }
            return;
        }
        let depth: Decimal = bids.iter().take(3).map(|(_, sz)| *sz).sum();

        if !self.bid_depths.contains_key(token_id)
            && self.bid_depths.len() >= MAX_TRACKED_TOKENS
            && let Some(oldest) = self
                .bid_depths
                .iter()
                .min_by_key(|(_, st)| st.last_at_ms)
                .map(|(k, _)| k.clone())
        {
            self.bid_depths.remove(&oldest);
        }

        let drain_ratio_floor = (dec!(100) - self.cfg.bid_drain_pct) / dec!(100);
        let min_baseline = self.cfg.bid_drain_min_baseline;

        let entry = self
            .bid_depths
            .entry(token_id.to_string())
            .or_insert(BidDepthState {
                first_seen_at_ms: now_ms,
                peak_depth: depth,
                peak_at_ms: now_ms,
                last_depth: depth,
                last_at_ms: now_ms,
                drained_at_ms: None,
            });

        if now_ms.saturating_sub(entry.peak_at_ms) > BID_DRAIN_WINDOW_MS
            || depth >= entry.peak_depth
        {
            entry.peak_depth = depth;
            entry.peak_at_ms = now_ms;
        }
        entry.last_depth = depth;
        entry.last_at_ms = now_ms;

        // Exempt newly-opened round tokens during initial MM quote seeding.
        if now_ms.saturating_sub(entry.first_seen_at_ms) < BID_DRAIN_OPEN_WARMUP_MS {
            entry.drained_at_ms = None;
            return;
        }

        if entry.peak_depth >= min_baseline && depth <= entry.peak_depth * drain_ratio_floor {
            entry.drained_at_ms = Some(now_ms);
        } else if entry.peak_depth > Decimal::ZERO && depth >= entry.peak_depth * dec!(0.60) {
            entry.drained_at_ms = None;
        }

        let recent_drained = self
            .bid_depths
            .iter()
            .filter(|(tok, st)| {
                !self.is_token_expiring_soon(tok, now_ms)
                    && now_ms.saturating_sub(st.first_seen_at_ms) >= BID_DRAIN_OPEN_WARMUP_MS
                    && st
                        .drained_at_ms
                        .is_some_and(|t| now_ms.saturating_sub(t) <= BID_DRAIN_WINDOW_MS)
            })
            .count();

        if recent_drained >= self.cfg.drain_tokens_trigger
            && self.has_spot_stress_for_vacuum(now_ms)
        {
            let reason = format!(
                "bid_depth_vacuum: {recent_drained} active token(s) lost >={}% top-3 bid depth within {}s",
                self.cfg.bid_drain_pct,
                BID_DRAIN_WINDOW_MS / 1_000
            );
            self.enter_panic(reason, now_ms);
        }
    }

    /// True during US active equity/crypto whipsaw hours (Mon–Fri 09:00–17:00
    /// `America/New_York`, with automatic EST/EDT DST handling).
    pub fn is_us_session_active(now_ms: i64) -> bool {
        if now_ms <= 0 {
            return false;
        }
        let offset_min = crate::risk::trading_window::resolve_tz_offset_min(
            Some("America/New_York"),
            -300,
            now_ms,
        );
        let local_min = now_ms.div_euclid(60_000) + i64::from(offset_min);
        let day_idx = local_min.div_euclid(1440);
        let minute_of_day = local_min.rem_euclid(1440);
        let iso_day = ((day_idx + 3).rem_euclid(7) + 1) as u8;
        (1..=5).contains(&iso_day) && (540..1020).contains(&minute_of_day)
    }

    fn us_session_floor_applies(&self, now_ms: i64) -> bool {
        self.cfg.us_session_floor_elevated && Self::is_us_session_active(now_ms)
    }

    fn recent_15m_drawdown_cooled(&self, now_ms: i64) -> bool {
        let Some((_, cur)) = self
            .fast_samples
            .back()
            .or_else(|| self.slow_samples.back())
        else {
            return true;
        };
        let Some(peak_15m) = self.max_price_since(&self.slow_samples, now_ms - WINDOW_15M_MS)
        else {
            return true;
        };
        let cool_threshold = self.cfg.elevated_1h_move_pct / dec!(2);
        pct_drop(peak_15m, *cur) < cool_threshold
    }

    fn elevated_trigger_active(&self, now_ms: i64) -> bool {
        let Some((_, cur)) = self
            .fast_samples
            .back()
            .or_else(|| self.slow_samples.back())
        else {
            return false;
        };
        if let Some(peak_1m) = self.max_price_since(&self.fast_samples, now_ms - WINDOW_1M_MS)
            && pct_drop(peak_1m, *cur) >= self.cfg.panic_1m_drop_pct / dec!(2)
        {
            return true;
        }
        if let Some(peak_1h) = self.max_price_since(&self.slow_samples, now_ms - WINDOW_1H_MS)
            && pct_drop(peak_1h, *cur) >= self.cfg.elevated_1h_move_pct
        {
            return true;
        }
        if let Some(low_1h) = self.min_price_since(&self.slow_samples, now_ms - WINDOW_1H_MS)
            && pct_rise(low_1h, *cur) >= self.cfg.elevated_1h_move_pct
        {
            return true;
        }
        false
    }

    /// Periodic clock advance: enforces stepped `Panic -> Elevated -> Normal`
    /// hysteresis recovery and optional US-session `Elevated` regime floor.
    pub fn tick(&mut self, now_ms: i64) {
        if !self.cfg.enabled || now_ms <= 0 {
            return;
        }
        let us_floor = self.us_session_floor_applies(now_ms);
        match self.level {
            SpotPanicLevel::Panic if now_ms >= self.panic_until_ms => {
                let still_drained = self
                    .bid_depths
                    .iter()
                    .filter(|(tok, st)| {
                        !self.is_token_expiring_soon(tok, now_ms)
                            && st
                                .drained_at_ms
                                .is_some_and(|t| now_ms.saturating_sub(t) <= BID_DRAIN_WINDOW_MS)
                    })
                    .count();
                if still_drained >= self.cfg.drain_tokens_trigger
                    && self.has_spot_stress_for_vacuum(now_ms)
                {
                    self.panic_until_ms = now_ms.saturating_add(60_000);
                    return;
                }
                let next = if now_ms < self.elevated_until_ms
                    || us_floor
                    || !self.recent_15m_drawdown_cooled(now_ms)
                    || self.elevated_trigger_active(now_ms)
                {
                    SpotPanicLevel::Elevated
                } else {
                    SpotPanicLevel::Normal
                };
                self.transition_to(
                    next,
                    format!(
                        "spot_panic_recovered: cooldown elapsed ({}s) and liquidity stabilized -> {}",
                        self.cfg.cooldown_secs,
                        next.as_str()
                    ),
                    now_ms,
                );
            }
            SpotPanicLevel::Elevated if now_ms >= self.elevated_until_ms => {
                if us_floor {
                    return;
                }
                if !self.recent_15m_drawdown_cooled(now_ms) || self.elevated_trigger_active(now_ms)
                {
                    self.elevated_until_ms = now_ms.saturating_add(60_000);
                    return;
                }
                self.transition_to(
                    SpotPanicLevel::Normal,
                    "spot_volatility_normalized: elevated volatility cooldown elapsed".to_string(),
                    now_ms,
                );
            }
            SpotPanicLevel::Normal if us_floor => {
                self.transition_to(
                    SpotPanicLevel::Elevated,
                    "us_session_elevated_floor: US active session (09:00-17:00 America/New_York) shields calm strategies".to_string(),
                    now_ms,
                );
            }
            _ => {}
        }
    }

    /// Returns `Some(reason)` when an opening BUY price exceeds the high-vol
    /// entry cap (`high_vol_max_entry_px`, default `0.85`) during `Elevated` or
    /// `Panic` regimes. Normal regime and exits are never blocked here.
    pub fn blocks_high_vol_entry_price(&self, price: Decimal, strategy: &str) -> Option<String> {
        if !self.cfg.enabled || !self.auto_route {
            return None;
        }
        let cap = self.cfg.high_vol_max_entry_px;
        if cap <= Decimal::ZERO || cap >= Decimal::ONE {
            return None;
        }
        if !matches!(
            self.level(),
            SpotPanicLevel::Elevated | SpotPanicLevel::Panic
        ) {
            return None;
        }
        if price > cap {
            return Some(format!(
                "high_vol_entry_price_cap: buy price {price} exceeds {cap} in {} regime (strategy `{strategy}`)",
                self.level().as_str()
            ));
        }
        None
    }

    /// Returns `Some(reason)` when a strategy's opening BUY must be blocked.
    /// Exempt strategies (`panic_spot_crush_maker`, `panic_flight_winner_maker`,
    /// `panic_v_reversal_maker`) are routed past `Panic`.
    pub fn blocks_new_entry(&self, strategy: &str, now_ms: i64) -> Option<String> {
        if !self.cfg.enabled || !self.auto_route {
            return None;
        }
        if self.level == SpotPanicLevel::Unsure {
            return Some(format!(
                "spot_regime_unsure: {} (strategy `{strategy}` close-only; fail-closed)",
                self.last_reason
            ));
        }
        if self.level != SpotPanicLevel::Panic {
            return None;
        }
        if self.is_strategy_exempt(strategy) {
            return None;
        }
        let rem_secs = (self.panic_until_ms.saturating_sub(now_ms) + 999) / 1_000;
        Some(format!(
            "spot_panic_halt: {} (strategy `{strategy}` halted; cooldown {rem_secs}s remaining)",
            self.last_reason
        ))
    }

    /// Returns a size multiplier `< 1.0` when `Elevated` volatility applies to
    /// a non-exempt strategy, or `0` (fail-closed) when `Unsure`.
    pub fn size_scale_for(&self, strategy: &str) -> Decimal {
        if !self.cfg.enabled || !self.auto_route {
            return Decimal::ONE;
        }
        if self.level == SpotPanicLevel::Unsure {
            return Decimal::ZERO;
        }
        if self.level != SpotPanicLevel::Elevated || self.is_strategy_exempt(strategy) {
            return Decimal::ONE;
        }
        self.cfg.elevated_size_scale
    }

    /// Edge-triggered once upon entering `Panic` so `Core::tick` actively
    /// cancels resting opening BUY orders.
    pub fn take_due_drain(&mut self) -> Option<String> {
        if self.drain_pending && self.auto_route {
            self.drain_pending = false;
            Some(self.last_reason.clone())
        } else {
            self.drain_pending = false;
            None
        }
    }

    pub fn take_transitions(&mut self) -> Vec<SpotPanicTransition> {
        self.pending_transitions.drain(..).collect()
    }

    fn evaluate_spot_triggers(&mut self, current_price: Decimal, now_ms: i64) {
        if let Some(peak_1m) = self.max_price_since(&self.fast_samples, now_ms - WINDOW_1M_MS) {
            let drop_1m = pct_drop(peak_1m, current_price);
            if drop_1m >= self.cfg.panic_1m_drop_pct {
                self.enter_panic(
                    format!(
                        "{} 1m drop -{drop_1m:.2}% >= -{}% (peak {peak_1m} -> {current_price})",
                        self.cfg.anchor_asset, self.cfg.panic_1m_drop_pct
                    ),
                    now_ms,
                );
                return;
            }
            if drop_1m >= self.cfg.panic_1m_drop_pct / dec!(2) {
                self.enter_elevated(
                    format!(
                        "{} 1m volatility -{drop_1m:.2}% (elevated regime)",
                        self.cfg.anchor_asset
                    ),
                    now_ms,
                );
            }
        }

        if let Some(peak_15m) = self.max_price_since(&self.slow_samples, now_ms - WINDOW_15M_MS) {
            let drop_15m = pct_drop(peak_15m, current_price);
            if drop_15m >= self.cfg.panic_15m_drop_pct {
                self.enter_panic(
                    format!(
                        "{} 15m drop -{drop_15m:.2}% >= -{}% (peak {peak_15m} -> {current_price})",
                        self.cfg.anchor_asset, self.cfg.panic_15m_drop_pct
                    ),
                    now_ms,
                );
                return;
            }
        }

        if let Some(peak_1h) = self.max_price_since(&self.slow_samples, now_ms - WINDOW_1H_MS) {
            let drop_1h = pct_drop(peak_1h, current_price);
            if drop_1h >= self.cfg.panic_1h_drop_pct {
                self.enter_panic(
                    format!(
                        "{} 1h drop -{drop_1h:.2}% >= -{}% (peak {peak_1h} -> {current_price})",
                        self.cfg.anchor_asset, self.cfg.panic_1h_drop_pct
                    ),
                    now_ms,
                );
                return;
            }
            if drop_1h >= self.cfg.elevated_1h_move_pct {
                self.enter_elevated(
                    format!(
                        "{} 1h drawdown -{drop_1h:.2}% >= {}% (elevated regime)",
                        self.cfg.anchor_asset, self.cfg.elevated_1h_move_pct
                    ),
                    now_ms,
                );
            }
        }
        if let Some(low_1h) = self.min_price_since(&self.slow_samples, now_ms - WINDOW_1H_MS) {
            let rally_1h = pct_rise(low_1h, current_price);
            if rally_1h >= self.cfg.elevated_1h_move_pct {
                self.enter_elevated(
                    format!(
                        "{} 1h surge +{rally_1h:.2}% >= {}% (elevated regime)",
                        self.cfg.anchor_asset, self.cfg.elevated_1h_move_pct
                    ),
                    now_ms,
                );
            }
        }

        if let Some(peak_24h) = self.max_price_since(&self.slow_samples, now_ms - WINDOW_24H_MS) {
            let drop_24h = pct_drop(peak_24h, current_price);
            if drop_24h >= self.cfg.panic_24h_drop_pct {
                self.enter_panic(
                    format!(
                        "{} 24h crash -{drop_24h:.2}% >= -{}% (peak {peak_24h} -> {current_price})",
                        self.cfg.anchor_asset, self.cfg.panic_24h_drop_pct
                    ),
                    now_ms,
                );
            }
        }
    }

    fn max_price_since(&self, ring: &VecDeque<(i64, Decimal)>, since_ms: i64) -> Option<Decimal> {
        ring.iter()
            .filter(|(t, _)| *t >= since_ms)
            .map(|(_, p)| *p)
            .max()
    }

    fn min_price_since(&self, ring: &VecDeque<(i64, Decimal)>, since_ms: i64) -> Option<Decimal> {
        ring.iter()
            .filter(|(t, _)| *t >= since_ms)
            .map(|(_, p)| *p)
            .min()
    }

    fn enter_panic(&mut self, reason: String, now_ms: i64) {
        self.last_reason = reason.clone();
        if self.level != SpotPanicLevel::Panic {
            let cooldown_ms = self.cfg.cooldown_secs.saturating_mul(1_000);
            let recovery_elev_ms = self
                .cfg
                .panic_recovery_elevated_secs
                .max(0)
                .saturating_mul(1_000);
            self.panic_until_ms = self.panic_until_ms.max(now_ms.saturating_add(cooldown_ms));
            self.elevated_until_ms = self
                .elevated_until_ms
                .max(self.panic_until_ms.saturating_add(recovery_elev_ms));
            self.drain_pending = true;
            self.transition_to(SpotPanicLevel::Panic, reason, now_ms);
        }
    }

    fn enter_elevated(&mut self, reason: String, now_ms: i64) {
        if self.level == SpotPanicLevel::Normal {
            let elevated_cd = (self.cfg.cooldown_secs / 2).max(120).saturating_mul(1_000);
            self.elevated_until_ms = self
                .elevated_until_ms
                .max(now_ms.saturating_add(elevated_cd));
            self.last_reason = reason.clone();
            self.transition_to(SpotPanicLevel::Elevated, reason, now_ms);
        }
    }

    fn transition_to(&mut self, next: SpotPanicLevel, reason: String, now_ms: i64) {
        let prev = self.level;
        self.level = next;
        if next == SpotPanicLevel::Normal {
            self.last_reason.clear();
        } else {
            self.last_reason = reason.clone();
        }
        if self.pending_transitions.len() >= 16 {
            self.pending_transitions.pop_front();
        }
        self.pending_transitions.push_back(SpotPanicTransition {
            from: prev,
            to: next,
            reason,
            at_ms: now_ms,
        });
    }
}

fn pct_drop(peak: Decimal, current: Decimal) -> Decimal {
    if peak <= Decimal::ZERO || current >= peak {
        return Decimal::ZERO;
    }
    ((peak - current) * dec!(100)) / peak
}

fn pct_rise(low: Decimal, current: Decimal) -> Decimal {
    if low <= Decimal::ZERO || current <= low {
        return Decimal::ZERO;
    }
    ((current - low) * dec!(100)) / low
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn btc_1m_drop_over_2pct_triggers_panic_within_1s_halts_normal_and_routes_exempt() {
        let mut g = SpotPanicGuard::default();
        let t0 = 1_700_000_000_000i64;
        g.on_spot("BTC", dec!(60000), t0);
        assert_eq!(g.level(), SpotPanicLevel::Normal);
        assert_eq!(g.regime_wire_name(), "normal_confidence");

        // -2.1% flash crash within 600ms (< 1 second detection) -> Panic Mode
        g.on_spot("BTC", dec!(58740), t0 + 600);
        assert_eq!(g.level(), SpotPanicLevel::Panic);
        assert_eq!(g.regime_wire_name(), "extreme_panic");
        assert!(g.confidence_index(t0 + 600) < 35);
        assert!(g.blocks_new_entry("late_favorite", t0 + 600).is_some());
        assert!(
            g.blocks_new_entry("panic_spot_crush_maker", t0 + 600)
                .is_none()
        );
        assert!(
            g.blocks_new_entry("obi_micro_reversion", t0 + 600)
                .is_some()
        );
        assert!(g.take_due_drain().is_some());
        assert!(g.take_due_drain().is_none());

        // Still halted before cooldown elapses
        g.tick(t0 + 100_000);
        assert_eq!(g.level(), SpotPanicLevel::Panic);

        // Repeated ticks while already in Panic do not perpetually reset cooldown back to 300s
        g.on_spot("BTC", dec!(58700), t0 + 100_600);
        assert_eq!(g.cooldown_remaining_secs(t0 + 100_600), 200);

        // Stepped hysteresis: after panic cooldown (300s), steps down to Elevated first
        g.tick(t0 + 600 + 300_000);
        assert_eq!(g.level(), SpotPanicLevel::Elevated);
        assert!(g.blocks_new_entry("late_favorite", t0 + 300_600).is_none());

        // At +600s, 15m drawdown (-2.1% from 60000) has NOT cooled yet -> stays Elevated
        g.on_spot("BTC", dec!(58740), t0 + 600 + 600_000);
        g.tick(t0 + 600 + 600_000);
        assert_eq!(g.level(), SpotPanicLevel::Elevated);

        // At +16m, 15m drawdown cooled, but 1h drawdown (-2.1% from 60000) is still active -> stays Elevated without flapping
        g.on_spot("BTC", dec!(58740), t0 + 600 + 960_000);
        g.tick(t0 + 600 + 960_000);
        assert_eq!(g.level(), SpotPanicLevel::Elevated);

        // Once 1h drawdown window cools past t0 + 1h -> recovers cleanly to Normal
        g.on_spot("BTC", dec!(58740), t0 + 600 + 3_660_000);
        g.tick(t0 + 600 + 3_660_000);
        assert_eq!(g.level(), SpotPanicLevel::Normal);
    }

    #[test]
    fn elevated_does_not_flap_to_normal_while_1h_surge_is_active() {
        let mut g = SpotPanicGuard::default();
        let t0 = 1_700_000_000_000i64;
        g.on_spot("BTC", dec!(60000), t0);
        // +4.63% 1h surge triggers Elevated (150s default elevated cooldown)
        g.on_spot("BTC", dec!(62778), t0 + 120_000);
        assert_eq!(g.level(), SpotPanicLevel::Elevated);
        let _ = g.take_transitions();

        // After 150s elevated cooldown, 1h surge is still active: tick() must extend
        // cooldown and stay Elevated (zero Normal->Elevated flapping on next spot tick).
        let t_cd = t0 + 120_000 + 150_000;
        g.tick(t_cd);
        assert_eq!(g.level(), SpotPanicLevel::Elevated);
        assert!(g.take_transitions().is_empty());

        g.on_spot("BTC", dec!(62778), t_cd + 165);
        assert_eq!(g.level(), SpotPanicLevel::Elevated);
        assert!(g.take_transitions().is_empty());

        // Once the initial 60000 sample ages past the 1h window, recovers cleanly to Normal
        let t_cool = t0 + 3_720_000;
        g.on_spot("BTC", dec!(62778), t_cool);
        g.tick(t_cool);
        assert_eq!(g.level(), SpotPanicLevel::Normal);
        let transitions = g.take_transitions();
        assert_eq!(transitions.len(), 1);
        assert_eq!(transitions[0].from, SpotPanicLevel::Elevated);
        assert_eq!(transitions[0].to, SpotPanicLevel::Normal);
    }

    #[test]
    fn market_wide_bid_depth_vacuum_triggers_panic() {
        let mut g = SpotPanicGuard::default();
        let t0 = 1_700_000_000_000i64;
        let toks = ["tok-btc-up", "tok-eth-up", "tok-sol-up", "tok-xrp-up"];

        for tok in toks {
            g.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t0);
        }
        assert_eq!(g.level(), SpotPanicLevel::Normal);

        // Warm-up guard: draining 6s after round open must NOT trigger Panic
        for tok in toks {
            g.on_book_bids(tok, &[(dec!(0.48), dec!(10))], t0 + 6_000);
        }
        assert_eq!(g.level(), SpotPanicLevel::Normal);

        // Re-seed depth after warm-up (t1 = t0 + 21s), then drain 3 -> still Normal, 4th -> Panic
        let t1 = t0 + 21_000;
        for tok in toks {
            g.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t1);
        }
        for tok in &toks[..3] {
            g.on_book_bids(tok, &[(dec!(0.48), dec!(20))], t1 + 400);
        }
        assert_eq!(g.level(), SpotPanicLevel::Normal);

        g.on_book_bids(toks[3], &[(dec!(0.47), dec!(20))], t1 + 800);
        assert_eq!(g.level(), SpotPanicLevel::Panic);
        assert!(g.last_reason().contains("bid_depth_vacuum"));
        assert_eq!(g.cooldown_remaining_secs(t1 + 800), 300);

        // Subsequent drained ticks count down instead of pinning at 300s
        g.on_book_bids(toks[3], &[(dec!(0.47), dec!(15))], t1 + 5_800);
        assert_eq!(g.cooldown_remaining_secs(t1 + 5_800), 295);
    }

    #[test]
    fn calm_spot_suppresses_bid_depth_vacuum_false_panic() {
        let mut g = SpotPanicGuard::default();
        let t0 = 1_700_000_000_000i64;
        let toks = ["tok-btc-up", "tok-eth-up", "tok-sol-up", "tok-xrp-up"];
        for tok in toks {
            g.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t0);
        }
        let t1 = t0 + 25_000;
        // Flat BTC spot (0.05% move): MM quote refresh must NOT trigger Panic
        g.on_spot("BTC", dec!(60000), t1 - 5_000);
        g.on_spot("BTC", dec!(59970), t1);
        for tok in toks {
            g.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t1);
        }
        for tok in toks {
            g.on_book_bids(tok, &[(dec!(0.48), dec!(10))], t1 + 500);
        }
        assert_eq!(g.level(), SpotPanicLevel::Normal);

        // Once BTC moves >= 0.30% in 1m, genuine market-wide vacuum DOES trigger Panic
        g.on_spot("BTC", dec!(59790), t1 + 1_000);
        g.on_book_bids(toks[0], &[(dec!(0.47), dec!(10))], t1 + 1_200);
        assert_eq!(g.level(), SpotPanicLevel::Panic);
        assert!(g.last_reason().contains("bid_depth_vacuum"));
    }

    #[test]
    fn elevated_volatility_scales_opening_size_without_halting() {
        let mut g = SpotPanicGuard::default();
        let t0 = 1_700_000_000_000i64;
        g.on_spot("BTC", dec!(60000), t0);
        g.on_spot("BTC", dec!(59280), t0 + 20_000);
        assert_eq!(g.level(), SpotPanicLevel::Elevated);
        assert_eq!(g.regime_wire_name(), "low_liquidity");
        assert!(g.blocks_new_entry("late_favorite", t0 + 20_000).is_none());
        assert_eq!(g.size_scale_for("late_favorite"), dec!(0.50));
        assert_eq!(g.size_scale_for("panic_spot_crush_maker"), Decimal::ONE);
    }

    #[test]
    fn toggling_auto_route_off_keeps_detection_without_halting() {
        let mut g = SpotPanicGuard::default();
        let t0 = 1_700_000_000_000i64;
        g.set_auto_route(false);
        g.on_spot("BTC", dec!(60000), t0);
        g.on_spot("BTC", dec!(58000), t0 + 1_000);
        assert_eq!(g.level(), SpotPanicLevel::Panic);
        assert!(g.blocks_new_entry("late_favorite", t0 + 1_000).is_none());
    }

    #[test]
    fn env_lookup_overrides_thresholds_and_exempt_list() {
        let g = SpotPanicGuard::from_env_lookup(|k| match k {
            "BK_SPOT_PANIC_1M_DROP_PCT" => Some("1.5".into()),
            "BK_SPOT_PANIC_COOLDOWN_SECS" => Some("3600".into()),
            "BK_SPOT_PANIC_EXPIRY_EXEMPT_SEC" => Some("60".into()),
            "BK_SPOT_PANIC_EXEMPT_STRATEGIES" => {
                Some("panic_spot_crush_maker, pair_discount_arb".into())
            }
            _ => None,
        });
        assert!(g.is_enabled());
        assert!(g.is_strategy_exempt("panic_spot_crush_maker"));
        assert!(g.is_strategy_exempt("pair_discount_arb"));
        assert!(!g.is_strategy_exempt("late_favorite"));
    }

    #[test]
    fn expiring_round_tokens_are_exempt_from_bid_depth_vacuum() {
        let mut g = SpotPanicGuard::default();
        let t0 = 1_700_000_000_000i64;
        let exp_toks = ["tok-exp-1", "tok-exp-2", "tok-exp-3", "tok-exp-4"];
        let mid_toks = ["tok-mid-1", "tok-mid-2", "tok-mid-3", "tok-mid-4"];

        // Tokens expiring in 30s (< 45s default exempt window): MM bid pull must not trigger Panic.
        for tok in exp_toks {
            g.register_token_expiry(tok, t0 + 50_000);
            g.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t0);
        }
        let t1 = t0 + 21_000;
        for tok in exp_toks {
            g.on_book_bids(tok, &[(dec!(0.40), dec!(10))], t1);
        }
        assert_eq!(g.level(), SpotPanicLevel::Normal);

        // Mid-round tokens expiring in 180s (> 45s exempt window) after warm-up: genuine depth vacuum triggers Panic.
        for tok in mid_toks {
            g.register_token_expiry(tok, t0 + 200_000);
            g.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t0);
        }
        for tok in mid_toks {
            g.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t1);
        }
        for tok in mid_toks {
            g.on_book_bids(tok, &[(dec!(0.45), dec!(20))], t1 + 1_200);
        }
        assert_eq!(g.level(), SpotPanicLevel::Panic);
        assert!(g.last_reason().contains("bid_depth_vacuum"));
    }

    #[test]
    fn managed_strategies_pool_reaches_64_without_duplicates() {
        let mut g = SpotPanicGuard::default();
        let managed = g.managed_strategies();
        assert_eq!(
            managed.len(),
            64,
            "managed_strategies should contain 64 strategies"
        );
        let unique: HashSet<&str> = managed.iter().copied().collect();
        assert_eq!(
            unique.len(),
            64,
            "managed_strategies must not contain duplicates"
        );

        // Normal regime
        assert_eq!(g.recommended_strategies().len(), 28);
        assert_eq!(g.eligible_pool_for_regime().len(), 29);
        for s in g
            .recommended_strategies()
            .into_iter()
            .chain(g.eligible_pool_for_regime())
        {
            assert!(
                unique.contains(s),
                "Normal strategy {s} missing from managed_strategies"
            );
        }

        // Elevated regime (> 2.5% 1h move without panic drop)
        let t0 = 1_700_000_000_000i64;
        g.on_spot("BTC", dec!(60000), t0);
        g.on_spot("BTC", dec!(61600), t0 + 120_000);
        assert_eq!(g.level(), SpotPanicLevel::Elevated);
        assert_eq!(g.recommended_strategies().len(), 22);
        assert_eq!(g.eligible_pool_for_regime().len(), 23);
        for s in g
            .recommended_strategies()
            .into_iter()
            .chain(g.eligible_pool_for_regime())
        {
            assert!(
                unique.contains(s),
                "Elevated strategy {s} missing from managed_strategies"
            );
        }

        // Panic regime (> 2% 1m crash)
        g.on_spot("BTC", dec!(58000), t0 + 121_000);
        assert_eq!(g.level(), SpotPanicLevel::Panic);
        assert_eq!(g.recommended_strategies().len(), 19);
        assert_eq!(g.eligible_pool_for_regime().len(), 19);
        assert_eq!(g.exempt_strategies_sorted().len(), 19);
        for s in g
            .recommended_strategies()
            .into_iter()
            .chain(g.eligible_pool_for_regime())
        {
            assert!(
                unique.contains(s),
                "Panic strategy {s} missing from managed_strategies"
            );
            assert!(g.is_strategy_exempt(s), "Panic strategy {s} must be exempt");
        }
    }

    #[test]
    fn us_session_floor_holds_elevated_during_ny_hours_and_releases_after() {
        let mut g = SpotPanicGuard::default();
        // 2026-12-04T15:00:00Z = Friday 10:00 EST (inside 09:00-17:00 America/New_York)
        let fri_10am_est = 1_796_396_400_000i64;
        assert!(SpotPanicGuard::is_us_session_active(fri_10am_est));
        g.tick(fri_10am_est);
        assert_eq!(g.level(), SpotPanicLevel::Elevated);
        assert!(g.last_reason().contains("us_session_elevated_floor"));

        // 2026-12-04T22:30:00Z = Friday 17:30 EST (outside US active session)
        let fri_1730_est = 1_796_423_400_000i64;
        assert!(!SpotPanicGuard::is_us_session_active(fri_1730_est));
        g.tick(fri_1730_est);
        assert_eq!(g.level(), SpotPanicLevel::Normal);

        // 2026-12-05T15:00:00Z = Saturday 10:00 EST (weekend, not active)
        let sat_10am_est = 1_796_482_800_000i64;
        assert!(!SpotPanicGuard::is_us_session_active(sat_10am_est));
        g.tick(sat_10am_est);
        assert_eq!(g.level(), SpotPanicLevel::Normal);

        // Operator can disable US session floor via config/env
        let mut g_off = SpotPanicGuard::from_env_lookup(|k| match k {
            "BK_SPOT_PANIC_US_SESSION_FLOOR_ELEVATED" => Some("false".into()),
            _ => None,
        });
        g_off.tick(fri_10am_est);
        assert_eq!(g_off.level(), SpotPanicLevel::Normal);
    }

    #[test]
    fn high_vol_entry_price_cap_blocks_above_085_in_elevated_and_panic_only() {
        let mut g = SpotPanicGuard::default();
        let t0 = 1_700_000_000_000i64;

        // Normal regime: 0.90 is allowed
        assert!(
            g.blocks_high_vol_entry_price(dec!(0.90), "calm_late_lockin_maker")
                .is_none()
        );

        // Elevated regime: > 0.85 blocked, <= 0.85 allowed
        g.on_spot("BTC", dec!(60000), t0);
        g.on_spot("BTC", dec!(59280), t0 + 10_000);
        assert_eq!(g.level(), SpotPanicLevel::Elevated);
        assert!(
            g.blocks_high_vol_entry_price(dec!(0.85), "elevated_btc_30s_vol_lead_maker")
                .is_none()
        );
        let blocked = g.blocks_high_vol_entry_price(dec!(0.86), "elevated_btc_30s_vol_lead_maker");
        assert!(
            blocked
                .as_deref()
                .is_some_and(|m| m.contains("high_vol_entry_price_cap"))
        );

        // Panic regime: > 0.85 also blocked even for panic-exempt strategies
        g.on_spot("BTC", dec!(58000), t0 + 11_000);
        assert_eq!(g.level(), SpotPanicLevel::Panic);
        assert!(
            g.blocks_high_vol_entry_price(dec!(0.85), "panic_spot_crush_maker")
                .is_none()
        );
        assert!(
            g.blocks_high_vol_entry_price(dec!(0.88), "panic_spot_crush_maker")
                .is_some()
        );

        // Env override to 0 disables the cap
        let mut g_off = SpotPanicGuard::from_env_lookup(|k| match k {
            "BK_SPOT_PANIC_HIGH_VOL_MAX_ENTRY_PX" => Some("0".into()),
            "BK_SPOT_PANIC_RECOVERY_ELEVATED_SECS" => Some("120".into()),
            _ => None,
        });
        g_off.on_spot("BTC", dec!(60000), t0);
        g_off.on_spot("BTC", dec!(58000), t0 + 1_000);
        assert_eq!(g_off.level(), SpotPanicLevel::Panic);
        assert!(
            g_off
                .blocks_high_vol_entry_price(dec!(0.92), "panic_spot_crush_maker")
                .is_none()
        );
    }
}
