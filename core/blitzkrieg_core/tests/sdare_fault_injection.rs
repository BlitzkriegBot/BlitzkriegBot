//! SDARE 1.0 — 15-Scenario Fault Injection & Safety Matrix (Phase 3 / P0-1..P0-3).
//!
//! Verifies all mandatory real-funds safety invariants across Layer 1
//! (`HardRiskKernel`), Layer 2 (`RiskDecision`), and Layer 3
//! (`ExitExecutionController`), with identical mode-agnostic execution across
//! Backtest, Dry, and Live.

use blitzkrieg_core::risk::hard_kernel::{
    AdaptiveControlMode, DecisionDisposition, HardRiskKernel, HardRiskSnapshot,
};
use blitzkrieg_core::sim::Book;
use blitzkrieg_core::unified_kernel::exit_audit::{
    ExitAuditEventKind, ExitAuditLogger, ExitTerminalStatus,
};
use blitzkrieg_core::unified_kernel::exit_controller::{
    ExitControllerAction, ExitControllerConfig, ExitControllerError, ExitExecutionController,
    ExitFillReport, ExitTriggerRequest,
};
use blitzkrieg_market_api::risk_decision::{
    ArbitratedRiskIntent, ExitRiskState, ExitUrgency, MarketStateRef, RecommendedAction,
    RiskDecision, RiskDecisionOrigin, RiskPriority, RiskReasonCode, ThesisHealthState,
};
use blitzkrieg_market_api::unified_execution::capabilities::{CapabilityState, VenueCapabilities};
use blitzkrieg_market_api::unified_execution::ids::RuleVersionId;
use blitzkrieg_market_api::unified_execution::negotiation::{
    CapabilityNegotiator, EffectiveCapabilitySnapshot,
};
use blitzkrieg_market_api::unified_execution::permissions::AccountPermissions;
use blitzkrieg_market_api::unified_execution::rules::{
    CapabilitySupport, FeeScheduleRule, FillReportRules, InstrumentTradingRules,
    OrderSubmissionRules, UnifiedOrderType,
};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::sync::Arc;

fn make_snapshot(
    partial_fill_supported: bool,
    min_order_size: Decimal,
    quantity_step: Decimal,
    credentials_verified: bool,
    expires_at_ms: Option<i64>,
) -> EffectiveCapabilitySnapshot {
    let mut caps = VenueCapabilities::from_legacy(
        "polymarket",
        "polymarket:caps:v1",
        CapabilitySupport::default(),
        false,
        false,
        true,
        true,
        true,
        true,
    );
    caps.order.partial_fill = if partial_fill_supported {
        CapabilityState::Supported
    } else {
        CapabilityState::Unsupported {
            reason: "venue_all_or_none_only".into(),
        }
    };
    let rules = InstrumentTradingRules {
        rule_version: RuleVersionId::new("poly-sdare-v1"),
        venue_id: "polymarket".into(),
        instrument_id: "tok-up".into(),
        effective_from_ms: 0,
        effective_until_ms: None,
        submission: OrderSubmissionRules {
            min_order_size,
            max_order_size: Some(dec!(10000)),
            quantity_step,
            price_tick: dec!(0.01),
            min_notional: None,
            supported_order_types: vec![UnifiedOrderType::LimitGtc, UnifiedOrderType::FillAndKill],
            reduce_only_allows_below_min_size: false,
            full_close_allows_dust_sweep: false,
        },
        fill_report: FillReportRules {
            min_fill_size: Some(dec!(0.01)),
            fill_quantity_step: None,
        },
        fee_rules: FeeScheduleRule {
            maker_fee_bps: Decimal::ZERO,
            taker_fee_bps: dec!(175),
            fee_curve_id: None,
        },
    };
    let mut perms = AccountPermissions::verified_spot_trading("acct-1", "polymarket", "perm:v1");
    perms.credentials_verified = credentials_verified;
    perms.expires_at_ms = expires_at_ms;
    CapabilityNegotiator::negotiate(Arc::new(caps), Arc::new(rules), Arc::new(perms), 10_000)
}

fn make_book(bids: Vec<(Decimal, Decimal)>, received_ms: i64) -> Book {
    Book {
        bids,
        asks: vec![(dec!(0.30), dec!(100))],
        received_ms,
        ..Default::default()
    }
}

fn make_trigger(qty: Decimal) -> ExitTriggerRequest {
    ExitTriggerRequest {
        exit_intent_id: "exit-sdare-001".into(),
        position_id: "pos-71".into(),
        account_id: "acct-1".into(),
        venue_id: "polymarket".into(),
        instrument_id: "tok-up".into(),
        trigger_reason: "HardFloorStop".into(),
        trigger_timestamp: 10_000,
        observed_price: dec!(0.25),
        requested_quantity: qty,
        decision_id: Some("dec-sdare-001".into()),
        audit_correlation_id: Some("corr-sdare-001".into()),
        decision_priority: Some(RiskPriority::P1MandatoryExitOrRiskReduction),
    }
}

fn sample_advisory(action: RecommendedAction, valid_until_ms: i64) -> RiskDecision {
    RiskDecision {
        decision_id: "dec-adv-001".into(),
        audit_correlation_id: "corr-adv-001".into(),
        account_id: "acct-1".into(),
        position_id: "pos-71".into(),
        strategy_id: "mid_band_impulse_5m_taker".into(),
        instrument_id: "tok-up".into(),
        origin: RiskDecisionOrigin::ThesisDeathDetector,
        market_state: MarketStateRef {
            regime: "trend_shock".into(),
            book_ts_ms: 10_000,
            input_snapshot_hash: "snap-hash-1".into(),
            data_complete: true,
            thesis_state: ThesisHealthState::ThesisDead,
        },
        model_version: "sdare-1.0".into(),
        observed_at_ms: 10_000,
        valid_until_ms,
        confidence: Some(dec!(0.85)),
        risk_score: dec!(0.90),
        alpha_decay_score: dec!(0.92),
        liquidity_score: dec!(0.40),
        expected_exit_cost: dec!(0.01),
        recommended_action: action,
        reason_codes: vec![RiskReasonCode::ThesisInvalidated],
    }
}

fn base_hard_snapshot() -> HardRiskSnapshot {
    HardRiskSnapshot {
        account_id: "acct-1".into(),
        position_id: "pos-71".into(),
        instrument_id: "tok-up".into(),
        ..Default::default()
    }
}

/// Fault 1: 71-share exit against 67.34 visible bid depth floors to whole-integer 67,
/// fills 67, and finishes the remaining 4 cleanly with full correlation audit.
#[test]
fn fault_01_71_shares_partial_depth_67_34_floors_to_67_and_completes_remaining_4() {
    let mut ctrl = ExitExecutionController::new(
        ExitControllerConfig::default(),
        ExitAuditLogger::tracing_only(),
    );
    let snap = make_snapshot(true, dec!(1), dec!(1), true, None);
    let book1 = make_book(vec![(dec!(0.25), dec!(67.34))], 10_000);

    let cmd1 = match ctrl
        .trigger_exit(make_trigger(dec!(71)), &book1, &snap, 10_000)
        .unwrap()
    {
        ExitControllerAction::SubmitOrder(c) => c,
        other => panic!("expected SubmitOrder, got {other:?}"),
    };
    assert_eq!(cmd1.quantity, dec!(67));
    assert_eq!(
        ctrl.plan("pos-71").unwrap().exit_risk_state,
        ExitRiskState::ExitPending
    );

    let book2 = make_book(vec![(dec!(0.25), dec!(10))], 10_100);
    let cmd2 = match ctrl
        .on_fill_report(
            ExitFillReport {
                position_id: "pos-71".into(),
                client_order_id: cmd1.client_order_id,
                venue_order_id: Some("vo-1".into()),
                trade_id: "tr-1".into(),
                fill_quantity: dec!(67),
                fill_price: dec!(0.25),
                ts_ms: 10_100,
                order_terminal: true,
            },
            &book2,
            &snap,
        )
        .unwrap()
    {
        ExitControllerAction::SubmitOrder(c) => c,
        other => panic!("expected SubmitOrder for remaining 4 shares, got {other:?}"),
    };
    assert_eq!(cmd2.quantity, dec!(4));
    assert_eq!(
        ctrl.plan("pos-71").unwrap().exit_risk_state,
        ExitRiskState::PartiallyExiting
    );

    let term = ctrl
        .on_fill_report(
            ExitFillReport {
                position_id: "pos-71".into(),
                client_order_id: cmd2.client_order_id,
                venue_order_id: Some("vo-2".into()),
                trade_id: "tr-2".into(),
                fill_quantity: dec!(4),
                fill_price: dec!(0.25),
                ts_ms: 10_200,
                order_terminal: true,
            },
            &book2,
            &snap,
        )
        .unwrap();
    assert_eq!(
        term,
        ExitControllerAction::Terminal {
            exit_intent_id: "exit-sdare-001".into(),
            status: ExitTerminalStatus::Completed,
            filled_quantity: dec!(71),
            remaining_quantity: dec!(0),
        }
    );
    assert_eq!(
        ctrl.plan("pos-71").unwrap().exit_risk_state,
        ExitRiskState::ExitCompleted
    );
    assert!(ctrl.open_exit_risk_exposures().is_empty());

    let records = ctrl.audit_logger().records_for_intent("exit-sdare-001");
    assert!(
        records
            .iter()
            .all(|r| r.decision_id.as_deref() == Some("dec-sdare-001")
                && r.audit_correlation_id.as_deref() == Some("corr-sdare-001")
                && r.decision_priority.as_deref() == Some("P1"))
    );
}

/// Fault 2: First partial fill fills 50 < 67 submitted; remaining 21 stays open risk exposure.
#[test]
fn fault_02_first_partial_fill_less_than_visible_depth_50_of_67() {
    let mut ctrl = ExitExecutionController::new(
        ExitControllerConfig::default(),
        ExitAuditLogger::tracing_only(),
    );
    let snap = make_snapshot(true, dec!(1), dec!(1), true, None);
    let book1 = make_book(vec![(dec!(0.25), dec!(67))], 10_000);

    let cmd1 = match ctrl
        .trigger_exit(make_trigger(dec!(71)), &book1, &snap, 10_000)
        .unwrap()
    {
        ExitControllerAction::SubmitOrder(c) => c,
        other => panic!("expected SubmitOrder, got {other:?}"),
    };
    assert_eq!(cmd1.quantity, dec!(67));

    let empty_book = make_book(vec![], 10_150);
    let act = ctrl
        .on_fill_report(
            ExitFillReport {
                position_id: "pos-71".into(),
                client_order_id: cmd1.client_order_id,
                venue_order_id: Some("vo-50".into()),
                trade_id: "tr-50".into(),
                fill_quantity: dec!(50),
                fill_price: dec!(0.25),
                ts_ms: 10_150,
                order_terminal: true,
            },
            &empty_book,
            &snap,
        )
        .unwrap();
    assert!(matches!(act, ExitControllerAction::Wait { .. }));
    let plan = ctrl.plan("pos-71").unwrap();
    assert_eq!(plan.filled_quantity, dec!(50));
    assert_eq!(plan.remaining_quantity, dec!(21));
    assert_eq!(plan.exit_risk_state, ExitRiskState::ExitBlocked);
    assert_eq!(ctrl.open_exit_risk_exposures().len(), 1);
}

/// Fault 3: Cancel vs Fill race never double-sells filled shares.
#[test]
fn fault_03_cancel_vs_fill_race_never_duplicates_sell() {
    let mut ctrl = ExitExecutionController::new(
        ExitControllerConfig {
            timeout_ms: 1_000,
            ..Default::default()
        },
        ExitAuditLogger::tracing_only(),
    );
    let snap = make_snapshot(true, dec!(1), dec!(1), true, None);
    let book = make_book(vec![(dec!(0.25), dec!(50))], 10_000);

    let cmd1 = match ctrl
        .trigger_exit(make_trigger(dec!(71)), &book, &snap, 10_000)
        .unwrap()
    {
        ExitControllerAction::SubmitOrder(c) => c,
        other => panic!("expected SubmitOrder, got {other:?}"),
    };
    assert!(matches!(
        ctrl.on_timeout_tick("pos-71", 11_200),
        ExitControllerAction::CancelOrder { .. }
    ));

    // Fill arrives before cancel ACK.
    ctrl.on_fill_report(
        ExitFillReport {
            position_id: "pos-71".into(),
            client_order_id: cmd1.client_order_id.clone(),
            venue_order_id: Some("vo-race".into()),
            trade_id: "tr-race".into(),
            fill_quantity: dec!(40),
            fill_price: dec!(0.25),
            ts_ms: 11_250,
            order_terminal: false,
        },
        &book,
        &snap,
    )
    .unwrap();

    // Cancel ACK releases lock and submits ONLY remaining 31 shares.
    let book2 = make_book(vec![(dec!(0.24), dec!(50))], 11_300);
    let cmd2 = match ctrl
        .on_cancel_ack("pos-71", &cmd1.client_order_id, &book2, &snap, 11_300)
        .unwrap()
    {
        ExitControllerAction::SubmitOrder(c) => c,
        other => panic!("expected SubmitOrder for 31 shares, got {other:?}"),
    };
    assert_eq!(cmd2.quantity, dec!(31));
}

/// Fault 4: Duplicate trade_id fill report is idempotent.
#[test]
fn fault_04_duplicate_trade_id_fill_report_is_idempotent() {
    let mut ctrl = ExitExecutionController::new(
        ExitControllerConfig::default(),
        ExitAuditLogger::tracing_only(),
    );
    let snap = make_snapshot(true, dec!(1), dec!(1), true, None);
    let book = make_book(vec![(dec!(0.25), dec!(40))], 10_000);

    let cmd1 = match ctrl
        .trigger_exit(make_trigger(dec!(71)), &book, &snap, 10_000)
        .unwrap()
    {
        ExitControllerAction::SubmitOrder(c) => c,
        other => panic!("expected SubmitOrder, got {other:?}"),
    };
    let fill = ExitFillReport {
        position_id: "pos-71".into(),
        client_order_id: cmd1.client_order_id,
        venue_order_id: Some("vo-dup".into()),
        trade_id: "tr-dup-99".into(),
        fill_quantity: dec!(25),
        fill_price: dec!(0.25),
        ts_ms: 10_100,
        order_terminal: false,
    };
    ctrl.on_fill_report(fill.clone(), &book, &snap).unwrap();
    ctrl.on_fill_report(fill, &book, &snap).unwrap();

    let plan = ctrl.plan("pos-71").unwrap();
    assert_eq!(plan.filled_quantity, dec!(25));
    assert_eq!(plan.remaining_quantity, dec!(46));
    assert_eq!(ctrl.quality_stats().duplicate_fills_ignored, 1);
}

/// Fault 5: Vanished orderbook transitions to ExitBlocked and recovers on book return.
#[test]
fn fault_05_vanished_orderbook_enters_exit_blocked_and_resumes_on_recovery() {
    let mut ctrl = ExitExecutionController::new(
        ExitControllerConfig::default(),
        ExitAuditLogger::tracing_only(),
    );
    let snap = make_snapshot(true, dec!(1), dec!(1), true, None);
    let empty = make_book(vec![], 10_000);

    let act1 = ctrl
        .trigger_exit(make_trigger(dec!(50)), &empty, &snap, 10_000)
        .unwrap();
    assert!(matches!(act1, ExitControllerAction::Wait { .. }));
    assert_eq!(
        ctrl.plan("pos-71").unwrap().exit_risk_state,
        ExitRiskState::ExitBlocked
    );
    assert_eq!(ctrl.open_exit_risk_exposures().len(), 1);

    let recovered = make_book(vec![(dec!(0.25), dec!(30))], 10_400);
    let cmd = match ctrl
        .on_book_update("pos-71", &recovered, &snap, 10_400)
        .unwrap()
    {
        ExitControllerAction::SubmitOrder(c) => c,
        other => panic!("expected SubmitOrder after recovery, got {other:?}"),
    };
    assert_eq!(cmd.quantity, dec!(30));
    assert_eq!(
        ctrl.plan("pos-71").unwrap().exit_risk_state,
        ExitRiskState::ExitPending
    );
}

/// Fault 6: Cancel ACK timeout transitions cleanly to ReconciliationRequired without duplicate orders.
#[test]
fn fault_06_cancel_ack_timeout_transitions_to_reconciliation_required_without_duplicate_order() {
    let mut ctrl = ExitExecutionController::new(
        ExitControllerConfig {
            timeout_ms: 1_000,
            ..Default::default()
        },
        ExitAuditLogger::tracing_only(),
    );
    let snap = make_snapshot(true, dec!(1), dec!(1), true, None);
    let book = make_book(vec![(dec!(0.25), dec!(50))], 10_000);

    ctrl.trigger_exit(make_trigger(dec!(50)), &book, &snap, 10_000)
        .unwrap();
    assert!(matches!(
        ctrl.on_timeout_tick("pos-71", 11_100),
        ExitControllerAction::CancelOrder { .. }
    ));

    // Second timeout without cancel ACK -> ReconciliationRequired, no duplicate submit.
    let term = ctrl.on_timeout_tick("pos-71", 12_200);
    assert_eq!(
        term,
        ExitControllerAction::Terminal {
            exit_intent_id: "exit-sdare-001".into(),
            status: ExitTerminalStatus::PendingReconciliation,
            filled_quantity: dec!(0),
            remaining_quantity: dec!(50),
        }
    );
    assert_eq!(
        ctrl.plan("pos-71").unwrap().exit_risk_state,
        ExitRiskState::ReconciliationRequired
    );
    assert_eq!(ctrl.open_exit_risk_exposures().len(), 1);
    assert!(
        ctrl.audit_logger()
            .records_for_intent("exit-sdare-001")
            .iter()
            .any(|r| r.event_kind == ExitAuditEventKind::AbortedForReconciliation)
    );
}

/// Fault 7: Unsupported partial_fill capability fails closed.
#[test]
fn fault_07_unsupported_partial_fill_capability_fails_closed() {
    let mut ctrl = ExitExecutionController::new(
        ExitControllerConfig::default(),
        ExitAuditLogger::tracing_only(),
    );
    let snap = make_snapshot(false, dec!(1), dec!(1), true, None);
    let book = make_book(vec![(dec!(0.25), dec!(50))], 10_000);

    let err = ctrl
        .trigger_exit(make_trigger(dec!(71)), &book, &snap, 10_000)
        .unwrap_err();
    assert!(matches!(err, ExitControllerError::CapabilityUnsupported(_)));
}

/// Fault 8: Unverified or expired account permissions fail closed.
#[test]
fn fault_08_unverified_or_expired_account_permissions_fail_closed() {
    let mut ctrl = ExitExecutionController::new(
        ExitControllerConfig::default(),
        ExitAuditLogger::tracing_only(),
    );
    let book = make_book(vec![(dec!(0.25), dec!(50))], 10_000);

    let unverified = make_snapshot(true, dec!(1), dec!(1), false, None);
    assert!(matches!(
        ctrl.trigger_exit(make_trigger(dec!(50)), &book, &unverified, 10_000),
        Err(ExitControllerError::PermissionsDenied(_))
    ));

    let expired = make_snapshot(true, dec!(1), dec!(1), true, Some(9_000));
    assert!(matches!(
        ctrl.trigger_exit(make_trigger(dec!(50)), &book, &expired, 10_000),
        Err(ExitControllerError::PermissionsDenied(_))
    ));
}

/// Fault 9: Remaining quantity < venue min_order_size never bypasses venue rule
/// and marks ReconciliationRequired so exposure is never silently dropped.
#[test]
fn fault_09_remaining_below_min_order_size_never_bypasses_venue_rule() {
    let mut ctrl = ExitExecutionController::new(
        ExitControllerConfig::default(),
        ExitAuditLogger::tracing_only(),
    );
    let snap = make_snapshot(true, dec!(5), dec!(1), true, None);
    let book = make_book(vec![(dec!(0.25), dec!(50))], 10_000);

    let act = ctrl
        .trigger_exit(make_trigger(dec!(3)), &book, &snap, 10_000)
        .unwrap();
    assert_eq!(
        act,
        ExitControllerAction::Terminal {
            exit_intent_id: "exit-sdare-001".into(),
            status: ExitTerminalStatus::Failed,
            filled_quantity: dec!(0),
            remaining_quantity: dec!(3),
        }
    );
    assert_eq!(
        ctrl.plan("pos-71").unwrap().exit_risk_state,
        ExitRiskState::ReconciliationRequired
    );
    assert_eq!(ctrl.open_exit_risk_exposures().len(), 1);
}

/// Fault 10: Venue rejection never marks exit completed; escalations exhaust into ExitBlocked.
#[test]
fn fault_10_single_venue_reject_never_marks_exit_completed_and_tracks_exit_blocked() {
    let mut ctrl = ExitExecutionController::new(
        ExitControllerConfig {
            max_escalations: 1,
            ..Default::default()
        },
        ExitAuditLogger::tracing_only(),
    );
    let snap = make_snapshot(true, dec!(1), dec!(1), true, None);
    let book = make_book(vec![(dec!(0.25), dec!(50))], 10_000);

    let cmd1 = match ctrl
        .trigger_exit(make_trigger(dec!(50)), &book, &snap, 10_000)
        .unwrap()
    {
        ExitControllerAction::SubmitOrder(c) => c,
        other => panic!("expected SubmitOrder, got {other:?}"),
    };

    // First reject reprices and retries (escalation 1 <= max_escalations 1).
    let cmd2 = match ctrl
        .on_order_rejected(
            "pos-71",
            &cmd1.client_order_id,
            "venue_rejected_liquidity",
            &book,
            &snap,
            10_100,
        )
        .unwrap()
    {
        ExitControllerAction::SubmitOrder(c) => c,
        other => panic!("expected repriced retry SubmitOrder, got {other:?}"),
    };

    // Second reject exhausts escalations -> Failed terminal status, but P0-3 state remains ExitBlocked!
    let term = ctrl
        .on_order_rejected(
            "pos-71",
            &cmd2.client_order_id,
            "venue_rejected_again",
            &book,
            &snap,
            10_200,
        )
        .unwrap();
    assert_eq!(
        term,
        ExitControllerAction::Terminal {
            exit_intent_id: "exit-sdare-001".into(),
            status: ExitTerminalStatus::Failed,
            filled_quantity: dec!(0),
            remaining_quantity: dec!(50),
        }
    );
    assert_eq!(
        ctrl.plan("pos-71").unwrap().exit_risk_state,
        ExitRiskState::ExitBlocked
    );
    assert_eq!(ctrl.open_exit_risk_exposures().len(), 1);
}

/// Fault 11: P0 KillSwitch and P1 HardFloorStop always outrank Shadow Hold.
#[test]
fn fault_11_p0_kill_switch_and_p1_hard_stop_always_outrank_shadow_hold() {
    let mut kernel = HardRiskKernel::default();
    let hold = sample_advisory(RecommendedAction::Hold, 12_000);

    let mut snap_p1 = base_hard_snapshot();
    snap_p1.hard_floor_stop_breached = true;
    let res_p1 = kernel.evaluate(&snap_p1, Some(hold.clone()), 11_000);
    assert_eq!(
        res_p1.audit.disposition,
        DecisionDisposition::HardCommandEnforced
    );
    assert_eq!(
        res_p1.audit.winning_priority,
        Some(RiskPriority::P1MandatoryExitOrRiskReduction)
    );
    assert!(matches!(
        res_p1.dispatch_intent,
        Some(ArbitratedRiskIntent::HardCommand(_))
    ));

    let mut snap_p0 = base_hard_snapshot();
    snap_p0.kill_switch_active = true;
    let res_p0 = kernel.evaluate(&snap_p0, Some(hold), 11_000);
    assert_eq!(
        res_p0.audit.disposition,
        DecisionDisposition::HardCommandEnforced
    );
    assert_eq!(
        res_p0.audit.winning_priority,
        Some(RiskPriority::P0KillSwitchOrHardRisk)
    );
}

/// Fault 12: Expired RiskDecision is rejected cleanly and never suppresses P1 hard stop.
#[test]
fn fault_12_expired_risk_decision_rejected_without_suppressing_p1_hard_stop() {
    let mut kernel = HardRiskKernel::default();
    let expired = sample_advisory(
        RecommendedAction::ExitPosition {
            urgency: ExitUrgency::Elevated,
        },
        10_500,
    );

    // Without hard stop -> rejected as expired.
    let res1 = kernel.evaluate(&base_hard_snapshot(), Some(expired.clone()), 11_000);
    assert!(res1.dispatch_intent.is_none());
    assert_eq!(res1.audit.disposition, DecisionDisposition::RejectedExpired);

    // With hard stop -> P1 still enforces deterministically.
    let mut snap = base_hard_snapshot();
    snap.hard_floor_stop_breached = true;
    let res2 = kernel.evaluate(&snap, Some(expired), 11_000);
    assert_eq!(
        res2.audit.disposition,
        DecisionDisposition::HardCommandEnforced
    );
    assert_eq!(
        res2.audit.winning_priority,
        Some(RiskPriority::P1MandatoryExitOrRiskReduction)
    );
}

/// Fault 13: Missing critical data with forged confidence is rejected fail-closed.
#[test]
fn fault_13_missing_critical_data_with_forged_confidence_rejected() {
    let mut kernel = HardRiskKernel::default();
    let mut forged = sample_advisory(
        RecommendedAction::ExitPosition {
            urgency: ExitUrgency::Elevated,
        },
        12_000,
    );
    forged.market_state.data_complete = false;
    forged.market_state.thesis_state = ThesisHealthState::Unknown;
    forged.confidence = Some(dec!(0.75));

    let res = kernel.evaluate(&base_hard_snapshot(), Some(forged), 11_000);
    assert!(res.dispatch_intent.is_none());
    assert_eq!(res.audit.disposition, DecisionDisposition::RejectedInvalid);
}

/// Fault 14: Fractional ReducePosition share quantity is rejected (integer-only invariant).
#[test]
fn fault_14_fractional_reduce_position_shares_rejected_integer_only_invariant() {
    let mut kernel = HardRiskKernel::default();
    let fractional = sample_advisory(
        RecommendedAction::ReducePosition {
            target_reduce_shares: dec!(17.5),
            urgency: ExitUrgency::Elevated,
        },
        12_000,
    );
    let res = kernel.evaluate(&base_hard_snapshot(), Some(fractional), 11_000);
    assert!(res.dispatch_intent.is_none());
    assert_eq!(res.audit.disposition, DecisionDisposition::RejectedInvalid);
}

/// Fault 15: Emergency Frozen / RolledBack modes suppress Layer 2 dispatch while preserving P1 hard stop.
#[test]
fn fault_15_frozen_and_rolled_back_emergency_modes_preserve_p1_hard_stop() {
    for mode in [AdaptiveControlMode::Frozen, AdaptiveControlMode::RolledBack] {
        let mut kernel = HardRiskKernel::new(mode);
        let advisory = sample_advisory(
            RecommendedAction::ExitPosition {
                urgency: ExitUrgency::Elevated,
            },
            12_000,
        );

        // Layer 2 advisory is audited only (not dispatched).
        let adv_res = kernel.evaluate(&base_hard_snapshot(), Some(advisory.clone()), 11_000);
        assert!(adv_res.dispatch_intent.is_none());
        assert_eq!(adv_res.audit.disposition, DecisionDisposition::AuditedOnly);

        // Layer 1 P1 hard stop STILL enforces deterministically.
        let mut hard_snap = base_hard_snapshot();
        hard_snap.hard_floor_stop_breached = true;
        let hard_res = kernel.evaluate(&hard_snap, Some(advisory), 11_000);
        assert_eq!(
            hard_res.audit.disposition,
            DecisionDisposition::HardCommandEnforced
        );
        assert!(matches!(
            hard_res.dispatch_intent,
            Some(ArbitratedRiskIntent::HardCommand(_))
        ));
    }
}
