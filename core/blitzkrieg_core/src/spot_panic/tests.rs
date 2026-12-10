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
    assert!(
        g.blocks_new_entry("calm_late_lockin_maker", t0 + 600)
            .is_some()
    );
    assert!(
        g.blocks_new_entry("panic_flight_winner_maker", t0 + 600)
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
    assert!(
        g.blocks_new_entry("calm_late_lockin_maker", t0 + 20_000)
            .is_none()
    );
    assert_eq!(g.size_scale_for("calm_late_lockin_maker"), dec!(0.50));
    assert_eq!(g.size_scale_for("panic_flight_winner_maker"), Decimal::ONE);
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
fn managed_strategies_pool_reaches_39_without_duplicates() {
    let mut g = SpotPanicGuard::default();
    let managed = g.managed_strategies();
    assert_eq!(
        managed.len(),
        39,
        "managed_strategies should contain 39 pure hold-to-settlement + pair strategies"
    );
    let unique: HashSet<&str> = managed.iter().copied().collect();
    assert_eq!(
        unique.len(),
        39,
        "managed_strategies must not contain duplicates"
    );

    // Normal regime: 10 Calm + 10 Pair = 20
    assert_eq!(g.recommended_strategies().len(), 20);
    assert_eq!(g.eligible_pool_for_regime().len(), 20);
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

    // Elevated regime (> 2.5% 1h move without panic drop): 9 Elevated + 10 Pair = 19
    let t0 = 1_700_000_000_000i64;
    g.on_spot("BTC", dec!(60000), t0);
    g.on_spot("BTC", dec!(61600), t0 + 120_000);
    assert_eq!(g.level(), SpotPanicLevel::Elevated);
    assert_eq!(g.recommended_strategies().len(), 19);
    assert_eq!(g.eligible_pool_for_regime().len(), 19);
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

    // Panic regime (> 2% 1m crash): 10 Panic + 10 Pair-Discount = 20 (all exempt)
    g.on_spot("BTC", dec!(58000), t0 + 121_000);
    assert_eq!(g.level(), SpotPanicLevel::Panic);
    assert_eq!(g.recommended_strategies().len(), 20);
    assert_eq!(g.eligible_pool_for_regime().len(), 20);
    assert_eq!(g.exempt_strategies_sorted().len(), 20);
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
        g.blocks_high_vol_entry_price(dec!(0.85), "elevated_sol_up_midvol_20s_maker")
            .is_none()
    );
    let blocked = g.blocks_high_vol_entry_price(dec!(0.86), "elevated_sol_up_midvol_20s_maker");
    assert!(
        blocked
            .as_deref()
            .is_some_and(|m| m.contains("high_vol_entry_price_cap"))
    );

    // Panic regime: > 0.85 also blocked even for panic-exempt strategies
    g.on_spot("BTC", dec!(58000), t0 + 11_000);
    assert_eq!(g.level(), SpotPanicLevel::Panic);
    assert!(
        g.blocks_high_vol_entry_price(dec!(0.85), "panic_flight_winner_maker")
            .is_none()
    );
    assert!(
        g.blocks_high_vol_entry_price(dec!(0.88), "panic_flight_winner_maker")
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
            .blocks_high_vol_entry_price(dec!(0.92), "panic_flight_winner_maker")
            .is_none()
    );
}

#[test]
fn early_entry_light_sizing_scales_only_above_120s() {
    let g = SpotPanicGuard::default();
    let maker = "calm_btc_both_lockin_180s_maker";
    assert_eq!(g.early_entry_size_scale(maker, 250), dec!(0.50));
    assert_eq!(g.early_entry_size_scale(maker, 121), dec!(0.50));
    assert_eq!(g.early_entry_size_scale(maker, 120), Decimal::ONE);
    assert_eq!(g.early_entry_size_scale(maker, 60), Decimal::ONE);
    assert_eq!(g.early_entry_size_scale(maker, 0), Decimal::ONE);
    assert_eq!(g.early_entry_size_scale(maker, i64::MAX), Decimal::ONE);
    // Non-maker core/synthetic strategies stay untouched.
    assert_eq!(g.early_entry_size_scale("late_favorite", 250), Decimal::ONE);
    assert_eq!(g.early_entry_size_scale("dummy", 250), Decimal::ONE);

    let g_off = SpotPanicGuard::from_env_lookup(|k| match k {
        "BK_EARLY_ENTRY_CUTOFF_SECS" => Some("0".into()),
        _ => None,
    });
    assert_eq!(g_off.early_entry_size_scale(maker, 250), Decimal::ONE);

    let g_custom = SpotPanicGuard::from_env_lookup(|k| match k {
        "BK_EARLY_ENTRY_CUTOFF_SECS" => Some("90".into()),
        "BK_EARLY_ENTRY_SIZE_SCALE" => Some("0.40".into()),
        _ => None,
    });
    assert_eq!(g_custom.early_entry_size_scale(maker, 91), dec!(0.40));
    assert_eq!(g_custom.early_entry_size_scale(maker, 90), Decimal::ONE);
}

#[test]
fn payoff_size_scale_shrinks_high_price_negative_odds_entries() {
    let mut g = SpotPanicGuard::default();
    let maker = "calm_late_lockin_maker";
    assert_eq!(g.payoff_size_scale(maker, dec!(0.45)), Decimal::ONE);
    assert_eq!(g.payoff_size_scale(maker, dec!(0.65)), Decimal::ONE);
    assert_eq!(g.payoff_size_scale(maker, dec!(0.70)), dec!(0.75));
    assert_eq!(g.payoff_size_scale(maker, dec!(0.75)), dec!(0.75));
    assert_eq!(g.payoff_size_scale(maker, dec!(0.80)), dec!(0.50));
    assert_eq!(g.payoff_size_scale(maker, dec!(0.85)), dec!(0.50));
    assert_eq!(g.payoff_size_scale(maker, dec!(0.86)), dec!(0.30));
    assert_eq!(g.payoff_size_scale(maker, dec!(0.94)), dec!(0.30));
    // Non-maker core/synthetic strategies stay untouched.
    assert_eq!(
        g.payoff_size_scale("late_favorite", dec!(0.92)),
        Decimal::ONE
    );
    assert_eq!(g.payoff_size_scale("dummy", dec!(0.92)), Decimal::ONE);

    // Turning auto_route off disables scaling.
    g.set_auto_route(false);
    assert_eq!(g.payoff_size_scale(maker, dec!(0.92)), Decimal::ONE);

    // Explicit env disable switch.
    let g_off = SpotPanicGuard::from_env_lookup(|k| match k {
        "BK_PAYOFF_SIZING_ENABLED" => Some("false".into()),
        _ => None,
    });
    assert_eq!(g_off.payoff_size_scale(maker, dec!(0.92)), Decimal::ONE);
}

#[test]
fn pair_collector_strategies_exempt_from_asymmetric_sizing_and_high_vol_price_cap() {
    let mut g = SpotPanicGuard::default();
    let t0 = 1_700_000_000_000i64;
    let pair = "pair_maj_bid_5m_maker";

    // Equal-share pair collectors must never be scaled down asymmetrically by
    // early-entry or high-price payoff ladders.
    assert_eq!(g.early_entry_size_scale(pair, 280), Decimal::ONE);
    assert_eq!(g.early_entry_size_scale(pair, 150), Decimal::ONE);
    assert_eq!(g.payoff_size_scale(pair, dec!(0.06)), Decimal::ONE);
    assert_eq!(g.payoff_size_scale(pair, dec!(0.70)), Decimal::ONE);
    assert_eq!(g.payoff_size_scale(pair, dec!(0.94)), Decimal::ONE);

    // Even in Elevated/Panic regimes, the expensive leg of a pair must not be
    // rejected while the cheap leg fills.
    g.on_spot("BTC", dec!(60000), t0);
    g.on_spot("BTC", dec!(58000), t0 + 1_000);
    assert_eq!(g.level(), SpotPanicLevel::Panic);
    assert!(g.blocks_high_vol_entry_price(dec!(0.94), pair).is_none());
}
