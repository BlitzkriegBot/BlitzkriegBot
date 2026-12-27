//! Unified Execution Kernel (`UnifiedExecutionKernel`).
//!
//! Operates strictly over `Arc<dyn ExecutionVenue>`: contains ZERO Dry/Live
//! branches, ZERO local simulated-fill shortcuts, and owns the SINGLE
//! authoritative `CoreAccountLedger` write path.
//!
//! Guarantees enforced:
//! - R6 #1: Fail-closed when `InstrumentTradingRules` are missing or inactive;
//!   every order pins the `RuleVersionId` + snapshot active at submission.
//! - R6 #2: Unified risk/accounting semantics across Dry and Live; overfills
//!   are recorded faithfully, trigger `new_risk_blocked`, and request reconcile.
//! - R6 #3: Strict step flooring (never rounds up); respects `Open`,
//!   `ReduceOnly`, and `FullClose`; decouples order min size from fill min size.
//! - R6 #4: Dust Position Quarantine — non-zero sub-step remainders are NEVER
//!   zeroed out; original qty and cost basis are preserved until explicit audit.
//! - P0-A / P0-B / P0-C: Out-of-order idempotency, WAL crash-window ordering,
//!   and venue-vs-core cash authority separation without silent overwrite.

pub mod audit_log;
#[cfg(test)]
mod contract_tests;
pub mod exit_audit;
pub mod exit_controller;
#[cfg(test)]
mod fault_injection_tests;
pub mod live_adapter;
pub mod live_grayscale;
pub mod shadow_verifier;

use crate::unified_kernel::audit_log::ExecutionAuditLogger;
use crate::unified_kernel::live_grayscale::GrayscaleStage;
use blitzkrieg_market_api::types::{CoreError, CoreErrorCode, Side};
use blitzkrieg_market_api::unified_execution::amend::{
    AmendOrderRequest, AmendOutcome, compute_cancel_replace_remaining_qty,
};
use blitzkrieg_market_api::unified_execution::capabilities::{
    CapabilityChangeEvent, VenueCapabilities,
};
use blitzkrieg_market_api::unified_execution::events::{
    BalanceReconciliationOutcome, CancelOrderCommand, CoreLedgerSnapshot, CrashRecoveryDirective,
    ExecutionReport, ExecutionReportKind, PersistencePhase, PlaceOrderCommand,
    ReservationWalRecord, VenueAnomalyKind, evaluate_balance_divergence,
};
use blitzkrieg_market_api::unified_execution::ids::{
    ClientOrderId, CommandId, ExternalOrderId, OrderLookupKey, RuleVersionId,
};
use blitzkrieg_market_api::unified_execution::negotiation::{
    CapabilityNegotiator, EffectiveCapabilitySnapshot, UnifiedPreFlightError, ValidationStatus,
};
use blitzkrieg_market_api::unified_execution::rules::{
    DustQuarantineRecord, DustQuarantineStatus, InstrumentTradingRules, OrderSemantic,
    RuleValidationError, UnifiedOrderType, validate_and_normalize_order,
};
use blitzkrieg_market_api::unified_execution::state_machine::{
    NewUnifiedOrder, TransitionEffects, UnifiedOrderMachine, UnifiedOrderState,
};
use blitzkrieg_market_api::unified_execution::venue::{ExecutionVenue, VenueReconcileSnapshot};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Strategy/blueprint order intent entering the unified execution pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnifiedOrderIntent {
    pub client_order_id: ClientOrderId,
    pub account_id: String,
    pub instrument_id: String,
    pub side: Side,
    pub order_type: UnifiedOrderType,
    pub price: Decimal,
    pub quantity: Decimal,
    pub semantic: OrderSemantic,
    pub created_at_ms: i64,
}

/// Unified risk limits shared identically across Dry and Live venues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnifiedRiskLimits {
    pub max_order_notional_usd: Decimal,
    pub max_account_open_notional_usd: Decimal,
    pub balance_divergence_tolerance_usd: Decimal,
    pub max_pending_orders: usize,
}

impl Default for UnifiedRiskLimits {
    fn default() -> Self {
        Self {
            max_order_notional_usd: Decimal::from(5_000),
            max_account_open_notional_usd: Decimal::from(25_000),
            balance_divergence_tolerance_usd: Decimal::new(1, 2), // $0.01
            max_pending_orders: 1_000,
        }
    }
}

/// Kernel rejection / execution error.
#[derive(Debug, Clone)]
pub enum KernelError {
    CapabilityPreflight(UnifiedPreFlightError),
    RuleValidation(RuleValidationError),
    RiskBlocked(String),
    InsufficientAvailableCash {
        available: Decimal,
        required: Decimal,
    },
    InsufficientAvailableShares {
        available: Decimal,
        required: Decimal,
    },
    QueueFull {
        current: usize,
        limit: usize,
    },
    OrderNotFound(ClientOrderId),
    InvalidStateTransition(String),
    VenueError(CoreError),
}

/// Active tradable position entry in Core's authoritative ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorePositionEntry {
    pub quantity: Decimal,
    pub avg_entry_price: Decimal,
    pub cost_basis_usd: Decimal,
}

/// Authoritative Core-owned account ledger (single source of accounting truth).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoreAccountLedger {
    pub available_usd: Decimal,
    pub reserved_usd: Decimal,
    pub positions: BTreeMap<String, CorePositionEntry>,
    pub reserved_shares: BTreeMap<String, Decimal>,
    pub dust_quarantine: Vec<DustQuarantineRecord>,
    pub realized_pnl_usd: Decimal,
    pub fees_paid_usd: Decimal,
    pub new_risk_blocked: bool,
    pub risk_block_reasons: Vec<String>,
    pub last_report_seq: u64,
    pub reconciliation_required: bool,
}

impl CoreAccountLedger {
    pub fn total_cash_usd(&self) -> Decimal {
        self.available_usd + self.reserved_usd
    }

    pub fn snapshot(&self, account_id: &str, now_ms: i64) -> CoreLedgerSnapshot {
        CoreLedgerSnapshot {
            account_id: account_id.to_string(),
            available_usd: self.available_usd,
            reserved_usd: self.reserved_usd,
            total_cash_usd: self.total_cash_usd(),
            ts_ms: now_ms,
        }
    }

    pub fn position_qty(&self, instrument_id: &str) -> Decimal {
        self.positions
            .get(instrument_id)
            .map(|p| p.quantity)
            .unwrap_or(Decimal::ZERO)
    }

    pub fn block_new_risk(&mut self, reason: impl Into<String>) {
        self.new_risk_blocked = true;
        self.risk_block_reasons.push(reason.into());
    }
}

#[derive(Debug, Clone)]
pub struct KernelOrderEntry {
    pub machine: UnifiedOrderMachine,
    pub pinned_rules: InstrumentTradingRules,
    pub reserved_usd: Decimal,
    pub reserved_shares: Decimal,
}

/// Summary of deterministic WAL crash recovery (P0-B).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoverySummary {
    pub safely_released_unposted: Vec<ClientOrderId>,
    pub held_for_reconciliation: Vec<ClientOrderId>,
    pub already_terminal: Vec<ClientOrderId>,
    pub recovered_reports_applied: usize,
}

/// Outcome of reconciling Core's authoritative ledger with venue snapshots (P0-C).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileOutcome {
    pub balance_outcome: BalanceReconciliationOutcome,
    pub unknown_venue_orders: Vec<ExternalOrderId>,
    pub reconciled_orders: usize,
    pub snapshot: VenueReconcileSnapshot,
}

/// Unified trading kernel operating exclusively over `Arc<dyn ExecutionVenue>`.
pub struct UnifiedExecutionKernel {
    venue: Arc<dyn ExecutionVenue>,
    limits: UnifiedRiskLimits,
    next_cmd_num: u64,
    accounts: HashMap<String, CoreAccountLedger>,
    orders: HashMap<ClientOrderId, KernelOrderEntry>,
    wal: Vec<ReservationWalRecord>,
    /// Immutable effective capability snapshots keyed by `(account_id, instrument_id)`.
    /// Hot path reads exclusively from this map with ZERO remote I/O.
    capability_snapshots: HashMap<(String, String), EffectiveCapabilitySnapshot>,
    /// Opt-in strict capability pre-flight gate. Defaults to `false` to preserve
    /// existing Live/Dry baseline behavior until explicitly enabled or a snapshot
    /// is negotiated for the `(account_id, instrument_id)` pair.
    capability_preflight_enabled: bool,
    audit_logger: ExecutionAuditLogger,
}

impl UnifiedExecutionKernel {
    pub fn new(venue: Arc<dyn ExecutionVenue>, limits: UnifiedRiskLimits) -> Self {
        Self {
            venue,
            limits,
            next_cmd_num: 0,
            accounts: HashMap::new(),
            orders: HashMap::new(),
            wal: Vec::new(),
            capability_snapshots: HashMap::new(),
            capability_preflight_enabled: false,
            audit_logger: ExecutionAuditLogger::tracing_only(),
        }
    }

    /// Enable or disable strict capability pre-flight validation on `submit_intent`.
    pub fn with_capability_preflight(mut self, enabled: bool) -> Self {
        self.capability_preflight_enabled = enabled;
        self
    }

    /// Attach a durable `ExecutionAuditLogger` (used to record `CapabilityChanged` events).
    pub fn with_audit_logger(mut self, logger: ExecutionAuditLogger) -> Self {
        self.audit_logger = logger;
        self
    }

    pub fn audit_logger(&self) -> &ExecutionAuditLogger {
        &self.audit_logger
    }

    /// Negotiate and pin an immutable `EffectiveCapabilitySnapshot` from the
    /// venue's capabilities, instrument rules, and account permissions.
    pub fn negotiate_capability_snapshot(
        &mut self,
        account_id: &str,
        instrument_id: &str,
        now_ms: i64,
    ) -> Option<EffectiveCapabilitySnapshot> {
        let rules = self.venue.instrument_rules(instrument_id, now_ms)?;
        let caps = self.venue.capabilities(account_id);
        let perms = self.venue.account_permissions(account_id);
        let snapshot = CapabilityNegotiator::negotiate(
            Arc::new(caps),
            Arc::new(rules),
            Arc::new(perms),
            now_ms,
        );
        self.capability_snapshots.insert(
            (account_id.to_string(), instrument_id.to_string()),
            snapshot.clone(),
        );
        Some(snapshot)
    }

    /// Register a pre-negotiated immutable `EffectiveCapabilitySnapshot`.
    pub fn register_capability_snapshot(&mut self, snapshot: EffectiveCapabilitySnapshot) {
        self.capability_snapshots.insert(
            (snapshot.account_id.clone(), snapshot.instrument_id.clone()),
            snapshot,
        );
    }

    /// Inspect the pinned `EffectiveCapabilitySnapshot` for `(account_id, instrument_id)`.
    pub fn capability_snapshot(
        &self,
        account_id: &str,
        instrument_id: &str,
    ) -> Option<&EffectiveCapabilitySnapshot> {
        self.capability_snapshots
            .get(&(account_id.to_string(), instrument_id.to_string()))
    }

    /// Apply a dynamic `VenueCapabilities` update to a negotiated snapshot,
    /// atomically swapping the hot-path snapshot and persisting a
    /// `CapabilityChanged` record to the `unified_exec` audit log.
    pub fn apply_capability_change(
        &mut self,
        account_id: &str,
        instrument_id: &str,
        new_capabilities: Arc<VenueCapabilities>,
        reason: impl Into<String>,
        changed_at_ms: i64,
    ) -> Option<CapabilityChangeEvent> {
        let key = (account_id.to_string(), instrument_id.to_string());
        let current = self.capability_snapshots.get(&key)?;
        let (next, event) =
            current.with_updated_capabilities(new_capabilities, reason, changed_at_ms);
        self.capability_snapshots.insert(key, next);
        self.audit_logger
            .record_capability_change(&event, GrayscaleStage::FullLive);
        Some(event)
    }

    pub fn venue(&self) -> &Arc<dyn ExecutionVenue> {
        &self.venue
    }

    pub fn seed_account_cash(&mut self, account_id: &str, amount_usd: Decimal) {
        let acct = self.accounts.entry(account_id.to_string()).or_default();
        acct.available_usd += amount_usd;
    }

    pub fn seed_account_position(
        &mut self,
        account_id: &str,
        instrument_id: &str,
        quantity: Decimal,
        avg_entry_price: Decimal,
    ) {
        if quantity <= Decimal::ZERO {
            return;
        }
        let acct = self.accounts.entry(account_id.to_string()).or_default();
        acct.positions.insert(
            instrument_id.to_string(),
            CorePositionEntry {
                quantity,
                avg_entry_price,
                cost_basis_usd: quantity * avg_entry_price,
            },
        );
    }

    pub fn account(&self, account_id: &str) -> Option<&CoreAccountLedger> {
        self.accounts.get(account_id)
    }

    pub fn order(&self, client_order_id: &ClientOrderId) -> Option<&KernelOrderEntry> {
        self.orders.get(client_order_id)
    }

    pub fn wal_records(&self) -> &[ReservationWalRecord] {
        &self.wal
    }

    fn next_command_id(&mut self) -> CommandId {
        self.next_cmd_num += 1;
        CommandId::new(format!("uk-cmd-{}", self.next_cmd_num))
    }

    /// Submit an order intent through the unified pipeline:
    /// Rules Validation -> RiskGate -> Durable WAL Reserve -> Venue Place.
    pub async fn submit_intent(
        &mut self,
        intent: UnifiedOrderIntent,
    ) -> Result<ClientOrderId, KernelError> {
        // 1. Idempotency: duplicate ClientOrderId returns existing handle without double reserve.
        if self.orders.contains_key(&intent.client_order_id) {
            return Ok(intent.client_order_id);
        }

        // 2. Bounded queue backpressure check.
        let active_orders = self
            .orders
            .values()
            .filter(|o| !o.machine.state.is_terminal())
            .count();
        if active_orders >= self.limits.max_pending_orders {
            return Err(KernelError::QueueFull {
                current: active_orders,
                limit: self.limits.max_pending_orders,
            });
        }

        // 3. Risk block check: blocks NEW risk (`Open`), preserves `ReduceOnly`/`FullClose`.
        if matches!(intent.semantic, OrderSemantic::Open)
            && self
                .accounts
                .get(&intent.account_id)
                .is_some_and(|a| a.new_risk_blocked)
        {
            return Err(KernelError::RiskBlocked(
                "new risk is blocked pending reconciliation or anomaly resolution".to_string(),
            ));
        }

        // Compute live position quantity for semantic validation.
        let pos_qty = self
            .accounts
            .get(&intent.account_id)
            .map(|a| a.position_qty(&intent.instrument_id))
            .unwrap_or(Decimal::ZERO);
        let semantic = match intent.semantic {
            OrderSemantic::Open => OrderSemantic::Open,
            OrderSemantic::ReduceOnly { .. } => OrderSemantic::ReduceOnly {
                current_position_qty: pos_qty,
            },
            OrderSemantic::FullClose { .. } => OrderSemantic::FullClose {
                current_position_qty: pos_qty,
            },
        };

        // 4. Pre-flight validation in strict R6 order:
        //    Capability -> InstrumentRules -> AccountPermissions (zero remote I/O on hot path).
        let snap_key = (intent.account_id.clone(), intent.instrument_id.clone());
        let (validated, pinned_rules) =
            if let Some(snapshot) = self.capability_snapshots.get(&snap_key) {
                let v = snapshot
                    .validate_order_intent(
                        intent.order_type,
                        intent.price,
                        intent.quantity,
                        semantic,
                        intent.created_at_ms,
                    )
                    .map_err(KernelError::CapabilityPreflight)?;
                (v, snapshot.rules().clone())
            } else if self.capability_preflight_enabled && matches!(semantic, OrderSemantic::Open) {
                return Err(KernelError::CapabilityPreflight(
                    UnifiedPreFlightError::SnapshotInvalid {
                        status: ValidationStatus::Invalid {
                            reason: "missing_effective_capability_snapshot".to_string(),
                        },
                    },
                ));
            } else {
                // Legacy/default path (or ReduceOnly/FullClose fallback when snapshot absent):
                // fetch active instrument rules (fail-closed if missing/expired).
                let rules = self
                    .venue
                    .instrument_rules(&intent.instrument_id, intent.created_at_ms);
                let v = validate_and_normalize_order(
                    rules.as_ref(),
                    intent.order_type,
                    intent.price,
                    intent.quantity,
                    semantic,
                    intent.created_at_ms,
                )
                .map_err(KernelError::RuleValidation)?;
                let pinned = rules.expect("validated rules must be Some");
                (v, pinned)
            };

        // 5. Unified notional risk gate.
        let notional = validated.price * validated.normalized_qty;
        if matches!(semantic, OrderSemantic::Open) && notional > self.limits.max_order_notional_usd
        {
            return Err(KernelError::RiskBlocked(format!(
                "order notional {notional} exceeds max_order_notional_usd {}",
                self.limits.max_order_notional_usd
            )));
        }
        let open_notional: Decimal = self
            .orders
            .values()
            .filter(|o| o.machine.account_id == intent.account_id && !o.machine.state.is_terminal())
            .map(|o| o.machine.remaining_qty() * o.machine.limit_price)
            .sum();
        if matches!(semantic, OrderSemantic::Open)
            && open_notional + notional > self.limits.max_account_open_notional_usd
        {
            return Err(KernelError::RiskBlocked(format!(
                "open notional {} exceeds max_account_open_notional_usd {}",
                open_notional + notional,
                self.limits.max_account_open_notional_usd
            )));
        }

        // 6. Create unified state machine: Created -> Validated -> Reserved.
        let mut machine = UnifiedOrderMachine::new(NewUnifiedOrder {
            client_order_id: intent.client_order_id.clone(),
            account_id: intent.account_id.clone(),
            instrument_id: intent.instrument_id.clone(),
            side: intent.side,
            limit_price: validated.price,
            order_qty: validated.normalized_qty,
            rule_version: validated.rule_version.clone(),
            now_ms: intent.created_at_ms,
        });
        machine
            .mark_validated(intent.created_at_ms)
            .map_err(|e| KernelError::InvalidStateTransition(e.reason))?;

        // 7. Authoritative Core ledger reservation + WAL ReservationCommitted (P0-B).
        let (need_usd, need_shares) = match intent.side {
            Side::Buy => (notional, Decimal::ZERO),
            Side::Sell => (Decimal::ZERO, validated.normalized_qty),
        };
        {
            let acct = self.accounts.entry(intent.account_id.clone()).or_default();
            if need_usd > Decimal::ZERO {
                if acct.available_usd < need_usd {
                    return Err(KernelError::InsufficientAvailableCash {
                        available: acct.available_usd,
                        required: need_usd,
                    });
                }
                acct.available_usd -= need_usd;
                acct.reserved_usd += need_usd;
            }
            if need_shares > Decimal::ZERO {
                let held = acct.position_qty(&intent.instrument_id);
                let already_res = acct
                    .reserved_shares
                    .get(&intent.instrument_id)
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                let free_shares = held - already_res;
                if free_shares < need_shares {
                    return Err(KernelError::InsufficientAvailableShares {
                        available: free_shares,
                        required: need_shares,
                    });
                }
                *acct
                    .reserved_shares
                    .entry(intent.instrument_id.clone())
                    .or_insert(Decimal::ZERO) += need_shares;
            }
        }
        machine
            .mark_reserved(intent.created_at_ms)
            .map_err(|e| KernelError::InvalidStateTransition(e.reason))?;
        self.wal.push(ReservationWalRecord {
            client_order_id: intent.client_order_id.clone(),
            account_id: intent.account_id.clone(),
            rule_version: validated.rule_version.clone(),
            reserved_notional_usd: need_usd,
            phase: PersistencePhase::ReservationCommitted,
            ts_ms: intent.created_at_ms,
        });

        // 8. Transition to Submitted + WAL SubmissionDispatched BEFORE venue I/O.
        machine
            .mark_submitted(intent.created_at_ms)
            .map_err(|e| KernelError::InvalidStateTransition(e.reason))?;
        self.wal.push(ReservationWalRecord {
            client_order_id: intent.client_order_id.clone(),
            account_id: intent.account_id.clone(),
            rule_version: validated.rule_version.clone(),
            reserved_notional_usd: need_usd,
            phase: PersistencePhase::SubmissionDispatched,
            ts_ms: intent.created_at_ms,
        });

        self.orders.insert(
            intent.client_order_id.clone(),
            KernelOrderEntry {
                machine,
                pinned_rules,
                reserved_usd: need_usd,
                reserved_shares: need_shares,
            },
        );

        // 9. Dispatch to ExecutionVenue (Dry or Live transparently).
        let cmd = PlaceOrderCommand {
            command_id: self.next_command_id(),
            client_order_id: intent.client_order_id.clone(),
            account_id: intent.account_id.clone(),
            instrument_id: intent.instrument_id.clone(),
            side: intent.side,
            order_type: intent.order_type,
            price: validated.price,
            quantity: validated.normalized_qty,
            semantic,
            rule_version: validated.rule_version,
            created_at_ms: intent.created_at_ms,
        };

        match self.venue.place_order(cmd).await {
            Ok(_ack) => Ok(intent.client_order_id),
            Err(e) => {
                // Network/transport failure after SubmissionDispatched NEVER assumes rejection
                // and NEVER releases reserved funds: enter ReconciliationRequired.
                let timeout_report = ExecutionReport {
                    seq: 0,
                    venue_id: self.venue.venue_id().to_string(),
                    account_id: intent.account_id.clone(),
                    client_order_id: intent.client_order_id.clone(),
                    ts_ms: intent.created_at_ms,
                    kind: ExecutionReportKind::PlaceTimeoutUnknown {
                        reason: format!("{:?}: {}", e.code, e.message),
                    },
                };
                let _ = self.apply_report(&timeout_report);
                if e.code != CoreErrorCode::Timeout
                    && let Some(acct) = self.accounts.get_mut(&intent.account_id)
                {
                    acct.reconciliation_required = true;
                }
                Err(KernelError::VenueError(e))
            }
        }
    }

    /// Request cancellation of an order. Transitions to `CancelPending` and
    /// NEVER releases reserved funds until `CancelCommandAcknowledged` arrives.
    pub async fn request_cancel(
        &mut self,
        account_id: &str,
        client_order_id: &ClientOrderId,
        reason: &str,
        now_ms: i64,
    ) -> Result<(), KernelError> {
        let venue_order_id = {
            let entry = self
                .orders
                .get_mut(client_order_id)
                .ok_or_else(|| KernelError::OrderNotFound(client_order_id.clone()))?;
            entry
                .machine
                .request_cancel(now_ms)
                .map_err(|e| KernelError::InvalidStateTransition(e.reason))?;
            entry.machine.venue_order_id.clone()
        };

        let cmd = CancelOrderCommand {
            command_id: self.next_command_id(),
            client_order_id: client_order_id.clone(),
            venue_order_id,
            account_id: account_id.to_string(),
            reason: reason.to_string(),
            requested_at_ms: now_ms,
        };
        match self.venue.cancel_order(cmd).await {
            Ok(_) => Ok(()),
            Err(e) => {
                // Cancel transport timeout/error keeps CancelPending (reserve held)
                // and flags reconciliation.
                if let Some(acct) = self.accounts.get_mut(account_id) {
                    acct.reconciliation_required = true;
                }
                Err(KernelError::VenueError(e))
            }
        }
    }

    /// Execute a strictly NON-ATOMIC `CancelThenReplace` order amendment (Phase C5).
    ///
    /// Safety invariants enforced (R6 Hard Condition 4):
    /// 1. Never declares atomicity (`atomic: false`).
    /// 2. Original reservation is NEVER released until the cancel reaches a
    ///    confirmed terminal state.
    /// 3. Concurrent partial fills received while cancel is in flight are
    ///    applied first, and the replacement quantity is recalculated as
    ///    `target_total_qty - filled_qty`.
    /// 4. If cancel fails, times out, or remains non-terminal, replacement is
    ///    aborted immediately and the account/order enters
    ///    `ReconciliationRequired` with zero double exposure.
    pub async fn amend_order_cancel_then_replace(
        &mut self,
        req: AmendOrderRequest,
    ) -> Result<AmendOutcome, KernelError> {
        let (instrument_id, side, current_state, current_filled) = {
            let entry = self
                .orders
                .get(&req.original_client_order_id)
                .ok_or_else(|| KernelError::OrderNotFound(req.original_client_order_id.clone()))?;
            (
                entry.machine.instrument_id.clone(),
                entry.machine.side,
                entry.machine.state,
                entry.machine.filled_qty,
            )
        };

        if current_state == UnifiedOrderState::Filled {
            return Ok(AmendOutcome::AbortedOriginalAlreadyFilled {
                original_client_order_id: req.original_client_order_id,
                filled_qty: current_filled,
            });
        }
        if current_state.is_terminal() {
            return Err(KernelError::InvalidStateTransition(format!(
                "cannot amend terminal order in state {current_state:?}"
            )));
        }

        // Step 1: Request cancel. If transport fails, NEVER submit replacement.
        if let Err(e) = self
            .request_cancel(
                &req.account_id,
                &req.original_client_order_id,
                "cancel_then_replace",
                req.requested_at_ms,
            )
            .await
        {
            if let Some(entry) = self.orders.get_mut(&req.original_client_order_id)
                && !entry.machine.state.is_terminal()
            {
                entry.machine.state = UnifiedOrderState::ReconciliationRequired;
            }
            if let Some(acct) = self.accounts.get_mut(&req.account_id) {
                acct.reconciliation_required = true;
            }
            return Ok(AmendOutcome::AbortedCancelIncompleteReconcileRequired {
                original_client_order_id: req.original_client_order_id,
                observed_state: UnifiedOrderState::ReconciliationRequired,
                reason: format!("cancel dispatch failed: {e:?}"),
            });
        }

        // Step 2: Poll & apply all execution reports (including concurrent partial fills).
        if let Err(e) = self.poll_and_apply_reports(&req.account_id).await {
            if let Some(entry) = self.orders.get_mut(&req.original_client_order_id)
                && !entry.machine.state.is_terminal()
            {
                entry.machine.state = UnifiedOrderState::ReconciliationRequired;
            }
            if let Some(acct) = self.accounts.get_mut(&req.account_id) {
                acct.reconciliation_required = true;
            }
            return Ok(AmendOutcome::AbortedCancelIncompleteReconcileRequired {
                original_client_order_id: req.original_client_order_id,
                observed_state: UnifiedOrderState::ReconciliationRequired,
                reason: format!("report poll failed during cancel_then_replace: {e:?}"),
            });
        }

        // Step 3: Verify original order reached a confirmed terminal state.
        let (post_state, post_filled) = {
            let entry = self
                .orders
                .get(&req.original_client_order_id)
                .ok_or_else(|| KernelError::OrderNotFound(req.original_client_order_id.clone()))?;
            (entry.machine.state, entry.machine.filled_qty)
        };

        if post_state == UnifiedOrderState::Filled {
            return Ok(AmendOutcome::AbortedOriginalAlreadyFilled {
                original_client_order_id: req.original_client_order_id,
                filled_qty: post_filled,
            });
        }

        if !post_state.is_terminal() {
            if let Some(entry) = self.orders.get_mut(&req.original_client_order_id) {
                entry.machine.state = UnifiedOrderState::ReconciliationRequired;
            }
            if let Some(acct) = self.accounts.get_mut(&req.account_id) {
                acct.reconciliation_required = true;
            }
            return Ok(AmendOutcome::AbortedCancelIncompleteReconcileRequired {
                original_client_order_id: req.original_client_order_id,
                observed_state: UnifiedOrderState::ReconciliationRequired,
                reason: format!(
                    "cancel did not reach terminal state (observed {post_state:?}); aborting replacement"
                ),
            });
        }

        // Step 4: Recalculate remaining qty after any concurrent partial fills.
        let remaining_qty = compute_cancel_replace_remaining_qty(req.target_total_qty, post_filled);
        if remaining_qty <= Decimal::ZERO {
            return Ok(AmendOutcome::AbortedOriginalAlreadyFilled {
                original_client_order_id: req.original_client_order_id,
                filled_qty: post_filled,
            });
        }

        // Step 5: Submit replacement leg for exact remaining quantity.
        let replacement_cid = self
            .submit_intent(UnifiedOrderIntent {
                client_order_id: req.replacement_client_order_id,
                account_id: req.account_id,
                instrument_id,
                side,
                order_type: req.order_type,
                price: req.new_price,
                quantity: remaining_qty,
                semantic: OrderSemantic::Open,
                created_at_ms: req.requested_at_ms,
            })
            .await?;

        Ok(AmendOutcome::ReplacedViaCancelThenReplace {
            original_client_order_id: req.original_client_order_id,
            replacement_client_order_id: replacement_cid,
            recalculated_remaining_qty: remaining_qty,
            atomic: false,
        })
    }

    /// Poll new execution reports from the venue and apply them sequentially.
    pub async fn poll_and_apply_reports(&mut self, account_id: &str) -> Result<usize, KernelError> {
        let since_seq = self
            .accounts
            .get(account_id)
            .map(|a| a.last_report_seq)
            .unwrap_or(0);
        let reports = self
            .venue
            .poll_reports(account_id, since_seq)
            .await
            .map_err(KernelError::VenueError)?;
        let count = reports.len();
        for report in &reports {
            self.apply_report(report)?;
        }
        Ok(count)
    }

    /// Apply a single authoritative `ExecutionReport` to the order state machine
    /// and the single authoritative `CoreAccountLedger`.
    pub fn apply_report(
        &mut self,
        report: &ExecutionReport,
    ) -> Result<TransitionEffects, KernelError> {
        if let Some(acct) = self.accounts.get_mut(&report.account_id)
            && report.seq > acct.last_report_seq
        {
            acct.last_report_seq = report.seq;
        }

        let Some(entry) = self.orders.get_mut(&report.client_order_id) else {
            // Unknown order reported by venue: NEVER ignore; block new risk + trigger reconcile.
            let acct = self.accounts.entry(report.account_id.clone()).or_default();
            acct.block_new_risk(format!("unknown_venue_order: {}", report.client_order_id));
            acct.reconciliation_required = true;
            return Ok(TransitionEffects {
                anomalies: vec![VenueAnomalyKind::UnknownVenueOrder],
                block_new_risk: true,
                trigger_reconciliation: true,
                ..Default::default()
            });
        };

        let pinned_rules = entry.pinned_rules.clone();
        let side = entry.machine.side;
        let instrument_id = entry.machine.instrument_id.clone();
        let limit_price = entry.machine.limit_price;
        let rule_version = entry.machine.rule_version.clone();

        let mut effects = entry
            .machine
            .apply_report(report, Some(&pinned_rules))
            .map_err(|e| KernelError::InvalidStateTransition(e.reason))?;

        if effects.duplicate_ignored {
            return Ok(effects);
        }

        // R6 Resolution 2: Real venue fills are ALWAYS booked faithfully. If a
        // PartialFill arrives when the venue's capability snapshot declared
        // `order.partial_fill` unsupported/unavailable/unknown, book the fill
        // AND flag `CapabilityViolation` + block new risk + trigger reconcile.
        if matches!(report.kind, ExecutionReportKind::PartialFill { .. })
            && let Some(snap) = self
                .capability_snapshots
                .get(&(report.account_id.clone(), instrument_id.clone()))
            && !snap.capabilities().order.partial_fill.allows_new_risk()
        {
            effects
                .anomalies
                .push(VenueAnomalyKind::CapabilityViolation);
            effects.block_new_risk = true;
            effects.trigger_reconciliation = true;
        }

        let is_now_terminal = entry.machine.state.is_terminal();

        // Apply fill accounting delta to Core's authoritative ledger.
        if let Some(ref delta) = effects.accounting_delta {
            let acct = self.accounts.entry(report.account_id.clone()).or_default();
            acct.fees_paid_usd += delta.fee_usd;

            match side {
                Side::Buy => {
                    let release_from_order = (limit_price * delta.fill_qty).min(entry.reserved_usd);
                    entry.reserved_usd -= release_from_order;
                    let release_from_acct = release_from_order.min(acct.reserved_usd);
                    acct.reserved_usd -= release_from_acct;

                    let actual_cost = delta.fill_price * delta.fill_qty + delta.fee_usd;
                    acct.available_usd += release_from_acct - actual_cost;

                    let pos = acct
                        .positions
                        .entry(instrument_id.clone())
                        .or_insert_with(|| CorePositionEntry {
                            quantity: Decimal::ZERO,
                            avg_entry_price: Decimal::ZERO,
                            cost_basis_usd: Decimal::ZERO,
                        });
                    pos.quantity += delta.fill_qty;
                    pos.cost_basis_usd += delta.fill_price * delta.fill_qty;
                    if pos.quantity > Decimal::ZERO {
                        pos.avg_entry_price = (pos.cost_basis_usd / pos.quantity).round_dp(6);
                    }
                }
                Side::Sell => {
                    let release_shares = delta.fill_qty.min(entry.reserved_shares);
                    entry.reserved_shares -= release_shares;
                    if let Some(acct_res) = acct.reserved_shares.get_mut(&instrument_id) {
                        *acct_res = (*acct_res - release_shares).max(Decimal::ZERO);
                        if acct_res.is_zero() {
                            acct.reserved_shares.remove(&instrument_id);
                        }
                    }

                    let proceeds = delta.fill_price * delta.fill_qty - delta.fee_usd;
                    acct.available_usd += proceeds;

                    if let Some(pos) = acct.positions.get_mut(&instrument_id) {
                        let avg = pos.avg_entry_price;
                        let closed_qty = delta.fill_qty.min(pos.quantity);
                        let cost_removed = avg * closed_qty;
                        pos.quantity -= closed_qty;
                        pos.cost_basis_usd = (pos.cost_basis_usd - cost_removed).max(Decimal::ZERO);
                        acct.realized_pnl_usd +=
                            (delta.fill_price - avg) * closed_qty - delta.fee_usd;

                        if pos.quantity.is_zero() {
                            acct.positions.remove(&instrument_id);
                        } else if pos.quantity < pinned_rules.submission.quantity_step {
                            // R6 #4: NEVER zero out non-zero residual dust!
                            // Move into Dust Position Quarantine with full original qty & cost.
                            let residual = acct.positions.remove(&instrument_id).unwrap();
                            acct.dust_quarantine.push(DustQuarantineRecord {
                                account_id: report.account_id.clone(),
                                venue_id: report.venue_id.clone(),
                                instrument_id: instrument_id.clone(),
                                original_qty: residual.quantity,
                                original_cost_usd: residual.cost_basis_usd,
                                rule_version: rule_version.clone(),
                                quarantined_at_ms: report.ts_ms,
                                status: DustQuarantineStatus::Quarantined,
                            });
                        }
                    }
                }
            }
        }

        // Release remaining reservation ONLY on confirmed terminal state.
        if is_now_terminal
            && (entry.reserved_usd > Decimal::ZERO || entry.reserved_shares > Decimal::ZERO)
        {
            let acct = self.accounts.entry(report.account_id.clone()).or_default();
            if entry.reserved_usd > Decimal::ZERO {
                let rel = entry.reserved_usd.min(acct.reserved_usd);
                acct.reserved_usd -= rel;
                acct.available_usd += rel;
                entry.reserved_usd = Decimal::ZERO;
            }
            if entry.reserved_shares > Decimal::ZERO {
                if let Some(acct_res) = acct.reserved_shares.get_mut(&instrument_id) {
                    *acct_res = (*acct_res - entry.reserved_shares).max(Decimal::ZERO);
                    if acct_res.is_zero() {
                        acct.reserved_shares.remove(&instrument_id);
                    }
                }
                entry.reserved_shares = Decimal::ZERO;
            }
        }

        if is_now_terminal {
            self.wal.push(ReservationWalRecord {
                client_order_id: report.client_order_id.clone(),
                account_id: report.account_id.clone(),
                rule_version,
                reserved_notional_usd: Decimal::ZERO,
                phase: PersistencePhase::TerminalSettled,
                ts_ms: report.ts_ms,
            });
        }

        if effects.block_new_risk || effects.trigger_reconciliation {
            let acct = self.accounts.entry(report.account_id.clone()).or_default();
            if effects.block_new_risk {
                acct.block_new_risk(format!("anomalies: {:?}", effects.anomalies));
            }
            if effects.trigger_reconciliation {
                acct.reconciliation_required = true;
            }
        }

        Ok(effects)
    }

    /// Manually quarantine an existing untradeable dust holding (e.g. imported
    /// legacy balance < `quantity_step`) without zeroing out its asset value.
    pub fn quarantine_dust_position(
        &mut self,
        account_id: &str,
        instrument_id: &str,
        rule_version: RuleVersionId,
        now_ms: i64,
    ) -> Option<DustQuarantineRecord> {
        let acct = self.accounts.get_mut(account_id)?;
        let pos = acct.positions.remove(instrument_id)?;
        let rec = DustQuarantineRecord {
            account_id: account_id.to_string(),
            venue_id: self.venue.venue_id().to_string(),
            instrument_id: instrument_id.to_string(),
            original_qty: pos.quantity,
            original_cost_usd: pos.cost_basis_usd,
            rule_version,
            quarantined_at_ms: now_ms,
            status: DustQuarantineStatus::Quarantined,
        };
        acct.dust_quarantine.push(rec.clone());
        Some(rec)
    }

    /// Explicitly close a quarantined dust position ONLY with an audit reference.
    pub fn dispose_dust_with_audit(
        &mut self,
        account_id: &str,
        instrument_id: &str,
        audit_ref: impl Into<String>,
        reason: impl Into<String>,
        closed_at_ms: i64,
    ) -> bool {
        let Some(acct) = self.accounts.get_mut(account_id) else {
            return false;
        };
        for rec in &mut acct.dust_quarantine {
            if rec.instrument_id == instrument_id
                && !matches!(rec.status, DustQuarantineStatus::DisposedWithAudit { .. })
            {
                rec.status = DustQuarantineStatus::DisposedWithAudit {
                    audit_ref: audit_ref.into(),
                    reason: reason.into(),
                    closed_at_ms,
                };
                return true;
            }
        }
        false
    }

    /// Inject a simulated crash-window WAL record (used for P0-B crash recovery tests).
    pub fn inject_wal_for_recovery(&mut self, record: ReservationWalRecord) {
        self.wal.push(record);
    }

    /// Deterministic WAL recovery after process crash (P0-B):
    /// - `ReservationCommitted` (before dispatch): safely release local reserve.
    /// - `SubmissionDispatched` (after dispatch): hold reserve, mark
    ///   `ReconciliationRequired`, and pull missed reports via `venue.recover(...)`.
    pub async fn recover_from_wal(
        &mut self,
        account_id: &str,
        now_ms: i64,
    ) -> Result<RecoverySummary, KernelError> {
        // Determine latest WAL phase per ClientOrderId for this account.
        let mut latest_by_cid: BTreeMap<ClientOrderId, ReservationWalRecord> = BTreeMap::new();
        for rec in &self.wal {
            if rec.account_id == account_id {
                latest_by_cid.insert(rec.client_order_id.clone(), rec.clone());
            }
        }

        let mut summary = RecoverySummary::default();
        for (cid, rec) in latest_by_cid {
            match rec.recovery_directive() {
                CrashRecoveryDirective::SafeReleaseUnpostedReservation => {
                    if let Some(entry) = self.orders.get_mut(&cid) {
                        if entry.reserved_usd > Decimal::ZERO {
                            let acct = self.accounts.entry(account_id.to_string()).or_default();
                            let rel = entry.reserved_usd.min(acct.reserved_usd);
                            acct.reserved_usd -= rel;
                            acct.available_usd += rel;
                            entry.reserved_usd = Decimal::ZERO;
                        }
                        entry.machine.state = UnifiedOrderState::Rejected;
                    } else if rec.reserved_notional_usd > Decimal::ZERO {
                        let acct = self.accounts.entry(account_id.to_string()).or_default();
                        let rel = rec.reserved_notional_usd.min(acct.reserved_usd);
                        acct.reserved_usd -= rel;
                        acct.available_usd += rel;
                    }
                    self.wal.push(ReservationWalRecord {
                        client_order_id: cid.clone(),
                        account_id: account_id.to_string(),
                        rule_version: rec.rule_version,
                        reserved_notional_usd: Decimal::ZERO,
                        phase: PersistencePhase::TerminalSettled,
                        ts_ms: now_ms,
                    });
                    summary.safely_released_unposted.push(cid);
                }
                CrashRecoveryDirective::HoldReserveAndReconcileVenue => {
                    if let Some(entry) = self.orders.get_mut(&cid)
                        && !entry.machine.state.is_terminal()
                    {
                        entry.machine.state = UnifiedOrderState::ReconciliationRequired;
                    }
                    let acct = self.accounts.entry(account_id.to_string()).or_default();
                    acct.reconciliation_required = true;
                    summary.held_for_reconciliation.push(cid);
                }
                CrashRecoveryDirective::NoOpTerminal => {
                    summary.already_terminal.push(cid);
                }
            }
        }

        // Pull missed execution reports from venue since last known seq.
        let since_seq = self
            .accounts
            .get(account_id)
            .map(|a| a.last_report_seq)
            .unwrap_or(0);
        let recovered = self
            .venue
            .recover(account_id, since_seq)
            .await
            .map_err(KernelError::VenueError)?;
        summary.recovered_reports_applied = recovered.len();
        for rep in &recovered {
            self.apply_report(rep)?;
        }

        Ok(summary)
    }

    /// Reconcile Core's authoritative ledger with the venue snapshot (P0-C).
    /// NEVER silently overwrites local cash balance: divergence blocks new risk
    /// while preserving cancel/reduce/reconcile paths.
    pub async fn reconcile_with_venue(
        &mut self,
        account_id: &str,
    ) -> Result<ReconcileOutcome, KernelError> {
        let snapshot = self
            .venue
            .reconcile(account_id)
            .await
            .map_err(KernelError::VenueError)?;

        let mut unknown_venue_orders = Vec::new();
        let mut reconciled_orders = 0usize;

        for vo in &snapshot.open_orders {
            let known = vo
                .client_order_id
                .as_ref()
                .is_some_and(|cid| self.orders.contains_key(cid))
                || self
                    .orders
                    .values()
                    .any(|o| o.machine.venue_order_id.as_ref() == Some(&vo.venue_order_id));
            if !known {
                unknown_venue_orders.push(vo.venue_order_id.clone());
            } else if let Some(cid) = &vo.client_order_id
                && let Some(entry) = self.orders.get_mut(cid)
            {
                if entry.machine.venue_order_id.is_none() {
                    entry.machine.venue_order_id = Some(vo.venue_order_id.clone());
                }
                if entry.machine.state == UnifiedOrderState::ReconciliationRequired {
                    entry.machine.state = vo.state;
                }
                reconciled_orders += 1;
            }
        }

        // Also query any locally stuck ReconciliationRequired orders to see if venue has them.
        let stuck_cids: Vec<ClientOrderId> = self
            .orders
            .iter()
            .filter(|(_, e)| {
                e.machine.account_id == account_id
                    && e.machine.state == UnifiedOrderState::ReconciliationRequired
            })
            .map(|(cid, _)| cid.clone())
            .collect();
        for cid in stuck_cids {
            if let Ok(Some(vo)) = self
                .venue
                .query_order(OrderLookupKey::ByClientOrderId(cid.clone()))
                .await
                && let Some(entry) = self.orders.get_mut(&cid)
            {
                entry.machine.venue_order_id = Some(vo.venue_order_id);
                if vo.state == UnifiedOrderState::Acknowledged
                    || vo.state == UnifiedOrderState::PartiallyFilled
                {
                    entry.machine.state = vo.state;
                    reconciled_orders += 1;
                }
            }
        }

        let core_snap = self
            .accounts
            .entry(account_id.to_string())
            .or_default()
            .snapshot(account_id, snapshot.observed_at_ms);
        let balance_outcome = evaluate_balance_divergence(
            &core_snap,
            &snapshot.balances,
            self.limits.balance_divergence_tolerance_usd,
        );

        let acct = self.accounts.entry(account_id.to_string()).or_default();
        if !unknown_venue_orders.is_empty() {
            acct.block_new_risk(format!("unknown_venue_orders: {unknown_venue_orders:?}"));
            acct.reconciliation_required = true;
        }
        match &balance_outcome {
            BalanceReconciliationOutcome::DivergenceDetected { delta_usd, .. } => {
                // P0-C: NEVER overwrite local cash! Block new risk, keep cancel/reduce open.
                acct.block_new_risk(format!("balance_divergence_usd={delta_usd}"));
                acct.reconciliation_required = true;
            }
            BalanceReconciliationOutcome::Aligned { .. } if unknown_venue_orders.is_empty() => {
                acct.reconciliation_required = false;
            }
            _ => {}
        }

        Ok(ReconcileOutcome {
            balance_outcome,
            unknown_venue_orders,
            reconciled_orders,
            snapshot,
        })
    }

    /// Assert all 7 core ledger invariants for `account_id`.
    /// Returns `Err(violation_message)` if any invariant is breached.
    pub fn verify_ledger_invariants(&self, account_id: &str) -> Result<(), String> {
        let Some(acct) = self.accounts.get(account_id) else {
            return Ok(());
        };

        // Invariant 1: available_usd >= 0 unless an explicit anomaly blocked new risk.
        if acct.available_usd < Decimal::ZERO && !acct.new_risk_blocked {
            return Err(format!(
                "invariant 1 breached: negative available_usd={} without risk block",
                acct.available_usd
            ));
        }

        // Invariant 2: reserved_usd >= 0 and equals exact sum of active buy order reserves.
        if acct.reserved_usd < Decimal::ZERO {
            return Err(format!(
                "invariant 2 breached: negative reserved_usd={}",
                acct.reserved_usd
            ));
        }
        let expected_reserved_usd: Decimal = self
            .orders
            .values()
            .filter(|o| o.machine.account_id == account_id)
            .map(|o| o.reserved_usd)
            .sum();
        if acct.reserved_usd != expected_reserved_usd {
            return Err(format!(
                "invariant 2 breached: acct.reserved_usd={} != sum(order.reserved_usd)={}",
                acct.reserved_usd, expected_reserved_usd
            ));
        }

        // Invariant 3: reserved_shares equals exact sum of active sell order share reserves.
        let mut expected_res_shares: BTreeMap<String, Decimal> = BTreeMap::new();
        for o in self
            .orders
            .values()
            .filter(|o| o.machine.account_id == account_id && o.reserved_shares > Decimal::ZERO)
        {
            *expected_res_shares
                .entry(o.machine.instrument_id.clone())
                .or_insert(Decimal::ZERO) += o.reserved_shares;
        }
        if acct.reserved_shares != expected_res_shares {
            return Err(format!(
                "invariant 3 breached: acct.reserved_shares={:?} != expected={:?}",
                acct.reserved_shares, expected_res_shares
            ));
        }

        // Invariant 4: No zero-quantity ghost positions in active positions table.
        for (inst, pos) in &acct.positions {
            if pos.quantity <= Decimal::ZERO {
                return Err(format!(
                    "invariant 4 breached: ghost zero/negative position for {inst}: {}",
                    pos.quantity
                ));
            }
        }

        // Invariant 5: Active dust quarantine records never render non-zero qty as "0".
        for dust in &acct.dust_quarantine {
            if !matches!(dust.status, DustQuarantineStatus::DisposedWithAudit { .. })
                && (dust.original_qty <= Decimal::ZERO || dust.display_qty_non_zero() == "0")
            {
                return Err(format!(
                    "invariant 5 breached: invalid dust quarantine record {:?}",
                    dust
                ));
            }
        }

        // Invariant 6 & 7: No terminal order holds non-zero reserve, and total_cash = available + reserved.
        for o in self
            .orders
            .values()
            .filter(|o| o.machine.account_id == account_id)
        {
            if o.machine.state.is_terminal()
                && (o.reserved_usd > Decimal::ZERO || o.reserved_shares > Decimal::ZERO)
            {
                return Err(format!(
                    "invariant 7 breached: terminal order {} still holds reserve usd={} shares={}",
                    o.machine.client_order_id, o.reserved_usd, o.reserved_shares
                ));
            }
        }
        if acct.total_cash_usd() != acct.available_usd + acct.reserved_usd {
            return Err("invariant 7 breached: total_cash_usd != available + reserved".to_string());
        }

        Ok(())
    }
}
