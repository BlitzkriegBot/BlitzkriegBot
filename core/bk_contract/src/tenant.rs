//! Dual-layer tenant identity & shared contract error model (RFC-1300).
//!
//! `TenantId` governs tenant isolation, entitlement, quota, audit queries, and
//! background scheduling. `AccountId` remains the sole boundary for accounting,
//! risk, positions, and `(account_id, venue)` credential binding.
//!
//! This module is deliberately zero-I/O and leaf-only (`serde` only).

use serde::{Deserialize, Serialize};
use std::fmt;

use crate::account::AccountId;

/// Local single-tenant fallback identifier.
///
/// MUST only be used when the SaaS extension hook is disabled (open-source
/// local mode). Once a hook is enabled, empty or unknown tenant IDs MUST fail
/// closed instead of silently falling back here.
pub const DEFAULT_LOCAL_TENANT_ID: &str = "default";

/// Unified cross-surface contract error codes (RFC-1300 §3 / §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ContractErrorCode {
    UnauthTenant,
    TenantScopeMissing,
    TenantNotFound,
    RiskGateRejected,
    QuotaExceeded,
    SchemaVersionMismatch,
    HookDisabled,
    UsageQueueFull,
    CredentialUnavailable,
    IdempotencyConflict,
}

impl fmt::Display for ContractErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::UnauthTenant => "E_UNAUTH_TENANT",
            Self::TenantScopeMissing => "E_TENANT_SCOPE_MISSING",
            Self::TenantNotFound => "E_TENANT_NOT_FOUND",
            Self::RiskGateRejected => "E_RISK_GATE_REJECTED",
            Self::QuotaExceeded => "E_QUOTA_EXCEEDED",
            Self::SchemaVersionMismatch => "E_SCHEMA_VERSION_MISMATCH",
            Self::HookDisabled => "E_HOOK_DISABLED",
            Self::UsageQueueFull => "E_USAGE_QUEUE_FULL",
            Self::CredentialUnavailable => "E_CREDENTIAL_UNAVAILABLE",
            Self::IdempotencyConflict => "E_IDEMPOTENCY_CONFLICT",
        };
        f.write_str(s)
    }
}

/// Carrier-neutral contract error carrying a stable [`ContractErrorCode`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractError {
    pub code: ContractErrorCode,
    pub message: String,
}

impl ContractError {
    pub fn new(code: ContractErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for ContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ContractError {}

/// Tenant identity newtype.
///
/// Strict parsing guarantees empty strings, whitespace, or non-identifier
/// characters are rejected fail-closed at the boundary.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TenantId(String);

impl TenantId {
    /// Strict constructor: accepts `[A-Za-z0-9_-]{1,64}` only.
    pub fn parse(raw: &str) -> Result<Self, ContractError> {
        let s = raw.trim();
        if s.is_empty()
            || s.len() > 64
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(ContractError::new(
                ContractErrorCode::TenantScopeMissing,
                "invalid tenant_id: expected 1..=64 ASCII alphanumeric, '-' or '_' chars",
            ));
        }
        Ok(Self(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TenantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Explicit local single-tenant fallback constructor.
///
/// Call sites MUST gate this on SaaS hook being disabled; never call it on a
/// failed or missing lookup when a hook is active.
pub fn default_local_tenant_id() -> TenantId {
    TenantId(DEFAULT_LOCAL_TENANT_ID.to_owned())
}

/// Typed capability flags resolved at assembly / periodic async refresh.
///
/// Hot paths inspect these booleans directly with zero string matching.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenantFeatures {
    pub live_trading: bool,
    pub shadow_engine: bool,
    pub notify_external: bool,
    pub backtest_api: bool,
}

impl TenantFeatures {
    /// Full local open-source mode defaults.
    pub const fn local_all_enabled() -> Self {
        Self {
            live_trading: true,
            shadow_engine: true,
            notify_external: true,
            backtest_api: true,
        }
    }
}

/// Pre-assembled, lightweight scope passed into core pipelines.
///
/// Built at assembly or async refresh time so hot paths never query SQL or
/// invoke external SaaS hooks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenantScope {
    pub tenant_id: TenantId,
    pub account_id: AccountId,
    pub features: TenantFeatures,
    pub max_orders_per_min: u32,
    pub entitlement_valid_until_ms: i64,
}

impl TenantScope {
    /// Fail-closed check: returns `true` only while snapshot is strictly unexpired.
    pub fn is_entitlement_valid(&self, now_ms: i64) -> bool {
        self.entitlement_valid_until_ms > now_ms
    }
}

/// Composite idempotency key pinned to `(tenant_id, account_id, key)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct IdempotencyScope {
    pub tenant_id: TenantId,
    pub account_id: AccountId,
    pub key: String,
}

impl IdempotencyScope {
    pub fn new(
        tenant_id: TenantId,
        account_id: AccountId,
        key: impl Into<String>,
    ) -> Result<Self, ContractError> {
        let key = key.into();
        if key.trim().is_empty() {
            return Err(ContractError::new(
                ContractErrorCode::IdempotencyConflict,
                "idempotency key must not be empty",
            ));
        }
        Ok(Self {
            tenant_id,
            account_id,
            key,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenant_id_parse_rejects_empty_and_invalid_chars() {
        for bad in ["", "   ", "a/b", "tenant 1", "foo:bar", "a;DROP TABLE"] {
            let err = TenantId::parse(bad).expect_err("must reject invalid tenant_id");
            assert_eq!(err.code, ContractErrorCode::TenantScopeMissing);
        }
        let too_long = "a".repeat(65);
        assert!(TenantId::parse(&too_long).is_err());

        let ok = TenantId::parse("acme_prod-01").expect("valid tenant_id");
        assert_eq!(ok.as_str(), "acme_prod-01");
    }

    #[test]
    fn default_local_tenant_matches_constant() {
        let t = default_local_tenant_id();
        assert_eq!(t.as_str(), DEFAULT_LOCAL_TENANT_ID);
    }

    #[test]
    fn entitlement_validity_fails_closed_at_expiry() {
        let scope = TenantScope {
            tenant_id: default_local_tenant_id(),
            account_id: AccountId::from("default"),
            features: TenantFeatures::local_all_enabled(),
            max_orders_per_min: 60,
            entitlement_valid_until_ms: 1_000,
        };
        assert!(scope.is_entitlement_valid(999));
        assert!(!scope.is_entitlement_valid(1_000));
        assert!(!scope.is_entitlement_valid(1_001));
    }

    #[test]
    fn idempotency_scope_isolates_across_tenants() {
        let a = IdempotencyScope::new(
            TenantId::parse("tenant-a").unwrap(),
            AccountId::from("acc1"),
            "order-1",
        )
        .unwrap();
        let b = IdempotencyScope::new(
            TenantId::parse("tenant-b").unwrap(),
            AccountId::from("acc1"),
            "order-1",
        )
        .unwrap();
        assert_ne!(a, b);
        assert!(
            IdempotencyScope::new(
                TenantId::parse("tenant-a").unwrap(),
                AccountId::from("acc1"),
                "  ",
            )
            .is_err()
        );
    }
}
