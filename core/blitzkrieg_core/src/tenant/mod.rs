//! Multi-tenant runtime isolation layer (RFC-1300 Phase 3b).
//!
//! Enforces the five RFC-1300 hard invariants:
//! 1. `"default"` fallback is permitted ONLY in [`TenantRuntimeMode::LocalSingleTenant`].
//!    When [`TenantRuntimeMode::SaasHookEnabled`] is active, empty/invalid/unknown
//!    `tenant_id` fails closed with `ContractErrorCode::TenantScopeMissing` / `UnauthTenant`.
//! 2. Hot-path checks read a lock-free [`ArcSwap`] snapshot (`TenantScope`) with
//!    zero external hook callbacks and zero global locks; expired or missing
//!    entitlements fail closed.
//! 3. Credentials remain strictly bound to `(account_id, venue)` — never elevated
//!    to tenant-wide shared secrets.
//! 4. Idempotency keys are strictly scoped to `(tenant_id, account_id, key)` via
//!    [`ScopedIdempotencyRegistry`].
//! 5. Background / multi-tenant work is dispatched through [`FairTenantScheduler`]
//!    (round-robin with bounded per-tenant queues) so no noisy tenant can starve peers.

use arc_swap::ArcSwap;
use blitzkrieg_market_api::account::AccountId;
use blitzkrieg_market_api::tenant::{
    ContractError, ContractErrorCode, IdempotencyScope, TenantFeatures, TenantId, TenantScope,
    default_local_tenant_id,
};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

/// Whether the process runs in local OSS single-tenant mode or SaaS hook mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TenantRuntimeMode {
    /// Open-source local mode (SaaS hook disabled): `"default"` fallback allowed.
    LocalSingleTenant,
    /// SaaS hook enabled: every request MUST carry a valid, active tenant scope.
    SaasHookEnabled,
}

/// Resolve a raw `tenant_id` according to RFC-1300 Invariant 1.
///
/// - In `LocalSingleTenant` mode, `None` or empty string falls back to `"default"`.
/// - In `SaasHookEnabled` mode, `None`, empty, or malformed input fails closed.
pub fn resolve_tenant_id(
    mode: TenantRuntimeMode,
    raw: Option<&str>,
) -> Result<TenantId, ContractError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => TenantId::parse(s),
        None => match mode {
            TenantRuntimeMode::LocalSingleTenant => Ok(default_local_tenant_id()),
            TenantRuntimeMode::SaasHookEnabled => Err(ContractError::new(
                ContractErrorCode::TenantScopeMissing,
                "tenant_id is required when SaaS hook is enabled (fail-closed)",
            )),
        },
    }
}

/// Lock-free hot-path tenant context backed by [`ArcSwap`].
///
/// Assembly or background refresh swaps in a new `Arc<TenantScope>`; the
/// trading hot path calls [`TenantContext::authorize_hot_path`] which performs
/// a single atomic load and integer comparison — zero locks, zero allocations,
/// zero external hook callbacks.
#[derive(Debug)]
pub struct TenantContext {
    mode: TenantRuntimeMode,
    scope: ArcSwap<Option<TenantScope>>,
}

impl TenantContext {
    /// Construct a local single-tenant context with all features enabled and a
    /// far-future local entitlement horizon.
    pub fn local_default(account_id: AccountId) -> Self {
        let scope = TenantScope {
            tenant_id: default_local_tenant_id(),
            account_id,
            features: TenantFeatures::local_all_enabled(),
            max_orders_per_min: u32::MAX,
            entitlement_valid_until_ms: i64::MAX,
        };
        Self {
            mode: TenantRuntimeMode::LocalSingleTenant,
            scope: ArcSwap::from_pointee(Some(scope)),
        }
    }

    /// Construct a SaaS-mode context. Starts fail-closed (`None`) until an
    /// assembly or async refresh installs a verified [`TenantScope`].
    pub fn saas_uninitialized() -> Self {
        Self {
            mode: TenantRuntimeMode::SaasHookEnabled,
            scope: ArcSwap::from_pointee(None),
        }
    }

    /// Construct a SaaS-mode context with an initial verified [`TenantScope`].
    pub fn saas_with_scope(scope: TenantScope) -> Self {
        Self {
            mode: TenantRuntimeMode::SaasHookEnabled,
            scope: ArcSwap::from_pointee(Some(scope)),
        }
    }

    pub fn mode(&self) -> TenantRuntimeMode {
        self.mode
    }

    /// Atomically replace the active snapshot (called only by assembly or
    /// periodic background refresh, never on the hot path).
    pub fn refresh_scope(&self, next: Option<TenantScope>) {
        self.scope.store(Arc::new(next));
    }

    /// Lock-free snapshot read for hot-path trading / routing / risk checks.
    ///
    /// Fails closed if the snapshot is missing or expired at `now_ms`.
    #[inline]
    pub fn authorize_hot_path(&self, now_ms: i64) -> Result<TenantScope, ContractError> {
        let guard = self.scope.load();
        let Some(scope) = guard.as_ref().as_ref() else {
            return Err(ContractError::new(
                ContractErrorCode::UnauthTenant,
                "tenant entitlement snapshot missing (fail-closed)",
            ));
        };
        if !scope.is_entitlement_valid(now_ms) {
            return Err(ContractError::new(
                ContractErrorCode::UnauthTenant,
                "tenant entitlement snapshot expired (fail-closed)",
            ));
        }
        Ok(scope.clone())
    }

    /// Check whether a specific live-trading action is permitted at `now_ms`.
    #[inline]
    pub fn require_live_trading(&self, now_ms: i64) -> Result<TenantScope, ContractError> {
        let scope = self.authorize_hot_path(now_ms)?;
        if !scope.features.live_trading {
            return Err(ContractError::new(
                ContractErrorCode::UnauthTenant,
                "tenant entitlement does not permit live_trading",
            ));
        }
        Ok(scope)
    }
}

/// Memory-layer composite key guaranteeing tenant-isolated caches, routing
/// state, shadow engines, and notification debounce windows.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TenantScopedKey<K> {
    pub tenant_id: TenantId,
    pub account_id: AccountId,
    pub inner: K,
}

impl<K> TenantScopedKey<K> {
    pub fn new(tenant_id: TenantId, account_id: AccountId, inner: K) -> Self {
        Self {
            tenant_id,
            account_id,
            inner,
        }
    }
}

/// Bounded in-memory idempotency registry strictly keyed by `(tenant_id, account_id, key)`.
///
/// Guarantees that identical `(account_id, key)` pairs from two distinct tenants
/// never collide, while duplicates within the same `(tenant_id, account_id, key)`
/// are rejected with `ContractErrorCode::IdempotencyConflict`.
#[derive(Debug, Default)]
pub struct ScopedIdempotencyRegistry {
    seen: HashSet<IdempotencyScope>,
}

impl ScopedIdempotencyRegistry {
    pub fn new() -> Self {
        Self {
            seen: HashSet::new(),
        }
    }

    /// Claim `(tenant_id, account_id, key)`. Returns `Ok(())` on first claim
    /// and `Err(IdempotencyConflict)` on duplicate within the same scope.
    pub fn claim(&mut self, scope: IdempotencyScope) -> Result<(), ContractError> {
        if !self.seen.insert(scope) {
            return Err(ContractError::new(
                ContractErrorCode::IdempotencyConflict,
                "duplicate idempotency key within (tenant_id, account_id, key)",
            ));
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

/// Round-robin fair scheduler with per-tenant bounded queues.
///
/// Prevents a high-volume tenant from starving quieter tenants in background
/// workers (telemetry, audit flush, backtest queue, notification dispatch).
#[derive(Debug)]
pub struct FairTenantScheduler<T> {
    per_tenant_cap: usize,
    queues: BTreeMap<TenantId, VecDeque<T>>,
    order: VecDeque<TenantId>,
    dropped_counts: HashMap<TenantId, u64>,
}

impl<T> FairTenantScheduler<T> {
    pub fn new(per_tenant_cap: usize) -> Self {
        Self {
            per_tenant_cap: per_tenant_cap.max(1),
            queues: BTreeMap::new(),
            order: VecDeque::new(),
            dropped_counts: HashMap::new(),
        }
    }

    /// Enqueue an item for `tenant_id`. Drops (returning `Err(QuotaExceeded)`)
    /// if that tenant's bounded queue is already full, without affecting peers.
    pub fn enqueue(&mut self, tenant_id: TenantId, item: T) -> Result<(), ContractError> {
        let q = self.queues.entry(tenant_id.clone()).or_default();
        if q.len() >= self.per_tenant_cap {
            *self.dropped_counts.entry(tenant_id).or_insert(0) += 1;
            return Err(ContractError::new(
                ContractErrorCode::QuotaExceeded,
                "per-tenant fair-scheduler queue full",
            ));
        }
        let was_empty = q.is_empty();
        q.push_back(item);
        if was_empty {
            self.order.push_back(tenant_id);
        }
        Ok(())
    }

    /// Pop the next item in strict round-robin order across active tenants.
    pub fn pop_next(&mut self) -> Option<(TenantId, T)> {
        while let Some(tenant_id) = self.order.pop_front() {
            if let Some(q) = self.queues.get_mut(&tenant_id)
                && let Some(item) = q.pop_front()
            {
                if !q.is_empty() {
                    self.order.push_back(tenant_id.clone());
                }
                return Some((tenant_id, item));
            }
        }
        None
    }

    pub fn dropped_for(&self, tenant_id: &TenantId) -> u64 {
        self.dropped_counts.get(tenant_id).copied().unwrap_or(0)
    }

    pub fn total_pending(&self) -> usize {
        self.queues.values().map(VecDeque::len).sum()
    }
}
