//! Unified order state machine and transition validator.
//!
//! Coexists with the legacy `OrderStatus` during phased migration (Phase 1
//! introduces zero changes to existing runtime behavior).
//!
//! Core guarantees (P0-A):
//! - Out-of-order reports (Fill before Ack, CancelCommandAck before late Fill) never
//!   corrupt accounting or discard real execution facts.
//! - Duplicate `ExecutionId`s and reconnect replays produce zero side effects.
//! - Overfills and illegal-precision fills from real venues are faithfully
//!   booked and flagged as anomalies that block new risk and trigger reconcile.
//! - Unconfirmed cancels (`CancelPending`) and timeouts (`ReconciliationRequired`)
//!   NEVER release reserved funds prematurely.

use crate::types::{OrderStatus, Side};
use crate::unified_execution::events::{ExecutionReport, ExecutionReportKind, VenueAnomalyKind};
use crate::unified_execution::ids::{ClientOrderId, ExecutionId, ExternalOrderId, RuleVersionId};
use crate::unified_execution::rules::InstrumentTradingRules;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Canonical unified order lifecycle states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnifiedOrderState {
    Created,
    Validated,
    Reserved,
    Submitted,
    Acknowledged,
    PartiallyFilled,
    Filled,
    CancelPending,
    Cancelled,
    Rejected,
    Expired,
    ReconciliationRequired,
}

impl UnifiedOrderState {
    /// Whether no further normal active resting lifecycle is expected.
    /// Note: even in a terminal state, real late fills reported by a venue are
    /// NEVER discarded — they emit a `LateFillAfterTerminal` anomaly + delta.
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Filled | Self::Cancelled | Self::Rejected | Self::Expired
        )
    }

    /// Whether the order still holds reserved funds that must NOT be released.
    pub const fn holds_reservation(self) -> bool {
        matches!(
            self,
            Self::Reserved
                | Self::Submitted
                | Self::Acknowledged
                | Self::PartiallyFilled
                | Self::CancelPending
                | Self::ReconciliationRequired
        )
    }

    /// Map legacy `OrderStatus` + auxiliary flags into `UnifiedOrderState` for
    /// dual-track shadow comparison without modifying the legacy state machine.
    pub fn from_legacy(status: OrderStatus, cancel_requested: bool, place_uncertain: bool) -> Self {
        if place_uncertain && !status.is_terminal() {
            return Self::ReconciliationRequired;
        }
        if cancel_requested && !status.is_terminal() {
            return Self::CancelPending;
        }
        match status {
            OrderStatus::Pending => Self::Submitted,
            OrderStatus::Live => Self::Acknowledged,
            OrderStatus::PartiallyFilled => Self::PartiallyFilled,
            OrderStatus::Filled => Self::Filled,
            OrderStatus::Cancelled => Self::Cancelled,
            OrderStatus::Rejected | OrderStatus::Failed => Self::Rejected,
            OrderStatus::ForceClosed => Self::Expired,
        }
    }
}

/// Accounting delta emitted by a state transition for the unified Ledger &
/// Position engine to consume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountingDelta {
    pub execution_id: ExecutionId,
    pub fill_qty: Decimal,
    pub fill_price: Decimal,
    pub fee_usd: Decimal,
    pub is_maker: bool,
    pub is_overfill: bool,
    pub is_late_fill: bool,
}

/// Side effects produced by one validated transition.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionEffects {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounting_delta: Option<AccountingDelta>,
    /// Remaining unexecuted quantity whose reserved funds may now be safely
    /// released (ONLY set upon confirmed `Cancelled`, `Rejected`, `Expired`,
    /// or `Filled`). Never set on `CancelPending` or `ReconciliationRequired`.
    pub release_remaining_reserve_qty: Decimal,
    pub anomalies: Vec<VenueAnomalyKind>,
    pub block_new_risk: bool,
    pub trigger_reconciliation: bool,
    pub duplicate_ignored: bool,
}

/// Transition validation error for illegal local lifecycle mutations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionError {
    pub from: UnifiedOrderState,
    pub to: UnifiedOrderState,
    pub reason: String,
}

/// Deterministic order state record driven strictly by local lifecycle steps
/// (`Created -> Validated -> Reserved -> Submitted`) and venue `ExecutionReport`s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedOrderMachine {
    pub client_order_id: ClientOrderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue_order_id: Option<ExternalOrderId>,
    pub account_id: String,
    pub instrument_id: String,
    pub side: Side,
    pub limit_price: Decimal,
    pub order_qty: Decimal,
    pub filled_qty: Decimal,
    pub rule_version: RuleVersionId,
    pub state: UnifiedOrderState,
    pub applied_execution_ids: BTreeSet<ExecutionId>,
    pub anomalies: Vec<VenueAnomalyKind>,
    pub last_seq: u64,
    pub updated_at_ms: i64,
}

/// Parameters required to instantiate a new [`UnifiedOrderMachine`] in `Created`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewUnifiedOrder {
    pub client_order_id: ClientOrderId,
    pub account_id: String,
    pub instrument_id: String,
    pub side: Side,
    pub limit_price: Decimal,
    pub order_qty: Decimal,
    pub rule_version: RuleVersionId,
    pub now_ms: i64,
}

impl UnifiedOrderMachine {
    /// Instantiate a new order in `Created`.
    pub fn new(params: NewUnifiedOrder) -> Self {
        Self {
            client_order_id: params.client_order_id,
            venue_order_id: None,
            account_id: params.account_id,
            instrument_id: params.instrument_id,
            side: params.side,
            limit_price: params.limit_price,
            order_qty: params.order_qty,
            filled_qty: Decimal::ZERO,
            rule_version: params.rule_version,
            state: UnifiedOrderState::Created,
            applied_execution_ids: BTreeSet::new(),
            anomalies: Vec::new(),
            last_seq: 0,
            updated_at_ms: params.now_ms,
        }
    }

    pub fn remaining_qty(&self) -> Decimal {
        (self.order_qty - self.filled_qty).max(Decimal::ZERO)
    }

    /// Advance local pre-submission phases strictly in order:
    /// `Created -> Validated -> Reserved -> Submitted`.
    pub fn mark_validated(&mut self, now_ms: i64) -> Result<(), TransitionError> {
        self.expect_state(UnifiedOrderState::Created, UnifiedOrderState::Validated)?;
        self.state = UnifiedOrderState::Validated;
        self.updated_at_ms = now_ms;
        Ok(())
    }

    pub fn mark_reserved(&mut self, now_ms: i64) -> Result<(), TransitionError> {
        self.expect_state(UnifiedOrderState::Validated, UnifiedOrderState::Reserved)?;
        self.state = UnifiedOrderState::Reserved;
        self.updated_at_ms = now_ms;
        Ok(())
    }

    pub fn mark_submitted(&mut self, now_ms: i64) -> Result<(), TransitionError> {
        self.expect_state(UnifiedOrderState::Reserved, UnifiedOrderState::Submitted)?;
        self.state = UnifiedOrderState::Submitted;
        self.updated_at_ms = now_ms;
        Ok(())
    }

    /// Request cancellation of an active order. Transitions to `CancelPending`
    /// and **does NOT release reserved funds**.
    pub fn request_cancel(&mut self, now_ms: i64) -> Result<TransitionEffects, TransitionError> {
        match self.state {
            UnifiedOrderState::Submitted
            | UnifiedOrderState::Acknowledged
            | UnifiedOrderState::PartiallyFilled
            | UnifiedOrderState::ReconciliationRequired => {
                self.state = UnifiedOrderState::CancelPending;
                self.updated_at_ms = now_ms;
                Ok(TransitionEffects::default())
            }
            UnifiedOrderState::CancelPending => Ok(TransitionEffects::default()),
            other => Err(TransitionError {
                from: other,
                to: UnifiedOrderState::CancelPending,
                reason: "cannot request cancel from current state".to_string(),
            }),
        }
    }

    /// Apply an authoritative `ExecutionReport` from either `SimulatedExchange`
    /// or a real venue adapter.
    ///
    /// Optionally checks `fill_qty` against `rules` to surface
    /// `IllegalPrecisionFill` anomalies without ever dropping the real fill fact.
    pub fn apply_report(
        &mut self,
        report: &ExecutionReport,
        rules: Option<&InstrumentTradingRules>,
    ) -> Result<TransitionEffects, TransitionError> {
        if report.client_order_id != self.client_order_id {
            return Err(TransitionError {
                from: self.state,
                to: self.state,
                reason: format!(
                    "report client_order_id {} does not match order {}",
                    report.client_order_id, self.client_order_id
                ),
            });
        }
        let mut effects = TransitionEffects::default();
        if report.seq > self.last_seq {
            self.last_seq = report.seq;
        }
        self.updated_at_ms = self.updated_at_ms.max(report.ts_ms);

        match &report.kind {
            ExecutionReportKind::Acknowledged { venue_order_id } => {
                if self.venue_order_id.is_none() {
                    self.venue_order_id = Some(venue_order_id.clone());
                }
                match self.state {
                    UnifiedOrderState::Submitted | UnifiedOrderState::ReconciliationRequired => {
                        self.state = UnifiedOrderState::Acknowledged;
                    }
                    // Out-of-order late Ack after Fill / PartialFill / CancelPending / Terminal:
                    // bind venue_order_id if missing, never revert state.
                    UnifiedOrderState::Acknowledged
                    | UnifiedOrderState::PartiallyFilled
                    | UnifiedOrderState::Filled
                    | UnifiedOrderState::CancelPending
                    | UnifiedOrderState::Cancelled
                    | UnifiedOrderState::Expired => {
                        effects.anomalies.push(VenueAnomalyKind::OutOfOrderReport);
                    }
                    other => {
                        return Err(TransitionError {
                            from: other,
                            to: UnifiedOrderState::Acknowledged,
                            reason: "Ack arrived before order was submitted".to_string(),
                        });
                    }
                }
            }
            ExecutionReportKind::PartialFill {
                execution_id,
                venue_order_id,
                fill_qty,
                fill_price,
                fee_usd,
                is_maker,
            }
            | ExecutionReportKind::Fill {
                execution_id,
                venue_order_id,
                fill_qty,
                fill_price,
                fee_usd,
                is_maker,
            } => {
                if self.applied_execution_ids.contains(execution_id) {
                    effects.duplicate_ignored = true;
                    return Ok(effects);
                }
                if let Some(vid) = venue_order_id
                    && self.venue_order_id.is_none()
                {
                    self.venue_order_id = Some(vid.clone());
                }
                if self.state == UnifiedOrderState::Created
                    || self.state == UnifiedOrderState::Validated
                    || self.state == UnifiedOrderState::Reserved
                {
                    return Err(TransitionError {
                        from: self.state,
                        to: UnifiedOrderState::PartiallyFilled,
                        reason: "fill report arrived for an unsubmitted order".to_string(),
                    });
                }

                let was_terminal = self.state.is_terminal();
                let prev_remaining = self.remaining_qty();
                let is_overfill = *fill_qty > prev_remaining;

                self.applied_execution_ids.insert(execution_id.clone());
                self.filled_qty += *fill_qty;

                if let Some(r) = rules
                    && !r.fill_qty_matches_report_rules(*fill_qty)
                {
                    self.push_anomaly(&mut effects, VenueAnomalyKind::IllegalPrecisionFill);
                    effects.block_new_risk = true;
                    effects.trigger_reconciliation = true;
                }
                if is_overfill {
                    self.push_anomaly(&mut effects, VenueAnomalyKind::Overfill);
                    effects.block_new_risk = true;
                    effects.trigger_reconciliation = true;
                }
                if was_terminal {
                    // Never discard a real venue fill even if CancelCommandAck arrived first.
                    self.push_anomaly(&mut effects, VenueAnomalyKind::LateFillAfterTerminal);
                    effects.block_new_risk = true;
                    effects.trigger_reconciliation = true;
                } else if self.filled_qty >= self.order_qty {
                    self.state = UnifiedOrderState::Filled;
                } else if self.state != UnifiedOrderState::CancelPending {
                    // CancelPending remains CancelPending until CancelCommandAck or full Fill.
                    self.state = UnifiedOrderState::PartiallyFilled;
                }

                effects.accounting_delta = Some(AccountingDelta {
                    execution_id: execution_id.clone(),
                    fill_qty: *fill_qty,
                    fill_price: *fill_price,
                    fee_usd: *fee_usd,
                    is_maker: *is_maker,
                    is_overfill,
                    is_late_fill: was_terminal,
                });
            }
            ExecutionReportKind::CancelCommandAcknowledged { venue_order_id, .. } => {
                if let Some(vid) = venue_order_id
                    && self.venue_order_id.is_none()
                {
                    self.venue_order_id = Some(vid.clone());
                }
                if self.state.is_terminal() {
                    if self.state != UnifiedOrderState::Cancelled {
                        effects.anomalies.push(VenueAnomalyKind::OutOfOrderReport);
                    }
                    return Ok(effects);
                }
                let release_qty = self.remaining_qty();
                self.state = UnifiedOrderState::Cancelled;
                effects.release_remaining_reserve_qty = release_qty;
            }
            ExecutionReportKind::CancelRejected { venue_order_id, .. } => {
                if let Some(vid) = venue_order_id
                    && self.venue_order_id.is_none()
                {
                    self.venue_order_id = Some(vid.clone());
                }
                // Cancel rejection does not release funds; if still CancelPending,
                // mark ReconciliationRequired to verify resting vs filled status.
                if self.state == UnifiedOrderState::CancelPending {
                    self.state = UnifiedOrderState::ReconciliationRequired;
                    effects.trigger_reconciliation = true;
                }
            }
            ExecutionReportKind::Rejected { .. } => {
                if self.state.is_terminal() {
                    effects.anomalies.push(VenueAnomalyKind::OutOfOrderReport);
                    return Ok(effects);
                }
                let release_qty = self.remaining_qty();
                self.state = UnifiedOrderState::Rejected;
                effects.release_remaining_reserve_qty = release_qty;
            }
            ExecutionReportKind::Expired { venue_order_id, .. } => {
                if let Some(vid) = venue_order_id
                    && self.venue_order_id.is_none()
                {
                    self.venue_order_id = Some(vid.clone());
                }
                if self.state.is_terminal() {
                    effects.anomalies.push(VenueAnomalyKind::OutOfOrderReport);
                    return Ok(effects);
                }
                let release_qty = self.remaining_qty();
                self.state = UnifiedOrderState::Expired;
                effects.release_remaining_reserve_qty = release_qty;
            }
            ExecutionReportKind::PlaceTimeoutUnknown { .. } => {
                // Network timeout NEVER equals rejection and NEVER releases funds.
                if !self.state.is_terminal() {
                    self.state = UnifiedOrderState::ReconciliationRequired;
                    effects.trigger_reconciliation = true;
                }
            }
            ExecutionReportKind::VenueAnomaly { kind, .. } => {
                self.push_anomaly(&mut effects, kind.clone());
                effects.block_new_risk = true;
                effects.trigger_reconciliation = true;
            }
        }

        Ok(effects)
    }

    fn expect_state(
        &self,
        expected: UnifiedOrderState,
        target: UnifiedOrderState,
    ) -> Result<(), TransitionError> {
        if self.state == expected {
            Ok(())
        } else {
            Err(TransitionError {
                from: self.state,
                to: target,
                reason: format!(
                    "expected state {:?} before transitioning to {:?}",
                    expected, target
                ),
            })
        }
    }

    fn push_anomaly(&mut self, effects: &mut TransitionEffects, kind: VenueAnomalyKind) {
        self.anomalies.push(kind.clone());
        effects.anomalies.push(kind);
    }
}
