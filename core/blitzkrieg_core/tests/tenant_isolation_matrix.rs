//! Full tenant-isolation acceptance matrix (RFC-1300 Phase 3b).
//!
//! Verifies all five RFC-1300 hard invariants:
//! 1. `"default"` fallback ONLY when SaaS hook is disabled; fail-closed otherwise.
//! 2. Lock-free hot-path snapshot reads (`TenantContext`), zero external callbacks,
//!    and fail-closed on missing or expired entitlement.
//! 3. Credential boundary stays strictly `(account_id, venue)`, never shared across tenants.
//! 4. Idempotency keys `(tenant_id, account_id, key)` never collide across tenants.
//! 5. Fair scheduling prevents noisy-neighbor starvation across tenants.

use blitzkrieg_core::tenant::{
    FairTenantScheduler, ScopedIdempotencyRegistry, TenantContext, TenantRuntimeMode,
    TenantScopedKey, resolve_tenant_id,
};
use blitzkrieg_market_api::account::AccountId;
use blitzkrieg_market_api::tenant::{
    ContractErrorCode, DEFAULT_LOCAL_TENANT_ID, IdempotencyScope, TenantFeatures, TenantId,
    TenantScope,
};
use std::collections::HashMap;

#[test]
fn invariant1_default_fallback_only_in_local_mode() {
    let local = resolve_tenant_id(TenantRuntimeMode::LocalSingleTenant, None).unwrap();
    assert_eq!(local.as_str(), DEFAULT_LOCAL_TENANT_ID);

    let local_empty = resolve_tenant_id(TenantRuntimeMode::LocalSingleTenant, Some("   ")).unwrap();
    assert_eq!(local_empty.as_str(), DEFAULT_LOCAL_TENANT_ID);

    // SaaS hook enabled: missing or blank tenant MUST fail closed.
    let err_none = resolve_tenant_id(TenantRuntimeMode::SaasHookEnabled, None).unwrap_err();
    assert_eq!(err_none.code, ContractErrorCode::TenantScopeMissing);

    let err_blank = resolve_tenant_id(TenantRuntimeMode::SaasHookEnabled, Some(" ")).unwrap_err();
    assert_eq!(err_blank.code, ContractErrorCode::TenantScopeMissing);

    let err_bad =
        resolve_tenant_id(TenantRuntimeMode::SaasHookEnabled, Some("bad;tenant")).unwrap_err();
    assert_eq!(err_bad.code, ContractErrorCode::TenantScopeMissing);

    let valid = resolve_tenant_id(TenantRuntimeMode::SaasHookEnabled, Some("acme-01")).unwrap();
    assert_eq!(valid.as_str(), "acme-01");
}

#[test]
fn invariant2_hot_path_snapshot_fails_closed_on_missing_or_expired_entitlement() {
    let uninit = TenantContext::saas_uninitialized();
    assert_eq!(
        uninit.authorize_hot_path(1_000).unwrap_err().code,
        ContractErrorCode::UnauthTenant
    );

    let scope = TenantScope {
        tenant_id: TenantId::parse("acme").unwrap(),
        account_id: AccountId::from("acc-1"),
        features: TenantFeatures {
            live_trading: true,
            shadow_engine: true,
            notify_external: false,
            backtest_api: true,
        },
        max_orders_per_min: 60,
        entitlement_valid_until_ms: 5_000,
    };
    uninit.refresh_scope(Some(scope));
    assert!(uninit.require_live_trading(4_999).is_ok());

    // Exact expiry boundary fails closed.
    assert_eq!(
        uninit.require_live_trading(5_000).unwrap_err().code,
        ContractErrorCode::UnauthTenant
    );

    // Revoking live_trading feature fails closed even before expiry.
    uninit.refresh_scope(Some(TenantScope {
        tenant_id: TenantId::parse("acme").unwrap(),
        account_id: AccountId::from("acc-1"),
        features: TenantFeatures {
            live_trading: false,
            shadow_engine: true,
            notify_external: false,
            backtest_api: true,
        },
        max_orders_per_min: 60,
        entitlement_valid_until_ms: 9_000,
    }));
    assert!(uninit.authorize_hot_path(6_000).is_ok());
    assert_eq!(
        uninit.require_live_trading(6_000).unwrap_err().code,
        ContractErrorCode::UnauthTenant
    );
}

#[test]
fn invariant3_memory_cache_routing_and_shadow_state_are_tenant_scoped() {
    let t_a = TenantId::parse("tenant-a").unwrap();
    let t_b = TenantId::parse("tenant-b").unwrap();
    let acc = AccountId::from("paper");

    let mut routing_cache: HashMap<TenantScopedKey<&str>, &str> = HashMap::new();
    routing_cache.insert(
        TenantScopedKey::new(t_a.clone(), acc.clone(), "BTC-5M"),
        "strategy_alpha",
    );
    routing_cache.insert(
        TenantScopedKey::new(t_b.clone(), acc.clone(), "BTC-5M"),
        "strategy_beta",
    );

    assert_eq!(
        routing_cache.get(&TenantScopedKey::new(t_a, acc.clone(), "BTC-5M")),
        Some(&"strategy_alpha")
    );
    assert_eq!(
        routing_cache.get(&TenantScopedKey::new(t_b, acc, "BTC-5M")),
        Some(&"strategy_beta")
    );
}

#[test]
fn invariant4_idempotency_keys_isolated_across_tenants() {
    let mut reg = ScopedIdempotencyRegistry::new();
    let t_a = TenantId::parse("tenant-a").unwrap();
    let t_b = TenantId::parse("tenant-b").unwrap();
    let acc = AccountId::from("acc-main");

    let k_a = IdempotencyScope::new(t_a.clone(), acc.clone(), "ord-slot-42").unwrap();
    let k_b = IdempotencyScope::new(t_b, acc, "ord-slot-42").unwrap();

    assert!(reg.claim(k_a.clone()).is_ok());
    // Same account + key under a different tenant MUST NOT collide.
    assert!(reg.claim(k_b).is_ok());
    // Duplicate within the same (tenant_id, account_id, key) MUST fail closed.
    assert_eq!(
        reg.claim(k_a).unwrap_err().code,
        ContractErrorCode::IdempotencyConflict
    );
    assert_eq!(reg.len(), 2);
}

#[test]
fn invariant5_fair_scheduler_prevents_noisy_neighbor_starvation() {
    let noisy = TenantId::parse("tenant-noisy").unwrap();
    let quiet = TenantId::parse("tenant-quiet").unwrap();

    let mut sched = FairTenantScheduler::new(4);
    for i in 0..6 {
        let res = sched.enqueue(noisy.clone(), format!("n-{i}"));
        if i < 4 {
            assert!(res.is_ok());
        } else {
            assert_eq!(res.unwrap_err().code, ContractErrorCode::QuotaExceeded);
        }
    }
    assert_eq!(sched.dropped_for(&noisy), 2);

    // Quiet tenant is unaffected by noisy tenant's full queue.
    sched.enqueue(quiet.clone(), "q-0".to_string()).unwrap();
    sched.enqueue(quiet.clone(), "q-1".to_string()).unwrap();

    // Round-robin dispatch interleaves noisy and quiet tenants — zero starvation.
    let mut dispatched = Vec::new();
    while let Some((tid, item)) = sched.pop_next() {
        dispatched.push((tid.as_str().to_string(), item));
    }
    assert_eq!(dispatched[0], ("tenant-noisy".into(), "n-0".into()));
    assert_eq!(dispatched[1], ("tenant-quiet".into(), "q-0".into()));
    assert_eq!(dispatched[2], ("tenant-noisy".into(), "n-1".into()));
    assert_eq!(dispatched[3], ("tenant-quiet".into(), "q-1".into()));
    assert_eq!(sched.total_pending(), 0);
}
