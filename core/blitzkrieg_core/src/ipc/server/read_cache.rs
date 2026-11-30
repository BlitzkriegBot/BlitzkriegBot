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
use std::sync::Arc;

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

/// Lock-free read cache shared across all IPC sessions of a server instance.
pub(crate) struct ReadCache {
    ttl_ms: i64,
    ready: ArcSwapOption<ReadyMeta>,
    engine_books: ArcSwapOption<TimedJson>,
    engine_round: ArcSwapOption<TimedJson>,
    engine_stats: ArcSwapOption<TimedJson>,
}

impl ReadCache {
    /// Production cache: `core.ready` is lock-free forever, and heavy read-only
    /// engine snapshots coalesce across concurrent sessions within `ttl_ms`.
    pub(crate) fn with_ttl_ms(ttl_ms: i64) -> Self {
        Self {
            ttl_ms: ttl_ms.max(0),
            ready: ArcSwapOption::empty(),
            engine_books: ArcSwapOption::empty(),
            engine_round: ArcSwapOption::empty(),
            engine_stats: ArcSwapOption::empty(),
        }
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
        if self.ttl_ms > 0 {
            self.engine_books.store(Some(Arc::new(TimedJson {
                updated_at_ms: now_ms,
                value,
            })));
        }
    }

    pub(crate) fn get_round(&self, now_ms: i64) -> Option<Value> {
        self.get_fresh(&self.engine_round, now_ms)
    }

    pub(crate) fn put_round(&self, now_ms: i64, value: Value) {
        if self.ttl_ms > 0 {
            self.engine_round.store(Some(Arc::new(TimedJson {
                updated_at_ms: now_ms,
                value,
            })));
        }
    }

    pub(crate) fn get_stats(&self, now_ms: i64) -> Option<Value> {
        self.get_fresh(&self.engine_stats, now_ms)
    }

    pub(crate) fn put_stats(&self, now_ms: i64, value: Value) {
        if self.ttl_ms > 0 {
            self.engine_stats.store(Some(Arc::new(TimedJson {
                updated_at_ms: now_ms,
                value,
            })));
        }
    }

    fn get_fresh(&self, slot: &ArcSwapOption<TimedJson>, now_ms: i64) -> Option<Value> {
        if self.ttl_ms <= 0 {
            return None;
        }
        let guard = slot.load();
        let entry = guard.as_deref()?;
        if now_ms.saturating_sub(entry.updated_at_ms) < self.ttl_ms {
            Some(entry.value.clone())
        } else {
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
    }
}
