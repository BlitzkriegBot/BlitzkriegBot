//! Equivalence and contract-isolation regression suite for the
//! Alpha Engine (smart routing & strategy entry/exit) vs.
//! Risk Engine (systemic risk limits, breakers & forced exits) split.

use blitzkrieg_core::engine_split::{
    EngineOrigin, ExitOrigin, ExitPriorityTier, classify_exit_priority, classify_stage3_rejection,
    compose_entry_size, infer_exit_origin_from_key, infer_exit_origin_from_reason,
    is_risk_baseline_knob,
};
use blitzkrieg_core::shadow_evolution::guard::{GuardError, validate_risk_baseline_isolation};
use rust_decimal_macros::dec;
use strategy_logic::params::StrategyParams;

#[test]
fn alpha_can_never_raise_risk_cap_and_sizing_stays_integer_non_negative() {
    for (alpha, risk, expected, expected_owner) in [
        (100, 25, 25, EngineOrigin::RiskEngine),
        (12, 40, 12, EngineOrigin::AlphaEngine),
        (30, 30, 30, EngineOrigin::AlphaEngine),
        (0, 50, 0, EngineOrigin::AlphaEngine),
        (50, 0, 0, EngineOrigin::RiskEngine),
        (-10, 20, 0, EngineOrigin::AlphaEngine),
        (20, -5, 0, EngineOrigin::RiskEngine),
    ] {
        let composed = compose_entry_size(alpha, risk);
        assert_eq!(composed.final_shares, expected);
        assert_eq!(composed.limiting_engine, expected_owner);
        assert!(composed.final_shares >= 0);
        assert!(composed.final_shares <= alpha.max(0));
        assert!(composed.final_shares <= risk.max(0));
    }
}

#[test]
fn stage3_dual_funnel_classification_never_masks_either_engine() {
    let alpha_cases = [
        "smart_route blocked: regime mismatch",
        "regime_gate denied strategy group",
        "strategy_disabled by alpha weight",
        "odds_gate rejected low signal quality",
        "alpha.entry_timing: late window",
    ];
    for msg in alpha_cases {
        let (origin, code) = classify_stage3_rejection(msg);
        assert_eq!(origin, EngineOrigin::AlphaEngine, "case: {msg}");
        assert!(code.starts_with("alpha."), "code: {code}");
    }

    let risk_cases = [
        "LossBreaker active",
        "global_kill engaged",
        "toxic flow detected",
        "cold_start cap reached",
        "A+B cost redline exceeded",
        "beta_exposure_cap exceeded",
        "max_order notional exceeded",
        "insufficient balance for order",
        "risk.heavy_tier: capped",
    ];
    for msg in risk_cases {
        let (origin, code) = classify_stage3_rejection(msg);
        assert_eq!(origin, EngineOrigin::RiskEngine, "case: {msg}");
        assert!(code.starts_with("risk."), "code: {code}");
    }
}

#[test]
fn risk_exits_strictly_preempt_alpha_exits_across_all_priority_tiers() {
    let risk_p0 = [
        "risk.exit.hard_floor",
        "risk.exit.emergency_unwind",
        "risk.exit.kill_switch",
        "risk.exit.account_freeze",
        "risk.exit.loss_breaker",
        "risk.exit.toxic_flow",
        "risk.exit.residual_cleanup",
    ];
    let risk_p1 = [
        "risk.exit.stop_loss",
        "risk.exit.protective_hedge",
        "risk.exit.counter_consensus",
    ];
    let alpha_p2 = ["alpha.exit.thesis_death", "alpha.exit.near_expiry"];
    let alpha_p3 = [
        "alpha.exit.take_profit",
        "alpha.exit.trailing_stop",
        "alpha.exit.profit_exit",
    ];

    for code in risk_p0 {
        assert_eq!(
            classify_exit_priority(ExitOrigin::RiskSystemicExit, code),
            ExitPriorityTier::P0HardRisk
        );
    }
    for code in risk_p1 {
        assert_eq!(
            classify_exit_priority(ExitOrigin::RiskSystemicExit, code),
            ExitPriorityTier::P1SystemicRisk
        );
    }
    for code in alpha_p2 {
        assert_eq!(
            classify_exit_priority(ExitOrigin::AlphaStrategyExit, code),
            ExitPriorityTier::P2AlphaDefensive
        );
    }
    for code in alpha_p3 {
        assert_eq!(
            classify_exit_priority(ExitOrigin::AlphaStrategyExit, code),
            ExitPriorityTier::P3AlphaProfit
        );
    }
    assert!(ExitPriorityTier::P0HardRisk < ExitPriorityTier::P1SystemicRisk);
    assert!(ExitPriorityTier::P1SystemicRisk < ExitPriorityTier::P2AlphaDefensive);
    assert!(ExitPriorityTier::P2AlphaDefensive < ExitPriorityTier::P3AlphaProfit);
}

#[test]
fn exit_origin_inference_never_misattributes_hard_risk_exits_to_alpha() {
    for reason in [
        "hard_floor_stop_loss",
        "protective_hedge_exit",
        "counter_consensus_stop",
        "emergency_freeze",
        "residual_cleanup",
        "toxic_flow_breaker",
        "kill_switch_unwind",
    ] {
        assert_eq!(
            infer_exit_origin_from_reason(reason),
            ExitOrigin::RiskSystemicExit,
            "reason: {reason}"
        );
        assert_eq!(
            infer_exit_origin_from_key(&format!("exit:{reason}:BTC:1")),
            ExitOrigin::RiskSystemicExit
        );
    }

    for reason in [
        "take_profit_target",
        "thesis_death_exit",
        "near_expiry_unwind",
        "alpha.exit.ev_tp",
    ] {
        assert_eq!(
            infer_exit_origin_from_reason(reason),
            ExitOrigin::AlphaStrategyExit,
            "reason: {reason}"
        );
    }
}

#[test]
fn alpha_shadow_evolution_cannot_modify_any_risk_baseline_knob() {
    let forbidden_risk_knobs = [
        "hard_stop_loss_pct",
        "stop_loss_pct",
        "max_consecutive_losses",
        "max_daily_loss_usd",
        "max_order_notional",
        "max_position_shares",
        "ab_cost_redline",
        "cold_start_cap",
        "loss_breaker_threshold",
        "heavy_tier_ratio",
        "beta_exposure_cap",
        "toxic_flow_threshold",
        "kill_switch_enabled",
        "account_freeze_usd",
        "drawdown_limit_pct",
    ];
    for knob in forbidden_risk_knobs {
        assert!(is_risk_baseline_knob(knob), "must classify {knob} as risk");
        let mut params = StrategyParams::new();
        params.set(knob, dec!(0.50));
        assert!(
            matches!(
                validate_risk_baseline_isolation(&params),
                Err(GuardError::ImmutableViolation { ref field, .. }) if field == knob
            ),
            "shadow evolution must reject risk baseline knob: {knob}"
        );
    }

    let mut clean_alpha = StrategyParams::new();
    clean_alpha.set("trendMaxEntryPrice", dec!(0.45));
    clean_alpha.set("entry_odds_floor", dec!(0.52));
    clean_alpha.set("target_tp_bps", dec!(35));
    clean_alpha.set("thesis_decay_sec", dec!(90));
    assert!(validate_risk_baseline_isolation(&clean_alpha).is_ok());
}
