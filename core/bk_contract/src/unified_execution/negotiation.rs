//! Capability Negotiation & `EffectiveCapabilitySnapshot` (Phases C3 & C4).
//!
//! Combines the three strictly separated pillars into an immutable, zero-I/O
//! hot-path snapshot:
//!   `VenueCapabilities ∩ InstrumentTradingRules ∩ AccountPermissions`
//!
//! Enforces the exact R6 pre-flight validation order:
//!   1. Capability Validation (`VenueCapabilities`)
//!   2. Instrument Rules Validation (`InstrumentTradingRules`)
//!   3. Account Permissions Validation (`AccountPermissions`)
//!
//! Followed in Core by `RiskGate -> Reservation -> ExecutionVenue`.

use crate::unified_execution::capabilities::{
    CAPABILITY_CONTRACT_SCHEMA_VERSION, CapabilityChangeEvent, CapabilitySource,
    CapabilityValidationError, VenueCapabilities,
};
use crate::unified_execution::ids::{CapabilityVersionId, PermissionVersionId, RuleVersionId};
use crate::unified_execution::permissions::{AccountPermissions, PermissionValidationError};
use crate::unified_execution::rules::{
    InstrumentTradingRules, OrderSemantic, RuleValidationError, UnifiedOrderType,
    ValidatedOrderSpec, validate_and_normalize_order,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Validation health of a negotiated `EffectiveCapabilitySnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ValidationStatus {
    Valid,
    Degraded { reason: String },
    Expired,
    Invalid { reason: String },
}

/// Structured rejection returned by `EffectiveCapabilitySnapshot::validate_order_intent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum UnifiedPreFlightError {
    Capability(CapabilityValidationError),
    InstrumentRules(RuleValidationError),
    AccountPermission(PermissionValidationError),
    SnapshotInvalid { status: ValidationStatus },
}

/// Immutable, versioned effective capability snapshot read on the hot path
/// with ZERO remote I/O.
#[derive(Debug, Clone)]
pub struct EffectiveCapabilitySnapshot {
    pub venue_id: String,
    pub account_id: String,
    pub instrument_id: String,
    pub capability_version: CapabilityVersionId,
    pub rules_version: RuleVersionId,
    pub permission_version: PermissionVersionId,
    pub effective_from_ms: i64,
    pub expires_at_ms: Option<i64>,
    pub source: CapabilitySource,
    pub validation_status: ValidationStatus,
    capabilities: Arc<VenueCapabilities>,
    rules: Arc<InstrumentTradingRules>,
    permissions: Arc<AccountPermissions>,
}

/// Stateless negotiator producing an immutable `EffectiveCapabilitySnapshot`
/// from the three independent contracts.
pub struct CapabilityNegotiator;

impl CapabilityNegotiator {
    pub fn negotiate(
        capabilities: Arc<VenueCapabilities>,
        rules: Arc<InstrumentTradingRules>,
        permissions: Arc<AccountPermissions>,
        now_ms: i64,
    ) -> EffectiveCapabilitySnapshot {
        let effective_from_ms = capabilities
            .effective_from_ms
            .max(rules.effective_from_ms)
            .max(permissions.effective_from_ms);
        let expires_at_ms = [
            capabilities.expires_at_ms,
            rules.effective_until_ms,
            permissions.expires_at_ms,
        ]
        .into_iter()
        .flatten()
        .min();

        let validation_status = if capabilities.schema_version != CAPABILITY_CONTRACT_SCHEMA_VERSION
        {
            ValidationStatus::Invalid {
                reason: format!(
                    "capability schema_version {} != expected {}",
                    capabilities.schema_version, CAPABILITY_CONTRACT_SCHEMA_VERSION
                ),
            }
        } else if !capabilities.venue_id.is_empty()
            && !rules.venue_id.is_empty()
            && capabilities.venue_id != rules.venue_id
        {
            ValidationStatus::Invalid {
                reason: format!(
                    "venue_id mismatch: capabilities={} vs rules={}",
                    capabilities.venue_id, rules.venue_id
                ),
            }
        } else if !capabilities.is_active_at(now_ms)
            || !rules.is_active_at(now_ms)
            || !permissions.is_active_at(now_ms)
        {
            ValidationStatus::Expired
        } else {
            ValidationStatus::Valid
        };

        EffectiveCapabilitySnapshot {
            venue_id: rules.venue_id.clone(),
            account_id: permissions.account_id.clone(),
            instrument_id: rules.instrument_id.clone(),
            capability_version: capabilities.capability_version.clone(),
            rules_version: rules.rule_version.clone(),
            permission_version: permissions.permission_version.clone(),
            effective_from_ms,
            expires_at_ms,
            source: capabilities.source,
            validation_status,
            capabilities,
            rules,
            permissions,
        }
    }
}

impl EffectiveCapabilitySnapshot {
    #[inline]
    pub fn capabilities(&self) -> &VenueCapabilities {
        &self.capabilities
    }

    #[inline]
    pub fn rules(&self) -> &InstrumentTradingRules {
        &self.rules
    }

    #[inline]
    pub fn permissions(&self) -> &AccountPermissions {
        &self.permissions
    }

    /// Strict R6 pre-flight validation pipeline:
    ///   1. Capability Validation (`VenueCapabilities`)
    ///   2. Instrument Rules Validation (`InstrumentTradingRules`)
    ///   3. Account Permissions Validation (`AccountPermissions`)
    ///
    /// Safety invariant:
    /// - `ReduceOnly` and `FullClose` are NEVER blocked by capability or
    ///   permission expiry/degradation; only structural instrument rules
    ///   (tick/step/position cap) apply so risk can always be unwound.
    #[inline]
    pub fn validate_order_intent(
        &self,
        order_type: UnifiedOrderType,
        price: Decimal,
        quantity: Decimal,
        semantic: OrderSemantic,
        now_ms: i64,
    ) -> Result<ValidatedOrderSpec, UnifiedPreFlightError> {
        let is_new_risk = matches!(semantic, OrderSemantic::Open);
        if is_new_risk && matches!(self.validation_status, ValidationStatus::Invalid { .. }) {
            return Err(UnifiedPreFlightError::SnapshotInvalid {
                status: self.validation_status.clone(),
            });
        }

        // Step 1: Venue Capabilities
        self.capabilities
            .validate_order_intent_capability(order_type, semantic, now_ms)
            .map_err(UnifiedPreFlightError::Capability)?;

        // Step 2: Instrument Trading Rules
        let validated = validate_and_normalize_order(
            Some(self.rules.as_ref()),
            order_type,
            price,
            quantity,
            semantic,
            now_ms,
        )
        .map_err(UnifiedPreFlightError::InstrumentRules)?;

        // Step 3: Account Permissions
        self.permissions
            .validate_order_intent(&self.instrument_id, semantic, false, false, None, now_ms)
            .map_err(UnifiedPreFlightError::AccountPermission)?;

        Ok(validated)
    }

    /// Strict intersection: `VenueCapabilities ∩ AccountPermissions` for auto-merge.
    /// Does NOT rely on deprecated `CapabilitySupport.account_authorized`.
    #[inline]
    pub fn can_auto_merge(&self, now_ms: i64) -> bool {
        self.capabilities.is_active_at(now_ms)
            && self.capabilities.settlement.auto_merge.allows_new_risk()
            && self.permissions.allows_auto_merge(now_ms)
    }

    /// Strict intersection: `VenueCapabilities ∩ AccountPermissions` for native amend.
    #[inline]
    pub fn can_native_amend(&self, now_ms: i64) -> bool {
        self.capabilities.is_active_at(now_ms)
            && self.capabilities.execution.native_amend.allows_new_risk()
            && self.permissions.allows_native_amend(now_ms)
    }

    /// Strict intersection: `VenueCapabilities ∩ AccountPermissions` for on-chain redeem.
    #[inline]
    pub fn can_onchain_redeem(&self, now_ms: i64) -> bool {
        self.capabilities.is_active_at(now_ms)
            && self.capabilities.settlement.redeem.allows_new_risk()
            && self.permissions.allows_onchain_redeem(now_ms)
    }

    /// Safety operations (`Cancel`, `Reconcile`, `Recover`) are NEVER blocked.
    #[inline]
    pub const fn allows_safety_operation(&self) -> bool {
        true
    }

    /// Apply a dynamic capability update, returning the new immutable snapshot
    /// and the auditable `CapabilityChangeEvent` to log to `unified_exec`.
    pub fn with_updated_capabilities(
        &self,
        new_capabilities: Arc<VenueCapabilities>,
        reason: impl Into<String>,
        changed_at_ms: i64,
    ) -> (Self, CapabilityChangeEvent) {
        let event = CapabilityChangeEvent {
            venue_id: self.venue_id.clone(),
            account_id: Some(self.account_id.clone()),
            instrument_id: Some(self.instrument_id.clone()),
            previous_version: Some(self.capability_version.clone()),
            new_version: new_capabilities.capability_version.clone(),
            changed_at_ms,
            source: new_capabilities.source,
            reason: reason.into(),
        };
        let next = CapabilityNegotiator::negotiate(
            new_capabilities,
            Arc::clone(&self.rules),
            Arc::clone(&self.permissions),
            changed_at_ms,
        );
        (next, event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unified_execution::capabilities::CapabilityState;
    use crate::unified_execution::rules::{
        CapabilitySupport, FeeScheduleRule, FillReportRules, OrderSubmissionRules,
    };

    fn sample_rules() -> InstrumentTradingRules {
        InstrumentTradingRules {
            venue_id: "polymarket".to_string(),
            instrument_id: "btc-up".to_string(),
            rule_version: RuleVersionId::new("polymarket:clob:v1"),
            effective_from_ms: 0,
            effective_until_ms: None,
            submission: OrderSubmissionRules {
                min_order_size: Decimal::from(5),
                max_order_size: None,
                quantity_step: Decimal::ONE,
                price_tick: Decimal::new(1, 2),
                min_notional: Some(Decimal::ONE),
                supported_order_types: vec![
                    UnifiedOrderType::LimitGtc,
                    UnifiedOrderType::LimitPostOnly,
                    UnifiedOrderType::FillAndKill,
                ],
                reduce_only_allows_below_min_size: true,
                full_close_allows_dust_sweep: false,
            },
            fill_report: FillReportRules {
                min_fill_size: None,
                fill_quantity_step: None,
            },
            fee_rules: FeeScheduleRule {
                maker_fee_bps: Decimal::ZERO,
                taker_fee_bps: Decimal::from(175),
                fee_curve_id: None,
            },
        }
    }

    fn sample_caps() -> VenueCapabilities {
        VenueCapabilities::from_legacy(
            "polymarket",
            "polymarket:caps:v1",
            CapabilitySupport {
                native_venue: false,
                local_simulated: false,
                on_chain_operation: true,
                account_authorized: false,
            },
            false,
            false,
            true,
            true,
            true,
            true,
        )
    }

    #[test]
    fn enforces_strict_order_capability_then_rules_then_permissions() {
        let mut caps = sample_caps();
        caps.order.post_only = CapabilityState::temporarily_unavailable("maintenance", Some(1_000));
        let rules = Arc::new(sample_rules());
        // Permissions are default (unverified).
        let perms = Arc::new(AccountPermissions::default());

        let snap = CapabilityNegotiator::negotiate(Arc::new(caps), rules, perms, 1_000);
        // Step 1 (Capability) fails BEFORE Rules or Permissions.
        assert!(matches!(
            snap.validate_order_intent(
                UnifiedOrderType::LimitPostOnly,
                Decimal::new(50, 2),
                Decimal::from(1), // also below min_order_size=5
                OrderSemantic::Open,
                1_000,
            ),
            Err(UnifiedPreFlightError::Capability(
                CapabilityValidationError::CapabilityTemporarilyUnavailable { .. }
            ))
        ));

        // LimitGtc passes Step 1 (Capability), fails Step 2 (Rules: qty 1 < min 5) BEFORE Step 3.
        assert!(matches!(
            snap.validate_order_intent(
                UnifiedOrderType::LimitGtc,
                Decimal::new(50, 2),
                Decimal::from(1),
                OrderSemantic::Open,
                1_000,
            ),
            Err(UnifiedPreFlightError::InstrumentRules(
                RuleValidationError::BelowMinOrderSize { .. }
            ))
        ));

        // Valid LimitGtc qty=5 passes Step 1 & Step 2, fails Step 3 (AccountPermission: unverified).
        assert!(matches!(
            snap.validate_order_intent(
                UnifiedOrderType::LimitGtc,
                Decimal::new(50, 2),
                Decimal::from(5),
                OrderSemantic::Open,
                1_000,
            ),
            Err(UnifiedPreFlightError::AccountPermission(
                PermissionValidationError::CredentialsUnverified { .. }
            ))
        ));
    }

    #[test]
    fn venue_and_account_permissions_strict_intersection_for_auto_merge() {
        let caps = Arc::new(sample_caps());
        let rules = Arc::new(sample_rules());
        let mut perms =
            AccountPermissions::verified_spot_trading("acct-1", "polymarket", "perm:v1");
        let snap_denied = CapabilityNegotiator::negotiate(
            Arc::clone(&caps),
            Arc::clone(&rules),
            Arc::new(perms.clone()),
            1_000,
        );
        // Venue supports on-chain auto_merge, but AccountPermissions.allow_auto_merge == false.
        assert!(!snap_denied.can_auto_merge(1_000));

        perms.allow_auto_merge = true;
        let snap_allowed = CapabilityNegotiator::negotiate(caps, rules, Arc::new(perms), 1_000);
        assert!(snap_allowed.can_auto_merge(1_000));
    }
}
