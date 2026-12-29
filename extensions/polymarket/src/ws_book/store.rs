//! Local orderbook deduplication, micro-batch coalescing, and stale-lag
//! tracking for the Polymarket CLOB market WebSocket.

use crate::feed::BatchBook;
use polymarket_client_sdk_v2::clob::types::Side as SdkSide;
use polymarket_client_sdk_v2::clob::ws::types::response::{BookUpdate, PriceChange};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

pub(crate) const MAX_WS_VENUE_LAG_MS: i64 = 5_000;
pub(crate) const STALE_WARN_LOG_INTERVAL: Duration = Duration::from_secs(10);
/// Demote `ws_healthy` to `false` (restoring 250 ms REST fallback immediately)
/// once stale frames persist without any fresh frame for this long.
pub(crate) const WS_STALE_DEMOTE_AFTER: Duration = Duration::from_millis(500);
/// Force-disconnect and rebuild the SDK WS client once stale frames persist
/// without any fresh frame for this long, flushing the backed-up SDK buffer.
pub(crate) const WS_STALE_RECONNECT_AFTER: Duration = Duration::from_secs(3);

/// Drop stale WS book/price frames whose venue timestamp lags the calibrated
/// local clock by more than [`MAX_WS_VENUE_LAG_MS`]. Uncalibrated clocks or
/// zero/synthetic timestamps pass through unchanged.
pub(crate) fn is_ws_venue_stale(venue_ts_ms: i64, local_now_ms: i64) -> bool {
    if venue_ts_ms <= 0 {
        return false;
    }
    let Some(offset_ms) = crate::clock_guard::CLOCK_GUARD.last_offset_ms() else {
        return false;
    };
    let lag_ms = (local_now_ms - venue_ts_ms) - offset_ms;
    lag_ms > MAX_WS_VENUE_LAG_MS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StaleAction {
    Continue,
    DemoteHealth,
    Reconnect,
}

/// Tracks sustained stale-frame bursts where `is_ws_venue_stale` drops every
/// frame and no fresh frame arrives. Prevents fake-healthy WS deadlocks where
/// backed-up stale frames keep resetting `last_rx` while `batches_emitted=0`.
#[derive(Debug, Default)]
pub(crate) struct StaleLagTracker {
    stale_since: Option<Instant>,
    dropped_since_fresh: u64,
}

impl StaleLagTracker {
    pub(crate) fn on_fresh(&mut self) {
        self.stale_since = None;
        self.dropped_since_fresh = 0;
    }

    pub(crate) fn on_stale(&mut self, now: Instant) -> StaleAction {
        self.dropped_since_fresh += 1;
        let since = *self.stale_since.get_or_insert(now);
        let elapsed = now.saturating_duration_since(since);
        if elapsed >= WS_STALE_RECONNECT_AFTER {
            StaleAction::Reconnect
        } else if elapsed >= WS_STALE_DEMOTE_AFTER {
            StaleAction::DemoteHealth
        } else {
            StaleAction::Continue
        }
    }

    pub(crate) fn dropped_since_fresh(&self) -> u64 {
        self.dropped_since_fresh
    }
}

/// Per-token latest-wins micro-batch buffer for coalescing high-frequency WS
/// orderbook updates within a short fixed window.
#[derive(Debug, Default)]
pub(crate) struct CoalescedBatch {
    pending: HashMap<String, BatchBook>,
    order: Vec<String>,
    last_ts_ms: i64,
}

impl CoalescedBatch {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push(&mut self, book: BatchBook, ts_ms: i64) {
        let token_id = book.token_id.clone();
        if let Some(existing) = self.pending.get_mut(&token_id) {
            let incoming_stale = match (
                existing.source_ts_ms.filter(|&t| t > 0),
                book.source_ts_ms.filter(|&t| t > 0),
            ) {
                (Some(ex_ts), Some(in_ts)) => in_ts < ex_ts,
                _ => false,
            };
            if !incoming_stale {
                *existing = book;
            }
        } else {
            self.order.push(token_id.clone());
            self.pending.insert(token_id, book);
        }
        self.last_ts_ms = self.last_ts_ms.max(ts_ms);
    }

    pub(crate) fn push_many(&mut self, books: Vec<BatchBook>, ts_ms: i64) {
        for b in books {
            self.push(b, ts_ms);
        }
    }

    pub(crate) fn drain(&mut self) -> Option<(Vec<BatchBook>, i64)> {
        if self.pending.is_empty() {
            return None;
        }
        let books: Vec<BatchBook> = self
            .order
            .drain(..)
            .filter_map(|id| self.pending.remove(&id))
            .collect();
        self.pending.clear();
        Some((books, self.last_ts_ms))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TokenBook {
    bids: BTreeMap<Decimal, Decimal>,
    asks: BTreeMap<Decimal, Decimal>,
    initialized: bool,
    last_venue_ts_ms: Option<i64>,
}

impl TokenBook {
    fn to_batch_book(&self, token_id: &str) -> BatchBook {
        let bids = self.bids.iter().rev().map(|(p, s)| (*p, *s)).collect();
        let asks = self.asks.iter().map(|(p, s)| (*p, *s)).collect();
        BatchBook {
            token_id: token_id.to_string(),
            min_order_size: None,
            bids,
            asks,
            source_ts_ms: self.last_venue_ts_ms,
            source_priority: Some(blitzkrieg_bk_contract::BookUpdate::SOURCE_PRIORITY_WS),
        }
    }
}

/// Local per-token L2 orderbook cache with change deduplication, fed directly
/// by `polymarket_client_sdk_v2` `BookUpdate` and `PriceChange` events.
#[derive(Debug, Default)]
pub struct LocalBookStore {
    books: HashMap<String, TokenBook>,
}

impl LocalBookStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop any cached tokens that are no longer in the active subscription set.
    pub fn retain_tokens(&mut self, subscribed: &HashSet<String>) {
        self.books.retain(|k, _| subscribed.contains(k));
    }

    pub fn clear(&mut self) {
        self.books.clear();
    }

    /// Apply a typed SDK `BookUpdate` snapshot, returning a `BatchBook` only
    /// if the token is subscribed and its L2 levels actually changed.
    pub fn apply_book_update(
        &mut self,
        update: &BookUpdate,
        subscribed: &HashSet<String>,
    ) -> (Option<BatchBook>, bool) {
        let asset_id = update.asset_id.to_string();
        if !subscribed.contains(&asset_id) {
            return (None, false);
        }

        let mut bids = BTreeMap::new();
        for level in &update.bids {
            if level.size > Decimal::ZERO {
                bids.insert(level.price, level.size);
            }
        }
        let mut asks = BTreeMap::new();
        for level in &update.asks {
            if level.size > Decimal::ZERO {
                asks.insert(level.price, level.size);
            }
        }

        let incoming_ts = (update.timestamp > 0).then_some(update.timestamp);
        let entry = self.books.entry(asset_id.clone()).or_default();
        if entry.initialized
            && let (Some(in_ts), Some(prev_ts)) = (incoming_ts, entry.last_venue_ts_ms)
            && in_ts < prev_ts
        {
            return (None, true);
        }
        if let Some(in_ts) = incoming_ts {
            entry.last_venue_ts_ms =
                Some(entry.last_venue_ts_ms.map_or(in_ts, |prev| prev.max(in_ts)));
        }
        let changed = !entry.initialized || entry.bids != bids || entry.asks != asks;
        if changed {
            entry.bids = bids;
            entry.asks = asks;
            entry.initialized = true;
            return (Some(entry.to_batch_book(&asset_id)), true);
        }
        (None, true)
    }

    /// Apply a typed SDK `PriceChange` delta batch, returning only tokens whose
    /// initialized local orderbook changed.
    pub fn apply_price_change(
        &mut self,
        change: &PriceChange,
        subscribed: &HashSet<String>,
    ) -> (Vec<BatchBook>, bool) {
        let mut dirty_order: Vec<String> = Vec::new();
        let mut dirty_set: HashSet<String> = HashSet::new();
        let mut saw_subscribed = false;

        let incoming_ts = (change.timestamp > 0).then_some(change.timestamp);
        for item in &change.price_changes {
            let asset_id = item.asset_id.to_string();
            if !subscribed.contains(&asset_id) {
                continue;
            }
            saw_subscribed = true;
            let Some(size) = item.size else {
                continue;
            };
            // Only apply incremental deltas to tokens that already have a
            // full snapshot, avoiding one-sided partial books.
            let Some(entry) = self.books.get_mut(&asset_id) else {
                continue;
            };
            if !entry.initialized {
                continue;
            }
            if let (Some(in_ts), Some(prev_ts)) = (incoming_ts, entry.last_venue_ts_ms)
                && in_ts < prev_ts
            {
                continue;
            }
            if let Some(in_ts) = incoming_ts {
                entry.last_venue_ts_ms =
                    Some(entry.last_venue_ts_ms.map_or(in_ts, |prev| prev.max(in_ts)));
            }
            let side_map = match item.side {
                SdkSide::Buy => &mut entry.bids,
                SdkSide::Sell => &mut entry.asks,
                _ => continue,
            };

            let changed = if size <= Decimal::ZERO {
                side_map.remove(&item.price).is_some()
            } else {
                match side_map.get(&item.price) {
                    Some(existing) if *existing == size => false,
                    _ => {
                        side_map.insert(item.price, size);
                        true
                    }
                }
            };
            if changed && dirty_set.insert(asset_id.clone()) {
                dirty_order.push(asset_id);
            }
        }

        let batch = dirty_order
            .iter()
            .filter_map(|id| self.books.get(id).map(|b| b.to_batch_book(id)))
            .collect();
        (batch, saw_subscribed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polymarket_client_sdk_v2::clob::ws::types::response::{
        OrderBookLevel, PriceChangeBatchEntry,
    };
    use polymarket_client_sdk_v2::types::{B256, U256};
    use std::str::FromStr;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn sub_set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn coalesced_batch_overwrites_same_token_and_preserves_order() {
        let mut batch = CoalescedBatch::new();
        assert!(batch.drain().is_none());

        batch.push(
            BatchBook {
                token_id: "t1".into(),
                min_order_size: None,
                bids: vec![(dec("0.50"), dec("10"))],
                asks: vec![],
                source_ts_ms: Some(1_700_000_000_100),
                source_priority: Some(blitzkrieg_bk_contract::BookUpdate::SOURCE_PRIORITY_WS),
            },
            100,
        );
        batch.push(
            BatchBook {
                token_id: "t2".into(),
                min_order_size: None,
                bids: vec![(dec("0.40"), dec("5"))],
                asks: vec![],
                source_ts_ms: Some(1_700_000_000_105),
                source_priority: Some(blitzkrieg_bk_contract::BookUpdate::SOURCE_PRIORITY_WS),
            },
            105,
        );
        batch.push(
            BatchBook {
                token_id: "t1".into(),
                min_order_size: None,
                bids: vec![(dec("0.52"), dec("20"))],
                asks: vec![],
                source_ts_ms: Some(1_700_000_000_112),
                source_priority: Some(blitzkrieg_bk_contract::BookUpdate::SOURCE_PRIORITY_WS),
            },
            112,
        );

        let (books, ts) = batch.drain().expect("non-empty batch");
        assert_eq!(ts, 112);
        assert_eq!(books.len(), 2);
        assert_eq!(books[0].token_id, "t1");
        assert_eq!(books[0].bids, vec![(dec("0.52"), dec("20"))]);
        assert_eq!(books[1].token_id, "t2");
        assert!(batch.drain().is_none());
    }

    #[test]
    fn sdk_book_update_populates_sorted_depth_and_deduplicates_repeat() {
        let mut store = LocalBookStore::new();
        let subs = sub_set(&["1001", "1002"]);

        let update = BookUpdate::builder()
            .asset_id(U256::from(1001u64))
            .market(B256::ZERO)
            .timestamp(1_700_000_000_000)
            .bids(vec![
                OrderBookLevel::builder()
                    .price(dec("0.40"))
                    .size(dec("10"))
                    .build(),
                OrderBookLevel::builder()
                    .price(dec("0.45"))
                    .size(dec("20"))
                    .build(),
            ])
            .asks(vec![
                OrderBookLevel::builder()
                    .price(dec("0.55"))
                    .size(dec("15"))
                    .build(),
                OrderBookLevel::builder()
                    .price(dec("0.50"))
                    .size(dec("5"))
                    .build(),
            ])
            .build();

        let (batch, saw) = store.apply_book_update(&update, &subs);
        assert!(saw);
        let b = batch.expect("first snapshot emits");
        assert_eq!(b.token_id, "1001");
        assert_eq!(b.min_order_size, None);
        assert_eq!(b.source_ts_ms, Some(1_700_000_000_000));
        assert_eq!(
            b.source_priority,
            Some(blitzkrieg_bk_contract::BookUpdate::SOURCE_PRIORITY_WS)
        );
        assert_eq!(
            b.bids,
            vec![(dec("0.45"), dec("20")), (dec("0.40"), dec("10"))]
        );
        assert_eq!(
            b.asks,
            vec![(dec("0.50"), dec("5")), (dec("0.55"), dec("15"))]
        );

        // An older WS snapshot arriving out of order must be dropped without
        // rolling back the newer local book.
        let older = BookUpdate::builder()
            .asset_id(U256::from(1001u64))
            .market(B256::ZERO)
            .timestamp(1_699_999_999_500)
            .bids(vec![
                OrderBookLevel::builder()
                    .price(dec("0.30"))
                    .size(dec("99"))
                    .build(),
            ])
            .asks(vec![])
            .build();
        let (stale_batch, stale_saw) = store.apply_book_update(&older, &subs);
        assert!(stale_saw);
        assert!(stale_batch.is_none());

        let (dup_batch, dup_saw) = store.apply_book_update(&update, &subs);
        assert!(dup_saw);
        assert!(dup_batch.is_none());

        let other = BookUpdate::builder()
            .asset_id(U256::from(9999u64))
            .market(B256::ZERO)
            .timestamp(1_700_000_000_001)
            .bids(vec![])
            .asks(vec![])
            .build();
        let (ignored, saw_other) = store.apply_book_update(&other, &subs);
        assert!(!saw_other);
        assert!(ignored.is_none());
    }

    #[test]
    fn sdk_price_change_updates_adds_removes_and_deduplicates() {
        let mut store = LocalBookStore::new();
        let subs = sub_set(&["1001"]);

        let early_delta = PriceChange::builder()
            .market(B256::ZERO)
            .timestamp(1_700_000_000_000)
            .price_changes(vec![
                PriceChangeBatchEntry::builder()
                    .asset_id(U256::from(1001u64))
                    .price(dec("0.46"))
                    .size(dec("12"))
                    .side(SdkSide::Buy)
                    .build(),
            ])
            .build();
        let (early, _) = store.apply_price_change(&early_delta, &subs);
        assert!(early.is_empty());

        let snap = BookUpdate::builder()
            .asset_id(U256::from(1001u64))
            .market(B256::ZERO)
            .timestamp(1_700_000_000_001)
            .bids(vec![
                OrderBookLevel::builder()
                    .price(dec("0.45"))
                    .size(dec("20"))
                    .build(),
            ])
            .asks(vec![
                OrderBookLevel::builder()
                    .price(dec("0.50"))
                    .size(dec("5"))
                    .build(),
            ])
            .build();
        assert!(store.apply_book_update(&snap, &subs).0.is_some());

        let dup = PriceChange::builder()
            .market(B256::ZERO)
            .timestamp(1_700_000_000_002)
            .price_changes(vec![
                PriceChangeBatchEntry::builder()
                    .asset_id(U256::from(1001u64))
                    .price(dec("0.45"))
                    .size(dec("20"))
                    .side(SdkSide::Buy)
                    .build(),
            ])
            .build();
        let (batch, saw) = store.apply_price_change(&dup, &subs);
        assert!(saw);
        assert!(batch.is_empty());

        let delta = PriceChange::builder()
            .market(B256::ZERO)
            .timestamp(1_700_000_000_003)
            .price_changes(vec![
                PriceChangeBatchEntry::builder()
                    .asset_id(U256::from(1001u64))
                    .price(dec("0.46"))
                    .size(dec("12"))
                    .side(SdkSide::Buy)
                    .build(),
                PriceChangeBatchEntry::builder()
                    .asset_id(U256::from(1001u64))
                    .price(dec("0.50"))
                    .size(dec("0"))
                    .side(SdkSide::Sell)
                    .build(),
            ])
            .build();
        let (batch, saw) = store.apply_price_change(&delta, &subs);
        assert!(saw);
        assert_eq!(batch.len(), 1);
        assert_eq!(
            batch[0].bids,
            vec![(dec("0.46"), dec("12")), (dec("0.45"), dec("20"))]
        );
        assert!(batch[0].asks.is_empty());
        assert_eq!(batch[0].source_ts_ms, Some(1_700_000_000_003));
        assert_eq!(
            batch[0].source_priority,
            Some(blitzkrieg_bk_contract::BookUpdate::SOURCE_PRIORITY_WS)
        );

        // An older WS price_change must not roll back the newer delta.
        let older_delta = PriceChange::builder()
            .market(B256::ZERO)
            .timestamp(1_700_000_000_002)
            .price_changes(vec![
                PriceChangeBatchEntry::builder()
                    .asset_id(U256::from(1001u64))
                    .price(dec("0.46"))
                    .size(dec("0"))
                    .side(SdkSide::Buy)
                    .build(),
            ])
            .build();
        let (stale, saw_stale) = store.apply_price_change(&older_delta, &subs);
        assert!(saw_stale);
        assert!(stale.is_empty());
    }

    #[test]
    fn stale_lag_tracker_demotes_then_reconnects_and_resets_on_fresh() {
        let mut tracker = StaleLagTracker::default();
        let t0 = Instant::now();
        assert_eq!(tracker.on_stale(t0), StaleAction::Continue);
        assert_eq!(
            tracker.on_stale(t0 + Duration::from_millis(200)),
            StaleAction::Continue
        );
        assert_eq!(
            tracker.on_stale(t0 + WS_STALE_DEMOTE_AFTER),
            StaleAction::DemoteHealth
        );
        assert_eq!(
            tracker.on_stale(t0 + WS_STALE_RECONNECT_AFTER),
            StaleAction::Reconnect
        );
        assert_eq!(tracker.dropped_since_fresh(), 4);

        tracker.on_fresh();
        assert_eq!(tracker.dropped_since_fresh(), 0);
        assert_eq!(
            tracker.on_stale(t0 + Duration::from_secs(10)),
            StaleAction::Continue
        );
    }
}
