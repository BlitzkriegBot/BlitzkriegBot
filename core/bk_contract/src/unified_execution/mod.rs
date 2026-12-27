//! Unified Execution Architecture contracts (Phase 1).
//!
//! Additive contract definitions for:
//! - Idempotency identifiers (`ClientOrderId`, `ExternalOrderId`, `ExecutionId`, `RuleVersionId`)
//! - Versioned `InstrumentTradingRules`, `VenueCapabilities`, and `DustQuarantineRecord`
//! - `ExecutionCommand`, `ExecutionReport`, crash-window WAL ordering (P0-B), and
//!   venue-vs-ledger authority divergence evaluation (P0-C)
//! - `UnifiedOrderState` & `UnifiedOrderMachine` proving out-of-order,
//!   duplicate, late-fill, overfill, and cancel-race safety (P0-A)
//! - `ExecutionVenue` market-agnostic venue trait
//!
//! Coexists cleanly alongside legacy `OrderStatus` and `ExecutionApi` with zero
//! changes to live execution behavior or persistence schemas.

pub mod events;
pub mod ids;
pub mod rules;
pub mod state_machine;
pub mod venue;

#[cfg(test)]
mod tests;

pub use events::{
    BalanceReconciliationOutcome, CancelCommandAck, CancelOrderCommand, CoreLedgerSnapshot,
    CrashRecoveryDirective, ExecutionCommand, ExecutionReport, ExecutionReportKind,
    PersistencePhase, PlaceCommandAck, PlaceOrderCommand, ReplaceCommandAck, ReplaceOrderCommand,
    ReservationWalRecord, VenueAnomalyKind, VenueBalanceSnapshot, evaluate_balance_divergence,
};
pub use ids::{
    ClientOrderId, CommandId, ExecutionId, ExternalOrderId, OrderLookupKey, RuleVersionId,
};
pub use rules::{
    CapabilitySupport, DustQuarantineRecord, DustQuarantineStatus, FeeScheduleRule,
    FillReportRules, InstrumentTradingRules, OrderSemantic, OrderSubmissionRules,
    RuleValidationError, UnifiedOrderType, ValidatedOrderSpec, VenueCapabilities, floor_to_step,
    validate_and_normalize_order,
};
pub use state_machine::{
    AccountingDelta, NewUnifiedOrder, TransitionEffects, TransitionError, UnifiedOrderMachine,
    UnifiedOrderState,
};
pub use venue::{
    ExecutionVenue, VenueOrderSnapshot, VenuePositionSnapshot, VenueReconcileSnapshot,
};
