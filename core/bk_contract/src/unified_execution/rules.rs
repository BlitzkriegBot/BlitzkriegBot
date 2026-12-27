//! Market-agnostic instrument trading rules, venue capability declarations,
//! semantic-aware order quantity validation, and dust quarantine records.
//!
//! No venue-specific numeric defaults are hardcoded here: every market plugin
//! supplies its own versioned `InstrumentTradingRules` and `VenueCapabilities`.

use crate::unified_execution::ids::RuleVersionId;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Supported order execution types declared per instrument by the venue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnifiedOrderType {
    LimitGtc,
    LimitPostOnly,
    FillOrKill,
    FillAndKill,
    Market,
}

/// Fee rule declaration attached to an instrument rule version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeeScheduleRule {
    /// Maker fee in basis points (negative = rebate).
    pub maker_fee_bps: Decimal,
    /// Taker fee in basis points (or reference cap when curve-based).
    pub taker_fee_bps: Decimal,
    /// Optional human-readable curve identifier (e.g. "binary_variance_curve").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fee_curve_id: Option<String>,
}

/// Rules governing NEW order submissions. Explicitly separated from
/// [`FillReportRules`] because a real venue's minimum partial-fill quantity
/// does not necessarily equal its minimum new-order size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderSubmissionRules {
    pub min_order_size: Decimal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_order_size: Option<Decimal>,
    pub quantity_step: Decimal,
    pub price_tick: Decimal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_notional: Option<Decimal>,
    pub supported_order_types: Vec<UnifiedOrderType>,
    /// Whether the venue accepts reduce-only orders smaller than `min_order_size`.
    #[serde(default)]
    pub reduce_only_allows_below_min_size: bool,
    /// Whether the venue supports a dedicated full-close sweep for sub-minimum remainders.
    #[serde(default)]
    pub full_close_allows_dust_sweep: bool,
}

/// Rules describing valid execution-report quantities from the venue.
/// Kept distinct from [`OrderSubmissionRules`] so legitimate small partial fills
/// reported by a real venue are never mistakenly rejected.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FillReportRules {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_fill_size: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_quantity_step: Option<Decimal>,
}

/// Versioned, time-scoped trading rules supplied by a market plugin for one
/// concrete instrument. Missing or expired rules MUST block new order creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstrumentTradingRules {
    pub venue_id: String,
    pub instrument_id: String,
    pub rule_version: RuleVersionId,
    pub effective_from_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_until_ms: Option<i64>,
    pub submission: OrderSubmissionRules,
    #[serde(default)]
    pub fill_report: FillReportRules,
    pub fee_rules: FeeScheduleRule,
}

impl InstrumentTradingRules {
    /// Returns `true` when this rule snapshot is active at `now_ms`.
    pub fn is_active_at(&self, now_ms: i64) -> bool {
        if now_ms < self.effective_from_ms {
            return false;
        }
        match self.effective_until_ms {
            Some(until) => now_ms < until,
            None => true,
        }
    }

    /// Returns `true` when `fill_qty` conforms to declared fill-report precision.
    /// Note: even when this returns `false`, real venue fill facts MUST still be
    /// booked and flagged as an anomaly rather than silently discarded.
    pub fn fill_qty_matches_report_rules(&self, fill_qty: Decimal) -> bool {
        if fill_qty <= Decimal::ZERO {
            return false;
        }
        if let Some(min_fill) = self.fill_report.min_fill_size
            && fill_qty < min_fill
        {
            return false;
        }
        if let Some(step) = self.fill_report.fill_quantity_step
            && step > Decimal::ZERO
            && !(fill_qty % step).is_zero()
        {
            return false;
        }
        true
    }
}

/// Multi-axis capability support for structural operations (such as complete-set
/// merge or redemption), explicitly distinguishing native venue execution,
/// local simulation, on-chain operations, and actual account authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitySupport {
    pub native_venue: bool,
    pub local_simulated: bool,
    pub on_chain_operation: bool,
    pub account_authorized: bool,
}

impl CapabilitySupport {
    /// Whether an automated workflow may invoke this capability for the account.
    pub const fn can_execute_automatically(&self) -> bool {
        self.account_authorized
            && (self.native_venue || self.local_simulated || self.on_chain_operation)
    }
}

pub use crate::unified_execution::capabilities::VenueCapabilities;

/// Semantic intent of an order so quantity normalization respects risk direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrderSemantic {
    /// Opening or adding to a position.
    Open,
    /// Reducing an existing position; normalization may NEVER exceed `current_position_qty`.
    ReduceOnly { current_position_qty: Decimal },
    /// Closing an entire existing position.
    FullClose { current_position_qty: Decimal },
}

/// Rejection reasons returned by [`validate_and_normalize_order`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleValidationError {
    MissingRules,
    RulesNotActive {
        now_ms: i64,
    },
    InvalidRuleDefinition(&'static str),
    UnsupportedOrderType(UnifiedOrderType),
    InvalidPrice {
        price: Decimal,
        tick: Decimal,
    },
    NonPositiveQuantity(Decimal),
    BelowMinOrderSize {
        normalized_qty: Decimal,
        min_order_size: Decimal,
    },
    ExceedsMaxOrderSize {
        normalized_qty: Decimal,
        max_order_size: Decimal,
    },
    BelowMinNotional {
        notional: Decimal,
        min_notional: Decimal,
    },
    WouldIncreasePosition {
        requested_qty: Decimal,
        current_position_qty: Decimal,
    },
}

/// Validated, floored order parameters ready for reservation and submission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedOrderSpec {
    pub rule_version: RuleVersionId,
    pub normalized_qty: Decimal,
    pub price: Decimal,
    pub was_floored: bool,
}

/// Floor `value` down to the nearest multiple of `step`. Never rounds upward.
pub fn floor_to_step(value: Decimal, step: Decimal) -> Decimal {
    if step <= Decimal::ZERO || value <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    (value / step).trunc() * step
}

/// Canonical whole-share contract step for binary event contracts.
/// Every sizing, admission, simulator matching, position bookkeeping, merge,
/// exit ladder, and reconciliation chain MUST enforce whole integer shares
/// using this single source of truth.
pub const BINARY_CONTRACT_SHARE_STEP: Decimal = Decimal::ONE;

/// Floor `value` down to the nearest whole integer binary-contract share.
/// Negative or sub-unit values floor to `Decimal::ZERO`.
pub fn floor_binary_shares(value: Decimal) -> Decimal {
    floor_to_step(value, BINARY_CONTRACT_SHARE_STEP)
}

/// Returns `true` when `value` contains at least one tradable whole share
/// under [`BINARY_CONTRACT_SHARE_STEP`].
pub fn is_tradable_binary_shares(value: Decimal) -> bool {
    floor_binary_shares(value) >= BINARY_CONTRACT_SHARE_STEP
}

/// Validate an order's price, quantity, order type, and semantic intent against
/// a concrete `InstrumentTradingRules` snapshot.
///
/// Guarantees:
/// - Missing or inactive rules fail closed.
/// - Quantity is strictly floored to `quantity_step` (never rounded up).
/// - Sub-minimum quantities are rejected rather than silently amplified.
/// - `ReduceOnly` and `FullClose` never exceed `current_position_qty`.
pub fn validate_and_normalize_order(
    rules: Option<&InstrumentTradingRules>,
    order_type: UnifiedOrderType,
    price: Decimal,
    requested_qty: Decimal,
    semantic: OrderSemantic,
    now_ms: i64,
) -> Result<ValidatedOrderSpec, RuleValidationError> {
    let rules = rules.ok_or(RuleValidationError::MissingRules)?;
    if !rules.is_active_at(now_ms) {
        return Err(RuleValidationError::RulesNotActive { now_ms });
    }
    let sub = &rules.submission;
    if sub.quantity_step <= Decimal::ZERO {
        return Err(RuleValidationError::InvalidRuleDefinition(
            "quantity_step <= 0",
        ));
    }
    if sub.price_tick <= Decimal::ZERO {
        return Err(RuleValidationError::InvalidRuleDefinition(
            "price_tick <= 0",
        ));
    }
    if !sub.supported_order_types.contains(&order_type) {
        return Err(RuleValidationError::UnsupportedOrderType(order_type));
    }
    if price <= Decimal::ZERO || !(price % sub.price_tick).is_zero() {
        return Err(RuleValidationError::InvalidPrice {
            price,
            tick: sub.price_tick,
        });
    }
    if requested_qty <= Decimal::ZERO {
        return Err(RuleValidationError::NonPositiveQuantity(requested_qty));
    }

    let capped_qty = match semantic {
        OrderSemantic::Open => requested_qty,
        OrderSemantic::ReduceOnly {
            current_position_qty,
        }
        | OrderSemantic::FullClose {
            current_position_qty,
        } => {
            if requested_qty > current_position_qty {
                return Err(RuleValidationError::WouldIncreasePosition {
                    requested_qty,
                    current_position_qty,
                });
            }
            requested_qty
        }
    };

    let normalized_qty = match semantic {
        OrderSemantic::FullClose {
            current_position_qty,
        } if sub.full_close_allows_dust_sweep && capped_qty == current_position_qty => capped_qty,
        _ => floor_to_step(capped_qty, sub.quantity_step),
    };

    if normalized_qty <= Decimal::ZERO {
        return Err(RuleValidationError::BelowMinOrderSize {
            normalized_qty,
            min_order_size: sub.min_order_size,
        });
    }

    let min_size_exempt = match semantic {
        OrderSemantic::Open => false,
        OrderSemantic::ReduceOnly { .. } => sub.reduce_only_allows_below_min_size,
        OrderSemantic::FullClose { .. } => {
            sub.reduce_only_allows_below_min_size || sub.full_close_allows_dust_sweep
        }
    };
    if !min_size_exempt && normalized_qty < sub.min_order_size {
        return Err(RuleValidationError::BelowMinOrderSize {
            normalized_qty,
            min_order_size: sub.min_order_size,
        });
    }
    if let Some(max_size) = sub.max_order_size
        && normalized_qty > max_size
    {
        return Err(RuleValidationError::ExceedsMaxOrderSize {
            normalized_qty,
            max_order_size: max_size,
        });
    }
    if let Some(min_notional) = sub.min_notional {
        let notional = normalized_qty * price;
        if !min_size_exempt && notional < min_notional {
            return Err(RuleValidationError::BelowMinNotional {
                notional,
                min_notional,
            });
        }
    }

    Ok(ValidatedOrderSpec {
        rule_version: rules.rule_version.clone(),
        normalized_qty,
        price,
        was_floored: normalized_qty != requested_qty,
    })
}

/// Lifecycle state for an untradeable residual (dust) position under Dust
/// Position Quarantine. Real non-zero holdings are NEVER silently zeroed out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DustQuarantineStatus {
    /// Held in quarantine; automated order generation is blocked.
    Quarantined,
    /// Scheduled for complete-set merge when venue capabilities allow.
    PendingMerge,
    /// Held for contract expiry settlement / redemption.
    PendingSettlement,
    /// Awaiting explicit operator / accounting disposition.
    PendingManualDisposition,
    /// Closed only with an explicit accounting audit reference.
    DisposedWithAudit {
        audit_ref: String,
        reason: String,
        closed_at_ms: i64,
    },
}

/// Immutable-truth quarantine record for residual holdings below tradable step
/// or minimum size. Preserves original quantity and cost basis so Core ledger
/// and venue balances never silently diverge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DustQuarantineRecord {
    pub account_id: String,
    pub venue_id: String,
    pub instrument_id: String,
    pub original_qty: Decimal,
    pub original_cost_usd: Decimal,
    pub rule_version: RuleVersionId,
    pub quarantined_at_ms: i64,
    pub status: DustQuarantineStatus,
}

impl DustQuarantineRecord {
    /// Format a non-zero dust quantity for UI display so it is never rendered
    /// as an absolute `"0"`.
    pub fn display_qty_non_zero(&self) -> String {
        if self.original_qty.is_zero() {
            "0".to_string()
        } else {
            self.original_qty.normalize().to_string()
        }
    }
}

#[cfg(test)]
mod binary_share_tests {
    use super::*;

    #[test]
    fn binary_contract_share_step_enforces_whole_integer_shares() {
        assert_eq!(BINARY_CONTRACT_SHARE_STEP, Decimal::ONE);
        assert_eq!(
            floor_binary_shares(Decimal::new(129_999, 4)),
            Decimal::from(12)
        );
        assert_eq!(floor_binary_shares(Decimal::new(50, 1)), Decimal::from(5));
        assert_eq!(floor_binary_shares(Decimal::new(101, 2)), Decimal::ONE);
        assert_eq!(floor_binary_shares(Decimal::new(9_999, 4)), Decimal::ZERO);
        assert_eq!(floor_binary_shares(Decimal::ZERO), Decimal::ZERO);
        assert_eq!(floor_binary_shares(Decimal::new(-35, 1)), Decimal::ZERO);

        assert!(is_tradable_binary_shares(Decimal::ONE));
        assert!(is_tradable_binary_shares(Decimal::new(199, 2)));
        assert!(!is_tradable_binary_shares(Decimal::new(9_999, 4)));
        assert!(!is_tradable_binary_shares(Decimal::ZERO));
        assert!(!is_tradable_binary_shares(Decimal::from(-1)));
    }
}
