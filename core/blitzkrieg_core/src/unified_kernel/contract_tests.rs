//! Dry/Live Contract Test Suite.
//!
//! Feeds the EXACT same deterministic sequence of intents, partial fills,
//! cancels, rejections, and anomalies into:
//!   1. `UnifiedExecutionKernel + SimulatedExchange` (Dry adapter)
//!   2. `UnifiedExecutionKernel + ControlledLiveVenueStub` (Live adapter stub)
//!
//! Asserts identical validation, order state transitions, reserve locking &
//! release, fill accounting, position/PnL/fee outcomes, cancel confirmation,
//! and all 7 Core ledger invariants.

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

fn shared_rules(venue_id: &str, instrument_id: &str) -> InstrumentTradingRules {
    InstrumentTradingRules {
        venue_id: venue_id.to_string(),
        instrument_id: instrument_id.to_string(),
        rule_version: RuleVersionId::new("shared:v1"),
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
            reduce_only_allows_below_min_size: false,
            full_close_allows_dust_sweep: false,
        },
        fill_report: FillReportRules {
            min_fill_size: Some(dec("1")),
            fill_quantity_step: Some(dec("1")),
        },
        fee_rules: FeeScheduleRule {
            maker_fee_bps: dec("0"),
            taker_fee_bps: dec("175"),
            fee_curve_id: Some("binary_variance_curve".to_string()),
        },
    }
}

/// Deterministic stub representing a real Live exchange adapter that speaks
/// the exact `ExecutionVenue` contract.
#[derive(Debug)]
struct ControlledLiveVenueStub {
    venue_id: String,
    inner: Mutex<LiveStubInner>,
}

#[derive(Debug, Default)]
struct LiveStubInner {
    rules: HashMap<String, InstrumentTradingRules>,
    reports: Vec<ExecutionReport>,
    open_orders: HashMap<ClientOrderId, VenueOrderSnapshot>,
    next_seq: u64,
    next_ord: u64,
    next_exec: u64,
    balance_available: Decimal,
    balance_locked: Decimal,
    scripted_immediate_fill: HashMap<ClientOrderId, (Decimal, Decimal, Decimal)>,
}

impl ControlledLiveVenueStub {
    fn new(venue_id: &str, cash: Decimal) -> Self {
        Self {
            venue_id: venue_id.to_string(),
            inner: Mutex::new(LiveStubInner {
                balance_available: cash,
                ..Default::default()
            }),
        }
    }

    fn register_rules(&self, rules: InstrumentTradingRules) {
        self.inner
            .lock()
            .unwrap()
            .rules
            .insert(rules.instrument_id.clone(), rules);
    }

    fn script_immediate_fill(
        &self,
        cid: &str,
        fill_qty: Decimal,
        fill_price: Decimal,
        fee_usd: Decimal,
    ) {
        self.inner
            .lock()
            .unwrap()
            .scripted_immediate_fill
            .insert(ClientOrderId::new(cid), (fill_qty, fill_price, fee_usd));
    }
}

impl ExecutionVenue for ControlledLiveVenueStub {
    fn venue_id(&self) -> &str {
        &self.venue_id
    }

    fn instrument_rules(&self, instrument_id: &str, now_ms: i64) -> Option<InstrumentTradingRules> {
        self.inner
            .lock()
            .unwrap()
            .rules
            .get(instrument_id)
            .filter(|r| r.is_active_at(now_ms))
            .cloned()
    }

    fn place_order(
        &self,
        cmd: PlaceOrderCommand,
    ) -> BoxFuture<'_, Result<PlaceCommandAck, CoreError>> {
        Box::pin(async move {
            let mut g = self.inner.lock().unwrap();
            g.next_ord += 1;
            let vid = ExternalOrderId::new(format!("live-ord-{}", g.next_ord));
            let need = if cmd.side == Side::Buy {
                cmd.price * cmd.quantity
            } else {
                Decimal::ZERO
            };
            g.balance_available -= need;
            g.balance_locked += need;

            g.next_seq += 1;
            let seq = g.next_seq;
            g.reports.push(ExecutionReport {
                seq,
                venue_id: self.venue_id.clone(),
                account_id: cmd.account_id.clone(),
                client_order_id: cmd.client_order_id.clone(),
                ts_ms: cmd.created_at_ms,
                kind: ExecutionReportKind::Acknowledged {
                    venue_order_id: vid.clone(),
                },
            });

            let mut filled = Decimal::ZERO;
            let mut state = UnifiedOrderState::Acknowledged;
            if let Some((fqty, fprice, ffee)) =
                g.scripted_immediate_fill.remove(&cmd.client_order_id)
            {
                filled = fqty;
                g.next_exec += 1;
                let eid = ExecutionId::new(format!("live-exec-{}", g.next_exec));
                g.next_seq += 1;
                let seq2 = g.next_seq;
                if cmd.side == Side::Buy {
                    let rel = cmd.price * fqty;
                    g.balance_locked -= rel;
                    g.balance_available += rel - (fprice * fqty + ffee);
                } else {
                    g.balance_available += fprice * fqty - ffee;
                }
                let is_full = filled >= cmd.quantity;
                state = if is_full {
                    UnifiedOrderState::Filled
                } else {
                    UnifiedOrderState::PartiallyFilled
                };
                let kind = if is_full {
                    ExecutionReportKind::Fill {
                        execution_id: eid,
                        venue_order_id: Some(vid.clone()),
                        fill_qty: fqty,
                        fill_price: fprice,
                        fee_usd: ffee,
                        is_maker: false,
                    }
                } else {
                    ExecutionReportKind::PartialFill {
                        execution_id: eid,
                        venue_order_id: Some(vid.clone()),
                        fill_qty: fqty,
                        fill_price: fprice,
                        fee_usd: ffee,
                        is_maker: false,
                    }
                };
                g.reports.push(ExecutionReport {
                    seq: seq2,
                    venue_id: self.venue_id.clone(),
                    account_id: cmd.account_id.clone(),
                    client_order_id: cmd.client_order_id.clone(),
                    ts_ms: cmd.created_at_ms,
                    kind,
                });
            }

            if !state.is_terminal() {
                g.open_orders.insert(
                    cmd.client_order_id.clone(),
                    VenueOrderSnapshot {
                        venue_id: self.venue_id.clone(),
                        account_id: cmd.account_id,
                        client_order_id: Some(cmd.client_order_id.clone()),
                        venue_order_id: vid.clone(),
                        instrument_id: cmd.instrument_id,
                        side: cmd.side,
                        price: cmd.price,
                        original_qty: cmd.quantity,
                        filled_qty: filled,
                        state,
                        updated_at_ms: cmd.created_at_ms,
                    },
                );
            }

            Ok(PlaceCommandAck {
                client_order_id: cmd.client_order_id,
                venue_order_id: Some(vid),
                accepted_at_ms: cmd.created_at_ms,
            })
        })
    }

    fn cancel_order(
        &self,
        cmd: CancelOrderCommand,
    ) -> BoxFuture<'_, Result<CancelCommandAck, CoreError>> {
        Box::pin(async move {
            let mut g = self.inner.lock().unwrap();
            let removed = g.open_orders.remove(&cmd.client_order_id);
            let vid = removed
                .as_ref()
                .map(|o| o.venue_order_id.clone())
                .or(cmd.venue_order_id);
            if let Some(ref o) = removed
                && o.side == Side::Buy
            {
                let rem = (o.original_qty - o.filled_qty) * o.price;
                g.balance_locked -= rem;
                g.balance_available += rem;
            }
            g.next_seq += 1;
            let seq = g.next_seq;
            g.reports.push(ExecutionReport {
                seq,
                venue_id: self.venue_id.clone(),
                account_id: cmd.account_id,
                client_order_id: cmd.client_order_id.clone(),
                ts_ms: cmd.requested_at_ms,
                kind: ExecutionReportKind::CancelCommandAcknowledged {
                    venue_order_id: vid.clone(),
                    reason: cmd.reason,
                },
            });
            Ok(CancelCommandAck {
                client_order_id: cmd.client_order_id,
                venue_order_id: vid,
                accepted_at_ms: cmd.requested_at_ms,
            })
        })
    }

    fn query_order(
        &self,
        key: OrderLookupKey,
    ) -> BoxFuture<'_, Result<Option<VenueOrderSnapshot>, CoreError>> {
        Box::pin(async move {
            let g = self.inner.lock().unwrap();
            let found = match key {
                OrderLookupKey::ByClientOrderId(cid) => g.open_orders.get(&cid).cloned(),
                OrderLookupKey::ByExternalOrderId(vid) => g
                    .open_orders
                    .values()
                    .find(|o| o.venue_order_id == vid)
                    .cloned(),
                OrderLookupKey::Both {
                    client_order_id, ..
                } => g.open_orders.get(&client_order_id).cloned(),
            };
            Ok(found)
        })
    }

    fn query_open_orders(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenueOrderSnapshot>, CoreError>> {
        let account_id = account_id.to_string();
        Box::pin(async move {
            let g = self.inner.lock().unwrap();
            Ok(g.open_orders
                .values()
                .filter(|o| o.account_id == account_id)
                .cloned()
                .collect())
        })
    }

    fn query_balances(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueBalanceSnapshot, CoreError>> {
        let account_id = account_id.to_string();
        Box::pin(async move {
            let g = self.inner.lock().unwrap();
            Ok(VenueBalanceSnapshot {
                venue_id: self.venue_id.clone(),
                account_id,
                venue_available_usd: g.balance_available,
                venue_locked_usd: g.balance_locked,
                venue_total_usd: g.balance_available + g.balance_locked,
                observed_at_ms: 2_000,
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
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        let account_id = account_id.to_string();
        Box::pin(async move {
            let g = self.inner.lock().unwrap();
            Ok(g.reports
                .iter()
                .filter(|r| r.account_id == account_id && r.seq > since_seq)
                .cloned()
                .collect())
        })
    }

    fn reconcile(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueReconcileSnapshot, CoreError>> {
        let account_id = account_id.to_string();
        Box::pin(async move {
            let g = self.inner.lock().unwrap();
            Ok(VenueReconcileSnapshot {
                venue_id: self.venue_id.clone(),
                account_id: account_id.clone(),
                open_orders: g
                    .open_orders
                    .values()
                    .filter(|o| o.account_id == account_id)
                    .cloned()
                    .collect(),
                balances: VenueBalanceSnapshot {
                    venue_id: self.venue_id.clone(),
                    account_id,
                    venue_available_usd: g.balance_available,
                    venue_locked_usd: g.balance_locked,
                    venue_total_usd: g.balance_available + g.balance_locked,
                    observed_at_ms: 2_000,
                },
                positions: Vec::new(),
                latest_seq: g.next_seq,
                observed_at_ms: 2_000,
            })
        })
    }

    fn recover(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        self.poll_reports(account_id, since_seq)
    }
}

async fn run_contract_scenario(kernel: &mut UnifiedExecutionKernel) {
    // 1. Sub-minimum order (3 < 5) must be rejected identically before reservation.
    let err = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("cid-too-small"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("3"),
            semantic: OrderSemantic::Open,
            created_at_ms: 1_000,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        KernelError::RuleValidation(RuleValidationError::BelowMinOrderSize { .. })
    ));

    // 2. Valid buy order for 10 shares at 0.50 -> partially fills 6 shares, 4 rest.
    let cid = kernel
        .submit_intent(UnifiedOrderIntent {
            client_order_id: ClientOrderId::new("cid-buy-1"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("10.9"), // floored to 10 (never rounded up to 11!)
            semantic: OrderSemantic::Open,
            created_at_ms: 1_010,
        })
        .await
        .unwrap();
    assert_eq!(kernel.order(&cid).unwrap().machine.order_qty, dec("10"));
    assert_eq!(kernel.account("acct-1").unwrap().reserved_usd, dec("5.00"));

    kernel.poll_and_apply_reports("acct-1").await.unwrap();
    assert_eq!(
        kernel.order(&cid).unwrap().machine.state,
        UnifiedOrderState::PartiallyFilled
    );
    assert_eq!(kernel.order(&cid).unwrap().machine.filled_qty, dec("6"));
    assert_eq!(kernel.account("acct-1").unwrap().reserved_usd, dec("2.00"));
    assert_eq!(
        kernel.account("acct-1").unwrap().position_qty("tok-up"),
        dec("6")
    );
    kernel.verify_ledger_invariants("acct-1").unwrap();

    // 3. Cancel remaining 4 shares -> CancelPending holds reserve until CancelAck arrives!
    kernel
        .request_cancel("acct-1", &cid, "contract_cancel", 1_050)
        .await
        .unwrap();
    assert_eq!(
        kernel.order(&cid).unwrap().machine.state,
        UnifiedOrderState::CancelPending
    );
    assert_eq!(kernel.account("acct-1").unwrap().reserved_usd, dec("2.00"));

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

    // 4. Reconcile with venue: both Dry and Live must report Aligned with 0 drift.
    let rec = kernel.reconcile_with_venue("acct-1").await.unwrap();
    assert!(matches!(
        rec.balance_outcome,
        BalanceReconciliationOutcome::Aligned { delta_usd } if delta_usd.is_zero()
    ));
}

#[tokio::test]
async fn dry_and_live_adapters_produce_identical_kernel_state_and_accounting() {
    // ── Dry track: UnifiedExecutionKernel + SimulatedExchange ────────────────
    let sim = Arc::new(SimulatedExchange::new(SimExchangeConfig::default()));
    sim.register_rules(shared_rules("sim_exchange", "tok-up"));
    sim.seed_account_cash("acct-1", dec("100"));
    sim.apply_book_snapshot(
        "tok-up",
        vec![SimBookLevel {
            price: dec("0.48"),
            size: dec("20"),
        }],
        vec![SimBookLevel {
            price: dec("0.50"),
            size: dec("6"),
        }],
        1_000,
    )
    .unwrap();
    let mut dry_kernel = UnifiedExecutionKernel::new(sim, UnifiedRiskLimits::default());
    dry_kernel.seed_account_cash("acct-1", dec("100"));

    // ── Live track: UnifiedExecutionKernel + ControlledLiveVenueStub ─────────
    let live_stub = Arc::new(ControlledLiveVenueStub::new("polymarket", dec("100")));
    live_stub.register_rules(shared_rules("polymarket", "tok-up"));
    // binary_variance_curve at p=0.50: 0.07 * 0.50 * 0.50 * 6 = 0.105
    live_stub.script_immediate_fill("cid-buy-1", dec("6"), dec("0.50"), dec("0.105"));
    let mut live_kernel = UnifiedExecutionKernel::new(live_stub, UnifiedRiskLimits::default());
    live_kernel.seed_account_cash("acct-1", dec("100"));

    // Run identical contract scenario on both!
    run_contract_scenario(&mut dry_kernel).await;
    run_contract_scenario(&mut live_kernel).await;

    let dry_acct = dry_kernel.account("acct-1").unwrap();
    let live_acct = live_kernel.account("acct-1").unwrap();

    assert_eq!(dry_acct.available_usd, live_acct.available_usd);
    assert_eq!(dry_acct.reserved_usd, live_acct.reserved_usd);
    assert_eq!(dry_acct.fees_paid_usd, live_acct.fees_paid_usd);
    assert_eq!(dry_acct.realized_pnl_usd, live_acct.realized_pnl_usd);
    assert_eq!(dry_acct.positions, live_acct.positions);
    assert_eq!(dry_acct.new_risk_blocked, live_acct.new_risk_blocked);
}

#[tokio::test]
async fn dust_quarantine_preserves_residual_qty_and_requires_audit_to_dispose() {
    let sim = Arc::new(SimulatedExchange::new(SimExchangeConfig::default()));
    sim.register_rules(shared_rules("sim_exchange", "tok-up"));
    let mut kernel = UnifiedExecutionKernel::new(sim, UnifiedRiskLimits::default());
    kernel.seed_account_cash("acct-1", dec("50"));
    kernel.seed_account_position("acct-1", "tok-up", dec("0.0035"), dec("0.40"));

    let rec = kernel
        .quarantine_dust_position("acct-1", "tok-up", RuleVersionId::new("shared:v1"), 2_000)
        .expect("dust quarantined");
    assert_eq!(rec.original_qty, dec("0.0035"));
    assert_eq!(rec.display_qty_non_zero(), "0.0035");
    assert_eq!(
        kernel.account("acct-1").unwrap().position_qty("tok-up"),
        Decimal::ZERO
    );
    kernel.verify_ledger_invariants("acct-1").unwrap();

    assert!(kernel.dispose_dust_with_audit(
        "acct-1",
        "tok-up",
        "AUDIT-2026-001",
        "manual_accounting_writeoff",
        3_000,
    ));
    kernel.verify_ledger_invariants("acct-1").unwrap();
}
