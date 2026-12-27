//! Unified execution commands, execution reports, crash-window WAL ordering
//! contracts (P0-B), and venue-vs-ledger authority split types (P0-C).

use crate::types::Side;
use crate::unified_execution::ids::{
    ClientOrderId, CommandId, ExecutionId, ExternalOrderId, RuleVersionId,
};
use crate::unified_execution::rules::{OrderSemantic, UnifiedOrderType};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Command sent from the unified Core to an `ExecutionVenue` to place an order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaceOrderCommand {
    pub command_id: CommandId,
    pub client_order_id: ClientOrderId,
    pub account_id: String,
    pub instrument_id: String,
    pub side: Side,
    pub order_type: UnifiedOrderType,
    pub price: Decimal,
    pub quantity: Decimal,
    pub semantic: OrderSemantic,
    pub rule_version: RuleVersionId,
    pub created_at_ms: i64,
}

/// Command sent from the unified Core to an `ExecutionVenue` to cancel an order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelOrderCommand {
    pub command_id: CommandId,
    pub client_order_id: ClientOrderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue_order_id: Option<ExternalOrderId>,
    pub account_id: String,
    pub reason: String,
    pub requested_at_ms: i64,
}

/// Command sent to atomically replace a resting order when supported by the venue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceOrderCommand {
    pub command_id: CommandId,
    pub client_order_id: ClientOrderId,
    pub venue_order_id: ExternalOrderId,
    pub account_id: String,
    pub new_price: Decimal,
    pub new_quantity: Decimal,
    pub rule_version: RuleVersionId,
    pub requested_at_ms: i64,
}

/// Unified command envelope dispatched across the `ExecutionVenue` boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExecutionCommand {
    Place(PlaceOrderCommand),
    Cancel(CancelOrderCommand),
    Replace(ReplaceOrderCommand),
}

/// Synchronous transport acknowledgement for `place_order`.
/// Transport acceptance does NOT by itself prove the order is resting; final
/// state progression is driven by `ExecutionReport` events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaceCommandAck {
    pub client_order_id: ClientOrderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue_order_id: Option<ExternalOrderId>,
    pub accepted_at_ms: i64,
}

/// Synchronous transport acknowledgement for `cancel_order`.
/// Sending a cancel request NEVER equals cancellation confirmation; the order
/// stays `CancelPending` until `ExecutionReportKind::CancelCommandAcknowledged` arrives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelCommandAck {
    pub client_order_id: ClientOrderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue_order_id: Option<ExternalOrderId>,
    pub accepted_at_ms: i64,
}

/// Synchronous transport acknowledgement for `replace_order`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceCommandAck {
    pub client_order_id: ClientOrderId,
    pub venue_order_id: ExternalOrderId,
    pub accepted_at_ms: i64,
}

/// Execution anomalies surfaced by the state machine or venue adapter.
/// Real venue facts are ALWAYS recorded first; anomalies trigger risk blocks
/// and reconciliation without discarding truth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VenueAnomalyKind {
    Overfill,
    LateFillAfterTerminal,
    IllegalPrecisionFill,
    UnknownVenueOrder,
    BalanceDivergence,
    OutOfOrderReport,
    CapabilityViolation,
}

/// Standardized event payload produced by BOTH `SimulatedExchange` and real
/// venue adapters. Core consumes only this contract to drive order state,
/// ledger updates, and position accounting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExecutionReportKind {
    Acknowledged {
        venue_order_id: ExternalOrderId,
    },
    Rejected {
        reason_code: String,
        message: String,
    },
    PartialFill {
        execution_id: ExecutionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        venue_order_id: Option<ExternalOrderId>,
        fill_qty: Decimal,
        fill_price: Decimal,
        fee_usd: Decimal,
        is_maker: bool,
    },
    Fill {
        execution_id: ExecutionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        venue_order_id: Option<ExternalOrderId>,
        fill_qty: Decimal,
        fill_price: Decimal,
        fee_usd: Decimal,
        is_maker: bool,
    },
    CancelCommandAcknowledged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        venue_order_id: Option<ExternalOrderId>,
        reason: String,
    },
    CancelRejected {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        venue_order_id: Option<ExternalOrderId>,
        reason: String,
    },
    Expired {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        venue_order_id: Option<ExternalOrderId>,
        reason: String,
    },
    /// Transport timeout where venue acceptance is unknown. Transitions order to
    /// `ReconciliationRequired` without releasing reservation.
    PlaceTimeoutUnknown {
        reason: String,
    },
    /// Explicit venue-side anomaly report.
    VenueAnomaly {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution_id: Option<ExecutionId>,
        kind: VenueAnomalyKind,
        detail: String,
    },
}

/// Authoritative execution report envelope emitted by an `ExecutionVenue`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionReport {
    /// Venue-scoped monotonically increasing sequence number for recovery.
    pub seq: u64,
    pub venue_id: String,
    pub account_id: String,
    pub client_order_id: ClientOrderId,
    pub ts_ms: i64,
    pub kind: ExecutionReportKind,
}

// ── P0-B: Reservation-to-Submission Crash Window Persistence Contract ────────

/// Mandatory durable write ordering across the reservation → submit boundary.
///
/// Crash-recovery semantics:
/// - Crash before `ReservationCommitted`: nothing persisted; no funds locked.
/// - Crash after `ReservationCommitted` and before `SubmissionDispatched`:
///   order was NEVER sent to the venue; restart deterministically releases the
///   reservation or retries under the same `ClientOrderId`.
/// - Crash at or after `SubmissionDispatched`: venue MAY have accepted the order;
///   restart MUST boot the order into `ReconciliationRequired`, hold its
///   reservation, and query the venue before releasing funds or opening new risk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistencePhase {
    ReservationCommitted,
    SubmissionDispatched,
    TerminalSettled,
}

/// Durable WAL record shape for crash-safe reservation recovery (P0-B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReservationWalRecord {
    pub client_order_id: ClientOrderId,
    pub account_id: String,
    pub rule_version: RuleVersionId,
    pub reserved_notional_usd: Decimal,
    pub phase: PersistencePhase,
    pub ts_ms: i64,
}

/// Deterministic recovery action derived from the last durable WAL phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrashRecoveryDirective {
    /// Order was reserved locally but never dispatched to venue: safe to release
    /// reservation after startup audit.
    SafeReleaseUnpostedReservation,
    /// Order may have reached the venue: keep reservation locked, transition to
    /// `ReconciliationRequired`, block duplicate submit, and reconcile with venue.
    HoldReserveAndReconcileVenue,
    /// Order already reached durable terminal settlement: no action required.
    NoOpTerminal,
}

impl ReservationWalRecord {
    pub const fn recovery_directive(&self) -> CrashRecoveryDirective {
        match self.phase {
            PersistencePhase::ReservationCommitted => {
                CrashRecoveryDirective::SafeReleaseUnpostedReservation
            }
            PersistencePhase::SubmissionDispatched => {
                CrashRecoveryDirective::HoldReserveAndReconcileVenue
            }
            PersistencePhase::TerminalSettled => CrashRecoveryDirective::NoOpTerminal,
        }
    }
}

// ── P0-C: Venue Cash View vs Core Ledger Authority Split ─────────────────────

/// Authoritative local Core ledger snapshot (accounting truth owned by Core).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreLedgerSnapshot {
    pub account_id: String,
    pub available_usd: Decimal,
    pub reserved_usd: Decimal,
    pub total_cash_usd: Decimal,
    pub ts_ms: i64,
}

/// External or simulated venue balance snapshot (venue-side observation only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VenueBalanceSnapshot {
    pub venue_id: String,
    pub account_id: String,
    pub venue_available_usd: Decimal,
    pub venue_locked_usd: Decimal,
    pub venue_total_usd: Decimal,
    pub observed_at_ms: i64,
}

/// Result of comparing Core's authoritative ledger against a venue balance view.
/// Core NEVER silently overwrites its local balance to mask divergence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BalanceReconciliationOutcome {
    /// Within configured tolerance; new risk-increasing orders remain allowed.
    Aligned { delta_usd: Decimal },
    /// Divergence exceeds tolerance: block new risk-increasing orders while
    /// preserving cancel, reconcile, and risk-reducing capabilities.
    DivergenceDetected {
        core_total_usd: Decimal,
        venue_total_usd: Decimal,
        delta_usd: Decimal,
        block_new_risk: bool,
        allow_cancel_and_reduce: bool,
    },
}

/// Compare Core ledger truth against a venue balance observation without mutating
/// either side. Any drift above `tolerance_usd` halts new risk while keeping
/// cancel/reduce/reconcile paths open.
pub fn evaluate_balance_divergence(
    core: &CoreLedgerSnapshot,
    venue: &VenueBalanceSnapshot,
    tolerance_usd: Decimal,
) -> BalanceReconciliationOutcome {
    let delta_usd = venue.venue_total_usd - core.total_cash_usd;
    if delta_usd.abs() <= tolerance_usd.max(Decimal::ZERO) {
        BalanceReconciliationOutcome::Aligned { delta_usd }
    } else {
        BalanceReconciliationOutcome::DivergenceDetected {
            core_total_usd: core.total_cash_usd,
            venue_total_usd: venue.venue_total_usd,
            delta_usd,
            block_new_risk: true,
            allow_cancel_and_reduce: true,
        }
    }
}
