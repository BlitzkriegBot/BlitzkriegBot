//! Declarative single-source-of-truth routing policy matrix for Smart Routing v3.
//!
//! Replaces scattered per-strategy hardcoded overrides and stale ghost names
//! with one static, zero-allocation [`STRATEGY_ROUTE_PROFILES`] table spanning
//! all three orthogonal causal layers:
//! 1. Macro safety regime (`Normal`, `Elevated`, `Panic`, `Unsure`);
//! 2. Per-asset spot microstructure regime & normalized 3m volatility tier
//!    ([`AssetSpotRegime`], [`AssetVolTier`]);
//! 3. Per-token binary orderbook regime (`strategy_logic::market_regime::Regime`).

use super::SpotPanicLevel;
use super::asset_regime::{AssetSpotRegime, AssetVolTier};
use super::pattern::MarketPattern;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use strategy_logic::market_regime::Regime;

/// Maximum weight multiplier applied when high-volatility routing gate is active.
pub const HIGH_VOL_WEIGHT_CAP: Decimal = dec!(0.80);

/// Strategies permanently suppressed across every regime due to persistent
/// negative EV across live clean attribution and walk-forward L2 replay.
pub const EXCLUDED_NEGATIVE_EV_STRATEGIES: &[&str] = &[
    "obi_velocity_5m_passive_maker",
    "volatile_obi_reversion_5m_maker",
    "sol_xrp_conviction_drift",
];

/// Declarative 3-layer routing and execution-quality profile for one strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StrategyRouteProfile {
    pub strategy: &'static str,
    /// Execution archetype (`"taker"` or `"maker"`).
    pub role: &'static str,
    /// Whether this strategy remains eligible under macro [`SpotPanicLevel::Elevated`].
    pub allow_in_elevated: bool,
    /// Per-asset spot microstructure regimes in which this strategy may open.
    pub allowed_spot_regimes: &'static [AssetSpotRegime],
    /// Per-asset normalized 3-minute volatility tiers in which this strategy may open.
    pub allowed_vol_tiers: &'static [AssetVolTier],
    /// Per-token L2 orderbook mid-price regimes in which this strategy may open.
    pub allowed_token_regimes: &'static [Regime],
    /// Contrarian mean-reversion flag (exempt from trend-chasing OBI/whipsaw vetoes).
    pub is_contrarian: bool,
    /// Maximum opening BUY limit price permitted under Smart Routing.
    pub max_entry_px: Decimal,
    /// Early-round (`time_left_sec > 90s`) asymmetric tail price ceiling.
    pub early_tail_cap: Decimal,
    /// Maximum live bid-ask spread permitted for opening BUYs.
    pub max_spread: Decimal,
}

/// Canonical single source of truth for all 18 active repository strategies
/// spanning every tradeable Smart Routing v3 market state (including Volatile
/// orderbooks, cross-asset BTC-lead, late lock-in, and dedicated anchors).
pub const STRATEGY_ROUTE_PROFILES: &[StrategyRouteProfile] = &[
    StrategyRouteProfile {
        strategy: "early_impulse_5m_taker",
        role: "taker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.045),
    },
    StrategyRouteProfile {
        strategy: "mid_band_impulse_5m_taker",
        role: "taker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.045),
    },
    StrategyRouteProfile {
        strategy: "btc_vol_breakout_5m_taker",
        role: "taker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.045),
    },
    StrategyRouteProfile {
        strategy: "thin_book_spread_5m_maker",
        role: "maker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.08),
    },
    StrategyRouteProfile {
        strategy: "calm_drift_anchor_5m_maker",
        role: "maker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.04),
    },
    StrategyRouteProfile {
        strategy: "trend_pullback_5m_maker",
        role: "maker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.055),
    },
    StrategyRouteProfile {
        strategy: "sol_xrp_late_confirm_taker",
        role: "taker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::VolExpansion,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.045),
    },
    StrategyRouteProfile {
        strategy: "hype_bnb_late_anchor_5m_maker",
        role: "maker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.12),
    },
    StrategyRouteProfile {
        strategy: "elevated_vol_breakout_maker",
        role: "maker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.045),
    },
    StrategyRouteProfile {
        strategy: "elevated_mid_surge_5m_maker",
        role: "maker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.055),
    },
    StrategyRouteProfile {
        strategy: "mined_panic_flight_winner_g1_1",
        role: "maker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::CalmRange,
        ],
        allowed_vol_tiers: &[AssetVolTier::Active, AssetVolTier::HighVol],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp],
        is_contrarian: false,
        max_entry_px: dec!(0.90),
        early_tail_cap: dec!(0.88),
        max_spread: dec!(0.045),
    },
    StrategyRouteProfile {
        strategy: "volatile_shock_fade_5m_maker",
        role: "maker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::ChopWhipsaw,
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::TrendClean,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Volatile, Regime::Range, Regime::TrendUp],
        is_contrarian: true,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.08),
    },
    StrategyRouteProfile {
        strategy: "mid_reversion_5m_taker",
        role: "taker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::ChopWhipsaw,
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::VolExpansion,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: true,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.045),
    },
    StrategyRouteProfile {
        strategy: "chop_reclaim_5m_maker",
        role: "maker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::ChopWhipsaw,
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::VolExpansion,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: true,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.055),
    },
    StrategyRouteProfile {
        strategy: "eth_major_lag_5m_maker",
        role: "maker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.055),
    },
    StrategyRouteProfile {
        strategy: "late_lockin_5m_taker",
        role: "taker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.92),
        max_spread: dec!(0.045),
    },
    StrategyRouteProfile {
        strategy: "btc_lead_alt_catchup_5m_taker",
        role: "taker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.93),
        early_tail_cap: dec!(0.93),
        max_spread: dec!(0.045),
    },
    StrategyRouteProfile {
        strategy: "mid_bs_discount_5m_maker",
        role: "maker",
        allow_in_elevated: true,
        allowed_spot_regimes: &[
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::VolExpansion,
            AssetSpotRegime::ChopWhipsaw,
        ],
        allowed_vol_tiers: &[
            AssetVolTier::DeadCalm,
            AssetVolTier::Active,
            AssetVolTier::HighVol,
        ],
        allowed_token_regimes: &[Regime::Range, Regime::TrendUp, Regime::Volatile],
        is_contrarian: false,
        max_entry_px: dec!(0.65),
        early_tail_cap: dec!(0.65),
        max_spread: dec!(0.040),
    },
];

/// Lookup the declarative [`StrategyRouteProfile`] for `strategy`, if registered.
pub fn strategy_route_profile(strategy: &str) -> Option<&'static StrategyRouteProfile> {
    STRATEGY_ROUTE_PROFILES
        .iter()
        .find(|p| p.strategy == strategy)
}

/// True when `strategy` is permanently barred from Smart Routing.
pub fn is_permanently_excluded_strategy(strategy: &str) -> bool {
    strategy.starts_with("pair_passive") || EXCLUDED_NEGATIVE_EV_STRATEGIES.contains(&strategy)
}

/// Layer-1 macro eligibility check (`Normal` vs `Elevated` vs fail-closed `Panic`/`Unsure`).
pub fn strategy_allowed_in_macro(strategy: &str, level: SpotPanicLevel) -> bool {
    if is_permanently_excluded_strategy(strategy) {
        return false;
    }
    match level {
        SpotPanicLevel::Panic | SpotPanicLevel::Unsure => false,
        SpotPanicLevel::Normal => true,
        SpotPanicLevel::Elevated => strategy_route_profile(strategy)
            .map(|p| p.allow_in_elevated)
            .unwrap_or_else(|| strategy.starts_with("elevated_")),
    }
}

/// Layer-1 + Layer-2 eligibility check for `(strategy, macro_level, spot_regime, vol_tier)`.
pub fn strategy_allowed_for_asset_state(
    strategy: &str,
    level: SpotPanicLevel,
    spot_regime: AssetSpotRegime,
    vol_tier: AssetVolTier,
) -> bool {
    if !strategy_allowed_in_macro(strategy, level) {
        return false;
    }
    if vol_tier == AssetVolTier::Shock || spot_regime == AssetSpotRegime::LiquidityStress {
        return false;
    }
    if let Some(profile) = strategy_route_profile(strategy) {
        profile.allowed_spot_regimes.contains(&spot_regime)
            && profile.allowed_vol_tiers.contains(&vol_tier)
    } else if strategy.starts_with("elevated_") {
        matches!(
            spot_regime,
            AssetSpotRegime::CalmRange
                | AssetSpotRegime::TrendClean
                | AssetSpotRegime::VolExpansion
        ) && matches!(vol_tier, AssetVolTier::Active | AssetVolTier::HighVol)
    } else {
        // Fail-safe default for unlisted/custom/newly-mined directional strategies:
        // permit only clean calm/trend books under non-elevated macro and normal vol.
        matches!(
            spot_regime,
            AssetSpotRegime::CalmRange | AssetSpotRegime::TrendClean
        ) && matches!(vol_tier, AssetVolTier::DeadCalm | AssetVolTier::Active)
    }
}

/// Layer-3 per-token binary orderbook regime admission check.
/// `None` means no token regime machine has been initialized yet; `Some(Unknown)`
/// fails closed.
pub fn strategy_allowed_in_token_regime(strategy: &str, token_regime: Option<Regime>) -> bool {
    let Some(regime) = token_regime else {
        return true;
    };
    if regime == Regime::Unknown {
        return false;
    }
    if let Some(profile) = strategy_route_profile(strategy) {
        profile.allowed_token_regimes.contains(&regime)
    } else {
        matches!(regime, Regime::Range | Regime::TrendUp)
    }
}

/// Full 3-layer Smart Routing v3 admission verdict with structured refusal reason.
pub fn evaluate_v3_route_admission(
    strategy: &str,
    asset: &str,
    level: SpotPanicLevel,
    spot_regime: AssetSpotRegime,
    vol_tier: AssetVolTier,
    token_regime: Option<Regime>,
) -> Result<(), String> {
    if is_permanently_excluded_strategy(strategy) {
        return Err(format!(
            "smart_route_excluded_strategy: `{strategy}` permanently excluded from Smart Routing"
        ));
    }
    if !strategy_allowed_in_macro(strategy, level) {
        return Err(format!(
            "smart_route_macro_regime: `{strategy}` not eligible in macro `{}` regime",
            level.as_str()
        ));
    }
    if vol_tier == AssetVolTier::Shock || spot_regime == AssetSpotRegime::LiquidityStress {
        return Err(format!(
            "smart_route_asset_stress: {asset} in `{}` / `{}` (strategy `{strategy}` halted on {asset})",
            spot_regime.as_str(),
            vol_tier.as_str()
        ));
    }
    if let Some(profile) = strategy_route_profile(strategy) {
        if !profile.allowed_vol_tiers.contains(&vol_tier) {
            return Err(format!(
                "smart_route_asset_vol_tier: {asset} vol_tier `{}` incompatible with `{strategy}`",
                vol_tier.as_str()
            ));
        }
        if !profile.allowed_spot_regimes.contains(&spot_regime) {
            return Err(format!(
                "smart_route_asset_regime: {asset} spot_regime `{}` incompatible with `{strategy}`",
                spot_regime.as_str()
            ));
        }
    } else if strategy.starts_with("elevated_") {
        if !matches!(vol_tier, AssetVolTier::Active | AssetVolTier::HighVol) {
            return Err(format!(
                "smart_route_asset_vol_tier: {asset} vol_tier `{}` blocks elevated `{strategy}`",
                vol_tier.as_str()
            ));
        }
        if !matches!(
            spot_regime,
            AssetSpotRegime::CalmRange
                | AssetSpotRegime::TrendClean
                | AssetSpotRegime::VolExpansion
        ) {
            return Err(format!(
                "smart_route_asset_regime: {asset} spot_regime `{}` blocks elevated `{strategy}`",
                spot_regime.as_str()
            ));
        }
    } else {
        if !matches!(vol_tier, AssetVolTier::DeadCalm | AssetVolTier::Active) {
            return Err(format!(
                "smart_route_asset_vol_tier: {asset} vol_tier `{}` blocks unlisted `{strategy}`",
                vol_tier.as_str()
            ));
        }
        if !matches!(
            spot_regime,
            AssetSpotRegime::CalmRange | AssetSpotRegime::TrendClean
        ) {
            return Err(format!(
                "smart_route_asset_regime: {asset} spot_regime `{}` blocks unlisted `{strategy}`",
                spot_regime.as_str()
            ));
        }
    }
    if !strategy_allowed_in_token_regime(strategy, token_regime) {
        let tr = token_regime.map_or("unknown", |r| r.as_str());
        return Err(format!(
            "smart_route_token_regime: {asset} token book regime `{tr}` incompatible with `{strategy}`"
        ));
    }
    Ok(())
}

/// Static legacy global pattern policy row kept in sync with the 8 real active
/// repository strategies (zero deleted ghost names).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatternPolicySpec {
    pub pattern: MarketPattern,
    /// Canonical strategies explicitly allowed in this pattern. Empty means
    /// all active strategies except `blocked_strategies` are allowed.
    pub allowed_strategies: &'static [&'static str],
    /// Canonical strategies explicitly suppressed in this pattern.
    pub blocked_strategies: &'static [&'static str],
    /// Maximum position-size weight multiplier (`0.0..=1.0`).
    pub size_weight_scale: Decimal,
    /// Whether un-allowlisted `mined_*` strategies (in Probation) may open.
    pub allow_unlisted_mined: bool,
    /// When `true`, unmatched strategies must remain dormant/flat.
    pub dormant_when_unmatched: bool,
}

pub const PATTERN_POLICY: &[PatternPolicySpec] = &[
    PatternPolicySpec {
        pattern: MarketPattern::Balanced,
        allowed_strategies: &[],
        blocked_strategies: &["elevated_vol_breakout_maker", "elevated_mid_surge_5m_maker"],
        size_weight_scale: dec!(1.00),
        allow_unlisted_mined: true,
        dormant_when_unmatched: true,
    },
    PatternPolicySpec {
        pattern: MarketPattern::VolSqueeze,
        allowed_strategies: &[
            "early_impulse_5m_taker",
            "mid_band_impulse_5m_taker",
            "btc_vol_breakout_5m_taker",
            "thin_book_spread_5m_maker",
            "calm_drift_anchor_5m_maker",
            "trend_pullback_5m_maker",
            "hype_bnb_late_anchor_5m_maker",
            "mined_panic_flight_winner_g1_1",
            "eth_major_lag_5m_maker",
            "late_lockin_5m_taker",
            "mid_bs_discount_5m_maker",
        ],
        blocked_strategies: &[],
        size_weight_scale: dec!(0.85),
        allow_unlisted_mined: false,
        dormant_when_unmatched: true,
    },
    PatternPolicySpec {
        pattern: MarketPattern::Trending,
        allowed_strategies: &[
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
            "eth_major_lag_5m_maker",
            "late_lockin_5m_taker",
            "btc_lead_alt_catchup_5m_taker",
            "mid_bs_discount_5m_maker",
        ],
        blocked_strategies: &[],
        size_weight_scale: dec!(1.00),
        allow_unlisted_mined: false,
        dormant_when_unmatched: true,
    },
    PatternPolicySpec {
        pattern: MarketPattern::ChopWhipsaw,
        allowed_strategies: &[
            "mid_reversion_5m_taker",
            "chop_reclaim_5m_maker",
            "volatile_shock_fade_5m_maker",
        ],
        blocked_strategies: &[],
        size_weight_scale: dec!(0.75),
        allow_unlisted_mined: false,
        dormant_when_unmatched: true,
    },
    PatternPolicySpec {
        pattern: MarketPattern::Divergence,
        allowed_strategies: &[
            "elevated_vol_breakout_maker",
            "elevated_mid_surge_5m_maker",
            "mined_panic_flight_winner_g1_1",
            "volatile_shock_fade_5m_maker",
            "late_lockin_5m_taker",
            "btc_lead_alt_catchup_5m_taker",
        ],
        blocked_strategies: &[],
        size_weight_scale: dec!(0.80),
        allow_unlisted_mined: false,
        dormant_when_unmatched: true,
    },
    PatternPolicySpec {
        pattern: MarketPattern::ThinBookStress,
        allowed_strategies: &[],
        blocked_strategies: &[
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
            "mid_bs_discount_5m_maker",
        ],
        size_weight_scale: dec!(0.50),
        allow_unlisted_mined: false,
        dormant_when_unmatched: true,
    },
];

/// High-volatility compatible engines permitted under elevated volatility.
pub const HIGH_VOL_ALLOWED_STRATEGIES: &[&str] = &[
    "elevated_vol_breakout_maker",
    "elevated_mid_surge_5m_maker",
    "mined_panic_flight_winner_g1_1",
    "volatile_shock_fade_5m_maker",
    "late_lockin_5m_taker",
];

/// Lookup the static [`PatternPolicySpec`] for `pattern`.
pub fn pattern_policy_for(pattern: MarketPattern) -> &'static PatternPolicySpec {
    PATTERN_POLICY
        .iter()
        .find(|p| p.pattern == pattern)
        .unwrap_or(&PATTERN_POLICY[0])
}

/// Effective position-size weight multiplier for `(pattern, high_vol_gated)`.
pub fn pattern_size_weight(pattern: MarketPattern, high_vol_gated: bool) -> Decimal {
    let base = pattern_policy_for(pattern).size_weight_scale;
    if high_vol_gated {
        base.min(HIGH_VOL_WEIGHT_CAP)
    } else {
        base
    }
}

/// Low-correlation orthogonal alpha sizing weights for the active strategy pool.
pub fn orthogonal_strategy_weight(strategy: &str) -> Decimal {
    match strategy {
        "mid_band_impulse_5m_taker" => dec!(0.75),
        "mid_reversion_5m_taker" | "chop_reclaim_5m_maker" => dec!(0.60),
        "volatile_shock_fade_5m_maker" => dec!(0.65),
        "elevated_vol_breakout_maker"
        | "elevated_mid_surge_5m_maker"
        | "mined_panic_flight_winner_g1_1" => dec!(0.70),
        "thin_book_spread_5m_maker"
        | "calm_drift_anchor_5m_maker"
        | "trend_pullback_5m_maker"
        | "hype_bnb_late_anchor_5m_maker"
        | "eth_major_lag_5m_maker"
        | "mid_bs_discount_5m_maker" => dec!(0.75),
        "btc_lead_alt_catchup_5m_taker" => dec!(0.80),
        "late_lockin_5m_taker" => dec!(0.85),
        "sol_xrp_conviction_drift" => dec!(0.50),
        _ => Decimal::ONE,
    }
}

/// Target daily trade throughput for the multi-asset orthogonal sleeve.
pub const TARGET_DAILY_TRADES: u32 = 500;

/// Deterministic per-asset staggered quote-refresh offset (ms) across the
/// 7 crypto markets to avoid synchronized burst contention.
pub fn asset_window_stagger_offset_ms(asset: &str) -> i64 {
    match asset.trim().to_ascii_uppercase().as_str() {
        "BTC" => 0,
        "DOGE" => 125,
        "ETH" => 250,
        "BNB" => 375,
        "SOL" => 500,
        "HYPE" => 625,
        "XRP" => 750,
        _ => 0,
    }
}

/// Declarative global-pattern admission check (aligned with Smart Routing v3).
pub fn strategy_allowed_in_pattern(
    strategy: &str,
    pattern: MarketPattern,
    high_vol_gated: bool,
) -> bool {
    if is_permanently_excluded_strategy(strategy) {
        return false;
    }
    if high_vol_gated && !HIGH_VOL_ALLOWED_STRATEGIES.contains(&strategy) {
        return false;
    }
    let spec = pattern_policy_for(pattern);
    if spec.blocked_strategies.contains(&strategy) {
        return false;
    }
    if !spec.allowed_strategies.is_empty() {
        return spec.allowed_strategies.contains(&strategy);
    }
    if strategy.starts_with("mined_") && !spec.allow_unlisted_mined {
        return false;
    }
    if pattern == MarketPattern::ThinBookStress {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spot_panic::SpotPanicGuard;

    #[test]
    fn route_profiles_match_canonical_active_strategies_with_zero_ghosts() {
        let canonical = SpotPanicGuard::CANONICAL_MANAGED_STRATEGIES;
        assert_eq!(STRATEGY_ROUTE_PROFILES.len(), canonical.len());
        for &strat in canonical {
            assert!(
                strategy_route_profile(strat).is_some(),
                "canonical strategy `{strat}` missing from STRATEGY_ROUTE_PROFILES"
            );
            assert!(!is_permanently_excluded_strategy(strat));
        }
        assert!(is_permanently_excluded_strategy("sol_xrp_conviction_drift"));
        assert!(is_permanently_excluded_strategy("pair_passive_5m_maker"));
    }

    #[test]
    fn normal_and_elevated_macro_pools_genuinely_differentiate() {
        // Elevated keeps only high-vol specialists and blocks fragile directional / mid-band entries.
        for s in [
            "elevated_vol_breakout_maker",
            "elevated_mid_surge_5m_maker",
            "mined_panic_flight_winner_g1_1",
            "volatile_shock_fade_5m_maker",
        ] {
            assert!(strategy_allowed_in_macro(s, SpotPanicLevel::Normal));
            assert!(strategy_allowed_in_macro(s, SpotPanicLevel::Elevated));
            assert!(!strategy_allowed_in_macro(s, SpotPanicLevel::Panic));
            assert!(!strategy_allowed_in_macro(s, SpotPanicLevel::Unsure));
        }
        for s in [
            "btc_vol_breakout_5m_taker",
            "early_impulse_5m_taker",
            "mid_band_impulse_5m_taker",
            "thin_book_spread_5m_maker",
            "calm_drift_anchor_5m_maker",
            "trend_pullback_5m_maker",
            "sol_xrp_late_confirm_taker",
            "hype_bnb_late_anchor_5m_maker",
            "mid_reversion_5m_taker",
            "chop_reclaim_5m_maker",
        ] {
            assert!(strategy_allowed_in_macro(s, SpotPanicLevel::Normal));
            assert!(
                strategy_allowed_in_macro(s, SpotPanicLevel::Elevated),
                "`{s}` must remain admitted under non-toxic macro Elevated"
            );
            assert!(!strategy_allowed_in_macro(s, SpotPanicLevel::Panic));
            assert!(!strategy_allowed_in_macro(s, SpotPanicLevel::Unsure));
        }
    }

    #[test]
    fn v3_three_layer_admission_blocks_volatile_books_and_chop_breakouts() {
        // 1. btc_vol_breakout: admits Range/TrendUp/Volatile across non-toxic spot
        //    regimes & vol tiers; hard-rejects TrendDown, LiquidityStress, and Shock.
        assert!(
            evaluate_v3_route_admission(
                "btc_vol_breakout_5m_taker",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::TrendClean,
                AssetVolTier::Active,
                Some(Regime::Range),
            )
            .is_ok()
        );
        assert!(
            evaluate_v3_route_admission(
                "btc_vol_breakout_5m_taker",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::TrendClean,
                AssetVolTier::Active,
                Some(Regime::Volatile),
            )
            .is_ok()
        );
        assert!(
            evaluate_v3_route_admission(
                "btc_vol_breakout_5m_taker",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::TrendClean,
                AssetVolTier::Active,
                Some(Regime::TrendDown),
            )
            .unwrap_err()
            .contains("smart_route_token_regime")
        );
        assert!(
            evaluate_v3_route_admission(
                "btc_vol_breakout_5m_taker",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::LiquidityStress,
                AssetVolTier::Active,
                Some(Regime::Range),
            )
            .unwrap_err()
            .contains("smart_route_asset_stress")
        );
        assert!(
            evaluate_v3_route_admission(
                "btc_vol_breakout_5m_taker",
                "DOGE",
                SpotPanicLevel::Normal,
                AssetSpotRegime::VolExpansion,
                AssetVolTier::Shock,
                Some(Regime::Range),
            )
            .unwrap_err()
            .contains("smart_route_asset_stress")
        );

        // 2. mined_panic_flight_winner_g1_1 is unlocked during HighVol VolExpansion
        //    on clean Range/TrendUp books, while blocked in Volatile books & ChopWhipsaw.
        assert!(
            evaluate_v3_route_admission(
                "mined_panic_flight_winner_g1_1",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::VolExpansion,
                AssetVolTier::HighVol,
                Some(Regime::TrendUp),
            )
            .is_ok()
        );
        assert!(
            evaluate_v3_route_admission(
                "mined_panic_flight_winner_g1_1",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::VolExpansion,
                AssetVolTier::HighVol,
                Some(Regime::Volatile),
            )
            .is_err()
        );

        // 3. mid_reversion_5m_taker allows non-toxic regimes while staying hard-banned
        //    from falling-knife TrendDown tokens, LiquidityStress, Shock, and Panic.
        assert!(
            evaluate_v3_route_admission(
                "mid_reversion_5m_taker",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::ChopWhipsaw,
                AssetVolTier::Active,
                Some(Regime::Range),
            )
            .is_ok()
        );
        assert!(
            evaluate_v3_route_admission(
                "mid_reversion_5m_taker",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::ChopWhipsaw,
                AssetVolTier::Active,
                Some(Regime::TrendDown),
            )
            .is_err()
        );
        assert!(
            evaluate_v3_route_admission(
                "mid_reversion_5m_taker",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::LiquidityStress,
                AssetVolTier::Active,
                Some(Regime::Range),
            )
            .is_err()
        );
        assert!(
            evaluate_v3_route_admission(
                "mid_reversion_5m_taker",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::CalmRange,
                AssetVolTier::Shock,
                Some(Regime::Range),
            )
            .is_err()
        );

        // 4. thin_book_spread_5m_maker runs across non-toxic spot regimes and NEVER
        //    opens in LiquidityStress, Shock, or Panic.
        for ok_spot in [
            AssetSpotRegime::CalmRange,
            AssetSpotRegime::TrendClean,
            AssetSpotRegime::ChopWhipsaw,
            AssetSpotRegime::VolExpansion,
        ] {
            assert!(
                evaluate_v3_route_admission(
                    "thin_book_spread_5m_maker",
                    "BNB",
                    SpotPanicLevel::Normal,
                    ok_spot,
                    AssetVolTier::Active,
                    Some(Regime::Range),
                )
                .is_ok(),
                "thin_book_spread_5m_maker should open in {ok_spot:?}"
            );
        }
        assert!(
            evaluate_v3_route_admission(
                "thin_book_spread_5m_maker",
                "BNB",
                SpotPanicLevel::Normal,
                AssetSpotRegime::LiquidityStress,
                AssetVolTier::Active,
                Some(Regime::Range),
            )
            .is_err(),
            "thin_book_spread_5m_maker must not open in LiquidityStress"
        );

        // 5. volatile_shock_fade_5m_maker owns Volatile orderbooks across non-toxic
        //    spot regimes (Normal & Elevated), while staying barred from
        //    LiquidityStress, Shock, and Panic.
        assert!(
            evaluate_v3_route_admission(
                "volatile_shock_fade_5m_maker",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::VolExpansion,
                AssetVolTier::HighVol,
                Some(Regime::Volatile),
            )
            .is_ok()
        );
        assert!(
            evaluate_v3_route_admission(
                "volatile_shock_fade_5m_maker",
                "ETH",
                SpotPanicLevel::Elevated,
                AssetSpotRegime::ChopWhipsaw,
                AssetVolTier::Active,
                Some(Regime::Volatile),
            )
            .is_ok()
        );
        assert!(
            evaluate_v3_route_admission(
                "volatile_shock_fade_5m_maker",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::LiquidityStress,
                AssetVolTier::Active,
                Some(Regime::Volatile),
            )
            .is_err()
        );
        assert!(
            evaluate_v3_route_admission(
                "volatile_shock_fade_5m_maker",
                "BTC",
                SpotPanicLevel::Normal,
                AssetSpotRegime::VolExpansion,
                AssetVolTier::Shock,
                Some(Regime::Volatile),
            )
            .is_err()
        );

        // 6. hype_bnb_late_anchor_5m_maker opens on non-toxic HYPE & BNB books
        //    (including Elevated/ChopWhipsaw) and is hard-blocked in Panic, Unsure,
        //    LiquidityStress, and Shock.
        assert!(
            evaluate_v3_route_admission(
                "hype_bnb_late_anchor_5m_maker",
                "HYPE",
                SpotPanicLevel::Normal,
                AssetSpotRegime::CalmRange,
                AssetVolTier::Active,
                Some(Regime::Range),
            )
            .is_ok()
        );
        assert!(
            evaluate_v3_route_admission(
                "hype_bnb_late_anchor_5m_maker",
                "BNB",
                SpotPanicLevel::Normal,
                AssetSpotRegime::TrendClean,
                AssetVolTier::DeadCalm,
                Some(Regime::TrendUp),
            )
            .is_ok()
        );
        assert!(
            evaluate_v3_route_admission(
                "hype_bnb_late_anchor_5m_maker",
                "HYPE",
                SpotPanicLevel::Elevated,
                AssetSpotRegime::CalmRange,
                AssetVolTier::Active,
                Some(Regime::Range),
            )
            .is_ok()
        );
        assert!(
            evaluate_v3_route_admission(
                "hype_bnb_late_anchor_5m_maker",
                "BNB",
                SpotPanicLevel::Normal,
                AssetSpotRegime::ChopWhipsaw,
                AssetVolTier::Active,
                Some(Regime::Range),
            )
            .is_ok()
        );
        assert!(
            evaluate_v3_route_admission(
                "hype_bnb_late_anchor_5m_maker",
                "HYPE",
                SpotPanicLevel::Panic,
                AssetSpotRegime::CalmRange,
                AssetVolTier::Active,
                Some(Regime::Range),
            )
            .is_err()
        );
        assert!(
            evaluate_v3_route_admission(
                "hype_bnb_late_anchor_5m_maker",
                "BNB",
                SpotPanicLevel::Normal,
                AssetSpotRegime::LiquidityStress,
                AssetVolTier::Active,
                Some(Regime::Range),
            )
            .is_err()
        );
    }

    #[test]
    fn defensive_patterns_and_stagger_offsets_stay_consistent() {
        assert!(!pattern_policy_for(MarketPattern::ThinBookStress).allow_unlisted_mined);
        assert!(!pattern_policy_for(MarketPattern::ChopWhipsaw).allow_unlisted_mined);
        assert!(!strategy_allowed_in_pattern(
            "thin_book_spread_5m_maker",
            MarketPattern::ThinBookStress,
            false
        ));
        assert!(!strategy_allowed_in_pattern(
            "btc_vol_breakout_5m_taker",
            MarketPattern::ChopWhipsaw,
            false
        ));
        assert!(strategy_allowed_in_pattern(
            "mid_reversion_5m_taker",
            MarketPattern::ChopWhipsaw,
            false
        ));
        assert_eq!(
            pattern_size_weight(MarketPattern::Trending, true),
            HIGH_VOL_WEIGHT_CAP
        );
        assert_eq!(TARGET_DAILY_TRADES, 500);
        let offsets =
            ["BTC", "ETH", "sol", "XRP", "DOGE", "bnb", "HYPE"].map(asset_window_stagger_offset_ms);
        assert_eq!(offsets, [0, 250, 500, 750, 125, 375, 625]);
    }
}
