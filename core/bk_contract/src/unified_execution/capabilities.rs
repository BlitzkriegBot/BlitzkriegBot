//! Capability-Driven Trading Architecture contract (Phase C1).
//!
//! Replaces bare boolean capability flags with a five-state capability model
//! (`Supported`, `Unsupported`, `ConditionallySupported`, `TemporarilyUnavailable`,
//! `Unknown`) plus structured constraints across six capability families:
//! 1. `OrderCapabilities`
//! 2. `PositionCapabilities`
//! 3. `MarginCapabilities`
//! 4. `SettlementCapabilities`
//! 5. `MarketDataCapabilities`
//! 6. `ExecutionCapabilities`
//!
//! Safety invariants:
//! - Default state for any undeclared capability is `CapabilityState::Unknown`
//!   (fail-closed for new risk).
//! - `Unknown`, `TemporarilyUnavailable`, `Unsupported`, or expired snapshots
//!   MUST block new risk-increasing orders (`OrderSemantic::Open`), but MUST
//!   NEVER block `Cancel`, `ReduceOnly` / `FullClose`, `Reconcile`, `Recover`,
//!   or authoritative booking of real venue fills.
//! - Hot-path validation reads an immutable `ImmutableCapabilitySnapshot`
//!   (`Arc<VenueCapabilities>`) with zero remote I/O.
//! - Legacy V1 flat-boolean JSON and `from_legacy(...)` construction remain
//!   supported for zero-downtime migration.

use crate::unified_execution::ids::CapabilityVersionId;
use crate::unified_execution::rules::{CapabilitySupport, OrderSemantic, UnifiedOrderType};
use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer, Serialize};
use std::sync::Arc;

/// Current schema version of the `VenueCapabilities` contract.
pub const CAPABILITY_CONTRACT_SCHEMA_VERSION: u32 = 1;

/// Five-state capability declaration with optional structured constraints.
///
/// Any undeclared capability defaults to `Unknown` (fail-closed for new risk).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CapabilityState<C = ()> {
    Supported,
    Unsupported {
        reason: String,
    },
    ConditionallySupported {
        constraints: C,
    },
    TemporarilyUnavailable {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<i64>,
    },
    Unknown {
        reason: String,
    },
}

impl<C> Default for CapabilityState<C> {
    fn default() -> Self {
        Self::Unknown {
            reason: "undeclared".to_string(),
        }
    }
}

impl<C> CapabilityState<C> {
    #[inline]
    pub fn unsupported(reason: impl Into<String>) -> Self {
        Self::Unsupported {
            reason: reason.into(),
        }
    }

    #[inline]
    pub fn conditional(constraints: C) -> Self {
        Self::ConditionallySupported { constraints }
    }

    #[inline]
    pub fn temporarily_unavailable(reason: impl Into<String>, retry_after_ms: Option<i64>) -> Self {
        Self::TemporarilyUnavailable {
            reason: reason.into(),
            retry_after_ms,
        }
    }

    #[inline]
    pub fn unknown(reason: impl Into<String>) -> Self {
        Self::Unknown {
            reason: reason.into(),
        }
    }

    /// Returns `true` only when the capability is explicitly declared
    /// `Supported` or `ConditionallySupported`. `Unsupported`,
    /// `TemporarilyUnavailable`, and `Unknown` all fail closed (`false`).
    #[inline]
    pub const fn allows_new_risk(&self) -> bool {
        matches!(self, Self::Supported | Self::ConditionallySupported { .. })
    }

    /// Returns the attached constraint payload when `ConditionallySupported`.
    #[inline]
    pub const fn constraints(&self) -> Option<&C> {
        match self {
            Self::ConditionallySupported { constraints } => Some(constraints),
            _ => None,
        }
    }

    /// Convert a legacy boolean flag into an explicit `Supported` / `Unsupported` state.
    pub fn from_legacy_bool(supported: bool, capability_name: &str) -> Self {
        if supported {
            Self::Supported
        } else {
            Self::Unsupported {
                reason: format!("{capability_name} unsupported by legacy declaration"),
            }
        }
    }
}

/// Trading session classes referenced by conditional order/replace constraints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TradingSessionKind {
    Continuous,
    PreMarket,
    PostMarket,
    OpeningAuction,
    ClosingAuction,
}

/// Structured constraints for `ReplaceOrder` / `NativeAmend`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceConstraint {
    #[serde(default)]
    pub unfilled_only: bool,
    #[serde(default)]
    pub allowed_order_types: Vec<UnifiedOrderType>,
    #[serde(default)]
    pub price_only: bool,
    #[serde(default)]
    pub qty_decrease_only: bool,
    #[serde(default)]
    pub allowed_sessions: Vec<TradingSessionKind>,
}

/// Structured constraints for `GTD` (Good-Till-Date) orders.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GtdConstraint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_ttl_sec: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ttl_sec: Option<u64>,
}

/// Structured constraints for `BatchOrder`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchConstraint {
    pub max_batch_size: u16,
}

/// Structured constraints for `ShortPosition`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortConstraint {
    #[serde(default)]
    pub requires_locate: bool,
}

/// Structured constraints for venue-level `Leverage`.
/// Note: Venue max leverage is a technical ceiling, never account authorization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeverageConstraint {
    pub max_venue_leverage: Decimal,
}

/// Technical execution channel for settlement / merge / redeem operations.
/// Explicitly excludes account authorization (owned by `AccountPermissions`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettlementChannelConstraint {
    #[serde(default)]
    pub native_venue: bool,
    #[serde(default)]
    pub local_simulated: bool,
    #[serde(default)]
    pub on_chain_operation: bool,
}

/// Structured constraints for L2 order book depth.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderBookDepthConstraint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u16>,
}

/// Family 1: Order submission, modification, and cancellation capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderCapabilities {
    #[serde(default)]
    pub market_order: CapabilityState,
    #[serde(default)]
    pub limit_order: CapabilityState,
    #[serde(default)]
    pub post_only: CapabilityState,
    #[serde(default)]
    pub ioc: CapabilityState,
    #[serde(default)]
    pub fok: CapabilityState,
    #[serde(default)]
    pub gtc: CapabilityState,
    #[serde(default)]
    pub gtd: CapabilityState<GtdConstraint>,
    #[serde(default)]
    pub replace_order: CapabilityState<ReplaceConstraint>,
    #[serde(default)]
    pub cancel_order: CapabilityState,
    #[serde(default)]
    pub cancel_all: CapabilityState,
    #[serde(default)]
    pub batch_order: CapabilityState<BatchConstraint>,
    #[serde(default)]
    pub atomic_batch: CapabilityState,
    #[serde(default)]
    pub partial_fill: CapabilityState,
}

/// Family 2: Position accounting and directional capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PositionCapabilities {
    #[serde(default)]
    pub long_position: CapabilityState,
    #[serde(default)]
    pub short_position: CapabilityState<ShortConstraint>,
    #[serde(default)]
    pub reduce_only: CapabilityState,
    #[serde(default)]
    pub position_netting: CapabilityState,
    #[serde(default)]
    pub hedge_mode: CapabilityState,
    #[serde(default)]
    pub position_transfer: CapabilityState,
}

/// Family 3: Balance, margin, and collateral capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarginCapabilities {
    #[serde(default)]
    pub spot_balance: CapabilityState,
    #[serde(default)]
    pub cross_margin: CapabilityState,
    #[serde(default)]
    pub isolated_margin: CapabilityState,
    #[serde(default)]
    pub leverage: CapabilityState<LeverageConstraint>,
    #[serde(default)]
    pub liquidation: CapabilityState,
    #[serde(default)]
    pub collateral_transfer: CapabilityState,
}

/// Family 4: Settlement, expiration, redemption, and merge capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettlementCapabilities {
    #[serde(default)]
    pub cash_settlement: CapabilityState,
    #[serde(default)]
    pub physical_settlement: CapabilityState,
    #[serde(default)]
    pub binary_settlement: CapabilityState,
    #[serde(default)]
    pub expiration: CapabilityState,
    #[serde(default)]
    pub exercise: CapabilityState,
    #[serde(default)]
    pub redeem: CapabilityState<SettlementChannelConstraint>,
    #[serde(default)]
    pub merge: CapabilityState<SettlementChannelConstraint>,
    #[serde(default)]
    pub auto_merge: CapabilityState<SettlementChannelConstraint>,
}

/// Family 5: Market data stream and calendar capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataCapabilities {
    #[serde(default)]
    pub l1_quotes: CapabilityState,
    #[serde(default)]
    pub l2_order_book: CapabilityState<OrderBookDepthConstraint>,
    #[serde(default)]
    pub l3_order_book: CapabilityState,
    #[serde(default)]
    pub trade_stream: CapabilityState,
    #[serde(default)]
    pub historical_replay: CapabilityState,
    #[serde(default)]
    pub market_status: CapabilityState,
    #[serde(default)]
    pub trading_calendar: CapabilityState,
}

/// Family 6: Execution protocol, idempotency, query, and reconciliation capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionCapabilities {
    #[serde(default)]
    pub native_amend: CapabilityState<ReplaceConstraint>,
    #[serde(default)]
    pub cancel_replace: CapabilityState,
    #[serde(default)]
    pub idempotent_client_order_id: CapabilityState,
    #[serde(default)]
    pub execution_replay: CapabilityState,
    #[serde(default)]
    pub order_query: CapabilityState,
    #[serde(default)]
    pub balance_query: CapabilityState,
    #[serde(default)]
    pub position_query: CapabilityState,
    #[serde(default)]
    pub reconciliation: CapabilityState,
}

/// Provenance of a `VenueCapabilities` declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySource {
    #[default]
    StaticPlugin,
    VenueApi,
    DynamicEvent,
    SimulatedProfile,
    LegacyCompat,
}

/// Auditable event emitted whenever a venue's capability snapshot changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityChangeEvent {
    pub venue_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrument_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<CapabilityVersionId>,
    pub new_version: CapabilityVersionId,
    pub changed_at_ms: i64,
    pub source: CapabilitySource,
    pub reason: String,
}

/// Structured rejection produced by capability pre-flight validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum CapabilityValidationError {
    SchemaVersionMismatch {
        expected: u32,
        actual: u32,
    },
    SnapshotNotActive {
        now_ms: i64,
        effective_from_ms: i64,
        expires_at_ms: Option<i64>,
    },
    CapabilityUnsupported {
        capability: String,
        reason: String,
    },
    CapabilityTemporarilyUnavailable {
        capability: String,
        reason: String,
        retry_after_ms: Option<i64>,
    },
    CapabilityUnknown {
        capability: String,
        reason: String,
    },
}

/// Outcome of checking an incoming real venue fill against declared capabilities.
/// Real fills are ALWAYS booked into the authoritative ledger; violations only
/// attach a structured anomaly tag for audit and alerting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FillCapabilityCheck {
    pub must_book: bool,
    pub anomaly: Option<String>,
}

fn default_schema_version() -> u32 {
    CAPABILITY_CONTRACT_SCHEMA_VERSION
}

fn default_capability_version() -> CapabilityVersionId {
    CapabilityVersionId::new("undeclared:v0")
}

/// Complete versioned venue capability declaration across all six families.
///
/// Supports both V2 structured deserialization and V1 legacy flat-boolean JSON
/// deserialization so persisted records remain backward compatible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VenueCapabilities {
    pub venue_id: String,
    pub capability_version: CapabilityVersionId,
    pub schema_version: u32,
    pub effective_from_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    pub source: CapabilitySource,
    pub order: OrderCapabilities,
    pub position: PositionCapabilities,
    pub margin: MarginCapabilities,
    pub settlement: SettlementCapabilities,
    pub market_data: MarketDataCapabilities,
    pub execution: ExecutionCapabilities,
    /// Legacy compatibility bridge for Phase 1–7 callers until Phase C2
    /// migrates `account_authorized` into `AccountPermissions`.
    pub auto_merge: CapabilitySupport,
}

impl Default for VenueCapabilities {
    fn default() -> Self {
        Self {
            venue_id: String::new(),
            capability_version: default_capability_version(),
            schema_version: CAPABILITY_CONTRACT_SCHEMA_VERSION,
            effective_from_ms: 0,
            expires_at_ms: None,
            source: CapabilitySource::StaticPlugin,
            order: OrderCapabilities::default(),
            position: PositionCapabilities::default(),
            margin: MarginCapabilities::default(),
            settlement: SettlementCapabilities::default(),
            market_data: MarketDataCapabilities::default(),
            execution: ExecutionCapabilities::default(),
            auto_merge: CapabilitySupport::default(),
        }
    }
}

/// Legacy V1 wire representation preserved for zero-downtime deserialization.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyVenueCapabilitiesV1 {
    #[serde(default)]
    auto_merge: CapabilitySupport,
    #[serde(default)]
    replace_order: bool,
    #[serde(default)]
    reduce_only: bool,
    #[serde(default)]
    post_only: bool,
    #[serde(default)]
    fill_or_kill: bool,
    #[serde(default)]
    fill_and_kill: bool,
    #[serde(default)]
    batch_cancel: bool,
}

/// V2 wire representation for structured deserialization.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VenueCapabilitiesV2 {
    venue_id: String,
    #[serde(default = "default_capability_version")]
    capability_version: CapabilityVersionId,
    #[serde(default = "default_schema_version")]
    schema_version: u32,
    #[serde(default)]
    effective_from_ms: i64,
    #[serde(default)]
    expires_at_ms: Option<i64>,
    #[serde(default)]
    source: CapabilitySource,
    #[serde(default)]
    order: OrderCapabilities,
    #[serde(default)]
    position: PositionCapabilities,
    #[serde(default)]
    margin: MarginCapabilities,
    #[serde(default)]
    settlement: SettlementCapabilities,
    #[serde(default)]
    market_data: MarketDataCapabilities,
    #[serde(default)]
    execution: ExecutionCapabilities,
    #[serde(default)]
    auto_merge: CapabilitySupport,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum VenueCapabilitiesWire {
    V2(Box<VenueCapabilitiesV2>),
    LegacyV1(LegacyVenueCapabilitiesV1),
}

impl<'de> Deserialize<'de> for VenueCapabilities {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match VenueCapabilitiesWire::deserialize(deserializer)? {
            VenueCapabilitiesWire::V2(v2) => Ok(Self {
                venue_id: v2.venue_id,
                capability_version: v2.capability_version,
                schema_version: v2.schema_version,
                effective_from_ms: v2.effective_from_ms,
                expires_at_ms: v2.expires_at_ms,
                source: v2.source,
                order: v2.order,
                position: v2.position,
                margin: v2.margin,
                settlement: v2.settlement,
                market_data: v2.market_data,
                execution: v2.execution,
                auto_merge: v2.auto_merge,
            }),
            VenueCapabilitiesWire::LegacyV1(v1) => Ok(Self::from_legacy(
                "legacy",
                "legacy:v1",
                v1.auto_merge,
                v1.replace_order,
                v1.reduce_only,
                v1.post_only,
                v1.fill_or_kill,
                v1.fill_and_kill,
                v1.batch_cancel,
            )),
        }
    }
}

impl VenueCapabilities {
    /// Construct a full six-family `VenueCapabilities` from the legacy Phase 1
    /// fields without breaking existing callers or changing default behavior.
    #[allow(clippy::too_many_arguments)]
    pub fn from_legacy(
        venue_id: impl Into<String>,
        capability_version: impl Into<String>,
        auto_merge: CapabilitySupport,
        replace_order: bool,
        reduce_only: bool,
        post_only: bool,
        fill_or_kill: bool,
        fill_and_kill: bool,
        batch_cancel: bool,
    ) -> Self {
        let auto_merge_state = if auto_merge.native_venue
            || auto_merge.local_simulated
            || auto_merge.on_chain_operation
        {
            CapabilityState::conditional(SettlementChannelConstraint {
                native_venue: auto_merge.native_venue,
                local_simulated: auto_merge.local_simulated,
                on_chain_operation: auto_merge.on_chain_operation,
            })
        } else {
            CapabilityState::unsupported("auto_merge not supported by venue")
        };

        Self {
            venue_id: venue_id.into(),
            capability_version: CapabilityVersionId::new(capability_version),
            schema_version: CAPABILITY_CONTRACT_SCHEMA_VERSION,
            effective_from_ms: 0,
            expires_at_ms: None,
            source: CapabilitySource::LegacyCompat,
            order: OrderCapabilities {
                limit_order: CapabilityState::Supported,
                gtc: CapabilityState::Supported,
                post_only: CapabilityState::from_legacy_bool(post_only, "post_only"),
                ioc: CapabilityState::from_legacy_bool(fill_and_kill, "ioc/fak"),
                fok: CapabilityState::from_legacy_bool(fill_or_kill, "fok"),
                replace_order: if replace_order {
                    CapabilityState::conditional(ReplaceConstraint::default())
                } else {
                    CapabilityState::unsupported("replace_order not supported")
                },
                cancel_order: CapabilityState::Supported,
                cancel_all: CapabilityState::from_legacy_bool(batch_cancel, "cancel_all"),
                partial_fill: CapabilityState::Supported,
                ..OrderCapabilities::default()
            },
            position: PositionCapabilities {
                long_position: CapabilityState::Supported,
                reduce_only: CapabilityState::from_legacy_bool(reduce_only, "reduce_only"),
                ..PositionCapabilities::default()
            },
            margin: MarginCapabilities {
                spot_balance: CapabilityState::Supported,
                ..MarginCapabilities::default()
            },
            settlement: SettlementCapabilities {
                auto_merge: auto_merge_state,
                ..SettlementCapabilities::default()
            },
            market_data: MarketDataCapabilities {
                l1_quotes: CapabilityState::Supported,
                l2_order_book: CapabilityState::conditional(OrderBookDepthConstraint::default()),
                ..MarketDataCapabilities::default()
            },
            execution: ExecutionCapabilities {
                native_amend: if replace_order {
                    CapabilityState::conditional(ReplaceConstraint::default())
                } else {
                    CapabilityState::unsupported("native_amend not supported")
                },
                cancel_replace: CapabilityState::Supported,
                idempotent_client_order_id: CapabilityState::Supported,
                order_query: CapabilityState::Supported,
                balance_query: CapabilityState::Supported,
                reconciliation: CapabilityState::Supported,
                ..ExecutionCapabilities::default()
            },
            auto_merge,
        }
    }

    /// Returns `true` when this capability declaration is within its effective
    /// time window at `now_ms` and matches `CAPABILITY_CONTRACT_SCHEMA_VERSION`.
    #[inline]
    pub fn is_active_at(&self, now_ms: i64) -> bool {
        if self.schema_version != CAPABILITY_CONTRACT_SCHEMA_VERSION {
            return false;
        }
        if now_ms < self.effective_from_ms {
            return false;
        }
        match self.expires_at_ms {
            Some(until) => now_ms < until,
            None => true,
        }
    }

    /// Check a single `CapabilityState` for a risk-increasing operation.
    #[inline]
    pub fn check_state_for_new_risk<C>(
        capability: &str,
        state: &CapabilityState<C>,
    ) -> Result<(), CapabilityValidationError> {
        match state {
            CapabilityState::Supported | CapabilityState::ConditionallySupported { .. } => Ok(()),
            CapabilityState::Unsupported { reason } => {
                Err(CapabilityValidationError::CapabilityUnsupported {
                    capability: capability.to_string(),
                    reason: reason.clone(),
                })
            }
            CapabilityState::TemporarilyUnavailable {
                reason,
                retry_after_ms,
            } => Err(
                CapabilityValidationError::CapabilityTemporarilyUnavailable {
                    capability: capability.to_string(),
                    reason: reason.clone(),
                    retry_after_ms: *retry_after_ms,
                },
            ),
            CapabilityState::Unknown { reason } => {
                Err(CapabilityValidationError::CapabilityUnknown {
                    capability: capability.to_string(),
                    reason: reason.clone(),
                })
            }
        }
    }

    /// Validate whether an order intent is permitted by this capability snapshot.
    ///
    /// Safety rule:
    /// - For `OrderSemantic::Open` (new risk): schema mismatch, expired window,
    ///   `Unknown`, `TemporarilyUnavailable`, or `Unsupported` all FAIL CLOSED.
    /// - For `OrderSemantic::ReduceOnly` / `OrderSemantic::FullClose`: risk-reducing
    ///   orders are NEVER blocked by capability unavailability or expiration.
    #[inline]
    pub fn validate_order_intent_capability(
        &self,
        order_type: UnifiedOrderType,
        semantic: OrderSemantic,
        now_ms: i64,
    ) -> Result<(), CapabilityValidationError> {
        // Risk-reducing orders MUST NOT be blocked by degraded/unknown capabilities.
        if matches!(
            semantic,
            OrderSemantic::ReduceOnly { .. } | OrderSemantic::FullClose { .. }
        ) {
            return Ok(());
        }

        if self.schema_version != CAPABILITY_CONTRACT_SCHEMA_VERSION {
            return Err(CapabilityValidationError::SchemaVersionMismatch {
                expected: CAPABILITY_CONTRACT_SCHEMA_VERSION,
                actual: self.schema_version,
            });
        }
        if !self.is_active_at(now_ms) {
            return Err(CapabilityValidationError::SnapshotNotActive {
                now_ms,
                effective_from_ms: self.effective_from_ms,
                expires_at_ms: self.expires_at_ms,
            });
        }

        match order_type {
            UnifiedOrderType::LimitGtc => {
                Self::check_state_for_new_risk("order.limit_order", &self.order.limit_order)?;
                Self::check_state_for_new_risk("order.gtc", &self.order.gtc)
            }
            UnifiedOrderType::LimitPostOnly => {
                Self::check_state_for_new_risk("order.limit_order", &self.order.limit_order)?;
                Self::check_state_for_new_risk("order.post_only", &self.order.post_only)
            }
            UnifiedOrderType::FillOrKill => {
                Self::check_state_for_new_risk("order.limit_order", &self.order.limit_order)?;
                Self::check_state_for_new_risk("order.fok", &self.order.fok)
            }
            UnifiedOrderType::FillAndKill => {
                Self::check_state_for_new_risk("order.limit_order", &self.order.limit_order)?;
                Self::check_state_for_new_risk("order.ioc", &self.order.ioc)
            }
            UnifiedOrderType::Market => {
                Self::check_state_for_new_risk("order.market_order", &self.order.market_order)
            }
        }
    }

    /// Safety operations (`Cancel`, `Reconcile`, `Recover`) are NEVER blocked by
    /// capability expiration or degraded states.
    #[inline]
    pub const fn allows_safety_operation(&self) -> bool {
        true
    }

    /// Evaluate an incoming authoritative venue fill against declared
    /// `partial_fill` capability. Always returns `must_book = true` so real
    /// cash/position facts are never dropped; attaches an anomaly string if the
    /// venue violated its own declaration.
    pub fn check_incoming_real_fill(&self, is_partial_fill: bool) -> FillCapabilityCheck {
        if is_partial_fill && !self.order.partial_fill.allows_new_risk() {
            return FillCapabilityCheck {
                must_book: true,
                anomaly: Some(format!(
                    "venue {} delivered partial fill despite order.partial_fill={:?}",
                    self.venue_id, self.order.partial_fill
                )),
            };
        }
        FillCapabilityCheck {
            must_book: true,
            anomaly: None,
        }
    }
}

/// Zero-I/O immutable hot-path capability snapshot shared across threads via `Arc`.
/// Hot paths MUST read this snapshot and MUST NOT issue remote capability queries.
#[derive(Debug, Clone)]
pub struct ImmutableCapabilitySnapshot {
    inner: Arc<VenueCapabilities>,
}

impl ImmutableCapabilitySnapshot {
    pub fn new(capabilities: VenueCapabilities) -> Self {
        Self {
            inner: Arc::new(capabilities),
        }
    }

    #[inline]
    pub fn as_ref_caps(&self) -> &VenueCapabilities {
        &self.inner
    }

    #[inline]
    pub fn validate_order_intent(
        &self,
        order_type: UnifiedOrderType,
        semantic: OrderSemantic,
        now_ms: i64,
    ) -> Result<(), CapabilityValidationError> {
        self.inner
            .validate_order_intent_capability(order_type, semantic, now_ms)
    }

    #[inline]
    pub const fn allows_safety_operation(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_v2_caps() -> VenueCapabilities {
        VenueCapabilities {
            venue_id: "polymarket".to_string(),
            capability_version: CapabilityVersionId::new("polymarket:caps:v2"),
            schema_version: CAPABILITY_CONTRACT_SCHEMA_VERSION,
            effective_from_ms: 1_000,
            expires_at_ms: Some(10_000),
            source: CapabilitySource::StaticPlugin,
            order: OrderCapabilities {
                market_order: CapabilityState::unsupported("binary CLOB requires limit price"),
                limit_order: CapabilityState::Supported,
                post_only: CapabilityState::Supported,
                ioc: CapabilityState::Supported,
                fok: CapabilityState::Supported,
                gtc: CapabilityState::Supported,
                gtd: CapabilityState::conditional(GtdConstraint {
                    min_ttl_sec: Some(60),
                    max_ttl_sec: Some(86_400),
                }),
                replace_order: CapabilityState::unsupported("no native replace"),
                cancel_order: CapabilityState::Supported,
                cancel_all: CapabilityState::Supported,
                batch_order: CapabilityState::conditional(BatchConstraint { max_batch_size: 15 }),
                atomic_batch: CapabilityState::unsupported("non-atomic batch"),
                partial_fill: CapabilityState::Supported,
            },
            position: PositionCapabilities {
                long_position: CapabilityState::Supported,
                short_position: CapabilityState::unsupported("binary outcome tokens are long-only"),
                reduce_only: CapabilityState::unsupported("reduce_only enforced in Core"),
                position_netting: CapabilityState::Supported,
                hedge_mode: CapabilityState::Supported,
                position_transfer: CapabilityState::unsupported("no internal transfer"),
            },
            margin: MarginCapabilities {
                spot_balance: CapabilityState::Supported,
                cross_margin: CapabilityState::unsupported("fully collateralized"),
                isolated_margin: CapabilityState::unsupported("fully collateralized"),
                leverage: CapabilityState::unsupported("1x collateral"),
                liquidation: CapabilityState::unsupported("no margin liquidation"),
                collateral_transfer: CapabilityState::unsupported("on-chain wallet only"),
            },
            settlement: SettlementCapabilities {
                cash_settlement: CapabilityState::Supported,
                physical_settlement: CapabilityState::unsupported("cash USDC settlement"),
                binary_settlement: CapabilityState::Supported,
                expiration: CapabilityState::Supported,
                exercise: CapabilityState::unsupported("auto-binary resolution"),
                redeem: CapabilityState::conditional(SettlementChannelConstraint {
                    native_venue: false,
                    local_simulated: false,
                    on_chain_operation: true,
                }),
                merge: CapabilityState::conditional(SettlementChannelConstraint {
                    native_venue: false,
                    local_simulated: false,
                    on_chain_operation: true,
                }),
                auto_merge: CapabilityState::conditional(SettlementChannelConstraint {
                    native_venue: false,
                    local_simulated: false,
                    on_chain_operation: true,
                }),
            },
            market_data: MarketDataCapabilities {
                l1_quotes: CapabilityState::Supported,
                l2_order_book: CapabilityState::conditional(OrderBookDepthConstraint {
                    max_depth: Some(50),
                }),
                l3_order_book: CapabilityState::unsupported("L2 aggregated book"),
                trade_stream: CapabilityState::Supported,
                historical_replay: CapabilityState::Supported,
                market_status: CapabilityState::Supported,
                trading_calendar: CapabilityState::Supported,
            },
            execution: ExecutionCapabilities {
                native_amend: CapabilityState::unsupported("use CancelThenReplace"),
                cancel_replace: CapabilityState::Supported,
                idempotent_client_order_id: CapabilityState::Supported,
                execution_replay: CapabilityState::Supported,
                order_query: CapabilityState::Supported,
                balance_query: CapabilityState::Supported,
                position_query: CapabilityState::Supported,
                reconciliation: CapabilityState::Supported,
            },
            auto_merge: CapabilitySupport {
                native_venue: false,
                local_simulated: false,
                on_chain_operation: true,
                account_authorized: false,
            },
        }
    }

    #[test]
    fn legacy_v1_json_deserializes_cleanly_with_backward_compat() {
        let legacy_json = r#"{
            "autoMerge": {
                "nativeVenue": false,
                "localSimulated": true,
                "onChainOperation": false,
                "accountAuthorized": false
            },
            "replaceOrder": false,
            "reduceOnly": true,
            "postOnly": true,
            "fillOrKill": true,
            "fillAndKill": true,
            "batchCancel": true
        }"#;
        let caps: VenueCapabilities = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(caps.source, CapabilitySource::LegacyCompat);
        assert_eq!(caps.schema_version, CAPABILITY_CONTRACT_SCHEMA_VERSION);
        assert!(caps.order.post_only.allows_new_risk());
        assert!(caps.order.fok.allows_new_risk());
        assert!(caps.order.ioc.allows_new_risk());
        assert!(!caps.order.replace_order.allows_new_risk());
        assert!(caps.position.reduce_only.allows_new_risk());
        assert!(caps.settlement.auto_merge.allows_new_risk());
        assert!(!caps.auto_merge.can_execute_automatically());
    }

    #[test]
    fn v2_json_roundtrip_preserves_constraints_and_metadata() {
        let caps = sample_v2_caps();
        let encoded = serde_json::to_string(&caps).unwrap();
        let decoded: VenueCapabilities = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, caps);
        assert_eq!(
            decoded.order.gtd.constraints(),
            Some(&GtdConstraint {
                min_ttl_sec: Some(60),
                max_ttl_sec: Some(86_400),
            })
        );
    }

    #[test]
    fn unknown_unavailable_unsupported_and_expired_fail_closed_for_new_risk_but_never_block_safety()
    {
        let mut caps = sample_v2_caps();
        // Default undeclared VenueCapabilities is Unknown -> fail-closed for Open.
        let default_caps = VenueCapabilities::default();
        assert!(matches!(
            default_caps.validate_order_intent_capability(
                UnifiedOrderType::LimitGtc,
                OrderSemantic::Open,
                2_000,
            ),
            Err(CapabilityValidationError::CapabilityUnknown { .. })
        ));

        // Unsupported Market order fails closed for Open.
        assert!(matches!(
            caps.validate_order_intent_capability(
                UnifiedOrderType::Market,
                OrderSemantic::Open,
                2_000,
            ),
            Err(CapabilityValidationError::CapabilityUnsupported { .. })
        ));

        // TemporarilyUnavailable PostOnly fails closed for Open.
        caps.order.post_only =
            CapabilityState::temporarily_unavailable("matching engine maintenance", Some(5_000));
        assert!(matches!(
            caps.validate_order_intent_capability(
                UnifiedOrderType::LimitPostOnly,
                OrderSemantic::Open,
                2_000,
            ),
            Err(
                CapabilityValidationError::CapabilityTemporarilyUnavailable {
                    retry_after_ms: Some(5_000),
                    ..
                }
            )
        ));

        // Expired snapshot fails closed for Open.
        assert!(matches!(
            caps.validate_order_intent_capability(
                UnifiedOrderType::LimitGtc,
                OrderSemantic::Open,
                15_000,
            ),
            Err(CapabilityValidationError::SnapshotNotActive { .. })
        ));

        // CRITICAL SAFETY: ReduceOnly, FullClose, Cancel, Reconcile, Recover
        // are NEVER blocked even when snapshot is expired or Unknown.
        assert!(
            default_caps
                .validate_order_intent_capability(
                    UnifiedOrderType::Market,
                    OrderSemantic::ReduceOnly {
                        current_position_qty: Decimal::from(10),
                    },
                    15_000,
                )
                .is_ok()
        );
        assert!(
            caps.validate_order_intent_capability(
                UnifiedOrderType::LimitPostOnly,
                OrderSemantic::FullClose {
                    current_position_qty: Decimal::from(10),
                },
                15_000,
            )
            .is_ok()
        );
        assert!(default_caps.allows_safety_operation());
        assert!(caps.allows_safety_operation());
    }

    #[test]
    fn real_venue_fill_is_always_booked_and_flagged_if_capability_violated() {
        let mut caps = sample_v2_caps();
        caps.order.partial_fill = CapabilityState::unsupported("venue claimed all-or-none");
        let check = caps.check_incoming_real_fill(true);
        assert!(check.must_book, "real venue fills MUST always be booked");
        assert!(
            check.anomaly.is_some(),
            "capability violation MUST attach an audit anomaly"
        );
    }

    #[test]
    fn immutable_snapshot_validates_supported_order_with_zero_remote_io() {
        let snap = ImmutableCapabilitySnapshot::new(sample_v2_caps());
        assert!(
            snap.validate_order_intent(UnifiedOrderType::LimitGtc, OrderSemantic::Open, 5_000)
                .is_ok()
        );
        assert!(snap.allows_safety_operation());
    }
}
