//! Polymarket CLOB Market WebSocket orderbook stream.
//!
//! Thin wrapper over `polymarket_client_sdk_v2::clob::ws::Client`: delegates
//! WebSocket transport, subscribe/unsubscribe framing, heartbeat ping/pong,
//! reconnection, and wire deserialization to the official SDK, while keeping a
//! local deduplicating L2 orderbook cache and health watch for REST fallback.

use crate::feed::{BatchBook, FeedEvent, same_token_set};
use blitzkrieg_bk_contract::net::now_ms;
use futures_util::StreamExt;
use polymarket_client_sdk_v2::clob::types::Side as SdkSide;
use polymarket_client_sdk_v2::clob::ws::Client as SdkWsClient;
use polymarket_client_sdk_v2::clob::ws::types::response::{BookUpdate, PriceChange};
use polymarket_client_sdk_v2::types::U256;
use polymarket_client_sdk_v2::ws::config::Config as SdkWsConfig;
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// Default Polymarket CLOB market WebSocket endpoint.
pub const DEFAULT_MARKET_WS_URL: &str = "wss://ws-subscriptions-clob.polymarket.com/ws/market";

/// REST reconciliation interval (ms) while WebSocket is connected and healthy.
/// Keeps all quiet tokens fresh well inside the engine's 8 s staleness budget,
/// calibrates `CLOCK_GUARD`, and guarantees drift-free L2 depth.
pub const WS_REST_RECONCILE_MS: u64 = 3_000;

/// Default micro-batch coalescing window (ms) for WS orderbook updates.
/// Caps downstream `on_books` lock acquisitions to ~66/sec under 2000+ Hz bursts
/// while keeping per-update latency bounded to <= 15 ms.
pub const DEFAULT_WS_COALESCE_MS: u64 = 15;
const MAX_WS_COALESCE_MS: u64 = 250;

/// Maximum silence before treating the WebSocket stream as wedged and
/// rebuilding the SDK client.
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(20);

/// Initial and maximum reconnect backoff durations.
const WS_BACKOFF_INIT: Duration = Duration::from_millis(500);
const WS_BACKOFF_MAX: Duration = Duration::from_secs(15);

/// Operating mode for the Polymarket market-channel WebSocket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsMode {
    Off,
    Auto,
    Always,
}

impl WsMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto(critical-only)",
            Self::Always => "always",
        }
    }

    pub fn should_connect(self, urgency: blitzkrieg_bk_contract::PollUrgency) -> bool {
        match self {
            Self::Off => false,
            Self::Auto => urgency == blitzkrieg_bk_contract::PollUrgency::Critical,
            Self::Always => true,
        }
    }
}

pub fn parse_book_ws_mode(raw: Option<&str>) -> WsMode {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("always") | Some("1") | Some("true") | Some("on") | Some("yes") => {
            WsMode::Always
        }
        Some("auto") | Some("critical") | Some("ondemand") => WsMode::Auto,
        Some("0") | Some("false") | Some("off") | Some("no") => WsMode::Off,
        _ => WsMode::Always,
    }
}

pub fn parse_ws_coalesce_ms(raw: Option<&str>) -> u64 {
    match raw.map(str::trim) {
        None | Some("") => DEFAULT_WS_COALESCE_MS,
        Some(s) => s
            .parse::<u64>()
            .map(|v| v.min(MAX_WS_COALESCE_MS))
            .unwrap_or(DEFAULT_WS_COALESCE_MS),
    }
}

/// Per-token latest-wins micro-batch buffer for coalescing high-frequency WS
/// orderbook updates within a short fixed window.
#[derive(Debug, Default)]
struct CoalescedBatch {
    pending: HashMap<String, BatchBook>,
    order: Vec<String>,
    last_ts_ms: i64,
}

impl CoalescedBatch {
    fn new() -> Self {
        Self::default()
    }

    fn push(&mut self, book: BatchBook, ts_ms: i64) {
        let token_id = book.0.clone();
        if !self.pending.contains_key(&token_id) {
            self.order.push(token_id.clone());
        }
        self.pending.insert(token_id, book);
        self.last_ts_ms = ts_ms;
    }

    fn push_many(&mut self, books: Vec<BatchBook>, ts_ms: i64) {
        for b in books {
            self.push(b, ts_ms);
        }
    }

    fn drain(&mut self) -> Option<(Vec<BatchBook>, i64)> {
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
}

impl TokenBook {
    fn to_batch_book(&self, token_id: &str) -> BatchBook {
        let bids = self.bids.iter().rev().map(|(p, s)| (*p, *s)).collect();
        let asks = self.asks.iter().map(|(p, s)| (*p, *s)).collect();
        (token_id.to_string(), None, bids, asks)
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

        let entry = self.books.entry(asset_id.clone()).or_default();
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

const MAX_WS_VENUE_LAG_MS: i64 = 5_000;
const STALE_WARN_LOG_INTERVAL: Duration = Duration::from_secs(10);
/// Demote `ws_healthy` to `false` (restoring 250 ms REST fallback immediately)
/// once stale frames persist without any fresh frame for this long.
const WS_STALE_DEMOTE_AFTER: Duration = Duration::from_millis(500);
/// Force-disconnect and rebuild the SDK WS client once stale frames persist
/// without any fresh frame for this long, flushing the backed-up SDK buffer.
const WS_STALE_RECONNECT_AFTER: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StaleAction {
    Continue,
    DemoteHealth,
    Reconnect,
}

/// Tracks sustained stale-frame bursts where `is_ws_venue_stale` drops every
/// frame and no fresh frame arrives. Prevents fake-healthy WS deadlocks where
/// backed-up stale frames keep resetting `last_rx` while `batches_emitted=0`.
#[derive(Debug, Default)]
struct StaleLagTracker {
    stale_since: Option<Instant>,
    dropped_since_fresh: u64,
}

impl StaleLagTracker {
    fn on_fresh(&mut self) {
        self.stale_since = None;
        self.dropped_since_fresh = 0;
    }

    fn on_stale(&mut self, now: Instant) -> StaleAction {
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

    fn dropped_since_fresh(&self) -> u64 {
        self.dropped_since_fresh
    }
}

/// Drop stale WS book/price frames whose venue timestamp lags the calibrated
/// local clock by more than [`MAX_WS_VENUE_LAG_MS`]. Uncalibrated clocks or
/// zero/synthetic timestamps pass through unchanged.
fn is_ws_venue_stale(venue_ts_ms: i64, local_now_ms: i64) -> bool {
    if venue_ts_ms <= 0 {
        return false;
    }
    let Some(offset_ms) = crate::clock_guard::CLOCK_GUARD.last_offset_ms() else {
        return false;
    };
    let lag_ms = (local_now_ms - venue_ts_ms) - offset_ms;
    lag_ms > MAX_WS_VENUE_LAG_MS
}

fn set_health(tx: &watch::Sender<bool>, healthy: bool) {
    tx.send_if_modified(|cur| {
        if *cur == healthy {
            false
        } else {
            *cur = healthy;
            true
        }
    });
}

fn parse_asset_ids(tokens: &[String]) -> Vec<U256> {
    tokens
        .iter()
        .filter_map(|t| U256::from_str(t.trim()).ok())
        .collect()
}

fn format_ws_stats(
    events_in: u64,
    batches_emitted: u64,
    elapsed: Duration,
    tokens: usize,
) -> String {
    let secs = elapsed.as_secs_f64().max(0.1);
    let rate = events_in as f64 / secs;
    format!(
        "poly ws stats (sdk) events_in={events_in} batches_emitted={batches_emitted} rate_hz={rate:.1} tokens={tokens}"
    )
}

/// Persistent Polymarket CLOB market WebSocket loop backed by
/// `polymarket_client_sdk_v2::clob::ws::Client`.
pub async fn poly_ws_loop(
    mut tokens: Vec<String>,
    ev_tx: mpsc::Sender<FeedEvent>,
    mut ctl_rx: mpsc::Receiver<Vec<String>>,
    ws_url: String,
    mode: WsMode,
    mut urgency_rx: watch::Receiver<blitzkrieg_bk_contract::PollUrgency>,
    ws_healthy_tx: watch::Sender<bool>,
) {
    let mut backoff = WS_BACKOFF_INIT;
    let mut store = LocalBookStore::new();
    let coalesce_ms = parse_ws_coalesce_ms(
        std::env::var("POLYMARKET_BOOK_WS_COALESCE_MS")
            .ok()
            .as_deref(),
    );
    let coalesce_window = Duration::from_millis(coalesce_ms);

    loop {
        let asset_ids = parse_asset_ids(&tokens);
        if asset_ids.is_empty() || !mode.should_connect(*urgency_rx.borrow()) {
            set_health(&ws_healthy_tx, false);
            store.clear();
            backoff = WS_BACKOFF_INIT;
            tokio::select! {
                update = ctl_rx.recv() => match update {
                    Some(next) => {
                        tokens = next;
                        continue;
                    }
                    None => return,
                },
                res = urgency_rx.changed() => {
                    if res.is_err() {
                        return;
                    }
                    continue;
                }
            }
        }

        let subscribed: HashSet<String> = asset_ids.iter().map(ToString::to_string).collect();
        store.retain_tokens(&subscribed);

        let ws_client = match SdkWsClient::new(&ws_url, SdkWsConfig::default()) {
            Ok(c) => c,
            Err(e) => {
                set_health(&ws_healthy_tx, false);
                let _ = ev_tx
                    .send(FeedEvent::Info(format!(
                        "poly ws sdk client init failed (retry in {}ms): {e}",
                        backoff.as_millis()
                    )))
                    .await;
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(WS_BACKOFF_MAX);
                continue;
            }
        };

        let book_stream = match ws_client.subscribe_orderbook(asset_ids.clone()) {
            Ok(s) => s,
            Err(e) => {
                set_health(&ws_healthy_tx, false);
                let _ = ev_tx
                    .send(FeedEvent::Info(format!(
                        "poly ws sdk subscribe_orderbook failed (retry in {}ms): {e}",
                        backoff.as_millis()
                    )))
                    .await;
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(WS_BACKOFF_MAX);
                continue;
            }
        };
        let price_stream = match ws_client.subscribe_prices(asset_ids.clone()) {
            Ok(s) => s,
            Err(e) => {
                set_health(&ws_healthy_tx, false);
                let _ = ev_tx
                    .send(FeedEvent::Info(format!(
                        "poly ws sdk subscribe_prices failed (retry in {}ms): {e}",
                        backoff.as_millis()
                    )))
                    .await;
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(WS_BACKOFF_MAX);
                continue;
            }
        };

        backoff = WS_BACKOFF_INIT;
        let _ = ev_tx
            .send(FeedEvent::Info(format!(
                "poly ws sdk subscribed ({} tokens, coalesce={}ms)",
                asset_ids.len(),
                coalesce_ms
            )))
            .await;

        let mut book_stream = Box::pin(book_stream);
        let mut price_stream = Box::pin(price_stream);
        let mut last_rx = Instant::now();
        let mut promoted_healthy = false;
        let mut events_in: u64 = 0;
        let mut batches_emitted: u64 = 0;
        let mut last_stats_log = Instant::now();
        let mut stale_dropped: u64 = 0;
        let mut last_stale_warn: Option<Instant> = None;
        let mut stale_tracker = StaleLagTracker::default();
        let mut pending_batch = CoalescedBatch::new();
        let mut flush_deadline: Option<tokio::time::Instant> = None;

        let reconnect_immediately = loop {
            let idle_deadline =
                tokio::time::sleep_until(tokio::time::Instant::from_std(last_rx + WS_IDLE_TIMEOUT));
            let flush_wait = async {
                match flush_deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                biased;
                _ = flush_wait => {
                    flush_deadline = None;
                    if let Some((books, ts)) = pending_batch.drain() {
                        batches_emitted += 1;
                        if ev_tx
                            .send(FeedEvent::Books {
                                books,
                                now_ms: ts,
                            })
                            .await
                            .is_err()
                        {
                            set_health(&ws_healthy_tx, false);
                            return;
                        }
                    }
                }
                _ = idle_deadline => {
                    let _ = ev_tx
                        .send(FeedEvent::Info(format!(
                            "poly ws sdk idle timeout after {}s; reconnecting",
                            WS_IDLE_TIMEOUT.as_secs()
                        )))
                        .await;
                    break false;
                }
                res = urgency_rx.changed() => {
                    if res.is_err() {
                        set_health(&ws_healthy_tx, false);
                        return;
                    }
                    if !mode.should_connect(*urgency_rx.borrow()) {
                        if events_in > 0 {
                            let _ = ev_tx
                                .send(FeedEvent::Info(format_ws_stats(
                                    events_in,
                                    batches_emitted,
                                    last_stats_log.elapsed(),
                                    asset_ids.len(),
                                )))
                                .await;
                        }
                        let _ = ev_tx
                            .send(FeedEvent::Info(
                                "poly ws sdk standing down (urgency left critical); returning to gzip rest".into(),
                            ))
                            .await;
                        let _ = ws_client.unsubscribe_orderbook(&asset_ids);
                        break true;
                    }
                }
                update = ctl_rx.recv() => match update {
                    Some(next) => {
                        if same_token_set(&tokens, &next) {
                            continue;
                        }
                        tokens = next;
                        let _ = ws_client.unsubscribe_orderbook(&asset_ids);
                        break true;
                    }
                    None => {
                        set_health(&ws_healthy_tx, false);
                        return;
                    }
                },
                item = book_stream.next() => match item {
                    Some(Ok(book)) => {
                        events_in += 1;
                        let ts = now_ms();
                        if is_ws_venue_stale(book.timestamp, ts) {
                            let now_inst = Instant::now();
                            stale_dropped += 1;
                            if last_stale_warn
                                .map(|t| t.elapsed() >= STALE_WARN_LOG_INTERVAL)
                                .unwrap_or(true)
                            {
                                tracing::warn!(
                                    token = %book.asset_id,
                                    venue_ts_ms = book.timestamp,
                                    local_now_ms = ts,
                                    max_lag_ms = MAX_WS_VENUE_LAG_MS,
                                    stale_dropped,
                                    "dropping stale ws book snapshot (venue_ts lag exceeded budget)"
                                );
                                last_stale_warn = Some(now_inst);
                                stale_dropped = 0;
                            }
                            match stale_tracker.on_stale(now_inst) {
                                StaleAction::Continue => continue,
                                StaleAction::DemoteHealth => {
                                    if promoted_healthy {
                                        promoted_healthy = false;
                                        set_health(&ws_healthy_tx, false);
                                    }
                                    continue;
                                }
                                StaleAction::Reconnect => {
                                    set_health(&ws_healthy_tx, false);
                                    let _ = ev_tx
                                        .send(FeedEvent::Info(format!(
                                            "poly ws sdk stale lag persisted >= {}s (dropped={}); reconnecting to flush backlog",
                                            WS_STALE_RECONNECT_AFTER.as_secs(),
                                            stale_tracker.dropped_since_fresh()
                                        )))
                                        .await;
                                    let _ = ws_client.unsubscribe_orderbook(&asset_ids);
                                    break false;
                                }
                            }
                        }
                        last_rx = Instant::now();
                        stale_tracker.on_fresh();
                        let (maybe_book, saw_market) = store.apply_book_update(&book, &subscribed);
                        if saw_market && !promoted_healthy {
                            promoted_healthy = true;
                            set_health(&ws_healthy_tx, true);
                        }
                        if let Some(b) = maybe_book {
                            if coalesce_window.is_zero() {
                                batches_emitted += 1;
                                if ev_tx
                                    .send(FeedEvent::Books {
                                        books: vec![b],
                                        now_ms: ts,
                                    })
                                    .await
                                    .is_err()
                                {
                                    set_health(&ws_healthy_tx, false);
                                    return;
                                }
                            } else {
                                pending_batch.push(b, ts);
                                if flush_deadline.is_none() {
                                    flush_deadline =
                                        Some(tokio::time::Instant::now() + coalesce_window);
                                }
                            }
                        }
                    }
                    Some(Err(e)) => {
                        let _ = ev_tx
                            .send(FeedEvent::Info(format!("poly ws sdk book stream error: {e}")))
                            .await;
                        break false;
                    }
                    None => {
                        let _ = ev_tx
                            .send(FeedEvent::Info("poly ws sdk book stream closed; reconnecting".into()))
                            .await;
                        break false;
                    }
                },
                item = price_stream.next() => match item {
                    Some(Ok(pc)) => {
                        events_in += 1;
                        let ts = now_ms();
                        if is_ws_venue_stale(pc.timestamp, ts) {
                            let now_inst = Instant::now();
                            stale_dropped += 1;
                            if last_stale_warn
                                .map(|t| t.elapsed() >= STALE_WARN_LOG_INTERVAL)
                                .unwrap_or(true)
                            {
                                tracing::warn!(
                                    venue_ts_ms = pc.timestamp,
                                    local_now_ms = ts,
                                    max_lag_ms = MAX_WS_VENUE_LAG_MS,
                                    stale_dropped,
                                    "dropping stale ws price_change frame (venue_ts lag exceeded budget)"
                                );
                                last_stale_warn = Some(now_inst);
                                stale_dropped = 0;
                            }
                            match stale_tracker.on_stale(now_inst) {
                                StaleAction::Continue => continue,
                                StaleAction::DemoteHealth => {
                                    if promoted_healthy {
                                        promoted_healthy = false;
                                        set_health(&ws_healthy_tx, false);
                                    }
                                    continue;
                                }
                                StaleAction::Reconnect => {
                                    set_health(&ws_healthy_tx, false);
                                    let _ = ev_tx
                                        .send(FeedEvent::Info(format!(
                                            "poly ws sdk stale lag persisted >= {}s (dropped={}); reconnecting to flush backlog",
                                            WS_STALE_RECONNECT_AFTER.as_secs(),
                                            stale_tracker.dropped_since_fresh()
                                        )))
                                        .await;
                                    let _ = ws_client.unsubscribe_orderbook(&asset_ids);
                                    break false;
                                }
                            }
                        }
                        last_rx = Instant::now();
                        stale_tracker.on_fresh();
                        let (batch, saw_market) = store.apply_price_change(&pc, &subscribed);
                        if saw_market && !promoted_healthy {
                            promoted_healthy = true;
                            set_health(&ws_healthy_tx, true);
                        }
                        if !batch.is_empty() {
                            if coalesce_window.is_zero() {
                                batches_emitted += 1;
                                if ev_tx
                                    .send(FeedEvent::Books {
                                        books: batch,
                                        now_ms: ts,
                                    })
                                    .await
                                    .is_err()
                                {
                                    set_health(&ws_healthy_tx, false);
                                    return;
                                }
                            } else {
                                pending_batch.push_many(batch, ts);
                                if flush_deadline.is_none() {
                                    flush_deadline =
                                        Some(tokio::time::Instant::now() + coalesce_window);
                                }
                            }
                        }
                    }
                    Some(Err(e)) => {
                        let _ = ev_tx
                            .send(FeedEvent::Info(format!("poly ws sdk price stream error: {e}")))
                            .await;
                        break false;
                    }
                    None => {
                        let _ = ev_tx
                            .send(FeedEvent::Info("poly ws sdk price stream closed; reconnecting".into()))
                            .await;
                        break false;
                    }
                },
            }

            if last_stats_log.elapsed() >= Duration::from_secs(60) {
                let _ = ev_tx
                    .send(FeedEvent::Info(format_ws_stats(
                        events_in,
                        batches_emitted,
                        last_stats_log.elapsed(),
                        asset_ids.len(),
                    )))
                    .await;
                events_in = 0;
                batches_emitted = 0;
                last_stats_log = Instant::now();
            }
        };

        set_health(&ws_healthy_tx, false);
        if !reconnect_immediately {
            tokio::select! {
                _ = tokio::time::sleep(backoff) => {}
                update = ctl_rx.recv() => match update {
                    Some(next) => {
                        if !same_token_set(&tokens, &next) {
                            tokens = next;
                            backoff = WS_BACKOFF_INIT;
                        }
                    }
                    None => return,
                }
            }
            backoff = (backoff * 2).min(WS_BACKOFF_MAX);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polymarket_client_sdk_v2::clob::ws::types::response::{
        OrderBookLevel, PriceChangeBatchEntry,
    };
    use polymarket_client_sdk_v2::types::B256;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn sub_set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn book_ws_mode_defaults_to_always_and_auto_gates_on_critical_urgency() {
        use blitzkrieg_bk_contract::PollUrgency;
        assert_eq!(parse_book_ws_mode(None), WsMode::Always);
        assert_eq!(parse_book_ws_mode(Some("")), WsMode::Always);
        assert_eq!(parse_book_ws_mode(Some("auto")), WsMode::Auto);
        assert_eq!(parse_book_ws_mode(Some("critical")), WsMode::Auto);
        assert_eq!(parse_book_ws_mode(Some("ondemand")), WsMode::Auto);
        assert_eq!(parse_book_ws_mode(Some("always")), WsMode::Always);
        assert_eq!(parse_book_ws_mode(Some("1")), WsMode::Always);
        assert_eq!(parse_book_ws_mode(Some("true")), WsMode::Always);
        assert_eq!(parse_book_ws_mode(Some("0")), WsMode::Off);
        assert_eq!(parse_book_ws_mode(Some("false")), WsMode::Off);
        assert_eq!(parse_book_ws_mode(Some("OFF")), WsMode::Off);
        assert!(!WsMode::Auto.should_connect(PollUrgency::Relaxed));
        assert!(!WsMode::Auto.should_connect(PollUrgency::Active));
        assert!(WsMode::Auto.should_connect(PollUrgency::Critical));
        assert!(WsMode::Always.should_connect(PollUrgency::Relaxed));
        assert!(!WsMode::Off.should_connect(PollUrgency::Critical));
    }

    #[test]
    fn ws_coalesce_ms_defaults_to_15_and_clamps_bounds() {
        assert_eq!(parse_ws_coalesce_ms(None), 15);
        assert_eq!(parse_ws_coalesce_ms(Some("")), 15);
        assert_eq!(parse_ws_coalesce_ms(Some("0")), 0);
        assert_eq!(parse_ws_coalesce_ms(Some("25")), 25);
        assert_eq!(parse_ws_coalesce_ms(Some("999")), MAX_WS_COALESCE_MS);
        assert_eq!(parse_ws_coalesce_ms(Some("invalid")), 15);
    }

    #[test]
    fn coalesced_batch_overwrites_same_token_and_preserves_order() {
        let mut batch = CoalescedBatch::new();
        assert!(batch.drain().is_none());

        batch.push(
            ("t1".into(), None, vec![(dec("0.50"), dec("10"))], vec![]),
            100,
        );
        batch.push(
            ("t2".into(), None, vec![(dec("0.40"), dec("5"))], vec![]),
            105,
        );
        batch.push(
            ("t1".into(), None, vec![(dec("0.52"), dec("20"))], vec![]),
            112,
        );

        let (books, ts) = batch.drain().expect("non-empty batch");
        assert_eq!(ts, 112);
        assert_eq!(books.len(), 2);
        assert_eq!(books[0].0, "t1");
        assert_eq!(books[0].2, vec![(dec("0.52"), dec("20"))]);
        assert_eq!(books[1].0, "t2");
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
        let (id, min_sz, bids, asks) = batch.expect("first snapshot emits");
        assert_eq!(id, "1001");
        assert_eq!(min_sz, None);
        assert_eq!(
            bids,
            vec![(dec("0.45"), dec("20")), (dec("0.40"), dec("10"))]
        );
        assert_eq!(
            asks,
            vec![(dec("0.50"), dec("5")), (dec("0.55"), dec("15"))]
        );

        // Identical snapshot replay must emit zero updates.
        let (dup_batch, dup_saw) = store.apply_book_update(&update, &subs);
        assert!(dup_saw);
        assert!(
            dup_batch.is_none(),
            "unchanged snapshot must be deduplicated"
        );

        // Unsubscribed asset is ignored.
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

        // Delta before initial snapshot is ignored to avoid partial one-sided books.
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

        // Seed full snapshot.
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
        let (seed, _) = store.apply_book_update(&snap, &subs);
        assert!(seed.is_some());

        // Duplicate price_change with identical price & size must emit nothing.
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
        assert!(batch.is_empty(), "duplicate price_change must be absorbed");

        // Real price_change: add new best bid 0.46 and remove ask 0.50 (size 0).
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
        let (_, _, bids, asks) = &batch[0];
        assert_eq!(
            bids,
            &vec![(dec("0.46"), dec("12")), (dec("0.45"), dec("20"))]
        );
        assert!(asks.is_empty());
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
