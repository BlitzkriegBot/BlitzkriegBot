//! Event-Driven Exit Execution Controller (`ExitExecutionController`)
//! with Liquidity-Aware Partial Exit.
//!
//! Architectural separation:
//! - **Exit Decision Engine** (`crate::exit_policy`): decides *whether* and
//!   *why* a position should exit (`trigger_reason`, `observed_price`).
//! - **Exit Execution Engine** (`ExitExecutionController`): owns *how* the
//!   exit is executed across partial fills, book updates, cancellations,
//!   timeouts, and escalations without ever blocking an entire stop-loss exit
//!   solely because visible bid depth is smaller than the full position.
//!
//! Safety invariants enforced:
//! 1. **Mode-agnostic execution**: identical behavior across Dry, Live, and
//!    Backtest — never branches on execution mode; governed purely by
//!    `EffectiveCapabilitySnapshot` and live orderbook liquidity.
//! 2. **Never assume visible depth guarantees fill**: remaining position size
//!    is updated strictly from authoritative fill reports (`on_fill_report`).
//! 3. **Single in-flight exit lock**: at most one active exit order per
//!    `position_id` may be in flight at any time (never duplicate sells for the
//!    same shares).
//! 4. **Never bypass venue capabilities, instrument rules, or account
//!    permissions**: every slice is validated against
//!    `EffectiveCapabilitySnapshot` (venue `order.partial_fill` + `order.ioc` /
//!    `order.limit_order`, `InstrumentTradingRules` `min_order_size`,
//!    `quantity_step`, `price_tick`, and `AccountPermissions`).
//! 5. **Permanent correlated audit trail**: every lifecycle event is emitted to
//!    `ExitAuditLogger` with all 17 mandatory fields.

use crate::sim::Book;
use crate::unified_kernel::exit_audit::{
    ExitAuditEventKind, ExitAuditLogger, ExitAuditRecord, ExitTerminalStatus,
};
use blitzkrieg_market_api::risk_decision::{ExitRiskState, RiskPriority};
use blitzkrieg_market_api::unified_execution::negotiation::EffectiveCapabilitySnapshot;
use blitzkrieg_market_api::unified_execution::rules::{UnifiedOrderType, floor_to_step};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Configuration for `ExitExecutionController`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitControllerConfig {
    /// Enable liquidity-aware partial exits when visible bid depth < remaining.
    pub partial_exit_enabled: bool,
    /// Timeout (ms) before an unfilled in-flight exit order is cancelled & escalated.
    pub timeout_ms: i64,
    /// Maximum timeout/rejection escalations before failing safely.
    pub max_escalations: u32,
    /// Price-tick concession added per escalation step.
    pub escalation_step_ticks: i64,
    /// Maximum allowed adverse slippage fraction relative to `observed_price`
    /// (e.g. `0.20` = at most 20% below trigger observed price).
    pub max_slip_pct: Decimal,
    /// Maximum acceptable orderbook age (ms) for executable depth calculation.
    pub max_book_age_ms: i64,
}

impl Default for ExitControllerConfig {
    fn default() -> Self {
        Self {
            partial_exit_enabled: true,
            timeout_ms: 3_000,
            max_escalations: 4,
            escalation_step_ticks: 2,
            max_slip_pct: Decimal::new(20, 2), // 20%
            max_book_age_ms: 5_000,
        }
    }
}

/// Trigger input produced by Layer 1 (`HardRiskKernel`) / Exit Decision Engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitTriggerRequest {
    pub exit_intent_id: String,
    pub position_id: String,
    pub account_id: String,
    pub venue_id: String,
    pub instrument_id: String,
    pub trigger_reason: String,
    pub trigger_timestamp: i64,
    pub observed_price: Decimal,
    pub requested_quantity: Decimal,
    /// Optional SDARE `RiskDecision.decision_id` that initiated this exit.
    pub decision_id: Option<String>,
    /// Optional cross-layer audit correlation ID linking Layer 2 -> Layer 1 -> Layer 3.
    pub audit_correlation_id: Option<String>,
    /// Optional arbitrated P0-2 `RiskPriority`.
    pub decision_priority: Option<RiskPriority>,
}

/// Concrete sell order slice emitted by `ExitExecutionController`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitOrderCommand {
    pub exit_intent_id: String,
    pub position_id: String,
    pub client_order_id: String,
    pub account_id: String,
    pub venue_id: String,
    pub instrument_id: String,
    pub order_type: UnifiedOrderType,
    pub limit_price: Decimal,
    pub quantity: Decimal,
    pub executable_depth: Decimal,
    pub escalation_count: u32,
}

/// Authoritative fill report fed into `ExitExecutionController`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitFillReport {
    pub position_id: String,
    pub client_order_id: String,
    pub venue_order_id: Option<String>,
    pub trade_id: String,
    pub fill_quantity: Decimal,
    pub fill_price: Decimal,
    pub ts_ms: i64,
    /// True if the venue/simulator reports this order is now terminal (no
    /// further fills can arrive for `client_order_id`).
    pub order_terminal: bool,
}

/// Action emitted by `ExitExecutionController` to the execution transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitControllerAction {
    /// Submit a new partially-fillable sell order slice.
    SubmitOrder(ExitOrderCommand),
    /// Cancel the currently in-flight exit order before re-evaluating.
    CancelOrder {
        exit_intent_id: String,
        position_id: String,
        client_order_id: String,
        reason: String,
    },
    /// Waiting for fresh liquidity, an in-flight fill, or a cancel ACK.
    Wait { reason: String },
    /// Exit plan reached a terminal state.
    Terminal {
        exit_intent_id: String,
        status: ExitTerminalStatus,
        filled_quantity: Decimal,
        remaining_quantity: Decimal,
    },
}

/// Structured fail-closed errors from `ExitExecutionController`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitControllerError {
    InvalidRequest(String),
    PermissionsDenied(String),
    CapabilityUnsupported(String),
    RulesViolation(String),
}

/// Aggregated exit execution quality metrics maintained by the controller.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ExitExecutionQualityStats {
    pub total_intents: u64,
    pub completed_intents: u64,
    pub partial_intents: u64,
    pub failed_intents: u64,
    pub pending_reconciliation_intents: u64,
    pub liquidity_shortage_alerts: u64,
    pub total_escalations: u64,
    pub total_slices_submitted: u64,
    pub duplicate_fills_ignored: u64,
    pub total_latency_ms: i64,
    pub latency_samples: u64,
    pub total_realized_slippage: Decimal,
    pub slippage_samples: u64,
}

impl ExitExecutionQualityStats {
    pub fn avg_execution_latency_ms(&self) -> Option<i64> {
        (self.latency_samples > 0).then(|| self.total_latency_ms / self.latency_samples as i64)
    }

    pub fn avg_realized_slippage(&self) -> Option<Decimal> {
        (self.slippage_samples > 0).then(|| {
            (self.total_realized_slippage / Decimal::from(self.slippage_samples)).round_dp(6)
        })
    }
}

#[derive(Debug, Clone)]
struct InflightExitOrder {
    client_order_id: String,
    venue_order_id: Option<String>,
    submitted_qty: Decimal,
    filled_qty: Decimal,
    submitted_at_ms: i64,
    cancel_requested: bool,
}

/// Per-position active exit execution state machine.
#[derive(Debug, Clone)]
pub struct ActiveExitPlan {
    pub exit_intent_id: String,
    pub position_id: String,
    pub account_id: String,
    pub venue_id: String,
    pub instrument_id: String,
    pub trigger_reason: String,
    pub trigger_timestamp: i64,
    pub observed_price: Decimal,
    pub requested_quantity: Decimal,
    pub filled_quantity: Decimal,
    pub remaining_quantity: Decimal,
    pub total_fill_notional: Decimal,
    pub escalation_count: u32,
    pub last_executable_depth: Decimal,
    pub terminal_status: ExitTerminalStatus,
    pub liquidity_shortage_active: bool,
    /// Optional SDARE `RiskDecision.decision_id`.
    pub decision_id: Option<String>,
    /// Optional cross-layer audit correlation ID.
    pub audit_correlation_id: Option<String>,
    /// Optional P0-2 arbitrated `RiskPriority`.
    pub decision_priority: Option<RiskPriority>,
    /// Explicit P0-3 `ExitRiskState` — non-terminal states remain open risk exposure.
    pub exit_risk_state: ExitRiskState,
    inflight: Option<InflightExitOrder>,
    seen_trade_ids: HashSet<String>,
    next_slice_seq: u32,
}

impl ActiveExitPlan {
    pub fn average_fill_price(&self) -> Option<Decimal> {
        if self.filled_quantity > Decimal::ZERO {
            Some((self.total_fill_notional / self.filled_quantity).round_dp(6))
        } else {
            None
        }
    }

    pub fn realized_slippage(&self) -> Option<Decimal> {
        self.average_fill_price()
            .map(|avg| (self.observed_price - avg).round_dp(6))
    }

    pub fn has_inflight_order(&self) -> bool {
        self.inflight.is_some()
    }

    pub fn inflight_client_order_id(&self) -> Option<&str> {
        self.inflight.as_ref().map(|o| o.client_order_id.as_str())
    }

    #[allow(clippy::too_many_arguments)]
    fn audit_record(
        &self,
        event_kind: ExitAuditEventKind,
        event_ts_ms: i64,
        submitted_quantity: Decimal,
        rejection_reason: Option<String>,
        client_order_id: Option<String>,
        venue_order_id: Option<String>,
        trade_id: Option<String>,
    ) -> ExitAuditRecord {
        ExitAuditRecord {
            exit_intent_id: self.exit_intent_id.clone(),
            position_id: self.position_id.clone(),
            account_id: self.account_id.clone(),
            venue_id: self.venue_id.clone(),
            instrument_id: self.instrument_id.clone(),
            event_kind,
            event_ts_ms,
            trigger_reason: self.trigger_reason.clone(),
            trigger_timestamp: self.trigger_timestamp,
            observed_price: self.observed_price,
            requested_quantity: self.requested_quantity,
            executable_depth: self.last_executable_depth,
            submitted_quantity,
            filled_quantity: self.filled_quantity,
            remaining_quantity: self.remaining_quantity,
            average_fill_price: self.average_fill_price(),
            rejection_reason,
            escalation_count: self.escalation_count,
            execution_latency: Some(event_ts_ms.saturating_sub(self.trigger_timestamp)),
            realized_slippage: self.realized_slippage(),
            terminal_status: self.terminal_status,
            client_order_id,
            venue_order_id,
            trade_id,
            decision_id: self.decision_id.clone(),
            audit_correlation_id: self.audit_correlation_id.clone(),
            decision_priority: self.decision_priority.map(|p| p.as_str().to_string()),
            exit_risk_state: Some(self.exit_risk_state.as_str().to_string()),
            exit_origin: Some(crate::engine_split::infer_exit_origin_from_reason(
                &self.trigger_reason,
            )),
            origin_reason_code: None,
        }
    }
}

/// Independent event-driven Exit Execution Controller.
pub struct ExitExecutionController {
    config: ExitControllerConfig,
    plans: HashMap<String, ActiveExitPlan>,
    audit: ExitAuditLogger,
    stats: ExitExecutionQualityStats,
}

impl ExitExecutionController {
    pub fn new(config: ExitControllerConfig, audit: ExitAuditLogger) -> Self {
        Self {
            config,
            plans: HashMap::new(),
            audit,
            stats: ExitExecutionQualityStats::default(),
        }
    }

    pub fn config(&self) -> &ExitControllerConfig {
        &self.config
    }

    pub fn audit_logger(&self) -> &ExitAuditLogger {
        &self.audit
    }

    pub fn quality_stats(&self) -> &ExitExecutionQualityStats {
        &self.stats
    }

    pub fn plan(&self, position_id: &str) -> Option<&ActiveExitPlan> {
        self.plans.get(position_id)
    }

    /// Return all non-terminal exit plans that still represent open P0-3 risk exposure.
    pub fn open_exit_risk_exposures(&self) -> Vec<(&ActiveExitPlan, ExitRiskState)> {
        self.plans
            .values()
            .filter(|p| p.exit_risk_state.is_open_risk_exposure())
            .map(|p| (p, p.exit_risk_state))
            .collect()
    }

    /// Trigger a new liquidity-aware exit for `req`.
    ///
    /// Enforces:
    /// - Mode-agnostic execution (identical across Dry, Live, and Backtest).
    /// - Single in-flight exit lock per `position_id` (duplicate trigger returns `Wait`).
    /// - Strict venue capabilities (`order.partial_fill` + `order.ioc`/`order.limit_order`),
    ///   instrument rules (`min_order_size`, `quantity_step`, `price_tick`), and
    ///   account permissions (`credentials_verified`, `is_active_at`, `allowed_instruments`).
    pub fn trigger_exit(
        &mut self,
        req: ExitTriggerRequest,
        book: &Book,
        snapshot: &EffectiveCapabilitySnapshot,
        now_ms: i64,
    ) -> Result<ExitControllerAction, ExitControllerError> {
        if req.requested_quantity <= Decimal::ZERO || req.observed_price <= Decimal::ZERO {
            return Err(ExitControllerError::InvalidRequest(
                "requested_quantity and observed_price must be positive".to_string(),
            ));
        }

        // Single in-flight exit lock: never submit duplicate sells for the same position.
        if let Some(existing) = self.plans.get(&req.position_id)
            && existing.terminal_status == ExitTerminalStatus::InProgress
        {
            return Ok(ExitControllerAction::Wait {
                reason: format!(
                    "exit already in progress for position `{}` (intent `{}`)",
                    req.position_id, existing.exit_intent_id
                ),
            });
        }

        // Validate permissions & partial-fill capability before creating plan.
        self.validate_snapshot_for_exit(snapshot, now_ms)?;

        let plan = ActiveExitPlan {
            exit_intent_id: req.exit_intent_id,
            position_id: req.position_id.clone(),
            account_id: req.account_id,
            venue_id: req.venue_id,
            instrument_id: req.instrument_id,
            trigger_reason: req.trigger_reason,
            trigger_timestamp: req.trigger_timestamp,
            observed_price: req.observed_price,
            requested_quantity: req.requested_quantity,
            filled_quantity: Decimal::ZERO,
            remaining_quantity: req.requested_quantity,
            total_fill_notional: Decimal::ZERO,
            escalation_count: 0,
            last_executable_depth: Decimal::ZERO,
            terminal_status: ExitTerminalStatus::InProgress,
            liquidity_shortage_active: false,
            decision_id: req.decision_id,
            audit_correlation_id: req.audit_correlation_id,
            decision_priority: req.decision_priority,
            exit_risk_state: ExitRiskState::ExitPending,
            inflight: None,
            seen_trade_ids: HashSet::new(),
            next_slice_seq: 0,
        };
        self.stats.total_intents += 1;
        self.audit.record(plan.audit_record(
            ExitAuditEventKind::Triggered,
            now_ms,
            Decimal::ZERO,
            None,
            None,
            None,
            None,
        ));
        self.plans.insert(req.position_id.clone(), plan);
        self.plan_next_slice(&req.position_id, book, snapshot, now_ms)
    }

    /// Market-event-driven evaluation: called whenever the orderbook updates for
    /// an active exit position. Submits the next liquidity-aware slice if no
    /// exit order is currently in flight.
    pub fn on_book_update(
        &mut self,
        position_id: &str,
        book: &Book,
        snapshot: &EffectiveCapabilitySnapshot,
        now_ms: i64,
    ) -> Result<ExitControllerAction, ExitControllerError> {
        let Some(plan) = self.plans.get(position_id) else {
            return Ok(ExitControllerAction::Wait {
                reason: "no active exit plan".to_string(),
            });
        };
        if plan.terminal_status != ExitTerminalStatus::InProgress {
            return Ok(ExitControllerAction::Terminal {
                exit_intent_id: plan.exit_intent_id.clone(),
                status: plan.terminal_status,
                filled_quantity: plan.filled_quantity,
                remaining_quantity: plan.remaining_quantity,
            });
        }
        if plan.inflight.is_some() {
            return Ok(ExitControllerAction::Wait {
                reason: "exit order already in flight".to_string(),
            });
        }
        self.plan_next_slice(position_id, book, snapshot, now_ms)
    }

    /// Apply an authoritative fill report.
    ///
    /// - Idempotent on `trade_id` (duplicate fill reports are ignored).
    /// - Updates `filled_quantity` and `remaining_quantity` strictly from real
    ///   fills (never from visible depth estimates).
    /// - Handles cancel-vs-fill races safely: even if cancel was already
    ///   requested, a real fill is ALWAYS booked faithfully.
    /// - Immediately re-evaluates remaining shares on `book` when the slice
    ///   terminates and remaining shares > 0.
    pub fn on_fill_report(
        &mut self,
        report: ExitFillReport,
        book: &Book,
        snapshot: &EffectiveCapabilitySnapshot,
    ) -> Result<ExitControllerAction, ExitControllerError> {
        let Some(plan) = self.plans.get_mut(&report.position_id) else {
            return Ok(ExitControllerAction::Wait {
                reason: "no active exit plan for fill".to_string(),
            });
        };

        // Idempotency guard: duplicate trade_id must never double-count fills.
        if plan.seen_trade_ids.contains(&report.trade_id) {
            self.stats.duplicate_fills_ignored += 1;
            return Ok(ExitControllerAction::Wait {
                reason: format!("duplicate fill ignored: {}", report.trade_id),
            });
        }
        if report.fill_quantity <= Decimal::ZERO {
            return Ok(ExitControllerAction::Wait {
                reason: "non-positive fill quantity ignored".to_string(),
            });
        }

        plan.seen_trade_ids.insert(report.trade_id.clone());
        let applied_qty = report.fill_quantity.min(plan.remaining_quantity);
        plan.filled_quantity += applied_qty;
        plan.remaining_quantity =
            (plan.requested_quantity - plan.filled_quantity).max(Decimal::ZERO);
        plan.total_fill_notional += applied_qty * report.fill_price;

        let mut slice_done = report.order_terminal;
        if let Some(inflight) = plan.inflight.as_mut()
            && inflight.client_order_id == report.client_order_id
        {
            if report.venue_order_id.is_some() {
                inflight.venue_order_id = report.venue_order_id.clone();
            }
            inflight.filled_qty += applied_qty;
            if inflight.filled_qty >= inflight.submitted_qty {
                slice_done = true;
            }
        }
        if slice_done
            && plan
                .inflight
                .as_ref()
                .is_some_and(|o| o.client_order_id == report.client_order_id)
        {
            plan.inflight = None;
        }

        let is_complete = plan.remaining_quantity.is_zero();
        if is_complete {
            plan.terminal_status = ExitTerminalStatus::Completed;
            plan.exit_risk_state = ExitRiskState::ExitCompleted;
            plan.inflight = None;
        } else {
            plan.exit_risk_state = ExitRiskState::PartiallyExiting;
        }

        let fill_event = if is_complete {
            ExitAuditEventKind::FinalFill
        } else {
            ExitAuditEventKind::PartialFill
        };
        self.audit.record(plan.audit_record(
            fill_event,
            report.ts_ms,
            applied_qty,
            None,
            Some(report.client_order_id.clone()),
            report.venue_order_id.clone(),
            Some(report.trade_id.clone()),
        ));
        self.audit.record(plan.audit_record(
            ExitAuditEventKind::LedgerAndPositionUpdated,
            report.ts_ms,
            applied_qty,
            None,
            Some(report.client_order_id),
            report.venue_order_id,
            Some(report.trade_id),
        ));

        if is_complete {
            self.stats.completed_intents += 1;
            self.stats.total_latency_ms += report.ts_ms.saturating_sub(plan.trigger_timestamp);
            self.stats.latency_samples += 1;
            if let Some(slip) = plan.realized_slippage() {
                self.stats.total_realized_slippage += slip;
                self.stats.slippage_samples += 1;
            }
            return Ok(ExitControllerAction::Terminal {
                exit_intent_id: plan.exit_intent_id.clone(),
                status: ExitTerminalStatus::Completed,
                filled_quantity: plan.filled_quantity,
                remaining_quantity: Decimal::ZERO,
            });
        }

        if slice_done {
            return self.plan_next_slice(&report.position_id, book, snapshot, report.ts_ms);
        }

        Ok(ExitControllerAction::Wait {
            reason: "partial fill applied; awaiting remainder or terminal order status".to_string(),
        })
    }

    /// Handle confirmed venue cancel ACK for an in-flight exit slice.
    /// Only after confirmed ACK is the in-flight lock released so the next
    /// slice can be evaluated without ever duplicating exposure.
    pub fn on_cancel_ack(
        &mut self,
        position_id: &str,
        client_order_id: &str,
        book: &Book,
        snapshot: &EffectiveCapabilitySnapshot,
        now_ms: i64,
    ) -> Result<ExitControllerAction, ExitControllerError> {
        let Some(plan) = self.plans.get_mut(position_id) else {
            return Ok(ExitControllerAction::Wait {
                reason: "no active exit plan for cancel ack".to_string(),
            });
        };
        if plan.terminal_status != ExitTerminalStatus::InProgress {
            return Ok(ExitControllerAction::Terminal {
                exit_intent_id: plan.exit_intent_id.clone(),
                status: plan.terminal_status,
                filled_quantity: plan.filled_quantity,
                remaining_quantity: plan.remaining_quantity,
            });
        }
        if plan
            .inflight
            .as_ref()
            .is_some_and(|o| o.client_order_id == client_order_id)
        {
            plan.inflight = None;
        }
        self.plan_next_slice(position_id, book, snapshot, now_ms)
    }

    /// Handle venue/simulator rejection of an in-flight exit slice.
    /// Permanently logs the exact `rejection_reason` and escalates (or fails
    /// safely if `max_escalations` is exceeded).
    pub fn on_order_rejected(
        &mut self,
        position_id: &str,
        client_order_id: &str,
        reason: impl Into<String>,
        book: &Book,
        snapshot: &EffectiveCapabilitySnapshot,
        now_ms: i64,
    ) -> Result<ExitControllerAction, ExitControllerError> {
        let reason_str = reason.into();
        let Some(plan) = self.plans.get_mut(position_id) else {
            return Ok(ExitControllerAction::Wait {
                reason: "no active exit plan for rejection".to_string(),
            });
        };
        let submitted_qty = plan
            .inflight
            .as_ref()
            .filter(|o| o.client_order_id == client_order_id)
            .map(|o| o.submitted_qty)
            .unwrap_or(Decimal::ZERO);
        if plan
            .inflight
            .as_ref()
            .is_some_and(|o| o.client_order_id == client_order_id)
        {
            plan.inflight = None;
        }

        plan.escalation_count += 1;
        self.stats.total_escalations += 1;
        // P0-3: a rejected exit order NEVER completes an exit; remaining exposure
        // stays explicitly tracked as ExitBlocked until filled or reconciled.
        plan.exit_risk_state = ExitRiskState::ExitBlocked;

        let exhausted = plan.escalation_count > self.config.max_escalations;
        if exhausted {
            plan.terminal_status = if plan.filled_quantity > Decimal::ZERO {
                self.stats.partial_intents += 1;
                ExitTerminalStatus::Partial
            } else {
                self.stats.failed_intents += 1;
                ExitTerminalStatus::Failed
            };
        }

        self.audit.record(plan.audit_record(
            ExitAuditEventKind::OrderRejected,
            now_ms,
            submitted_qty,
            Some(reason_str),
            Some(client_order_id.to_string()),
            None,
            None,
        ));

        if exhausted {
            return Ok(ExitControllerAction::Terminal {
                exit_intent_id: plan.exit_intent_id.clone(),
                status: plan.terminal_status,
                filled_quantity: plan.filled_quantity,
                remaining_quantity: plan.remaining_quantity,
            });
        }

        self.audit.record(plan.audit_record(
            ExitAuditEventKind::Repriced,
            now_ms,
            Decimal::ZERO,
            None,
            None,
            None,
            None,
        ));
        self.plan_next_slice(position_id, book, snapshot, now_ms)
    }

    /// Periodic timeout check: if an in-flight exit order has stalled beyond
    /// `timeout_ms`, issue `CancelOrder` (holding the in-flight lock until ACK)
    /// and bump `escalation_count`. If cancel itself times out past
    /// `max_escalations`, abort cleanly into `PendingReconciliation`.
    pub fn on_timeout_tick(&mut self, position_id: &str, now_ms: i64) -> ExitControllerAction {
        let Some(plan) = self.plans.get_mut(position_id) else {
            return ExitControllerAction::Wait {
                reason: "no active exit plan".to_string(),
            };
        };
        if plan.terminal_status != ExitTerminalStatus::InProgress {
            return ExitControllerAction::Terminal {
                exit_intent_id: plan.exit_intent_id.clone(),
                status: plan.terminal_status,
                filled_quantity: plan.filled_quantity,
                remaining_quantity: plan.remaining_quantity,
            };
        }
        let Some(inflight) = plan.inflight.as_mut() else {
            return ExitControllerAction::Wait {
                reason: "no in-flight order to time out".to_string(),
            };
        };
        if now_ms.saturating_sub(inflight.submitted_at_ms) < self.config.timeout_ms {
            return ExitControllerAction::Wait {
                reason: "within timeout window".to_string(),
            };
        }

        let cid = inflight.client_order_id.clone();
        let vid = inflight.venue_order_id.clone();
        let submitted_qty = inflight.submitted_qty;

        if inflight.cancel_requested {
            // Cancel ACK never arrived -> fail safe into ReconciliationRequired,
            // never submit a duplicate exit order!
            plan.terminal_status = ExitTerminalStatus::PendingReconciliation;
            plan.exit_risk_state = ExitRiskState::ReconciliationRequired;
            self.stats.pending_reconciliation_intents += 1;
            self.audit.record(plan.audit_record(
                ExitAuditEventKind::AbortedForReconciliation,
                now_ms,
                submitted_qty,
                Some("exit_cancel_ack_timeout".to_string()),
                Some(cid),
                vid,
                None,
            ));
            return ExitControllerAction::Terminal {
                exit_intent_id: plan.exit_intent_id.clone(),
                status: ExitTerminalStatus::PendingReconciliation,
                filled_quantity: plan.filled_quantity,
                remaining_quantity: plan.remaining_quantity,
            };
        }

        inflight.cancel_requested = true;
        plan.escalation_count += 1;
        self.stats.total_escalations += 1;
        self.audit.record(plan.audit_record(
            ExitAuditEventKind::CancelRequested,
            now_ms,
            submitted_qty,
            Some("exit_order_timeout_escalation".to_string()),
            Some(cid.clone()),
            vid,
            None,
        ));
        ExitControllerAction::CancelOrder {
            exit_intent_id: plan.exit_intent_id.clone(),
            position_id: plan.position_id.clone(),
            client_order_id: cid,
            reason: "exit_order_timeout_escalation".to_string(),
        }
    }

    fn validate_snapshot_for_exit(
        &self,
        snapshot: &EffectiveCapabilitySnapshot,
        now_ms: i64,
    ) -> Result<(), ExitControllerError> {
        let perms = snapshot.permissions();
        if !perms.credentials_verified {
            return Err(ExitControllerError::PermissionsDenied(
                "account credentials are not verified".to_string(),
            ));
        }
        if !perms.is_active_at(now_ms) {
            return Err(ExitControllerError::PermissionsDenied(
                "account permissions expired or not yet effective".to_string(),
            ));
        }
        if let Some(allowed) = &perms.allowed_instruments
            && !allowed.iter().any(|id| id == &snapshot.instrument_id)
        {
            return Err(ExitControllerError::PermissionsDenied(format!(
                "instrument `{}` is not permitted for account `{}`",
                snapshot.instrument_id, perms.account_id
            )));
        }
        let caps = snapshot.capabilities();
        if self.config.partial_exit_enabled && !caps.order.partial_fill.allows_new_risk() {
            return Err(ExitControllerError::CapabilityUnsupported(
                "venue does not declare supported partial_fill capability".to_string(),
            ));
        }
        let supports_ioc = caps.order.ioc.allows_new_risk();
        let supports_limit = caps.order.limit_order.allows_new_risk();
        if !supports_ioc && !supports_limit {
            return Err(ExitControllerError::CapabilityUnsupported(
                "venue supports neither IOC nor Limit orders for partial exit".to_string(),
            ));
        }
        Ok(())
    }

    fn plan_next_slice(
        &mut self,
        position_id: &str,
        book: &Book,
        snapshot: &EffectiveCapabilitySnapshot,
        now_ms: i64,
    ) -> Result<ExitControllerAction, ExitControllerError> {
        self.validate_snapshot_for_exit(snapshot, now_ms)?;

        let rules = snapshot.rules();
        let tick = rules.submission.price_tick.max(Decimal::new(1, 4));
        let qty_step = rules.submission.quantity_step.max(Decimal::ONE);
        let min_order_size = rules.submission.min_order_size.max(Decimal::ZERO);
        let order_type = if snapshot.capabilities().order.ioc.allows_new_risk() {
            UnifiedOrderType::FillAndKill
        } else {
            UnifiedOrderType::LimitGtc
        };

        let Some(plan) = self.plans.get_mut(position_id) else {
            return Ok(ExitControllerAction::Wait {
                reason: "no active exit plan".to_string(),
            });
        };

        if plan.remaining_quantity <= Decimal::ZERO {
            plan.terminal_status = ExitTerminalStatus::Completed;
            plan.exit_risk_state = ExitRiskState::ExitCompleted;
            return Ok(ExitControllerAction::Terminal {
                exit_intent_id: plan.exit_intent_id.clone(),
                status: ExitTerminalStatus::Completed,
                filled_quantity: plan.filled_quantity,
                remaining_quantity: Decimal::ZERO,
            });
        }

        // Check book freshness.
        if book.received_ms > 0
            && self.config.max_book_age_ms > 0
            && now_ms.saturating_sub(book.received_ms) > self.config.max_book_age_ms
        {
            plan.last_executable_depth = Decimal::ZERO;
            return self.record_liquidity_shortage(position_id, now_ms, "stale_orderbook");
        }

        // Compute allowed floor price based on observed_price, max_slip_pct, and escalation ticks.
        let floor_by_slip =
            (plan.observed_price * (Decimal::ONE - self.config.max_slip_pct)).max(tick);
        let concession =
            Decimal::from(plan.escalation_count as i64 * self.config.escalation_step_ticks) * tick;
        let base_limit = (plan.observed_price - concession).max(floor_by_slip);
        let limit_price = floor_to_step(base_limit, tick).max(tick);

        // Compute executable bid depth at or above `limit_price`.
        let raw_depth: Decimal = book
            .bids
            .iter()
            .filter(|(px, sz)| *px >= limit_price && *sz > Decimal::ZERO)
            .map(|(_, sz)| *sz)
            .sum();
        plan.last_executable_depth = raw_depth;

        if raw_depth <= Decimal::ZERO {
            return self.record_liquidity_shortage(position_id, now_ms, "empty_or_vanished_bids");
        }

        let target_raw = if self.config.partial_exit_enabled {
            raw_depth.min(plan.remaining_quantity)
        } else {
            if raw_depth < plan.remaining_quantity {
                return self.record_liquidity_shortage(
                    position_id,
                    now_ms,
                    "full_depth_unavailable_partial_disabled",
                );
            }
            plan.remaining_quantity
        };

        // Respect venue quantity_step (always floor, never round up) and min_order_size.
        let slice_qty = floor_to_step(target_raw, qty_step);
        if slice_qty <= Decimal::ZERO {
            return self.record_liquidity_shortage(
                position_id,
                now_ms,
                "executable_depth_below_quantity_step",
            );
        }

        // If the entire remaining position is below min_order_size, do NOT bypass
        // venue minimum size rules — surface an explicit refusal / safe partial stop.
        if slice_qty < min_order_size {
            if plan.remaining_quantity < min_order_size {
                plan.exit_risk_state = ExitRiskState::ReconciliationRequired;
                plan.terminal_status = if plan.filled_quantity > Decimal::ZERO {
                    self.stats.partial_intents += 1;
                    ExitTerminalStatus::Partial
                } else {
                    self.stats.failed_intents += 1;
                    ExitTerminalStatus::Failed
                };
                self.audit.record(plan.audit_record(
                    ExitAuditEventKind::OrderRejected,
                    now_ms,
                    slice_qty,
                    Some(format!(
                        "remaining_qty_below_venue_min_order_size: {} < {}",
                        plan.remaining_quantity, min_order_size
                    )),
                    None,
                    None,
                    None,
                ));
                return Ok(ExitControllerAction::Terminal {
                    exit_intent_id: plan.exit_intent_id.clone(),
                    status: plan.terminal_status,
                    filled_quantity: plan.filled_quantity,
                    remaining_quantity: plan.remaining_quantity,
                });
            }
            return self.record_liquidity_shortage(
                position_id,
                now_ms,
                "executable_depth_below_min_order_size",
            );
        }

        // Clear shortage flag once executable liquidity is available.
        plan.liquidity_shortage_active = false;
        plan.exit_risk_state = if plan.filled_quantity > Decimal::ZERO {
            ExitRiskState::PartiallyExiting
        } else {
            ExitRiskState::ExitPending
        };
        plan.next_slice_seq += 1;
        let client_order_id = format!("{}-s{}", plan.exit_intent_id, plan.next_slice_seq);
        plan.inflight = Some(InflightExitOrder {
            client_order_id: client_order_id.clone(),
            venue_order_id: None,
            submitted_qty: slice_qty,
            filled_qty: Decimal::ZERO,
            submitted_at_ms: now_ms,
            cancel_requested: false,
        });
        self.stats.total_slices_submitted += 1;
        self.audit.record(plan.audit_record(
            ExitAuditEventKind::OrderSubmitted,
            now_ms,
            slice_qty,
            None,
            Some(client_order_id.clone()),
            None,
            None,
        ));

        Ok(ExitControllerAction::SubmitOrder(ExitOrderCommand {
            exit_intent_id: plan.exit_intent_id.clone(),
            position_id: plan.position_id.clone(),
            client_order_id,
            account_id: plan.account_id.clone(),
            venue_id: plan.venue_id.clone(),
            instrument_id: plan.instrument_id.clone(),
            order_type,
            limit_price,
            quantity: slice_qty,
            executable_depth: raw_depth,
            escalation_count: plan.escalation_count,
        }))
    }

    fn record_liquidity_shortage(
        &mut self,
        position_id: &str,
        now_ms: i64,
        reason: &str,
    ) -> Result<ExitControllerAction, ExitControllerError> {
        let Some(plan) = self.plans.get_mut(position_id) else {
            return Ok(ExitControllerAction::Wait {
                reason: reason.to_string(),
            });
        };
        // P0-3: Liquidity shortage transitions the plan to explicit ExitBlocked.
        plan.exit_risk_state = ExitRiskState::ExitBlocked;
        if !plan.liquidity_shortage_active {
            plan.liquidity_shortage_active = true;
            self.stats.liquidity_shortage_alerts += 1;
            self.audit.record(plan.audit_record(
                ExitAuditEventKind::LiquidityShortageAlert,
                now_ms,
                Decimal::ZERO,
                Some(reason.to_string()),
                None,
                None,
                None,
            ));
        }
        Ok(ExitControllerAction::Wait {
            reason: reason.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::unified_execution::capabilities::{
        CapabilityState, VenueCapabilities,
    };
    use blitzkrieg_market_api::unified_execution::ids::RuleVersionId;
    use blitzkrieg_market_api::unified_execution::negotiation::CapabilityNegotiator;
    use blitzkrieg_market_api::unified_execution::permissions::AccountPermissions;
    use blitzkrieg_market_api::unified_execution::rules::{
        CapabilitySupport, FeeScheduleRule, FillReportRules, InstrumentTradingRules,
        OrderSubmissionRules,
    };
    use rust_decimal_macros::dec;
    use std::sync::Arc;

    fn make_snapshot(
        partial_fill_supported: bool,
        min_order_size: Decimal,
        quantity_step: Decimal,
        credentials_verified: bool,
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
            rule_version: RuleVersionId::new("poly-test-v1"),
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
                supported_order_types: vec![
                    UnifiedOrderType::LimitGtc,
                    UnifiedOrderType::FillAndKill,
                ],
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
        let mut perms =
            AccountPermissions::verified_spot_trading("acct-1", "polymarket", "perm:v1");
        perms.credentials_verified = credentials_verified;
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
            exit_intent_id: "exit-71-001".into(),
            position_id: "pos-71".into(),
            account_id: "acct-1".into(),
            venue_id: "polymarket".into(),
            instrument_id: "tok-up".into(),
            trigger_reason: "StopLoss".into(),
            trigger_timestamp: 10_000,
            observed_price: dec!(0.25),
            requested_quantity: qty,
            decision_id: Some("dec-test-001".into()),
            audit_correlation_id: Some("corr-test-001".into()),
            decision_priority: Some(RiskPriority::P1MandatoryExitOrRiskReduction),
        }
    }

    /// Acceptance Test 1, 2, 3:
    /// - 71-share position with only 67.34 bid depth available (never rejects whole exit)
    /// - First partial fill fills LESS than visible depth (e.g. 50 shares — never assumes visible depth guarantees fill)
    /// - Remaining 21 shares re-evaluated on fresh book and exited cleanly to 0 remaining
    /// - Single in-flight lock prevents duplicate concurrent exit sells
    #[test]
    fn acceptance_71_shares_partial_depth_first_partial_fill_and_reexit_remaining() {
        let mut ctrl = ExitExecutionController::new(
            ExitControllerConfig::default(),
            ExitAuditLogger::tracing_only(),
        );
        let snap = make_snapshot(true, dec!(1), dec!(1), true);
        let book1 = make_book(vec![(dec!(0.25), dec!(67.34))], 10_000);

        // 1) Trigger 71 shares with 67.34 depth -> submits floored integer 67 shares.
        let act1 = ctrl
            .trigger_exit(make_trigger(dec!(71)), &book1, &snap, 10_000)
            .expect("partial exit must not reject 71-share stop-loss");
        let cmd1 = match act1 {
            ExitControllerAction::SubmitOrder(c) => c,
            other => panic!("expected SubmitOrder, got {other:?}"),
        };
        assert_eq!(cmd1.quantity, dec!(67));
        assert_eq!(cmd1.limit_price, dec!(0.25));
        assert_eq!(cmd1.executable_depth, dec!(67.34));

        // Duplicate trigger / book update while slice 1 is in flight MUST NOT double-sell.
        let dup_trigger = ctrl
            .trigger_exit(make_trigger(dec!(71)), &book1, &snap, 10_050)
            .unwrap();
        assert!(matches!(dup_trigger, ExitControllerAction::Wait { .. }));
        let dup_book = ctrl
            .on_book_update("pos-71", &book1, &snap, 10_060)
            .unwrap();
        assert!(matches!(dup_book, ExitControllerAction::Wait { .. }));

        // 2) First partial fill fills only 50 of 67 submitted shares (visible depth != guaranteed fill).
        let book2 = make_book(vec![(dec!(0.24), dec!(25))], 10_200);
        let act2 = ctrl
            .on_fill_report(
                ExitFillReport {
                    position_id: "pos-71".into(),
                    client_order_id: cmd1.client_order_id.clone(),
                    venue_order_id: Some("vo-1".into()),
                    trade_id: "tr-1".into(),
                    fill_quantity: dec!(50),
                    fill_price: dec!(0.25),
                    ts_ms: 10_200,
                    order_terminal: true,
                },
                &book2,
                &snap,
            )
            .unwrap();
        // Remaining 21 shares are below observed_price 0.25 (book2 is at 0.24),
        // so without escalation it alerts liquidity shortage; after price tick or
        // fresh 0.25 bid it immediately submits the 21-share remainder.
        assert!(matches!(act2, ExitControllerAction::Wait { .. }));
        assert_eq!(ctrl.plan("pos-71").unwrap().filled_quantity, dec!(50));
        assert_eq!(ctrl.plan("pos-71").unwrap().remaining_quantity, dec!(21));

        // 3) Fresh book shows 21+ shares at 0.25 -> re-exit remaining 21 shares.
        let book3 = make_book(vec![(dec!(0.25), dec!(30))], 10_300);
        let act3 = ctrl
            .on_book_update("pos-71", &book3, &snap, 10_300)
            .unwrap();
        let cmd2 = match act3 {
            ExitControllerAction::SubmitOrder(c) => c,
            other => panic!("expected SubmitOrder for remaining 21 shares, got {other:?}"),
        };
        assert_eq!(cmd2.quantity, dec!(21));

        // Final fill completes the 71-share exit.
        let act4 = ctrl
            .on_fill_report(
                ExitFillReport {
                    position_id: "pos-71".into(),
                    client_order_id: cmd2.client_order_id.clone(),
                    venue_order_id: Some("vo-2".into()),
                    trade_id: "tr-2".into(),
                    fill_quantity: dec!(21),
                    fill_price: dec!(0.25),
                    ts_ms: 10_400,
                    order_terminal: true,
                },
                &book3,
                &snap,
            )
            .unwrap();
        assert_eq!(
            act4,
            ExitControllerAction::Terminal {
                exit_intent_id: "exit-71-001".into(),
                status: ExitTerminalStatus::Completed,
                filled_quantity: dec!(71),
                remaining_quantity: dec!(0),
            }
        );

        let audit = ctrl.audit_logger().records_for_intent("exit-71-001");
        assert!(
            audit
                .iter()
                .any(|r| r.event_kind == ExitAuditEventKind::Triggered)
        );
        assert!(
            audit
                .iter()
                .any(|r| r.event_kind == ExitAuditEventKind::OrderSubmitted)
        );
        assert!(
            audit
                .iter()
                .any(|r| r.event_kind == ExitAuditEventKind::PartialFill)
        );
        assert!(
            audit
                .iter()
                .any(|r| r.event_kind == ExitAuditEventKind::FinalFill)
        );
        assert!(
            audit
                .iter()
                .any(|r| r.event_kind == ExitAuditEventKind::LedgerAndPositionUpdated)
        );
        assert_eq!(ctrl.quality_stats().completed_intents, 1);
        assert_eq!(ctrl.quality_stats().avg_execution_latency_ms(), Some(400));
    }

    /// Acceptance Test 4: Cancel vs Fill race.
    /// Order times out -> CancelRequested issued -> fill arrives BEFORE cancel ACK ->
    /// real fill is booked faithfully, cancel ACK does not double-sell filled shares.
    #[test]
    fn acceptance_cancel_vs_fill_race_books_real_fill_without_duplicate_sell() {
        let mut ctrl = ExitExecutionController::new(
            ExitControllerConfig {
                timeout_ms: 1_000,
                ..Default::default()
            },
            ExitAuditLogger::tracing_only(),
        );
        let snap = make_snapshot(true, dec!(1), dec!(1), true);
        let book = make_book(vec![(dec!(0.25), dec!(50))], 10_000);

        let cmd1 = match ctrl
            .trigger_exit(make_trigger(dec!(71)), &book, &snap, 10_000)
            .unwrap()
        {
            ExitControllerAction::SubmitOrder(c) => c,
            other => panic!("expected SubmitOrder, got {other:?}"),
        };
        assert_eq!(cmd1.quantity, dec!(50));

        // Timeout triggers CancelRequested, lock remains held until ACK.
        let cancel_act = ctrl.on_timeout_tick("pos-71", 11_100);
        assert!(matches!(
            cancel_act,
            ExitControllerAction::CancelOrder { .. }
        ));
        assert!(ctrl.plan("pos-71").unwrap().has_inflight_order());

        // Fill races ahead of cancel ACK: 40 shares filled on the cancelled order!
        let race_fill = ctrl
            .on_fill_report(
                ExitFillReport {
                    position_id: "pos-71".into(),
                    client_order_id: cmd1.client_order_id.clone(),
                    venue_order_id: Some("vo-race".into()),
                    trade_id: "tr-race-1".into(),
                    fill_quantity: dec!(40),
                    fill_price: dec!(0.25),
                    ts_ms: 11_150,
                    order_terminal: false,
                },
                &book,
                &snap,
            )
            .unwrap();
        assert!(matches!(race_fill, ExitControllerAction::Wait { .. }));
        assert_eq!(ctrl.plan("pos-71").unwrap().filled_quantity, dec!(40));
        assert_eq!(ctrl.plan("pos-71").unwrap().remaining_quantity, dec!(31));

        // Now cancel ACK arrives -> releases lock and submits ONLY the remaining 31 shares.
        let book_after = make_book(vec![(dec!(0.24), dec!(40))], 11_200);
        let after_ack = ctrl
            .on_cancel_ack("pos-71", &cmd1.client_order_id, &book_after, &snap, 11_200)
            .unwrap();
        let cmd2 = match after_ack {
            ExitControllerAction::SubmitOrder(c) => c,
            other => panic!("expected SubmitOrder for remaining 31 shares, got {other:?}"),
        };
        assert_eq!(cmd2.quantity, dec!(31));
    }

    /// Acceptance Test 5: Duplicate fill report idempotency.
    #[test]
    fn acceptance_duplicate_fill_report_is_idempotent() {
        let mut ctrl = ExitExecutionController::new(
            ExitControllerConfig::default(),
            ExitAuditLogger::tracing_only(),
        );
        let snap = make_snapshot(true, dec!(1), dec!(1), true);
        let book = make_book(vec![(dec!(0.25), dec!(40))], 10_000);

        let cmd = match ctrl
            .trigger_exit(make_trigger(dec!(71)), &book, &snap, 10_000)
            .unwrap()
        {
            ExitControllerAction::SubmitOrder(c) => c,
            other => panic!("expected SubmitOrder, got {other:?}"),
        };

        let fill = ExitFillReport {
            position_id: "pos-71".into(),
            client_order_id: cmd.client_order_id.clone(),
            venue_order_id: Some("vo-dup".into()),
            trade_id: "tr-dup-1".into(),
            fill_quantity: dec!(20),
            fill_price: dec!(0.25),
            ts_ms: 10_100,
            order_terminal: false,
        };
        ctrl.on_fill_report(fill.clone(), &book, &snap).unwrap();
        ctrl.on_fill_report(fill, &book, &snap).unwrap();

        let plan = ctrl.plan("pos-71").unwrap();
        assert_eq!(plan.filled_quantity, dec!(20));
        assert_eq!(plan.remaining_quantity, dec!(51));
        assert_eq!(ctrl.quality_stats().duplicate_fills_ignored, 1);
    }

    /// Acceptance Test 6: Orderbook suddenly vanishes -> alerts liquidity shortage
    /// and waits safely without rejecting/dropping the exit, then resumes when bids return.
    #[test]
    fn acceptance_orderbook_vanishes_alerts_shortage_and_resumes_on_recovery() {
        let mut ctrl = ExitExecutionController::new(
            ExitControllerConfig::default(),
            ExitAuditLogger::tracing_only(),
        );
        let snap = make_snapshot(true, dec!(1), dec!(1), true);
        let empty_book = make_book(vec![], 10_000);

        let act1 = ctrl
            .trigger_exit(make_trigger(dec!(71)), &empty_book, &snap, 10_000)
            .unwrap();
        assert!(matches!(act1, ExitControllerAction::Wait { .. }));
        assert_eq!(ctrl.quality_stats().liquidity_shortage_alerts, 1);
        assert!(
            ctrl.audit_logger()
                .records_for_intent("exit-71-001")
                .iter()
                .any(|r| r.event_kind == ExitAuditEventKind::LiquidityShortageAlert)
        );

        // Bids return with 30 shares -> automatically submits 30-share partial exit.
        let recovered_book = make_book(vec![(dec!(0.25), dec!(30))], 10_500);
        let act2 = ctrl
            .on_book_update("pos-71", &recovered_book, &snap, 10_500)
            .unwrap();
        let cmd = match act2 {
            ExitControllerAction::SubmitOrder(c) => c,
            other => panic!("expected SubmitOrder after book recovery, got {other:?}"),
        };
        assert_eq!(cmd.quantity, dec!(30));
    }

    /// Acceptance Test 7: Venue does NOT support requested partial-fill semantics,
    /// OR account permissions forbid reduce-only, OR remaining qty < min_order_size.
    #[test]
    fn acceptance_venue_unsupported_partial_fill_and_rules_permissions_fail_closed() {
        let mut ctrl = ExitExecutionController::new(
            ExitControllerConfig::default(),
            ExitAuditLogger::tracing_only(),
        );
        let book = make_book(vec![(dec!(0.25), dec!(50))], 10_000);

        // 1) Venue does not support partial_fill -> fail closed.
        let no_partial = make_snapshot(false, dec!(1), dec!(1), true);
        let err1 = ctrl
            .trigger_exit(make_trigger(dec!(71)), &book, &no_partial, 10_000)
            .unwrap_err();
        assert!(matches!(
            err1,
            ExitControllerError::CapabilityUnsupported(_)
        ));

        // 2) Account permissions deny reduce-only -> fail closed.
        let no_perm = make_snapshot(true, dec!(1), dec!(1), false);
        let err2 = ctrl
            .trigger_exit(make_trigger(dec!(71)), &book, &no_perm, 10_000)
            .unwrap_err();
        assert!(matches!(err2, ExitControllerError::PermissionsDenied(_)));

        // 3) Remaining qty below venue min_order_size -> never bypasses venue min size.
        let min_five = make_snapshot(true, dec!(5), dec!(1), true);
        let act3 = ctrl
            .trigger_exit(make_trigger(dec!(3)), &book, &min_five, 10_000)
            .unwrap();
        assert_eq!(
            act3,
            ExitControllerAction::Terminal {
                exit_intent_id: "exit-71-001".into(),
                status: ExitTerminalStatus::Failed,
                filled_quantity: dec!(0),
                remaining_quantity: dec!(3),
            }
        );
    }
}
