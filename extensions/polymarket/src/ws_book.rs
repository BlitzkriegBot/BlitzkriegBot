//! Polymarket CLOB Market WebSocket orderbook stream.
//!
//! Connects to `wss://ws-subscriptions-clob.polymarket.com/ws/market` through
//! [`crate::proxy::connect`] (which enforces `TCP_NODELAY`), subscribes to the
//! active round's live token set, maintains a local L2 orderbook per token,
//! and emits [`FeedEvent::Books`] only when the book actually changes.
//!
//! Duplicate `price_change` quotes (which account for >98% of raw venue frames)
//! are absorbed locally before touching the event channel or archive. A
//! [`tokio::sync::watch::Sender<bool>`] reports stream health back to the REST
//! poller so REST relaxes to low-frequency reconciliation while WebSocket is
//! healthy and immediately snaps back to fast polling on disconnect.

use crate::feed::{BatchBook, FeedEvent, same_token_set};
use blitzkrieg_bk_contract::net::now_ms;
use futures_util::{SinkExt, StreamExt};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

/// Default Polymarket CLOB market WebSocket endpoint.
pub const DEFAULT_MARKET_WS_URL: &str = "wss://ws-subscriptions-clob.polymarket.com/ws/market";

/// REST reconciliation interval (ms) while WebSocket is connected and healthy.
/// Keeps all quiet tokens fresh well inside the engine's 8 s staleness budget,
/// calibrates `CLOCK_GUARD`, and guarantees drift-free L2 depth.
pub const WS_REST_RECONCILE_MS: u64 = 3_000;

/// Application-level keepalive ping interval required by Polymarket CLOB WS.
const WS_PING_INTERVAL: Duration = Duration::from_secs(10);

/// Maximum silence before treating the WebSocket as wedged and reconnecting.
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
        None | Some("") | Some("auto") | Some("critical") | Some("ondemand") => WsMode::Auto,
        Some("always") | Some("1") | Some("true") | Some("on") | Some("yes") => WsMode::Always,
        Some("0") | Some("false") | Some("off") | Some("no") => WsMode::Off,
        _ => WsMode::Auto,
    }
}

/// Build the minimal Polymarket market-channel subscribe frame.
///
/// Key order is load-bearing: Polymarket's server requires `assets_ids` as the
/// first key (`{"assets_ids":[...],"type":"market"}`); putting `type` first
/// silently yields zero frames.
pub fn build_market_subscribe(tokens: &[String]) -> String {
    let ids = serde_json::to_string(tokens).unwrap_or_else(|_| "[]".to_string());
    format!(r#"{{"assets_ids":{ids},"type":"market"}}"#)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TokenBook {
    bids: BTreeMap<Decimal, Decimal>,
    asks: BTreeMap<Decimal, Decimal>,
    min_order_size: Option<Decimal>,
    initialized: bool,
}

impl TokenBook {
    fn to_batch_book(&self, token_id: &str) -> BatchBook {
        let bids = self.bids.iter().rev().map(|(p, s)| (*p, *s)).collect();
        let asks = self.asks.iter().map(|(p, s)| (*p, *s)).collect();
        (token_id.to_string(), self.min_order_size, bids, asks)
    }
}

/// Local per-token L2 orderbook cache with change deduplication.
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

    /// Parse one raw WebSocket text frame (single JSON object or JSON array),
    /// update the local L2 cache, and return only the tokens whose book
    /// actually changed. Returns `(changed_books, saw_book_or_delta)`.
    pub fn apply_frame(
        &mut self,
        text: &str,
        subscribed: &HashSet<String>,
    ) -> (Vec<BatchBook>, bool) {
        let trimmed = text.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("PONG")
            || trimmed.eq_ignore_ascii_case("PING")
        {
            return (Vec::new(), false);
        }

        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            return (Vec::new(), false);
        };

        let mut dirty_order: Vec<String> = Vec::new();
        let mut dirty_set: HashSet<String> = HashSet::new();
        let mut saw_market_msg = false;

        let mut mark_dirty = |id: &str| {
            if dirty_set.insert(id.to_string()) {
                dirty_order.push(id.to_string());
            }
        };

        match &value {
            serde_json::Value::Array(items) => {
                for item in items {
                    if self.apply_object(item, subscribed, &mut mark_dirty) {
                        saw_market_msg = true;
                    }
                }
            }
            serde_json::Value::Object(_) => {
                if self.apply_object(&value, subscribed, &mut mark_dirty) {
                    saw_market_msg = true;
                }
            }
            _ => return (Vec::new(), false),
        }

        let batch: Vec<BatchBook> = dirty_order
            .iter()
            .filter_map(|id| self.books.get(id).map(|b| b.to_batch_book(id)))
            .collect();

        (batch, saw_market_msg)
    }

    fn apply_object(
        &mut self,
        obj: &serde_json::Value,
        subscribed: &HashSet<String>,
        mark_dirty: &mut impl FnMut(&str),
    ) -> bool {
        let Some(map) = obj.as_object() else {
            return false;
        };

        let event_type = map
            .get("event_type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();

        if event_type == "book"
            || (event_type.is_empty() && map.contains_key("bids") && map.contains_key("asks"))
        {
            let Some(asset_id) = map.get("asset_id").and_then(|v| v.as_str()) else {
                return false;
            };
            if !subscribed.contains(asset_id) {
                return false;
            }
            let bids = parse_levels(map.get("bids"));
            let asks = parse_levels(map.get("asks"));
            let min_order_size = map.get("min_order_size").and_then(parse_decimal_value);

            let entry = self.books.entry(asset_id.to_string()).or_default();
            let next_min = min_order_size.or(entry.min_order_size);
            let changed = !entry.initialized
                || entry.bids != bids
                || entry.asks != asks
                || entry.min_order_size != next_min;
            if changed {
                entry.bids = bids;
                entry.asks = asks;
                entry.min_order_size = next_min;
                entry.initialized = true;
                mark_dirty(asset_id);
            }
            return true;
        }

        if event_type == "price_change" {
            let top_asset = map.get("asset_id").and_then(|v| v.as_str());
            let changes = map
                .get("price_changes")
                .or_else(|| map.get("changes"))
                .and_then(|v| v.as_array());
            let Some(items) = changes else {
                return false;
            };
            let mut applied_any = false;
            for item in items {
                let Some(c) = item.as_object() else {
                    continue;
                };
                let Some(asset_id) = c.get("asset_id").and_then(|v| v.as_str()).or(top_asset)
                else {
                    continue;
                };
                if !subscribed.contains(asset_id) {
                    continue;
                }
                applied_any = true;
                let Some(price) = c.get("price").and_then(parse_decimal_value) else {
                    continue;
                };
                let Some(size) = c.get("size").and_then(parse_decimal_value) else {
                    continue;
                };
                let Some(side) = c.get("side").and_then(|v| v.as_str()) else {
                    continue;
                };
                // Only apply incremental deltas to tokens that already have a
                // full snapshot, avoiding one-sided partial books.
                let Some(entry) = self.books.get_mut(asset_id) else {
                    continue;
                };
                if !entry.initialized {
                    continue;
                }
                let side_map = if side.eq_ignore_ascii_case("BUY")
                    || side.eq_ignore_ascii_case("BID")
                {
                    &mut entry.bids
                } else if side.eq_ignore_ascii_case("SELL") || side.eq_ignore_ascii_case("ASK") {
                    &mut entry.asks
                } else {
                    continue;
                };

                let changed = if size <= Decimal::ZERO {
                    side_map.remove(&price).is_some()
                } else {
                    match side_map.get(&price) {
                        Some(existing) if *existing == size => false,
                        _ => {
                            side_map.insert(price, size);
                            true
                        }
                    }
                };
                if changed {
                    mark_dirty(asset_id);
                }
            }
            return applied_any;
        }

        matches!(
            event_type,
            "last_trade_price" | "best_bid_ask" | "tick_size_change"
        )
    }
}

fn parse_decimal_value(v: &serde_json::Value) -> Option<Decimal> {
    match v {
        serde_json::Value::String(s) => Decimal::from_str(s.trim()).ok(),
        serde_json::Value::Number(n) => Decimal::from_str(&n.to_string()).ok(),
        _ => None,
    }
}

fn parse_levels(val: Option<&serde_json::Value>) -> BTreeMap<Decimal, Decimal> {
    let mut map = BTreeMap::new();
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return map;
    };
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(price) = obj.get("price").and_then(parse_decimal_value) else {
            continue;
        };
        let Some(size) = obj.get("size").and_then(parse_decimal_value) else {
            continue;
        };
        if size > Decimal::ZERO {
            map.insert(price, size);
        }
    }
    map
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

/// Persistent Polymarket CLOB market WebSocket loop with reconnect, rollover
/// re-subscription, keepalive ping, idle watchdog, and REST health signaling.
fn format_ws_stats(
    frames_in: u64,
    batches_emitted: u64,
    wire_bytes: u64,
    elapsed: Duration,
    tokens: usize,
) -> String {
    let secs = elapsed.as_secs_f64().max(0.1);
    let wire_kb = (wire_bytes as f64) / 1024.0;
    let est_gb_day = (wire_bytes as f64 / secs) * 86_400.0 / (1024.0 * 1024.0 * 1024.0);
    format!(
        "poly ws stats frames_in={frames_in} batches_emitted={batches_emitted} wire_kb={wire_kb:.1} est_gb_day={est_gb_day:.2} tokens={tokens}"
    )
}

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

    loop {
        if tokens.is_empty() || !mode.should_connect(*urgency_rx.borrow()) {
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

        let subscribed: HashSet<String> = tokens.iter().cloned().collect();
        store.retain_tokens(&subscribed);

        let connect_result = crate::proxy::connect(&ws_url).await;
        let (ws_stream, _resp) = match connect_result {
            Ok(pair) => pair,
            Err(e) => {
                set_health(&ws_healthy_tx, false);
                let _ = ev_tx
                    .send(FeedEvent::Info(format!(
                        "poly ws connect failed (retry in {}ms): {e}",
                        backoff.as_millis()
                    )))
                    .await;
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    update = ctl_rx.recv() => match update {
                        Some(next) => {
                            if !same_token_set(&tokens, &next) {
                                tokens = next;
                                backoff = WS_BACKOFF_INIT;
                            }
                            continue;
                        }
                        None => return,
                    }
                }
                backoff = (backoff * 2).min(WS_BACKOFF_MAX);
                continue;
            }
        };

        let (mut write, mut read) = ws_stream.split();
        let sub_frame = build_market_subscribe(&tokens);
        if let Err(e) = write.send(Message::Text(sub_frame.into())).await {
            set_health(&ws_healthy_tx, false);
            let _ = ev_tx
                .send(FeedEvent::Info(format!(
                    "poly ws subscribe send failed: {e}"
                )))
                .await;
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(WS_BACKOFF_MAX);
            continue;
        }

        backoff = WS_BACKOFF_INIT;
        let _ = ev_tx
            .send(FeedEvent::Info(format!(
                "poly ws subscribed ({} tokens)",
                tokens.len()
            )))
            .await;

        let mut ping_tick = tokio::time::interval(WS_PING_INTERVAL);
        ping_tick.tick().await;
        let mut last_rx = Instant::now();
        let mut promoted_healthy = false;
        let mut frames_in: u64 = 0;
        let mut batches_emitted: u64 = 0;
        let mut wire_bytes: u64 = 0;
        let mut last_stats_log = Instant::now();

        let reconnect_immediately = loop {
            let idle_deadline =
                tokio::time::sleep_until(tokio::time::Instant::from_std(last_rx + WS_IDLE_TIMEOUT));
            tokio::select! {
                _ = ping_tick.tick() => {
                    if let Err(e) = write.send(Message::Text("PING".into())).await {
                        let _ = ev_tx
                            .send(FeedEvent::Info(format!("poly ws ping failed: {e}")))
                            .await;
                        break false;
                    }
                }
                _ = idle_deadline => {
                    let _ = ev_tx
                        .send(FeedEvent::Info(format!(
                            "poly ws idle timeout after {}s; reconnecting",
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
                        if frames_in > 0 {
                            let _ = ev_tx
                                .send(FeedEvent::Info(format_ws_stats(
                                    frames_in,
                                    batches_emitted,
                                    wire_bytes,
                                    last_stats_log.elapsed(),
                                    tokens.len(),
                                )))
                                .await;
                        }
                        let _ = ev_tx
                            .send(FeedEvent::Info(
                                "poly ws standing down (urgency left critical); returning to gzip rest".into(),
                            ))
                            .await;
                        let _ = write.close().await;
                        break true;
                    }
                }
                update = ctl_rx.recv() => match update {
                    Some(next) => {
                        if same_token_set(&tokens, &next) {
                            continue;
                        }
                        tokens = next;
                        let _ = write.close().await;
                        break true;
                    }
                    None => {
                        set_health(&ws_healthy_tx, false);
                        return;
                    }
                },
                msg = read.next() => match msg {
                    Some(Ok(Message::Text(text))) => {
                        last_rx = Instant::now();
                        frames_in += 1;
                        wire_bytes = wire_bytes.saturating_add(text.len() as u64);
                        if text.trim().eq_ignore_ascii_case("PING") {
                            let _ = write.send(Message::Text("PONG".into())).await;
                            continue;
                        }
                        let (batch, saw_market) = store.apply_frame(&text, &subscribed);
                        if saw_market && !promoted_healthy {
                            promoted_healthy = true;
                            set_health(&ws_healthy_tx, true);
                        }
                        if !batch.is_empty() {
                            batches_emitted += 1;
                            let ts = now_ms();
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
                        }
                        if last_stats_log.elapsed() >= Duration::from_secs(60) {
                            let _ = ev_tx
                                .send(FeedEvent::Info(format_ws_stats(
                                    frames_in,
                                    batches_emitted,
                                    wire_bytes,
                                    last_stats_log.elapsed(),
                                    tokens.len(),
                                )))
                                .await;
                            frames_in = 0;
                            batches_emitted = 0;
                            wire_bytes = 0;
                            last_stats_log = Instant::now();
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        last_rx = Instant::now();
                        let _ = write.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_rx = Instant::now();
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        let _ = ev_tx
                            .send(FeedEvent::Info("poly ws closed by peer; reconnecting".into()))
                            .await;
                        break false;
                    }
                    Some(Ok(_)) => {
                        last_rx = Instant::now();
                    }
                    Some(Err(e)) => {
                        let _ = ev_tx
                            .send(FeedEvent::Info(format!("poly ws read error: {e}")))
                            .await;
                        break false;
                    }
                }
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

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn sub_set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn subscribe_frame_puts_assets_ids_first() {
        let frame = build_market_subscribe(&["111".into(), "222".into()]);
        assert_eq!(frame, r#"{"assets_ids":["111","222"],"type":"market"}"#);
        let a_idx = frame.find("assets_ids").unwrap();
        let t_idx = frame.find("\"type\"").unwrap();
        assert!(a_idx < t_idx, "assets_ids must precede type: {frame}");
    }

    #[test]
    fn book_ws_mode_defaults_to_auto_and_gates_on_critical_urgency() {
        use blitzkrieg_bk_contract::PollUrgency;
        assert_eq!(parse_book_ws_mode(None), WsMode::Auto);
        assert_eq!(parse_book_ws_mode(Some("")), WsMode::Auto);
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
    fn book_array_snapshot_populates_sorted_depth_and_deduplicates_repeat() {
        let mut store = LocalBookStore::new();
        let subs = sub_set(&["tokA", "tokB"]);
        let snapshot = r#"[
            {
                "event_type": "book",
                "asset_id": "tokA",
                "bids": [{"price": "0.40", "size": "10"}, {"price": "0.45", "size": "20"}],
                "asks": [{"price": "0.55", "size": "15"}, {"price": "0.50", "size": "5"}],
                "min_order_size": "5"
            },
            {
                "event_type": "book",
                "asset_id": "unsubscribed",
                "bids": [{"price": "0.10", "size": "1"}],
                "asks": []
            }
        ]"#;

        let (batch, saw) = store.apply_frame(snapshot, &subs);
        assert!(saw);
        assert_eq!(batch.len(), 1);
        let (id, min_sz, bids, asks) = &batch[0];
        assert_eq!(id, "tokA");
        assert_eq!(*min_sz, Some(dec("5")));
        assert_eq!(
            bids,
            &vec![(dec("0.45"), dec("20")), (dec("0.40"), dec("10"))]
        );
        assert_eq!(
            asks,
            &vec![(dec("0.50"), dec("5")), (dec("0.55"), dec("15"))]
        );

        // Identical snapshot replay must emit zero updates.
        let (dup_batch, dup_saw) = store.apply_frame(snapshot, &subs);
        assert!(dup_saw);
        assert!(
            dup_batch.is_empty(),
            "unchanged snapshot must be deduplicated"
        );
    }

    #[test]
    fn price_change_updates_adds_removes_and_deduplicates() {
        let mut store = LocalBookStore::new();
        let subs = sub_set(&["tokA"]);

        // Delta before initial snapshot is ignored to avoid partial one-sided books.
        let early_delta = r#"{"event_type":"price_change","price_changes":[{"asset_id":"tokA","price":"0.46","size":"12","side":"BUY"}]}"#;
        let (early, _) = store.apply_frame(early_delta, &subs);
        assert!(early.is_empty());

        // Seed full snapshot.
        let snap = r#"{"event_type":"book","asset_id":"tokA","bids":[{"price":"0.45","size":"20"}],"asks":[{"price":"0.50","size":"5"}],"min_order_size":"5"}"#;
        let (seed, _) = store.apply_frame(snap, &subs);
        assert_eq!(seed.len(), 1);

        // Duplicate price_change with identical price & size must emit nothing.
        let dup = r#"{"event_type":"price_change","price_changes":[{"asset_id":"tokA","price":"0.45","size":"20","side":"BUY"}]}"#;
        let (batch, saw) = store.apply_frame(dup, &subs);
        assert!(saw);
        assert!(batch.is_empty(), "duplicate price_change must be absorbed");

        // Real price_change: add new best bid 0.46 and remove ask 0.50 (size 0).
        let delta = r#"{"event_type":"price_change","price_changes":[
            {"asset_id":"tokA","price":"0.46","size":"12","side":"BUY"},
            {"asset_id":"tokA","price":"0.50","size":"0","side":"SELL"}
        ]}"#;
        let (batch, saw) = store.apply_frame(delta, &subs);
        assert!(saw);
        assert_eq!(batch.len(), 1);
        let (_, _, bids, asks) = &batch[0];
        assert_eq!(
            bids,
            &vec![(dec("0.46"), dec("12")), (dec("0.45"), dec("20"))]
        );
        assert!(asks.is_empty());
    }
}
