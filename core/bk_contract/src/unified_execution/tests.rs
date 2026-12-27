use super::*;
use crate::plugin::BoxFuture;
use crate::types::{CoreError, CoreErrorCode, OrderStatus, Side};
use rust_decimal::Decimal;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).expect("valid decimal literal")
}

fn sample_rules(now_ms: i64) -> InstrumentTradingRules {
    InstrumentTradingRules {
        venue_id: "test_venue".to_string(),
        instrument_id: "inst-1".to_string(),
        rule_version: RuleVersionId::new("v1"),
        effective_from_ms: now_ms - 10_000,
        effective_until_ms: Some(now_ms + 60_000),
        submission: OrderSubmissionRules {
            min_order_size: dec("5"),
            max_order_size: Some(dec("1000")),
            quantity_step: dec("1"),
            price_tick: dec("0.01"),
            min_notional: Some(dec("1.00")),
            supported_order_types: vec![
                UnifiedOrderType::LimitPostOnly,
                UnifiedOrderType::FillAndKill,
                UnifiedOrderType::FillOrKill,
            ],
            reduce_only_allows_below_min_size: false,
            full_close_allows_dust_sweep: false,
        },
        fill_report: FillReportRules {
            // Decoupled from min_order_size (5): legal 1-share partial fills are valid.
            min_fill_size: Some(dec("1")),
            fill_quantity_step: Some(dec("1")),
        },
        fee_rules: FeeScheduleRule {
            maker_fee_bps: dec("0"),
            taker_fee_bps: dec("175"),
            fee_curve_id: Some("test_curve".to_string()),
        },
    }
}

fn submitted_order(qty: &str) -> UnifiedOrderMachine {
    let mut m = UnifiedOrderMachine::new(NewUnifiedOrder {
        client_order_id: ClientOrderId::new("cid-1"),
        account_id: "acct-1".to_string(),
        instrument_id: "inst-1".to_string(),
        side: Side::Buy,
        limit_price: dec("0.55"),
        order_qty: dec(qty),
        rule_version: RuleVersionId::new("v1"),
        now_ms: 1_000,
    });
    m.mark_validated(1_001).unwrap();
    m.mark_reserved(1_002).unwrap();
    m.mark_submitted(1_003).unwrap();
    m
}

fn report(seq: u64, ts_ms: i64, kind: ExecutionReportKind) -> ExecutionReport {
    ExecutionReport {
        seq,
        venue_id: "test_venue".to_string(),
        account_id: "acct-1".to_string(),
        client_order_id: ClientOrderId::new("cid-1"),
        ts_ms,
        kind,
    }
}

#[test]
fn happy_path_lifecycle_enforces_strict_pre_submit_order() {
    let mut m = UnifiedOrderMachine::new(NewUnifiedOrder {
        client_order_id: ClientOrderId::new("cid-happy"),
        account_id: "acct-1".to_string(),
        instrument_id: "inst-1".to_string(),
        side: Side::Buy,
        limit_price: dec("0.50"),
        order_qty: dec("10"),
        rule_version: RuleVersionId::new("v1"),
        now_ms: 1_000,
    });
    assert_eq!(m.state, UnifiedOrderState::Created);
    assert!(!m.state.holds_reservation());
    // Skipping Validated -> Reserved must fail.
    assert!(m.mark_reserved(1_001).is_err());

    m.mark_validated(1_001).unwrap();
    m.mark_reserved(1_002).unwrap();
    assert!(m.state.holds_reservation());
    m.mark_submitted(1_003).unwrap();

    let ack = ExecutionReport {
        seq: 1,
        venue_id: "test_venue".to_string(),
        account_id: "acct-1".to_string(),
        client_order_id: ClientOrderId::new("cid-happy"),
        ts_ms: 1_010,
        kind: ExecutionReportKind::Acknowledged {
            venue_order_id: ExternalOrderId::new("vid-1"),
        },
    };
    let eff = m.apply_report(&ack, None).unwrap();
    assert_eq!(m.state, UnifiedOrderState::Acknowledged);
    assert_eq!(m.venue_order_id, Some(ExternalOrderId::new("vid-1")));
    assert!(eff.accounting_delta.is_none());

    let pfill = ExecutionReport {
        seq: 2,
        ts_ms: 1_020,
        kind: ExecutionReportKind::PartialFill {
            execution_id: ExecutionId::new("ex-1"),
            venue_order_id: Some(ExternalOrderId::new("vid-1")),
            fill_qty: dec("4"),
            fill_price: dec("0.50"),
            fee_usd: dec("0"),
            is_maker: true,
        },
        ..ack.clone()
    };
    let eff = m.apply_report(&pfill, Some(&sample_rules(1_020))).unwrap();
    assert_eq!(m.state, UnifiedOrderState::PartiallyFilled);
    assert_eq!(m.filled_qty, dec("4"));
    assert_eq!(m.remaining_qty(), dec("6"));
    assert_eq!(eff.accounting_delta.unwrap().fill_qty, dec("4"));
    assert!(eff.anomalies.is_empty());

    let fill = ExecutionReport {
        seq: 3,
        ts_ms: 1_030,
        kind: ExecutionReportKind::Fill {
            execution_id: ExecutionId::new("ex-2"),
            venue_order_id: Some(ExternalOrderId::new("vid-1")),
            fill_qty: dec("6"),
            fill_price: dec("0.50"),
            fee_usd: dec("0"),
            is_maker: true,
        },
        ..ack
    };
    let eff = m.apply_report(&fill, Some(&sample_rules(1_030))).unwrap();
    assert_eq!(m.state, UnifiedOrderState::Filled);
    assert!(m.state.is_terminal());
    assert_eq!(m.filled_qty, dec("10"));
    assert_eq!(m.remaining_qty(), Decimal::ZERO);
    assert_eq!(eff.accounting_delta.unwrap().fill_qty, dec("6"));
}

#[test]
fn p0_a_fill_before_ack_and_late_ack_do_not_revert_state() {
    let mut m = submitted_order("10");
    let rules = sample_rules(2_000);

    // PartialFill arrives BEFORE Ack.
    let eff = m
        .apply_report(
            &report(
                2,
                2_000,
                ExecutionReportKind::PartialFill {
                    execution_id: ExecutionId::new("ex-early"),
                    venue_order_id: Some(ExternalOrderId::new("vid-9")),
                    fill_qty: dec("3"),
                    fill_price: dec("0.55"),
                    fee_usd: dec("0.01"),
                    is_maker: false,
                },
            ),
            Some(&rules),
        )
        .unwrap();
    assert_eq!(m.state, UnifiedOrderState::PartiallyFilled);
    assert_eq!(m.venue_order_id, Some(ExternalOrderId::new("vid-9")));
    assert_eq!(eff.accounting_delta.unwrap().fill_qty, dec("3"));

    // Late Ack arrives out of order: must NOT revert PartiallyFilled -> Acknowledged.
    let ack_eff = m
        .apply_report(
            &report(
                1,
                1_990,
                ExecutionReportKind::Acknowledged {
                    venue_order_id: ExternalOrderId::new("vid-9"),
                },
            ),
            Some(&rules),
        )
        .unwrap();
    assert_eq!(m.state, UnifiedOrderState::PartiallyFilled);
    assert!(
        ack_eff
            .anomalies
            .contains(&VenueAnomalyKind::OutOfOrderReport)
    );
    assert!(ack_eff.accounting_delta.is_none());
}

#[test]
fn p0_a_cancel_pending_race_with_partial_fill_releases_only_unfilled_reserve() {
    let mut m = submitted_order("10");
    let rules = sample_rules(2_000);
    m.apply_report(
        &report(
            1,
            2_000,
            ExecutionReportKind::Acknowledged {
                venue_order_id: ExternalOrderId::new("vid-c"),
            },
        ),
        Some(&rules),
    )
    .unwrap();

    // Request cancel: MUST NOT release reserved funds yet.
    let cancel_req_eff = m.request_cancel(2_010).unwrap();
    assert_eq!(m.state, UnifiedOrderState::CancelPending);
    assert!(m.state.holds_reservation());
    assert_eq!(cancel_req_eff.release_remaining_reserve_qty, Decimal::ZERO);

    // Partial fill arrives while cancel is in flight.
    let fill_eff = m
        .apply_report(
            &report(
                2,
                2_020,
                ExecutionReportKind::PartialFill {
                    execution_id: ExecutionId::new("ex-race"),
                    venue_order_id: Some(ExternalOrderId::new("vid-c")),
                    fill_qty: dec("4"),
                    fill_price: dec("0.55"),
                    fee_usd: dec("0"),
                    is_maker: true,
                },
            ),
            Some(&rules),
        )
        .unwrap();
    assert_eq!(m.state, UnifiedOrderState::CancelPending);
    assert_eq!(m.filled_qty, dec("4"));
    assert_eq!(fill_eff.accounting_delta.unwrap().fill_qty, dec("4"));

    // CancelCommandAck confirms cancellation: releases ONLY remaining 6 shares.
    let ack_eff = m
        .apply_report(
            &report(
                3,
                2_030,
                ExecutionReportKind::CancelCommandAcknowledged {
                    venue_order_id: Some(ExternalOrderId::new("vid-c")),
                    reason: "user_cancel".to_string(),
                },
            ),
            Some(&rules),
        )
        .unwrap();
    assert_eq!(m.state, UnifiedOrderState::Cancelled);
    assert_eq!(ack_eff.release_remaining_reserve_qty, dec("6"));
}

#[test]
fn p0_a_cancel_ack_before_late_fill_preserves_real_fill_fact() {
    let mut m = submitted_order("10");
    let rules = sample_rules(2_000);
    m.request_cancel(2_005).unwrap();
    m.apply_report(
        &report(
            1,
            2_010,
            ExecutionReportKind::CancelCommandAcknowledged {
                venue_order_id: Some(ExternalOrderId::new("vid-late")),
                reason: "cancelled".to_string(),
            },
        ),
        Some(&rules),
    )
    .unwrap();
    assert_eq!(m.state, UnifiedOrderState::Cancelled);

    // Late fill arrives AFTER CancelCommandAck: MUST be booked, NEVER discarded.
    let late_eff = m
        .apply_report(
            &report(
                2,
                2_020,
                ExecutionReportKind::PartialFill {
                    execution_id: ExecutionId::new("ex-late-1"),
                    venue_order_id: Some(ExternalOrderId::new("vid-late")),
                    fill_qty: dec("2"),
                    fill_price: dec("0.55"),
                    fee_usd: dec("0"),
                    is_maker: true,
                },
            ),
            Some(&rules),
        )
        .unwrap();
    let delta = late_eff
        .accounting_delta
        .expect("late fill must emit accounting delta");
    assert_eq!(delta.fill_qty, dec("2"));
    assert!(delta.is_late_fill);
    assert!(
        late_eff
            .anomalies
            .contains(&VenueAnomalyKind::LateFillAfterTerminal)
    );
    assert!(late_eff.block_new_risk);
    assert!(late_eff.trigger_reconciliation);
    assert_eq!(m.filled_qty, dec("2"));
}

#[test]
fn p0_a_duplicate_execution_id_and_reconnect_replay_are_idempotent() {
    let mut m = submitted_order("10");
    let rules = sample_rules(2_000);
    let fill_rep = report(
        1,
        2_000,
        ExecutionReportKind::PartialFill {
            execution_id: ExecutionId::new("ex-dup"),
            venue_order_id: Some(ExternalOrderId::new("vid-d")),
            fill_qty: dec("5"),
            fill_price: dec("0.55"),
            fee_usd: dec("0"),
            is_maker: true,
        },
    );

    let first = m.apply_report(&fill_rep, Some(&rules)).unwrap();
    assert!(!first.duplicate_ignored);
    assert_eq!(first.accounting_delta.unwrap().fill_qty, dec("5"));

    // Replay the exact same execution_id after reconnect.
    let second = m.apply_report(&fill_rep, Some(&rules)).unwrap();
    assert!(second.duplicate_ignored);
    assert!(second.accounting_delta.is_none());
    assert_eq!(m.filled_qty, dec("5"));
}

#[test]
fn overfill_and_illegal_precision_fills_are_recorded_and_flagged() {
    let mut m = submitted_order("5");
    let rules = sample_rules(2_000);

    // Real venue reports 6.25 shares on a 5-share order (both overfill & illegal precision).
    let eff = m
        .apply_report(
            &report(
                1,
                2_000,
                ExecutionReportKind::Fill {
                    execution_id: ExecutionId::new("ex-weird"),
                    venue_order_id: Some(ExternalOrderId::new("vid-w")),
                    fill_qty: dec("6.25"),
                    fill_price: dec("0.52"),
                    fee_usd: dec("0.05"),
                    is_maker: false,
                },
            ),
            Some(&rules),
        )
        .unwrap();
    let delta = eff.accounting_delta.expect("must record real venue fill");
    assert_eq!(delta.fill_qty, dec("6.25"));
    assert!(delta.is_overfill);
    assert!(eff.anomalies.contains(&VenueAnomalyKind::Overfill));
    assert!(
        eff.anomalies
            .contains(&VenueAnomalyKind::IllegalPrecisionFill)
    );
    assert!(eff.block_new_risk);
    assert!(eff.trigger_reconciliation);
    assert_eq!(m.filled_qty, dec("6.25"));
}

#[test]
fn place_timeout_enters_reconciliation_required_without_releasing_reserve() {
    let mut m = submitted_order("10");
    let eff = m
        .apply_report(
            &report(
                1,
                2_000,
                ExecutionReportKind::PlaceTimeoutUnknown {
                    reason: "gateway timeout".to_string(),
                },
            ),
            None,
        )
        .unwrap();
    assert_eq!(m.state, UnifiedOrderState::ReconciliationRequired);
    assert!(m.state.holds_reservation());
    assert_eq!(eff.release_remaining_reserve_qty, Decimal::ZERO);
    assert!(eff.trigger_reconciliation);
}

#[test]
fn instrument_rules_validation_respects_semantics_and_decouples_fill_min() {
    let now = 5_000;
    let rules = sample_rules(now);

    // Missing or expired rules fail closed.
    assert_eq!(
        validate_and_normalize_order(
            None,
            UnifiedOrderType::LimitPostOnly,
            dec("0.50"),
            dec("10"),
            OrderSemantic::Open,
            now
        ),
        Err(RuleValidationError::MissingRules)
    );
    assert!(matches!(
        validate_and_normalize_order(
            Some(&rules),
            UnifiedOrderType::LimitPostOnly,
            dec("0.50"),
            dec("10"),
            OrderSemantic::Open,
            now + 100_000
        ),
        Err(RuleValidationError::RulesNotActive { .. })
    ));

    // Floor-only normalization: 12.9 -> 12 (never rounds up to 13).
    let ok = validate_and_normalize_order(
        Some(&rules),
        UnifiedOrderType::LimitPostOnly,
        dec("0.50"),
        dec("12.9"),
        OrderSemantic::Open,
        now,
    )
    .unwrap();
    assert_eq!(ok.normalized_qty, dec("12"));
    assert!(ok.was_floored);
    assert_eq!(ok.rule_version, RuleVersionId::new("v1"));

    // Below min_order_size (4.9 -> 4 < 5): rejected, never rounded up to 5.
    assert!(matches!(
        validate_and_normalize_order(
            Some(&rules),
            UnifiedOrderType::LimitPostOnly,
            dec("0.50"),
            dec("4.9"),
            OrderSemantic::Open,
            now
        ),
        Err(RuleValidationError::BelowMinOrderSize { .. })
    ));

    // ReduceOnly cannot exceed current_position_qty.
    assert!(matches!(
        validate_and_normalize_order(
            Some(&rules),
            UnifiedOrderType::FillAndKill,
            dec("0.50"),
            dec("8"),
            OrderSemantic::ReduceOnly {
                current_position_qty: dec("6")
            },
            now
        ),
        Err(RuleValidationError::WouldIncreasePosition { .. })
    ));

    // Partial fill of 1 share satisfies FillReportRules even though min_order_size == 5.
    assert!(rules.fill_qty_matches_report_rules(dec("1")));
    assert!(!rules.fill_qty_matches_report_rules(dec("0.0035")));
}

#[test]
fn dust_quarantine_preserves_non_zero_holdings_and_cost_basis() {
    let rec = DustQuarantineRecord {
        account_id: "acct-1".to_string(),
        venue_id: "test_venue".to_string(),
        instrument_id: "inst-1".to_string(),
        original_qty: dec("0.0035"),
        original_cost_usd: dec("0.0017"),
        rule_version: RuleVersionId::new("v1"),
        quarantined_at_ms: 9_000,
        status: DustQuarantineStatus::Quarantined,
    };
    assert_eq!(rec.original_qty, dec("0.0035"));
    assert_eq!(rec.original_cost_usd, dec("0.0017"));
    assert_ne!(rec.display_qty_non_zero(), "0");
    assert_eq!(rec.display_qty_non_zero(), "0.0035");
}

#[test]
fn p0_b_crash_window_wal_directives_are_deterministic() {
    let base = ReservationWalRecord {
        client_order_id: ClientOrderId::new("cid-wal"),
        account_id: "acct-1".to_string(),
        rule_version: RuleVersionId::new("v1"),
        reserved_notional_usd: dec("5.50"),
        phase: PersistencePhase::ReservationCommitted,
        ts_ms: 1_000,
    };
    assert_eq!(
        base.recovery_directive(),
        CrashRecoveryDirective::SafeReleaseUnpostedReservation
    );

    let dispatched = ReservationWalRecord {
        phase: PersistencePhase::SubmissionDispatched,
        ..base.clone()
    };
    assert_eq!(
        dispatched.recovery_directive(),
        CrashRecoveryDirective::HoldReserveAndReconcileVenue
    );

    let settled = ReservationWalRecord {
        phase: PersistencePhase::TerminalSettled,
        ..base
    };
    assert_eq!(
        settled.recovery_directive(),
        CrashRecoveryDirective::NoOpTerminal
    );
}

#[test]
fn p0_c_balance_divergence_blocks_new_risk_without_overwriting_ledger() {
    let core = CoreLedgerSnapshot {
        account_id: "acct-1".to_string(),
        available_usd: dec("90.00"),
        reserved_usd: dec("10.00"),
        total_cash_usd: dec("100.00"),
        ts_ms: 1_000,
    };
    let aligned_venue = VenueBalanceSnapshot {
        venue_id: "test_venue".to_string(),
        account_id: "acct-1".to_string(),
        venue_available_usd: dec("90.00"),
        venue_locked_usd: dec("10.00"),
        venue_total_usd: dec("100.005"),
        observed_at_ms: 1_000,
    };
    assert!(matches!(
        evaluate_balance_divergence(&core, &aligned_venue, dec("0.01")),
        BalanceReconciliationOutcome::Aligned { .. }
    ));

    let drifted_venue = VenueBalanceSnapshot {
        venue_total_usd: dec("95.00"),
        ..aligned_venue
    };
    let out = evaluate_balance_divergence(&core, &drifted_venue, dec("0.01"));
    assert_eq!(
        out,
        BalanceReconciliationOutcome::DivergenceDetected {
            core_total_usd: dec("100.00"),
            venue_total_usd: dec("95.00"),
            delta_usd: dec("-5.00"),
            block_new_risk: true,
            allow_cancel_and_reduce: true,
        }
    );
}

#[test]
fn legacy_order_status_maps_cleanly_into_unified_state() {
    assert_eq!(
        UnifiedOrderState::from_legacy(OrderStatus::Pending, false, false),
        UnifiedOrderState::Submitted
    );
    assert_eq!(
        UnifiedOrderState::from_legacy(OrderStatus::Live, true, false),
        UnifiedOrderState::CancelPending
    );
    assert_eq!(
        UnifiedOrderState::from_legacy(OrderStatus::Pending, false, true),
        UnifiedOrderState::ReconciliationRequired
    );
    assert_eq!(
        UnifiedOrderState::from_legacy(OrderStatus::Filled, true, true),
        UnifiedOrderState::Filled
    );
}

#[test]
fn venue_capabilities_require_account_authorization() {
    let cap = CapabilitySupport {
        native_venue: true,
        local_simulated: false,
        on_chain_operation: false,
        account_authorized: false,
    };
    assert!(!cap.can_execute_automatically());

    let authorized = CapabilitySupport {
        account_authorized: true,
        ..cap
    };
    assert!(authorized.can_execute_automatically());
}

#[derive(Debug)]
struct StubVenue;

impl ExecutionVenue for StubVenue {
    fn venue_id(&self) -> &str {
        "stub"
    }

    fn place_order(
        &self,
        cmd: PlaceOrderCommand,
    ) -> BoxFuture<'_, Result<PlaceCommandAck, CoreError>> {
        Box::pin(async move {
            Ok(PlaceCommandAck {
                client_order_id: cmd.client_order_id,
                venue_order_id: Some(ExternalOrderId::new("stub-1")),
                accepted_at_ms: cmd.created_at_ms,
            })
        })
    }

    fn cancel_order(
        &self,
        cmd: CancelOrderCommand,
    ) -> BoxFuture<'_, Result<CancelCommandAck, CoreError>> {
        Box::pin(async move {
            Ok(CancelCommandAck {
                client_order_id: cmd.client_order_id,
                venue_order_id: cmd.venue_order_id,
                accepted_at_ms: cmd.requested_at_ms,
            })
        })
    }

    fn query_order(
        &self,
        _key: OrderLookupKey,
    ) -> BoxFuture<'_, Result<Option<VenueOrderSnapshot>, CoreError>> {
        Box::pin(async { Ok(None) })
    }

    fn query_open_orders(
        &self,
        _account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenueOrderSnapshot>, CoreError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn query_balances(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueBalanceSnapshot, CoreError>> {
        let acct = account_id.to_string();
        Box::pin(async move {
            Ok(VenueBalanceSnapshot {
                venue_id: "stub".to_string(),
                account_id: acct,
                venue_available_usd: Decimal::ZERO,
                venue_locked_usd: Decimal::ZERO,
                venue_total_usd: Decimal::ZERO,
                observed_at_ms: 0,
            })
        })
    }

    fn query_positions(
        &self,
        _account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenuePositionSnapshot>, CoreError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn poll_reports(
        &self,
        _account_id: &str,
        _since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn reconcile(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueReconcileSnapshot, CoreError>> {
        let acct = account_id.to_string();
        Box::pin(async move {
            Ok(VenueReconcileSnapshot {
                venue_id: "stub".to_string(),
                account_id: acct.clone(),
                open_orders: Vec::new(),
                balances: VenueBalanceSnapshot {
                    venue_id: "stub".to_string(),
                    account_id: acct,
                    venue_available_usd: Decimal::ZERO,
                    venue_locked_usd: Decimal::ZERO,
                    venue_total_usd: Decimal::ZERO,
                    observed_at_ms: 0,
                },
                positions: Vec::new(),
                latest_seq: 0,
                observed_at_ms: 0,
            })
        })
    }

    fn recover(
        &self,
        _account_id: &str,
        _since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

#[test]
fn execution_venue_trait_is_object_safe_and_fails_closed_by_default() {
    let venue: Box<dyn ExecutionVenue> = Box::new(StubVenue);
    assert_eq!(venue.venue_id(), "stub");
    assert!(venue.instrument_rules("inst-1", 1_000).is_none());
    assert!(
        !venue
            .capabilities("acct-1")
            .order
            .replace_order
            .allows_new_risk()
    );
    let _ = CoreErrorCode::InvalidParams;
}
