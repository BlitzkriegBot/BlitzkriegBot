//! Minimal, versioned SaaS extension hook contract (RFC-1300 §5).
//!
//! Frozen to 3 minimal methods (`resolve_tenant`, `entitlement`, `emit_usage`).
//! No billing, marketplace, or config-push fields belong here.
//! Disabled by default via [`NoopSaasHook`]; [`MockSaasHook`] is strictly gated
//! to `#[cfg(any(test, feature = "saas-mock"))]`.

use serde::{Deserialize, Serialize};
use std::fmt::Debug;

use crate::tenant::{ContractError, ContractErrorCode, TenantFeatures, TenantId};

/// Frozen API version for [`SaasExtensionHook`].
pub const SAAS_HOOK_API_VERSION: u32 = 1;

/// Read-only entitlement snapshot returned at assembly or periodic async refresh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenantEntitlement {
    pub tenant_id: TenantId,
    pub active: bool,
    pub max_accounts: u32,
    pub max_orders_per_min: u32,
    /// Parsed once into typed booleans — never string-matched on hot paths.
    pub features: TenantFeatures,
    pub valid_until_ms: i64,
}

/// Best-effort read-only telemetry payload emitted over a bounded queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub tenant_id: TenantId,
    pub window_sec: u32,
    pub orders_submitted: u64,
    pub active_accounts: u32,
}

/// Minimal external SaaS extension boundary.
///
/// Closed-source SaaS plugins implement this trait strictly against
/// `blitzkrieg-bk-contract` — they may never access core private structs, SQL
/// tables, raw credentials, or risk-gate bypasses.
pub trait SaasExtensionHook: Send + Sync + Debug {
    fn api_version(&self) -> u32 {
        SAAS_HOOK_API_VERSION
    }

    fn hook_name(&self) -> &'static str;

    /// Assembly / IPC boundary only (never called on the trading hot path).
    /// Callers MUST verify the returned [`TenantId`] exists and is `active` in
    /// the SQL `tenants` table before proceeding.
    fn resolve_tenant(&self, auth_token: &str) -> Result<TenantId, ContractError>;

    /// Assembly / periodic async refresh only (never called on the hot path).
    /// Missing, expired, or errored responses MUST fail closed.
    fn entitlement(&self, tenant: &TenantId) -> Result<TenantEntitlement, ContractError>;

    /// Asynchronous best-effort telemetry via a bounded queue; MUST drop on full
    /// rather than blocking trading.
    fn emit_usage(&self, snapshot: &UsageSnapshot) -> Result<(), ContractError>;
}

/// Default open-source local mode hook: fails closed if any hook call is made.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSaasHook;

impl SaasExtensionHook for NoopSaasHook {
    fn hook_name(&self) -> &'static str {
        "noop"
    }

    fn resolve_tenant(&self, _auth_token: &str) -> Result<TenantId, ContractError> {
        Err(ContractError::new(
            ContractErrorCode::HookDisabled,
            "saas extension hook is disabled in local mode",
        ))
    }

    fn entitlement(&self, _tenant: &TenantId) -> Result<TenantEntitlement, ContractError> {
        Err(ContractError::new(
            ContractErrorCode::HookDisabled,
            "saas extension hook is disabled in local mode",
        ))
    }

    fn emit_usage(&self, _snapshot: &UsageSnapshot) -> Result<(), ContractError> {
        Ok(())
    }
}

/// In-memory mock hook strictly for tests / contract docs.
/// Never compiled into production unless `feature = "saas-mock"` is opted in.
#[cfg(any(test, feature = "saas-mock"))]
pub mod mock {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Debug)]
    pub struct MockSaasHook {
        tokens: HashMap<String, TenantId>,
        entitlements: HashMap<TenantId, TenantEntitlement>,
        usage_capacity: usize,
        usage_log: Mutex<Vec<UsageSnapshot>>,
    }

    impl MockSaasHook {
        pub fn new(
            tokens: HashMap<String, TenantId>,
            entitlements: HashMap<TenantId, TenantEntitlement>,
            usage_capacity: usize,
        ) -> Self {
            Self {
                tokens,
                entitlements,
                usage_capacity,
                usage_log: Mutex::new(Vec::new()),
            }
        }

        pub fn recorded_usage(&self) -> Vec<UsageSnapshot> {
            self.usage_log.lock().unwrap().clone()
        }
    }

    impl SaasExtensionHook for MockSaasHook {
        fn hook_name(&self) -> &'static str {
            "mock"
        }

        fn resolve_tenant(&self, auth_token: &str) -> Result<TenantId, ContractError> {
            if auth_token.trim().is_empty() {
                return Err(ContractError::new(
                    ContractErrorCode::UnauthTenant,
                    "empty auth token",
                ));
            }
            self.tokens.get(auth_token).cloned().ok_or_else(|| {
                ContractError::new(ContractErrorCode::UnauthTenant, "unknown auth token")
            })
        }

        fn entitlement(&self, tenant: &TenantId) -> Result<TenantEntitlement, ContractError> {
            let ent = self.entitlements.get(tenant).cloned().ok_or_else(|| {
                ContractError::new(ContractErrorCode::TenantNotFound, "tenant not found")
            })?;
            if !ent.active {
                return Err(ContractError::new(
                    ContractErrorCode::UnauthTenant,
                    "tenant is not active",
                ));
            }
            Ok(ent)
        }

        fn emit_usage(&self, snapshot: &UsageSnapshot) -> Result<(), ContractError> {
            let mut log = self.usage_log.lock().unwrap();
            if log.len() >= self.usage_capacity {
                return Err(ContractError::new(
                    ContractErrorCode::UsageQueueFull,
                    "bounded usage queue full; snapshot dropped",
                ));
            }
            log.push(snapshot.clone());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mock::MockSaasHook;
    use std::collections::HashMap;

    #[test]
    fn noop_hook_fails_closed_for_auth_and_entitlement() {
        let hook = NoopSaasHook;
        assert_eq!(hook.api_version(), SAAS_HOOK_API_VERSION);
        assert_eq!(
            hook.resolve_tenant("tok").unwrap_err().code,
            ContractErrorCode::HookDisabled
        );
        let t = TenantId::parse("acme").unwrap();
        assert_eq!(
            hook.entitlement(&t).unwrap_err().code,
            ContractErrorCode::HookDisabled
        );
        assert!(
            hook.emit_usage(&UsageSnapshot {
                tenant_id: t,
                window_sec: 60,
                orders_submitted: 1,
                active_accounts: 1,
            })
            .is_ok()
        );
    }

    #[test]
    fn mock_hook_enforces_fail_closed_and_bounded_usage_queue() {
        let tenant = TenantId::parse("acme").unwrap();
        let mut tokens = HashMap::new();
        tokens.insert("secret-tok".to_string(), tenant.clone());
        let mut ents = HashMap::new();
        ents.insert(
            tenant.clone(),
            TenantEntitlement {
                tenant_id: tenant.clone(),
                active: true,
                max_accounts: 4,
                max_orders_per_min: 120,
                features: TenantFeatures {
                    live_trading: true,
                    shadow_engine: true,
                    notify_external: false,
                    backtest_api: true,
                },
                valid_until_ms: 9_999,
            },
        );
        let hook = MockSaasHook::new(tokens, ents, 1);

        assert_eq!(hook.resolve_tenant("secret-tok").unwrap(), tenant);
        assert_eq!(
            hook.resolve_tenant("").unwrap_err().code,
            ContractErrorCode::UnauthTenant
        );
        assert_eq!(
            hook.resolve_tenant("bad").unwrap_err().code,
            ContractErrorCode::UnauthTenant
        );
        assert!(hook.entitlement(&tenant).unwrap().features.live_trading);
        assert_eq!(
            hook.entitlement(&TenantId::parse("ghost").unwrap())
                .unwrap_err()
                .code,
            ContractErrorCode::TenantNotFound
        );

        let snap = UsageSnapshot {
            tenant_id: tenant,
            window_sec: 60,
            orders_submitted: 5,
            active_accounts: 1,
        };
        assert!(hook.emit_usage(&snap).is_ok());
        assert_eq!(
            hook.emit_usage(&snap).unwrap_err().code,
            ContractErrorCode::UsageQueueFull
        );
        assert_eq!(hook.recorded_usage().len(), 1);
    }
}
