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
        g.blocks_new_entry("late_drift_5m_maker", t0 + 600)
            .is_some()
    );
    // Fail-closed Panic: directional panic_* makers are halted unless explicitly env-exempted.
    assert!(
        g.blocks_new_entry("panic_dual_5m_maker", t0 + 600)
            .is_some()
    );
    assert!(
        g.blocks_new_entry("pair_tight_5m_maker", t0 + 600)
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
    // +2.50% 2m/1h surge (>= 2.0% Elevated, < 3.0% 15m Panic) triggers Elevated
    g.on_spot("BTC", dec!(61500), t0 + 120_000);
    assert_eq!(g.level(), SpotPanicLevel::Elevated);
    let _ = g.take_transitions();

    // After 150s elevated cooldown with live spot, 1h surge is still active: tick()
    // must extend cooldown and stay Elevated (zero Normal->Elevated flapping).
    let t_cd = t0 + 120_000 + 150_000;
    g.on_spot("BTC", dec!(61500), t_cd);
    g.tick(t_cd);
    assert_eq!(g.level(), SpotPanicLevel::Elevated);
    assert!(g.take_transitions().is_empty());

    g.on_spot("BTC", dec!(61500), t_cd + 165);
    assert_eq!(g.level(), SpotPanicLevel::Elevated);
    assert!(g.take_transitions().is_empty());

    // Once the initial 60000 sample ages past the 1h window, recovers cleanly to Normal
    let t_cool = t0 + 3_720_000;
    g.on_spot("BTC", dec!(61500), t_cool);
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

    // Once BTC moves >= 0.80% in 1m, genuine market-wide vacuum DOES trigger Panic
    g.on_spot("BTC", dec!(59500), t1 + 1_000);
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
    // Cold-start warmup defers directional entries during the first 60s.
    assert!(
        g.blocks_new_entry("reversion_fade_5m_maker", t0 + 20_000)
            .as_deref()
            .is_some_and(|r| r.contains("cold_start_warmup"))
    );
    // After the 60s warmup window elapses, Elevated scales size without halting.
    assert!(
        g.blocks_new_entry("reversion_fade_5m_maker", t0 + 65_000)
            .is_none()
    );
    assert_eq!(g.size_scale_for("reversion_fade_5m_maker"), dec!(0.50));
    assert_eq!(g.size_scale_for("pair_mid_5m_maker"), Decimal::ONE);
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
        "BK_SPOT_PANIC_EXEMPT_STRATEGIES" => Some("panic_crush_5m_maker, pair_discount_arb".into()),
        _ => None,
    });
    assert!(g.is_enabled());
    assert!(g.is_strategy_exempt("panic_crush_5m_maker"));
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
fn managed_strategies_pool_is_unique_and_consistent_across_regimes() {
    let mut g = SpotPanicGuard::default();
    let managed = g.managed_strategies();
    assert!(
        !managed.is_empty(),
        "managed_strategies fallback pool must not be empty"
    );
    let unique: HashSet<&str> = managed.iter().copied().collect();
    assert_eq!(
        unique.len(),
        managed.len(),
        "managed_strategies must not contain duplicates"
    );
    for &name in managed {
        assert!(
            !name.starts_with("pair_"),
            "pair strategies are exempt and must not be in directional pool: {name}"
        );
    }
    assert!(!unique.contains("passive_market_maker"));

    // Normal regime: eligible_pool_for_regime matches managed pool before pattern filtering.
    assert_eq!(g.recommended_strategies().len(), managed.len());
    assert_eq!(g.eligible_pool_for_regime().len(), managed.len());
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

    // Dynamic registration overrides the static fallback pool cleanly.
    g.set_registered_strategies(vec![
        "custom_alpha_a".to_string(),
        "elevated_vol_breakout_maker".to_string(),
        "custom_alpha_a".to_string(),
        "  ".to_string(),
    ]);
    assert_eq!(
        g.active_strategy_pool(),
        vec![
            "custom_alpha_a".to_string(),
            "elevated_vol_breakout_maker".to_string()
        ]
    );

    // Elevated regime (> 2.5% 1h move without panic drop): admits all 12 canonical
    // elevated-eligible strategies while pruned strategies stay excluded; Panic/Unsure stay fail-closed.
    let t0 = 1_700_000_000_000i64;
    g.on_spot("BTC", dec!(60000), t0);
    g.on_spot("BTC", dec!(61600), t0 + 120_000);
    assert_eq!(g.level(), SpotPanicLevel::Elevated);
    let elev_pool = g.eligible_pool_for_regime();
    assert_eq!(elev_pool.len(), managed.len());
    assert!(!elev_pool.contains(&"early_impulse_5m_taker"));
    assert!(!elev_pool.contains(&"mined_panic_flight_winner_g1_1"));
    assert!(elev_pool.contains(&"elevated_vol_breakout_maker"));
    assert!(elev_pool.contains(&"elevated_mid_surge_5m_maker"));
    assert!(elev_pool.contains(&"kline_structure_edge_5m_maker"));
    assert!(elev_pool.contains(&"volatile_shock_fade_5m_maker"));
    assert!(elev_pool.contains(&"late_lockin_5m_taker"));
    assert_eq!(
        g.active_strategy_pool(),
        vec!["elevated_vol_breakout_maker".to_string()]
    );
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

    // Panic regime (> 2% 1m crash): fail-closed empty pool (0 active strategies, 0 default exempt).
    g.on_spot("BTC", dec!(58000), t0 + 121_000);
    assert_eq!(g.level(), SpotPanicLevel::Panic);
    assert!(g.recommended_strategies().is_empty());
    assert!(g.eligible_pool_for_regime().is_empty());
    assert!(g.active_strategy_pool().is_empty());
    assert!(g.exempt_strategies_sorted().is_empty());
}

#[test]
fn us_session_tightens_elevated_threshold_without_starving_calm_hours() {
    let mut g = SpotPanicGuard::default();
    // 2026-12-04T15:00:00Z = Friday 10:00 EST (inside 09:00-17:00 America/New_York)
    let fri_10am_est = 1_796_396_400_000i64;
    assert!(SpotPanicGuard::is_us_session_active(fri_10am_est));
    // Flat spot during NY hours stays Normal so calm strategies are not starved.
    g.on_spot("BTC", dec!(60000), fri_10am_est);
    g.tick(fri_10am_est + 5_000);
    assert_eq!(g.level(), SpotPanicLevel::Normal);

    // A -0.75% 1m move (< 1.0% off-hours threshold, >= 0.70% tightened NY threshold)
    // escalates early to Elevated during NY active session.
    g.on_spot("BTC", dec!(59550), fri_10am_est + 10_000);
    assert_eq!(g.level(), SpotPanicLevel::Elevated);

    // Outside NY hours (Saturday 10:00 EST), the same -0.75% 1m move stays Normal.
    let sat_10am_est = 1_796_482_800_000i64;
    assert!(!SpotPanicGuard::is_us_session_active(sat_10am_est));
    let mut g_wknd = SpotPanicGuard::default();
    g_wknd.on_spot("BTC", dec!(60000), sat_10am_est);
    g_wknd.on_spot("BTC", dec!(59550), sat_10am_est + 10_000);
    assert_eq!(g_wknd.level(), SpotPanicLevel::Normal);

    // Operator can disable US session tightening via config/env.
    let mut g_off = SpotPanicGuard::from_env_lookup(|k| match k {
        "BK_SPOT_PANIC_US_SESSION_FLOOR_ELEVATED" => Some("false".into()),
        _ => None,
    });
    g_off.on_spot("BTC", dec!(60000), fri_10am_est);
    g_off.on_spot("BTC", dec!(59550), fri_10am_est + 10_000);
    assert_eq!(g_off.level(), SpotPanicLevel::Normal);
}

#[test]
fn high_vol_entry_price_cap_blocks_above_092_in_elevated_and_panic_only() {
    let mut g = SpotPanicGuard::default();
    let t0 = 1_700_000_000_000i64;

    // Normal regime: 0.95 is allowed
    assert!(
        g.blocks_high_vol_entry_price(dec!(0.95), "late_drift_5m_maker")
            .is_none()
    );

    // Elevated regime: > 0.92 blocked, <= 0.92 allowed (preserves high-vol strategy band)
    g.on_spot("BTC", dec!(60000), t0);
    g.on_spot("BTC", dec!(59280), t0 + 10_000);
    assert_eq!(g.level(), SpotPanicLevel::Elevated);
    assert!(
        g.blocks_high_vol_entry_price(dec!(0.88), "elevated_mom_5m_maker")
            .is_none()
    );
    assert!(
        g.blocks_high_vol_entry_price(dec!(0.92), "elevated_mom_5m_maker")
            .is_none()
    );
    let blocked = g.blocks_high_vol_entry_price(dec!(0.93), "elevated_mom_5m_maker");
    assert!(
        blocked
            .as_deref()
            .is_some_and(|m| m.contains("high_vol_entry_price_cap"))
    );

    // Panic regime: > 0.92 also blocked even for panic-exempt strategies
    g.on_spot("BTC", dec!(58000), t0 + 11_000);
    assert_eq!(g.level(), SpotPanicLevel::Panic);
    assert!(
        g.blocks_high_vol_entry_price(dec!(0.92), "panic_dual_5m_maker")
            .is_none()
    );
    assert!(
        g.blocks_high_vol_entry_price(dec!(0.94), "panic_dual_5m_maker")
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
            .blocks_high_vol_entry_price(dec!(0.95), "panic_dual_5m_maker")
            .is_none()
    );
}

#[test]
fn smart_route_entry_price_cap_blocks_above_065_and_exempts_pair_mm_hc() {
    let g = SpotPanicGuard::default();

    // Directional Smart-Routed strategies: <= 0.65 allowed, > 0.65 blocked.
    assert!(
        g.blocks_smart_route_entry_price(dec!(0.65), "reversion_fade_5m_maker")
            .is_none()
    );
    assert!(
        g.blocks_smart_route_entry_price(dec!(0.66), "reversion_fade_5m_maker")
            .as_deref()
            .is_some_and(|m| m.contains("smart_route_entry_price_cap"))
    );
    assert!(
        g.blocks_smart_route_entry_price(dec!(0.72), "btc_lead_lag_5m_taker")
            .is_some()
    );
    assert!(
        g.blocks_smart_route_entry_price(dec!(0.70), "mined_alpha_v1")
            .is_some()
    );

    // Exempt: elevated_*/panic_* high-vol lock-in specialists (governed by 0.92 cap),
    // pair collectors, passive MM, atomic_batch, non-smart-routed legacy strategies.
    for hv in [
        "elevated_dual_5m_maker",
        "elevated_snr_5m_maker",
        "panic_lockin_5m_maker",
    ] {
        assert!(g.blocks_smart_route_entry_price(dec!(0.92), hv).is_none());
        assert!(g.blocks_high_vol_entry_price(dec!(0.92), hv).is_none());
        assert!(
            g.blocks_high_vol_entry_price(dec!(0.93), hv)
                .as_deref()
                .is_some_and(|m| m.contains("high_vol_entry_price_cap"))
        );
    }
    assert!(
        g.blocks_smart_route_entry_price(dec!(0.92), "pair_mid_5m_maker")
            .is_none()
    );
    assert!(
        g.blocks_smart_route_entry_price(dec!(0.92), "passive_market_maker")
            .is_none()
    );
    assert!(
        g.blocks_smart_route_entry_price(dec!(0.92), "slow_mm")
            .is_none()
    );
    assert!(
        g.blocks_smart_route_entry_price(dec!(0.92), "atomic_batch")
            .is_none()
    );
    assert!(
        g.blocks_smart_route_entry_price(dec!(0.92), "late_favorite")
            .is_none()
    );

    // Exempt in strict High-Conviction mode.
    let g_hc = SpotPanicGuard::new(SpotPanicConfig::strict_high_conviction());
    assert!(
        g_hc.blocks_smart_route_entry_price(dec!(0.92), "late_drift_5m_maker")
            .is_none()
    );

    // Env override: 0 disables, custom value overrides.
    let g_off = SpotPanicGuard::from_env_lookup(|k| match k {
        "BK_SMART_ROUTE_MAX_ENTRY_PX" => Some("0".into()),
        _ => None,
    });
    assert!(
        g_off
            .blocks_smart_route_entry_price(dec!(0.85), "reversion_fade_5m_maker")
            .is_none()
    );
    let g_custom = SpotPanicGuard::from_env_lookup(|k| match k {
        "BK_SMART_ROUTE_MAX_ENTRY_PX" => Some("0.70".into()),
        _ => None,
    });
    assert!(
        g_custom
            .blocks_smart_route_entry_price(dec!(0.70), "reversion_fade_5m_maker")
            .is_none()
    );
    assert!(
        g_custom
            .blocks_smart_route_entry_price(dec!(0.71), "reversion_fade_5m_maker")
            .is_some()
    );
}

#[test]
fn early_entry_light_sizing_scales_only_high_price_above_120s() {
    let g = SpotPanicGuard::default();
    let maker = "late_drift_5m_maker";
    // High-price (> 0.65) negative-asymmetry entries early in round (> 120s) scale down.
    assert_eq!(g.early_entry_size_scale(maker, dec!(0.80), 250), dec!(0.50));
    assert_eq!(g.early_entry_size_scale(maker, dec!(0.66), 121), dec!(0.50));
    assert_eq!(
        g.early_entry_size_scale(maker, dec!(0.80), 120),
        Decimal::ONE
    );
    assert_eq!(
        g.early_entry_size_scale(maker, dec!(0.80), 60),
        Decimal::ONE
    );
    assert_eq!(g.early_entry_size_scale(maker, dec!(0.80), 0), Decimal::ONE);
    assert_eq!(
        g.early_entry_size_scale(maker, dec!(0.80), i64::MAX),
        Decimal::ONE
    );
    // Cheap-convexity (<= 0.65) entries stay at full 1.0x size even early in round.
    assert_eq!(
        g.early_entry_size_scale("reversion_fade_5m_maker", dec!(0.42), 230),
        Decimal::ONE
    );
    assert_eq!(
        g.early_entry_size_scale("obi_pressure_5m_maker", dec!(0.65), 230),
        Decimal::ONE
    );
    // Non-maker core/synthetic strategies stay untouched.
    assert_eq!(
        g.early_entry_size_scale("late_favorite", dec!(0.85), 250),
        Decimal::ONE
    );
    assert_eq!(
        g.early_entry_size_scale("dummy", dec!(0.85), 250),
        Decimal::ONE
    );

    let g_off = SpotPanicGuard::from_env_lookup(|k| match k {
        "BK_EARLY_ENTRY_CUTOFF_SECS" => Some("0".into()),
        _ => None,
    });
    assert_eq!(
        g_off.early_entry_size_scale(maker, dec!(0.80), 250),
        Decimal::ONE
    );

    let g_custom = SpotPanicGuard::from_env_lookup(|k| match k {
        "BK_EARLY_ENTRY_CUTOFF_SECS" => Some("90".into()),
        "BK_EARLY_ENTRY_SIZE_SCALE" => Some("0.40".into()),
        _ => None,
    });
    assert_eq!(
        g_custom.early_entry_size_scale(maker, dec!(0.80), 91),
        dec!(0.40)
    );
    assert_eq!(
        g_custom.early_entry_size_scale(maker, dec!(0.80), 90),
        Decimal::ONE
    );
}

#[test]
fn payoff_size_scale_applies_bilateral_price_band_risk_parity() {
    let mut g = SpotPanicGuard::default();
    let maker = "elevated_vol_breakout_maker";
    let taker = "btc_vol_breakout_5m_taker";
    let mid_taker = "mid_band_impulse_5m_taker";
    let mined = "mined_mid_spot_accel";
    for strat in [maker, taker, mid_taker, mined] {
        // Convex cheap band (< 0.40): 0.85x
        assert_eq!(g.payoff_size_scale(strat, dec!(0.25)), dec!(0.85));
        assert_eq!(g.payoff_size_scale(strat, dec!(0.39)), dec!(0.85));
        // Coin-flip / high-variance zone (0.40..0.55): 0.45x
        assert_eq!(g.payoff_size_scale(strat, dec!(0.40)), dec!(0.45));
        assert_eq!(g.payoff_size_scale(strat, dec!(0.48)), dec!(0.45));
        assert_eq!(g.payoff_size_scale(strat, dec!(0.54)), dec!(0.45));
        // Latency-resilient mid-band sweet spot (0.55..=0.76): 0.75x
        assert_eq!(g.payoff_size_scale(strat, dec!(0.55)), dec!(0.75));
        assert_eq!(g.payoff_size_scale(strat, dec!(0.68)), dec!(0.75));
        assert_eq!(g.payoff_size_scale(strat, dec!(0.76)), dec!(0.75));
        // High-confidence band (0.76..=0.85): 0.50x
        assert_eq!(g.payoff_size_scale(strat, dec!(0.80)), dec!(0.50));
        assert_eq!(g.payoff_size_scale(strat, dec!(0.85)), dec!(0.50));
        // Extreme negative-odds tail (0.85..=0.90): 0.35x; super-tail (> 0.90): 0.20x
        assert_eq!(g.payoff_size_scale(strat, dec!(0.86)), dec!(0.35));
        assert_eq!(g.payoff_size_scale(strat, dec!(0.90)), dec!(0.35));
        assert_eq!(g.payoff_size_scale(strat, dec!(0.91)), dec!(0.20));
        assert_eq!(g.payoff_size_scale(strat, dec!(0.94)), dec!(0.20));
    }
    // Mid-band impulse Takers follow standard early-entry light sizing above 0.65.
    assert_eq!(
        g.early_entry_size_scale(mid_taker, dec!(0.64), 210),
        Decimal::ONE
    );
    assert_eq!(
        g.early_entry_size_scale(mid_taker, dec!(0.74), 210),
        dec!(0.50)
    );
    // Non-smart-routed legacy, market-maker, and pair strategies stay untouched.
    assert_eq!(
        g.payoff_size_scale("late_favorite", dec!(0.48)),
        Decimal::ONE
    );
    assert_eq!(
        g.payoff_size_scale("passive_market_maker", dec!(0.48)),
        Decimal::ONE
    );
    assert_eq!(g.payoff_size_scale("dummy", dec!(0.92)), Decimal::ONE);

    // Turning auto_route off disables scaling.
    g.set_auto_route(false);
    assert_eq!(g.payoff_size_scale(maker, dec!(0.48)), Decimal::ONE);
    assert_eq!(g.payoff_size_scale(maker, dec!(0.92)), Decimal::ONE);

    // Explicit env disable switch.
    let g_off = SpotPanicGuard::from_env_lookup(|k| match k {
        "BK_PAYOFF_SIZING_ENABLED" => Some("false".into()),
        _ => None,
    });
    assert_eq!(g_off.payoff_size_scale(maker, dec!(0.48)), Decimal::ONE);
    assert_eq!(g_off.payoff_size_scale(maker, dec!(0.92)), Decimal::ONE);
}

#[test]
fn pair_collector_strategies_exempt_from_asymmetric_sizing_and_high_vol_price_cap() {
    let mut g = SpotPanicGuard::default();
    let t0 = 1_700_000_000_000i64;
    let pair = "pair_mid_5m_maker";

    // Equal-share pair collectors must never be scaled down asymmetrically by
    // early-entry or high-price payoff ladders.
    assert_eq!(
        g.early_entry_size_scale(pair, dec!(0.80), 280),
        Decimal::ONE
    );
    assert_eq!(
        g.early_entry_size_scale(pair, dec!(0.80), 150),
        Decimal::ONE
    );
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

#[test]
fn bidirectional_1m_surge_triggers_elevated_and_panic() {
    let mut g = SpotPanicGuard::default();
    let t0 = 1_700_000_000_000i64;
    g.on_spot("BTC", dec!(60000), t0);
    // +1.2% 1m flash pump -> Elevated
    g.on_spot("BTC", dec!(60720), t0 + 5_000);
    assert_eq!(g.level(), SpotPanicLevel::Elevated);
    // +2.2% 1m flash pump -> Panic
    g.on_spot("BTC", dec!(61320), t0 + 10_000);
    assert_eq!(g.level(), SpotPanicLevel::Panic);
    assert!(g.last_reason().contains("1m spike"));
}

#[test]
fn per_asset_1m_spike_halts_shocked_asset_and_multi_asset_escalates_panic() {
    let mut g = SpotPanicGuard::default();
    let t0 = 1_700_000_000_000i64;
    g.on_spot("BTC", dec!(60000), t0);
    g.on_spot("SOL", dec!(150), t0);
    g.on_spot("XRP", dec!(2.00), t0);

    // SOL-only -3.0% 1m crash: blocks calm strategies on SOL, leaves BTC open and regime Normal.
    g.on_spot("SOL", dec!(145.5), t0 + 5_000);
    assert_eq!(g.level(), SpotPanicLevel::Normal);
    assert!(
        g.blocks_asset_entry("SOL", "late_drift_5m_maker", t0 + 6_000)
            .is_some()
    );
    assert!(
        g.blocks_asset_entry("BTC", "late_drift_5m_maker", t0 + 6_000)
            .is_none()
    );
    assert!(
        g.blocks_asset_entry("SOL", "pair_tight_5m_maker", t0 + 6_000)
            .is_none()
    );

    // Second asset (XRP) spikes +3.0% within the same window -> global Panic!
    g.on_spot("XRP", dec!(2.06), t0 + 10_000);
    assert_eq!(g.level(), SpotPanicLevel::Panic);
    assert!(g.last_reason().contains("multi_asset_1m_shock"));
}

#[test]
fn stale_anchor_spot_enters_fail_closed_unsure_and_recovers_on_fresh_tick() {
    let mut g = SpotPanicGuard::default();
    let t0 = 1_700_000_000_000i64;
    g.on_spot("BTC", dec!(60000), t0);
    assert_eq!(g.level(), SpotPanicLevel::Normal);

    // 65s of anchor spot silence -> fail-closed Unsure + one-shot drain.
    g.tick(t0 + 65_000);
    assert_eq!(g.level(), SpotPanicLevel::Unsure);
    assert!(g.take_due_drain().is_some());
    assert!(
        g.blocks_new_entry("late_drift_5m_maker", t0 + 65_000)
            .is_some()
    );
    assert!(
        g.blocks_new_entry("panic_dual_5m_maker", t0 + 65_000)
            .is_some()
    );
    assert_eq!(g.size_scale_for("late_drift_5m_maker"), Decimal::ZERO);

    // Fresh flat BTC tick restores Normal cleanly.
    g.on_spot("BTC", dec!(60000), t0 + 70_000);
    assert_eq!(g.level(), SpotPanicLevel::Normal);
    assert_eq!(g.size_scale_for("late_drift_5m_maker"), Decimal::ONE);
}

#[test]
fn low_confidence_unsure_does_not_oscillate_on_fresh_ticks_and_1h_rally_triggers_panic() {
    let mut g = SpotPanicGuard::default();
    let t0 = 1_700_000_000_000i64;
    let toks = ["tok-c1", "tok-c2"];
    for tok in toks {
        g.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t0);
    }
    let t1 = t0 + 25_000;
    g.on_spot("BTC", dec!(60000), t1);
    for tok in toks {
        g.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t1);
    }
    // Drain 2 tokens (-30 conf) + 0.6% 1m move (-9 conf) => 95 - 39 = 56 < 60 -> Unsure
    for tok in toks {
        g.on_book_bids(tok, &[(dec!(0.48), dec!(20))], t1 + 500);
    }
    g.on_spot("BTC", dec!(59640), t1 + 1_000);
    g.tick(t1 + 1_500);
    assert_eq!(g.level(), SpotPanicLevel::Unsure);
    let _ = g.take_transitions();

    // Fresh tick while confidence is still < 60 must remain Unsure (no drain storm)
    g.on_spot("BTC", dec!(59640), t1 + 2_000);
    assert_eq!(g.level(), SpotPanicLevel::Unsure);
    assert!(g.take_transitions().is_empty());

    // Once drained depth recovers -> next fresh tick exits Unsure cleanly
    for tok in toks {
        g.on_book_bids(tok, &[(dec!(0.50), dec!(250))], t1 + 3_000);
    }
    g.on_spot("BTC", dec!(59640), t1 + 3_500);
    assert_eq!(g.level(), SpotPanicLevel::Normal);

    // Bidirectional 1h squeeze (+3.67% >= 3.5% spread across 35m so 15m move stays < 3%) escalates directly to Panic
    let mut g2 = SpotPanicGuard::default();
    g2.on_spot("BTC", dec!(60000), t0);
    g2.on_spot("BTC", dec!(61200), t0 + 1_000_000);
    g2.on_spot("BTC", dec!(62200), t0 + 2_100_000);
    assert_eq!(g2.level(), SpotPanicLevel::Panic);
    assert!(g2.last_reason().contains("1h surge"));
}

#[test]
fn liquidity_cliff_50pct_withdrawal_sleeps_full_network_routing_for_10s() {
    let mut g = SpotPanicGuard::new(SpotPanicConfig::strict_high_conviction());
    let t0 = 1_700_000_000_000i64;
    // Warm up token past 20s round-open seeding window with healthy 200-share bid depth.
    g.on_book_bids("tok-cliff", &[(dec!(0.50), dec!(200))], t0);
    let t1 = t0 + 25_000;
    g.on_book_bids("tok-cliff", &[(dec!(0.50), dec!(200))], t1);
    assert!(g.is_liquidity_cliff_sleeping(t1).is_none());

    // Sudden 55% withdrawal (200 -> 90 within 1s) trips 10s global route sleep
    // AND fires resting-buy drain while NOT falsely tripping 300s Panic.
    g.on_book_bids("tok-cliff", &[(dec!(0.49), dec!(90))], t1 + 1_000);
    assert_eq!(g.level(), SpotPanicLevel::Normal);
    assert!(
        g.take_due_drain()
            .as_deref()
            .is_some_and(|r| r.contains("liquidity_cliff_route_sleep"))
    );
    assert!(g.is_liquidity_cliff_sleeping(t1 + 5_000).is_some());
    assert!(
        g.blocks_new_entry("late_drift_5m_maker", t1 + 5_000)
            .as_deref()
            .is_some_and(|r| r.contains("liquidity_cliff_route_sleep"))
    );
    assert!(
        g.blocks_new_entry("panic_dual_5m_maker", t1 + 5_000)
            .as_deref()
            .is_some_and(|r| r.contains("liquidity_cliff_route_sleep"))
    );

    // After 10s sleep elapses, routing automatically wakes back up.
    assert!(g.is_liquidity_cliff_sleeping(t1 + 11_000).is_none());
    assert!(
        g.blocks_new_entry("late_drift_5m_maker", t1 + 11_000)
            .is_none()
    );
}

#[test]
fn core_high_conviction_gate_enforces_90pct_win_prob_l2_depth_and_10s_cliff_sleep() {
    use crate::engine::DataEvent;
    use crate::model::{FillPolicy, Mode, OrderRequest, Side, default_account_id};
    use crate::service::{Core, CoreConfig};

    let mut core = Core::new(CoreConfig {
        mode: Mode::Dry,
        dry_seed_balance: dec!(500),
        ..Default::default()
    });
    core.set_balance(dec!(500));
    core.set_high_conviction_gate(HighConvictionConfig::strict());

    let slot = 1_700_000_100i64; // exact 15m (900s) and 5m (300s) round boundary
    let t_open = slot * 1_000;
    let t_now = t_open + 240_000;

    // Seed official round-open TWAP strike @ 60_000 and calm raw spot @ 60_500 (+0.83% ITM -> >95% fair prob for UP).
    core.engine_on_data(
        DataEvent::Spot {
            asset: "BTC".into(),
            price: dec!(60000),
            trade_time: Some(t_open),
            now_ms: t_open,
        },
        t_open,
    );
    core.engine_on_data(
        DataEvent::Spot {
            asset: "BTC:RAW".into(),
            price: dec!(60500),
            trade_time: Some(t_now - 2_000),
            now_ms: t_now - 2_000,
        },
        t_now - 2_000,
    );
    core.engine_on_data(
        DataEvent::Spot {
            asset: "BTC:RAW".into(),
            price: dec!(60505),
            trade_time: Some(t_now),
            now_ms: t_now,
        },
        t_now,
    );

    let make_req = |dir: &str, px: Decimal, key: &str| OrderRequest {
        token_id: format!("tok-{dir}"),
        condition_id: "cond-hc".into(),
        side: Side::Buy,
        mode: FillPolicy::Maker,
        price: px,
        size: dec!(5),
        internal_key: key.into(),
        strategy: "late_drift_5m_maker".into(),
        asset: "BTC".into(),
        direction: dir.into(),
        round_slot: slot,
        account_id: default_account_id(),
    };

    // 1. Thin L2 book ($5 depth < $25) must be rejected even with high win prob.
    core.book_snapshot(
        "tok-up",
        vec![(dec!(0.90), dec!(5))],
        vec![(dec!(0.95), dec!(100))],
        t_now,
    );
    let err_thin = core
        .place(make_req("up", dec!(0.92), "k-thin"), 0, t_now)
        .unwrap_err();
    assert!(
        err_thin.message.contains("high_conviction_thin_l2_book"),
        "expected thin L2 reject, got: {}",
        err_thin.message
    );

    // 2. Thick L2 book ($90 depth) + calm spot + >90% fair_prob -> ADMITTED.
    core.book_snapshot(
        "tok-up",
        vec![(dec!(0.90), dec!(100))],
        vec![(dec!(0.95), dec!(100))],
        t_now + 100,
    );
    let admit = core.place(make_req("up", dec!(0.92), "k-ok"), 0, t_now + 100);
    assert!(
        admit.is_ok(),
        "expected high-conviction admit, got: {:?}",
        admit.err()
    );

    // 3. Low-conviction opposite side (DOWN has < 10% win prob) -> REJECTED.
    core.book_snapshot(
        "tok-down",
        vec![(dec!(0.04), dec!(1000))],
        vec![(dec!(0.08), dec!(1000))],
        t_now + 200,
    );
    let err_low = core
        .place(make_req("down", dec!(0.05), "k-low"), 0, t_now + 200)
        .unwrap_err();
    assert!(
        err_low
            .message
            .contains("high_conviction_win_prob_below_floor")
            || err_low.message.contains("fair_value_negative_ev"),
        "expected low-conviction reject, got: {}",
        err_low.message
    );
}

#[test]
fn smart_route_micro_vol_pool_activates_elevated_and_panic_makers_without_macro_crash() {
    let mut g = SpotPanicGuard::default();
    let t0 = 1_700_000_000_000i64;
    // Calm 3m range (~5 bps): active calm-range strategies remain eligible, while
    // high-vol-only `elevated_vol_breakout_maker` stays dormant in dead-calm tape.
    g.on_spot("BTC", dec!(60000), t0);
    g.on_spot("BTC", dec!(60030), t0 + 30_000);
    assert_eq!(g.level(), SpotPanicLevel::Normal);
    assert_eq!(g.micro_vol_tier(t0 + 30_000), MicroVolTier::Calm);
    assert!(!g.take_micro_vol_tier_changed());
    let calm_pool = g.smart_route_target_pool(t0 + 30_000);
    assert!(!calm_pool.contains(&"early_impulse_5m_taker"));
    assert!(!calm_pool.contains(&"mid_band_impulse_5m_taker"));
    assert!(!calm_pool.contains(&"thin_book_spread_5m_maker"));
    assert!(calm_pool.contains(&"btc_vol_breakout_5m_taker"));
    assert!(calm_pool.contains(&"kline_structure_edge_5m_maker"));
    assert!(calm_pool.contains(&"mid_reversion_5m_taker"));
    assert!(calm_pool.contains(&"elevated_vol_breakout_maker"));

    // 22 bps 3m range (>= 18 bps micro-vol, below macro 100 bps Elevated threshold):
    // raises edge-triggered micro-vol transition while staying in Active vol tier (<24 bps).
    g.on_spot("BTC", dec!(60132), t0 + 60_000);
    assert_eq!(g.level(), SpotPanicLevel::Normal);
    assert_eq!(g.micro_vol_tier(t0 + 60_000), MicroVolTier::Elevated);
    assert!(
        g.take_micro_vol_tier_changed(),
        "Calm -> Elevated micro-vol transition must trigger immediate rebalance"
    );
    assert!(!g.take_micro_vol_tier_changed());
    let elev_pool = g.smart_route_target_pool(t0 + 60_000);
    assert!(elev_pool.contains(&"btc_vol_breakout_5m_taker"));
    assert!(elev_pool.contains(&"kline_structure_edge_5m_maker"));
    assert!(elev_pool.contains(&"elevated_vol_breakout_maker"));
    assert!(!elev_pool.contains(&"mined_panic_flight_winner_g1_1"));

    // 32 bps 3m range (>= 24 bps normalized HighVol, still below macro Panic):
    // BTC transitions into HighVol + VolExpansion and routes ONLY high-vol
    // specialists (suppressing TrendClean/Calm-only directional & reversion engines).
    g.on_spot("BTC", dec!(60192), t0 + 90_000);
    g.tick(t0 + 91_000);
    g.tick(t0 + 92_000);
    assert_eq!(g.level(), SpotPanicLevel::Normal);
    assert_eq!(g.micro_vol_tier(t0 + 90_000), MicroVolTier::Panic);
    assert!(!g.take_micro_vol_tier_changed());
    let normal_high_micro_pool = g.smart_route_target_pool(t0 + 92_000);
    assert!(normal_high_micro_pool.contains(&"elevated_vol_breakout_maker"));
    assert!(normal_high_micro_pool.contains(&"volatile_shock_fade_5m_maker"));
    assert!(normal_high_micro_pool.contains(&"btc_vol_breakout_5m_taker"));
    assert!(normal_high_micro_pool.contains(&"kline_structure_edge_5m_maker"));
    assert!(!normal_high_micro_pool.contains(&"mid_band_impulse_5m_taker"));
    assert!(!normal_high_micro_pool.contains(&"thin_book_spread_5m_maker"));
    assert!(!normal_high_micro_pool.contains(&"mid_reversion_5m_taker"));
    assert!(!normal_high_micro_pool.contains(&"mined_panic_flight_winner_g1_1"));

    // 60s hysteresis: refresh at t0+180s (still 32 bps range -> holds until t0+240s);
    // at t0+215s the 3m range drops to ~10 bps (Calm), yet High-Vol holds inside 60s
    // hysteresis; after t0+245s it cleanly returns to Calm and restores calm strategies.
    g.on_spot("BTC", dec!(60192), t0 + 180_000);
    let t_cool = t0 + 215_000;
    g.on_spot("BTC", dec!(60192), t_cool);
    assert_eq!(g.micro_vol_tier(t_cool), MicroVolTier::Calm);
    assert_eq!(g.effective_micro_vol_tier(t_cool), MicroVolTier::Elevated);
    assert!(!g.take_micro_vol_tier_changed());
    let hold_pool = g.smart_route_target_pool(t_cool);
    assert!(hold_pool.contains(&"elevated_vol_breakout_maker"));
    assert!(!hold_pool.contains(&"sol_xrp_late_confirm_taker"));
    assert!(!hold_pool.contains(&"mid_reversion_5m_taker"));
    let t_recovered = t0 + 245_000;
    g.on_spot("BTC", dec!(60192), t_recovered);
    g.tick(t_recovered);
    g.tick(t_recovered + 1_000);
    assert_eq!(g.effective_micro_vol_tier(t_recovered), MicroVolTier::Calm);
    assert!(
        g.take_micro_vol_tier_changed(),
        "Elevated -> Calm recovery after 60s hysteresis must trigger immediate rebalance"
    );
    let recovered_pool = g.smart_route_target_pool(t_recovered + 1_000);
    assert!(!recovered_pool.contains(&"early_impulse_5m_taker"));
    assert!(!recovered_pool.contains(&"thin_book_spread_5m_maker"));
    assert!(recovered_pool.contains(&"sol_xrp_late_confirm_taker"));
    assert!(recovered_pool.contains(&"kline_structure_edge_5m_maker"));
    assert!(recovered_pool.contains(&"elevated_vol_breakout_maker"));
}

#[test]
fn smart_route_ev_quality_suppresses_wide_spread_short_reversal_and_weak_momentum() {
    let mut g = SpotPanicGuard::default();
    let t0 = 1_700_000_000_000i64;
    // Steady upward trend (+5 bps over 60s, +1.5 bps over last 5s).
    g.on_spot("BTC", dec!(60000), t0);
    g.on_spot("BTC", dec!(60020), t0 + 55_000);
    let t1 = t0 + 60_000;
    g.on_spot("BTC", dec!(60030), t1);

    // Tight book (2c spread), non-reversing 5s, >= 2bps 60s -> ADMITTED (0.80..=0.85).
    assert!(
        g.blocks_smart_route_ev_quality(
            "BTC",
            "late_drift_5m_maker",
            true,
            dec!(0.84),
            Some(dec!(0.83)),
            Some(dec!(0.85)),
            90,
            t1,
        )
        .is_none()
    );
    assert!(
        g.blocks_smart_route_ev_quality(
            "BTC",
            "trend_pullback_5m_maker",
            true,
            dec!(0.82),
            Some(dec!(0.81)),
            Some(dec!(0.83)),
            90,
            t1,
        )
        .is_none()
    );

    // Asymmetric tail: generic strategies cap at 0.85 with >90s left, while
    // breakout/confirm specialists cap at DEFAULT_HIGH_VOL_MAX_ENTRY_PX (0.92)
    // with >90s left; inside <=90s TWAP lock-in, tail entries remain admitted.
    assert!(
        g.blocks_smart_route_ev_quality(
            "BTC",
            "btc_vol_breakout_5m_taker",
            true,
            dec!(0.86),
            Some(dec!(0.85)),
            Some(dec!(0.86)),
            120,
            t1,
        )
        .is_none(),
        "breakout specialist 0.86 <= 0.92 with 120s left is admitted"
    );
    let err_chop_tail = g
        .blocks_smart_route_ev_quality(
            "BTC",
            "btc_vol_breakout_5m_taker",
            true,
            dec!(0.94),
            Some(dec!(0.93)),
            Some(dec!(0.94)),
            120,
            t1,
        )
        .expect("breakout specialist > 0.93 with 120s left must be rejected");
    assert!(err_chop_tail.contains("smart_route_asymmetric_tail"));
    assert!(
        g.blocks_smart_route_ev_quality(
            "BTC",
            "btc_vol_breakout_5m_taker",
            true,
            dec!(0.93),
            Some(dec!(0.92)),
            Some(dec!(0.93)),
            40,
            t1,
        )
        .is_none(),
        "0.93 inside <= 90s terminal lock-in window remains admitted"
    );
    let err_tail = g
        .blocks_smart_route_ev_quality(
            "BTC",
            "late_drift_5m_maker",
            true,
            dec!(0.95),
            Some(dec!(0.94)),
            Some(dec!(0.96)),
            120,
            t1,
        )
        .expect("0.95 with 120s left must be rejected");
    assert!(err_tail.contains("smart_route_asymmetric_tail"));
    let err_ask_tail = g
        .blocks_smart_route_ev_quality(
            "BTC",
            "late_drift_5m_maker",
            true,
            dec!(0.92),
            Some(dec!(0.92)),
            Some(dec!(0.94)),
            120,
            t1,
        )
        .expect("live ask 0.94 with 120s left must not fall back to passive Maker");
    assert!(err_ask_tail.contains("smart_route_asymmetric_tail"));
    assert!(
        g.blocks_smart_route_ev_quality(
            "BTC",
            "late_drift_5m_maker",
            true,
            dec!(0.95),
            Some(dec!(0.94)),
            Some(dec!(0.96)),
            35,
            t1,
        )
        .is_none()
    );

    // 1. Wide spread (4c > 2c) -> REJECTED.
    let err_sp = g
        .blocks_smart_route_ev_quality(
            "BTC",
            "late_drift_5m_maker",
            true,
            dec!(0.89),
            Some(dec!(0.86)),
            Some(dec!(0.90)),
            90,
            t1,
        )
        .expect("wide spread >2c must be rejected");
    assert!(err_sp.contains("smart_route_wide_spread"));

    // 2. Active 5s spot reversal (-3 bps in last 5s) -> REJECTED for both Makers and Takers.
    let t2 = t1 + 4_000;
    g.on_spot("BTC", dec!(60012), t2);
    let err_rev = g
        .blocks_smart_route_ev_quality(
            "BTC",
            "late_drift_5m_maker",
            true,
            dec!(0.84),
            Some(dec!(0.83)),
            Some(dec!(0.85)),
            90,
            t2,
        )
        .expect("active 5s spot reversal must be rejected");
    assert!(err_rev.contains("smart_route_short_reversal"));
    let err_taker_rev = g
        .blocks_smart_route_ev_quality(
            "BTC",
            "btc_vol_breakout_5m_taker",
            true,
            dec!(0.84),
            Some(dec!(0.83)),
            Some(dec!(0.85)),
            90,
            t2,
        )
        .expect("active 5s spot reversal must also be rejected for directional Takers");
    assert!(err_taker_rev.contains("smart_route_short_reversal"));

    // 3. Severe 60s counter-trend crash (< -15 bps against trade direction) -> REJECTED.
    let t3 = t2 + 65_000;
    g.on_spot("ETH", dec!(3000.0), t3 - 60_000);
    g.on_spot("ETH", dec!(2993.5), t3 - 4_000);
    g.on_spot("ETH", dec!(2994.0), t3);
    let err_mom = g
        .blocks_smart_route_ev_quality(
            "ETH",
            "trend_pullback_5m_maker",
            true,
            dec!(0.84),
            Some(dec!(0.83)),
            Some(dec!(0.85)),
            90,
            t3,
        )
        .expect("severe 60s counter-trend crash < -15 bps must be rejected");
    assert!(err_mom.contains("smart_route_weak_momentum"));

    // Mid-round (< 0.80) makers and pair_* remain exempt.
    assert!(
        g.blocks_smart_route_ev_quality(
            "ETH",
            "reversion_fade_5m_maker",
            true,
            dec!(0.45),
            Some(dec!(0.40)),
            Some(dec!(0.46)),
            90,
            t3,
        )
        .is_none()
    );
}

#[test]
fn high_frequency_spot_stream_buckets_cleanly_without_freezing_rings() {
    let cfg = SpotPanicConfig {
        auto_route: true,
        ..Default::default()
    };
    let mut g = SpotPanicGuard::new(cfg);
    let t0 = 1_700_000_000_000i64;

    // Feed 20 Hz (50ms) BTC spot rising +15 bps over 10 seconds.
    for step in 0..=200 {
        let px = dec!(60000) + Decimal::from(step) * dec!(0.45); // +90 USD = +15 bps
        g.on_spot("BTC", px, t0 + step * 50);
    }
    let t_end = t0 + 10_000;
    let r5 = g
        .spot_return_bps("BTC", 5_000, t_end)
        .expect("20Hz stream must bucket into >=2 micro samples over 5s");
    assert!(
        r5 > 5.0 && r5 < 12.0,
        "expected ~7.5 bps 5s return under 20Hz stream, got {r5}"
    );
    let vol = g.micro_vol_180s_bps("BTC", t_end);
    assert!(
        vol > 12.0 && vol < 18.0,
        "expected ~15 bps 180s realized range under 20Hz stream, got {vol}"
    );
}

#[test]
fn market_pattern_recognition_classifies_all_microstructures_and_enforces_dwell() {
    let base_slot_ms = 1_700_000_100_000i64; // exact 300s boundary

    // 1. Trending: clean monotonic 4-coin rally (high ER >= 0.55 + 4/4 consensus)
    //    -> routes momentum/breakout/OBI specialists; suppresses squeeze/reversion/vacuum/exhaustion.
    let mut g_trend = SpotPanicGuard::default();
    for step in 0..=10 {
        let ts = base_slot_ms + step * 5_000;
        let k = Decimal::from(step);
        g_trend.on_spot("BTC", dec!(60000) + k * dec!(6), ts);
        g_trend.on_spot("ETH", dec!(3000) + k * dec!(0.3), ts);
        g_trend.on_spot("SOL", dec!(150) + k * dec!(0.015), ts);
        g_trend.on_spot("XRP", dec!(2.0) + k * dec!(0.0002), ts);
    }
    let t_trend = base_slot_ms + 50_000;
    g_trend.tick(t_trend);
    g_trend.tick(t_trend + 1_000);
    assert_eq!(g_trend.market_pattern(), MarketPattern::Trending);
    assert_eq!(g_trend.asset_regime("BTC").0, AssetSpotRegime::TrendClean);
    assert!(g_trend.take_pattern_changed());
    let trend_pool = g_trend.smart_route_target_pool(t_trend);
    assert!(!trend_pool.contains(&"early_impulse_5m_taker"));
    assert!(!trend_pool.contains(&"mined_panic_flight_winner_g1_1"));
    assert!(!trend_pool.contains(&"thin_book_spread_5m_maker"));
    assert!(trend_pool.contains(&"mid_band_impulse_5m_taker"));
    assert!(trend_pool.contains(&"btc_vol_breakout_5m_taker"));
    assert!(trend_pool.contains(&"elevated_vol_breakout_maker"));
    assert!(trend_pool.contains(&"kline_structure_edge_5m_maker"));
    assert!(trend_pool.contains(&"mid_reversion_5m_taker"));

    // 2. Defensive preemption: ChopWhipsaw on BTC (>=2 round-open flips + low ER < 0.35)
    //    preempts TrendClean on BTC immediately and tightens same-direction cap to 2,
    //    while keeping proven active strategies eligible and unaffected SOL calm.
    let chop_prices = [
        dec!(60000),
        dec!(60030),
        dec!(59970),
        dec!(60030),
        dec!(59970),
        dec!(60000),
    ];
    let mut t_chop = t_trend + 5_000;
    for px in chop_prices {
        t_chop += 2_000;
        g_trend.on_spot("BTC", px, t_chop);
    }
    g_trend.tick(t_chop);
    assert_eq!(g_trend.market_pattern(), MarketPattern::ChopWhipsaw);
    assert_eq!(g_trend.asset_regime("BTC").0, AssetSpotRegime::ChopWhipsaw);
    assert_eq!(g_trend.effective_same_direction_cap("BTC", 4), 1);
    assert!(
        g_trend
            .blocks_smart_route_v3_admission(
                "BTC",
                "mid_reversion_5m_taker",
                Some(strategy_logic::market_regime::Regime::Range),
            )
            .is_none(),
        "ChopWhipsaw on BTC must allow mid_reversion on BTC"
    );

    // 3. Divergence: global pattern telemetry still classifies cross-asset divergence.
    let mut g_div = SpotPanicGuard::default();
    let t_div0 = base_slot_ms;
    for step in 0..=6 {
        let ts = t_div0 + step * 5_000;
        let k = Decimal::from(step);
        g_div.on_spot("BTC", dec!(60000) + k * dec!(12), ts);
        g_div.on_spot("ETH", dec!(3000) - k * dec!(0.6), ts);
        g_div.on_spot("SOL", dec!(150) + k * dec!(0.03), ts);
        g_div.on_spot("XRP", dec!(2.0) - k * dec!(0.0004), ts);
    }
    let t_div = t_div0 + 30_000;
    g_div.tick(t_div);
    g_div.tick(t_div + 1_000);
    assert_eq!(g_div.market_pattern(), MarketPattern::Divergence);
    // Opposing ETH vs BTC prevents ETH from falsely entering TrendClean.
    assert_ne!(g_div.asset_regime("ETH").0, AssetSpotRegime::TrendClean);

    // 4. VolSqueeze: global telemetry classifies compression cleanly.
    let mut g_sq = SpotPanicGuard::default();
    let t_sq0 = base_slot_ms;
    g_sq.on_spot("BTC", dec!(60000), t_sq0);
    g_sq.on_spot("BTC", dec!(60100), t_sq0 + 20_000);
    g_sq.on_spot("BTC", dec!(60050), t_sq0 + 80_000);
    for step in 0..=8 {
        let ts = t_sq0 + 100_000 + step * 5_000;
        let px = if step % 2 == 0 {
            dec!(60050)
        } else {
            dec!(60055)
        };
        g_sq.on_spot("BTC", px, ts);
    }
    let t_sq = t_sq0 + 140_000;
    g_sq.tick(t_sq);
    g_sq.tick(t_sq + 1_000);
    assert_eq!(g_sq.market_pattern(), MarketPattern::VolSqueeze);
    let sq_pool = g_sq.smart_route_target_pool(t_sq);
    assert!(sq_pool.contains(&"btc_vol_breakout_5m_taker"));
    assert!(sq_pool.contains(&"kline_structure_edge_5m_maker"));
    assert!(!sq_pool.contains(&"mid_band_impulse_5m_taker"));
    assert!(!sq_pool.contains(&"early_impulse_5m_taker"));

    // 5. ThinBookStress / Per-Asset LiquidityStress: drained tokens on BTC halt
    //    ALL strategies on BTC.
    let mut g_thin = SpotPanicGuard::default();
    g_thin.on_spot("BTC", dec!(60000), base_slot_ms);
    for tok in ["tok-a", "tok-b"] {
        g_thin.register_token_asset(tok, "BTC");
        g_thin.on_book_bids(tok, &[(dec!(0.50), dec!(300))], base_slot_ms);
    }
    let t_thin = base_slot_ms + 25_000;
    g_thin.on_spot("BTC", dec!(60000), t_thin);
    for tok in ["tok-a", "tok-b"] {
        g_thin.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t_thin);
        g_thin.on_book_bids(tok, &[(dec!(0.48), dec!(20))], t_thin + 500);
    }
    g_thin.tick(t_thin + 600);
    assert_eq!(g_thin.level(), SpotPanicLevel::Normal);
    assert_eq!(g_thin.market_pattern(), MarketPattern::ThinBookStress);
    assert_eq!(
        g_thin.asset_regime("BTC").0,
        AssetSpotRegime::LiquidityStress
    );
    let snap = g_thin.market_pattern_snapshot(t_thin + 600);
    assert_eq!(snap.pattern, "thin_book_stress");
    assert_eq!(snap.metrics.drained_tokens, 2);
    let thin_pool = g_thin.smart_route_target_pool(t_thin + 600);
    assert!(
        thin_pool.is_empty(),
        "LiquidityStress on the sole tracked asset must pause all entries into a draining book: {thin_pool:?}"
    );
    assert!(
        g_thin
            .blocks_smart_route_v3_admission(
                "BTC",
                "btc_vol_breakout_5m_taker",
                Some(strategy_logic::market_regime::Regime::Range),
            )
            .is_some()
    );
}

#[test]
fn smart_route_l2_quality_gates_spread_depth_impact_and_adverse_obi() {
    let mut g = SpotPanicGuard::default();

    // Healthy L2 book: 2c spread, $50 bid depth, 0.5c impact, balanced OBI -> ADMITTED.
    assert!(
        g.blocks_smart_route_l2_quality(
            "late_drift_5m_maker",
            false,
            Some(dec!(0.50)),
            Some(dec!(0.52)),
            Some(dec!(50)),
            None,
            Some(dec!(0.10)),
        )
        .is_none()
    );

    // 1. Wide spread (5c > 4c) -> REJECTED.
    let err_sp = g
        .blocks_smart_route_l2_quality(
            "late_drift_5m_maker",
            false,
            Some(dec!(0.48)),
            Some(dec!(0.53)),
            Some(dec!(50)),
            None,
            Some(dec!(0.0)),
        )
        .expect("spread > 4c must be rejected");
    assert!(err_sp.contains("smart_route_l2_wide_spread"));

    // 2. Thin L2 bid depth ($10 < $15) -> REJECTED.
    let err_depth = g
        .blocks_smart_route_l2_quality(
            "late_drift_5m_maker",
            false,
            Some(dec!(0.50)),
            Some(dec!(0.52)),
            Some(dec!(10)),
            None,
            Some(dec!(0.0)),
        )
        .expect("thin L2 bid depth < $15 must be rejected");
    assert!(err_depth.contains("smart_route_l2_thin_bid_depth"));

    // 3. Taker VWAP impact (3c > 2c) -> REJECTED for Taker, ignored for Maker.
    let err_imp = g
        .blocks_smart_route_l2_quality(
            "btc_lead_lag_5m_taker",
            true,
            Some(dec!(0.50)),
            Some(dec!(0.52)),
            Some(dec!(50)),
            Some(dec!(0.03)),
            Some(dec!(0.0)),
        )
        .expect("taker impact > 2c must be rejected");
    assert!(err_imp.contains("smart_route_l2_excessive_impact"));
    assert!(
        g.blocks_smart_route_l2_quality(
            "late_drift_5m_maker",
            false,
            Some(dec!(0.50)),
            Some(dec!(0.52)),
            Some(dec!(50)),
            Some(dec!(0.03)),
            Some(dec!(0.0)),
        )
        .is_none()
    );

    // 4. Extreme top-3 sell-wall OBI (-0.85 <= -0.80) -> REJECTED for directional,
    //    EXEMPT for contrarian `reversion_fade_*`.
    let err_obi = g
        .blocks_smart_route_l2_quality(
            "late_drift_5m_maker",
            false,
            Some(dec!(0.50)),
            Some(dec!(0.52)),
            Some(dec!(50)),
            None,
            Some(dec!(-0.85)),
        )
        .expect("extreme adverse OBI <= -0.80 must be rejected");
    assert!(err_obi.contains("smart_route_l2_adverse_obi"));
    assert!(
        g.blocks_smart_route_l2_quality(
            "reversion_fade_5m_maker",
            false,
            Some(dec!(0.40)),
            Some(dec!(0.42)),
            Some(dec!(50)),
            None,
            Some(dec!(-0.85)),
        )
        .is_none(),
        "contrarian reversion_fade must be exempt from adverse OBI veto"
    );

    // 5. Exemptions: pair_*, passive_market_maker, atomic_batch, non-smart-routed legacy,
    //    auto_route = false, and strict high_conviction mode.
    for exempt in [
        "pair_passive_5m_maker",
        "passive_market_maker",
        "atomic_batch",
        "late_favorite",
    ] {
        assert!(
            g.blocks_smart_route_l2_quality(
                exempt,
                true,
                Some(dec!(0.40)),
                Some(dec!(0.50)),
                Some(dec!(2)),
                Some(dec!(0.05)),
                Some(dec!(-0.95)),
            )
            .is_none(),
            "{exempt} must be exempt from smart-route L2 quality gate"
        );
    }

    g.set_auto_route(false);
    assert!(
        g.blocks_smart_route_l2_quality(
            "late_drift_5m_maker",
            true,
            Some(dec!(0.40)),
            Some(dec!(0.50)),
            Some(dec!(2)),
            Some(dec!(0.05)),
            Some(dec!(-0.95)),
        )
        .is_none()
    );

    let g_hc = SpotPanicGuard::new(SpotPanicConfig::strict_high_conviction());
    assert!(
        g_hc.blocks_smart_route_l2_quality(
            "late_drift_5m_maker",
            true,
            Some(dec!(0.40)),
            Some(dec!(0.50)),
            Some(dec!(2)),
            Some(dec!(0.05)),
            Some(dec!(-0.95)),
        )
        .is_none()
    );
}

#[test]
fn smart_route_regime_signal_vetoes_whipsaw_and_zero_consensus_with_exemptions() {
    let mut g = SpotPanicGuard::new(SpotPanicConfig::default());
    let slot_sec = 300_i64;
    let slot = 5_666_667_i64;
    let t0 = slot * slot_sec * 1_000;

    // Seed round-open anchors for BTC, ETH, SOL at flat baseline.
    g.on_spot("BTC", dec!(100000), t0);
    g.on_spot("ETH", dec!(3000), t0);
    g.on_spot("SOL", dec!(200), t0);

    // 1. Healthy consensus: BTC +5 bps up -> 1/3 aligned, 0 flips -> allowed.
    g.on_spot("BTC", dec!(100050), t0 + 2_000);
    assert_eq!(
        g.blocks_smart_route_regime_signal(
            "BTC",
            "late_drift_5m_maker",
            true,
            slot,
            slot_sec,
            t0 + 2_000
        ),
        None
    );

    // 2. Zero consensus: BTC +5 bps up, asking for DOWN -> 0/3 aligned -> vetoed.
    assert!(
        g.blocks_smart_route_regime_signal(
            "BTC",
            "late_drift_5m_maker",
            false,
            slot,
            slot_sec,
            t0 + 2_000
        )
        .is_some_and(|r| r.contains("smart_route_zero_consensus"))
    );
    // Contrarian reversion_fade, passive_market_maker, and pair_passive stay exempt.
    assert_eq!(
        g.blocks_smart_route_regime_signal(
            "BTC",
            "reversion_fade_5m_maker",
            false,
            slot,
            slot_sec,
            t0 + 2_000
        ),
        None
    );
    assert_eq!(
        g.blocks_smart_route_regime_signal(
            "BTC",
            "passive_market_maker",
            false,
            slot,
            slot_sec,
            t0 + 2_000
        ),
        None
    );
    assert_eq!(
        g.blocks_smart_route_regime_signal(
            "BTC",
            "pair_passive_5m_maker",
            false,
            slot,
            slot_sec,
            t0 + 2_000
        ),
        None
    );

    // 3. Whipsaw chop: flip BTC across round open >= 3 times (>= 2 bps each).
    g.on_spot("BTC", dec!(99950), t0 + 4_000); // flip 1 (+ -> -)
    g.on_spot("BTC", dec!(100050), t0 + 6_000); // flip 2 (- -> +)
    g.on_spot("BTC", dec!(99950), t0 + 8_000); // flip 3 (+ -> -)
    assert!(
        g.blocks_smart_route_regime_signal(
            "BTC",
            "late_drift_5m_maker",
            true,
            slot,
            slot_sec,
            t0 + 8_000
        )
        .is_some_and(|r| r.contains("smart_route_whipsaw_chop"))
    );
    assert_eq!(
        g.blocks_smart_route_regime_signal(
            "BTC",
            "reversion_fade_5m_maker",
            true,
            slot,
            slot_sec,
            t0 + 8_000
        ),
        None
    );

    // 4. High-Conviction strict mode skips this gate.
    let mut g_hc = SpotPanicGuard::new(SpotPanicConfig::strict_high_conviction());
    g_hc.on_spot("BTC", dec!(100000), t0);
    g_hc.on_spot("ETH", dec!(3000), t0);
    g_hc.on_spot("SOL", dec!(200), t0);
    g_hc.on_spot("BTC", dec!(100050), t0 + 2_000);
    assert_eq!(
        g_hc.blocks_smart_route_regime_signal(
            "BTC",
            "late_drift_5m_maker",
            false,
            slot,
            slot_sec,
            t0 + 2_000
        ),
        None
    );

    // 5. Partial feed warmup (< 3 tracked assets) does not fire zero-consensus veto.
    let mut g_warm = SpotPanicGuard::new(SpotPanicConfig::default());
    g_warm.on_spot("BTC", dec!(100000), t0);
    g_warm.on_spot("ETH", dec!(3000), t0);
    g_warm.on_spot("BTC", dec!(100050), t0 + 2_000);
    assert_eq!(
        g_warm.blocks_smart_route_regime_signal(
            "BTC",
            "late_drift_5m_maker",
            false,
            slot,
            slot_sec,
            t0 + 2_000
        ),
        None
    );
}

#[test]
fn sibling_spot_against_bps_reports_only_siblings_with_signed_displacement() {
    let mut g = SpotPanicGuard::new(SpotPanicConfig::default());
    let slot_sec = 300;
    let t0 = 1_700_000_100_000_i64;
    let slot = (t0 / 1_000) / slot_sec;

    // Seed round opens for 4 coins.
    g.on_spot("XRP", dec!(2.00), t0);
    g.on_spot("BTC", dec!(100000), t0);
    g.on_spot("ETH", dec!(3000), t0);
    g.on_spot("SOL", dec!(200), t0);

    // Siblings drop -10 bps against an XRP Up position.
    let t1 = t0 + 15_000;
    g.on_spot("BTC", dec!(99900), t1); // -10 bps
    g.on_spot("ETH", dec!(2997), t1); // -10 bps
    g.on_spot("SOL", dec!(199.80), t1); // -10 bps

    let against = g.sibling_spot_against_bps("XRP", true, slot, slot_sec, t1);
    assert_eq!(against.len(), 3);
    for (asset, bps) in &against {
        assert_ne!(asset, "XRP");
        assert!(
            *bps >= 9.9,
            "{asset} expected ~10 bps against Up, got {bps}"
        );
    }

    // For an XRP Down position, the same drop is in our favor (negative against_bps).
    let in_favor = g.sibling_spot_against_bps("XRP", false, slot, slot_sec, t1);
    assert_eq!(in_favor.len(), 3);
    for (asset, bps) in &in_favor {
        assert!(
            *bps <= -9.9,
            "{asset} expected ~-10 bps against Down, got {bps}"
        );
    }
}

#[test]
fn causal_high_vol_routing_gate_routes_only_volatile_native_makers_at_30bps() {
    let mut g = SpotPanicGuard::default();
    let t0 = 1_700_000_100_000i64;

    // 1. Calm (~10 bps 180s range): active calm-range strategies remain eligible.
    g.on_spot("BTC", dec!(60000), t0);
    g.on_spot("BTC", dec!(60060), t0 + 20_000);
    g.tick(t0 + 20_000);
    let _ = g.take_pattern_changed();
    let calm_pool = g.smart_route_target_pool(t0 + 20_000);
    assert!(calm_pool.contains(&"btc_vol_breakout_5m_taker"));
    assert!(calm_pool.contains(&"kline_structure_edge_5m_maker"));
    assert!(calm_pool.contains(&"sol_xrp_late_confirm_taker"));
    assert!(!calm_pool.contains(&"early_impulse_5m_taker"));
    assert!(!calm_pool.contains(&"mid_band_impulse_5m_taker"));
    assert!(!calm_pool.contains(&"thin_book_spread_5m_maker"));

    // 2. Realized 180s range crosses >= 30 bps (35 bps move, still Normal macro regime):
    //    BTC enters HighVol + VolExpansion and routes ONLY high-vol / convex engines,
    //    suppressing Active-only engines while unlocking HighVol specialists.
    let t_hi = t0 + 40_000;
    g.on_spot("BTC", dec!(60210), t_hi);
    assert_eq!(g.level(), SpotPanicLevel::Normal);
    g.tick(t_hi);
    g.tick(t_hi + 1_000);
    assert!(
        g.take_pattern_changed(),
        "crossing >= 30 bps causal high-vol gate must raise pattern_changed"
    );
    let gated_pool = g.smart_route_target_pool(t_hi + 1_000);
    assert!(gated_pool.contains(&"elevated_vol_breakout_maker"));
    assert!(gated_pool.contains(&"elevated_mid_surge_5m_maker"));
    assert!(gated_pool.contains(&"volatile_shock_fade_5m_maker"));
    assert!(gated_pool.contains(&"btc_lead_alt_catchup_5m_taker"));
    assert!(gated_pool.contains(&"eth_major_lag_5m_maker"));
    assert!(!gated_pool.contains(&"late_lockin_5m_taker"));
    assert!(!gated_pool.contains(&"sol_xrp_late_confirm_taker"));
    assert!(!gated_pool.contains(&"mined_panic_flight_winner_g1_1"));
    assert_eq!(g.effective_same_direction_cap("BTC", 4), 2);
    assert_eq!(g.effective_same_direction_cap("BTC", 2), 2);

    // 3. Once the 180s window ages past the 60000/60060 prints and vol cools,
    //    the gate releases cleanly and restores calm strategies.
    let t_cool = t0 + 230_000;
    g.on_spot("BTC", dec!(60210), t_cool - 10_000);
    g.on_spot("BTC", dec!(60215), t_cool);
    g.tick(t_cool);
    g.tick(t_cool + 1_000);
    assert!(
        g.take_pattern_changed(),
        "cooling < 24 bps must raise pattern_changed to restore calm pool"
    );
    let restored_pool = g.smart_route_target_pool(t_cool + 1_000);
    assert!(!restored_pool.contains(&"early_impulse_5m_taker"));
    assert!(!restored_pool.contains(&"thin_book_spread_5m_maker"));
    assert!(restored_pool.contains(&"sol_xrp_late_confirm_taker"));
    assert!(restored_pool.contains(&"kline_structure_edge_5m_maker"));
}

#[test]
fn per_asset_isolation_prevents_altcoin_high_vol_or_chop_from_halting_calm_btc() {
    let mut g = SpotPanicGuard::default();
    g.set_soft_entry_filters_enabled(true);
    let t0 = 1_700_000_100_000i64;
    // BTC drifts calmly (+12 bps monotonic TrendClean, Active vol);
    // DOGE whipsaws wildly (+40 bps / -40 bps -> HighVol + ChopWhipsaw).
    for step in 0..=6 {
        let ts = t0 + step * 5_000;
        g.on_spot("BTC", dec!(60000) + Decimal::from(step * 12), ts);
        let doge_px = if step % 2 == 0 {
            dec!(0.2000)
        } else {
            dec!(0.2008) // +40 bps jump
        };
        g.on_spot("DOGE", doge_px, ts);
    }
    let t1 = t0 + 35_000;
    g.tick(t1);
    g.tick(t1 + 1_000);

    assert_eq!(g.asset_regime("BTC").0, AssetSpotRegime::TrendClean);
    assert_eq!(g.asset_regime("BTC").1, AssetVolTier::Active);
    assert_eq!(g.asset_regime("DOGE").0, AssetSpotRegime::ChopWhipsaw);
    assert_eq!(g.asset_regime("DOGE").1, AssetVolTier::HighVol);

    // Calm BTC still admits btc_vol_breakout on Range/TrendUp books with cap up to base!
    assert!(
        g.blocks_smart_route_v3_admission(
            "BTC",
            "btc_vol_breakout_5m_taker",
            Some(strategy_logic::market_regime::Regime::Range),
        )
        .is_none()
    );
    assert_eq!(g.effective_same_direction_cap("BTC", 4), 4);
    assert_eq!(g.effective_same_direction_cap("BTC", 2), 2);
    assert_eq!(g.effective_same_direction_cap("BTC", 10), 10);

    // Calm BTC keeps full base_cap while choppy/high-vol DOGE clamps to cap=1,
    // matching LiquidityStress/Shock defensive isolation.
    assert_eq!(g.effective_same_direction_cap("DOGE", 4), 1);
    assert_eq!(g.effective_same_direction_cap("DOGE", 10), 1);
    assert_eq!(crate::position::DEFAULT_MAX_SAME_DIRECTION_PER_ROUND, 2);
    assert_eq!(AssetSpotRegime::TrendClean.same_direction_round_cap(), 2);
    assert_eq!(AssetSpotRegime::CalmRange.same_direction_round_cap(), 2);
    assert_eq!(AssetSpotRegime::VolExpansion.same_direction_round_cap(), 2);
    assert_eq!(AssetSpotRegime::ChopWhipsaw.same_direction_round_cap(), 1);
    assert_eq!(
        AssetSpotRegime::LiquidityStress.same_direction_round_cap(),
        1
    );
    assert!(
        g.blocks_smart_route_v3_admission(
            "BTC",
            "btc_vol_breakout_5m_taker",
            Some(strategy_logic::market_regime::Regime::TrendDown),
        )
        .unwrap()
        .contains("smart_route_token_regime")
    );

    // Asset snapshots report both assets cleanly.
    let snaps = g.asset_regime_snapshots();
    assert_eq!(snaps.len(), 2);
    assert_eq!(snaps[0].asset, "BTC");
    assert_eq!(snaps[1].asset, "DOGE");
}

#[test]
fn resolved_tail_and_expiring_tokens_do_not_drop_confidence_to_unsure() {
    let mut g = SpotPanicGuard::default();
    let t0 = 1_700_000_000_000i64;
    let tail_toks = ["tok-tail-lo", "tok-tail-hi"];
    for tok in tail_toks {
        g.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t0);
    }
    let exp_tok = "tok-expiring";
    g.register_token_expiry(exp_tok, t0 + 40_000);
    g.on_book_bids(exp_tok, &[(dec!(0.50), dec!(300))], t0);

    let t1 = t0 + 25_000;
    g.on_spot("BTC", dec!(60000), t1);
    for tok in tail_toks {
        g.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t1);
    }
    g.on_book_bids(exp_tok, &[(dec!(0.50), dec!(300))], t1);

    // Losing tail drops to 0.03 and empties; winning tail rises to 0.97 and empties;
    // expiring token enters the pre-settlement expiry window and drains.
    g.on_book_bids("tok-tail-lo", &[(dec!(0.03), dec!(20))], t1 + 500);
    g.on_book_bids("tok-tail-lo", &[], t1 + 600);
    g.on_book_bids("tok-tail-hi", &[(dec!(0.97), dec!(20))], t1 + 500);
    g.on_book_bids("tok-expiring", &[(dec!(0.48), dec!(20))], t1 + 500);

    // Mild 0.8% 1m move alone would drop Normal confidence 95 - 12 = 83 (>= 60),
    // whereas falsely counting the 2 tail + 1 expiring drains (-30) would trip Unsure (53 < 60).
    g.on_spot("BTC", dec!(59520), t1 + 1_000);
    g.tick(t1 + 1_500);
    assert_eq!(g.level(), SpotPanicLevel::Normal);
    assert!(g.confidence_index(t1 + 1_500) >= 60);

    // Also verify an expiring mid-band token drained earlier is excluded from confidence penalty.
    let mut g2 = SpotPanicGuard::default();
    let mid_exp = ["tok-mexp-1", "tok-mexp-2"];
    for tok in mid_exp {
        g2.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t0);
    }
    g2.on_spot("BTC", dec!(60000), t1);
    for tok in mid_exp {
        g2.on_book_bids(tok, &[(dec!(0.50), dec!(300))], t1);
        g2.on_book_bids(tok, &[(dec!(0.48), dec!(20))], t1 + 500);
        g2.register_token_expiry(tok, t1 + 20_000);
    }
    g2.on_spot("BTC", dec!(59640), t1 + 1_000);
    g2.tick(t1 + 1_500);
    assert_eq!(g2.level(), SpotPanicLevel::Normal);
    assert!(g2.confidence_index(t1 + 1_500) >= 60);
}

#[test]
fn v3_admission_prunes_xrp_and_quarantines_non_btc_in_volatile_books() {
    let mut g = SpotPanicGuard::default();
    g.set_soft_entry_filters_enabled(true);
    assert!(
        g.blocks_smart_route_v3_admission(
            "XRP",
            "btc_vol_breakout_5m_taker",
            Some(strategy_logic::market_regime::Regime::Range),
        )
        .is_some(),
        "XRP must be pruned when legacy soft entry filters are enabled"
    );
    for asset in ["ETH", "SOL", "DOGE", "HYPE", "BNB"] {
        assert!(
            g.blocks_smart_route_v3_admission(
                asset,
                "btc_vol_breakout_5m_taker",
                Some(strategy_logic::market_regime::Regime::Volatile),
            )
            .is_some(),
            "non-BTC asset {asset} must be quarantined in Volatile token books"
        );
    }
    assert!(
        g.blocks_smart_route_v3_admission(
            "BTC",
            "btc_vol_breakout_5m_taker",
            Some(strategy_logic::market_regime::Regime::Volatile),
        )
        .is_none(),
        "BTC remains admitted in Volatile token books for volatile specialists"
    );
}

#[test]
fn thin_pipeline_default_bypasses_soft_filters_while_enforcing_hard_safety() {
    let g = SpotPanicGuard::default();
    assert!(
        !g.soft_entry_filters_enabled(),
        "two-layer thin pipeline must default soft_entry_filters_enabled to false"
    );
    // Normal/Range entries (including XRP and TrendDown books) pass kernel admission
    // so strategies own entry selectivity without duplicate soft-alpha vetoes.
    assert!(
        g.blocks_smart_route_v3_admission(
            "XRP",
            "mid_band_impulse_5m_taker",
            Some(strategy_logic::market_regime::Regime::Range),
        )
        .is_none()
    );
    assert!(
        g.blocks_smart_route_v3_admission(
            "BTC",
            "mid_band_impulse_5m_taker",
            Some(strategy_logic::market_regime::Regime::TrendDown),
        )
        .is_none()
    );
    // Hard safety: Volatile token book whipsaw still halts non-contrarian directional entries,
    // while contrarian fade strategies remain exempt.
    assert!(
        g.blocks_smart_route_v3_admission(
            "BTC",
            "mid_band_impulse_5m_taker",
            Some(strategy_logic::market_regime::Regime::Volatile),
        )
        .is_some_and(|r| r.contains("smart_route_volatile_book_halt"))
    );
    assert!(
        g.blocks_smart_route_v3_admission(
            "BTC",
            "volatile_shock_fade_5m_maker",
            Some(strategy_logic::market_regime::Regime::Volatile),
        )
        .is_none()
    );
    // Env opt-in re-enables legacy soft entry filters cleanly.
    let g_env = SpotPanicGuard::from_env_lookup(|k| match k {
        "BK_SMART_ROUTE_SOFT_FILTERS" => Some("1".into()),
        _ => None,
    });
    assert!(g_env.soft_entry_filters_enabled());
}
