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

pub mod amend;
pub mod capabilities;
pub mod events;
pub mod ids;
pub mod negotiation;
pub mod permissions;
pub mod rules;
pub mod state_machine;
pub mod venue;

#[cfg(test)]
mod tests;

pub use amend::{
    AmendOrderRequest, AmendOutcome, AmendPlan, AmendStrategy,
    compute_cancel_replace_remaining_qty, plan_order_amend,
};
pub use capabilities::{
    BatchConstraint, CAPABILITY_CONTRACT_SCHEMA_VERSION, CapabilityChangeEvent, CapabilitySource,
    CapabilityState, CapabilityValidationError, ExecutionCapabilities, FillCapabilityCheck,
    GtdConstraint, ImmutableCapabilitySnapshot, LeverageConstraint, MarginCapabilities,
    MarketDataCapabilities, OrderBookDepthConstraint, OrderCapabilities, PositionCapabilities,
    ReplaceConstraint, SettlementCapabilities, SettlementChannelConstraint, ShortConstraint,
    TradingSessionKind, VenueCapabilities,
};
pub use events::{
    BalanceReconciliationOutcome, CancelCommandAck, CancelOrderCommand, CoreLedgerSnapshot,
    CrashRecoveryDirective, ExecutionCommand, ExecutionReport, ExecutionReportKind,
    PersistencePhase, PlaceCommandAck, PlaceOrderCommand, ReplaceCommandAck, ReplaceOrderCommand,
    ReservationWalRecord, VenueAnomalyKind, VenueBalanceSnapshot, evaluate_balance_divergence,
};
pub use ids::{
    CapabilityVersionId, ClientOrderId, CommandId, ExecutionId, ExternalOrderId, OrderLookupKey,
    PermissionVersionId, RuleVersionId,
};
pub use negotiation::{
    CapabilityNegotiator, EffectiveCapabilitySnapshot, UnifiedPreFlightError, ValidationStatus,
};
pub use permissions::{AccountPermissions, PermissionValidationError};
pub use rules::{
    BINARY_CONTRACT_SHARE_STEP, CapabilitySupport, DustQuarantineRecord, DustQuarantineStatus,
    FeeScheduleRule, FillReportRules, InstrumentTradingRules, OrderSemantic, OrderSubmissionRules,
    RuleValidationError, UnifiedOrderType, ValidatedOrderSpec, floor_binary_shares, floor_to_step,
    is_tradable_binary_shares, validate_and_normalize_order,
};
pub use state_machine::{
    AccountingDelta, NewUnifiedOrder, TransitionEffects, TransitionError, UnifiedOrderMachine,
    UnifiedOrderState,
};
pub use venue::{
    ExecutionVenue, VenueOrderSnapshot, VenuePositionSnapshot, VenueReconcileSnapshot,
};
