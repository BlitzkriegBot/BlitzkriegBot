//! Optional SaaS extension hook runtime adapter (RFC-1300 Phase 4).
//!
//! Disabled by default in open-source local deployments (`SaasRuntime::disabled()`),
//! introducing zero external dependencies and leaving all risk gates intact.
//!
//! When an external [`SaasExtensionHook`] is assembled at the composition root:
//! - `resolve_active_tenant` invokes `hook.resolve_tenant(auth_token)` AND
//!   verifies the returned `TenantId` exists and is `active` in SQL `tenants`
//!   (fail-closed).
//! - `refresh_entitlement` fetches `hook.entitlement(tenant)` off the hot path
//!   and rejects inactive or expired snapshots (fail-closed).
//! - `try_emit_usage` enqueues telemetry into a bounded `tokio::sync::mpsc`
//!   channel and drops on full (incrementing an atomic counter) so telemetry
//!   backpressure can never stall trading.

#![allow(dead_code)]

use blitzkrieg_market_api::saas::{
    SAAS_HOOK_API_VERSION, SaasExtensionHook, TenantEntitlement, UsageSnapshot,
};
use blitzkrieg_market_api::tenant::{ContractError, ContractErrorCode, TenantId};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::mpsc;

/// Default bounded telemetry queue capacity for `emit_usage`.
pub const DEFAULT_USAGE_QUEUE_CAPACITY: usize = 256;

/// Composition-root runtime wrapper for an optional [`SaasExtensionHook`].
#[derive(Debug)]
pub struct SaasRuntime {
    hook: Option<Arc<dyn SaasExtensionHook>>,
    usage_tx: Option<mpsc::Sender<UsageSnapshot>>,
    dropped_usage: Arc<AtomicU64>,
}

impl SaasRuntime {
    /// Local open-source default: SaaS hook disabled, zero external dependencies.
    pub fn disabled() -> Self {
        Self {
            hook: None,
            usage_tx: None,
            dropped_usage: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Assemble with an external [`SaasExtensionHook`] and a bounded async
    /// telemetry queue. Returns the runtime plus the queue receiver to be
    /// drained by [`spawn_usage_flusher`].
    pub fn with_hook(
        hook: Arc<dyn SaasExtensionHook>,
        usage_queue_capacity: usize,
    ) -> Result<(Self, mpsc::Receiver<UsageSnapshot>), ContractError> {
        if hook.api_version() != SAAS_HOOK_API_VERSION {
            return Err(ContractError::new(
                ContractErrorCode::UnauthTenant,
                format!(
                    "unsupported SaasExtensionHook api_version={} (expected {SAAS_HOOK_API_VERSION})",
                    hook.api_version()
                ),
            ));
        }
        let (tx, rx) = mpsc::channel(usage_queue_capacity.max(1));
        Ok((
            Self {
                hook: Some(hook),
                usage_tx: Some(tx),
                dropped_usage: Arc::new(AtomicU64::new(0)),
            },
            rx,
        ))
    }

    pub fn is_enabled(&self) -> bool {
        self.hook.is_some()
    }

    pub fn hook_name(&self) -> &'static str {
        self.hook.as_deref().map_or("disabled", |h| h.hook_name())
    }

    pub fn dropped_usage_count(&self) -> u64 {
        self.dropped_usage.load(Ordering::Relaxed)
    }

    /// Assembly / IPC boundary only (never called on the trading hot path).
    ///
    /// Resolves `auth_token` through the hook AND checks `is_tenant_active_in_db`
    /// against the SQL `tenants` table (`status = 'active'`). Fails closed if
    /// the hook is disabled, the token is invalid, or the tenant is missing/frozen.
    pub fn resolve_active_tenant<F>(
        &self,
        auth_token: &str,
        is_tenant_active_in_db: F,
    ) -> Result<TenantId, ContractError>
    where
        F: FnOnce(&TenantId) -> bool,
    {
        let Some(hook) = &self.hook else {
            return Err(ContractError::new(
                ContractErrorCode::HookDisabled,
                "SaaS extension hook is disabled",
            ));
        };
        let tenant_id = hook.resolve_tenant(auth_token)?;
        if !is_tenant_active_in_db(&tenant_id) {
            return Err(ContractError::new(
                ContractErrorCode::TenantNotFound,
                format!(
                    "tenant `{}` not found or not active in SQL tenants registry",
                    tenant_id.as_str()
                ),
            ));
        }
        Ok(tenant_id)
    }

    /// Assembly / periodic async refresh only (never called on the hot path).
    ///
    /// Fails closed if the hook errors, the tenant is inactive, or the returned
    /// entitlement is already expired at `now_ms`.
    pub fn refresh_entitlement(
        &self,
        tenant: &TenantId,
        now_ms: i64,
    ) -> Result<TenantEntitlement, ContractError> {
        let Some(hook) = &self.hook else {
            return Err(ContractError::new(
                ContractErrorCode::HookDisabled,
                "SaaS extension hook is disabled",
            ));
        };
        let ent = hook.entitlement(tenant)?;
        if !ent.active || ent.valid_until_ms <= now_ms {
            return Err(ContractError::new(
                ContractErrorCode::UnauthTenant,
                "tenant entitlement inactive or expired (fail-closed)",
            ));
        }
        Ok(ent)
    }

    /// Non-blocking bounded enqueue for usage telemetry.
    ///
    /// When disabled, this is a zero-cost no-op. When enabled and the bounded
    /// queue is full, drops the snapshot, increments `dropped_usage_count`, and
    /// returns `Err(UsageQueueFull)` without blocking trading.
    pub fn try_emit_usage(&self, snapshot: UsageSnapshot) -> Result<(), ContractError> {
        let Some(tx) = &self.usage_tx else {
            return Ok(());
        };
        match tx.try_send(snapshot) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.dropped_usage.fetch_add(1, Ordering::Relaxed);
                Err(ContractError::new(
                    ContractErrorCode::UsageQueueFull,
                    "bounded SaaS usage queue full; snapshot dropped without blocking",
                ))
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.dropped_usage.fetch_add(1, Ordering::Relaxed);
                Err(ContractError::new(
                    ContractErrorCode::UsageQueueFull,
                    "SaaS usage flusher closed; snapshot dropped",
                ))
            }
        }
    }
}

/// Background task that drains the bounded usage queue and forwards snapshots
/// to `hook.emit_usage` off the trading hot path.
pub fn spawn_usage_flusher(
    hook: Arc<dyn SaasExtensionHook>,
    mut rx: mpsc::Receiver<UsageSnapshot>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(snapshot) = rx.recv().await {
            if let Err(err) = hook.emit_usage(&snapshot) {
                tracing::warn!(
                    tenant_id = snapshot.tenant_id.as_str(),
                    error = %err,
                    "SaaS usage emission degraded"
                );
            }
        }
    })
}

/// Opt-in mock SaaS hook strictly gated to `#[cfg(any(test, feature = "saas-mock"))]`.
#[cfg(any(test, feature = "saas-mock"))]
pub mod mock {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Debug)]
    pub struct LauncherMockSaasHook {
        tokens: HashMap<String, TenantId>,
        entitlements: HashMap<TenantId, TenantEntitlement>,
        emitted: Mutex<Vec<UsageSnapshot>>,
    }

    impl LauncherMockSaasHook {
        pub fn new(
            tokens: HashMap<String, TenantId>,
            entitlements: HashMap<TenantId, TenantEntitlement>,
        ) -> Self {
            Self {
                tokens,
                entitlements,
                emitted: Mutex::new(Vec::new()),
            }
        }

        pub fn emitted(&self) -> Vec<UsageSnapshot> {
            self.emitted.lock().unwrap().clone()
        }
    }

    impl SaasExtensionHook for LauncherMockSaasHook {
        fn hook_name(&self) -> &'static str {
            "launcher-mock"
        }

        fn resolve_tenant(&self, auth_token: &str) -> Result<TenantId, ContractError> {
            self.tokens.get(auth_token).cloned().ok_or_else(|| {
                ContractError::new(ContractErrorCode::UnauthTenant, "unknown auth token")
            })
        }

        fn entitlement(&self, tenant: &TenantId) -> Result<TenantEntitlement, ContractError> {
            self.entitlements.get(tenant).cloned().ok_or_else(|| {
                ContractError::new(ContractErrorCode::TenantNotFound, "tenant not found")
            })
        }

        fn emit_usage(&self, snapshot: &UsageSnapshot) -> Result<(), ContractError> {
            self.emitted.lock().unwrap().push(snapshot.clone());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::tenant::TenantFeatures;
    use mock::LauncherMockSaasHook;
    use std::collections::HashMap;

    #[test]
    fn disabled_runtime_has_zero_dependency_and_fails_closed_on_hook_calls() {
        let rt = SaasRuntime::disabled();
        assert!(!rt.is_enabled());
        assert_eq!(rt.hook_name(), "disabled");
        let tenant = TenantId::parse("acme").unwrap();
        assert_eq!(
            rt.resolve_active_tenant("tok", |_| true).unwrap_err().code,
            ContractErrorCode::HookDisabled
        );
        assert_eq!(
            rt.refresh_entitlement(&tenant, 100).unwrap_err().code,
            ContractErrorCode::HookDisabled
        );
        assert!(
            rt.try_emit_usage(UsageSnapshot {
                tenant_id: tenant,
                window_sec: 60,
                orders_submitted: 1,
                active_accounts: 1,
            })
            .is_ok()
        );
    }

    #[test]
    fn enabled_runtime_enforces_sql_active_check_expiry_and_bounded_drop() {
        let tenant = TenantId::parse("acme").unwrap();
        let mut tokens = HashMap::new();
        tokens.insert("tok-acme".to_string(), tenant.clone());
        let mut ents = HashMap::new();
        ents.insert(
            tenant.clone(),
            TenantEntitlement {
                tenant_id: tenant.clone(),
                active: true,
                max_accounts: 4,
                max_orders_per_min: 120,
                features: TenantFeatures::local_all_enabled(),
                valid_until_ms: 5_000,
            },
        );
        let hook = Arc::new(LauncherMockSaasHook::new(tokens, ents));
        let (rt, _rx) = SaasRuntime::with_hook(hook, 1).unwrap();

        assert!(rt.is_enabled());
        assert_eq!(rt.hook_name(), "launcher-mock");

        // Unknown token fails closed.
        assert_eq!(
            rt.resolve_active_tenant("bad", |_| true).unwrap_err().code,
            ContractErrorCode::UnauthTenant
        );
        // Valid token but tenant absent/frozen in SQL `tenants` table fails closed.
        assert_eq!(
            rt.resolve_active_tenant("tok-acme", |_| false)
                .unwrap_err()
                .code,
            ContractErrorCode::TenantNotFound
        );
        // Active in both hook and SQL passes.
        assert_eq!(
            rt.resolve_active_tenant("tok-acme", |_| true).unwrap(),
            tenant
        );

        // Entitlement succeeds before expiry and fails closed at/after expiry.
        assert!(rt.refresh_entitlement(&tenant, 4_999).is_ok());
        assert_eq!(
            rt.refresh_entitlement(&tenant, 5_000).unwrap_err().code,
            ContractErrorCode::UnauthTenant
        );

        // Bounded queue (cap=1): first succeeds, second drops without blocking.
        let snap = UsageSnapshot {
            tenant_id: tenant,
            window_sec: 60,
            orders_submitted: 3,
            active_accounts: 1,
        };
        assert!(rt.try_emit_usage(snap.clone()).is_ok());
        assert_eq!(
            rt.try_emit_usage(snap).unwrap_err().code,
            ContractErrorCode::UsageQueueFull
        );
        assert_eq!(rt.dropped_usage_count(), 1);
    }
}
