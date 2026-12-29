//! Declarative state-to-strategy policy matrix for Smart Routing.
//!
//! Static, zero-allocation single source of truth describing:
//! - Which canonical orthogonal Makers are permitted in each [`MarketPattern`];
//! - The maximum state-level position-size weight multiplier;
//! - Whether newly auto-admitted `mined_*` strategies may participate (blocked
//!   in defensive patterns unless explicitly allowlisted);
//! - Permanent exclusion of negative-EV delayed-hedge `pair_passive*` strategies.

use super::pattern::MarketPattern;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

/// Maximum weight multiplier applied when `vol_180s_bps >= HIGH_VOL_ROUTING_GATE_BPS`.
pub const HIGH_VOL_WEIGHT_CAP: Decimal = dec!(0.60);

/// Strategies permanently suppressed across every pattern due to persistent
/// negative EV across live clean attribution and 30-day blind walk-forward.
pub const EXCLUDED_NEGATIVE_EV_STRATEGIES: &[&str] = &[
    "obi_velocity_5m_passive_maker",
    "volatile_obi_reversion_5m_maker",
    "sol_xrp_conviction_drift",
];

/// Static policy row for one [`MarketPattern`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatternPolicySpec {
    pub pattern: MarketPattern,
    /// Canonical strategies explicitly allowed in this pattern. Empty means
    /// all canonical strategies except `blocked_strategies` are allowed.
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
        blocked_strategies: &[
            "vol_squeeze_5m_maker",
            "elevated_range_expand_maker",
            "obi_velocity_5m_passive_maker",
            "volatile_obi_reversion_5m_maker",
            "spot_pm_lead_lag",
        ],
        size_weight_scale: dec!(1.00),
        allow_unlisted_mined: true,
        dormant_when_unmatched: true,
    },
    PatternPolicySpec {
        pattern: MarketPattern::VolSqueeze,
        allowed_strategies: &[
            "vol_squeeze_5m_maker",
            "elevated_vol_breakout_maker",
            "obi_velocity_5m_maker",
            "ask_exhaustion_5m_maker",
            "mined_panic_flight_winner_g1_1",
            "sol_xrp_late_confirm_taker",
            "btc_vol_breakout_5m_taker",
            "early_impulse_5m_taker",
            "mid_band_impulse_5m_taker",
            "thin_book_spread_5m_maker",
        ],
        blocked_strategies: &[],
        size_weight_scale: dec!(0.85),
        allow_unlisted_mined: false,
        dormant_when_unmatched: true,
    },
    PatternPolicySpec {
        pattern: MarketPattern::Trending,
        allowed_strategies: &[
            "elevated_vol_breakout_maker",
            "elevated_range_expand_maker",
            "obi_velocity_5m_maker",
            "obi_pressure_5m_maker",
            "obi_pressure_5m_passive_maker",
            "mined_panic_flight_winner_g1_1",
            "sol_xrp_late_confirm_taker",
            "btc_vol_breakout_5m_taker",
            "early_impulse_5m_taker",
            "mid_band_impulse_5m_taker",
            "thin_book_spread_5m_maker",
            "spot_pm_lead_lag",
            "late_spot_drift",
        ],
        blocked_strategies: &[],
        size_weight_scale: dec!(1.00),
        allow_unlisted_mined: false,
        dormant_when_unmatched: true,
    },
    PatternPolicySpec {
        pattern: MarketPattern::ChopWhipsaw,
        allowed_strategies: &[
            "obi_pressure_5m_maker",
            "obi_pressure_5m_passive_maker",
            "ask_exhaustion_5m_maker",
            "mid_reversion_5m_taker",
            "thin_book_spread_5m_maker",
        ],
        blocked_strategies: &[],
        size_weight_scale: dec!(0.50),
        allow_unlisted_mined: false,
        dormant_when_unmatched: true,
    },
    PatternPolicySpec {
        pattern: MarketPattern::Divergence,
        allowed_strategies: &[
            "obi_pressure_5m_maker",
            "obi_pressure_5m_passive_maker",
            "obi_velocity_5m_maker",
            "ask_exhaustion_5m_maker",
            "elevated_vol_breakout_maker",
            "mined_panic_flight_winner_g1_1",
            "sol_xrp_late_confirm_taker",
            "mid_band_impulse_5m_taker",
            "thin_book_spread_5m_maker",
            "spot_pm_lead_lag",
        ],
        blocked_strategies: &[],
        size_weight_scale: dec!(0.65),
        allow_unlisted_mined: false,
        dormant_when_unmatched: true,
    },
    PatternPolicySpec {
        pattern: MarketPattern::ThinBookStress,
        allowed_strategies: &[
            "obi_pressure_5m_maker",
            "obi_pressure_5m_passive_maker",
            "thin_book_spread_5m_maker",
        ],
        blocked_strategies: &[],
        size_weight_scale: dec!(0.50),
        allow_unlisted_mined: false,
        dormant_when_unmatched: true,
    },
];

/// Volatile-native OBI and verified drift/breakout engines permitted when
/// `high_vol_gated` is active (risk-scaled by `HIGH_VOL_WEIGHT_CAP`).
/// Excludes high-entry-price binary breakouts (`btc_vol_breakout_5m_taker`,
/// `mined_panic_flight_winner_g1_1`) whose asymmetric payoff bleeds under
/// elevated 5m whipsaw volatility.
pub const HIGH_VOL_ALLOWED_STRATEGIES: &[&str] = &[
    "obi_pressure_5m_maker",
    "obi_pressure_5m_passive_maker",
    "obi_velocity_5m_maker",
    "elevated_vol_breakout_maker",
    "sol_xrp_late_confirm_taker",
    "thin_book_spread_5m_maker",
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

/// Low-correlation orthogonal alpha sizing weights derived from the 30-day
/// blind walk-forward and 1,000ms multi-day L2 replay correlation & drawdown matrix:
/// - `mid_band_impulse_5m_taker`: `0.65x` (mid-band impulse Taker in non-high-vol regimes)
/// - `early_impulse_5m_taker`: `1.00x` (primary positive-EV early-window Taker)
/// - `mid_reversion_5m_taker`: `0.35x` (strict zero-chase +0c Taker in ChopWhipsaw/Balanced)
/// - `elevated_vol_breakout_maker` / `mined_panic_flight_winner_g1_1`: `0.50x`
///   (down-weighted for high-price passive Maker adverse selection under 500ms-1s RTT)
/// - `thin_book_spread_5m_maker`: `0.60x`
/// - `late_spot_drift`: `0.65x`, `spot_pm_lead_lag`: `0.60x`
pub fn orthogonal_strategy_weight(strategy: &str) -> Decimal {
    match strategy {
        "spot_pm_lead_lag" => dec!(0.60),
        "late_spot_drift" => dec!(0.65),
        "sol_xrp_conviction_drift" => dec!(0.50),
        "mid_band_impulse_5m_taker" => dec!(0.65),
        "mid_reversion_5m_taker" => dec!(0.35),
        "elevated_vol_breakout_maker" | "mined_panic_flight_winner_g1_1" => dec!(0.50),
        "thin_book_spread_5m_maker" => dec!(0.60),
        _ => Decimal::ONE,
    }
}

/// Target daily trade throughput for the 4-asset orthogonal Maker sleeve.
pub const TARGET_DAILY_TRADES: u32 = 500;

/// Deterministic per-asset staggered quote-refresh offset (ms) across the
/// 4 primary crypto windows (`BTC`/`ETH`/`SOL`/`XRP`) to avoid synchronized
/// burst contention and correlated adverse selection.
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

/// Declarative admission check for a strategy under `(pattern, high_vol_gated)`.
/// Permanently rejects negative-EV `pair_passive*` strategies.
pub fn strategy_allowed_in_pattern(
    strategy: &str,
    pattern: MarketPattern,
    high_vol_gated: bool,
) -> bool {
    if strategy.starts_with("pair_passive") || EXCLUDED_NEGATIVE_EV_STRATEGIES.contains(&strategy) {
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
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spot_panic::SpotPanicGuard;

    #[test]
    fn policy_matrix_covers_all_canonical_strategies_and_bans_pair_passive() {
        let all_patterns = [
            MarketPattern::Balanced,
            MarketPattern::VolSqueeze,
            MarketPattern::Trending,
            MarketPattern::ChopWhipsaw,
            MarketPattern::Divergence,
            MarketPattern::ThinBookStress,
        ];
        assert_eq!(PATTERN_POLICY.len(), all_patterns.len());
        for &pat in &all_patterns {
            let spec = pattern_policy_for(pat);
            assert!(spec.size_weight_scale > Decimal::ZERO);
            assert!(spec.size_weight_scale <= Decimal::ONE);
            assert!(spec.dormant_when_unmatched);
            assert!(!strategy_allowed_in_pattern(
                "pair_passive_5m_maker",
                pat,
                false
            ));
            assert!(!strategy_allowed_in_pattern(
                "pair_passive_5m_maker",
                pat,
                true
            ));
        }

        // Every non-excluded canonical strategy must be allowed in at least one pattern.
        for &strat in SpotPanicGuard::CANONICAL_MANAGED_STRATEGIES {
            if EXCLUDED_NEGATIVE_EV_STRATEGIES.contains(&strat) {
                assert!(
                    all_patterns
                        .iter()
                        .all(|&pat| !strategy_allowed_in_pattern(strat, pat, false)),
                    "excluded negative-EV strategy `{strat}` must stay blocked in all patterns"
                );
                continue;
            }
            assert!(
                all_patterns
                    .iter()
                    .any(|&pat| strategy_allowed_in_pattern(strat, pat, false)),
                "canonical strategy `{strat}` has no enabled pattern in PATTERN_POLICY"
            );
        }
        // elevated_range_expand_maker is suppressed in Balanced but active in Trending.
        assert!(!strategy_allowed_in_pattern(
            "elevated_range_expand_maker",
            MarketPattern::Balanced,
            false
        ));
        assert!(strategy_allowed_in_pattern(
            "elevated_range_expand_maker",
            MarketPattern::Trending,
            false
        ));
    }

    #[test]
    fn defensive_patterns_block_unlisted_mined_and_high_vol_caps_weight() {
        assert!(!pattern_policy_for(MarketPattern::ThinBookStress).allow_unlisted_mined);
        assert!(!pattern_policy_for(MarketPattern::ChopWhipsaw).allow_unlisted_mined);
        assert!(!strategy_allowed_in_pattern(
            "mined_unverified_probe",
            MarketPattern::ThinBookStress,
            false
        ));
        assert!(!strategy_allowed_in_pattern(
            "mined_unverified_probe",
            MarketPattern::ChopWhipsaw,
            false
        ));
        assert!(strategy_allowed_in_pattern(
            "mined_unverified_probe",
            MarketPattern::Balanced,
            false
        ));
        assert_eq!(
            pattern_size_weight(MarketPattern::Trending, true),
            HIGH_VOL_WEIGHT_CAP
        );
        assert_eq!(
            pattern_size_weight(MarketPattern::ThinBookStress, true),
            dec!(0.50)
        );
        assert!(!strategy_allowed_in_pattern(
            "vol_squeeze_5m_maker",
            MarketPattern::VolSqueeze,
            true
        ));
    }

    #[test]
    fn orthogonal_alpha_trio_matches_pattern_and_high_vol_policy() {
        for s in ["spot_pm_lead_lag", "late_spot_drift"] {
            assert!(strategy_allowed_in_pattern(
                s,
                MarketPattern::Trending,
                false
            ));
            assert!(!strategy_allowed_in_pattern(
                s,
                MarketPattern::ChopWhipsaw,
                false
            ));
            assert!(!strategy_allowed_in_pattern(
                s,
                MarketPattern::ThinBookStress,
                false
            ));
            assert!(!strategy_allowed_in_pattern(
                s,
                MarketPattern::Trending,
                true
            ));
        }
        // spot_pm_lead_lag is restricted strictly to Trending/Divergence due to
        // 30d routed concentration (5/6 blocks negative under Taker drag).
        assert!(!strategy_allowed_in_pattern(
            "spot_pm_lead_lag",
            MarketPattern::Balanced,
            false
        ));
        assert!(!strategy_allowed_in_pattern(
            "spot_pm_lead_lag",
            MarketPattern::VolSqueeze,
            false
        ));
        assert!(strategy_allowed_in_pattern(
            "late_spot_drift",
            MarketPattern::Balanced,
            false
        ));
        assert!(strategy_allowed_in_pattern(
            "spot_pm_lead_lag",
            MarketPattern::Divergence,
            false
        ));
        assert!(!strategy_allowed_in_pattern(
            "late_spot_drift",
            MarketPattern::Divergence,
            false
        ));
    }

    #[test]
    fn orthogonal_strategy_weights_reflect_30d_drawdown_and_correlation() {
        assert_eq!(orthogonal_strategy_weight("spot_pm_lead_lag"), dec!(0.60));
        assert_eq!(orthogonal_strategy_weight("late_spot_drift"), dec!(0.65));
        assert_eq!(
            orthogonal_strategy_weight("mid_reversion_5m_taker"),
            dec!(0.35)
        );
        assert_eq!(
            orthogonal_strategy_weight("mid_band_impulse_5m_taker"),
            dec!(0.65)
        );
        assert_eq!(
            orthogonal_strategy_weight("early_impulse_5m_taker"),
            Decimal::ONE
        );
        assert_eq!(
            orthogonal_strategy_weight("elevated_vol_breakout_maker"),
            dec!(0.50)
        );
        assert_eq!(
            orthogonal_strategy_weight("mined_panic_flight_winner_g1_1"),
            dec!(0.50)
        );
        assert_eq!(
            orthogonal_strategy_weight("thin_book_spread_5m_maker"),
            dec!(0.60)
        );
        assert_eq!(
            orthogonal_strategy_weight("obi_pressure_5m_maker"),
            Decimal::ONE
        );
        assert!(
            orthogonal_strategy_weight("spot_pm_lead_lag")
                < orthogonal_strategy_weight("late_spot_drift")
        );
    }

    #[test]
    fn asset_window_stagger_offsets_are_unique_for_seven_pairs() {
        assert_eq!(TARGET_DAILY_TRADES, 500);
        let offsets =
            ["BTC", "ETH", "sol", "XRP", "DOGE", "bnb", "HYPE"].map(asset_window_stagger_offset_ms);
        assert_eq!(offsets, [0, 250, 500, 750, 125, 375, 625]);
        assert_eq!(asset_window_stagger_offset_ms("UNKNOWN"), 0);
    }

    #[test]
    fn core_four_verified_strategies_route_and_admit_under_smart_routing() {
        let guard = SpotPanicGuard::default();
        let core_four = [
            "elevated_vol_breakout_maker",
            "mined_panic_flight_winner_g1_1",
            "sol_xrp_late_confirm_taker",
            "btc_vol_breakout_5m_taker",
        ];
        for s in core_four {
            assert!(SpotPanicGuard::is_canonical_managed_strategy(s));
            assert!(strategy_allowed_in_pattern(
                s,
                MarketPattern::Balanced,
                false
            ));
            assert!(strategy_allowed_in_pattern(
                s,
                MarketPattern::Trending,
                false
            ));
            assert!(strategy_allowed_in_pattern(
                s,
                MarketPattern::VolSqueeze,
                false
            ));
            let high_vol_expected = matches!(
                s,
                "elevated_vol_breakout_maker" | "sol_xrp_late_confirm_taker"
            );
            assert_eq!(
                strategy_allowed_in_pattern(s, MarketPattern::Trending, true),
                high_vol_expected,
                "unexpected high_vol_gated admission for `{s}`"
            );
            assert!(
                guard
                    .blocks_smart_route_entry_price(dec!(0.86), s)
                    .is_none(),
                "verified strategy `{s}` must not be blocked at 0.86 by 0.65 cap"
            );
        }
        assert!(!strategy_allowed_in_pattern(
            "btc_vol_breakout_5m_taker",
            MarketPattern::ChopWhipsaw,
            false
        ));

        let early = "early_impulse_5m_taker";
        assert!(SpotPanicGuard::is_canonical_managed_strategy(early));
        assert!(strategy_allowed_in_pattern(
            early,
            MarketPattern::Balanced,
            false
        ));
        assert!(strategy_allowed_in_pattern(
            early,
            MarketPattern::Trending,
            false
        ));
        assert!(strategy_allowed_in_pattern(
            early,
            MarketPattern::VolSqueeze,
            false
        ));
        assert!(!strategy_allowed_in_pattern(
            early,
            MarketPattern::Trending,
            true
        ));
        assert!(
            guard
                .blocks_smart_route_entry_price(dec!(0.76), early)
                .is_none(),
            "early_impulse_5m_taker must not be blocked at 0.76 by 0.65 cap"
        );

        let mid_imp = "mid_band_impulse_5m_taker";
        assert!(SpotPanicGuard::is_canonical_managed_strategy(mid_imp));
        for pat in [
            MarketPattern::Balanced,
            MarketPattern::VolSqueeze,
            MarketPattern::Trending,
            MarketPattern::Divergence,
        ] {
            assert!(
                strategy_allowed_in_pattern(mid_imp, pat, false),
                "mid_band_impulse_5m_taker must be allowed in {pat:?}"
            );
        }
        assert!(!strategy_allowed_in_pattern(
            mid_imp,
            MarketPattern::Trending,
            true
        ));
        assert!(!strategy_allowed_in_pattern(
            mid_imp,
            MarketPattern::ChopWhipsaw,
            false
        ));
        assert!(
            guard
                .blocks_smart_route_entry_price(dec!(0.76), mid_imp)
                .is_none(),
            "mid_band_impulse_5m_taker must not be blocked at 0.76 by 0.65 cap"
        );

        let thin = "thin_book_spread_5m_maker";
        assert!(SpotPanicGuard::is_canonical_managed_strategy(thin));
        for pat in [
            MarketPattern::Balanced,
            MarketPattern::VolSqueeze,
            MarketPattern::Trending,
            MarketPattern::ChopWhipsaw,
            MarketPattern::Divergence,
            MarketPattern::ThinBookStress,
        ] {
            assert!(
                strategy_allowed_in_pattern(thin, pat, false),
                "thin_book_spread_5m_maker must be allowed in {pat:?}"
            );
        }
        assert!(
            guard
                .blocks_smart_route_entry_price(dec!(0.88), thin)
                .is_none(),
            "thin_book_spread_5m_maker must not be blocked at 0.88 by 0.65 cap"
        );
        // Wide spread (5c) is allowed for post-only thin_book_spread_5m_maker (<= 7c),
        // while standard tight-book directional makers remain blocked past 2c/4c.
        assert!(
            guard
                .blocks_smart_route_ev_quality(
                    "BNB",
                    thin,
                    true,
                    dec!(0.80),
                    Some(dec!(0.79)),
                    Some(dec!(0.84)),
                    80,
                    10_000,
                )
                .is_none(),
            "thin_book_spread_5m_maker must pass 5c spread in ev quality gate"
        );
        assert!(
            guard
                .blocks_smart_route_ev_quality(
                    "BNB",
                    "elevated_vol_breakout_maker",
                    true,
                    dec!(0.80),
                    Some(dec!(0.79)),
                    Some(dec!(0.84)),
                    80,
                    10_000,
                )
                .is_some(),
            "tight-book directional makers must still be blocked past 2c spread"
        );
        assert!(
            guard
                .blocks_smart_route_l2_quality(
                    thin,
                    false,
                    Some(dec!(0.84)),
                    Some(dec!(0.89)),
                    Some(dec!(50)),
                    None,
                    Some(dec!(0.10)),
                )
                .is_none(),
            "post-only thin_book_spread_5m_maker must pass 5c spread in L2 gate when bid depth & OBI are healthy"
        );
        assert!(
            guard
                .blocks_smart_route_l2_quality(
                    thin,
                    false,
                    Some(dec!(0.80)),
                    Some(dec!(0.90)),
                    Some(dec!(50)),
                    None,
                    Some(dec!(0.10)),
                )
                .is_some(),
            "thin_book_spread_5m_maker must still be blocked on vacuum 10c spreads (> 7c)"
        );
    }
}
