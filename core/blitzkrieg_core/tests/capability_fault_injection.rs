//! Phase C7 (Cross-Asset Contract Verification) & Phase C8 (15-Item Capability
//! Fault-Injection Gate Suite).
//!
//! Verifies all 5 R6 Resolutions and 7 Hard Conditions end-to-end against the
//! real `UnifiedExecutionKernel`, `SimulatedExchange`, `VenueCapabilities`,
//! `AccountPermissions`, `CapabilityNegotiator`, `EffectiveCapabilitySnapshot`,
//! non-atomic `CancelThenReplace`, and `ExecutionAuditLogger`.

use blitzkrieg_core::sim_exchange::{SimBookLevel, SimExchangeConfig, SimulatedExchange};
use blitzkrieg_core::unified_kernel::audit_log::{ExecutionAuditEvent, ExecutionAuditLogger};
use blitzkrieg_core::unified_kernel::{
    KernelError, UnifiedExecutionKernel, UnifiedOrderIntent, UnifiedRiskLimits,
};
use blitzkrieg_market_api::BoxFuture;
use blitzkrieg_market_api::types::{CoreError, CoreErrorCode, Side};
use blitzkrieg_market_api::unified_execution::amend::{AmendOrderRequest, AmendOutcome};
use blitzkrieg_market_api::unified_execution::capabilities::{
    CapabilitySource, CapabilityState, CapabilityValidationError, VenueCapabilities,
};
use blitzkrieg_market_api::unified_execution::events::{
    CancelCommandAck, CancelOrderCommand, ExecutionReport, ExecutionReportKind, PlaceCommandAck,
    PlaceOrderCommand, VenueBalanceSnapshot,
};
use blitzkrieg_market_api::unified_execution::ids::{
    CapabilityVersionId, ClientOrderId, ExecutionId, ExternalOrderId, OrderLookupKey, RuleVersionId,
};
use blitzkrieg_market_api::unified_execution::negotiation::{
    CapabilityNegotiator, UnifiedPreFlightError, ValidationStatus,
};
use blitzkrieg_market_api::unified_execution::permissions::{
    AccountPermissions, PermissionValidationError,
};
use blitzkrieg_market_api::unified_execution::rules::{
    CapabilitySupport, FeeScheduleRule, FillReportRules, InstrumentTradingRules, OrderSemantic,
    OrderSubmissionRules, UnifiedOrderType,
};
use blitzkrieg_market_api::unified_execution::state_machine::UnifiedOrderState;
use blitzkrieg_market_api::unified_execution::venue::{
    ExecutionVenue, VenueOrderSnapshot, VenuePositionSnapshot, VenueReconcileSnapshot,
};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::sync::{Arc, Mutex};

fn binary_rules(venue_id: &str, instrument_id: &str) -> InstrumentTradingRules {
    InstrumentTradingRules {
        venue_id: venue_id.to_string(),
        instrument_id: instrument_id.to_string(),
        rule_version: RuleVersionId::new(format!("{venue_id}:binary:v1")),
        effective_from_ms: 0,
        effective_until_ms: None,
        submission: OrderSubmissionRules {
            min_order_size: dec!(5),
            max_order_size: Some(dec!(1000)),
            quantity_step: dec!(1),
            price_tick: dec!(0.01),
            min_notional: Some(dec!(1)),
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
            min_fill_size: Some(dec!(1)),
            fill_quantity_step: Some(dec!(1)),
        },
        fee_rules: FeeScheduleRule {
            maker_fee_bps: dec!(0),
            taker_fee_bps: dec!(175),
            fee_curve_id: Some("binary_variance_curve".to_string()),
        },
    }
}

fn crypto_spot_rules(venue_id: &str, instrument_id: &str) -> InstrumentTradingRules {
    InstrumentTradingRules {
        venue_id: venue_id.to_string(),
        instrument_id: instrument_id.to_string(),
        rule_version: RuleVersionId::new(format!("{venue_id}:spot:v1")),
        effective_from_ms: 0,
        effective_until_ms: None,
        submission: OrderSubmissionRules {
            min_order_size: dec!(0.01),
            max_order_size: Some(dec!(100)),
            quantity_step: dec!(0.01),
            price_tick: dec!(0.10),
            min_notional: Some(dec!(10)),
            supported_order_types: vec![
                UnifiedOrderType::LimitGtc,
                UnifiedOrderType::LimitPostOnly,
                UnifiedOrderType::FillAndKill,
            ],
            reduce_only_allows_below_min_size: true,
            full_close_allows_dust_sweep: false,
        },
        fill_report: FillReportRules {
            min_fill_size: Some(dec!(0.001)),
            fill_quantity_step: Some(dec!(0.001)),
        },
        fee_rules: FeeScheduleRule {
            maker_fee_bps: dec!(2),
            taker_fee_bps: dec!(5),
            fee_curve_id: None,
        },
    }
}

fn base_caps(venue_id: &str) -> VenueCapabilities {
    let mut caps = VenueCapabilities::from_legacy(
        venue_id,
        format!("{venue_id}:caps:v1"),
        CapabilitySupport {
            native_venue: false,
            local_simulated: false,
            on_chain_operation: true,
            account_authorized: false,
        },
        false,
        true,
        true,
        true,
        true,
        true,
    );
    caps.source = CapabilitySource::StaticPlugin;
    caps
}

fn make_sim_kernel(
    venue_id: &str,
    instrument_id: &str,
    rules: InstrumentTradingRules,
    caps: VenueCapabilities,
    perms: AccountPermissions,
    now_ms: i64,
) -> (Arc<SimulatedExchange>, UnifiedExecutionKernel) {
    let sim = Arc::new(SimulatedExchange::new(SimExchangeConfig {
        venue_id: venue_id.to_string(),
        ..Default::default()
    }));
    sim.register_rules(rules.clone());
    sim.seed_account_cash("acct-1", dec!(1000));
    sim.apply_book_snapshot(
        instrument_id,
        vec![SimBookLevel {
            price: dec!(0.49),
            size: dec!(50),
        }],
        vec![SimBookLevel {
            price: dec!(0.50),
            size: dec!(50),
        }],
        now_ms,
    )
    .unwrap();

    let mut kernel = UnifiedExecutionKernel::new(sim.clone(), UnifiedRiskLimits::default())
        .with_capability_preflight(true);
    kernel.seed_account_cash("acct-1", dec!(1000));
    let snap =
        CapabilityNegotiator::negotiate(Arc::new(caps), Arc::new(rules), Arc::new(perms), now_ms);
    kernel.register_capability_snapshot(snap);
    (sim, kernel)
}

/// Fault-injecting wrapper over `SimulatedExchange` for cancel failure & concurrent
/// partial-fill races during `CancelThenReplace`.
#[derive(Debug)]
struct FaultyCancelVenue {
    inner: Arc<SimulatedExchange>,
    fail_cancel_transport: Mutex<bool>,
    inject_partial_fill_on_cancel: Mutex<Option<(Decimal, Decimal)>>,
}

impl FaultyCancelVenue {
    fn new(inner: Arc<SimulatedExchange>) -> Self {
        Self {
            inner,
            fail_cancel_transport: Mutex::new(false),
            inject_partial_fill_on_cancel: Mutex::new(None),
        }
    }
}

impl ExecutionVenue for FaultyCancelVenue {
    fn venue_id(&self) -> &str {
        self.inner.venue_id()
    }

    fn capabilities(&self, account_id: &str) -> VenueCapabilities {
        self.inner.capabilities(account_id)
    }

    fn account_permissions(&self, account_id: &str) -> AccountPermissions {
        self.inner.account_permissions(account_id)
    }

    fn instrument_rules(&self, instrument_id: &str, now_ms: i64) -> Option<InstrumentTradingRules> {
        self.inner.instrument_rules(instrument_id, now_ms)
    }

    fn place_order(
        &self,
        cmd: PlaceOrderCommand,
    ) -> BoxFuture<'_, Result<PlaceCommandAck, CoreError>> {
        self.inner.place_order(cmd)
    }

    fn cancel_order(
        &self,
        cmd: CancelOrderCommand,
    ) -> BoxFuture<'_, Result<CancelCommandAck, CoreError>> {
        Box::pin(async move {
            if *self.fail_cancel_transport.lock().unwrap() {
                return Err(CoreError::new(
                    CoreErrorCode::Timeout,
                    "injected cancel transport timeout",
                ));
            }
            if let Some((fill_qty, fill_price)) =
                self.inject_partial_fill_on_cancel.lock().unwrap().take()
            {
                // Trigger a crossing book update right before cancel executes so the
                // resting order receives a real partial fill during cancel-in-flight!
                let _ = self.inner.apply_book_snapshot(
                    "btc-up",
                    vec![SimBookLevel {
                        price: dec!(0.47),
                        size: dec!(20),
                    }],
                    vec![SimBookLevel {
                        price: fill_price,
                        size: fill_qty,
                    }],
                    cmd.requested_at_ms,
                );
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
        self.inner.query_balances(account_id)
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
        self.inner.reconcile(account_id)
    }

    fn recover(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        self.inner.recover(account_id, since_seq)
    }
}

#[tokio::test]
async fn fi_01_unknown_capability_fails_closed_on_open() {
    let mut caps = base_caps("sim_exchange");
    caps.order.limit_order = CapabilityState::unknown("undeclared");
    let perms = AccountPermissions::verified_spot_trading("acct-1", "sim_exchange", "perm:v1");
    let (_, mut kernel) = make_sim_kernel(
        "sim_exchange",
        "btc-up",
        binary_rules("sim_exchange", "btc-up"),
        caps,
        perms,
        1_000,
    );

    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-01"),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec!(0.50),
            quantity: dec!(5),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_000,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        KernelError::CapabilityPreflight(UnifiedPreFlightError::Capability(
            CapabilityValidationError::CapabilityUnknown { .. }
        ))
    ));
    assert!(kernel.verify_ledger_invariants("acct-1").is_ok());
}

#[tokio::test]
async fn fi_02_temporarily_unavailable_capability_fails_closed_on_open() {
    let mut caps = base_caps("sim_exchange");
    caps.order.post_only =
        CapabilityState::temporarily_unavailable("venue_maintenance", Some(5_000));
    let perms = AccountPermissions::verified_spot_trading("acct-1", "sim_exchange", "perm:v1");
    let (_, mut kernel) = make_sim_kernel(
        "sim_exchange",
        "btc-up",
        binary_rules("sim_exchange", "btc-up"),
        caps,
        perms,
        1_000,
    );

    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-02"),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitPostOnly,
            price: dec!(0.48),
            quantity: dec!(5),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_000,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        KernelError::CapabilityPreflight(UnifiedPreFlightError::Capability(
            CapabilityValidationError::CapabilityTemporarilyUnavailable {
                retry_after_ms: Some(5_000),
                ..
            }
        ))
    ));
}

#[tokio::test]
async fn fi_03_unsupported_order_type_fails_closed_on_open() {
    let mut caps = base_caps("sim_exchange");
    caps.order.fok = CapabilityState::unsupported("fok_disabled_on_venue");
    let perms = AccountPermissions::verified_spot_trading("acct-1", "sim_exchange", "perm:v1");
    let (_, mut kernel) = make_sim_kernel(
        "sim_exchange",
        "btc-up",
        binary_rules("sim_exchange", "btc-up"),
        caps,
        perms,
        1_000,
    );

    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-03"),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::FillOrKill,
            price: dec!(0.50),
            quantity: dec!(5),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_000,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        KernelError::CapabilityPreflight(UnifiedPreFlightError::Capability(
            CapabilityValidationError::CapabilityUnsupported { .. }
        ))
    ));
}

#[tokio::test]
async fn fi_04_expired_capability_snapshot_fails_closed_on_open() {
    let mut caps = base_caps("sim_exchange");
    caps.expires_at_ms = Some(2_000);
    let perms = AccountPermissions::verified_spot_trading("acct-1", "sim_exchange", "perm:v1");
    let (_, mut kernel) = make_sim_kernel(
        "sim_exchange",
        "btc-up",
        binary_rules("sim_exchange", "btc-up"),
        caps,
        perms,
        1_000,
    );

    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-04"),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec!(0.50),
            quantity: dec!(5),
            semantic: OrderSemantic::Open,
            created_at_ms: 3_000, // past expires_at_ms=2_000
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        KernelError::CapabilityPreflight(UnifiedPreFlightError::Capability(
            CapabilityValidationError::SnapshotNotActive { .. }
        ))
    ));
}

#[tokio::test]
async fn fi_05_schema_version_mismatch_fails_closed_on_open() {
    let mut caps = base_caps("sim_exchange");
    caps.schema_version = 999;
    let perms = AccountPermissions::verified_spot_trading("acct-1", "sim_exchange", "perm:v1");
    let (_, mut kernel) = make_sim_kernel(
        "sim_exchange",
        "btc-up",
        binary_rules("sim_exchange", "btc-up"),
        caps,
        perms,
        1_000,
    );

    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-05"),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec!(0.50),
            quantity: dec!(5),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_000,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        KernelError::CapabilityPreflight(UnifiedPreFlightError::SnapshotInvalid {
            status: ValidationStatus::Invalid { .. }
        })
    ));
}

#[tokio::test]
async fn fi_06_reduce_only_and_full_close_never_blocked_by_degraded_or_expired_capabilities() {
    let mut caps = base_caps("sim_exchange");
    caps.order.limit_order = CapabilityState::unknown("undeclared");
    caps.expires_at_ms = Some(500); // already expired!
    let perms = AccountPermissions {
        account_id: "acct-1".to_string(),
        ..AccountPermissions::default()
    }; // unverified + disabled!
    let (sim, mut kernel) = make_sim_kernel(
        "sim_exchange",
        "btc-up",
        binary_rules("sim_exchange", "btc-up"),
        caps,
        perms,
        1_000,
    );
    sim.seed_account_position("acct-1", "btc-up", dec!(10), dec!(0.50));
    kernel.seed_account_position("acct-1", "btc-up", dec!(10), dec!(0.50));

    // ReduceOnly succeeds despite Unknown + Expired + Unverified permissions.
    let ro = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-06-ro"),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Sell,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec!(0.49),
            quantity: dec!(4),
            semantic: OrderSemantic::ReduceOnly {
                current_position_qty: dec!(10),
            },
            created_at_ms: 1_000,
        })
        .await;
    assert!(ro.is_ok(), "ReduceOnly must never be blocked: {ro:?}");
    kernel.poll_and_apply_reports("acct-1").await.unwrap();

    // FullClose also succeeds to unwind remaining 6 shares.
    let fc = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-06-fc"),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Sell,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec!(0.49),
            quantity: dec!(6),
            semantic: OrderSemantic::FullClose {
                current_position_qty: dec!(6),
            },
            created_at_ms: 1_010,
        })
        .await;
    assert!(fc.is_ok(), "FullClose must never be blocked: {fc:?}");
    kernel.poll_and_apply_reports("acct-1").await.unwrap();
    assert_eq!(
        kernel.account("acct-1").unwrap().position_qty("btc-up"),
        dec!(0)
    );
    assert!(kernel.verify_ledger_invariants("acct-1").is_ok());
}

#[tokio::test]
async fn fi_07_cancel_and_reconcile_never_blocked_by_degraded_or_expired_capabilities() {
    let caps = base_caps("sim_exchange");
    let perms = AccountPermissions::verified_spot_trading("acct-1", "sim_exchange", "perm:v1");
    let (_, mut kernel) = make_sim_kernel(
        "sim_exchange",
        "btc-up",
        binary_rules("sim_exchange", "btc-up"),
        caps.clone(),
        perms,
        1_000,
    );

    let cid = ClientOrderId::new("fi-07-rest");
    kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: cid.clone(),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitPostOnly,
            price: dec!(0.45),
            quantity: dec!(10),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_000,
        })
        .await
        .unwrap();
    kernel.poll_and_apply_reports("acct-1").await.unwrap();

    // Degrade all order capabilities to TemporarilyUnavailable.
    let mut degraded = caps;
    degraded.capability_version = CapabilityVersionId::new("sim_exchange:caps:v2-degraded");
    degraded.order.cancel_order = CapabilityState::temporarily_unavailable("degraded", None);
    degraded.order.limit_order = CapabilityState::unknown("degraded");
    kernel.apply_capability_change(
        "acct-1",
        "btc-up",
        Arc::new(degraded),
        "emergency_degrade",
        1_050,
    );

    // Cancel and Reconcile MUST still work!
    kernel
        .request_cancel("acct-1", &cid, "safety_cancel", 1_060)
        .await
        .unwrap();
    kernel.poll_and_apply_reports("acct-1").await.unwrap();
    assert_eq!(
        kernel.order(&cid).unwrap().machine.state,
        UnifiedOrderState::Cancelled
    );
    let rec = kernel.reconcile_with_venue("acct-1").await.unwrap();
    assert!(rec.unknown_venue_orders.is_empty());
    assert!(kernel.verify_ledger_invariants("acct-1").is_ok());
}

#[tokio::test]
async fn fi_08_real_partial_fill_violating_capability_is_still_booked_and_flagged() {
    let mut caps = base_caps("sim_exchange");
    // Venue claims PartialFill is Unsupported, yet sends a real PartialFill!
    caps.order.partial_fill = CapabilityState::unsupported("no_partial_fills_claimed");
    let perms = AccountPermissions::verified_spot_trading("acct-1", "sim_exchange", "perm:v1");
    let (_, mut kernel) = make_sim_kernel(
        "sim_exchange",
        "btc-up",
        binary_rules("sim_exchange", "btc-up"),
        caps,
        perms,
        1_000,
    );

    let cid = ClientOrderId::new("fi-08-pf");
    kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: cid.clone(),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitPostOnly,
            price: dec!(0.45),
            quantity: dec!(10),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_000,
        })
        .await
        .unwrap();
    kernel.poll_and_apply_reports("acct-1").await.unwrap();

    // Real PartialFill report arrives from venue violating its own declaration.
    let effects = kernel
        .apply_report(&ExecutionReport {
            seq: 99,
            venue_id: "sim_exchange".to_string(),
            account_id: "acct-1".to_string(),
            client_order_id: cid.clone(),
            ts_ms: 1_050,
            kind: ExecutionReportKind::PartialFill {
                execution_id: ExecutionId::new("exec-unexpected-pf"),
                venue_order_id: Some(ExternalOrderId::new("sim_exchange-ord-1")),
                fill_qty: dec!(4),
                fill_price: dec!(0.45),
                fee_usd: dec!(0),
                is_maker: true,
            },
        })
        .unwrap();

    // MUST book the real 4-share fill faithfully AND flag CapabilityViolation + block new risk.
    assert_eq!(
        kernel.account("acct-1").unwrap().position_qty("btc-up"),
        dec!(4)
    );
    assert!(effects.block_new_risk);
    assert!(effects.trigger_reconciliation);
    assert!(effects.anomalies.contains(
        &blitzkrieg_market_api::unified_execution::events::VenueAnomalyKind::CapabilityViolation
    ));
    assert!(kernel.account("acct-1").unwrap().new_risk_blocked);
    assert!(kernel.verify_ledger_invariants("acct-1").is_ok());
}

#[tokio::test]
async fn fi_09_unverified_account_credentials_fail_closed_on_open() {
    let caps = base_caps("sim_exchange");
    let perms = AccountPermissions {
        account_id: "acct-1".to_string(),
        ..AccountPermissions::default()
    }; // credentials_verified = false
    let (_, mut kernel) = make_sim_kernel(
        "sim_exchange",
        "btc-up",
        binary_rules("sim_exchange", "btc-up"),
        caps,
        perms,
        1_000,
    );

    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-09"),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec!(0.50),
            quantity: dec!(5),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_000,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        KernelError::CapabilityPreflight(UnifiedPreFlightError::AccountPermission(
            PermissionValidationError::CredentialsUnverified { .. }
        ))
    ));
}

#[tokio::test]
async fn fi_10_expired_account_permissions_fail_closed_on_open() {
    let caps = base_caps("sim_exchange");
    let mut perms = AccountPermissions::verified_spot_trading("acct-1", "sim_exchange", "perm:v1");
    perms.expires_at_ms = Some(1_500);
    let (_, mut kernel) = make_sim_kernel(
        "sim_exchange",
        "btc-up",
        binary_rules("sim_exchange", "btc-up"),
        caps,
        perms,
        1_000,
    );

    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-10"),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec!(0.50),
            quantity: dec!(5),
            semantic: OrderSemantic::Open,
            created_at_ms: 2_000,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        KernelError::CapabilityPreflight(UnifiedPreFlightError::AccountPermission(
            PermissionValidationError::PermissionsNotActive { .. }
        ))
    ));
}

#[test]
fn fi_11_strict_intersection_venue_rules_permissions_denies_unauthorized_auto_merge_and_native_amend()
 {
    let mut caps = base_caps("polymarket");
    caps.settlement.auto_merge = CapabilityState::Supported;
    caps.execution.native_amend = CapabilityState::Supported;
    caps.settlement.redeem = CapabilityState::Supported;
    let rules = Arc::new(binary_rules("polymarket", "btc-up"));
    let perms = AccountPermissions::verified_spot_trading("acct-1", "polymarket", "perm:v1");

    // Venue supports all 3, but AccountPermissions defaults all 3 to false -> strict intersection DENIES.
    let snap = CapabilityNegotiator::negotiate(
        Arc::new(caps.clone()),
        Arc::clone(&rules),
        Arc::new(perms.clone()),
        1_000,
    );
    assert!(!snap.can_auto_merge(1_000));
    assert!(!snap.can_native_amend(1_000));
    assert!(!snap.can_onchain_redeem(1_000));

    // Only explicitly granting each permission unlocks its intersection.
    let mut granted = perms;
    granted.allow_auto_merge = true;
    granted.allow_native_amend = true;
    granted.allow_onchain_redeem = true;
    let snap_ok = CapabilityNegotiator::negotiate(Arc::new(caps), rules, Arc::new(granted), 1_000);
    assert!(snap_ok.can_auto_merge(1_000));
    assert!(snap_ok.can_native_amend(1_000));
    assert!(snap_ok.can_onchain_redeem(1_000));
}

#[tokio::test]
async fn fi_12_dynamic_capability_change_blocks_new_open_and_persists_unified_exec_audit_log() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "bk-fi-12-cap-change-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let audit_path = tmp_dir.join("unified-execution.jsonl");
    let caps = base_caps("sim_exchange");
    let perms = AccountPermissions::verified_spot_trading("acct-1", "sim_exchange", "perm:v1");
    let (_, mut kernel) = make_sim_kernel(
        "sim_exchange",
        "btc-up",
        binary_rules("sim_exchange", "btc-up"),
        caps.clone(),
        perms,
        1_000,
    );
    kernel = kernel.with_audit_logger(ExecutionAuditLogger::with_jsonl_path(&audit_path));

    // Dynamically downgrade PostOnly mid-session.
    let mut v2 = caps;
    v2.capability_version = CapabilityVersionId::new("sim_exchange:caps:v2");
    v2.source = CapabilitySource::DynamicEvent;
    v2.order.post_only = CapabilityState::temporarily_unavailable("post_only_halted", Some(3_000));
    let ev = kernel
        .apply_capability_change(
            "acct-1",
            "btc-up",
            Arc::new(v2),
            "exchange_halt_notice",
            1_050,
        )
        .expect("snapshot must exist");
    assert_eq!(ev.new_version.as_str(), "sim_exchange:caps:v2");

    // New PostOnly Open order is immediately blocked.
    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("fi-12-blocked"),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitPostOnly,
            price: dec!(0.45),
            quantity: dec!(5),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_060,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        KernelError::CapabilityPreflight(UnifiedPreFlightError::Capability(
            CapabilityValidationError::CapabilityTemporarilyUnavailable { .. }
        ))
    ));

    // Verify durable JSONL audit record written to unified_exec log.
    let rows = kernel.audit_logger().tail_recent(10);
    assert!(rows.iter().any(|r| matches!(
        &r.event,
        ExecutionAuditEvent::CapabilityChanged {
            new_version,
            source: CapabilitySource::DynamicEvent,
            reason,
            ..
        } if new_version == "sim_exchange:caps:v2" && reason == "exchange_halt_notice"
    )));
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn fi_13_cancel_then_replace_cancel_failure_aborts_replacement_and_holds_reserve_for_reconcile()
 {
    let sim = Arc::new(SimulatedExchange::new(SimExchangeConfig::default()));
    let rules = binary_rules("sim_exchange", "btc-up");
    sim.register_rules(rules.clone());
    sim.seed_account_cash("acct-1", dec!(100));
    sim.apply_book_snapshot(
        "btc-up",
        vec![SimBookLevel {
            price: dec!(0.48),
            size: dec!(20),
        }],
        vec![SimBookLevel {
            price: dec!(0.52),
            size: dec!(20),
        }],
        1_000,
    )
    .unwrap();

    let faulty = Arc::new(FaultyCancelVenue::new(sim));
    let mut kernel = UnifiedExecutionKernel::new(faulty.clone(), UnifiedRiskLimits::default())
        .with_capability_preflight(true);
    kernel.seed_account_cash("acct-1", dec!(100));
    kernel.negotiate_capability_snapshot("acct-1", "btc-up", 1_000);

    let orig = ClientOrderId::new("fi-13-orig");
    let repl = ClientOrderId::new("fi-13-repl");
    kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: orig.clone(),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitPostOnly,
            price: dec!(0.48),
            quantity: dec!(10),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_000,
        })
        .await
        .unwrap();
    kernel.poll_and_apply_reports("acct-1").await.unwrap();

    // Inject cancel transport failure -> replacement MUST abort, reserve MUST remain held!
    *faulty.fail_cancel_transport.lock().unwrap() = true;
    let outcome = kernel
        .amend_order_cancel_then_replace(AmendOrderRequest {
            original_client_order_id: orig.clone(),
            replacement_client_order_id: repl.clone(),
            account_id: "acct-1".to_string(),
            order_type: UnifiedOrderType::LimitPostOnly,
            new_price: dec!(0.49),
            target_total_qty: dec!(10),
            requested_at_ms: 1_050,
        })
        .await
        .unwrap();

    assert!(matches!(
        outcome,
        AmendOutcome::AbortedCancelIncompleteReconcileRequired {
            observed_state: UnifiedOrderState::ReconciliationRequired,
            ..
        }
    ));
    // Replacement was NEVER submitted -> zero double exposure.
    assert!(kernel.order(&repl).is_none());
    // Original reserve ($4.80) is still held pending reconciliation.
    assert_eq!(kernel.account("acct-1").unwrap().reserved_usd, dec!(4.80));
    assert!(kernel.account("acct-1").unwrap().reconciliation_required);
    assert!(kernel.verify_ledger_invariants("acct-1").is_ok());
}

#[tokio::test]
async fn fi_14_cancel_then_replace_with_concurrent_partial_fill_recalculates_exact_remainder_non_atomic()
 {
    let sim = Arc::new(SimulatedExchange::new(SimExchangeConfig::default()));
    let rules = binary_rules("sim_exchange", "btc-up");
    sim.register_rules(rules.clone());
    sim.seed_account_cash("acct-1", dec!(100));
    sim.apply_book_snapshot(
        "btc-up",
        vec![SimBookLevel {
            price: dec!(0.48),
            size: dec!(20),
        }],
        vec![SimBookLevel {
            price: dec!(0.52),
            size: dec!(20),
        }],
        1_000,
    )
    .unwrap();

    let faulty = Arc::new(FaultyCancelVenue::new(sim));
    let mut kernel = UnifiedExecutionKernel::new(faulty.clone(), UnifiedRiskLimits::default())
        .with_capability_preflight(true);
    kernel.seed_account_cash("acct-1", dec!(100));
    kernel.negotiate_capability_snapshot("acct-1", "btc-up", 1_000);

    let orig = ClientOrderId::new("fi-14-orig");
    let repl = ClientOrderId::new("fi-14-repl");
    kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: orig.clone(),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitPostOnly,
            price: dec!(0.48),
            quantity: dec!(10),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_000,
        })
        .await
        .unwrap();
    kernel.poll_and_apply_reports("acct-1").await.unwrap();

    // Inject a 4-share concurrent partial fill right as cancel executes!
    *faulty.inject_partial_fill_on_cancel.lock().unwrap() = Some((dec!(4), dec!(0.48)));

    let outcome = kernel
        .amend_order_cancel_then_replace(AmendOrderRequest {
            original_client_order_id: orig.clone(),
            replacement_client_order_id: repl.clone(),
            account_id: "acct-1".to_string(),
            order_type: UnifiedOrderType::LimitPostOnly,
            new_price: dec!(0.49),
            target_total_qty: dec!(10),
            requested_at_ms: 1_050,
        })
        .await
        .unwrap();

    // Must recalculate remaining qty = 10 - 4 = 6, and explicitly declare atomic == false.
    assert_eq!(
        outcome,
        AmendOutcome::ReplacedViaCancelThenReplace {
            original_client_order_id: orig.clone(),
            replacement_client_order_id: repl.clone(),
            recalculated_remaining_qty: dec!(6),
            atomic: false,
        }
    );
    kernel.poll_and_apply_reports("acct-1").await.unwrap();
    assert_eq!(
        kernel.account("acct-1").unwrap().position_qty("btc-up"),
        dec!(4)
    );
    assert_eq!(kernel.order(&repl).unwrap().machine.order_qty, dec!(6));
    assert_eq!(kernel.account("acct-1").unwrap().reserved_usd, dec!(2.94)); // 6 * 0.49
    assert!(kernel.verify_ledger_invariants("acct-1").is_ok());
}

#[tokio::test]
async fn fi_15_cross_asset_binary_prediction_and_crypto_spot_on_same_kernel_while_futures_stocks_fail_closed()
 {
    // Phase C7 Split GO / NO GO:
    // GO: Binary Prediction + Crypto Spot run on the EXACT same UnifiedExecutionKernel.
    // NO GO: Perpetual Futures / Traditional Futures / Stocks capabilities remain Unsupported/Unknown.
    let sim = Arc::new(SimulatedExchange::new(SimExchangeConfig {
        venue_id: "multi_asset_sim".to_string(),
        ..Default::default()
    }));
    let bin_rules = binary_rules("multi_asset_sim", "btc-binary-up");
    let spot_rules = crypto_spot_rules("multi_asset_sim", "BTC-USDT");
    sim.register_rules(bin_rules);
    sim.register_rules(spot_rules);
    sim.seed_account_cash("acct-1", dec!(5000));
    sim.apply_book_snapshot(
        "btc-binary-up",
        vec![SimBookLevel {
            price: dec!(0.49),
            size: dec!(100),
        }],
        vec![SimBookLevel {
            price: dec!(0.50),
            size: dec!(100),
        }],
        1_000,
    )
    .unwrap();
    sim.apply_book_snapshot(
        "BTC-USDT",
        vec![SimBookLevel {
            price: dec!(100.00),
            size: dec!(10),
        }],
        vec![SimBookLevel {
            price: dec!(100.10),
            size: dec!(10),
        }],
        1_000,
    )
    .unwrap();

    let mut kernel = UnifiedExecutionKernel::new(sim.clone(), UnifiedRiskLimits::default())
        .with_capability_preflight(true);
    kernel.seed_account_cash("acct-1", dec!(5000));

    let bin_snap = kernel
        .negotiate_capability_snapshot("acct-1", "btc-binary-up", 1_000)
        .unwrap();
    let spot_snap = kernel
        .negotiate_capability_snapshot("acct-1", "BTC-USDT", 1_000)
        .unwrap();

    // Verify NO GO boundary: unmodeled Futures/Stocks capabilities are NEVER faked as Supported.
    for snap in [&bin_snap, &spot_snap] {
        let caps = snap.capabilities();
        assert!(!caps.margin.cross_margin.allows_new_risk());
        assert!(!caps.margin.isolated_margin.allows_new_risk());
        assert!(!caps.margin.leverage.allows_new_risk());
        assert!(!caps.margin.liquidation.allows_new_risk());
        assert!(!caps.position.short_position.allows_new_risk());
        assert!(!caps.settlement.physical_settlement.allows_new_risk());
        // AccountPermissions also fail-closed on shorting & margin.
        assert!(matches!(
            snap.permissions().validate_order_intent(
                &snap.instrument_id,
                OrderSemantic::Open,
                true, // short
                false,
                None,
                1_000,
            ),
            Err(PermissionValidationError::ShortingNotAuthorized { .. })
        ));
        assert!(matches!(
            snap.permissions().validate_order_intent(
                &snap.instrument_id,
                OrderSemantic::Open,
                false,
                true, // margin
                Some(dec!(5)),
                1_000,
            ),
            Err(PermissionValidationError::MarginNotAuthorized { .. })
        ));
    }

    // Trade 1: Binary Prediction (integer shares, 0.01 tick, binary variance fee curve).
    kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("c7-binary-1"),
            account_id: "acct-1".to_string(),
            instrument_id: "btc-binary-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec!(0.50),
            quantity: dec!(10),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_010,
        })
        .await
        .unwrap();

    // Trade 2: Crypto Spot (0.01 qty step, 0.10 price tick, flat 5 bps taker fee).
    kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("c7-spot-1"),
            account_id: "acct-1".to_string(),
            instrument_id: "BTC-USDT".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec!(100.10),
            quantity: dec!(0.50),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_020,
        })
        .await
        .unwrap();

    kernel.poll_and_apply_reports("acct-1").await.unwrap();
    let acct = kernel.account("acct-1").unwrap();
    assert_eq!(acct.position_qty("btc-binary-up"), dec!(10));
    assert_eq!(acct.position_qty("BTC-USDT"), dec!(0.50));
    let rec = kernel.reconcile_with_venue("acct-1").await.unwrap();
    assert!(rec.unknown_venue_orders.is_empty());
    assert!(kernel.verify_ledger_invariants("acct-1").is_ok());
}
