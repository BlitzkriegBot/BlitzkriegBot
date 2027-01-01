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
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use std::collections::{HashMap, HashSet, VecDeque};

pub mod asset_regime;
pub mod contract;
pub mod high_conviction;
pub mod pattern;
pub mod policy;
pub use asset_regime::{
    ASSET_VOL_ACTIVE_BPS, ASSET_VOL_HIGH_BPS, ASSET_VOL_SHOCK_BPS, AssetRegimeSnapshot,
    AssetSpotRegime, AssetVolTier, asset_vol_beta,
};
pub use contract::{RegimeFeatureSnapshot, micro_vol_thresholds_monotonic};
pub use high_conviction::{
    HighConvictionConfig, HighConvictionInput, HighConvictionVerdict, LiquidityCliffGuard,
    evaluate_high_conviction,
};
pub use pattern::{MarketPattern, MarketPatternMetrics, MarketPatternSnapshot};
pub use policy::{
    HIGH_VOL_ALLOWED_STRATEGIES, HIGH_VOL_WEIGHT_CAP, PATTERN_POLICY, PatternPolicySpec,
    STRATEGY_ROUTE_PROFILES, StrategyRouteProfile, evaluate_v3_route_admission,
    is_permanently_excluded_strategy, pattern_policy_for, pattern_size_weight,
    strategy_allowed_for_asset_state, strategy_allowed_in_macro, strategy_allowed_in_pattern,
    strategy_allowed_in_token_regime, strategy_route_profile,
};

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
/// (`0` or `>= 1` disables). Preserves the 0.78–0.92 core band of high-vol
/// strategies while cutting extreme >0.92 negative-odds whipsaw entries;
/// risk is scaled continuously via `elevated_size_scale` and `payoff_size_scale`.
pub const DEFAULT_HIGH_VOL_MAX_ENTRY_PX: Decimal = dec!(0.92);
/// Global opening BUY entry price cap for Smart-Routed directional strategies
/// (`*_maker`, `*_taker`, `mined_*`). `0` or `>= 1` disables.
/// Cuts negative-asymmetry `> 0.65` entries while exempting pair collectors,
/// passive market makers, and strict High-Conviction mode.
pub const DEFAULT_SMART_ROUTE_MAX_ENTRY_PX: Decimal = dec!(0.65);
/// Per-asset 1-minute bidirectional shock threshold (%) that halts non-exempt
/// entries on that specific asset without blinding unaffected assets.
pub const DEFAULT_ASSET_SPIKE_1M_PCT: Decimal = dec!(2.5);
/// Cooldown (secs) for a single-asset 1m shock halt.
pub const DEFAULT_ASSET_SPIKE_COOLDOWN_SECS: i64 = 180;
/// Threshold tightening multiplier applied to `Elevated` triggers during US
/// active session (09:00–17:00 America/New_York) so calm NY hours keep earning
/// while early NY whipsaw escalates 30% sooner.
const US_SESSION_ELEVATED_TIGHTEN_FACTOR: Decimal = dec!(0.70);
const MAX_TRACKED_ASSETS: usize = 16;
/// Tokens within this many seconds of round expiry are exempt from
/// `bid_depth_vacuum` detection so normal end-of-round market-maker
/// withdrawals do not false-trigger a 300s `Panic` lockdown.
pub const DEFAULT_EXPIRY_EXEMPT_SECS: i64 = 45;
/// Remaining-time cutoff (seconds) above which opening BUY orders are treated
/// as early-round entries and scaled down by `DEFAULT_EARLY_ENTRY_SIZE_SCALE`
/// (`0.50x`). Tail entries (`<= 120s`) stay at full `1.0x` size.
pub const DEFAULT_EARLY_ENTRY_CUTOFF_SECS: i64 = 120;
/// Position-size multiplier applied to early-round opening BUY entries
/// (`time_left_sec > early_entry_cutoff_secs`). Backtested on 27d on-chain 5m
/// data: cuts blind max drawdown by 71% while preserving PF ~1.92.
pub const DEFAULT_EARLY_ENTRY_SIZE_SCALE: Decimal = dec!(0.50);
/// Cold-start warmup window (seconds) after the first anchor spot tick during
/// which directional opening entries are deferred so 1m spot volatility and
/// microstructure pattern metrics populate before taking live risk (`0` disables).
pub const DEFAULT_COLD_START_WARMUP_SECS: i64 = 60;

const WINDOW_1M_MS: i64 = 60_000;
const WINDOW_3M_MS: i64 = 180_000;
const WINDOW_MICRO_RETENTION_MS: i64 = 320_000;
const WINDOW_15M_MS: i64 = 15 * 60_000;
const WINDOW_1H_MS: i64 = 60 * 60_000;
const WINDOW_24H_MS: i64 = 24 * 60 * 60_000;
/// Micro-volatility tier boundaries (3-minute realized spot range in bps)
/// matching the exact calibration scale of canonical Calm / Elevated / Panic makers.
pub const MICRO_VOL_ELEVATED_BPS: f64 = 18.0;
pub const MICRO_VOL_PANIC_BPS: f64 = 28.0;
/// Minimum price for Smart-Routed high-probability directional malignant-order filtering
/// and tight-spread immediate-execution anti-adverse-selection upgrade.
pub const SMART_ROUTE_HIGH_PROB_FLOOR: Decimal = dec!(0.80);
/// Asymmetric tail ceiling outside the terminal 45s TWAP lock-in window:
/// above 0.85 with >45s remaining, upside is capped at <=15c while a single
/// chop-market reversal costs 30-50c (30d live-vps Stone verified: tightening
/// 0.91 -> 0.85 flips PF 0.84 -> 1.23, cuts MaxDD 63%, and lifts positive
/// blocks from 3/6 to 5/6).
pub const SMART_ROUTE_EARLY_HIGH_PRICE_CAP: Decimal = dec!(0.85);
/// Terminal TWAP lock-in horizon (seconds) within which prices up to 0.96 are admitted.
pub const SMART_ROUTE_LATE_LOCKIN_SEC: i64 = 90;
/// Maximum live bid-ask spread allowed for Smart-Routed high-probability directional entries.
pub const SMART_ROUTE_MAX_SPREAD: Decimal = dec!(0.02);
/// Maximum live bid-ask spread allowed for Smart-Routed core-band (`<= 0.65`)
/// directional opening BUYs (`4c`); wider spreads indicate a vacuum book where
/// 200ms RTT execution bleeds expectancy.
pub const SMART_ROUTE_DIRECTIONAL_MAX_SPREAD: Decimal = dec!(0.04);
/// Minimum resting L2 bid notional (USD) required on the target token book for
/// Smart-Routed directional openings so protective exits have real depth.
pub const SMART_ROUTE_MIN_L2_BID_DEPTH_USD: Decimal = dec!(25);
/// Maximum L2 depth-walk VWAP impact (`walk_vwap - best_ask`) allowed when
/// upgrading a Smart-Routed Maker BUY to immediate Taker execution.
pub const SMART_ROUTE_MAX_IMPACT: Decimal = dec!(0.01);
/// Maximum L2 ask-side VWAP impact (`walk_vwap - best_ask`) allowed for
/// Smart-Routed Taker directional entries (`2c`).
pub const SMART_ROUTE_DIRECTIONAL_MAX_IMPACT: Decimal = dec!(0.02);
/// Top-N L2 Order-Book Imbalance threshold (`<= -0.60`, i.e., >=4:1 ask/bid
/// wall) below which Smart-Route refuses to pay spread to cross as Taker and
/// Fractional Kelly caps upward sizing tilt at `<= 1.0x`.
pub const SMART_ROUTE_ADVERSE_OBI_FLOOR: Decimal = dec!(-0.60);
/// Extreme top-N L2 Order-Book Imbalance threshold (`<= -0.75`, i.e., >=7:1
/// ask wall) that applies a `0.75x` microstructure caution multiplier to buys.
pub const SMART_ROUTE_SEVERE_OBI_FLOOR: Decimal = dec!(-0.75);
/// Hard-block L2 Order-Book Imbalance threshold (`<= -0.80`, i.e., >=9:1 ask
/// wall) refusing non-contrarian directional opening BUYs into a liquidation wall.
pub const SMART_ROUTE_HARD_ADVERSE_OBI_FLOOR: Decimal = dec!(-0.80);
/// Number of top L2 levels per side used to compute Order-Book Imbalance.
pub const L2_OBI_TOP_LEVELS: usize = 3;
/// Returns `true` for contrarian mean-reversion strategies that deliberately
/// fade oversold extremes and chop whipsaws rather than chasing trend momentum.
pub fn is_contrarian_strategy(strategy: &str) -> bool {
    policy::strategy_route_profile(strategy).is_some_and(|p| p.is_contrarian)
        || strategy.starts_with("reversion_fade")
}

/// Minimum signed 5s spot return (bps) required so we never enter into an active reversal.
const SMART_ROUTE_MIN_5S_RETURN_BPS: f64 = -2.0;
/// Minimum signed 60s underlying spot momentum (bps) vetoing severe counter-trend crashes.
const SMART_ROUTE_MIN_60S_RETURN_BPS: f64 = -15.0;
/// Minimum bps displacement vs round open to count an asset's directional vote
/// or a whipsaw sign flip.
const SMART_ROUTE_SIGN_DEADBAND_BPS: f64 = 4.5;
/// Maximum same-round sign flips (`>= 2 bps` across round open) permitted
/// before non-contrarian directional opening BUYs are vetoed as whipsaw chop.
pub const SMART_ROUTE_MAX_WHIPSAW_FLIPS: u32 = 3;
/// Minimum tracked crypto spot feeds required before zero-consensus
/// directional veto fires (`tracked >= 3 && aligned == 0`).
pub const SMART_ROUTE_MIN_CONSENSUS_TRACKED: usize = 3;

/// Default maximum ratio of rolling Taker fees to gross profit before the
/// Maker-First circuit breaker halts non-exit Maker->Taker upgrades.
pub const DEFAULT_SMART_ROUTE_TAKER_FEE_BUDGET_RATIO: Decimal = dec!(0.35);

/// Minimum verified Taker-entry trades required before evaluating the rolling
/// Taker fee budget circuit breaker.
pub const SMART_ROUTE_TAKER_FEE_BUDGET_MIN_TRADES: usize = 6;

/// Rolling window of recent verified Taker-entry trades checked per strategy.
pub const SMART_ROUTE_TAKER_FEE_BUDGET_WINDOW: usize = 20;

/// Minimum remaining payoff upside multiple over per-share Taker execution
/// drag (`fee + expected_slippage + impact`) required to justify crossing.
pub const SMART_ROUTE_TAKER_MIN_UPSIDE_DRAG_MULT: Decimal = dec!(2);
const MAX_ROUND_ANCHORS_PER_ASSET: usize = 8;
const BID_DRAIN_WINDOW_MS: i64 = 15_000;
const BID_DRAIN_OPEN_WARMUP_MS: i64 = 20_000;
const BID_DRAIN_MIN_SPOT_MOVE_PCT: Decimal = dec!(0.80);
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
    pub smart_route_max_entry_px: Decimal,
    /// Rolling Taker fee-to-gross-profit ceiling (<= 0 disables the breaker).
    pub smart_route_taker_fee_budget_ratio: Decimal,
    pub expiry_exempt_secs: i64,
    pub early_entry_cutoff_secs: i64,
    pub early_entry_size_scale: Decimal,
    pub cold_start_warmup_secs: i64,
    /// Scale down opening BUY share size on high-price negative-odds binary
    /// entries (>0.65) so one tail loss cannot wipe out 5+ wins.
    pub payoff_sizing_enabled: bool,
    /// When `true`, enables legacy kernel-side soft-alpha entry filters
    /// (`blocks_smart_route_ev_quality`, `blocks_smart_route_l2_quality`,
    /// `blocks_smart_route_regime_signal`, and non-stress v3 regime/vol-tier
    /// micro-gating). Defaults to `false` (two-layer thin pipeline: kernel
    /// enforces hard risk & safety; strategies own entry signal selectivity).
    pub soft_entry_filters_enabled: bool,
    pub exempt_strategies: HashSet<String>,
    /// High-Conviction Gate & instantaneous 50% liquidity-cliff 10s route sleep.
    pub high_conviction: HighConvictionConfig,
}

impl Default for SpotPanicConfig {
    fn default() -> Self {
        let exempt_strategies = HashSet::new();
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
            smart_route_max_entry_px: DEFAULT_SMART_ROUTE_MAX_ENTRY_PX,
            smart_route_taker_fee_budget_ratio: DEFAULT_SMART_ROUTE_TAKER_FEE_BUDGET_RATIO,
            expiry_exempt_secs: DEFAULT_EXPIRY_EXEMPT_SECS,
            early_entry_cutoff_secs: DEFAULT_EARLY_ENTRY_CUTOFF_SECS,
            early_entry_size_scale: DEFAULT_EARLY_ENTRY_SIZE_SCALE,
            cold_start_warmup_secs: DEFAULT_COLD_START_WARMUP_SECS,
            payoff_sizing_enabled: true,
            soft_entry_filters_enabled: false,
            exempt_strategies,
            high_conviction: HighConvictionConfig::default(),
        }
    }
}

impl SpotPanicConfig {
    /// Strict production configuration with High-Conviction (>90% win-prob,
    /// thick L2 depth, calm 5s spot) enabled alongside 10s liquidity-cliff sleep.
    pub fn strict_high_conviction() -> Self {
        Self {
            high_conviction: HighConvictionConfig::strict(),
            ..Self::default()
        }
    }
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
        if let Some(raw) = lookup("BK_SMART_ROUTE_MAX_ENTRY_PX")
            && let Ok(v) = raw.trim().parse::<Decimal>()
            && v >= Decimal::ZERO
        {
            cfg.smart_route_max_entry_px = v;
        }
        if let Some(raw) = lookup("BK_SMART_ROUTE_TAKER_FEE_BUDGET_RATIO")
            && let Ok(v) = raw.trim().parse::<Decimal>()
            && v >= Decimal::ZERO
        {
            cfg.smart_route_taker_fee_budget_ratio = v;
        }
        if let Some(v) = lookup("BK_SPOT_PANIC_EXPIRY_EXEMPT_SEC")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&n| n >= 0)
        {
            cfg.expiry_exempt_secs = v;
        }
        if let Some(v) = lookup("BK_EARLY_ENTRY_CUTOFF_SECS")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&n| n >= 0)
        {
            cfg.early_entry_cutoff_secs = v;
        }
        if let Some(v) = parse_pos_dec(lookup("BK_EARLY_ENTRY_SIZE_SCALE"))
            && v <= Decimal::ONE
        {
            cfg.early_entry_size_scale = v;
        }
        if let Some(v) = lookup("BK_COLD_START_WARMUP_SECS")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&n| n >= 0)
        {
            cfg.cold_start_warmup_secs = v;
        }
        if let Some(raw) = lookup("BK_PAYOFF_SIZING_ENABLED") {
            let v = raw.trim().to_ascii_lowercase();
            cfg.payoff_sizing_enabled = !matches!(v.as_str(), "0" | "false" | "off" | "no");
        }
        if let Some(raw) = lookup("BK_SMART_ROUTE_SOFT_FILTERS") {
            let v = raw.trim().to_ascii_lowercase();
            cfg.soft_entry_filters_enabled = matches!(v.as_str(), "1" | "true" | "on" | "yes");
        }
        if let Some(raw) = lookup("BK_SPOT_PANIC_EXEMPT_STRATEGIES") {
            cfg.exempt_strategies = raw
                .split([',', ';'])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        cfg.high_conviction = HighConvictionConfig::from_env_lookup(&lookup);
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
    /// Causal running maximum `best_bid` observed for this token during its round.
    round_peak_bid: Decimal,
    /// Latest observed `best_bid` for this token.
    last_best_bid: Decimal,
}

#[derive(Debug, Clone)]
pub(super) struct RoundSpotAnchor {
    open_price: f64,
    last_sign: i8,
    flips: u32,
    last_ts_ms: i64,
}

/// Three-tier 3-minute micro-volatility classification calibrated to canonical
/// 5m maker strategies (`< 18 bps` Calm, `18..28 bps` Elevated, `>= 28 bps` Panic).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicroVolTier {
    Calm,
    Elevated,
    Panic,
}

impl MicroVolTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Calm => "calm",
            Self::Elevated => "elevated",
            Self::Panic => "panic",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct MicroVol180Cache {
    vol_bps: f64,
    lo: f64,
    hi: f64,
    count: usize,
    built_at_ms: i64,
    next_expiry_ms: i64,
}

#[inline]
fn asset_upper_cow(asset: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = asset.trim();
    if trimmed.bytes().all(|b| !b.is_ascii_lowercase()) {
        std::borrow::Cow::Borrowed(trimmed)
    } else {
        std::borrow::Cow::Owned(trimmed.to_ascii_uppercase())
    }
}

fn compute_micro_vol_180s_cache(ring: &VecDeque<(i64, f64)>, now_ms: i64) -> MicroVol180Cache {
    let cutoff = now_ms.saturating_sub(WINDOW_3M_MS);
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    let mut count = 0usize;
    let mut oldest_ts: Option<i64> = None;
    for &(ts, px) in ring.iter().rev() {
        if ts < cutoff {
            break;
        }
        if px > 0.0 {
            lo = lo.min(px);
            hi = hi.max(px);
            count += 1;
            oldest_ts = Some(ts);
        }
    }
    let vol_bps = if count >= 2 && lo > 0.0 && hi >= lo {
        ((hi - lo) / lo) * 10_000.0
    } else {
        0.0
    };
    let next_expiry_ms = oldest_ts
        .map(|ts| ts.saturating_add(WINDOW_3M_MS).saturating_add(1))
        .unwrap_or(i64::MAX);
    MicroVol180Cache {
        vol_bps,
        lo,
        hi,
        count,
        built_at_ms: now_ms,
        next_expiry_ms,
    }
}

/// Bounded online Spot Panic & Liquidity Drain guard + Regime Router.
#[derive(Debug, Clone)]
pub struct SpotPanicGuard {
    cfg: SpotPanicConfig,
    anchor_asset_upper: String,
    /// 500ms-bucketed `(ts_ms, low, high)` samples for 1m anchor window (max 120 entries).
    fast_samples: VecDeque<(i64, Decimal, Decimal)>,
    /// Incremental `(low, high)` cache for `fast_samples` maintained on every push/pop.
    fast_samples_minmax: Option<(Decimal, Decimal)>,
    /// 1-minute downsampled `(ts_ms, low, high)` samples for 15m/1h/24h anchor windows (max 1500 entries).
    slow_samples: VecDeque<(i64, Decimal, Decimal)>,
    /// Latest anchor spot price and timestamp (ms).
    last_spot_price: Option<Decimal>,
    first_spot_ts_ms: i64,
    last_spot_ts_ms: i64,
    /// Per-asset 500ms-bucketed `(ts_ms, low, high)` 1m samples for multi-asset shock detection.
    asset_fast_samples: HashMap<String, VecDeque<(i64, Decimal, Decimal)>>,
    /// Per-asset incremental `(low, high)` cache matching `asset_fast_samples`.
    asset_fast_minmax: HashMap<String, (Decimal, Decimal)>,
    /// Per-asset 1s-bucketed `(ts_ms, price)` samples over 320s for causal 10s/30s/180s
    /// micro-volatility and momentum routing.
    asset_micro_samples: HashMap<String, VecDeque<(i64, f64)>>,
    /// Per-asset expiry-aware 180s realized range cache.
    asset_micro_vol_cache: HashMap<String, MicroVol180Cache>,
    /// Per-asset `(round_dur_sec, slot_idx)` causal round-open spot anchor & whipsaw flip counter.
    round_spot_anchors: HashMap<String, HashMap<(i64, i64), RoundSpotAnchor>>,
    /// Per-asset 1m shock cooldown expiry timestamp (`until_ms`).
    asset_spike_until_ms: HashMap<String, i64>,
    /// Per-token recent bid-depth tracker (bounded to MAX_TRACKED_TOKENS).
    bid_depths: HashMap<String, BidDepthState>,
    has_any_drained: bool,
    /// Known round expiry timestamps per token (`expires_at_ms`, bounded).
    token_expiries: HashMap<String, i64>,
    /// Token-to-asset symbol mapping for per-asset liquidity stress attribution.
    token_assets: HashMap<String, String>,
    /// Per-asset causal spot regime & normalized 3-minute volatility FSMs.
    asset_regimes: HashMap<String, asset_regime::AssetRegimeState>,
    level: SpotPanicLevel,
    auto_route: bool,
    last_reason: String,
    panic_until_ms: i64,
    elevated_until_ms: i64,
    micro_vol_elevated_until_ms: i64,
    last_micro_vol_tier: MicroVolTier,
    micro_vol_tier_changed: bool,
    drain_pending: bool,
    pending_transitions: VecDeque<SpotPanicTransition>,
    liquidity_cliff: LiquidityCliffGuard,
    pattern_state: pattern::PatternState,
    /// Optional runtime-discovered strategy pool injected from `manifest.json`.
    /// When `Some`, [`Self::active_strategy_pool`] returns this list instead of
    /// the static fallback [`Self::CANONICAL_MANAGED_STRATEGIES`].
    registered_strategies: Option<Vec<String>>,
    /// Dirty flag + exact next-change timestamp allowing `tick(now_ms)` to skip
    /// redundant rescans in O(1) when no sample/timer/window boundary has changed.
    tick_dirty: bool,
    next_tick_change_ms: i64,
}

impl Default for SpotPanicGuard {
    fn default() -> Self {
        Self::new(SpotPanicConfig::default())
    }
}

impl SpotPanicGuard {
    pub fn new(cfg: SpotPanicConfig) -> Self {
        let auto_route = cfg.auto_route;
        let anchor_asset_upper = cfg.anchor_asset.trim().to_ascii_uppercase();
        Self {
            cfg,
            anchor_asset_upper,
            fast_samples: VecDeque::with_capacity(MAX_FAST_SAMPLES),
            fast_samples_minmax: None,
            slow_samples: VecDeque::with_capacity(64),
            last_spot_price: None,
            first_spot_ts_ms: 0,
            last_spot_ts_ms: 0,
            asset_fast_samples: HashMap::new(),
            asset_fast_minmax: HashMap::new(),
            asset_micro_samples: HashMap::new(),
            asset_micro_vol_cache: HashMap::new(),
            round_spot_anchors: HashMap::new(),
            asset_spike_until_ms: HashMap::new(),
            bid_depths: HashMap::new(),
            has_any_drained: false,
            token_expiries: HashMap::new(),
            token_assets: HashMap::new(),
            asset_regimes: HashMap::new(),
            level: SpotPanicLevel::Normal,
            auto_route,
            last_reason: String::new(),
            panic_until_ms: 0,
            elevated_until_ms: 0,
            micro_vol_elevated_until_ms: 0,
            last_micro_vol_tier: MicroVolTier::Calm,
            micro_vol_tier_changed: false,
            drain_pending: false,
            pending_transitions: VecDeque::new(),
            liquidity_cliff: LiquidityCliffGuard::default(),
            pattern_state: pattern::PatternState::new(),
            registered_strategies: None,
            tick_dirty: true,
            next_tick_change_ms: 0,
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

    /// Number of distinct spot assets currently tracked by the guard.
    pub fn tracked_asset_count(&self) -> usize {
        self.asset_fast_samples.len()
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

    pub fn smart_route_taker_fee_budget_ratio(&self) -> Decimal {
        self.cfg.smart_route_taker_fee_budget_ratio
    }

    pub fn elevated_size_scale(&self) -> Decimal {
        self.cfg.elevated_size_scale
    }

    pub fn is_strategy_exempt(&self, strategy: &str) -> bool {
        strategy.starts_with("pair_") || self.cfg.exempt_strategies.contains(strategy)
    }

    pub fn auto_route_enabled(&self) -> bool {
        self.auto_route
    }

    pub fn set_auto_route(&mut self, enabled: bool) {
        self.auto_route = enabled;
        self.tick_dirty = true;
    }

    pub fn soft_entry_filters_enabled(&self) -> bool {
        self.cfg.soft_entry_filters_enabled
    }

    pub fn set_soft_entry_filters_enabled(&mut self, enabled: bool) {
        self.cfg.soft_entry_filters_enabled = enabled;
        self.tick_dirty = true;
    }

    pub fn is_unsure(&self) -> bool {
        self.level() == SpotPanicLevel::Unsure
    }

    pub fn high_conviction_config(&self) -> &HighConvictionConfig {
        &self.cfg.high_conviction
    }

    pub fn set_high_conviction_config(&mut self, cfg: HighConvictionConfig) {
        self.cfg.high_conviction = cfg;
    }

    /// Returns `Some(reason)` when an instantaneous >=50% book liquidity cliff
    /// has put full-network opening routing into its 10-second fail-closed sleep.
    pub fn is_liquidity_cliff_sleeping(&self, now_ms: i64) -> Option<String> {
        if !self.cfg.enabled || !self.auto_route {
            return None;
        }
        self.liquidity_cliff.sleeping_reason(now_ms)
    }

    /// Short-window (5s) spot move range in basis points for `asset` (falling
    /// back to anchor spot samples if per-asset samples are absent).
    pub fn short_window_spot_move_bps(&self, asset: &str, now_ms: i64) -> Decimal {
        let cutoff = now_ms.saturating_sub(5_000);
        let key = asset.trim().to_ascii_uppercase();
        let ring = self
            .asset_fast_samples
            .get(&key)
            .filter(|r| !r.is_empty())
            .unwrap_or(&self.fast_samples);
        let mut min_p: Option<Decimal> = None;
        let mut max_p: Option<Decimal> = None;
        for (t, lo, hi) in ring {
            if *t >= cutoff && *lo > Decimal::ZERO && *hi > Decimal::ZERO {
                min_p = Some(min_p.map_or(*lo, |m| m.min(*lo)));
                max_p = Some(max_p.map_or(*hi, |m| m.max(*hi)));
            }
        }
        match (min_p, max_p) {
            (Some(lo), Some(hi)) if lo > Decimal::ZERO && hi > lo => ((hi - lo) / lo) * dec!(10000),
            _ => Decimal::ZERO,
        }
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
        let last_spot_ts = (self.last_spot_ts_ms > 0).then_some(self.last_spot_ts_ms);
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
        self.tick_dirty = true;
        self.last_reason = reason.clone();
        if self.level != SpotPanicLevel::Unsure {
            self.drain_pending = true;
            self.transition_to(SpotPanicLevel::Unsure, reason, now_ms);
        }
    }

    pub fn exempt_strategies_sorted(&self) -> Vec<String> {
        let mut v: Vec<String> = self.cfg.exempt_strategies.iter().cloned().collect();
        v.sort();
        v
    }

    pub fn recommended_strategies(&self) -> Vec<&'static str> {
        self.eligible_pool_for_regime()
    }

    /// Dynamically register the active strategy pool discovered at runtime
    /// (e.g. from `user_layer/strategies_lua/*/manifest.json`), decoupling core
    /// routing from hardcoded strategy names.
    pub fn set_registered_strategies(&mut self, names: Vec<String>) {
        let mut unique = Vec::with_capacity(names.len());
        let mut seen = HashSet::with_capacity(names.len());
        for name in names {
            let trimmed = name.trim().to_string();
            if !trimmed.is_empty() && seen.insert(trimmed.clone()) {
                unique.push(trimmed);
            }
        }
        self.registered_strategies = Some(unique);
    }

    /// Active strategy pool for the current macro regime. Prefers the
    /// runtime-registered pool when set via [`Self::set_registered_strategies`],
    /// falling back to [`Self::CANONICAL_MANAGED_STRATEGIES`].
    /// Differentiates `Normal` from `Elevated` via declarative [`StrategyRouteProfile`]
    /// eligibility and returns an empty list in `Panic` and `Unsure` (fail-closed).
    pub fn active_strategy_pool(&self) -> Vec<String> {
        let level = self.level();
        match level {
            SpotPanicLevel::Panic | SpotPanicLevel::Unsure => Vec::new(),
            SpotPanicLevel::Normal | SpotPanicLevel::Elevated => {
                let raw: Vec<String> = if let Some(ref reg) = self.registered_strategies {
                    reg.clone()
                } else {
                    Self::CANONICAL_MANAGED_STRATEGIES
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect()
                };
                raw.into_iter()
                    .filter(|s| policy::strategy_allowed_in_macro(s, level))
                    .collect()
            }
        }
    }

    /// Canonical strategy pool routed by macro regime.
    /// - `Normal`: all active canonical strategies.
    /// - `Elevated`: strictly the high-volatility / convex subset (`allow_in_elevated == true`).
    /// - `Panic` / `Unsure`: empty pool (fail-closed).
    pub fn eligible_pool_for_regime(&self) -> Vec<&'static str> {
        let level = self.level();
        match level {
            SpotPanicLevel::Normal | SpotPanicLevel::Elevated => Self::CANONICAL_MANAGED_STRATEGIES
                .iter()
                .copied()
                .filter(|s| policy::strategy_allowed_in_macro(s, level))
                .collect(),
            SpotPanicLevel::Panic | SpotPanicLevel::Unsure => Vec::new(),
        }
    }

    /// Static universe of the 18 active repository strategies managed by Smart Routing v3.
    pub const CANONICAL_MANAGED_STRATEGIES: &'static [&'static str] = &[
        "early_impulse_5m_taker",
        "mid_band_impulse_5m_taker",
        "btc_vol_breakout_5m_taker",
        "thin_book_spread_5m_maker",
        "calm_drift_anchor_5m_maker",
        "trend_pullback_5m_maker",
        "sol_xrp_late_confirm_taker",
        "hype_bnb_late_anchor_5m_maker",
        "elevated_vol_breakout_maker",
        "elevated_mid_surge_5m_maker",
        "mined_panic_flight_winner_g1_1",
        "volatile_shock_fade_5m_maker",
        "mid_reversion_5m_taker",
        "chop_reclaim_5m_maker",
        "eth_major_lag_5m_maker",
        "late_lockin_5m_taker",
        "btc_lead_alt_catchup_5m_taker",
        "kline_structure_edge_5m_maker",
    ];

    /// Full universe of canonical strategies managed by automatic regime routing.
    pub fn managed_strategies(&self) -> &'static [&'static str] {
        Self::CANONICAL_MANAGED_STRATEGIES
    }

    /// Returns true if `strategy` belongs to the canonical built-in Smart Routing universe.
    pub fn is_canonical_managed_strategy(strategy: &str) -> bool {
        Self::CANONICAL_MANAGED_STRATEGIES.contains(&strategy)
    }

    pub(super) fn round_anchor(
        &self,
        asset_key: &str,
        dur_sec: i64,
        slot_idx: i64,
    ) -> Option<&RoundSpotAnchor> {
        self.round_spot_anchors
            .get(asset_key)
            .and_then(|m| m.get(&(dur_sec, slot_idx)))
    }

    pub(super) fn micro_vol_180s_bps_key(&self, key: &str, now_ms: i64) -> f64 {
        if let Some(cache) = self.asset_micro_vol_cache.get(key)
            && now_ms >= cache.built_at_ms
            && now_ms < cache.next_expiry_ms
        {
            return cache.vol_bps;
        }
        let Some(ring) = self.asset_micro_samples.get(key) else {
            return 0.0;
        };
        compute_micro_vol_180s_cache(ring, now_ms).vol_bps
    }

    /// Realized 3-minute spot range (high-low / low, in bps) for `asset`,
    /// matching the exact 180s volatility horizon used by canonical 5m makers.
    pub fn micro_vol_180s_bps(&self, asset: &str, now_ms: i64) -> f64 {
        let key = asset_upper_cow(asset);
        self.micro_vol_180s_bps_key(key.as_ref(), now_ms)
    }

    /// Cross-asset realized 3-minute micro-volatility (maximum active 180s range
    /// in bps across monitored assets so single-asset vol expansion activates
    /// the calibrated Elevated/Panic maker pool promptly).
    pub fn cross_asset_micro_vol_180s_bps(&self, now_ms: i64) -> f64 {
        let mut max_vol = 0.0f64;
        for asset in self.asset_micro_samples.keys() {
            let v = self.micro_vol_180s_bps_key(asset, now_ms);
            if v > max_vol {
                max_vol = v;
            }
        }
        max_vol
    }

    fn cross_asset_micro_vol_180s_bps_cached(&mut self, now_ms: i64) -> f64 {
        let mut max_vol = 0.0f64;
        for (asset, ring) in &self.asset_micro_samples {
            let v = if let Some(cache) = self.asset_micro_vol_cache.get(asset)
                && now_ms >= cache.built_at_ms
                && now_ms < cache.next_expiry_ms
            {
                cache.vol_bps
            } else {
                let fresh = compute_micro_vol_180s_cache(ring, now_ms);
                if let Some(slot) = self.asset_micro_vol_cache.get_mut(asset) {
                    *slot = fresh;
                } else {
                    self.asset_micro_vol_cache.insert(asset.clone(), fresh);
                }
                fresh.vol_bps
            };
            if v > max_vol {
                max_vol = v;
            }
        }
        max_vol
    }

    /// Classifies current 3-minute micro-volatility into Calm / Elevated / Panic
    /// tiers aligned with canonical Lua makers (`18 bps` / `28 bps`).
    pub fn micro_vol_tier(&self, now_ms: i64) -> MicroVolTier {
        let vol = self.cross_asset_micro_vol_180s_bps(now_ms);
        if vol >= MICRO_VOL_PANIC_BPS {
            MicroVolTier::Panic
        } else if vol >= MICRO_VOL_ELEVATED_BPS {
            MicroVolTier::Elevated
        } else {
            MicroVolTier::Calm
        }
    }

    /// Edge-triggered flag raised whenever `effective_micro_vol_tier` crosses
    /// between `Calm` and `Elevated`/`Panic`, letting `Core::tick` rebalance
    /// Smart Routing immediately without waiting for the 30s periodic timer.
    pub fn take_micro_vol_tier_changed(&mut self) -> bool {
        let changed = self.micro_vol_tier_changed;
        self.micro_vol_tier_changed = false;
        changed
    }

    fn refresh_micro_vol_tier_state_with_vol(&mut self, vol: f64, now_ms: i64) {
        if !self.cfg.enabled || now_ms <= 0 {
            return;
        }
        let raw = if vol >= MICRO_VOL_PANIC_BPS {
            MicroVolTier::Panic
        } else if vol >= MICRO_VOL_ELEVATED_BPS {
            MicroVolTier::Elevated
        } else {
            MicroVolTier::Calm
        };
        let cur = if raw == MicroVolTier::Calm && now_ms < self.micro_vol_elevated_until_ms {
            MicroVolTier::Elevated
        } else {
            raw
        };
        let prev_high = matches!(
            self.last_micro_vol_tier,
            MicroVolTier::Elevated | MicroVolTier::Panic
        );
        let cur_high = matches!(cur, MicroVolTier::Elevated | MicroVolTier::Panic);
        if prev_high != cur_high {
            self.micro_vol_tier_changed = true;
        }
        self.last_micro_vol_tier = cur;
    }

    fn refresh_micro_vol_tier_state(&mut self, now_ms: i64) {
        if !self.cfg.enabled || now_ms <= 0 {
            return;
        }
        let vol = self.cross_asset_micro_vol_180s_bps_cached(now_ms);
        self.refresh_micro_vol_tier_state_with_vol(vol, now_ms);
    }

    /// Hysteresis-stabilized 3-minute micro-volatility tier: escalates
    /// immediately when 180s range crosses `18 bps` / `28 bps`, and holds
    /// at least `Elevated` for 60s before stepping back down to `Calm`.
    pub fn effective_micro_vol_tier(&self, now_ms: i64) -> MicroVolTier {
        let raw = self.micro_vol_tier(now_ms);
        if raw == MicroVolTier::Calm && now_ms > 0 && now_ms < self.micro_vol_elevated_until_ms {
            MicroVolTier::Elevated
        } else {
            raw
        }
    }

    pub(super) fn spot_return_bps_key(
        &self,
        key: &str,
        window_ms: i64,
        now_ms: i64,
    ) -> Option<f64> {
        let ring = self.asset_micro_samples.get(key)?;
        if ring.len() < 3 {
            return None;
        }
        let &(last_ts, last_px) = ring.back()?;
        if last_px <= 0.0 || now_ms.saturating_sub(last_ts) > 30_000 {
            return None;
        }
        let cutoff = now_ms.saturating_sub(window_ms);
        let start = ring.partition_point(|&(ts, _)| ts < cutoff);
        let mut ref_px = None;
        let mut count = 0usize;
        for &(ts, px) in ring.iter().skip(start) {
            if ts >= cutoff && px > 0.0 {
                if ref_px.is_none() {
                    ref_px = Some(px);
                }
                count += 1;
                if count >= 2 {
                    break;
                }
            }
        }
        if count < 2 {
            return None;
        }
        let base = ref_px?;
        Some(((last_px - base) / base) * 10_000.0)
    }

    /// Signed underlying spot return (in bps) for `asset` over `window_ms`.
    /// Requires at least 3 samples in the window to filter single-tick glitches.
    pub fn spot_return_bps(&self, asset: &str, window_ms: i64, now_ms: i64) -> Option<f64> {
        let key = asset_upper_cow(asset);
        self.spot_return_bps_key(key.as_ref(), window_ms, now_ms)
    }

    /// Causal drawdown from the token's observed round-high peak `best_bid`.
    /// Returns `Decimal::ZERO` if the token has no higher prior bid.
    pub fn token_drop_from_peak(&self, token_id: &str, current_bid: Decimal) -> Decimal {
        if current_bid <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        self.bid_depths
            .get(token_id)
            .map(|st| (st.round_peak_bid - current_bid).max(Decimal::ZERO))
            .unwrap_or(Decimal::ZERO)
    }

    fn normalize_slot_idx(round_slot: i64, round_dur_sec: i64, now_ms: i64) -> (i64, i64) {
        let dur_sec = if round_dur_sec > 0 {
            round_dur_sec
        } else {
            300
        };
        let slot_idx = if round_slot <= 0 {
            now_ms / (dur_sec * 1_000)
        } else {
            crate::round_id::round_slot_index(round_slot, dur_sec)
        };
        (dur_sec, slot_idx)
    }

    pub(super) fn cross_asset_consensus_both(
        &self,
        round_slot: i64,
        round_dur_sec: i64,
        now_ms: i64,
    ) -> (usize, usize, usize) {
        let (dur_sec, slot_idx) = Self::normalize_slot_idx(round_slot, round_dur_sec, now_ms);
        let mut up_aligned = 0usize;
        let mut dn_aligned = 0usize;
        let mut tracked = 0usize;
        for (asset, ring) in &self.asset_micro_samples {
            let Some(&(last_ts, last_px)) = ring.back() else {
                continue;
            };
            if last_px <= 0.0 || now_ms.saturating_sub(last_ts) > 30_000 {
                continue;
            }
            let Some(anchor) = self.round_anchor(asset, dur_sec, slot_idx) else {
                continue;
            };
            if anchor.open_price <= 0.0 {
                continue;
            }
            tracked += 1;
            let diff_bps = ((last_px - anchor.open_price) / anchor.open_price) * 10_000.0;
            if diff_bps >= SMART_ROUTE_SIGN_DEADBAND_BPS {
                up_aligned += 1;
            } else if -diff_bps >= SMART_ROUTE_SIGN_DEADBAND_BPS {
                dn_aligned += 1;
            }
        }
        (up_aligned, dn_aligned, tracked)
    }

    /// Counts `(aligned_assets, tracked_assets)` among monitored crypto spot feeds
    /// whose live spot has moved at least `2 bps` in `is_up`'s direction vs round open.
    pub fn cross_asset_consensus(
        &self,
        is_up: bool,
        round_slot: i64,
        round_dur_sec: i64,
        now_ms: i64,
    ) -> (usize, usize) {
        let (up_aligned, dn_aligned, tracked) =
            self.cross_asset_consensus_both(round_slot, round_dur_sec, now_ms);
        if is_up {
            (up_aligned, tracked)
        } else {
            (dn_aligned, tracked)
        }
    }

    /// Returns signed spot displacement (in bps) AGAINST `held_is_up` vs round
    /// open for every tracked sibling crypto asset (excluding `held_asset`).
    /// Positive bps means the sibling moved in the OPPOSITE direction of our
    /// open position.
    pub fn sibling_spot_against_bps(
        &self,
        held_asset: &str,
        held_is_up: bool,
        round_slot: i64,
        round_dur_sec: i64,
        now_ms: i64,
    ) -> Vec<(String, f64)> {
        let held_key = held_asset.trim().to_ascii_uppercase();
        let (dur_sec, slot_idx) = Self::normalize_slot_idx(round_slot, round_dur_sec, now_ms);
        let opp_sign = if held_is_up { -1.0 } else { 1.0 };
        let mut out = Vec::new();
        for (asset, ring) in &self.asset_micro_samples {
            if asset == &held_key {
                continue;
            }
            let Some(&(last_ts, last_px)) = ring.back() else {
                continue;
            };
            if last_px <= 0.0 || now_ms.saturating_sub(last_ts) > 30_000 {
                continue;
            }
            let Some(anchor) = self.round_anchor(asset, dur_sec, slot_idx) else {
                continue;
            };
            if anchor.open_price <= 0.0 {
                continue;
            }
            let against_bps =
                ((last_px - anchor.open_price) / anchor.open_price) * 10_000.0 * opp_sign;
            out.push((asset.clone(), against_bps));
        }
        out
    }

    /// Number of `>= 2 bps` sign reversals across round open observed so far in this round.
    pub fn round_whipsaw_flips(
        &self,
        asset: &str,
        round_slot: i64,
        round_dur_sec: i64,
        now_ms: i64,
    ) -> u32 {
        let key = asset_upper_cow(asset);
        let (dur_sec, slot_idx) = Self::normalize_slot_idx(round_slot, round_dur_sec, now_ms);
        self.round_anchor(key.as_ref(), dur_sec, slot_idx)
            .map(|a| a.flips)
            .unwrap_or(0)
    }

    /// Live Smart Routing v3 target pool combining macro `SpotPanicLevel` and
    /// per-asset `(AssetSpotRegime, AssetVolTier)` union (keeping a strategy VM
    /// warm whenever at least one tracked asset's current state admits it, while
    /// per-order admission enforces exact `(asset, token)` compatibility).
    pub fn smart_route_target_pool(&self, _now_ms: i64) -> Vec<&'static str> {
        let level = self.level();
        match level {
            SpotPanicLevel::Unsure | SpotPanicLevel::Panic => Vec::new(),
            SpotPanicLevel::Normal | SpotPanicLevel::Elevated => {
                if self.asset_regimes.is_empty() {
                    self.filter_pool_by_pattern(self.eligible_pool_for_regime())
                } else {
                    self.eligible_pool_for_regime()
                        .into_iter()
                        .filter(|s| {
                            self.asset_regimes.values().any(|st| {
                                policy::strategy_allowed_for_asset_state(
                                    s,
                                    level,
                                    st.active,
                                    st.vol_tier,
                                )
                            })
                        })
                        .collect()
                }
            }
        }
    }

    /// True if `strategy` is permitted under the active macro regime and at least
    /// one tracked asset's current microstructure state (falling back to global
    /// pattern before per-asset samples arrive).
    pub fn is_strategy_allowed_in_current_pattern(&self, strategy: &str) -> bool {
        let level = self.level();
        if matches!(level, SpotPanicLevel::Unsure | SpotPanicLevel::Panic) {
            return false;
        }
        if !policy::strategy_allowed_in_macro(strategy, level) {
            return false;
        }
        if self.asset_regimes.is_empty() {
            policy::strategy_allowed_in_pattern(
                strategy,
                self.market_pattern(),
                self.pattern_state.high_vol_gated,
            )
        } else {
            self.asset_regimes.values().any(|st| {
                policy::strategy_allowed_for_asset_state(strategy, level, st.active, st.vol_tier)
            })
        }
    }

    /// Dynamic Smart Routing v3 active pool for engine-level VM admission.
    pub fn smart_route_active_pool(&self, _now_ms: i64) -> Vec<String> {
        let level = self.level();
        match level {
            SpotPanicLevel::Unsure | SpotPanicLevel::Panic => Vec::new(),
            SpotPanicLevel::Normal | SpotPanicLevel::Elevated => {
                if self.asset_regimes.is_empty() {
                    let pattern = self.market_pattern();
                    let high_vol_gated = self.pattern_state.high_vol_gated;
                    self.active_strategy_pool()
                        .into_iter()
                        .filter(|s| policy::strategy_allowed_in_pattern(s, pattern, high_vol_gated))
                        .collect()
                } else {
                    self.active_strategy_pool()
                        .into_iter()
                        .filter(|s| {
                            self.asset_regimes.values().any(|st| {
                                policy::strategy_allowed_for_asset_state(
                                    s,
                                    level,
                                    st.active,
                                    st.vol_tier,
                                )
                            })
                        })
                        .collect()
                }
            }
        }
    }

    /// Full 3-layer Smart Routing v3 per-order admission check:
    /// Macro (`Normal`/`Elevated`/`Panic`/`Unsure`) × Per-Asset (`AssetSpotRegime`
    /// + normalized `AssetVolTier`) × Per-Token (`FastTokenRegime`).
    ///
    /// Never blocks exits, hedges, delta-neutral `pair_*`, market makers, or arb.
    pub fn blocks_smart_route_v3_admission(
        &self,
        asset: &str,
        strategy: &str,
        token_regime: Option<strategy_logic::market_regime::Regime>,
    ) -> Option<String> {
        if !self.cfg.enabled || !self.auto_route || self.is_strategy_exempt(strategy) {
            return None;
        }
        if strategy.starts_with("pair_")
            || strategy == "atomic_batch"
            || strategy == "cross_venue_arb"
            || strategy.contains("market_maker")
            || strategy.contains("slow_mm")
        {
            return None;
        }
        let is_managed = policy::strategy_route_profile(strategy).is_some()
            || strategy.ends_with("_maker")
            || strategy.ends_with("_taker")
            || strategy.starts_with("mined_");
        if !is_managed {
            return None;
        }
        let (spot_regime, vol_tier) = self.asset_regime(asset);
        if !self.cfg.soft_entry_filters_enabled {
            // Two-layer thin pipeline: keep hard macro/stress safety active
            // while delegating entry-signal selectivity to strategies.
            if policy::is_permanently_excluded_strategy(strategy) {
                return Some(format!(
                    "smart_route_excluded_strategy: `{strategy}` permanently excluded from Smart Routing"
                ));
            }
            if !policy::strategy_allowed_in_macro(strategy, self.level()) {
                return Some(format!(
                    "smart_route_macro_regime: `{strategy}` not eligible in macro `{}` regime",
                    self.level().as_str()
                ));
            }
            if vol_tier == AssetVolTier::Shock || spot_regime == AssetSpotRegime::LiquidityStress {
                return Some(format!(
                    "smart_route_asset_stress: {asset} in `{}` / `{}` (strategy `{strategy}` halted on {asset})",
                    spot_regime.as_str(),
                    vol_tier.as_str()
                ));
            }
            if token_regime == Some(strategy_logic::market_regime::Regime::Volatile)
                && !is_contrarian_strategy(strategy)
            {
                return Some(format!(
                    "smart_route_volatile_book_halt: {asset} token book in `volatile` whipsaw (strategy `{strategy}` halted)"
                ));
            }
            return None;
        }
        if asset.eq_ignore_ascii_case("XRP") {
            return Some(format!(
                "smart_route_pruned_asset: XRP excluded due to negative structural EV (strategy `{strategy}`)"
            ));
        }
        if !asset.eq_ignore_ascii_case("BTC")
            && token_regime == Some(strategy_logic::market_regime::Regime::Volatile)
        {
            return Some(format!(
                "smart_route_alt_volatile_quarantine: {asset} blocked in Volatile token book (strategy `{strategy}`)"
            ));
        }
        policy::evaluate_v3_route_admission(
            strategy,
            asset,
            self.level(),
            spot_regime,
            vol_tier,
            token_regime,
        )
        .err()
    }

    /// Effective correlated same-direction per-round position cap for `asset`
    /// under Smart Routing v3: honors `base_cap` (factory default `4`) in
    /// `Normal + TrendClean/CalmRange`, tightens to at most `3` in
    /// `VolExpansion`/`HighVol`/`Elevated`, tightens to at most `2` in
    /// `ChopWhipsaw`, and clamps strictly to `1` in `Shock` or `LiquidityStress`.
    pub fn effective_same_direction_cap(&self, asset: &str, base_cap: usize) -> usize {
        if base_cap <= 1 || !self.cfg.enabled || !self.auto_route {
            return base_cap;
        }
        let (spot_regime, vol_tier) = self.asset_regime(asset);
        if matches!(spot_regime, AssetSpotRegime::LiquidityStress)
            || matches!(vol_tier, AssetVolTier::Shock)
        {
            return 1;
        }
        if matches!(spot_regime, AssetSpotRegime::ChopWhipsaw) {
            return base_cap.min(spot_regime.same_direction_round_cap()).min(2);
        }
        if self.is_elevated()
            || matches!(vol_tier, AssetVolTier::HighVol)
            || matches!(spot_regime, AssetSpotRegime::VolExpansion)
        {
            return base_cap.min(spot_regime.same_direction_round_cap()).min(3);
        }
        base_cap
    }

    /// Surgical malignant-order admission gate for Smart-Routed high-probability
    /// directional entries (`price >= 0.80`, non-pair):
    /// Preserves full healthy entry frequency and per-trade profit while suppressing
    /// the 4 empirically verified malignant-order classes:
    /// 1. Wide-spread / vacuum books (`live_ask - live_bid > 0.02`).
    /// 2. Extreme asymmetric tail trap (`price > 0.93` with `> 45s` remaining before
    ///    the terminal TWAP lock-in window).
    /// 3. Active 5-second short-window spot reversal (`signed_5s_bps < 0.0`).
    /// 4. Unconfirmed 60-second underlying momentum (`signed_60s_bps < 2.0 bps`).
    #[allow(clippy::too_many_arguments)]
    pub fn blocks_smart_route_ev_quality(
        &self,
        asset: &str,
        strategy: &str,
        is_up: bool,
        price: Decimal,
        live_bid: Option<Decimal>,
        live_ask: Option<Decimal>,
        time_left_sec: i64,
        now_ms: i64,
    ) -> Option<String> {
        let is_smart_routed = strategy.ends_with("_maker")
            || strategy.ends_with("_taker")
            || strategy.starts_with("mined_");
        if !self.cfg.enabled
            || !self.auto_route
            || !is_smart_routed
            || strategy.starts_with("pair_")
            || strategy.contains("market_maker")
            || strategy.contains("slow_mm")
            || price < SMART_ROUTE_HIGH_PROB_FLOOR
        {
            return None;
        }
        // 1. Tight-book spread check (reject wide/vacuum books > 2c; thin-book
        //    wide-spread passive Maker quotes inside 2c-7c spreads by design).
        if let (Some(bid), Some(ask)) = (live_bid, live_ask)
            && bid > Decimal::ZERO
            && ask > Decimal::ZERO
        {
            let spread = ask - bid;
            let max_spread = policy::strategy_route_profile(strategy)
                .map(|p| p.max_spread)
                .unwrap_or(SMART_ROUTE_MAX_SPREAD);
            if spread > max_spread {
                return Some(format!(
                    "smart_route_wide_spread: book spread {spread} (> {max_spread}) too wide for high-prob directional entry (strategy `{strategy}`)"
                ));
            }
        }

        let is_passive_maker = policy::strategy_route_profile(strategy)
            .map(|p| p.role == "maker")
            .unwrap_or_else(|| {
                strategy.ends_with("_maker") || strategy == "mined_panic_flight_winner_g1_1"
            });
        let effective_tail_px = if is_passive_maker {
            price
        } else {
            live_ask.filter(|a| *a > Decimal::ZERO).unwrap_or(price)
        };
        let early_tail_cap = policy::strategy_route_profile(strategy)
            .map(|p| p.early_tail_cap)
            .unwrap_or(SMART_ROUTE_EARLY_HIGH_PRICE_CAP);
        if effective_tail_px > early_tail_cap && time_left_sec > SMART_ROUTE_LATE_LOCKIN_SEC {
            return Some(format!(
                "smart_route_asymmetric_tail: effective price {effective_tail_px} > {early_tail_cap} with {time_left_sec}s left (> {SMART_ROUTE_LATE_LOCKIN_SEC}s lock-in window; strategy `{strategy}`)"
            ));
        }

        // 3. 5-second short-window reversal veto (never buy into an active pullback).
        let dir_sign = if is_up { 1.0 } else { -1.0 };
        if let Some(r5) = self.spot_return_bps(asset, 5_000, now_ms) {
            let signed_5 = r5 * dir_sign;
            if signed_5 < SMART_ROUTE_MIN_5S_RETURN_BPS {
                return Some(format!(
                    "smart_route_short_reversal: {asset} 5s spot return {signed_5:+.2} bps < {SMART_ROUTE_MIN_5S_RETURN_BPS:.1} bps against trade direction (strategy `{strategy}`)"
                ));
            }
        }

        // 4. 60-second underlying directional momentum confirmation (>= 2 bps).
        if let Some(r60) = self.spot_return_bps(asset, 60_000, now_ms) {
            let signed_60 = r60 * dir_sign;
            if signed_60 < SMART_ROUTE_MIN_60S_RETURN_BPS {
                return Some(format!(
                    "smart_route_weak_momentum: {asset} 60s spot return {signed_60:+.2} bps < {SMART_ROUTE_MIN_60S_RETURN_BPS:.1} bps (strategy `{strategy}`)"
                ));
            }
        }

        None
    }

    /// L2 book-depth, spread, VWAP impact, and extreme adverse-selection (OBI)
    /// admission gate for ALL Smart-Routed directional opening BUYs (including
    /// the core `<= 0.65` band that `blocks_smart_route_ev_quality` skips).
    /// Exempts delta-neutral `pair_*`, passive market makers, and `atomic_batch`.
    #[allow(clippy::too_many_arguments)]
    pub fn blocks_smart_route_l2_quality(
        &self,
        strategy: &str,
        is_taker: bool,
        live_bid: Option<Decimal>,
        live_ask: Option<Decimal>,
        l2_bid_depth_usd: Option<Decimal>,
        taker_vwap_impact: Option<Decimal>,
        top3_obi: Option<Decimal>,
    ) -> Option<String> {
        if !self.cfg.enabled || !self.auto_route || self.cfg.high_conviction.enabled {
            return None;
        }
        if strategy.starts_with("pair_")
            || strategy == "atomic_batch"
            || strategy == "passive_market_maker"
            || strategy.contains("market_maker")
            || strategy.contains("slow_mm")
        {
            return None;
        }
        let is_smart_routed = strategy.ends_with("_maker")
            || strategy.ends_with("_taker")
            || strategy.starts_with("mined_");
        if !is_smart_routed {
            return None;
        }

        // 1. Wide / vacuum bid-ask spread check (> 4c; thin-book wide-spread
        //    post-only Maker is bounded at 7c while keeping $15 bid depth & OBI guards).
        if let (Some(bid), Some(ask)) = (live_bid, live_ask)
            && bid > Decimal::ZERO
            && ask > Decimal::ZERO
        {
            let spread = ask - bid;
            let max_l2_spread = if !is_taker {
                policy::strategy_route_profile(strategy)
                    .map(|p| p.max_spread)
                    .unwrap_or(SMART_ROUTE_DIRECTIONAL_MAX_SPREAD)
            } else {
                SMART_ROUTE_DIRECTIONAL_MAX_SPREAD
            };
            if spread > max_l2_spread {
                return Some(format!(
                    "smart_route_l2_wide_spread: book spread {spread} (> {max_l2_spread}) too wide for directional entry (strategy `{strategy}`)"
                ));
            }
        }

        // 2. Minimum resting L2 bid notional depth ($15 USD) so exits have real counterparty.
        if let Some(depth_usd) = l2_bid_depth_usd
            && depth_usd < SMART_ROUTE_MIN_L2_BID_DEPTH_USD
        {
            return Some(format!(
                "smart_route_l2_thin_bid_depth: L2 bid depth ${depth_usd:.2} < min ${SMART_ROUTE_MIN_L2_BID_DEPTH_USD:.2} (strategy `{strategy}`)"
            ));
        }

        // 3. Taker ask-side VWAP market impact ceiling (<= 2c).
        if is_taker
            && let Some(impact) = taker_vwap_impact
            && impact > SMART_ROUTE_DIRECTIONAL_MAX_IMPACT
        {
            return Some(format!(
                "smart_route_l2_excessive_impact: taker VWAP impact {impact:.4} > max {SMART_ROUTE_DIRECTIONAL_MAX_IMPACT} (strategy `{strategy}`)"
            ));
        }

        // 4. Extreme top-3 L2 sell-wall adverse OBI veto (<= -0.80, >= 9:1 ask wall);
        //    contrarian mean-reversion strategies are exempt, and high-probability
        //    favorite books (>= 0.80) naturally carry deep MM ask walls required
        //    by breakout strategies (`min_ask_depth >= 200..300`).
        let high_prob_book = live_ask.is_some_and(|a| a >= dec!(0.80));
        if !is_contrarian_strategy(strategy)
            && !high_prob_book
            && let Some(obi) = top3_obi
            && obi <= SMART_ROUTE_HARD_ADVERSE_OBI_FLOOR
        {
            return Some(format!(
                "smart_route_l2_adverse_obi: top-3 L2 OBI {obi:.3} <= {SMART_ROUTE_HARD_ADVERSE_OBI_FLOOR} heavy sell wall (strategy `{strategy}`)"
            ));
        }

        None
    }

    /// Causal whipsaw-chop and cross-asset zero-consensus admission gate for
    /// non-contrarian Smart-Routed directional opening BUYs (#795).
    ///
    /// Preserves healthy trend entries, contrarian mean-reversion
    /// (`reversion_fade_*`), passive market makers, and delta-neutral `pair_*`:
    /// 1. Whipsaw chop: vetoes when the asset has flipped sign `>= 3` times
    ///    (`>= 2 bps` across round open) inside the same round.
    /// 2. Zero consensus: vetoes when `>= 3` crypto spot feeds are tracked in
    ///    the same round and `0` confirm the trade's direction (`>= 2 bps`).
    pub fn blocks_smart_route_regime_signal(
        &self,
        asset: &str,
        strategy: &str,
        is_up: bool,
        round_slot: i64,
        round_dur_sec: i64,
        now_ms: i64,
    ) -> Option<String> {
        if !self.cfg.enabled || !self.auto_route || self.cfg.high_conviction.enabled {
            return None;
        }
        if strategy.starts_with("pair_")
            || is_contrarian_strategy(strategy)
            || strategy == "atomic_batch"
            || strategy == "passive_market_maker"
            || strategy.contains("market_maker")
            || strategy.contains("slow_mm")
        {
            return None;
        }
        let is_smart_routed = strategy.ends_with("_maker")
            || strategy.ends_with("_taker")
            || strategy.starts_with("mined_");
        if !is_smart_routed {
            return None;
        }

        let flips = self.round_whipsaw_flips(asset, round_slot, round_dur_sec, now_ms);
        if flips >= SMART_ROUTE_MAX_WHIPSAW_FLIPS {
            return Some(format!(
                "smart_route_whipsaw_chop: {asset} flipped sign {flips}x (>= {SMART_ROUTE_MAX_WHIPSAW_FLIPS}x) in round {round_slot} (strategy `{strategy}`)"
            ));
        }

        let (aligned, tracked) =
            self.cross_asset_consensus(is_up, round_slot, round_dur_sec, now_ms);
        if tracked >= SMART_ROUTE_MIN_CONSENSUS_TRACKED && aligned == 0 {
            let dir = if is_up { "up" } else { "down" };
            return Some(format!(
                "smart_route_zero_consensus: {aligned}/{tracked} assets confirm `{dir}` in round {round_slot} (strategy `{strategy}`)"
            ));
        }

        None
    }

    /// Computes the projected `Normal` Confidence Index (`0..=100`) used to gate
    /// `Unsure -> Normal` recovery so low-confidence conditions cannot oscillate.
    fn confidence_index_for_base(&self, base: i32, now_ms: i64) -> u8 {
        if !self.cfg.enabled {
            return 100;
        }
        let mut score: i32 = base;
        if let Some(cur) = self.last_spot_price {
            let (low_1m, peak_1m) =
                self.min_max_price_since(&self.fast_samples, now_ms - WINDOW_1M_MS);
            let drop = peak_1m.map_or(Decimal::ZERO, |p| pct_drop(p, cur));
            let rise = low_1m.map_or(Decimal::ZERO, |l| pct_rise(l, cur));
            let move_1m = drop.max(rise);
            let pen = (move_1m * dec!(15)).to_f64().unwrap_or(0.0) as i32;
            score -= pen.clamp(0, 30);
        }
        if self.has_any_drained {
            let drained = self
                .bid_depths
                .iter()
                .filter(|(tok, st)| {
                    !self.is_token_expiring_soon(tok, now_ms)
                        && now_ms.saturating_sub(st.first_seen_at_ms) >= BID_DRAIN_OPEN_WARMUP_MS
                        && st
                            .drained_at_ms
                            .is_some_and(|t| now_ms.saturating_sub(t) <= BID_DRAIN_WINDOW_MS)
                })
                .count() as i32;
            score -= (drained * 15).clamp(0, 30);
        }
        score.clamp(0, 100) as u8
    }

    /// Computes a 0..=100 Confidence Index from live spot drawdown & bid-depth drain.
    pub fn confidence_index(&self, now_ms: i64) -> u8 {
        let base: i32 = match self.level {
            SpotPanicLevel::Normal => 95,
            SpotPanicLevel::Elevated => 58,
            SpotPanicLevel::Panic => 18,
            SpotPanicLevel::Unsure => 25,
        };
        self.confidence_index_for_base(base, now_ms)
    }

    /// Feed a live spot tick. Every traded asset feeds per-asset 1m shock
    /// detection (and synchronized multi-asset Panic escalation), while the
    /// configured anchor asset (default `BTC`) drives the macro regime detector.
    pub fn on_spot(&mut self, asset: &str, price: Decimal, now_ms: i64) {
        if !self.cfg.enabled || price <= Decimal::ZERO || now_ms <= 0 {
            return;
        }
        self.tick_dirty = true;
        self.record_asset_fast_spot(asset, price, now_ms);
        if !asset.eq_ignore_ascii_case(&self.cfg.anchor_asset) {
            return;
        }

        if self.first_spot_ts_ms == 0 {
            self.first_spot_ts_ms = now_ms;
        }
        self.last_spot_price = Some(price);
        self.last_spot_ts_ms = now_ms;

        let push_fast = self
            .fast_samples
            .back()
            .is_none_or(|(t, _, _)| now_ms.saturating_sub(*t) >= 500);
        if push_fast {
            self.fast_samples.push_back((now_ms, price, price));
        } else if let Some(last) = self.fast_samples.back_mut() {
            last.1 = last.1.min(price);
            last.2 = last.2.max(price);
        }
        let mm = match self.fast_samples_minmax {
            Some((lo, hi)) => (lo.min(price), hi.max(price)),
            None => (price, price),
        };
        let mut need_rescan_fast = self.fast_samples_minmax.is_none();
        let fast_cutoff = now_ms.saturating_sub(WINDOW_1M_MS);
        while self
            .fast_samples
            .front()
            .is_some_and(|(t, _, _)| *t < fast_cutoff)
        {
            if let Some((_, lo, hi)) = self.fast_samples.pop_front()
                && (lo == mm.0 || hi == mm.1)
            {
                need_rescan_fast = true;
            }
        }
        while self.fast_samples.len() > MAX_FAST_SAMPLES {
            if let Some((_, lo, hi)) = self.fast_samples.pop_front()
                && (lo == mm.0 || hi == mm.1)
            {
                need_rescan_fast = true;
            }
        }
        if need_rescan_fast {
            let mut nlo: Option<Decimal> = None;
            let mut nhi: Option<Decimal> = None;
            for &(_, lo, hi) in &self.fast_samples {
                nlo = Some(nlo.map_or(lo, |m| m.min(lo)));
                nhi = Some(nhi.map_or(hi, |m| m.max(hi)));
            }
            self.fast_samples_minmax = nlo.zip(nhi);
        } else {
            self.fast_samples_minmax = if self.fast_samples.is_empty() {
                None
            } else {
                Some(mm)
            };
        }

        let push_slow = self
            .slow_samples
            .back()
            .is_none_or(|(t, _, _)| now_ms.saturating_sub(*t) >= 60_000);
        if push_slow {
            self.slow_samples.push_back((now_ms, price, price));
        } else if let Some(last) = self.slow_samples.back_mut() {
            last.1 = last.1.min(price);
            last.2 = last.2.max(price);
        }
        let slow_cutoff = now_ms.saturating_sub(WINDOW_24H_MS);
        while self
            .slow_samples
            .front()
            .is_some_and(|(t, _, _)| *t < slow_cutoff)
        {
            self.slow_samples.pop_front();
        }
        while self.slow_samples.len() > MAX_SLOW_SAMPLES {
            self.slow_samples.pop_front();
        }

        self.evaluate_spot_triggers(price, now_ms);

        // Recover cleanly from fail-closed `Unsure` once a fresh anchor tick
        // arrives AND projected Normal confidence is back at or above the floor
        // (preventing `Unsure <-> Normal` drain-storm oscillation on every tick).
        if self.level == SpotPanicLevel::Unsure {
            let elevated =
                self.elevated_trigger_active(now_ms) || !self.recent_15m_drawdown_cooled(now_ms);
            let projected_normal_conf = self.confidence_index_for_base(95, now_ms);
            if elevated {
                self.transition_to(
                    SpotPanicLevel::Elevated,
                    format!(
                        "anchor_spot_recovered_from_unsure: fresh {} tick -> elevated",
                        self.cfg.anchor_asset
                    ),
                    now_ms,
                );
            } else if projected_normal_conf >= DEFAULT_UNSURE_CONFIDENCE_FLOOR {
                self.transition_to(
                    SpotPanicLevel::Normal,
                    format!(
                        "anchor_spot_recovered_from_unsure: fresh {} tick (conf {projected_normal_conf}%) -> normal",
                        self.cfg.anchor_asset
                    ),
                    now_ms,
                );
            }
        }
    }

    fn record_asset_fast_spot(&mut self, asset: &str, price: Decimal, now_ms: i64) {
        let key_cow = asset_upper_cow(asset);
        let key = key_cow.as_ref();
        if key.is_empty() {
            return;
        }
        if !self.asset_fast_samples.contains_key(key)
            && self.asset_fast_samples.len() >= MAX_TRACKED_ASSETS
        {
            return;
        }
        let ring = if let Some(r) = self.asset_fast_samples.get_mut(key) {
            r
        } else {
            self.asset_fast_samples
                .entry(key_cow.clone().into_owned())
                .or_insert_with(|| VecDeque::with_capacity(MAX_FAST_SAMPLES))
        };
        let push_new = ring
            .back()
            .is_none_or(|(t, _, _)| now_ms.saturating_sub(*t) >= 500);
        if push_new {
            ring.push_back((now_ms, price, price));
        } else if let Some(last) = ring.back_mut() {
            last.1 = last.1.min(price);
            last.2 = last.2.max(price);
        }
        let prev_mm = self.asset_fast_minmax.get(key).copied();
        let mut mm = match prev_mm {
            Some((lo, hi)) => (lo.min(price), hi.max(price)),
            None => (price, price),
        };
        let mut need_rescan = prev_mm.is_none();
        let cutoff = now_ms.saturating_sub(WINDOW_1M_MS);
        while ring.front().is_some_and(|(t, _, _)| *t < cutoff) {
            if let Some((_, lo, hi)) = ring.pop_front()
                && (lo == mm.0 || hi == mm.1)
            {
                need_rescan = true;
            }
        }
        while ring.len() > MAX_FAST_SAMPLES {
            if let Some((_, lo, hi)) = ring.pop_front()
                && (lo == mm.0 || hi == mm.1)
            {
                need_rescan = true;
            }
        }
        if need_rescan {
            let mut nlo: Option<Decimal> = None;
            let mut nhi: Option<Decimal> = None;
            for &(_, lo, hi) in ring.iter() {
                nlo = Some(nlo.map_or(lo, |m| m.min(lo)));
                nhi = Some(nhi.map_or(hi, |m| m.max(hi)));
            }
            mm = nlo.zip(nhi).unwrap_or((price, price));
        }
        if let Some(slot) = self.asset_fast_minmax.get_mut(key) {
            *slot = mm;
        } else {
            self.asset_fast_minmax
                .insert(key_cow.clone().into_owned(), mm);
        }
        let drop = pct_drop(mm.1, price);
        let rise = pct_rise(mm.0, price);

        // Update 1s-bucketed micro-volatility ring (320s) and causal round-open
        // anchors + whipsaw flip counters for 5m/15m rounds.
        if let Some(px_f) = price.to_f64()
            && px_f.is_finite()
            && px_f > 0.0
        {
            let mring = if let Some(r) = self.asset_micro_samples.get_mut(key) {
                r
            } else {
                self.asset_micro_samples
                    .entry(key_cow.clone().into_owned())
                    .or_insert_with(|| VecDeque::with_capacity(330))
            };
            let old_back = mring.back().copied();
            let front_before = mring.front().copied();
            let mut in_place_tail = false;
            let mut pushed_or_updated = false;
            if let Some(last) = mring.back_mut() {
                if now_ms >= last.0 {
                    pushed_or_updated = true;
                    if now_ms.saturating_sub(last.0) < 1_000 {
                        last.1 = px_f;
                        in_place_tail = true;
                    } else {
                        mring.push_back((now_ms, px_f));
                    }
                }
            } else {
                pushed_or_updated = true;
                mring.push_back((now_ms, px_f));
            }
            let micro_cutoff = now_ms.saturating_sub(WINDOW_MICRO_RETENTION_MS);
            while mring.front().is_some_and(|(t, _)| *t < micro_cutoff) {
                mring.pop_front();
            }
            let front_after = mring.front().copied();

            let fast_updated = if pushed_or_updated
                && in_place_tail
                && front_after == front_before
                && let Some((_, old_px)) = old_back
                && let Some(cache) = self.asset_micro_vol_cache.get_mut(key)
                && now_ms >= cache.built_at_ms
                && now_ms < cache.next_expiry_ms
                && old_px > cache.lo
                && old_px < cache.hi
            {
                cache.lo = cache.lo.min(px_f);
                cache.hi = cache.hi.max(px_f);
                cache.vol_bps = if cache.count >= 2 && cache.lo > 0.0 && cache.hi >= cache.lo {
                    ((cache.hi - cache.lo) / cache.lo) * 10_000.0
                } else {
                    0.0
                };
                cache.built_at_ms = now_ms;
                true
            } else {
                false
            };
            if !fast_updated
                && (pushed_or_updated
                    || self
                        .asset_micro_vol_cache
                        .get(key)
                        .is_none_or(|c| now_ms < c.built_at_ms || now_ms >= c.next_expiry_ms))
            {
                let fresh = compute_micro_vol_180s_cache(mring, now_ms);
                if let Some(slot) = self.asset_micro_vol_cache.get_mut(key) {
                    *slot = fresh;
                } else {
                    self.asset_micro_vol_cache
                        .insert(key_cow.clone().into_owned(), fresh);
                }
            }

            let asset_anchors = if let Some(a) = self.round_spot_anchors.get_mut(key) {
                a
            } else {
                self.round_spot_anchors
                    .entry(key_cow.clone().into_owned())
                    .or_default()
            };
            for dur_sec in [300i64, 900i64, 3600i64] {
                let dur_ms = dur_sec * 1_000;
                let slot_idx = now_ms / dur_ms;
                let slot_key = (dur_sec, slot_idx);
                if let Some(anchor) = asset_anchors.get_mut(&slot_key) {
                    anchor.last_ts_ms = now_ms;
                    if anchor.open_price > 0.0 {
                        let diff_bps = ((px_f - anchor.open_price) / anchor.open_price) * 10_000.0;
                        if diff_bps.abs() >= SMART_ROUTE_SIGN_DEADBAND_BPS {
                            let sign = if diff_bps > 0.0 { 1i8 } else { -1i8 };
                            if anchor.last_sign != 0 && anchor.last_sign != sign {
                                anchor.flips = anchor.flips.saturating_add(1);
                            }
                            anchor.last_sign = sign;
                        }
                    }
                } else {
                    let dur_entries = asset_anchors.keys().filter(|(d, _)| *d == dur_sec).count();
                    if dur_entries >= MAX_ROUND_ANCHORS_PER_ASSET
                        && let Some(oldest_k) = asset_anchors
                            .iter()
                            .filter(|((d, _), _)| *d == dur_sec)
                            .min_by_key(|(_, st)| st.last_ts_ms)
                            .map(|(&k, _)| k)
                    {
                        asset_anchors.remove(&oldest_k);
                    }
                    asset_anchors.insert(
                        slot_key,
                        RoundSpotAnchor {
                            open_price: px_f,
                            last_sign: 0,
                            flips: 0,
                            last_ts_ms: now_ms,
                        },
                    );
                }
            }

            let cross_vol = self.cross_asset_micro_vol_180s_bps_cached(now_ms);
            if cross_vol >= MICRO_VOL_ELEVATED_BPS {
                self.micro_vol_elevated_until_ms = self
                    .micro_vol_elevated_until_ms
                    .max(now_ms.saturating_add(60_000));
            }
            self.refresh_micro_vol_tier_state_with_vol(cross_vol, now_ms);
            self.refresh_single_asset_regime_throttled(key, now_ms);
        }
        let move_1m = drop.max(rise);
        if move_1m >= DEFAULT_ASSET_SPIKE_1M_PCT {
            let cd_ms = DEFAULT_ASSET_SPIKE_COOLDOWN_SECS.saturating_mul(1_000);
            let until = now_ms.saturating_add(cd_ms);
            if let Some(u) = self.asset_spike_until_ms.get_mut(key) {
                *u = (*u).max(until);
            } else {
                self.asset_spike_until_ms
                    .insert(key_cow.clone().into_owned(), until);
            }
            let active_shock_assets = self
                .asset_spike_until_ms
                .values()
                .filter(|&&u| now_ms < u)
                .count();
            if active_shock_assets >= 2 {
                let dir = if drop >= rise { "-" } else { "+" };
                self.enter_panic(
                    format!(
                        "multi_asset_1m_shock: {active_shock_assets} assets in 1m shock (latest {key} {dir}{move_1m:.2}% >= {DEFAULT_ASSET_SPIKE_1M_PCT}%)"
                    ),
                    now_ms,
                );
            }
        }
    }

    /// Record a round token's expiry timestamp (`expires_at_ms`) so normal
    /// end-of-round market-maker withdrawals within `expiry_exempt_secs` do
    /// not false-trigger `bid_depth_vacuum`.
    pub fn register_token_expiry(&mut self, token_id: &str, expires_at_ms: i64) {
        if expires_at_ms <= 0 || token_id.is_empty() {
            return;
        }
        self.tick_dirty = true;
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
        for &(t, lo, hi) in self.fast_samples.iter().rev() {
            if t < cutoff {
                break;
            }
            if lo > Decimal::ZERO && hi > Decimal::ZERO {
                count += 1;
                min_p = Some(min_p.map_or(lo, |m| m.min(lo)));
                max_p = Some(max_p.map_or(hi, |m| m.max(hi)));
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
    /// bid-depth vacuum (sudden liquidity withdrawal across multiple tokens)
    /// and maintain each token's causal round-high peak bid.
    pub fn on_book_bids(&mut self, token_id: &str, bids: &[(Decimal, Decimal)], now_ms: i64) {
        if !self.cfg.enabled || now_ms <= 0 {
            return;
        }
        let best_bid = bids
            .iter()
            .map(|(px, _)| *px)
            .filter(|px| *px > Decimal::ZERO)
            .max()
            .unwrap_or(Decimal::ZERO);
        let depth: Decimal = bids.iter().take(3).map(|(_, sz)| *sz).sum();
        self.on_book_bid_summary(token_id, best_bid, depth, now_ms);
    }

    /// Zero-scan variant of [`Self::on_book_bids`] for callers that have already
    /// extracted `(best_bid, top3_bid_depth)` from the L2 snapshot.
    pub fn on_book_bid_summary(
        &mut self,
        token_id: &str,
        best_bid: Decimal,
        depth: Decimal,
        now_ms: i64,
    ) {
        if !self.cfg.enabled || now_ms <= 0 {
            return;
        }

        let drain_ratio_floor = (dec!(100) - self.cfg.bid_drain_pct) / dec!(100);
        let min_baseline = self.cfg.bid_drain_min_baseline;

        let entry = if let Some(entry) = self.bid_depths.get_mut(token_id) {
            entry
        } else {
            if self.bid_depths.len() >= MAX_TRACKED_TOKENS
                && let Some(oldest) = self
                    .bid_depths
                    .iter()
                    .min_by_key(|(_, st)| st.last_at_ms)
                    .map(|(k, _)| k.clone())
            {
                self.bid_depths.remove(&oldest);
            }
            self.bid_depths.insert(
                token_id.to_string(),
                BidDepthState {
                    first_seen_at_ms: now_ms,
                    peak_depth: depth,
                    peak_at_ms: now_ms,
                    last_depth: depth,
                    last_at_ms: now_ms,
                    drained_at_ms: None,
                    round_peak_bid: best_bid,
                    last_best_bid: best_bid,
                },
            );
            self.bid_depths
                .get_mut(token_id)
                .expect("bid depth entry just inserted")
        };
        if best_bid > Decimal::ZERO {
            entry.last_best_bid = best_bid;
            if best_bid > entry.round_peak_bid {
                entry.round_peak_bid = best_bid;
            }
        }
        entry.last_depth = depth;
        entry.last_at_ms = now_ms;

        if self.is_token_expiring_soon(token_id, now_ms) {
            if let Some(st) = self.bid_depths.get_mut(token_id) {
                st.drained_at_ms = None;
            }
            return;
        }

        let entry = self
            .bid_depths
            .get_mut(token_id)
            .expect("bid depth entry just inserted");
        if now_ms.saturating_sub(entry.peak_at_ms) > BID_DRAIN_WINDOW_MS
            || depth >= entry.peak_depth
        {
            entry.peak_depth = depth;
            entry.peak_at_ms = now_ms;
        }

        // Exempt newly-opened round tokens during initial MM quote seeding.
        if now_ms.saturating_sub(entry.first_seen_at_ms) < BID_DRAIN_OPEN_WARMUP_MS {
            entry.drained_at_ms = None;
            return;
        }

        // Instantaneous >=50% top-3 bid depth cliff within 3s that leaves the
        // book genuinely thin puts full-network opening routing to sleep for 10s.
        // Skip extreme dust/resolved tail tokens (<0.05 or >0.95) where MMs
        // routinely clear quotes near settlement.
        let effective_bid = if best_bid > Decimal::ZERO {
            best_bid
        } else {
            entry.last_best_bid
        };
        let active_price_band = effective_bid <= Decimal::ZERO
            || (effective_bid >= dec!(0.05) && effective_bid <= dec!(0.95));
        if active_price_band
            && let Some(cliff_reason) = self.liquidity_cliff.on_depth(
                &self.cfg.high_conviction,
                token_id,
                depth,
                now_ms,
                false,
            )
        {
            self.last_reason = cliff_reason;
            self.drain_pending = true;
        }

        let just_drained = if active_price_band {
            entry.peak_depth >= min_baseline && depth <= entry.peak_depth * drain_ratio_floor
        } else {
            entry.drained_at_ms = None;
            false
        };
        if just_drained {
            entry.drained_at_ms = Some(now_ms);
            self.has_any_drained = true;
            self.tick_dirty = true;
        } else if active_price_band
            && entry.peak_depth > Decimal::ZERO
            && depth >= entry.peak_depth * dec!(0.60)
        {
            entry.drained_at_ms = None;
        }
        if just_drained && let Some(asset_key) = self.token_assets.get(token_id).cloned() {
            self.refresh_single_asset_regime_throttled(&asset_key, now_ms);
        }

        if just_drained || self.has_any_drained {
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
            if recent_drained == 0 {
                self.has_any_drained = false;
            } else if recent_drained >= self.cfg.drain_tokens_trigger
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
    }

    /// True during US active equity/crypto whipsaw hours (Mon–Fri 09:00–17:00
    /// `America/New_York`, with automatic EST/EDT DST handling).
    pub fn is_us_session_active(now_ms: i64) -> bool {
        if now_ms <= 0 {
            return false;
        }
        let minute_bucket = now_ms.div_euclid(60_000);
        thread_local! {
            static US_SESSION_CACHE: std::cell::Cell<(i64, bool)> =
                const { std::cell::Cell::new((i64::MIN, false)) };
        }
        US_SESSION_CACHE.with(|cache| {
            let (cached_min, cached_active) = cache.get();
            if cached_min == minute_bucket {
                return cached_active;
            }
            let offset_min = crate::risk::trading_window::resolve_tz_offset_min(
                Some("America/New_York"),
                -300,
                now_ms,
            );
            let local_min = minute_bucket + i64::from(offset_min);
            let day_idx = local_min.div_euclid(1440);
            let minute_of_day = local_min.rem_euclid(1440);
            let iso_day = ((day_idx + 3).rem_euclid(7) + 1) as u8;
            let active = (1..=5).contains(&iso_day) && (540..1020).contains(&minute_of_day);
            cache.set((minute_bucket, active));
            active
        })
    }

    fn us_session_floor_applies(&self, now_ms: i64) -> bool {
        self.cfg.us_session_floor_elevated && Self::is_us_session_active(now_ms)
    }

    fn effective_elevated_thresholds(&self, now_ms: i64) -> (Decimal, Decimal) {
        let factor = if self.us_session_floor_applies(now_ms) {
            US_SESSION_ELEVATED_TIGHTEN_FACTOR
        } else {
            Decimal::ONE
        };
        (
            (self.cfg.panic_1m_drop_pct / dec!(2)) * factor,
            self.cfg.elevated_1h_move_pct * factor,
        )
    }

    fn recent_15m_drawdown_cooled(&self, now_ms: i64) -> bool {
        let Some(cur) = self.last_spot_price else {
            return true;
        };
        let cool_threshold = self.cfg.elevated_1h_move_pct / dec!(2);
        let (low_15m, peak_15m) =
            self.min_max_price_since(&self.slow_samples, now_ms - WINDOW_15M_MS);
        let drop_ok = peak_15m.is_none_or(|p| pct_drop(p, cur) < cool_threshold);
        let rise_ok = low_15m.is_none_or(|l| pct_rise(l, cur) < cool_threshold);
        drop_ok && rise_ok
    }

    fn elevated_trigger_active(&self, now_ms: i64) -> bool {
        let Some(cur) = self.last_spot_price else {
            return false;
        };
        let (eff_1m, eff_1h) = self.effective_elevated_thresholds(now_ms);
        let (low_1m, peak_1m) = self.min_max_price_since(&self.fast_samples, now_ms - WINDOW_1M_MS);
        if peak_1m.is_some_and(|p| pct_drop(p, cur) >= eff_1m)
            || low_1m.is_some_and(|l| pct_rise(l, cur) >= eff_1m)
        {
            return true;
        }
        let (low_1h, peak_1h) = self.min_max_price_since(&self.slow_samples, now_ms - WINDOW_1H_MS);
        peak_1h.is_some_and(|p| pct_drop(p, cur) >= eff_1h)
            || low_1h.is_some_and(|l| pct_rise(l, cur) >= eff_1h)
    }

    fn compute_next_tick_change_ms(&self, now_ms: i64) -> i64 {
        if self.has_any_drained
            || self.level == SpotPanicLevel::Unsure
            || self.pattern_state.pending_candidate.is_some()
            || self.asset_regimes.values().any(|st| {
                st.pending_candidate.is_some()
                    || matches!(st.vol_tier, AssetVolTier::HighVol | AssetVolTier::Shock)
            })
        {
            return now_ms;
        }
        let mut next = i64::MAX;
        let bump = |next: &mut i64, ts: i64| {
            if ts > now_ms {
                *next = (*next).min(ts);
            }
        };
        if self.last_spot_ts_ms > 0 && self.level != SpotPanicLevel::Panic {
            bump(
                &mut next,
                self.last_spot_ts_ms
                    .saturating_add(DEFAULT_SPOT_STALE_UNSURE_MS)
                    .saturating_add(1),
            );
        }
        bump(&mut next, self.panic_until_ms);
        bump(&mut next, self.elevated_until_ms);
        bump(&mut next, self.micro_vol_elevated_until_ms);
        bump(&mut next, self.pattern_state.hold_until_ms);
        bump(&mut next, self.pattern_state.cooldown_until_ms);
        for &until in self.asset_spike_until_ms.values() {
            bump(&mut next, until);
        }
        for st in self.asset_regimes.values() {
            bump(&mut next, st.vol_hold_until_ms);
            bump(&mut next, st.hold_until_ms);
            bump(&mut next, st.cooldown_until_ms);
        }
        if self.cfg.us_session_floor_elevated {
            bump(
                &mut next,
                (now_ms.div_euclid(60_000) + 1).saturating_mul(60_000),
            );
        }
        bump(&mut next, (now_ms / 300_000 + 1).saturating_mul(300_000));

        let next_window_expiry_dec =
            |ring: &VecDeque<(i64, Decimal, Decimal)>, win: i64, next: &mut i64| {
                let cutoff = now_ms.saturating_sub(win);
                let idx = ring.partition_point(|&(t, _, _)| t < cutoff);
                if let Some(&(t, _, _)) = ring.get(idx) {
                    let exp = t.saturating_add(win).saturating_add(1);
                    if exp > now_ms {
                        *next = (*next).min(exp);
                    }
                }
            };
        next_window_expiry_dec(&self.fast_samples, WINDOW_1M_MS, &mut next);
        next_window_expiry_dec(&self.slow_samples, WINDOW_15M_MS, &mut next);
        next_window_expiry_dec(&self.slow_samples, WINDOW_1H_MS, &mut next);

        for ring in self.asset_micro_samples.values() {
            if let Some(&(last_ts, _)) = ring.back() {
                bump(&mut next, last_ts.saturating_add(30_000).saturating_add(1));
            }
            for win in [45_000i64, WINDOW_1M_MS, WINDOW_3M_MS] {
                let cutoff = now_ms.saturating_sub(win);
                let idx = ring.partition_point(|&(t, _)| t < cutoff);
                if let Some(&(t, _)) = ring.get(idx) {
                    bump(&mut next, t.saturating_add(win).saturating_add(1));
                }
            }
        }
        next
    }

    /// Periodic clock advance: enforces fail-closed `Unsure` on stale anchor
    /// spot, stepped `Panic -> Elevated -> Normal` hysteresis recovery, and
    /// volatility-confirmed US-session threshold tightening.
    pub fn tick(&mut self, now_ms: i64) {
        if !self.cfg.enabled || now_ms <= 0 {
            return;
        }
        if !self.tick_dirty && now_ms < self.next_tick_change_ms {
            for st in self.asset_regimes.values_mut() {
                st.last_eval_ms = now_ms;
            }
            return;
        }
        // Fail-closed: if the anchor spot feed was active and has gone silent
        // past `DEFAULT_SPOT_STALE_UNSURE_MS`, enter `Unsure` (close-only)
        // unless already locked in `Panic`.
        if self.last_spot_ts_ms > 0
            && self.level != SpotPanicLevel::Panic
            && now_ms.saturating_sub(self.last_spot_ts_ms) > DEFAULT_SPOT_STALE_UNSURE_MS
        {
            let age_s = now_ms.saturating_sub(self.last_spot_ts_ms) / 1_000;
            self.enter_unsure(
                format!(
                    "anchor_spot_stale: {} feed silent for {age_s}s (> {}s)",
                    self.cfg.anchor_asset,
                    DEFAULT_SPOT_STALE_UNSURE_MS / 1_000
                ),
                now_ms,
            );
            return;
        }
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
            SpotPanicLevel::Normal if self.elevated_trigger_active(now_ms) => {
                let reason = if self.us_session_floor_applies(now_ms) {
                    "us_session_elevated_volatility: US active session tightened threshold triggered".to_string()
                } else {
                    "spot_volatility_elevated: elevated regime trigger active".to_string()
                };
                self.enter_elevated(reason, now_ms);
            }
            SpotPanicLevel::Normal
                if self.last_spot_ts_ms > 0
                    && self.confidence_index(now_ms) < DEFAULT_UNSURE_CONFIDENCE_FLOOR =>
            {
                let conf = self.confidence_index(now_ms);
                self.enter_unsure(
                    format!("low_confidence({conf}% < {DEFAULT_UNSURE_CONFIDENCE_FLOOR}%)"),
                    now_ms,
                );
            }
            _ => {}
        }
        self.refresh_micro_vol_tier_state(now_ms);
        self.refresh_market_pattern(now_ms);
        self.refresh_asset_regimes(now_ms);
        self.next_tick_change_ms = self.compute_next_tick_change_ms(now_ms);
        self.tick_dirty = false;
    }

    fn is_high_vol_specialist(strategy: &str) -> bool {
        policy::strategy_route_profile(strategy).is_some_and(|p| p.allow_in_elevated)
            || strategy.starts_with("elevated_")
            || strategy.starts_with("panic_")
    }

    /// Returns `Some(reason)` when an opening BUY price exceeds the high-vol
    /// entry cap (`high_vol_max_entry_px`, default `0.92`) during `Elevated` or
    /// `Panic` regimes, or unconditionally for `elevated_*` / `panic_*`
    /// high-vol specialists (including when activated via 3m micro-vol in macro
    /// `Normal`). Exits and `pair_*` collectors are never blocked here.
    pub fn blocks_high_vol_entry_price(&self, price: Decimal, strategy: &str) -> Option<String> {
        if !self.cfg.enabled || !self.auto_route || strategy.starts_with("pair_") {
            return None;
        }
        let cap = self.cfg.high_vol_max_entry_px;
        if cap <= Decimal::ZERO || cap >= Decimal::ONE {
            return None;
        }
        let applies = matches!(
            self.level(),
            SpotPanicLevel::Elevated | SpotPanicLevel::Panic
        ) || Self::is_high_vol_specialist(strategy);
        if !applies {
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

    /// Enforces declarative per-strategy `max_entry_px` from [`STRATEGY_ROUTE_PROFILES`]
    /// for registered active strategies and falls back to `smart_route_max_entry_px`
    /// (`0.65`) for unlisted directional strategies.
    pub fn blocks_smart_route_entry_price(&self, price: Decimal, strategy: &str) -> Option<String> {
        if !self.cfg.enabled || !self.auto_route || self.cfg.high_conviction.enabled {
            return None;
        }
        if strategy.starts_with("pair_")
            || strategy == "atomic_batch"
            || strategy == "passive_market_maker"
            || strategy == "cross_venue_arb"
            || strategy.contains("market_maker")
            || strategy.contains("slow_mm")
        {
            return None;
        }
        if let Some(profile) = policy::strategy_route_profile(strategy) {
            if price > profile.max_entry_px {
                return Some(format!(
                    "smart_route_entry_price_cap: buy price {price} exceeds profile cap {} (strategy `{strategy}`)",
                    profile.max_entry_px
                ));
            }
            return None;
        }
        let cap = self.cfg.smart_route_max_entry_px;
        if cap <= Decimal::ZERO || cap >= Decimal::ONE || Self::is_high_vol_specialist(strategy) {
            return None;
        }
        let is_smart_routed = strategy.ends_with("_maker")
            || strategy.ends_with("_taker")
            || strategy.starts_with("mined_");
        if !is_smart_routed {
            return None;
        }
        if price > cap {
            return Some(format!(
                "smart_route_entry_price_cap: buy price {price} exceeds {cap} (strategy `{strategy}`)"
            ));
        }
        None
    }

    /// Returns `Some(reason)` when a strategy's opening BUY must be blocked.
    /// Exempt strategies (`panic_crush_5m_maker`, `panic_dual_5m_maker`,
    /// `panic_mom_5m_maker`) are routed past `Panic`.
    pub fn blocks_new_entry(&self, strategy: &str, now_ms: i64) -> Option<String> {
        if !self.cfg.enabled || !self.auto_route {
            return None;
        }
        if let Some(cliff_reason) = self.liquidity_cliff.sleeping_reason(now_ms) {
            return Some(cliff_reason);
        }
        if self.level == SpotPanicLevel::Unsure {
            return Some(format!(
                "spot_regime_unsure: {} (strategy `{strategy}` close-only; fail-closed)",
                self.last_reason
            ));
        }
        if self.level == SpotPanicLevel::Panic {
            if self.is_strategy_exempt(strategy) {
                return None;
            }
            let rem_secs = (self.panic_until_ms.saturating_sub(now_ms) + 999) / 1_000;
            return Some(format!(
                "spot_panic_halt: {} (strategy `{strategy}` halted; cooldown {rem_secs}s remaining)",
                self.last_reason
            ));
        }
        let is_smart_routed = strategy.ends_with("_maker")
            || strategy.ends_with("_taker")
            || strategy.starts_with("mined_");
        if self.cfg.cold_start_warmup_secs > 0
            && self.first_spot_ts_ms > 0
            && is_smart_routed
            && !self.is_strategy_exempt(strategy)
        {
            let elapsed_ms = now_ms.saturating_sub(self.first_spot_ts_ms);
            let warmup_ms = self.cfg.cold_start_warmup_secs.saturating_mul(1_000);
            if elapsed_ms < warmup_ms {
                let rem_secs = (warmup_ms.saturating_sub(elapsed_ms) + 999) / 1_000;
                return Some(format!(
                    "cold_start_warmup: {} spot ring warming up ({rem_secs}s remaining; strategy `{strategy}` deferred)",
                    self.cfg.anchor_asset
                ));
            }
        }
        None
    }

    /// Returns `Some(reason)` when a specific asset is in an active 1-minute
    /// bidirectional shock cooldown and the strategy is not panic-exempt.
    /// Prevents altcoin-only flash crashes/pumps (e.g. SOL/XRP) from wiping
    /// out calm strategies while BTC remains flat.
    pub fn blocks_asset_entry(&self, asset: &str, strategy: &str, now_ms: i64) -> Option<String> {
        if !self.cfg.enabled
            || !self.auto_route
            || self.is_strategy_exempt(strategy)
            || asset.is_empty()
        {
            return None;
        }
        let key = asset.trim().to_ascii_uppercase();
        if let Some(&until_ms) = self.asset_spike_until_ms.get(&key)
            && now_ms < until_ms
        {
            let rem_secs = (until_ms.saturating_sub(now_ms) + 999) / 1_000;
            return Some(format!(
                "asset_spot_spike_halt: {key} 1m shock active (strategy `{strategy}` halted on {key}; cooldown {rem_secs}s remaining)"
            ));
        }
        None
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

    /// Returns `< 1.0` (default `0.50`) when a high-price (`> 0.65`, or `> 0.76`
    /// for mid-band directional Takers) negative-asymmetry 5m opening BUY fires
    /// early in a round (`time_left_sec > early_entry_cutoff_secs`, default `120s`).
    /// Cheap-convexity entries (`<= 0.65`), mid-band impulse Takers (`<= 0.76`),
    /// and tail entries (`<= 120s`) stay at full `1.0x` size.
    pub fn early_entry_size_scale(
        &self,
        strategy: &str,
        price: Decimal,
        time_left_sec: i64,
    ) -> Decimal {
        let is_managed_directional = (strategy.ends_with("_maker")
            || strategy.ends_with("_taker")
            || strategy.starts_with("mined_"))
            && !strategy.starts_with("pair_")
            && !strategy.contains("market_maker")
            && !strategy.contains("slow_mm");
        if !self.cfg.enabled
            || !self.auto_route
            || !is_managed_directional
            || price <= DEFAULT_SMART_ROUTE_MAX_ENTRY_PX
            || self.cfg.early_entry_cutoff_secs <= 0
            || self.cfg.early_entry_size_scale >= Decimal::ONE
            || self.cfg.early_entry_size_scale <= Decimal::ZERO
        {
            return Decimal::ONE;
        }
        if time_left_sec > self.cfg.early_entry_cutoff_secs && time_left_sec < i64::MAX {
            self.cfg.early_entry_size_scale
        } else {
            Decimal::ONE
        }
    }

    pub fn payoff_sizing_enabled(&self) -> bool {
        self.cfg.payoff_sizing_enabled
    }

    /// Bilateral price-band risk-parity size multiplier for binary-option opening BUY entries.
    /// - Convex cheap entries (`< 0.40`) keep `0.85x` sizing.
    /// - Coin-flip maximum-variance zone (`0.40..0.55`) is throttled to `0.45x`.
    /// - Latency-resilient mid-band sweet spot (`0.55..=0.76`) carries `0.75x`
    ///   sizing (bounded variance under 1,000ms RTT while lifting R:R allocation).
    /// - High-price negative-odds tail (`> 0.76`) steps down (`0.50x` for
    ///   `0.76..=0.85`, `0.35x` for `0.85..=0.90`, `0.20x` for `> 0.90`)
    ///   because binary payout is capped at `$1.00`.
    pub fn payoff_size_scale(&self, strategy: &str, price: Decimal) -> Decimal {
        let is_canonical_taker = matches!(
            strategy,
            "sol_xrp_late_confirm_taker"
                | "btc_vol_breakout_5m_taker"
                | "early_impulse_5m_taker"
                | "mid_reversion_5m_taker"
                | "mid_band_impulse_5m_taker"
                | "late_lockin_5m_taker"
                | "btc_lead_alt_catchup_5m_taker"
        );
        let is_managed_directional =
            (strategy.ends_with("_maker") || strategy.starts_with("mined_") || is_canonical_taker)
                && !strategy.starts_with("pair_")
                && !strategy.contains("market_maker")
                && !strategy.contains("slow_mm");
        if !self.cfg.enabled
            || !self.auto_route
            || !self.cfg.payoff_sizing_enabled
            || !is_managed_directional
        {
            return Decimal::ONE;
        }
        if is_contrarian_strategy(strategy) && price <= dec!(0.55) {
            return dec!(0.45);
        }
        if price < dec!(0.40) {
            dec!(0.85)
        } else if price < dec!(0.55) {
            dec!(0.45)
        } else if price <= dec!(0.76) {
            dec!(0.75)
        } else if price <= dec!(0.85) {
            dec!(0.50)
        } else if price <= dec!(0.90) {
            dec!(0.35)
        } else {
            dec!(0.20)
        }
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
        let (eff_elev_1m, eff_elev_1h) = self.effective_elevated_thresholds(now_ms);

        let (low_1m, peak_1m) = match self.fast_samples_minmax {
            Some((lo, hi)) => (Some(lo), Some(hi)),
            None => (None, None),
        };
        let drop_1m = peak_1m.map_or(Decimal::ZERO, |p| pct_drop(p, current_price));
        let rise_1m = low_1m.map_or(Decimal::ZERO, |l| pct_rise(l, current_price));
        if drop_1m >= self.cfg.panic_1m_drop_pct {
            let p = peak_1m.unwrap_or(current_price);
            self.enter_panic(
                format!(
                    "{} 1m drop -{drop_1m:.2}% >= -{}% (peak {p} -> {current_price})",
                    self.cfg.anchor_asset, self.cfg.panic_1m_drop_pct
                ),
                now_ms,
            );
            return;
        }
        if rise_1m >= self.cfg.panic_1m_drop_pct {
            let l = low_1m.unwrap_or(current_price);
            self.enter_panic(
                format!(
                    "{} 1m spike +{rise_1m:.2}% >= +{}% (low {l} -> {current_price})",
                    self.cfg.anchor_asset, self.cfg.panic_1m_drop_pct
                ),
                now_ms,
            );
            return;
        }
        if drop_1m >= eff_elev_1m {
            self.enter_elevated(
                format!(
                    "{} 1m volatility -{drop_1m:.2}% >= {eff_elev_1m:.2}% (elevated regime)",
                    self.cfg.anchor_asset
                ),
                now_ms,
            );
        } else if rise_1m >= eff_elev_1m {
            self.enter_elevated(
                format!(
                    "{} 1m surge +{rise_1m:.2}% >= {eff_elev_1m:.2}% (elevated regime)",
                    self.cfg.anchor_asset
                ),
                now_ms,
            );
        }

        let (low_15m, peak_15m) =
            self.min_max_price_since(&self.slow_samples, now_ms - WINDOW_15M_MS);
        let drop_15m = peak_15m.map_or(Decimal::ZERO, |p| pct_drop(p, current_price));
        let rise_15m = low_15m.map_or(Decimal::ZERO, |l| pct_rise(l, current_price));
        if drop_15m >= self.cfg.panic_15m_drop_pct {
            let p = peak_15m.unwrap_or(current_price);
            self.enter_panic(
                format!(
                    "{} 15m drop -{drop_15m:.2}% >= -{}% (peak {p} -> {current_price})",
                    self.cfg.anchor_asset, self.cfg.panic_15m_drop_pct
                ),
                now_ms,
            );
            return;
        }
        if rise_15m >= self.cfg.panic_15m_drop_pct {
            let l = low_15m.unwrap_or(current_price);
            self.enter_panic(
                format!(
                    "{} 15m spike +{rise_15m:.2}% >= +{}% (low {l} -> {current_price})",
                    self.cfg.anchor_asset, self.cfg.panic_15m_drop_pct
                ),
                now_ms,
            );
            return;
        }

        let (low_1h, peak_1h) = self.min_max_price_since(&self.slow_samples, now_ms - WINDOW_1H_MS);
        if let Some(peak_1h) = peak_1h {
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
            if drop_1h >= eff_elev_1h {
                self.enter_elevated(
                    format!(
                        "{} 1h drawdown -{drop_1h:.2}% >= {eff_elev_1h:.2}% (elevated regime)",
                        self.cfg.anchor_asset
                    ),
                    now_ms,
                );
            }
        }
        if let Some(low_1h) = low_1h {
            let rally_1h = pct_rise(low_1h, current_price);
            if rally_1h >= self.cfg.panic_1h_drop_pct {
                self.enter_panic(
                    format!(
                        "{} 1h surge +{rally_1h:.2}% >= +{}% (low {low_1h} -> {current_price})",
                        self.cfg.anchor_asset, self.cfg.panic_1h_drop_pct
                    ),
                    now_ms,
                );
                return;
            }
            if rally_1h >= eff_elev_1h {
                self.enter_elevated(
                    format!(
                        "{} 1h surge +{rally_1h:.2}% >= {eff_elev_1h:.2}% (elevated regime)",
                        self.cfg.anchor_asset
                    ),
                    now_ms,
                );
            }
        }

        let (low_24h, peak_24h) =
            self.min_max_price_since(&self.slow_samples, now_ms - WINDOW_24H_MS);
        if let Some(peak_24h) = peak_24h {
            let drop_24h = pct_drop(peak_24h, current_price);
            if drop_24h >= self.cfg.panic_24h_drop_pct {
                self.enter_panic(
                    format!(
                        "{} 24h crash -{drop_24h:.2}% >= -{}% (peak {peak_24h} -> {current_price})",
                        self.cfg.anchor_asset, self.cfg.panic_24h_drop_pct
                    ),
                    now_ms,
                );
                return;
            }
        }
        if let Some(low_24h) = low_24h {
            let rally_24h = pct_rise(low_24h, current_price);
            if rally_24h >= self.cfg.panic_24h_drop_pct {
                self.enter_panic(
                    format!(
                        "{} 24h squeeze +{rally_24h:.2}% >= +{}% (low {low_24h} -> {current_price})",
                        self.cfg.anchor_asset, self.cfg.panic_24h_drop_pct
                    ),
                    now_ms,
                );
            }
        }
    }

    fn min_max_price_since(
        &self,
        ring: &VecDeque<(i64, Decimal, Decimal)>,
        since_ms: i64,
    ) -> (Option<Decimal>, Option<Decimal>) {
        let mut min_p: Option<Decimal> = None;
        let mut max_p: Option<Decimal> = None;
        for &(t, lo, hi) in ring.iter().rev() {
            if t < since_ms {
                break;
            }
            min_p = Some(min_p.map_or(lo, |m| m.min(lo)));
            max_p = Some(max_p.map_or(hi, |m| m.max(hi)));
        }
        (min_p, max_p)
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
mod tests;
