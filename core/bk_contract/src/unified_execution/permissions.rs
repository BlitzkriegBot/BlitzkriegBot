//! Independent `AccountPermissions` contract (Phase C2).
//!
//! Strictly separates account-level authorization from venue technical
//! capabilities (`VenueCapabilities`) and instrument rules
//! (`InstrumentTradingRules`).
//!
//! Safety invariants (R6):
//! - Default is strictly FAIL-CLOSED: `credentials_verified = false`,
//!   `trading_enabled = false`, `allow_shorting = false`,
//!   `allow_margin = false`, `allow_auto_merge = false`,
//!   `allow_onchain_redeem = false`, `allow_native_amend = false`.
//! - Unverified, disabled, expired, or unauthorized accounts are blocked from
//!   new risk (`OrderSemantic::Open`), but NEVER blocked from `ReduceOnly`,
//!   `FullClose`, `Cancel`, `Reconcile`, or `Recover`.

use crate::unified_execution::ids::PermissionVersionId;
use crate::unified_execution::rules::{CapabilitySupport, OrderSemantic};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Account-level trading and operational permissions, completely decoupled
/// from venue technical capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountPermissions {
    pub account_id: String,
    pub venue_id: String,
    pub permission_version: PermissionVersionId,
    pub effective_from_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    pub credentials_verified: bool,
    pub trading_enabled: bool,
    pub allow_shorting: bool,
    pub allow_margin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_account_leverage: Option<Decimal>,
    pub allow_auto_merge: bool,
    pub allow_onchain_redeem: bool,
    pub allow_native_amend: bool,
    /// Optional explicit instrument allowlist. `None` means all instruments
    /// permitted on this venue once `trading_enabled && credentials_verified`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_instruments: Option<BTreeSet<String>>,
}

impl Default for AccountPermissions {
    fn default() -> Self {
        Self {
            account_id: String::new(),
            venue_id: String::new(),
            permission_version: PermissionVersionId::new("unverified:v0"),
            effective_from_ms: 0,
            expires_at_ms: None,
            credentials_verified: false,
            trading_enabled: false,
            allow_shorting: false,
            allow_margin: false,
            max_account_leverage: None,
            allow_auto_merge: false,
            allow_onchain_redeem: false,
            allow_native_amend: false,
            allowed_instruments: None,
        }
    }
}

/// Structured rejection produced by `AccountPermissions` pre-flight validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PermissionValidationError {
    CredentialsUnverified {
        account_id: String,
    },
    TradingDisabled {
        account_id: String,
    },
    PermissionsNotActive {
        now_ms: i64,
        effective_from_ms: i64,
        expires_at_ms: Option<i64>,
    },
    InstrumentNotPermitted {
        account_id: String,
        instrument_id: String,
    },
    ShortingNotAuthorized {
        account_id: String,
    },
    MarginNotAuthorized {
        account_id: String,
    },
    LeverageExceedsAccountLimit {
        requested: Decimal,
        max_allowed: Option<Decimal>,
    },
    AutoMergeNotAuthorized {
        account_id: String,
    },
    OnChainRedeemNotAuthorized {
        account_id: String,
    },
    NativeAmendNotAuthorized {
        account_id: String,
    },
}

impl AccountPermissions {
    /// Construct a verified long-only spot / binary-prediction permission grant
    /// (still keeping shorting, margin, auto_merge, onchain_redeem, and
    /// native_amend fail-closed by default).
    pub fn verified_spot_trading(
        account_id: impl Into<String>,
        venue_id: impl Into<String>,
        permission_version: impl Into<String>,
    ) -> Self {
        Self {
            account_id: account_id.into(),
            venue_id: venue_id.into(),
            permission_version: PermissionVersionId::new(permission_version),
            effective_from_ms: 0,
            expires_at_ms: None,
            credentials_verified: true,
            trading_enabled: true,
            ..Self::default()
        }
    }

    /// Migration bridge from legacy `CapabilitySupport.account_authorized`
    /// into explicit `AccountPermissions` without losing existing authorization.
    pub fn from_legacy_capability_support(
        account_id: impl Into<String>,
        venue_id: impl Into<String>,
        legacy_auto_merge: CapabilitySupport,
    ) -> Self {
        let mut perms = Self::verified_spot_trading(account_id, venue_id, "legacy-migrated:v1");
        perms.allow_auto_merge = legacy_auto_merge.account_authorized;
        perms
    }

    /// Returns `true` when this permission grant is within its effective window.
    #[inline]
    pub fn is_active_at(&self, now_ms: i64) -> bool {
        if now_ms < self.effective_from_ms {
            return false;
        }
        match self.expires_at_ms {
            Some(until) => now_ms < until,
            None => true,
        }
    }

    /// Validate account permissions for an order intent.
    ///
    /// Safety rule:
    /// - `OrderSemantic::ReduceOnly` and `OrderSemantic::FullClose` are NEVER
    ///   blocked by permission expiry or trading-disabled status so open risk
    ///   can always be unwound.
    /// - `OrderSemantic::Open` fails closed unless credentials are verified,
    ///   trading is enabled, permissions are active, and all requested
    ///   capabilities (instrument, shorting, margin, leverage) are authorized.
    #[inline]
    pub fn validate_order_intent(
        &self,
        instrument_id: &str,
        semantic: OrderSemantic,
        requires_short: bool,
        requires_margin: bool,
        requested_leverage: Option<Decimal>,
        now_ms: i64,
    ) -> Result<(), PermissionValidationError> {
        if matches!(
            semantic,
            OrderSemantic::ReduceOnly { .. } | OrderSemantic::FullClose { .. }
        ) {
            return Ok(());
        }

        if !self.credentials_verified {
            return Err(PermissionValidationError::CredentialsUnverified {
                account_id: self.account_id.clone(),
            });
        }
        if !self.trading_enabled {
            return Err(PermissionValidationError::TradingDisabled {
                account_id: self.account_id.clone(),
            });
        }
        if !self.is_active_at(now_ms) {
            return Err(PermissionValidationError::PermissionsNotActive {
                now_ms,
                effective_from_ms: self.effective_from_ms,
                expires_at_ms: self.expires_at_ms,
            });
        }
        if let Some(ref allowed) = self.allowed_instruments
            && !allowed.contains(instrument_id)
        {
            return Err(PermissionValidationError::InstrumentNotPermitted {
                account_id: self.account_id.clone(),
                instrument_id: instrument_id.to_string(),
            });
        }
        if requires_short && !self.allow_shorting {
            return Err(PermissionValidationError::ShortingNotAuthorized {
                account_id: self.account_id.clone(),
            });
        }
        if requires_margin && !self.allow_margin {
            return Err(PermissionValidationError::MarginNotAuthorized {
                account_id: self.account_id.clone(),
            });
        }
        if let Some(req_lev) = requested_leverage
            && req_lev > Decimal::ONE
        {
            match self.max_account_leverage {
                Some(max_lev) if req_lev <= max_lev => {}
                other => {
                    return Err(PermissionValidationError::LeverageExceedsAccountLimit {
                        requested: req_lev,
                        max_allowed: other,
                    });
                }
            }
        }
        Ok(())
    }

    #[inline]
    pub fn allows_auto_merge(&self, now_ms: i64) -> bool {
        self.credentials_verified
            && self.trading_enabled
            && self.allow_auto_merge
            && self.is_active_at(now_ms)
    }

    #[inline]
    pub fn allows_onchain_redeem(&self, now_ms: i64) -> bool {
        self.credentials_verified && self.allow_onchain_redeem && self.is_active_at(now_ms)
    }

    #[inline]
    pub fn allows_native_amend(&self, now_ms: i64) -> bool {
        self.credentials_verified
            && self.trading_enabled
            && self.allow_native_amend
            && self.is_active_at(now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_account_permissions_are_strictly_fail_closed_for_new_risk() {
        let perms = AccountPermissions::default();
        assert!(!perms.credentials_verified);
        assert!(!perms.trading_enabled);
        assert!(!perms.allow_shorting);
        assert!(!perms.allow_margin);
        assert!(!perms.allow_auto_merge);
        assert!(!perms.allow_onchain_redeem);
        assert!(!perms.allow_native_amend);

        assert!(matches!(
            perms.validate_order_intent("btc-up", OrderSemantic::Open, false, false, None, 1_000),
            Err(PermissionValidationError::CredentialsUnverified { .. })
        ));
        assert!(!perms.allows_auto_merge(1_000));
        assert!(!perms.allows_onchain_redeem(1_000));
        assert!(!perms.allows_native_amend(1_000));

        // Risk-reducing orders remain open even when permissions are unverified.
        assert!(
            perms
                .validate_order_intent(
                    "btc-up",
                    OrderSemantic::ReduceOnly {
                        current_position_qty: Decimal::from(5),
                    },
                    false,
                    false,
                    None,
                    1_000,
                )
                .is_ok()
        );
        assert!(
            perms
                .validate_order_intent(
                    "btc-up",
                    OrderSemantic::FullClose {
                        current_position_qty: Decimal::from(5),
                    },
                    false,
                    false,
                    None,
                    1_000,
                )
                .is_ok()
        );
    }

    #[test]
    fn legacy_migration_maps_auto_merge_and_enforces_expiry_and_short_margin_gates() {
        let legacy = CapabilitySupport {
            native_venue: false,
            local_simulated: true,
            on_chain_operation: false,
            account_authorized: true,
        };
        let mut perms =
            AccountPermissions::from_legacy_capability_support("acct-1", "sim_exchange", legacy);
        perms.expires_at_ms = Some(5_000);

        assert!(perms.allows_auto_merge(2_000));
        assert!(!perms.allows_auto_merge(6_000));
        assert!(
            perms
                .validate_order_intent("btc-up", OrderSemantic::Open, false, false, None, 2_000)
                .is_ok()
        );
        assert!(matches!(
            perms.validate_order_intent("btc-up", OrderSemantic::Open, true, false, None, 2_000),
            Err(PermissionValidationError::ShortingNotAuthorized { .. })
        ));
        assert!(matches!(
            perms.validate_order_intent("btc-up", OrderSemantic::Open, false, true, None, 2_000),
            Err(PermissionValidationError::MarginNotAuthorized { .. })
        ));
        assert!(matches!(
            perms.validate_order_intent("btc-up", OrderSemantic::Open, false, false, None, 6_000),
            Err(PermissionValidationError::PermissionsNotActive { .. })
        ));
    }
}
