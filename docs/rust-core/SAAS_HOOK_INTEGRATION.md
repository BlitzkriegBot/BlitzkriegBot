# SaaS Extension Hook Integration Guide (RFC-1300 Phase 4)

BlitzkriegBot's open-source kernel (`blitzkrieg-core`) runs standalone in local single-tenant mode with **zero SaaS dependencies** and all risk gates active. Closed-source or hosted SaaS deployments integrate through a frozen, 3-method contract in `core/bk_contract/src/saas.rs` (`SAAS_HOOK_API_VERSION = 1`).

## 1. Boundary & Non-Negotiable Red Lines

- **Contract-only dependency**: External SaaS plugins depend ONLY on `blitzkrieg-bk-contract` (zero I/O, zero core internals).
- **Non-custodial**: Trading private keys and venue API credentials remain strictly bound to `(account_id, venue)` and are never elevated to tenant-level shared secrets.
- **Unbypassable risk gates**: No hook can bypass LossBreaker, position/portfolio limits, account freeze, or global kill switch.
- **Zero hot-path callbacks**: `resolve_tenant` runs only at assembly/IPC boundaries; `entitlement` runs only at assembly or periodic async refresh into a lock-free `TenantContext` snapshot (`ArcSwap`); hot paths never invoke the hook.
- **Fail-closed defaults**: Disabled hook → local `"default"` tenant only. Enabled hook → missing, malformed, unknown, frozen, or expired tenant/entitlement fails closed (`E_UNAUTH_TENANT` / `E_TENANT_SCOPE_MISSING` / `E_TENANT_NOT_FOUND`).

## 2. Implementing `SaasExtensionHook`

Implement the 3 frozen methods on `blitzkrieg_bk_contract::saas::SaasExtensionHook`:

1. `resolve_tenant(&self, auth_token: &str) -> Result<TenantId, ContractError>`
   - Called at the IPC / assembly boundary.
   - `SaasRuntime::resolve_active_tenant` additionally verifies that the returned `TenantId` exists with `status = 'active'` in the SQLite `tenants` table before proceeding.
2. `entitlement(&self, tenant: &TenantId) -> Result<TenantEntitlement, ContractError>`
   - Called at assembly or periodic async refresh.
   - `SaasRuntime::refresh_entitlement` rejects `!active` or `valid_until_ms <= now_ms` (fail-closed).
3. `emit_usage(&self, snapshot: &UsageSnapshot) -> Result<(), ContractError>`
   - Driven asynchronously by `saas_runtime::spawn_usage_flusher` from a bounded channel (`DEFAULT_USAGE_QUEUE_CAPACITY = 256`).
   - When the queue is full, `try_emit_usage` drops the snapshot, increments `dropped_usage_count`, and returns `E_USAGE_QUEUE_FULL` without ever blocking trading.

## 3. Composition Root Wiring (`core/blitzkrieg_launcher`)

- Default OSS boot uses `SaasRuntime::disabled()` (no hook wired).
- Hosted builds assemble `SaasRuntime::with_hook(Arc::new(my_hook), DEFAULT_USAGE_QUEUE_CAPACITY)` in `blitzkrieg_launcher` and spawn `spawn_usage_flusher`.
- `LauncherMockSaasHook` is strictly gated behind `#[cfg(any(test, feature = "saas-mock"))]` and is never compiled into default release binaries.
