//! Lock-free `ArcSwap` read cache for high-frequency read-only IPC endpoints.
//!
//! WebUI SSE ticks and TUI polls repeatedly invoke `core.ready`, `engine.books`,
//! `engine.round`, and unfiltered `engine.stats`. Caching immutable boot facts
//! (`core.ready`) permanently and read-only snapshots under a short TTL avoids
//! hammering `Core`'s global mutex while trading hot paths are active.
//!
//! Direct in-process unit tests use `ReadCache::disabled()` (TTL = 0) so every
//! `handle_line` call observes immediate synchronous mutations with zero lag.

use crate::model::Mode;
use arc_swap::ArcSwapOption;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Immutable boot identity served by `core.ready` without locking `Core`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReadyMeta {
    pub mode: Mode,
    pub started_at_ms: i64,
}

#[derive(Debug, Clone)]
struct TimedJson {
    updated_at_ms: i64,
    value: Value,
}

/// Cap on per-account cached `engine.stats` entries so 7x24 runs stay bounded.
const ACCOUNT_STATS_CACHE_CAP: usize = 32;

/// Lock-free read cache shared across all IPC sessions of a server instance.
pub(crate) struct ReadCache {
    ttl_ms: i64,
    ready: ArcSwapOption<ReadyMeta>,
    engine_books: ArcSwapOption<TimedJson>,
    engine_round: ArcSwapOption<TimedJson>,
    engine_stats: ArcSwapOption<TimedJson>,
    engine_stats_by_account: Mutex<HashMap<String, TimedJson>>,
    ledger_balance: ArcSwapOption<TimedJson>,
    positions_list: ArcSwapOption<TimedJson>,
    order_list: ArcSwapOption<TimedJson>,
    trades_history: ArcSwapOption<TimedJson>,
    trades_summary: ArcSwapOption<TimedJson>,
    strategy_list: ArcSwapOption<TimedJson>,
    extension_list: ArcSwapOption<TimedJson>,
    market_list: ArcSwapOption<TimedJson>,
    se_status: ArcSwapOption<TimedJson>,
    se_proposals: ArcSwapOption<TimedJson>,
    risk_limits: ArcSwapOption<TimedJson>,
    risk_soul_status: ArcSwapOption<TimedJson>,
    risk_rejections: ArcSwapOption<TimedJson>,
    auto_route_status: ArcSwapOption<TimedJson>,
    graveyard_status: ArcSwapOption<TimedJson>,
    quant_telemetry: ArcSwapOption<TimedJson>,
    order_flow_snapshot: ArcSwapOption<TimedJson>,
    hedge_status: ArcSwapOption<TimedJson>,
    arb_status: ArcSwapOption<TimedJson>,
    slow_mm_status: ArcSwapOption<TimedJson>,
    notify_status: ArcSwapOption<TimedJson>,
    hits: AtomicU64,
    misses: AtomicU64,
}

/// Identifies a single lock-free cache slot in [`ReadCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheSlot {
    LedgerBalance,
    PositionsList,
    OrderList,
    TradesHistory,
    TradesSummary,
    StrategyList,
    ExtensionList,
    MarketList,
    SeStatus,
    SeProposals,
    RiskLimits,
    RiskSoulStatus,
    RiskRejections,
    AutoRouteStatus,
    GraveyardStatus,
    QuantTelemetry,
    OrderFlowSnapshot,
    HedgeStatus,
    ArbStatus,
    SlowMmStatus,
    NotifyStatus,
}

/// Max TTL (ms) for fast-changing live trading state (`balance`, `positions`,
/// `orders`) so multi-core reads stay lock-free without showing stale fills.
const TRADING_STATE_MAX_TTL_MS: i64 = 1_000;

impl ReadCache {
    /// Production cache: `core.ready` is lock-free forever, and heavy read-only
    /// engine/panel snapshots coalesce across concurrent sessions within `ttl_ms`.
    pub(crate) fn with_ttl_ms(ttl_ms: i64) -> Self {
        Self {
            ttl_ms: ttl_ms.max(0),
            ready: ArcSwapOption::empty(),
            engine_books: ArcSwapOption::empty(),
            engine_round: ArcSwapOption::empty(),
            engine_stats: ArcSwapOption::empty(),
            engine_stats_by_account: Mutex::new(HashMap::new()),
            ledger_balance: ArcSwapOption::empty(),
            positions_list: ArcSwapOption::empty(),
            order_list: ArcSwapOption::empty(),
            trades_history: ArcSwapOption::empty(),
            trades_summary: ArcSwapOption::empty(),
            strategy_list: ArcSwapOption::empty(),
            extension_list: ArcSwapOption::empty(),
            market_list: ArcSwapOption::empty(),
            se_status: ArcSwapOption::empty(),
            se_proposals: ArcSwapOption::empty(),
            risk_limits: ArcSwapOption::empty(),
            risk_soul_status: ArcSwapOption::empty(),
            risk_rejections: ArcSwapOption::empty(),
            auto_route_status: ArcSwapOption::empty(),
            graveyard_status: ArcSwapOption::empty(),
            quant_telemetry: ArcSwapOption::empty(),
            order_flow_snapshot: ArcSwapOption::empty(),
            hedge_status: ArcSwapOption::empty(),
            arb_status: ArcSwapOption::empty(),
            slow_mm_status: ArcSwapOption::empty(),
            notify_status: ArcSwapOption::empty(),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// Lock-free `(hits, misses)` counters surfaced in `engine.stats.fastPath`.
    pub(crate) fn counters(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }

    /// Disabled cache (TTL = 0) for direct `handle_line` tests that expect
    /// immediate read-after-write visibility without a server loop.
    pub(crate) fn disabled() -> Self {
        Self::with_ttl_ms(0)
    }

    pub(crate) fn set_ready_meta(&self, meta: ReadyMeta) {
        self.ready.store(Some(Arc::new(meta)));
    }

    pub(crate) fn ready_meta(&self) -> Option<ReadyMeta> {
        self.ready.load().as_deref().copied()
    }

    pub(crate) fn get_books(&self, now_ms: i64) -> Option<Value> {
        self.get_fresh(&self.engine_books, now_ms)
    }

    pub(crate) fn put_books(&self, now_ms: i64, value: Value) {
        self.put_slot(&self.engine_books, now_ms, value);
    }

    pub(crate) fn get_round(&self, now_ms: i64) -> Option<Value> {
        self.get_fresh(&self.engine_round, now_ms)
    }

    pub(crate) fn put_round(&self, now_ms: i64, value: Value) {
        self.put_slot(&self.engine_round, now_ms, value);
    }

    pub(crate) fn get_stats(&self, now_ms: i64) -> Option<Value> {
        self.get_fresh(&self.engine_stats, now_ms)
    }

    pub(crate) fn put_stats(&self, now_ms: i64, value: Value) {
        self.put_slot(&self.engine_stats, now_ms, value);
    }

    pub(crate) fn get_stats_for_account(&self, account: &str, now_ms: i64) -> Option<Value> {
        if self.ttl_ms <= 0 {
            return None;
        }
        let guard = self
            .engine_stats_by_account
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = match guard.get(account) {
            Some(e) => e,
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        };
        if now_ms.saturating_sub(entry.updated_at_ms) < self.ttl_ms {
            self.hits.fetch_add(1, Ordering::Relaxed);
            Some(entry.value.clone())
        } else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            None
        }
    }

    pub(crate) fn put_stats_for_account(&self, account: &str, now_ms: i64, value: Value) {
        if self.ttl_ms <= 0 {
            return;
        }
        let mut guard = self
            .engine_stats_by_account
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.len() >= ACCOUNT_STATS_CACHE_CAP && !guard.contains_key(account) {
            guard.clear();
        }
        guard.insert(
            account.to_string(),
            TimedJson {
                updated_at_ms: now_ms,
                value,
            },
        );
    }

    pub(crate) fn get(&self, slot: CacheSlot, now_ms: i64) -> Option<Value> {
        let ttl = match slot {
            CacheSlot::LedgerBalance | CacheSlot::PositionsList | CacheSlot::OrderList => {
                self.ttl_ms.min(TRADING_STATE_MAX_TTL_MS)
            }
            _ => self.ttl_ms,
        };
        self.get_fresh_with_ttl(self.slot_ref(slot), now_ms, ttl)
    }

    pub(crate) fn put(&self, slot: CacheSlot, now_ms: i64, value: Value) {
        self.put_slot(self.slot_ref(slot), now_ms, value);
    }

    /// Clear all timed read-cache slots after any mutating RPC succeeds so
    /// subsequent reads observe writes immediately.
    pub(crate) fn invalidate_all(&self) {
        self.engine_books.store(None);
        self.engine_round.store(None);
        self.engine_stats.store(None);
        self.engine_stats_by_account
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.ledger_balance.store(None);
        self.positions_list.store(None);
        self.order_list.store(None);
        self.trades_history.store(None);
        self.trades_summary.store(None);
        self.strategy_list.store(None);
        self.extension_list.store(None);
        self.market_list.store(None);
        self.se_status.store(None);
        self.se_proposals.store(None);
        self.risk_limits.store(None);
        self.risk_soul_status.store(None);
        self.risk_rejections.store(None);
        self.auto_route_status.store(None);
        self.graveyard_status.store(None);
        self.quant_telemetry.store(None);
        self.order_flow_snapshot.store(None);
        self.hedge_status.store(None);
        self.arb_status.store(None);
        self.slow_mm_status.store(None);
        self.notify_status.store(None);
    }

    fn slot_ref(&self, slot: CacheSlot) -> &ArcSwapOption<TimedJson> {
        match slot {
            CacheSlot::LedgerBalance => &self.ledger_balance,
            CacheSlot::PositionsList => &self.positions_list,
            CacheSlot::OrderList => &self.order_list,
            CacheSlot::TradesHistory => &self.trades_history,
            CacheSlot::TradesSummary => &self.trades_summary,
            CacheSlot::StrategyList => &self.strategy_list,
            CacheSlot::ExtensionList => &self.extension_list,
            CacheSlot::MarketList => &self.market_list,
            CacheSlot::SeStatus => &self.se_status,
            CacheSlot::SeProposals => &self.se_proposals,
            CacheSlot::RiskLimits => &self.risk_limits,
            CacheSlot::RiskSoulStatus => &self.risk_soul_status,
            CacheSlot::RiskRejections => &self.risk_rejections,
            CacheSlot::AutoRouteStatus => &self.auto_route_status,
            CacheSlot::GraveyardStatus => &self.graveyard_status,
            CacheSlot::QuantTelemetry => &self.quant_telemetry,
            CacheSlot::OrderFlowSnapshot => &self.order_flow_snapshot,
            CacheSlot::HedgeStatus => &self.hedge_status,
            CacheSlot::ArbStatus => &self.arb_status,
            CacheSlot::SlowMmStatus => &self.slow_mm_status,
            CacheSlot::NotifyStatus => &self.notify_status,
        }
    }

    fn put_slot(&self, slot: &ArcSwapOption<TimedJson>, now_ms: i64, value: Value) {
        if self.ttl_ms > 0 {
            slot.store(Some(Arc::new(TimedJson {
                updated_at_ms: now_ms,
                value,
            })));
        }
    }

    fn get_fresh(&self, slot: &ArcSwapOption<TimedJson>, now_ms: i64) -> Option<Value> {
        self.get_fresh_with_ttl(slot, now_ms, self.ttl_ms)
    }

    fn get_fresh_with_ttl(
        &self,
        slot: &ArcSwapOption<TimedJson>,
        now_ms: i64,
        ttl_ms: i64,
    ) -> Option<Value> {
        if ttl_ms <= 0 {
            return None;
        }
        let guard = slot.load();
        let Some(entry) = guard.as_deref() else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        if now_ms.saturating_sub(entry.updated_at_ms) < ttl_ms {
            self.hits.fetch_add(1, Ordering::Relaxed);
            Some(entry.value.clone())
        } else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_honors_ttl_and_disabled_mode() {
        let disabled = ReadCache::disabled();
        disabled.put_books(1000, serde_json::json!([{"asset": "BTC"}]));
        assert!(disabled.get_books(1000).is_none());

        let cache = ReadCache::with_ttl_ms(100);
        cache.set_ready_meta(ReadyMeta {
            mode: Mode::Live,
            started_at_ms: 42,
        });
        assert_eq!(
            cache.ready_meta(),
            Some(ReadyMeta {
                mode: Mode::Live,
                started_at_ms: 42
            })
        );

        cache.put_books(1000, serde_json::json!([{"asset": "BTC"}]));
        assert!(cache.get_books(1050).is_some());
        assert!(cache.get_books(1100).is_none());

        cache.put(CacheSlot::StrategyList, 1000, serde_json::json!({"ok": 1}));
        assert!(cache.get(CacheSlot::StrategyList, 1050).is_some());
        cache.put_stats_for_account("acct-a", 1000, serde_json::json!({"a": 1}));
        cache.put_stats_for_account("acct-b", 1000, serde_json::json!({"b": 2}));
        assert_eq!(
            cache.get_stats_for_account("acct-a", 1050),
            Some(serde_json::json!({"a": 1}))
        );
        assert_eq!(
            cache.get_stats_for_account("acct-b", 1050),
            Some(serde_json::json!({"b": 2}))
        );
        assert!(cache.get_stats_for_account("acct-a", 1100).is_none());
        cache.invalidate_all();
        assert!(cache.get(CacheSlot::StrategyList, 1050).is_none());
        assert!(cache.get_stats_for_account("acct-a", 1050).is_none());

        // Control-plane offload slots & hit/miss counters.
        cache.put(
            CacheSlot::AutoRouteStatus,
            2000,
            serde_json::json!({"ok": true}),
        );
        assert!(cache.get(CacheSlot::AutoRouteStatus, 2050).is_some());
        assert!(cache.get(CacheSlot::AutoRouteStatus, 2200).is_none());
        let (hits, misses) = cache.counters();
        assert!(hits >= 5, "expected hits >= 5, got {hits}");
        assert!(misses >= 5, "expected misses >= 5, got {misses}");
    }
}
