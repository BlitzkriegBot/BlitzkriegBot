//! Phase 5: 12-Scenario Fault Injection & Recovery Test Suite.
//!
//! Validates every required failure mode against `UnifiedExecutionKernel`:
//!  1. Disconnect / timeout after place (venue accepted)
//!  2. Cancel timeout (reserve held until confirmed CancelCommandAcknowledged)
//!  3. Duplicate ExecutionId & reconnect replay idempotency
//!  4. Out-of-order reports (Fill before Ack, CancelAck before late Fill)
//!  5. Crash after partial fill & WAL recovery
//!  6. Crash after reserve before submit vs after submit (P0-B)
//!  7. Unknown venue order (orphan) detection & new-risk block
//!  8. Balance divergence blocks new risk without overwriting local cash (P0-C)
//!  9. Queue overflow backpressure rejects cleanly with zero reserve leak
//! 10. Plugin abnormal exit / transport crash fails closed & holds reserve
//! 11. Dynamic rule change mid-flight preserves pinned `RuleVersionId`
//! 12. Venue illegal-precision rejection & illegal-precision real fill anomaly

use super::*;
use crate::sim_exchange::{SimBookLevel, SimExchangeConfig, SimulatedExchange};
use blitzkrieg_market_api::BoxFuture;
use blitzkrieg_market_api::unified_execution::events::{
    CancelCommandAck, PlaceCommandAck, VenueBalanceSnapshot,
};
use blitzkrieg_market_api::unified_execution::ids::ExecutionId;
use blitzkrieg_market_api::unified_execution::rules::{
    FeeScheduleRule, FillReportRules, OrderSubmissionRules,
};
use blitzkrieg_market_api::unified_execution::venue::{VenueOrderSnapshot, VenuePositionSnapshot};
use std::str::FromStr;
use std::sync::Mutex;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn rules_v1(venue_id: &str, inst: &str) -> InstrumentTradingRules {
    InstrumentTradingRules {
        venue_id: venue_id.to_string(),
        instrument_id: inst.to_string(),
        rule_version: RuleVersionId::new("rules:v1"),
        effective_from_ms: 0,
        effective_until_ms: None,
        submission: OrderSubmissionRules {
            min_order_size: dec("5"),
            max_order_size: Some(dec("1000")),
            quantity_step: dec("1"),
            price_tick: dec("0.01"),
            min_notional: Some(dec("1")),
            supported_order_types: vec![
                UnifiedOrderType::LimitGtc,
                UnifiedOrderType::LimitPostOnly,
                UnifiedOrderType::FillOrKill,
                UnifiedOrderType::FillAndKill,
            ],
            reduce_only_allows_below_min_size: true,
            full_close_allows_dust_sweep: false,
        },
        fill_report: FillReportRules {
            min_fill_size: Some(dec("1")),
            fill_quantity_step: Some(dec("1")),
        },
        fee_rules: FeeScheduleRule {
            maker_fee_bps: dec("0"),
            taker_fee_bps: dec("100"),
            fee_curve_id: None,
        },
    }
}

/// Fault-injectable ExecutionVenue wrapper around `SimulatedExchange` (or custom state).
#[derive(Debug)]
struct FaultyVenue {
    inner: SimulatedExchange,
    faults: Mutex<FaultConfig>,
}

#[derive(Debug, Default)]
struct FaultConfig {
    /// Fail next place_order with Timeout *after* actually placing on inner venue!
    timeout_after_real_place: bool,
    /// Fail next place_order with VenueError (simulating plugin process crash).
    plugin_crash_on_place: bool,
    /// Fail next cancel_order with Timeout without cancelling on inner venue.
    timeout_on_cancel: bool,
    /// Override reported venue total balance to test P0-C divergence.
    override_balance_total: Option<Decimal>,
    /// Inject an extra unknown resting order into `reconcile()`.
    inject_unknown_open_order: Option<VenueOrderSnapshot>,
}

impl FaultyVenue {
    fn new() -> Self {
        Self {
            inner: SimulatedExchange::new(SimExchangeConfig::default()),
            faults: Mutex::new(FaultConfig::default()),
        }
    }
}

impl ExecutionVenue for FaultyVenue {
    fn venue_id(&self) -> &str {
        self.inner.venue_id()
    }

    fn instrument_rules(&self, instrument_id: &str, now_ms: i64) -> Option<InstrumentTradingRules> {
        self.inner.instrument_rules(instrument_id, now_ms)
    }

    fn place_order(
        &self,
        cmd: PlaceOrderCommand,
    ) -> BoxFuture<'_, Result<PlaceCommandAck, CoreError>> {
        Box::pin(async move {
            let (timeout_after, plugin_crash) = {
                let mut f = self.faults.lock().unwrap();
                let t = f.timeout_after_real_place;
                let c = f.plugin_crash_on_place;
                f.timeout_after_real_place = false;
                f.plugin_crash_on_place = false;
                (t, c)
            };
            if plugin_crash {
                return Err(CoreError::new(
                    CoreErrorCode::VenueError,
                    "plugin process exited abnormally (EOF)",
                ));
            }
            if timeout_after {
                // Venue actually accepted it, but transport timed out returning the response!
                let _ = self.inner.place_order(cmd).await?;
                return Err(CoreError::new(
                    CoreErrorCode::Timeout,
                    "place_order HTTP response timed out",
                ));
            }
            self.inner.place_order(cmd).await
        })
    }

    fn cancel_order(
        &self,
        cmd: CancelOrderCommand,
    ) -> BoxFuture<'_, Result<CancelCommandAck, CoreError>> {
        Box::pin(async move {
            let timeout = {
                let mut f = self.faults.lock().unwrap();
                let t = f.timeout_on_cancel;
                f.timeout_on_cancel = false;
                t
            };
            if timeout {
                return Err(CoreError::new(
                    CoreErrorCode::Timeout,
                    "cancel_order transport timeout",
                ));
            }
            self.inner.cancel_order(cmd).await
        })
    }

    fn query_order(
        &self,
        key: OrderLookupKey,
    ) -> BoxFuture<'_, Result<Option<VenueOrderSnapshot>, CoreError>> {
        self.inner.query_order(key)
    }

    fn query_open_orders(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenueOrderSnapshot>, CoreError>> {
        self.inner.query_open_orders(account_id)
    }

    fn query_balances(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueBalanceSnapshot, CoreError>> {
        let account_id = account_id.to_string();
        Box::pin(async move {
            let mut bal = self.inner.query_balances(&account_id).await?;
            if let Some(ov) = self.faults.lock().unwrap().override_balance_total {
                bal.venue_available_usd = ov;
                bal.venue_locked_usd = Decimal::ZERO;
                bal.venue_total_usd = ov;
            }
            Ok(bal)
        })
    }

    fn query_positions(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenuePositionSnapshot>, CoreError>> {
        self.inner.query_positions(account_id)
    }

    fn poll_reports(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        self.inner.poll_reports(account_id, since_seq)
    }

    fn reconcile(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueReconcileSnapshot, CoreError>> {
        let account_id = account_id.to_string();
        Box::pin(async move {
            let mut snap = self.inner.reconcile(&account_id).await?;
            let (ov_bal, extra_ord) = {
                let f = self.faults.lock().unwrap();
                (
                    f.override_balance_total,
                    f.inject_unknown_open_order.clone(),
                )
            };
            if let Some(ov) = ov_bal {
                snap.balances.venue_available_usd = ov;
                snap.balances.venue_locked_usd = Decimal::ZERO;
                snap.balances.venue_total_usd = ov;
            }
            if let Some(ord) = extra_ord {
                snap.open_orders.push(ord);
            }
            Ok(snap)
        })
    }

    fn recover(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        self.inner.recover(account_id, since_seq)
    }
}

fn setup_fault_kernel() -> (Arc<FaultyVenue>, UnifiedExecutionKernel) {
    let venue = Arc::new(FaultyVenue::new());
    venue
        .inner
        .register_rules(rules_v1("sim_exchange", "tok-up"));
    venue.inner.seed_account_cash("acct-1", dec("100"));
    venue
        .inner
        .apply_book_snapshot(
            "tok-up",
            vec![SimBookLevel {
                price: dec("0.45"),
                size: dec("20"),
            }],
            vec![SimBookLevel {
                price: dec("0.55"),
                size: dec("20"),
            }],
            1_000,
        )
        .unwrap();
    let mut kernel = UnifiedExecutionKernel::new(venue.clone(), UnifiedRiskLimits::default());
    kernel.seed_account_cash("acct-1", dec("100"));
    (venue, kernel)
}

#[tokio::test]
async fn fi_01_disconnect_after_place_timeout_holds_reserve_and_reconciles() {
    let (venue, mut kernel) = setup_fault_kernel();
    venue.faults.lock().unwrap().timeout_after_real_place = true;

    let cid = ClientOrderId::new("fi-01");
    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: cid.clone(),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("10"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_010,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, KernelError::VenueError(_)));

    // Timeout NEVER releases reserve and enters ReconciliationRequired.
    assert_eq!(
        kernel.order(&cid).unwrap().machine.state,
        UnifiedOrderState::ReconciliationRequired
    );
    assert_eq!(kernel.account("acct-1").unwrap().reserved_usd, dec("5.00"));
    kernel.verify_ledger_invariants("acct-1").unwrap();

    // Reconcile discovers the venue actually accepted the order and adopts it cleanly.
    let rec = kernel.reconcile_with_venue("acct-1").await.unwrap();
    assert_eq!(rec.reconciled_orders, 1);
    assert_eq!(
        kernel.order(&cid).unwrap().machine.state,
        UnifiedOrderState::Acknowledged
    );
    assert!(kernel.order(&cid).unwrap().machine.venue_order_id.is_some());
    kernel.verify_ledger_invariants("acct-1").unwrap();
}

#[tokio::test]
async fn fi_02_cancel_timeout_holds_reserve_until_cancel_ack() {
    let (venue, mut kernel) = setup_fault_kernel();
    let cid = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-02"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("10"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_010,
        })
        .await
        .unwrap();
    kernel.poll_and_apply_reports("acct-1").await.unwrap();

    venue.faults.lock().unwrap().timeout_on_cancel = true;
    let err = kernel
        .request_cancel("acct-1", &cid, "timeout_test", 1_020)
        .await
        .unwrap_err();
    assert!(matches!(err, KernelError::VenueError(_)));
    assert_eq!(
        kernel.order(&cid).unwrap().machine.state,
        UnifiedOrderState::CancelPending
    );
    assert_eq!(kernel.account("acct-1").unwrap().reserved_usd, dec("5.00"));
    assert!(kernel.account("acct-1").unwrap().reconciliation_required);

    // Retry cancel succeeds and CancelAck releases reserve.
    kernel
        .request_cancel("acct-1", &cid, "retry_cancel", 1_030)
        .await
        .unwrap();
    kernel.poll_and_apply_reports("acct-1").await.unwrap();
    assert_eq!(
        kernel.order(&cid).unwrap().machine.state,
        UnifiedOrderState::Cancelled
    );
    assert_eq!(
        kernel.account("acct-1").unwrap().reserved_usd,
        Decimal::ZERO
    );
    kernel.verify_ledger_invariants("acct-1").unwrap();
}

#[tokio::test]
async fn fi_03_duplicate_execution_id_and_replay_idempotency() {
    let (_venue, mut kernel) = setup_fault_kernel();
    let cid = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-03"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("10"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_010,
        })
        .await
        .unwrap();

    let fill_report = ExecutionReport {
        seq: 10,
        venue_id: "sim_exchange".to_string(),
        account_id: "acct-1".to_string(),
        client_order_id: cid.clone(),
        ts_ms: 1_020,
        kind: ExecutionReportKind::PartialFill {
            execution_id: ExecutionId::new("dup-exec-1"),
            venue_order_id: Some(ExternalOrderId::new("v-3")),
            fill_qty: dec("4"),
            fill_price: dec("0.50"),
            fee_usd: dec("0.02"),
            is_maker: false,
        },
    };
    let e1 = kernel.apply_report(&fill_report).unwrap();
    let e2 = kernel.apply_report(&fill_report).unwrap();
    let e3 = kernel.apply_report(&fill_report).unwrap();

    assert!(!e1.duplicate_ignored);
    assert!(e2.duplicate_ignored);
    assert!(e3.duplicate_ignored);
    assert_eq!(
        kernel.account("acct-1").unwrap().position_qty("tok-up"),
        dec("4")
    );
    assert_eq!(kernel.account("acct-1").unwrap().fees_paid_usd, dec("0.02"));
    kernel.verify_ledger_invariants("acct-1").unwrap();
}

#[tokio::test]
async fn fi_04_out_of_order_reports_fill_before_ack_and_late_fill_after_cancel() {
    let (_venue, mut kernel) = setup_fault_kernel();
    let cid = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-04"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("10"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_010,
        })
        .await
        .unwrap();

    // PartialFill arrives BEFORE Ack.
    kernel
        .apply_report(&ExecutionReport {
            seq: 20,
            venue_id: "sim_exchange".to_string(),
            account_id: "acct-1".to_string(),
            client_order_id: cid.clone(),
            ts_ms: 1_015,
            kind: ExecutionReportKind::PartialFill {
                execution_id: ExecutionId::new("ooo-1"),
                venue_order_id: Some(ExternalOrderId::new("v-4")),
                fill_qty: dec("3"),
                fill_price: dec("0.50"),
                fee_usd: dec("0.01"),
                is_maker: true,
            },
        })
        .unwrap();
    assert_eq!(
        kernel.order(&cid).unwrap().machine.state,
        UnifiedOrderState::PartiallyFilled
    );

    // Late Ack arrives -> state must NOT regress to Acknowledged.
    let late_ack = kernel
        .apply_report(&ExecutionReport {
            seq: 19,
            venue_id: "sim_exchange".to_string(),
            account_id: "acct-1".to_string(),
            client_order_id: cid.clone(),
            ts_ms: 1_012,
            kind: ExecutionReportKind::Acknowledged {
                venue_order_id: ExternalOrderId::new("v-4"),
            },
        })
        .unwrap();
    assert!(
        late_ack
            .anomalies
            .contains(&VenueAnomalyKind::OutOfOrderReport)
    );
    assert_eq!(
        kernel.order(&cid).unwrap().machine.state,
        UnifiedOrderState::PartiallyFilled
    );

    // CancelAck arrives, then a real late Fill arrives after terminal Cancelled.
    kernel
        .apply_report(&ExecutionReport {
            seq: 21,
            venue_id: "sim_exchange".to_string(),
            account_id: "acct-1".to_string(),
            client_order_id: cid.clone(),
            ts_ms: 1_020,
            kind: ExecutionReportKind::CancelCommandAcknowledged {
                venue_order_id: Some(ExternalOrderId::new("v-4")),
                reason: "cancelled".to_string(),
            },
        })
        .unwrap();
    assert_eq!(
        kernel.order(&cid).unwrap().machine.state,
        UnifiedOrderState::Cancelled
    );

    let late_fill = kernel
        .apply_report(&ExecutionReport {
            seq: 22,
            venue_id: "sim_exchange".to_string(),
            account_id: "acct-1".to_string(),
            client_order_id: cid.clone(),
            ts_ms: 1_025,
            kind: ExecutionReportKind::PartialFill {
                execution_id: ExecutionId::new("ooo-late-2"),
                venue_order_id: Some(ExternalOrderId::new("v-4")),
                fill_qty: dec("2"),
                fill_price: dec("0.50"),
                fee_usd: dec("0.01"),
                is_maker: false,
            },
        })
        .unwrap();
    assert!(
        late_fill
            .anomalies
            .contains(&VenueAnomalyKind::LateFillAfterTerminal)
    );
    assert!(kernel.account("acct-1").unwrap().new_risk_blocked);
    // Real fill fact MUST be recorded (3 + 2 = 5 shares).
    assert_eq!(
        kernel.account("acct-1").unwrap().position_qty("tok-up"),
        dec("5")
    );
    kernel.verify_ledger_invariants("acct-1").unwrap();
}

#[tokio::test]
async fn fi_05_crash_after_partial_fill_recovers_remaining_fills_via_wal() {
    let (venue, mut kernel) = setup_fault_kernel();
    venue
        .inner
        .apply_book_snapshot(
            "tok-up",
            vec![],
            vec![SimBookLevel {
                price: dec("0.50"),
                size: dec("4"),
            }],
            1_005,
        )
        .unwrap();

    let cid = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-05"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("10"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_010,
        })
        .await
        .unwrap();
    kernel.poll_and_apply_reports("acct-1").await.unwrap();
    assert_eq!(
        kernel.account("acct-1").unwrap().position_qty("tok-up"),
        dec("4")
    );

    // Simulate process crash while venue fills 6 more shares!
    venue
        .inner
        .apply_book_snapshot(
            "tok-up",
            vec![],
            vec![SimBookLevel {
                price: dec("0.50"),
                size: dec("6"),
            }],
            1_050,
        )
        .unwrap();

    let summary = kernel.recover_from_wal("acct-1", 1_060).await.unwrap();
    assert!(summary.held_for_reconciliation.contains(&cid));
    assert_eq!(summary.recovered_reports_applied, 1);
    assert_eq!(
        kernel.order(&cid).unwrap().machine.state,
        UnifiedOrderState::Filled
    );
    assert_eq!(
        kernel.account("acct-1").unwrap().position_qty("tok-up"),
        dec("10")
    );
    assert_eq!(
        kernel.account("acct-1").unwrap().reserved_usd,
        Decimal::ZERO
    );
    kernel.verify_ledger_invariants("acct-1").unwrap();
}

#[tokio::test]
async fn fi_06_crash_after_reserve_before_submit_vs_after_submit() {
    let (_venue, mut kernel) = setup_fault_kernel();

    // Simulate Order A crashed after ReservationCommitted BEFORE SubmissionDispatched.
    let cid_a = ClientOrderId::new("fi-06-unposted");
    {
        let acct = kernel.accounts.get_mut("acct-1").unwrap();
        acct.available_usd -= dec("10");
        acct.reserved_usd += dec("10");
    }
    kernel.inject_wal_for_recovery(ReservationWalRecord {
        client_order_id: cid_a.clone(),
        account_id: "acct-1".to_string(),
        rule_version: RuleVersionId::new("rules:v1"),
        reserved_notional_usd: dec("10"),
        phase: PersistencePhase::ReservationCommitted,
        ts_ms: 1_000,
    });

    // Simulate Order B reached SubmissionDispatched before crash.
    let cid_b = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-06-dispatched"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("10"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_010,
        })
        .await
        .unwrap();

    let summary = kernel.recover_from_wal("acct-1", 1_050).await.unwrap();
    assert_eq!(summary.safely_released_unposted, vec![cid_a]);
    assert_eq!(summary.held_for_reconciliation, vec![cid_b.clone()]);

    // Order A's $10 was safely released; Order B's $5 stays reserved!
    assert_eq!(kernel.account("acct-1").unwrap().reserved_usd, dec("5.00"));
    assert_eq!(
        kernel.account("acct-1").unwrap().available_usd,
        dec("95.00")
    );
    kernel.verify_ledger_invariants("acct-1").unwrap();
}

#[tokio::test]
async fn fi_07_unknown_venue_order_blocks_new_risk_without_corrupting_ledger() {
    let (venue, mut kernel) = setup_fault_kernel();
    venue.faults.lock().unwrap().inject_unknown_open_order = Some(VenueOrderSnapshot {
        venue_id: "sim_exchange".to_string(),
        account_id: "acct-1".to_string(),
        client_order_id: Some(ClientOrderId::new("orphan-cid-99")),
        venue_order_id: ExternalOrderId::new("orphan-vid-99"),
        instrument_id: "tok-up".to_string(),
        side: Side::Buy,
        price: dec("0.50"),
        original_qty: dec("5"),
        filled_qty: Decimal::ZERO,
        state: UnifiedOrderState::Acknowledged,
        updated_at_ms: 1_020,
    });

    let rec = kernel.reconcile_with_venue("acct-1").await.unwrap();
    assert_eq!(
        rec.unknown_venue_orders,
        vec![ExternalOrderId::new("orphan-vid-99")]
    );
    assert!(kernel.account("acct-1").unwrap().new_risk_blocked);

    // New Open order MUST be blocked!
    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-07-open"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("5"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_030,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, KernelError::RiskBlocked(_)));
    kernel.verify_ledger_invariants("acct-1").unwrap();
}

#[tokio::test]
async fn fi_08_balance_divergence_blocks_new_risk_without_overwriting_local_cash() {
    let (venue, mut kernel) = setup_fault_kernel();
    kernel.seed_account_position("acct-1", "tok-up", dec("10"), dec("0.50"));
    venue
        .inner
        .seed_account_position("acct-1", "tok-up", dec("10"), dec("0.50"));

    // Venue reports $75 while Core holds $100 -> $25 divergence.
    venue.faults.lock().unwrap().override_balance_total = Some(dec("75"));
    let rec = kernel.reconcile_with_venue("acct-1").await.unwrap();
    assert!(matches!(
        rec.balance_outcome,
        BalanceReconciliationOutcome::DivergenceDetected {
            block_new_risk: true,
            allow_cancel_and_reduce: true,
            ..
        }
    ));

    // Local Core ledger cash MUST NOT be silently overwritten!
    assert_eq!(kernel.account("acct-1").unwrap().available_usd, dec("100"));
    assert!(kernel.account("acct-1").unwrap().new_risk_blocked);

    // Open order blocked, but ReduceOnly sell MUST still succeed!
    let open_err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-08-open"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("5"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_040,
        })
        .await
        .unwrap_err();
    assert!(matches!(open_err, KernelError::RiskBlocked(_)));

    let reduce_cid = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-08-reduce"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Sell,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("5"),
            semantic: OrderSemantic::ReduceOnly {
                current_position_qty: dec("10"),
            },
            created_at_ms: 1_045,
        })
        .await
        .unwrap();
    assert!(kernel.order(&reduce_cid).is_some());
    kernel.verify_ledger_invariants("acct-1").unwrap();
}

#[tokio::test]
async fn fi_09_queue_overflow_backpressure_rejects_cleanly() {
    let venue = Arc::new(FaultyVenue::new());
    venue
        .inner
        .register_rules(rules_v1("sim_exchange", "tok-up"));
    venue.inner.seed_account_cash("acct-1", dec("100"));
    let limits = UnifiedRiskLimits {
        max_pending_orders: 2,
        ..Default::default()
    };
    let mut kernel = UnifiedExecutionKernel::new(venue, limits);
    kernel.seed_account_cash("acct-1", dec("100"));

    for i in 1..=2 {
        kernel
            .submit_intent(UnifiedOrderIntent {
                client_order_id: ClientOrderId::new(format!("fi-09-{i}")),
                account_id: "acct-1".to_string(),
                instrument_id: "tok-up".to_string(),
                side: Side::Buy,
                order_type: UnifiedOrderType::LimitGtc,
                price: dec("0.40"),
                quantity: dec("5"),
                semantic: OrderSemantic::Open,
                created_at_ms: 1_000 + i,
            })
            .await
            .unwrap();
    }

    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-09-3"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.40"),
            quantity: dec("5"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_003,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        KernelError::QueueFull {
            current: 2,
            limit: 2
        }
    ));
    assert_eq!(kernel.account("acct-1").unwrap().reserved_usd, dec("4.00"));
    kernel.verify_ledger_invariants("acct-1").unwrap();
}

#[tokio::test]
async fn fi_10_plugin_abnormal_exit_unavailable_venue_fails_closed() {
    let (venue, mut kernel) = setup_fault_kernel();
    venue.faults.lock().unwrap().plugin_crash_on_place = true;

    let cid = ClientOrderId::new("fi-10");
    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: cid.clone(),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("10"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_010,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, KernelError::VenueError(_)));
    assert_eq!(
        kernel.order(&cid).unwrap().machine.state,
        UnifiedOrderState::ReconciliationRequired
    );
    assert_eq!(kernel.account("acct-1").unwrap().reserved_usd, dec("5.00"));
    assert!(kernel.account("acct-1").unwrap().reconciliation_required);
    kernel.verify_ledger_invariants("acct-1").unwrap();
}

#[tokio::test]
async fn fi_11_dynamic_rule_change_mid_flight_preserves_pinned_rule_version() {
    let (venue, mut kernel) = setup_fault_kernel();
    let cid1 = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-11-v1"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("5"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_010,
        })
        .await
        .unwrap();
    assert_eq!(
        kernel.order(&cid1).unwrap().machine.rule_version.0,
        "rules:v1"
    );

    // Venue updates instrument rules to v2 (min_order_size=10, step=2) mid-flight.
    let mut v2 = rules_v1("sim_exchange", "tok-up");
    v2.rule_version = RuleVersionId::new("rules:v2");
    v2.submission.min_order_size = dec("10");
    v2.submission.quantity_step = dec("2");
    venue.inner.register_rules(v2);

    // New order of qty=5 is rejected under v2, while Order 1 still pins rules:v1!
    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-11-v2-small"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("5"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_020,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        KernelError::RuleValidation(RuleValidationError::BelowMinOrderSize { .. })
    ));
    assert_eq!(
        kernel.order(&cid1).unwrap().pinned_rules.rule_version.0,
        "rules:v1"
    );
    kernel.verify_ledger_invariants("acct-1").unwrap();
}

#[tokio::test]
async fn fi_12_venue_illegal_precision_rejection_and_real_illegal_fill_anomaly() {
    let (_venue, mut kernel) = setup_fault_kernel();

    // Case A: Venue rejects order -> reserve cleanly released.
    let cid_rej = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-12-rej"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("5"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_010,
        })
        .await
        .unwrap();
    kernel
        .apply_report(&ExecutionReport {
            seq: 50,
            venue_id: "sim_exchange".to_string(),
            account_id: "acct-1".to_string(),
            client_order_id: cid_rej.clone(),
            ts_ms: 1_015,
            kind: ExecutionReportKind::Rejected {
                reason_code: "invalid_quantity_step".to_string(),
                message: "venue rejected precision".to_string(),
            },
        })
        .unwrap();
    assert_eq!(
        kernel.order(&cid_rej).unwrap().machine.state,
        UnifiedOrderState::Rejected
    );
    assert_eq!(
        kernel.account("acct-1").unwrap().reserved_usd,
        Decimal::ZERO
    );

    // Case B: Real venue reports an illegal-precision fill (0.0035 shares) ->
    // real fill fact MUST be booked (never discarded), flagged IllegalPrecisionFill,
    // and new risk blocked!
    let cid_fill = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-12-fill"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("5"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_020,
        })
        .await
        .unwrap();
    let eff = kernel
        .apply_report(&ExecutionReport {
            seq: 51,
            venue_id: "sim_exchange".to_string(),
            account_id: "acct-1".to_string(),
            client_order_id: cid_fill.clone(),
            ts_ms: 1_025,
            kind: ExecutionReportKind::PartialFill {
                execution_id: ExecutionId::new("illegal-prec-1"),
                venue_order_id: Some(ExternalOrderId::new("v-12")),
                fill_qty: dec("0.0035"),
                fill_price: dec("0.50"),
                fee_usd: Decimal::ZERO,
                is_maker: false,
            },
        })
        .unwrap();
    assert!(
        eff.anomalies
            .contains(&VenueAnomalyKind::IllegalPrecisionFill)
    );
    assert!(kernel.account("acct-1").unwrap().new_risk_blocked);
    assert_eq!(
        kernel.account("acct-1").unwrap().position_qty("tok-up"),
        dec("0.0035")
    );
    kernel.verify_ledger_invariants("acct-1").unwrap();
}
