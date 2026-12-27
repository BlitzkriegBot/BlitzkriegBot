//! Order amendment & non-atomic `CancelThenReplace` contract (Phase C5).
//!
//! Safety invariants (R6 Hard Condition 4):
//! - `CancelThenReplace` is NEVER declared atomic (`atomic: false`).
//! - Original reservation MUST NOT be released until the cancel reaches a
//!   confirmed terminal state.
//! - If partial fills occur while cancel is in flight, the replacement
//!   quantity MUST be recalculated (`remaining = target_total_qty - filled_qty`);
//!   if already filled, replacement MUST abort cleanly.
//! - If cancel fails, times out, or enters `ReconciliationRequired`,
//!   replacement MUST abort immediately and trigger reconciliation.

use crate::unified_execution::capabilities::CapabilityState;
use crate::unified_execution::ids::ClientOrderId;
use crate::unified_execution::negotiation::EffectiveCapabilitySnapshot;
use crate::unified_execution::rules::UnifiedOrderType;
use crate::unified_execution::state_machine::UnifiedOrderState;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Selected execution strategy for amending a live order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "strategy", rename_all = "snake_case")]
pub enum AmendStrategy {
    /// Venue natively amends the order in-place AND account is authorized.
    NativeAmend,
    /// Two-step cancel-then-submit; explicitly NON-ATOMIC (`atomic == false`).
    CancelThenReplace {
        /// Always `false` per R6 Hard Condition 4.
        atomic: bool,
    },
}

impl AmendStrategy {
    #[inline]
    pub const fn cancel_then_replace() -> Self {
        Self::CancelThenReplace { atomic: false }
    }

    #[inline]
    pub const fn is_atomic(&self) -> bool {
        match self {
            Self::NativeAmend => true,
            Self::CancelThenReplace { atomic } => *atomic,
        }
    }
}

/// Request to amend an existing resting order's price and/or total target quantity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmendOrderRequest {
    pub original_client_order_id: ClientOrderId,
    pub replacement_client_order_id: ClientOrderId,
    pub account_id: String,
    pub order_type: UnifiedOrderType,
    pub new_price: Decimal,
    pub target_total_qty: Decimal,
    pub requested_at_ms: i64,
}

/// Pre-flight plan for executing an order amendment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmendPlan {
    UseNativeAmend,
    ExecuteCancelThenReplace {
        strategy: AmendStrategy,
        reason: String,
    },
    AbortedAlreadyFilled,
    Rejected {
        reason: String,
    },
}

/// Outcome returned by `UnifiedExecutionKernel::amend_order`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmendOutcome {
    ReplacedViaCancelThenReplace {
        original_client_order_id: ClientOrderId,
        replacement_client_order_id: ClientOrderId,
        recalculated_remaining_qty: Decimal,
        atomic: bool,
    },
    AbortedOriginalAlreadyFilled {
        original_client_order_id: ClientOrderId,
        filled_qty: Decimal,
    },
    AbortedCancelIncompleteReconcileRequired {
        original_client_order_id: ClientOrderId,
        observed_state: UnifiedOrderState,
        reason: String,
    },
}

/// Compute remaining quantity to submit on the replacement leg after accounting
/// for any partial fills on the original order. Never negative.
#[inline]
pub fn compute_cancel_replace_remaining_qty(
    target_total_qty: Decimal,
    filled_qty: Decimal,
) -> Decimal {
    (target_total_qty - filled_qty).max(Decimal::ZERO)
}

/// Plan whether an amendment may use `NativeAmend` or MUST fall back to
/// non-atomic `CancelThenReplace { atomic: false }`.
#[allow(clippy::too_many_arguments)]
pub fn plan_order_amend(
    snapshot: &EffectiveCapabilitySnapshot,
    order_state: UnifiedOrderState,
    order_type: UnifiedOrderType,
    filled_qty: Decimal,
    original_price: Decimal,
    original_qty: Decimal,
    new_price: Decimal,
    target_total_qty: Decimal,
    now_ms: i64,
) -> AmendPlan {
    if order_state == UnifiedOrderState::Filled || target_total_qty <= filled_qty {
        return AmendPlan::AbortedAlreadyFilled;
    }
    if order_state.is_terminal() {
        return AmendPlan::Rejected {
            reason: format!("cannot amend terminal order in state {order_state:?}"),
        };
    }

    // NativeAmend requires BOTH venue technical support (satisfying ReplaceConstraint)
    // AND explicit AccountPermissions.allow_native_amend.
    if snapshot.can_native_amend(now_ms) {
        let constraint_ok = match &snapshot.capabilities().execution.native_amend {
            CapabilityState::Supported => true,
            CapabilityState::ConditionallySupported { constraints } => {
                let unfilled_ok = !constraints.unfilled_only || filled_qty.is_zero();
                let type_ok = constraints.allowed_order_types.is_empty()
                    || constraints.allowed_order_types.contains(&order_type);
                let price_only_ok = !constraints.price_only || target_total_qty == original_qty;
                let qty_dec_ok = !constraints.qty_decrease_only
                    || (target_total_qty <= original_qty && new_price == original_price);
                unfilled_ok && type_ok && price_only_ok && qty_dec_ok
            }
            _ => false,
        };
        if constraint_ok {
            return AmendPlan::UseNativeAmend;
        }
    }

    AmendPlan::ExecuteCancelThenReplace {
        strategy: AmendStrategy::cancel_then_replace(),
        reason:
            "native_amend unavailable or unauthorized; falling back to non-atomic CancelThenReplace"
                .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unified_execution::capabilities::{ReplaceConstraint, VenueCapabilities};
    use crate::unified_execution::ids::RuleVersionId;
    use crate::unified_execution::negotiation::CapabilityNegotiator;
    use crate::unified_execution::permissions::AccountPermissions;
    use crate::unified_execution::rules::{
        CapabilitySupport, FeeScheduleRule, FillReportRules, InstrumentTradingRules,
        OrderSubmissionRules,
    };
    use std::sync::Arc;

    fn sample_snapshot(venue_native: bool, account_native: bool) -> EffectiveCapabilitySnapshot {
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
        if venue_native {
            caps.execution.native_amend = CapabilityState::conditional(ReplaceConstraint {
                unfilled_only: true,
                allowed_order_types: vec![UnifiedOrderType::LimitGtc],
                price_only: false,
                qty_decrease_only: false,
                allowed_sessions: vec![],
            });
        }
        let rules = InstrumentTradingRules {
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
                supported_order_types: vec![UnifiedOrderType::LimitGtc],
                reduce_only_allows_below_min_size: false,
                full_close_allows_dust_sweep: false,
            },
            fill_report: FillReportRules {
                min_fill_size: None,
                fill_quantity_step: None,
            },
            fee_rules: FeeScheduleRule {
                maker_fee_bps: Decimal::ZERO,
                taker_fee_bps: Decimal::ZERO,
                fee_curve_id: None,
            },
        };
        let mut perms =
            AccountPermissions::verified_spot_trading("acct-1", "polymarket", "perm:v1");
        perms.allow_native_amend = account_native;
        CapabilityNegotiator::negotiate(Arc::new(caps), Arc::new(rules), Arc::new(perms), 1_000)
    }

    #[test]
    fn cancel_then_replace_is_never_atomic_and_respects_replace_constraints() {
        // Venue supports native_amend, but account does not -> non-atomic CancelThenReplace.
        let snap_no_auth = sample_snapshot(true, false);
        let plan = plan_order_amend(
            &snap_no_auth,
            UnifiedOrderState::Acknowledged,
            UnifiedOrderType::LimitGtc,
            Decimal::ZERO,
            Decimal::new(50, 2),
            Decimal::from(10),
            Decimal::new(51, 2),
            Decimal::from(10),
            1_000,
        );
        assert!(matches!(
            plan,
            AmendPlan::ExecuteCancelThenReplace {
                strategy: AmendStrategy::CancelThenReplace { atomic: false },
                ..
            }
        ));

        // Both venue and account allow native_amend, unfilled -> UseNativeAmend.
        let snap_both = sample_snapshot(true, true);
        assert_eq!(
            plan_order_amend(
                &snap_both,
                UnifiedOrderState::Acknowledged,
                UnifiedOrderType::LimitGtc,
                Decimal::ZERO,
                Decimal::new(50, 2),
                Decimal::from(10),
                Decimal::new(51, 2),
                Decimal::from(10),
                1_000,
            ),
            AmendPlan::UseNativeAmend
        );

        // Partially filled violates unfilled_only constraint -> falls back to non-atomic CancelThenReplace.
        let plan_partial = plan_order_amend(
            &snap_both,
            UnifiedOrderState::PartiallyFilled,
            UnifiedOrderType::LimitGtc,
            Decimal::from(4),
            Decimal::new(50, 2),
            Decimal::from(10),
            Decimal::new(51, 2),
            Decimal::from(10),
            1_000,
        );
        assert!(matches!(
            plan_partial,
            AmendPlan::ExecuteCancelThenReplace {
                strategy: AmendStrategy::CancelThenReplace { atomic: false },
                ..
            }
        ));
        assert_eq!(
            compute_cancel_replace_remaining_qty(Decimal::from(10), Decimal::from(4)),
            Decimal::from(6)
        );
    }
}
