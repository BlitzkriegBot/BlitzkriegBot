//! Smart-route Calibrated V3 baseline & negative-EV exclusion stability tests.
//!
//! Locks the verified homepage contract invariants:
//! 1. Canonical Smart-Route pool consists of exactly 11 orthogonal Makers and
//!    contains ZERO negative-EV delayed-hedge `pair_passive*` strategies.
//! 2. Macro `Panic` and `Unsure` regimes fail closed with an empty routing pool.
//! 3. Micro-volatility boundaries (`18 bps` / `28 bps`), L2 OBI/depth/spread
//!    gates, and early high-price asymmetric tail cap stay pinned against drift.
//! 4. Parameter perturbation / walk-forward stability check: slight shifts in
//!    micro-vol and OBI around calibrated thresholds preserve monotonic gating.

use blitzkrieg_core::spot_panic::{
    L2_OBI_TOP_LEVELS, MICRO_VOL_ELEVATED_BPS, MICRO_VOL_PANIC_BPS, MicroVolTier,
    SMART_ROUTE_DIRECTIONAL_MAX_IMPACT, SMART_ROUTE_DIRECTIONAL_MAX_SPREAD,
    SMART_ROUTE_EARLY_HIGH_PRICE_CAP, SMART_ROUTE_HARD_ADVERSE_OBI_FLOOR,
    SMART_ROUTE_LATE_LOCKIN_SEC, SMART_ROUTE_MIN_L2_BID_DEPTH_USD, SpotPanicConfig, SpotPanicGuard,
    SpotPanicLevel,
};
use rust_decimal_macros::dec;

#[test]
fn canonical_pool_has_fourteen_orthogonal_makers_and_excludes_pair_passive() {
    let pool = SpotPanicGuard::CANONICAL_MANAGED_STRATEGIES;
    assert_eq!(
        pool.len(),
        14,
        "canonical smart-route pool must contain exactly 14 verified orthogonal makers"
    );
    for expected in ["spot_pm_lead_lag", "btc_alt_cross_lead", "late_spot_drift"] {
        assert!(
            pool.contains(&expected),
            "orthogonal alpha `{expected}` must be registered in canonical smart-route pool"
        );
    }
    for &name in pool {
        assert!(
            !name.starts_with("pair_passive"),
            "negative-EV delayed-hedge strategy `{name}` must never re-enter default smart-route pool"
        );
        assert!(
            !name.starts_with("pair_"),
            "cross-venue/pair strategies are exempt and must not be in directional maker pool: `{name}`"
        );
    }
    // Check uniqueness (no duplicate strategy entries).
    let unique: std::collections::HashSet<&str> = pool.iter().copied().collect();
    assert_eq!(unique.len(), pool.len());
}

#[test]
fn calibrated_v3_thresholds_remain_pinned_and_monotonic() {
    assert_eq!(MICRO_VOL_ELEVATED_BPS, 18.0);
    assert_eq!(MICRO_VOL_PANIC_BPS, 28.0);
    const {
        assert!(MICRO_VOL_ELEVATED_BPS < MICRO_VOL_PANIC_BPS);
    }
    assert_eq!(L2_OBI_TOP_LEVELS, 3);
    assert_eq!(SMART_ROUTE_DIRECTIONAL_MAX_SPREAD, dec!(0.04));
    assert_eq!(SMART_ROUTE_MIN_L2_BID_DEPTH_USD, dec!(15));
    assert_eq!(SMART_ROUTE_DIRECTIONAL_MAX_IMPACT, dec!(0.02));
    assert_eq!(SMART_ROUTE_HARD_ADVERSE_OBI_FLOOR, dec!(-0.80));
    assert_eq!(SMART_ROUTE_EARLY_HIGH_PRICE_CAP, dec!(0.93));
    assert_eq!(SMART_ROUTE_LATE_LOCKIN_SEC, 45);
}

#[test]
fn panic_and_unsure_regimes_fail_closed_with_empty_pool() {
    let mut guard = SpotPanicGuard::new(SpotPanicConfig::default());
    let t0 = 1_700_000_000_000i64;
    guard.on_spot("BTC", dec!(100_000), t0);
    assert_eq!(guard.level(), SpotPanicLevel::Normal);
    assert_eq!(guard.eligible_pool_for_regime().len(), 14);

    // Explicit Unsure -> fail-closed empty pool.
    guard.enter_unsure("stability_test_unsure".to_string(), t0 + 1_000);
    assert_eq!(guard.level(), SpotPanicLevel::Unsure);
    assert!(guard.eligible_pool_for_regime().is_empty());
    assert!(guard.smart_route_target_pool(t0 + 1_000).is_empty());

    // Sharp 1m crash (-3%) -> Panic -> fail-closed empty pool.
    guard.on_spot("BTC", dec!(97_000), t0 + 2_000);
    assert_eq!(guard.level(), SpotPanicLevel::Panic);
    assert!(guard.eligible_pool_for_regime().is_empty());
    assert!(guard.smart_route_target_pool(t0 + 2_000).is_empty());
}

#[test]
fn perturbation_around_micro_vol_and_obi_boundaries_is_stable() {
    // 1. Micro-vol boundary perturbation: 17.5 bps (Calm) vs 18.5 bps (Elevated) vs 28.5 bps (Panic).
    let mut guard = SpotPanicGuard::new(SpotPanicConfig::default());
    let t0 = 1_700_000_000_000i64;
    guard.on_spot("BTC", dec!(100_000), t0);
    guard.on_spot("BTC", dec!(100_175), t0 + 5_000); // 17.5 bps
    assert_eq!(guard.micro_vol_tier(t0 + 5_000), MicroVolTier::Calm);

    guard.on_spot("BTC", dec!(100_185), t0 + 10_000); // 18.5 bps
    assert_eq!(guard.micro_vol_tier(t0 + 10_000), MicroVolTier::Elevated);

    guard.on_spot("BTC", dec!(100_285), t0 + 15_000); // 28.5 bps
    assert_eq!(guard.micro_vol_tier(t0 + 15_000), MicroVolTier::Panic);

    // 2. L2 OBI / depth perturbation: healthy book passes; thin depth or hard adverse OBI blocks.
    assert!(
        guard
            .blocks_smart_route_l2_quality(
                "obi_pressure_5m_maker",
                false,
                Some(dec!(0.50)),
                Some(dec!(0.52)),
                Some(dec!(50)),
                None,
                Some(dec!(-0.20)),
            )
            .is_none()
    );
    assert!(
        guard
            .blocks_smart_route_l2_quality(
                "obi_pressure_5m_maker",
                false,
                Some(dec!(0.50)),
                Some(dec!(0.52)),
                Some(dec!(10)),
                None,
                Some(dec!(-0.20)),
            )
            .is_some(),
        "thin L2 bid depth (< $15) must be blocked"
    );
    assert!(
        guard
            .blocks_smart_route_l2_quality(
                "obi_pressure_5m_maker",
                false,
                Some(dec!(0.50)),
                Some(dec!(0.52)),
                Some(dec!(50)),
                None,
                Some(dec!(-0.82)),
            )
            .is_some(),
        "hard adverse OBI (<= -0.80) must be blocked"
    );
}
