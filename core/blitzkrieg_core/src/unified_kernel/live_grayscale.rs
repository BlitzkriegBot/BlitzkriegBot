//! Phase 7: Live Grayscale Switchover Controller & Legacy Path Retirement Gate.
//!
//! Safety architecture:
//! - Default stage is `GrayscaleStage::Disabled` (fail-closed): zero real-funds
//!   orders are routed through the unified Live path until explicitly promoted.
//! - Progressive rollout stages: `Disabled -> ShadowOnly -> CanaryAccount -> FullLive`.
//! - Automatic circuit-breaker rollback to `Disabled` on any R6 safety breach:
//!   ledger invariant violation, venue-vs-core cash divergence (P0-C), overfill
//!   or unknown venue order anomaly, or consecutive transport failures.
//! - Cancel, reduce-only, full-close, and reconcile paths ALWAYS remain open
//!   even after rollback so resting orders and positions are never stranded.

use crate::unified_kernel::audit_log::{ExecutionAuditEvent, ExecutionAuditLogger};
use crate::unified_kernel::shadow_verifier::ShadowParityReport;
use crate::unified_kernel::{
    KernelError, ReconcileOutcome, UnifiedExecutionKernel, UnifiedOrderIntent,
};
use blitzkrieg_market_api::unified_execution::events::{
    BalanceReconciliationOutcome, ExecutionReportKind, VenueAnomalyKind,
};
use blitzkrieg_market_api::unified_execution::ids::ClientOrderId;
use blitzkrieg_market_api::unified_execution::rules::OrderSemantic;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

/// Progressive Live switchover stage. Always defaults to `Disabled` (fail-closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrayscaleStage {
    /// Legacy Live path active; unified Live path refuses new risk orders.
    #[default]
    Disabled,
    /// Dual-track shadow verification only; zero orders reach Live venue.
    ShadowOnly,
    /// Only explicitly allowlisted canary accounts/venues/instruments within
    /// tight notional and quantity caps route to Live.
    CanaryAccount,
    /// All accounts route through `UnifiedExecutionKernel` via `LiveVenueAdapter`.
    FullLive,
}

/// Fail-closed canary policy. Empty allowlists deny all `CanaryAccount` entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanaryPolicy {
    pub allowed_accounts: BTreeSet<String>,
    pub allowed_venues: BTreeSet<String>,
    pub allowed_instruments: BTreeSet<String>,
    pub max_order_notional_usd: Decimal,
    pub max_order_qty: Decimal,
    pub max_daily_notional_usd: Decimal,
    pub max_consecutive_failures: u32,
}

impl Default for CanaryPolicy {
    fn default() -> Self {
        Self {
            allowed_accounts: BTreeSet::new(),
            allowed_venues: BTreeSet::new(),
            allowed_instruments: BTreeSet::new(),
            max_order_notional_usd: Decimal::from(50),
            max_order_qty: Decimal::from(100),
            max_daily_notional_usd: Decimal::from(250),
            max_consecutive_failures: 3,
        }
    }
}

/// Auditable reason why the grayscale controller rolled back to `Disabled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollbackReason {
    CashDivergence {
        account_id: String,
        delta_usd: Decimal,
    },
    OverfillAnomaly {
        account_id: String,
        client_order_id: String,
    },
    UnknownVenueOrder {
        account_id: String,
        detail: String,
    },
    IllegalFillPrecision {
        account_id: String,
        client_order_id: String,
    },
    LedgerInvariantViolation {
        account_id: String,
        detail: String,
    },
    ConsecutiveVenueFailures {
        count: u32,
        last_error: String,
    },
    OperatorEmergencyKillSwitch {
        operator_ref: String,
        reason: String,
    },
}

/// Immutable audit record emitted on every automatic or manual rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackRecord {
    pub from_stage: GrayscaleStage,
    pub to_stage: GrayscaleStage,
    pub reason: RollbackReason,
    pub triggered_at_ms: i64,
}

/// Error returned by `LiveGrayscaleController`.
#[derive(Debug, Clone)]
pub enum GrayscaleError {
    StageBlocksNewLiveOrder {
        stage: GrayscaleStage,
        reason: String,
    },
    CanaryPolicyDenied(String),
    StagePromotionBlocked(String),
    Kernel(KernelError),
}

/// Controller managing progressive Live grayscale cutover and instant rollback
/// around a `UnifiedExecutionKernel`.
pub struct LiveGrayscaleController {
    kernel: UnifiedExecutionKernel,
    stage: GrayscaleStage,
    policy: CanaryPolicy,
    audit: ExecutionAuditLogger,
    daily_notional_by_account: HashMap<String, Decimal>,
    consecutive_failures: u32,
    canary_completed_orders: u64,
    rollback_history: Vec<RollbackRecord>,
}

impl LiveGrayscaleController {
    pub fn new(kernel: UnifiedExecutionKernel, policy: CanaryPolicy) -> Self {
        Self {
            kernel,
            stage: GrayscaleStage::Disabled,
            policy,
            audit: ExecutionAuditLogger::tracing_only(),
            daily_notional_by_account: HashMap::new(),
            consecutive_failures: 0,
            canary_completed_orders: 0,
            rollback_history: Vec::new(),
        }
    }

    /// Attach a durable JSONL background audit log file in addition to
    /// structured `tracing` output (`target: "unified_exec"`).
    pub fn with_audit_log_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.audit = ExecutionAuditLogger::with_jsonl_path(path);
        self
    }

    pub fn audit_logger(&self) -> &ExecutionAuditLogger {
        &self.audit
    }

    pub fn stage(&self) -> GrayscaleStage {
        self.stage
    }

    pub fn kernel(&self) -> &UnifiedExecutionKernel {
        &self.kernel
    }

    pub fn kernel_mut(&mut self) -> &mut UnifiedExecutionKernel {
        &mut self.kernel
    }

    pub fn rollback_history(&self) -> &[RollbackRecord] {
        &self.rollback_history
    }

    pub fn canary_completed_orders(&self) -> u64 {
        self.canary_completed_orders
    }

    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// Promote or change the grayscale stage. Fails closed if `operator_ref`
    /// is empty or if any tracked account has unresolved risk blocks,
    /// reconciliation flags, or ledger invariant violations.
    pub fn set_stage(
        &mut self,
        next_stage: GrayscaleStage,
        operator_ref: &str,
        account_ids_to_verify: &[&str],
    ) -> Result<(), GrayscaleError> {
        if operator_ref.trim().is_empty() {
            return Err(GrayscaleError::StagePromotionBlocked(
                "operator_ref must be non-empty for stage transition".to_string(),
            ));
        }

        if matches!(
            next_stage,
            GrayscaleStage::CanaryAccount | GrayscaleStage::FullLive
        ) {
            for &acct_id in account_ids_to_verify {
                if let Err(err) = self.kernel.verify_ledger_invariants(acct_id) {
                    return Err(GrayscaleError::StagePromotionBlocked(format!(
                        "account {acct_id} failed ledger invariants: {err}"
                    )));
                }
                if let Some(acct) = self.kernel.account(acct_id) {
                    if acct.new_risk_blocked {
                        return Err(GrayscaleError::StagePromotionBlocked(format!(
                            "account {acct_id} has unresolved new_risk_blocked: {:?}",
                            acct.risk_block_reasons
                        )));
                    }
                    if acct.reconciliation_required {
                        return Err(GrayscaleError::StagePromotionBlocked(format!(
                            "account {acct_id} still requires reconciliation"
                        )));
                    }
                }
            }
            self.consecutive_failures = 0;
        }

        let from = self.stage;
        self.stage = next_stage;
        let venue_id = self.kernel.venue().venue_id().to_string();
        let acct = account_ids_to_verify.first().copied().unwrap_or("*");
        self.audit.record(
            0,
            &venue_id,
            acct,
            next_stage,
            ExecutionAuditEvent::StageChanged {
                from,
                to: next_stage,
                operator_ref: operator_ref.to_string(),
                replay_verified: false,
            },
        );
        Ok(())
    }

    /// Path B direct cutover to `FullLive` gated by a passing automated
    /// historical replay equivalence proof (`ShadowParityReport::is_equivalent`)
    /// and an explicit R6 operator sign-off reference. Retains full automatic
    /// circuit-breaker rollback on any runtime divergence or venue anomaly.
    pub fn enable_direct_full_live(
        &mut self,
        operator_ref: &str,
        replay_proof: &ShadowParityReport,
        account_ids_to_verify: &[&str],
        now_ms: i64,
    ) -> Result<(), GrayscaleError> {
        if !replay_proof.is_equivalent() {
            return Err(GrayscaleError::StagePromotionBlocked(format!(
                "historical replay equivalence proof failed: steps={} drift={} invariants_ok={} fractional_fills={} ghost_zero_positions={}",
                replay_proof.steps_executed,
                replay_proof.cash_drift_usd,
                replay_proof.invariants_ok,
                replay_proof.fractional_fill_count,
                replay_proof.ghost_zero_positions,
            )));
        }
        let from = self.stage;
        self.set_stage(
            GrayscaleStage::FullLive,
            operator_ref,
            account_ids_to_verify,
        )?;
        let venue_id = self.kernel.venue().venue_id().to_string();
        let acct = account_ids_to_verify.first().copied().unwrap_or("*");
        self.audit.record(
            now_ms,
            &venue_id,
            acct,
            GrayscaleStage::FullLive,
            ExecutionAuditEvent::StageChanged {
                from,
                to: GrayscaleStage::FullLive,
                operator_ref: operator_ref.to_string(),
                replay_verified: true,
            },
        );
        Ok(())
    }

    /// Immediate operator kill-switch: rolls back to `Disabled` and records
    /// an auditable rollback entry. Does NOT block cancel/reduce/reconcile.
    pub fn trigger_emergency_rollback(
        &mut self,
        operator_ref: impl Into<String>,
        reason: impl Into<String>,
        now_ms: i64,
    ) {
        self.rollback_to_disabled(
            RollbackReason::OperatorEmergencyKillSwitch {
                operator_ref: operator_ref.into(),
                reason: reason.into(),
            },
            now_ms,
        );
    }

    fn rollback_to_disabled(&mut self, reason: RollbackReason, now_ms: i64) {
        let from_stage = self.stage;
        self.stage = GrayscaleStage::Disabled;
        let account_id = match &reason {
            RollbackReason::CashDivergence { account_id, .. }
            | RollbackReason::OverfillAnomaly { account_id, .. }
            | RollbackReason::UnknownVenueOrder { account_id, .. }
            | RollbackReason::IllegalFillPrecision { account_id, .. }
            | RollbackReason::LedgerInvariantViolation { account_id, .. } => account_id.as_str(),
            RollbackReason::ConsecutiveVenueFailures { .. }
            | RollbackReason::OperatorEmergencyKillSwitch { .. } => "*",
        };
        let (core_available_usd, core_reserved_usd) = self
            .kernel
            .account(account_id)
            .map(|a| (Some(a.available_usd), Some(a.reserved_usd)))
            .unwrap_or((None, None));
        let venue_id = self.kernel.venue().venue_id().to_string();
        self.audit.record(
            now_ms,
            &venue_id,
            account_id,
            GrayscaleStage::Disabled,
            ExecutionAuditEvent::AutoRollbackTriggered {
                from_stage,
                reason: reason.clone(),
                core_available_usd,
                core_reserved_usd,
            },
        );
        self.rollback_history.push(RollbackRecord {
            from_stage,
            to_stage: GrayscaleStage::Disabled,
            reason,
            triggered_at_ms: now_ms,
        });
    }

    fn check_canary_policy(&self, intent: &UnifiedOrderIntent) -> Result<(), GrayscaleError> {
        let venue_id = self.kernel.venue().venue_id();
        if !self.policy.allowed_accounts.contains(&intent.account_id) {
            return Err(GrayscaleError::CanaryPolicyDenied(format!(
                "account `{}` is not in canary allowlist",
                intent.account_id
            )));
        }
        if !self.policy.allowed_venues.contains(venue_id) {
            return Err(GrayscaleError::CanaryPolicyDenied(format!(
                "venue `{venue_id}` is not in canary allowlist"
            )));
        }
        if !self
            .policy
            .allowed_instruments
            .contains(&intent.instrument_id)
        {
            return Err(GrayscaleError::CanaryPolicyDenied(format!(
                "instrument `{}` is not in canary allowlist",
                intent.instrument_id
            )));
        }
        if intent.quantity > self.policy.max_order_qty {
            return Err(GrayscaleError::CanaryPolicyDenied(format!(
                "quantity {} exceeds canary max_order_qty {}",
                intent.quantity, self.policy.max_order_qty
            )));
        }
        let notional = intent.price * intent.quantity;
        if notional > self.policy.max_order_notional_usd {
            return Err(GrayscaleError::CanaryPolicyDenied(format!(
                "notional {notional} exceeds canary max_order_notional_usd {}",
                self.policy.max_order_notional_usd
            )));
        }
        let used_today = self
            .daily_notional_by_account
            .get(&intent.account_id)
            .copied()
            .unwrap_or(Decimal::ZERO);
        if used_today + notional > self.policy.max_daily_notional_usd {
            return Err(GrayscaleError::CanaryPolicyDenied(format!(
                "daily notional {} exceeds canary max_daily_notional_usd {}",
                used_today + notional,
                self.policy.max_daily_notional_usd
            )));
        }
        Ok(())
    }

    /// Submit an order intent under grayscale governance.
    /// - `Open` intents require `CanaryAccount` (passing all caps/allowlists) or `FullLive`.
    /// - `ReduceOnly` and `FullClose` intents ALWAYS remain permitted to unwind risk.
    pub async fn submit_intent(
        &mut self,
        intent: UnifiedOrderIntent,
    ) -> Result<ClientOrderId, GrayscaleError> {
        let venue_id = self.kernel.venue().venue_id().to_string();
        let account_id = intent.account_id.clone();
        let cid_str = intent.client_order_id.to_string();
        let instrument_id = intent.instrument_id.clone();
        let side = intent.side;
        let order_type = intent.order_type;
        let price = intent.price;
        let requested_qty = intent.quantity;
        let ts_ms = intent.created_at_ms;
        let is_new_risk = matches!(intent.semantic, OrderSemantic::Open);

        if is_new_risk {
            match self.stage {
                GrayscaleStage::Disabled | GrayscaleStage::ShadowOnly => {
                    let reason = "unified live execution is not enabled for new risk".to_string();
                    self.audit.record(
                        ts_ms,
                        &venue_id,
                        &account_id,
                        self.stage,
                        ExecutionAuditEvent::IntentRejected {
                            client_order_id: cid_str,
                            instrument_id,
                            side,
                            price,
                            requested_qty,
                            reason: reason.clone(),
                        },
                    );
                    return Err(GrayscaleError::StageBlocksNewLiveOrder {
                        stage: self.stage,
                        reason,
                    });
                }
                GrayscaleStage::CanaryAccount => {
                    if let Err(err) = self.check_canary_policy(&intent) {
                        self.audit.record(
                            ts_ms,
                            &venue_id,
                            &account_id,
                            self.stage,
                            ExecutionAuditEvent::IntentRejected {
                                client_order_id: cid_str,
                                instrument_id,
                                side,
                                price,
                                requested_qty,
                                reason: format!("{err:?}"),
                            },
                        );
                        return Err(err);
                    }
                }
                GrayscaleStage::FullLive => {}
            }
        }

        let notional = price * requested_qty;

        match self.kernel.submit_intent(intent).await {
            Ok(cid) => {
                self.consecutive_failures = 0;
                let (normalized_qty, rule_version) = self
                    .kernel
                    .order(&cid)
                    .map(|o| (o.machine.order_qty, o.machine.rule_version.to_string()))
                    .unwrap_or((requested_qty, String::new()));
                self.audit.record(
                    ts_ms,
                    &venue_id,
                    &account_id,
                    self.stage,
                    ExecutionAuditEvent::IntentSubmitted {
                        client_order_id: cid.to_string(),
                        instrument_id,
                        side,
                        order_type,
                        price,
                        requested_qty,
                        normalized_qty,
                        rule_version,
                    },
                );
                if is_new_risk && self.stage == GrayscaleStage::CanaryAccount {
                    *self
                        .daily_notional_by_account
                        .entry(account_id.clone())
                        .or_insert(Decimal::ZERO) += notional;
                    self.canary_completed_orders += 1;
                }
                if let Err(detail) = self.kernel.verify_ledger_invariants(&account_id) {
                    self.rollback_to_disabled(
                        RollbackReason::LedgerInvariantViolation { account_id, detail },
                        ts_ms,
                    );
                }
                Ok(cid)
            }
            Err(KernelError::VenueError(e)) => {
                let err_msg = format!("{:?}: {}", e.code, e.message);
                self.audit.record(
                    ts_ms,
                    &venue_id,
                    &account_id,
                    self.stage,
                    ExecutionAuditEvent::IntentRejected {
                        client_order_id: cid_str,
                        instrument_id,
                        side,
                        price,
                        requested_qty,
                        reason: err_msg.clone(),
                    },
                );
                self.consecutive_failures += 1;
                if self.consecutive_failures >= self.policy.max_consecutive_failures
                    && matches!(
                        self.stage,
                        GrayscaleStage::CanaryAccount | GrayscaleStage::FullLive
                    )
                {
                    self.rollback_to_disabled(
                        RollbackReason::ConsecutiveVenueFailures {
                            count: self.consecutive_failures,
                            last_error: err_msg,
                        },
                        ts_ms,
                    );
                }
                Err(GrayscaleError::Kernel(KernelError::VenueError(e)))
            }
            Err(other) => {
                self.audit.record(
                    ts_ms,
                    &venue_id,
                    &account_id,
                    self.stage,
                    ExecutionAuditEvent::IntentRejected {
                        client_order_id: cid_str,
                        instrument_id,
                        side,
                        price,
                        requested_qty,
                        reason: format!("{other:?}"),
                    },
                );
                Err(GrayscaleError::Kernel(other))
            }
        }
    }

    /// Cancel requests are ALWAYS permitted regardless of grayscale stage or rollback.
    pub async fn request_cancel(
        &mut self,
        account_id: &str,
        client_order_id: &ClientOrderId,
        reason: &str,
        now_ms: i64,
    ) -> Result<(), GrayscaleError> {
        let venue_id = self.kernel.venue().venue_id().to_string();
        let venue_order_id = self
            .kernel
            .order(client_order_id)
            .and_then(|o| o.machine.venue_order_id.as_ref().map(|v| v.to_string()));
        match self
            .kernel
            .request_cancel(account_id, client_order_id, reason, now_ms)
            .await
        {
            Ok(()) => {
                self.audit.record(
                    now_ms,
                    &venue_id,
                    account_id,
                    self.stage,
                    ExecutionAuditEvent::CancelRequested {
                        client_order_id: client_order_id.to_string(),
                        venue_order_id,
                        reason: reason.to_string(),
                    },
                );
                Ok(())
            }
            Err(err) => {
                self.audit.record(
                    now_ms,
                    &venue_id,
                    account_id,
                    self.stage,
                    ExecutionAuditEvent::CancelFailed {
                        client_order_id: client_order_id.to_string(),
                        reason: format!("{err:?}"),
                    },
                );
                Err(GrayscaleError::Kernel(err))
            }
        }
    }

    /// Poll venue reports, apply them via `UnifiedExecutionKernel`, and
    /// auto-rollback to `Disabled` on any overfill, unknown order, illegal
    /// precision anomaly, or ledger invariant breach.
    pub async fn poll_and_apply_reports(
        &mut self,
        account_id: &str,
        now_ms: i64,
    ) -> Result<usize, GrayscaleError> {
        let since_seq = self
            .kernel
            .account(account_id)
            .map(|a| a.last_report_seq)
            .unwrap_or(0);
        let reports = self
            .kernel
            .venue()
            .poll_reports(account_id, since_seq)
            .await
            .map_err(|e| GrayscaleError::Kernel(KernelError::VenueError(e)))?;

        let venue_id = self.kernel.venue().venue_id().to_string();
        let count = reports.len();
        for report in &reports {
            let effects = self
                .kernel
                .apply_report(report)
                .map_err(GrayscaleError::Kernel)?;
            let new_state = self
                .kernel
                .order(&report.client_order_id)
                .map(|o| o.machine.state);
            let (report_kind, fill_qty, fill_price, fee_usd) = match &report.kind {
                ExecutionReportKind::Acknowledged { .. } => ("acknowledged", None, None, None),
                ExecutionReportKind::Rejected { .. } => ("rejected", None, None, None),
                ExecutionReportKind::PartialFill {
                    fill_qty,
                    fill_price,
                    fee_usd,
                    ..
                } => (
                    "partial_fill",
                    Some(*fill_qty),
                    Some(*fill_price),
                    Some(*fee_usd),
                ),
                ExecutionReportKind::Fill {
                    fill_qty,
                    fill_price,
                    fee_usd,
                    ..
                } => ("fill", Some(*fill_qty), Some(*fill_price), Some(*fee_usd)),
                ExecutionReportKind::CancelCommandAcknowledged { .. } => {
                    ("cancel_acknowledged", None, None, None)
                }
                ExecutionReportKind::CancelRejected { .. } => ("cancel_rejected", None, None, None),
                ExecutionReportKind::Expired { .. } => ("expired", None, None, None),
                ExecutionReportKind::PlaceTimeoutUnknown { .. } => {
                    ("place_timeout_unknown", None, None, None)
                }
                ExecutionReportKind::VenueAnomaly { .. } => ("venue_anomaly", None, None, None),
            };
            self.audit.record(
                report.ts_ms,
                &venue_id,
                account_id,
                self.stage,
                ExecutionAuditEvent::ReportApplied {
                    report_seq: report.seq,
                    client_order_id: report.client_order_id.to_string(),
                    report_kind: report_kind.to_string(),
                    new_state,
                    fill_qty,
                    fill_price,
                    fee_usd,
                    duplicate_ignored: effects.duplicate_ignored,
                    anomalies: effects.anomalies.iter().map(|a| format!("{a:?}")).collect(),
                },
            );

            for anomaly in &effects.anomalies {
                let reason = match anomaly {
                    VenueAnomalyKind::Overfill => RollbackReason::OverfillAnomaly {
                        account_id: account_id.to_string(),
                        client_order_id: report.client_order_id.to_string(),
                    },
                    VenueAnomalyKind::UnknownVenueOrder => RollbackReason::UnknownVenueOrder {
                        account_id: account_id.to_string(),
                        detail: report.client_order_id.to_string(),
                    },
                    VenueAnomalyKind::IllegalPrecisionFill => {
                        RollbackReason::IllegalFillPrecision {
                            account_id: account_id.to_string(),
                            client_order_id: report.client_order_id.to_string(),
                        }
                    }
                    _ => continue,
                };
                if matches!(
                    self.stage,
                    GrayscaleStage::CanaryAccount | GrayscaleStage::FullLive
                ) {
                    self.rollback_to_disabled(reason, report.ts_ms);
                }
            }
        }

        if let Err(detail) = self.kernel.verify_ledger_invariants(account_id)
            && matches!(
                self.stage,
                GrayscaleStage::CanaryAccount | GrayscaleStage::FullLive
            )
        {
            self.rollback_to_disabled(
                RollbackReason::LedgerInvariantViolation {
                    account_id: account_id.to_string(),
                    detail,
                },
                now_ms,
            );
        }

        Ok(count)
    }

    /// Reconcile with the live venue (P0-C). NEVER overwrites local cash;
    /// any cash divergence or unknown venue order auto-rolls back to `Disabled`.
    pub async fn reconcile_account(
        &mut self,
        account_id: &str,
        now_ms: i64,
    ) -> Result<ReconcileOutcome, GrayscaleError> {
        let outcome = self
            .kernel
            .reconcile_with_venue(account_id)
            .await
            .map_err(GrayscaleError::Kernel)?;

        let (core_available_usd, core_reserved_usd) = self
            .kernel
            .account(account_id)
            .map(|a| (a.available_usd, a.reserved_usd))
            .unwrap_or((Decimal::ZERO, Decimal::ZERO));
        let (delta_usd, diverged) = match &outcome.balance_outcome {
            BalanceReconciliationOutcome::Aligned { delta_usd } => (*delta_usd, false),
            BalanceReconciliationOutcome::DivergenceDetected { delta_usd, .. } => {
                (*delta_usd, true)
            }
        };
        let venue_id = self.kernel.venue().venue_id().to_string();
        self.audit.record(
            now_ms,
            &venue_id,
            account_id,
            self.stage,
            ExecutionAuditEvent::ReconcileCompleted {
                core_available_usd,
                core_reserved_usd,
                venue_available_usd: outcome.snapshot.balances.venue_available_usd,
                venue_locked_usd: outcome.snapshot.balances.venue_locked_usd,
                delta_usd,
                diverged,
                unknown_venue_orders: outcome.unknown_venue_orders.len(),
                reconciled_orders: outcome.reconciled_orders,
            },
        );

        if matches!(
            self.stage,
            GrayscaleStage::CanaryAccount | GrayscaleStage::FullLive
        ) {
            if let BalanceReconciliationOutcome::DivergenceDetected { delta_usd, .. } =
                &outcome.balance_outcome
            {
                self.rollback_to_disabled(
                    RollbackReason::CashDivergence {
                        account_id: account_id.to_string(),
                        delta_usd: *delta_usd,
                    },
                    now_ms,
                );
            } else if !outcome.unknown_venue_orders.is_empty() {
                self.rollback_to_disabled(
                    RollbackReason::UnknownVenueOrder {
                        account_id: account_id.to_string(),
                        detail: format!("{:?}", outcome.unknown_venue_orders),
                    },
                    now_ms,
                );
            }
        }

        Ok(outcome)
    }
}

/// Minimum soak & safety thresholds required before retiring legacy Dry/Live
/// forked execution code paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyRetirementCriteria {
    pub min_shadow_soak_hours: u32,
    pub min_canary_orders: u64,
    pub max_allowed_cash_drift_usd: Decimal,
}

impl Default for LegacyRetirementCriteria {
    fn default() -> Self {
        Self {
            min_shadow_soak_hours: 24,
            min_canary_orders: 50,
            max_allowed_cash_drift_usd: Decimal::ZERO,
        }
    }
}

/// Observed soak & canary evidence presented to the legacy retirement gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyRetirementEvidence {
    pub shadow_soak_hours: u32,
    pub shadow_cash_drift_usd: Decimal,
    pub canary_completed_orders: u64,
    pub canary_auto_rollbacks: u64,
    pub unresolved_invariant_violations: u64,
    pub unresolved_dust_discrepancies: u64,
    pub operator_signoff_ref: Option<String>,
}

/// Verdict returned by `evaluate_legacy_retirement`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyRetirementVerdict {
    pub ready_to_retire_legacy: bool,
    pub blocking_reasons: Vec<String>,
}

/// Fail-closed gate determining whether legacy forked execution paths may be
/// retired. Any unmet criterion blocks retirement with an explicit reason.
pub fn evaluate_legacy_retirement(
    criteria: &LegacyRetirementCriteria,
    evidence: &LegacyRetirementEvidence,
) -> LegacyRetirementVerdict {
    let mut blocking = Vec::new();
    if evidence.shadow_soak_hours < criteria.min_shadow_soak_hours {
        blocking.push(format!(
            "shadow soak {}h < required {}h",
            evidence.shadow_soak_hours, criteria.min_shadow_soak_hours
        ));
    }
    if evidence.shadow_cash_drift_usd.abs() > criteria.max_allowed_cash_drift_usd {
        blocking.push(format!(
            "shadow cash drift {} exceeds max {}",
            evidence.shadow_cash_drift_usd, criteria.max_allowed_cash_drift_usd
        ));
    }
    if evidence.canary_completed_orders < criteria.min_canary_orders {
        blocking.push(format!(
            "canary completed orders {} < required {}",
            evidence.canary_completed_orders, criteria.min_canary_orders
        ));
    }
    if evidence.canary_auto_rollbacks > 0 {
        blocking.push(format!(
            "canary experienced {} auto-rollback(s)",
            evidence.canary_auto_rollbacks
        ));
    }
    if evidence.unresolved_invariant_violations > 0 {
        blocking.push(format!(
            "{} unresolved ledger invariant violation(s)",
            evidence.unresolved_invariant_violations
        ));
    }
    if evidence.unresolved_dust_discrepancies > 0 {
        blocking.push(format!(
            "{} unresolved dust quarantine discrepancy(ies)",
            evidence.unresolved_dust_discrepancies
        ));
    }
    match &evidence.operator_signoff_ref {
        Some(r) if !r.trim().is_empty() => {}
        _ => blocking.push("missing explicit operator_signoff_ref".to_string()),
    }

    LegacyRetirementVerdict {
        ready_to_retire_legacy: blocking.is_empty(),
        blocking_reasons: blocking,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unified_kernel::UnifiedRiskLimits;
    use crate::unified_kernel::live_adapter::{LiveVenueAdapter, LiveVenueBridge};
    use blitzkrieg_market_api::plugin::{BoxFuture, MarketPlugin};
    use blitzkrieg_market_api::types::{CoreError, CoreErrorCode, MarketType, Side};
    use blitzkrieg_market_api::unified_execution::events::{
        CancelCommandAck, CancelOrderCommand, ExecutionReport, ExecutionReportKind,
        PlaceCommandAck, PlaceOrderCommand, VenueBalanceSnapshot,
    };
    use blitzkrieg_market_api::unified_execution::ids::{
        ClientOrderId, ExecutionId, ExternalOrderId, OrderLookupKey, RuleVersionId,
    };
    use blitzkrieg_market_api::unified_execution::rules::{
        CapabilitySupport, FeeScheduleRule, FillReportRules, InstrumentTradingRules, OrderSemantic,
        OrderSubmissionRules, UnifiedOrderType, VenueCapabilities,
    };
    use blitzkrieg_market_api::unified_execution::state_machine::UnifiedOrderState;
    use blitzkrieg_market_api::unified_execution::venue::{
        ExecutionVenue, VenueOrderSnapshot, VenuePositionSnapshot, VenueReconcileSnapshot,
    };
    use rust_decimal_macros::dec;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct TestPlugin {
        name: String,
        provide_rules: bool,
    }

    impl MarketPlugin for TestPlugin {
        fn name(&self) -> &str {
            &self.name
        }

        fn market_type(&self) -> MarketType {
            MarketType::Prediction
        }

        fn instrument_rules(
            &self,
            instrument_id: &str,
            _now_ms: i64,
        ) -> Option<InstrumentTradingRules> {
            if !self.provide_rules {
                return None;
            }
            Some(InstrumentTradingRules {
                venue_id: self.name.clone(),
                instrument_id: instrument_id.to_string(),
                rule_version: RuleVersionId::new("test-live-v1"),
                effective_from_ms: 0,
                effective_until_ms: None,
                submission: OrderSubmissionRules {
                    min_order_size: dec!(1),
                    max_order_size: None,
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
                    min_fill_size: Some(dec!(0.0001)),
                    fill_quantity_step: None,
                },
                fee_rules: FeeScheduleRule {
                    maker_fee_bps: dec!(0),
                    taker_fee_bps: dec!(0),
                    fee_curve_id: None,
                },
            })
        }

        fn venue_capabilities(&self, _account_id: &str) -> VenueCapabilities {
            VenueCapabilities::from_legacy(
                self.name.clone(),
                format!("{}:test:v1", self.name),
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
                false,
            )
        }
    }

    #[derive(Debug)]
    struct MockLiveBridge {
        venue_id: String,
        place_calls: AtomicUsize,
        cancel_calls: AtomicUsize,
        fail_place: AtomicBool,
        reports: Mutex<Vec<ExecutionReport>>,
        venue_available_usd: Mutex<Decimal>,
        venue_reserved_usd: Mutex<Decimal>,
        open_orders: Mutex<Vec<VenueOrderSnapshot>>,
    }

    impl MockLiveBridge {
        fn new(venue_id: &str, cash: Decimal) -> Self {
            Self {
                venue_id: venue_id.to_string(),
                place_calls: AtomicUsize::new(0),
                cancel_calls: AtomicUsize::new(0),
                fail_place: AtomicBool::new(false),
                reports: Mutex::new(Vec::new()),
                venue_available_usd: Mutex::new(cash),
                venue_reserved_usd: Mutex::new(Decimal::ZERO),
                open_orders: Mutex::new(Vec::new()),
            }
        }

        fn push_report(&self, rep: ExecutionReport) {
            self.reports.lock().unwrap().push(rep);
        }

        fn set_venue_cash(&self, avail: Decimal, res: Decimal) {
            *self.venue_available_usd.lock().unwrap() = avail;
            *self.venue_reserved_usd.lock().unwrap() = res;
        }
    }

    impl LiveVenueBridge for MockLiveBridge {
        fn place_order(
            &self,
            cmd: PlaceOrderCommand,
        ) -> BoxFuture<'_, Result<PlaceCommandAck, CoreError>> {
            self.place_calls.fetch_add(1, Ordering::SeqCst);
            let fail = self.fail_place.load(Ordering::SeqCst);
            let venue_id = self.venue_id.clone();
            Box::pin(async move {
                if fail {
                    return Err(CoreError::new(
                        CoreErrorCode::Timeout,
                        "simulated live timeout",
                    ));
                }
                let vid = ExternalOrderId::new(format!("live-{}", cmd.client_order_id));
                let notional = cmd.price * cmd.quantity;
                if cmd.side == Side::Buy {
                    let mut avail = self.venue_available_usd.lock().unwrap();
                    let mut res = self.venue_reserved_usd.lock().unwrap();
                    *avail -= notional;
                    *res += notional;
                }
                self.open_orders.lock().unwrap().push(VenueOrderSnapshot {
                    venue_id: venue_id.clone(),
                    account_id: cmd.account_id.clone(),
                    client_order_id: Some(cmd.client_order_id.clone()),
                    venue_order_id: vid.clone(),
                    instrument_id: cmd.instrument_id.clone(),
                    side: cmd.side,
                    price: cmd.price,
                    original_qty: cmd.quantity,
                    filled_qty: Decimal::ZERO,
                    state: UnifiedOrderState::Acknowledged,
                    updated_at_ms: cmd.created_at_ms,
                });
                let mut reps = self.reports.lock().unwrap();
                let seq = reps.len() as u64 + 1;
                reps.push(ExecutionReport {
                    seq,
                    venue_id,
                    account_id: cmd.account_id,
                    client_order_id: cmd.client_order_id.clone(),
                    ts_ms: cmd.created_at_ms + 1,
                    kind: ExecutionReportKind::Acknowledged {
                        venue_order_id: vid.clone(),
                    },
                });
                Ok(PlaceCommandAck {
                    client_order_id: cmd.client_order_id,
                    venue_order_id: Some(vid),
                    accepted_at_ms: cmd.created_at_ms + 1,
                })
            })
        }

        fn cancel_order(
            &self,
            cmd: CancelOrderCommand,
        ) -> BoxFuture<'_, Result<CancelCommandAck, CoreError>> {
            self.cancel_calls.fetch_add(1, Ordering::SeqCst);
            let venue_id = self.venue_id.clone();
            Box::pin(async move {
                let mut open = self.open_orders.lock().unwrap();
                let removed = open
                    .iter()
                    .position(|o| o.client_order_id.as_ref() == Some(&cmd.client_order_id))
                    .map(|idx| open.remove(idx));
                if let Some(o) = removed
                    && o.side == Side::Buy
                {
                    let rel = o.price * (o.original_qty - o.filled_qty);
                    *self.venue_reserved_usd.lock().unwrap() -= rel;
                    *self.venue_available_usd.lock().unwrap() += rel;
                }
                let mut reps = self.reports.lock().unwrap();
                let seq = reps.len() as u64 + 1;
                reps.push(ExecutionReport {
                    seq,
                    venue_id,
                    account_id: cmd.account_id,
                    client_order_id: cmd.client_order_id.clone(),
                    ts_ms: cmd.requested_at_ms + 1,
                    kind: ExecutionReportKind::CancelCommandAcknowledged {
                        venue_order_id: cmd.venue_order_id.clone(),
                        reason: cmd.reason,
                    },
                });
                Ok(CancelCommandAck {
                    client_order_id: cmd.client_order_id,
                    venue_order_id: cmd.venue_order_id,
                    accepted_at_ms: cmd.requested_at_ms + 1,
                })
            })
        }

        fn query_order(
            &self,
            key: OrderLookupKey,
        ) -> BoxFuture<'_, Result<Option<VenueOrderSnapshot>, CoreError>> {
            let open = self.open_orders.lock().unwrap().clone();
            Box::pin(async move {
                Ok(open.into_iter().find(|o| match &key {
                    OrderLookupKey::ByClientOrderId(cid) => o.client_order_id.as_ref() == Some(cid),
                    OrderLookupKey::ByExternalOrderId(vid) => &o.venue_order_id == vid,
                    OrderLookupKey::Both {
                        client_order_id,
                        venue_order_id,
                    } => {
                        o.client_order_id.as_ref() == Some(client_order_id)
                            || &o.venue_order_id == venue_order_id
                    }
                }))
            })
        }

        fn query_open_orders(
            &self,
            account_id: &str,
        ) -> BoxFuture<'_, Result<Vec<VenueOrderSnapshot>, CoreError>> {
            let list: Vec<_> = self
                .open_orders
                .lock()
                .unwrap()
                .iter()
                .filter(|o| o.account_id == account_id)
                .cloned()
                .collect();
            Box::pin(async move { Ok(list) })
        }

        fn query_balances(
            &self,
            account_id: &str,
        ) -> BoxFuture<'_, Result<VenueBalanceSnapshot, CoreError>> {
            let avail = *self.venue_available_usd.lock().unwrap();
            let res = *self.venue_reserved_usd.lock().unwrap();
            let venue_id = self.venue_id.clone();
            let acct = account_id.to_string();
            Box::pin(async move {
                Ok(VenueBalanceSnapshot {
                    venue_id,
                    account_id: acct,
                    venue_available_usd: avail,
                    venue_locked_usd: res,
                    venue_total_usd: avail + res,
                    observed_at_ms: 9_000,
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
            let list: Vec<_> = self
                .reports
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.account_id == account_id && r.seq > since_seq)
                .cloned()
                .collect();
            Box::pin(async move { Ok(list) })
        }

        fn reconcile(
            &self,
            account_id: &str,
        ) -> BoxFuture<'_, Result<VenueReconcileSnapshot, CoreError>> {
            let open: Vec<_> = self
                .open_orders
                .lock()
                .unwrap()
                .iter()
                .filter(|o| o.account_id == account_id)
                .cloned()
                .collect();
            let avail = *self.venue_available_usd.lock().unwrap();
            let res = *self.venue_reserved_usd.lock().unwrap();
            let latest_seq = self.reports.lock().unwrap().len() as u64;
            let venue_id = self.venue_id.clone();
            let acct = account_id.to_string();
            Box::pin(async move {
                Ok(VenueReconcileSnapshot {
                    venue_id: venue_id.clone(),
                    account_id: acct.clone(),
                    open_orders: open,
                    balances: VenueBalanceSnapshot {
                        venue_id,
                        account_id: acct,
                        venue_available_usd: avail,
                        venue_locked_usd: res,
                        venue_total_usd: avail + res,
                        observed_at_ms: 9_000,
                    },
                    positions: Vec::new(),
                    latest_seq,
                    observed_at_ms: 9_000,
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

    fn canary_policy() -> CanaryPolicy {
        let mut policy = CanaryPolicy {
            max_order_notional_usd: dec!(20),
            max_order_qty: dec!(25),
            max_daily_notional_usd: dec!(30),
            max_consecutive_failures: 2,
            ..Default::default()
        };
        policy.allowed_accounts.insert("canary-acct".to_string());
        policy.allowed_venues.insert("polymarket".to_string());
        policy.allowed_instruments.insert("btc-up".to_string());
        policy
    }

    fn buy_intent(cid: &str, account: &str, instrument: &str, qty: Decimal) -> UnifiedOrderIntent {
        UnifiedOrderIntent {
            client_order_id: ClientOrderId::new(cid),
            account_id: account.to_string(),
            instrument_id: instrument.to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec!(0.50),
            quantity: qty,
            semantic: OrderSemantic::Open,
            created_at_ms: 1_000,
        }
    }

    #[tokio::test]
    async fn live_adapter_delegates_rules_and_capabilities_from_plugin_and_fails_closed() {
        let bridge = Arc::new(MockLiveBridge::new("polymarket", dec!(1000)));
        let no_rules_plugin = Arc::new(TestPlugin {
            name: "polymarket".to_string(),
            provide_rules: false,
        });
        let adapter_no_rules = LiveVenueAdapter::new(no_rules_plugin, bridge.clone());
        assert!(adapter_no_rules.instrument_rules("btc-up", 1_000).is_none());
        assert!(
            adapter_no_rules
                .capabilities("canary-acct")
                .auto_merge
                .on_chain_operation
        );

        let with_rules_plugin = Arc::new(TestPlugin {
            name: "polymarket".to_string(),
            provide_rules: true,
        });
        let adapter = LiveVenueAdapter::new(with_rules_plugin, bridge);
        let rules = adapter
            .instrument_rules("btc-up", 1_000)
            .expect("plugin rules present");
        assert_eq!(rules.rule_version.as_str(), "test-live-v1");
        assert_eq!(rules.submission.quantity_step, dec!(1));
    }

    #[tokio::test]
    async fn grayscale_disabled_and_shadow_never_touch_live_venue() {
        let bridge = Arc::new(MockLiveBridge::new("polymarket", dec!(1000)));
        let adapter = Arc::new(LiveVenueAdapter::new(
            Arc::new(TestPlugin {
                name: "polymarket".to_string(),
                provide_rules: true,
            }),
            bridge.clone(),
        ));
        let mut kernel = UnifiedExecutionKernel::new(adapter, UnifiedRiskLimits::default());
        kernel.seed_account_cash("canary-acct", dec!(1000));
        let mut ctrl = LiveGrayscaleController::new(kernel, canary_policy());

        // Default stage is Disabled -> blocks new risk with zero Live calls.
        assert_eq!(ctrl.stage(), GrayscaleStage::Disabled);
        assert!(matches!(
            ctrl.submit_intent(buy_intent("c1", "canary-acct", "btc-up", dec!(10)))
                .await,
            Err(GrayscaleError::StageBlocksNewLiveOrder {
                stage: GrayscaleStage::Disabled,
                ..
            })
        ));
        assert_eq!(bridge.place_calls.load(Ordering::SeqCst), 0);

        // ShadowOnly also never touches Live venue.
        ctrl.set_stage(GrayscaleStage::ShadowOnly, "op-r6", &["canary-acct"])
            .unwrap();
        assert!(matches!(
            ctrl.submit_intent(buy_intent("c2", "canary-acct", "btc-up", dec!(10)))
                .await,
            Err(GrayscaleError::StageBlocksNewLiveOrder {
                stage: GrayscaleStage::ShadowOnly,
                ..
            })
        ));
        assert_eq!(bridge.place_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn grayscale_canary_enforces_allowlist_and_caps() {
        let bridge = Arc::new(MockLiveBridge::new("polymarket", dec!(1000)));
        let adapter = Arc::new(LiveVenueAdapter::new(
            Arc::new(TestPlugin {
                name: "polymarket".to_string(),
                provide_rules: true,
            }),
            bridge.clone(),
        ));
        let mut kernel = UnifiedExecutionKernel::new(adapter, UnifiedRiskLimits::default());
        kernel.seed_account_cash("canary-acct", dec!(1000));
        kernel.seed_account_cash("other-acct", dec!(1000));
        let mut ctrl = LiveGrayscaleController::new(kernel, canary_policy());
        ctrl.set_stage(GrayscaleStage::CanaryAccount, "op-r6", &["canary-acct"])
            .unwrap();

        // Non-whitelisted account denied.
        assert!(matches!(
            ctrl.submit_intent(buy_intent("c-other", "other-acct", "btc-up", dec!(10)))
                .await,
            Err(GrayscaleError::CanaryPolicyDenied(_))
        ));
        // Non-whitelisted instrument denied.
        assert!(matches!(
            ctrl.submit_intent(buy_intent("c-eth", "canary-acct", "eth-up", dec!(10)))
                .await,
            Err(GrayscaleError::CanaryPolicyDenied(_))
        ));
        // Quantity exceeding cap denied (cap=25).
        assert!(matches!(
            ctrl.submit_intent(buy_intent("c-qty", "canary-acct", "btc-up", dec!(30)))
                .await,
            Err(GrayscaleError::CanaryPolicyDenied(_))
        ));
        assert_eq!(bridge.place_calls.load(Ordering::SeqCst), 0);

        // Compliant canary order ($10 notional <= $20 cap) succeeds.
        ctrl.submit_intent(buy_intent("c-ok-1", "canary-acct", "btc-up", dec!(20)))
            .await
            .unwrap();
        assert_eq!(bridge.place_calls.load(Ordering::SeqCst), 1);
        assert_eq!(ctrl.canary_completed_orders(), 1);

        // Daily cap ($30) allows another $10 ($20 total), blocks a $15 order ($35 > $30).
        ctrl.submit_intent(buy_intent("c-ok-2", "canary-acct", "btc-up", dec!(20)))
            .await
            .unwrap();
        assert!(matches!(
            ctrl.submit_intent(buy_intent("c-over-day", "canary-acct", "btc-up", dec!(25)))
                .await,
            Err(GrayscaleError::CanaryPolicyDenied(_))
        ));
    }

    #[tokio::test]
    async fn grayscale_auto_rollback_on_cash_divergence_preserves_cancel_and_reconcile() {
        let bridge = Arc::new(MockLiveBridge::new("polymarket", dec!(1000)));
        let adapter = Arc::new(LiveVenueAdapter::new(
            Arc::new(TestPlugin {
                name: "polymarket".to_string(),
                provide_rules: true,
            }),
            bridge.clone(),
        ));
        let mut kernel = UnifiedExecutionKernel::new(adapter, UnifiedRiskLimits::default());
        kernel.seed_account_cash("canary-acct", dec!(1000));
        let mut ctrl = LiveGrayscaleController::new(kernel, canary_policy());
        ctrl.set_stage(GrayscaleStage::CanaryAccount, "op-r6", &["canary-acct"])
            .unwrap();

        let cid = ctrl
            .submit_intent(buy_intent("c-rest", "canary-acct", "btc-up", dec!(10)))
            .await
            .unwrap();
        ctrl.poll_and_apply_reports("canary-acct", 2_000)
            .await
            .unwrap();

        // Inject $50 venue cash divergence (P0-C).
        bridge.set_venue_cash(dec!(945), dec!(5));
        let rec = ctrl.reconcile_account("canary-acct", 3_000).await.unwrap();
        assert!(matches!(
            rec.balance_outcome,
            BalanceReconciliationOutcome::DivergenceDetected { .. }
        ));

        // Controller automatically rolled back to Disabled; local cash NOT overwritten.
        assert_eq!(ctrl.stage(), GrayscaleStage::Disabled);
        assert_eq!(ctrl.rollback_history().len(), 1);
        assert!(matches!(
            ctrl.rollback_history()[0].reason,
            RollbackReason::CashDivergence { .. }
        ));
        assert_eq!(
            ctrl.kernel()
                .account("canary-acct")
                .unwrap()
                .total_cash_usd(),
            dec!(1000)
        );

        // New risk entry is blocked, BUT cancel of resting order STILL succeeds!
        assert!(matches!(
            ctrl.submit_intent(buy_intent("c-blocked", "canary-acct", "btc-up", dec!(10)))
                .await,
            Err(GrayscaleError::StageBlocksNewLiveOrder { .. })
        ));
        ctrl.request_cancel("canary-acct", &cid, "unwind_after_rollback", 4_000)
            .await
            .unwrap();
        assert_eq!(bridge.cancel_calls.load(Ordering::SeqCst), 1);
        ctrl.poll_and_apply_reports("canary-acct", 4_100)
            .await
            .unwrap();
        assert_eq!(
            ctrl.kernel().order(&cid).unwrap().machine.state,
            UnifiedOrderState::Cancelled
        );
        assert!(
            ctrl.kernel()
                .verify_ledger_invariants("canary-acct")
                .is_ok()
        );
    }

    #[tokio::test]
    async fn grayscale_auto_rollback_on_overfill_and_consecutive_failures() {
        let bridge = Arc::new(MockLiveBridge::new("polymarket", dec!(1000)));
        let adapter = Arc::new(LiveVenueAdapter::new(
            Arc::new(TestPlugin {
                name: "polymarket".to_string(),
                provide_rules: true,
            }),
            bridge.clone(),
        ));
        let mut kernel = UnifiedExecutionKernel::new(adapter, UnifiedRiskLimits::default());
        kernel.seed_account_cash("canary-acct", dec!(1000));
        let mut ctrl = LiveGrayscaleController::new(kernel, canary_policy());
        ctrl.set_stage(GrayscaleStage::CanaryAccount, "op-r6", &["canary-acct"])
            .unwrap();

        let cid = ctrl
            .submit_intent(buy_intent("c-over", "canary-acct", "btc-up", dec!(10)))
            .await
            .unwrap();
        // Venue sends an overfill (12 > 10).
        bridge.push_report(ExecutionReport {
            seq: 2,
            venue_id: "polymarket".to_string(),
            account_id: "canary-acct".to_string(),
            client_order_id: cid.clone(),
            ts_ms: 2_000,
            kind: ExecutionReportKind::Fill {
                venue_order_id: Some(ExternalOrderId::new("live-c-over")),
                execution_id: ExecutionId::new("ex-over-1"),
                fill_price: dec!(0.50),
                fill_qty: dec!(12),
                fee_usd: Decimal::ZERO,
                is_maker: false,
            },
        });
        ctrl.poll_and_apply_reports("canary-acct", 2_100)
            .await
            .unwrap();

        assert_eq!(ctrl.stage(), GrayscaleStage::Disabled);
        assert!(matches!(
            ctrl.rollback_history().last().unwrap().reason,
            RollbackReason::OverfillAnomaly { .. }
        ));
        // Re-promotion fails closed while new_risk_blocked is active.
        assert!(matches!(
            ctrl.set_stage(GrayscaleStage::CanaryAccount, "op-r6", &["canary-acct"]),
            Err(GrayscaleError::StagePromotionBlocked(_))
        ));
    }

    #[tokio::test]
    async fn grayscale_consecutive_venue_failures_trigger_auto_rollback() {
        let bridge = Arc::new(MockLiveBridge::new("polymarket", dec!(1000)));
        bridge.fail_place.store(true, Ordering::SeqCst);
        let adapter = Arc::new(LiveVenueAdapter::new(
            Arc::new(TestPlugin {
                name: "polymarket".to_string(),
                provide_rules: true,
            }),
            bridge,
        ));
        let mut kernel = UnifiedExecutionKernel::new(adapter, UnifiedRiskLimits::default());
        kernel.seed_account_cash("canary-acct", dec!(1000));
        let mut ctrl = LiveGrayscaleController::new(kernel, canary_policy());
        ctrl.set_stage(GrayscaleStage::CanaryAccount, "op-r6", &["canary-acct"])
            .unwrap();

        let _ = ctrl
            .submit_intent(buy_intent("c-f1", "canary-acct", "btc-up", dec!(10)))
            .await;
        assert_eq!(ctrl.stage(), GrayscaleStage::CanaryAccount);
        let _ = ctrl
            .submit_intent(buy_intent("c-f2", "canary-acct", "btc-up", dec!(10)))
            .await;
        // max_consecutive_failures == 2 -> auto-rolled back to Disabled.
        assert_eq!(ctrl.stage(), GrayscaleStage::Disabled);
        assert!(matches!(
            ctrl.rollback_history().last().unwrap().reason,
            RollbackReason::ConsecutiveVenueFailures { count: 2, .. }
        ));
    }

    #[test]
    fn legacy_retirement_gate_fails_closed_until_all_soak_criteria_and_signoff_met() {
        let criteria = LegacyRetirementCriteria::default();
        let premature = LegacyRetirementEvidence {
            shadow_soak_hours: 12,
            shadow_cash_drift_usd: dec!(0.05),
            canary_completed_orders: 10,
            canary_auto_rollbacks: 1,
            unresolved_invariant_violations: 0,
            unresolved_dust_discrepancies: 1,
            operator_signoff_ref: None,
        };
        let v1 = evaluate_legacy_retirement(&criteria, &premature);
        assert!(!v1.ready_to_retire_legacy);
        assert_eq!(v1.blocking_reasons.len(), 6);

        let clean = LegacyRetirementEvidence {
            shadow_soak_hours: 48,
            shadow_cash_drift_usd: Decimal::ZERO,
            canary_completed_orders: 120,
            canary_auto_rollbacks: 0,
            unresolved_invariant_violations: 0,
            unresolved_dust_discrepancies: 0,
            operator_signoff_ref: Some("R6-SIGNOFF-2026-12-27".to_string()),
        };
        let v2 = evaluate_legacy_retirement(&criteria, &clean);
        assert!(v2.ready_to_retire_legacy);
        assert!(v2.blocking_reasons.is_empty());
    }
}
