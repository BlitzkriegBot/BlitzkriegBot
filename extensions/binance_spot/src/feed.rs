//! Binance spot feed — raw `tokio-tungstenite` connection to the combined
//! `@trade` stream, parsed into per-asset spot ticks for the momentum filter.
//!
//! This is the loop that used to live inside `extensions/polymarket/src/feed.rs`
//! (`binance_spot_loop`). It has moved here so that Binance spot and Polymarket
//! are **two independent data sources** with independent feed tasks, independent
//! reconnect policies, and no shared channel.

use blitzkrieg_bk_contract::{MarketHost, SpotUpdate};
use futures_util::StreamExt;
use rust_decimal::Decimal;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message;

/// Latest-tick-wins conflator decoupling raw WebSocket frame reads from
/// downstream `MarketHost::on_spot` processing.
///
/// Under 100–300 trade/sec volatility bursts, waiting sequentially on
/// `host.on_spot().await` inside the WS read loop stalls TCP draining and builds
/// hundreds of milliseconds of stale-quote queue lag. By storing only the
/// newest tick per asset in a small linear buffer (at most ~7–16 assets), the
/// reader updates in place without allocating and drains the socket at line
/// rate while the pusher forwards only fresh prices.
struct SpotConflator {
    pending: Mutex<Vec<SpotUpdate>>,
    notify: Notify,
}

impl SpotConflator {
    fn new() -> Self {
        Self {
            pending: Mutex::new(Vec::with_capacity(16)),
            notify: Notify::new(),
        }
    }

    fn push(&self, asset: &str, price: Decimal, ts_ms: i64, trade_time: i64) {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = guard.iter_mut().find(|u| u.asset == asset) {
            slot.price = price;
            slot.ts_ms = ts_ms;
            slot.trade_time = Some(trade_time);
        } else {
            guard.push(SpotUpdate {
                asset: asset.to_string(),
                price,
                ts_ms,
                trade_time: Some(trade_time),
            });
        }
        drop(guard);
        self.notify.notify_one();
    }

    fn drain_into(&self, out: &mut Vec<SpotUpdate>) {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        out.append(&mut *guard);
    }

    async fn notified(&self) {
        self.notify.notified().await;
    }
}

/// How long to wait before dialing Binance again after a transport blip.
const RECONNECT_PAUSE_SEC: u64 = 5;

/// How often to poll `MarketHost::spot_assets()` so adding or removing trading
/// pairs in WebUI dynamically updates the live Binance stream without restart.
const ASSET_POLL_SEC: u64 = 2;

/// Read-side idle timeout. If `read.next()` yields nothing (no frame, not even
/// a Ping/Pong) for this long, the socket is half-dead (proxy tunnel silent,
/// or the peer stopped forwarding). We break out and reconnect rather than
/// hanging forever — this is the fix for the 283 s / 39 s spot freezes.
const READ_IDLE_TIMEOUT_SEC: u64 = 20;

/// Silence longer than this is logged as a gap. Same shape as the old
/// `WS_SILENCE_LOG_MS` (3500 ms) — observation only, no behaviour change.
const WS_SILENCE_LOG_MS: u128 = 3_500;

/// Default endpoints, tried in order. `stream.binance.com` is geo-blocked
/// (HTTP 451) from several regions including Hong Kong cloud ranges, while the
/// market-data-only `data-stream.binance.vision` host serves the same public
/// `@trade` stream without that restriction.
const DEFAULT_WS_BASES: [&str; 2] = [
    "wss://stream.binance.com:9443/ws",
    "wss://data-stream.binance.vision/ws",
];

/// Comma-separated override of the endpoint list (`BK_BINANCE_WS_BASES`).
const ENV_WS_BASES: &str = "BK_BINANCE_WS_BASES";

/// Endpoint list from the override string, or the defaults when it is absent
/// or holds no usable entry. Entries are trimmed and lose any trailing `/`.
pub fn parse_ws_bases(raw: Option<&str>) -> Vec<String> {
    let parsed: Vec<String> = raw
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| s.starts_with("wss://") || s.starts_with("ws://"))
        .collect();
    if parsed.is_empty() {
        DEFAULT_WS_BASES.iter().map(|s| s.to_string()).collect()
    } else {
        parsed
    }
}

/// Full combined-stream URL for one endpoint base.
pub fn build_ws_url(base: &str, streams: &[String]) -> String {
    format!("{}/{}", base.trim_end_matches('/'), streams.join("/"))
}

/// Canonicalize a spot-asset list: trim, uppercase, deduplicate, and sort so
/// order-only differences never trigger spurious WS reconnects.
pub fn normalize_spot_assets(assets: &[String]) -> Vec<String> {
    let mut out: Vec<String> = assets
        .iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Resolve the active spot asset universe from the host's live query.
/// `Some(list)` is authoritative even when empty; `None` keeps `fallback`.
pub fn resolve_active_spot_assets(
    dynamic: Option<Vec<String>>,
    fallback: &[String],
) -> Vec<String> {
    match dynamic {
        Some(list) => normalize_spot_assets(&list),
        None => normalize_spot_assets(fallback),
    }
}

/// Build Binance `@trade` combined-stream identifiers from normalized assets.
pub fn build_binance_streams(assets: &[String]) -> Vec<String> {
    assets
        .iter()
        .map(|a| format!("{}@trade", a.to_lowercase() + "usdt"))
        .collect()
}

/// Run the Binance spot feed loop forever. Each trade tick is forwarded to the
/// host via `MarketHost::on_spot` carrying the upstream trade stamp `T` as
/// `trade_time`, so downstream can measure `now_ms - trade_time` for staleness.
///
/// The subscribed asset set follows `MarketHost::spot_assets()` dynamically
/// (falling back to boot-time `initial_assets` only when the host returns
/// `None`). Adding or removing trading pairs reconnects immediately with the
/// updated stream list.
///
/// Endpoints are rotated: a failed dial (e.g. HTTP 451 geo-block) or a session
/// that ended without a single trade moves to the next endpoint at once, and the
/// reconnect pause is only taken after every endpoint has failed in a row.
pub async fn binance_spot_loop(
    host: std::sync::Arc<dyn MarketHost>,
    initial_assets: Vec<String>,
) -> ! {
    let bases = parse_ws_bases(std::env::var(ENV_WS_BASES).ok().as_deref());
    let conflator = Arc::new(SpotConflator::new());
    {
        let pusher_conflator = Arc::clone(&conflator);
        let pusher_host = Arc::clone(&host);
        tokio::spawn(async move {
            let mut batch = Vec::with_capacity(16);
            loop {
                pusher_conflator.notified().await;
                loop {
                    pusher_conflator.drain_into(&mut batch);
                    if batch.is_empty() {
                        break;
                    }
                    for update in batch.drain(..) {
                        pusher_host.on_spot(update).await;
                    }
                }
            }
        });
    }

    let mut last_rx = std::time::Instant::now();
    let mut saw_trade = false;
    let mut idx: usize = 0;
    let mut dial_failures: usize = 0;
    let mut logged_idle = false;
    loop {
        let active_assets = resolve_active_spot_assets(host.spot_assets().await, &initial_assets);
        if active_assets.is_empty() {
            if !logged_idle {
                tracing::info!(
                    target: "binance_spot",
                    "no trading assets selected — spot feed idling until assets are enabled"
                );
                logged_idle = true;
            }
            tokio::time::sleep(Duration::from_secs(ASSET_POLL_SEC)).await;
            continue;
        }
        logged_idle = false;

        let streams = build_binance_streams(&active_assets);
        let url = build_ws_url(&bases[idx], &streams);
        let mut session_trades: u64 = 0;
        let mut connected = false;
        let mut assets_changed = false;
        match crate::proxy::connect(&url).await {
            Ok((ws, _)) => {
                connected = true;
                dial_failures = 0;
                host.on_spot(SpotUpdate {
                    asset: "__connect__".into(),
                    price: Decimal::ZERO,
                    ts_ms: blitzkrieg_bk_contract::net::now_ms(),
                    trade_time: None,
                })
                .await;
                // Marker event so the host knows the socket (re)connected. The
                // engine ignores unknown assets in the spot buffer.
                tracing::info!(
                    target: "binance_spot",
                    endpoint = %bases[idx],
                    assets = ?active_assets,
                    "connected"
                );
                let (_write, mut read) = ws.split();
                let mut asset_poll = tokio::time::interval(Duration::from_secs(ASSET_POLL_SEC));
                asset_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                asset_poll.tick().await;
                let mut last_frame_at = std::time::Instant::now();
                let idle_budget = Duration::from_secs(READ_IDLE_TIMEOUT_SEC);
                loop {
                    // READ-SIDE IDLE TIMEOUT: if no frame arrives within the
                    // budget, the socket is half-dead. Reconnect instead of
                    // hanging until the TCP stack times out (minutes).
                    let idle_remaining = idle_budget.saturating_sub(last_frame_at.elapsed());
                    tokio::select! {
                        _ = asset_poll.tick() => {
                            let latest = resolve_active_spot_assets(
                                host.spot_assets().await,
                                &initial_assets,
                            );
                            if latest != active_assets {
                                tracing::info!(
                                    target: "binance_spot",
                                    old = ?active_assets,
                                    new = ?latest,
                                    "trading assets changed — reconnecting spot stream"
                                );
                                assets_changed = true;
                                break;
                            }
                        }
                        _ = tokio::time::sleep(idle_remaining) => {
                            // Read idle timeout fired — socket half-dead.
                            tracing::warn!(
                                target: "binance_spot",
                                "read idle timeout after {READ_IDLE_TIMEOUT_SEC}s — reconnecting"
                            );
                            break;
                        }
                        next = read.next() => {
                            match next {
                                Some(Ok(Message::Text(txt))) => {
                                    last_frame_at = std::time::Instant::now();
                                    if let Some((symbol, price, trade_time)) = parse_binance_trade_borrowed(&txt) {
                                        let silence_ms = last_rx.elapsed().as_millis();
                                        if saw_trade && silence_ms >= WS_SILENCE_LOG_MS {
                                            tracing::warn!(
                                                target: "binance_spot",
                                                "ws gap silence_ms={silence_ms} asset={symbol}"
                                            );
                                        }
                                        saw_trade = true;
                                        session_trades += 1;
                                        last_rx = std::time::Instant::now();
                                        let asset = symbol
                                            .trim_end_matches("USDT")
                                            .trim_end_matches("USD");
                                        let now = blitzkrieg_bk_contract::net::now_ms();
                                        conflator.push(asset, price, now, trade_time);
                                    }
                                }
                                Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {
                                    last_frame_at = std::time::Instant::now();
                                }
                                Some(Ok(Message::Close(_))) => {
                                    tracing::warn!(
                                        target: "binance_spot",
                                        "ws close after {}ms silence",
                                        last_rx.elapsed().as_millis()
                                    );
                                    break;
                                }
                                Some(Err(e)) => {
                                    tracing::warn!(
                                        target: "binance_spot",
                                        "ws error: {e}"
                                    );
                                    break;
                                }
                                None => {
                                    // Stream ended cleanly.
                                    break;
                                }
                                Some(Ok(_)) => {
                                    last_frame_at = std::time::Instant::now();
                                }
                            }
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    target: "binance_spot",
                    endpoint = %bases[idx],
                    "connect: {e}"
                );
                dial_failures += 1;
                idx = (idx + 1) % bases.len();
                if !dial_failures.is_multiple_of(bases.len()) {
                    // Another endpoint is still untried this round.
                    continue;
                }
            }
        }
        if assets_changed {
            // Re-subscribe immediately with the new asset set — no transport backoff.
            continue;
        }
        if connected && session_trades == 0 && bases.len() > 1 {
            // Connected but silent: do not stay pinned to a dead endpoint.
            idx = (idx + 1) % bases.len();
        }
        tokio::time::sleep(Duration::from_secs(RECONNECT_PAUSE_SEC)).await;
    }
}

/// Zero-DOM single-pass parser for standard flat Binance `@trade` JSON frames:
/// `{"e":"trade","s":"BTCUSDT","p":"60000.00","T":1234567890,...}`
///
/// Returns `Ok(Some(...))` when parsed cleanly, `Ok(None)` when definitely not
/// a valid `@trade` frame, and `Err(())` if escaped strings or unexpected
/// structures require falling back to `serde_json::Value`.
fn parse_binance_trade_fast(text: &str) -> Result<Option<(&str, Decimal, i64)>, ()> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= len || bytes[i] != b'{' {
        return Ok(None);
    }
    i += 1;

    let mut is_trade = false;
    let mut symbol: Option<&str> = None;
    let mut price_str: Option<&str> = None;
    let mut trade_time: Option<i64> = None;

    loop {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            return Ok(None);
        }
        if bytes[i] == b'}' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i != len {
                return Ok(None);
            }
            break;
        }
        if bytes[i] != b'"' {
            return Err(());
        }
        let key_start = i + 1;
        i += 1;
        while i < len && bytes[i] != b'"' {
            if bytes[i] == b'\\' {
                return Err(());
            }
            i += 1;
        }
        if i >= len {
            return Ok(None);
        }
        let key = &text[key_start..i];
        i += 1; // closing quote

        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] != b':' {
            return Ok(None);
        }
        i += 1;
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            return Ok(None);
        }

        match bytes[i] {
            b'"' => {
                let val_start = i + 1;
                i += 1;
                while i < len && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        return Err(());
                    }
                    i += 1;
                }
                if i >= len {
                    return Ok(None);
                }
                let val = &text[val_start..i];
                i += 1;
                match key {
                    "e" => {
                        if val != "trade" {
                            return Ok(None);
                        }
                        is_trade = true;
                    }
                    "s" => symbol = Some(val),
                    "p" => price_str = Some(val),
                    _ => {}
                }
            }
            b'{' | b'[' => {
                // Skip nested composite value (unexpected for flat `@trade`).
                let mut depth = 1usize;
                i += 1;
                let mut in_str = false;
                while i < len && depth > 0 {
                    let b = bytes[i];
                    if in_str {
                        if b == b'\\' {
                            return Err(());
                        }
                        if b == b'"' {
                            in_str = false;
                        }
                    } else {
                        match b {
                            b'"' => in_str = true,
                            b'{' | b'[' => depth += 1,
                            b'}' | b']' => depth -= 1,
                            _ => {}
                        }
                    }
                    i += 1;
                }
                if depth != 0 {
                    return Ok(None);
                }
            }
            _ => {
                let val_start = i;
                while i < len && !matches!(bytes[i], b',' | b'}' | b' ' | b'\t' | b'\r' | b'\n') {
                    i += 1;
                }
                let val = &text[val_start..i];
                if key == "T" {
                    trade_time = val.parse::<i64>().ok();
                } else if key == "e" {
                    return Ok(None);
                }
            }
        }

        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            return Ok(None);
        }
        if bytes[i] == b',' {
            i += 1;
            continue;
        }
        if bytes[i] == b'}' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i != len {
                return Ok(None);
            }
            break;
        }
        return Ok(None);
    }

    if !is_trade {
        return Ok(None);
    }
    let Some(sym) = symbol else {
        return Ok(None);
    };
    let Some(px_raw) = price_str else {
        return Ok(None);
    };
    let Ok(price) = Decimal::from_str(px_raw) else {
        return Ok(None);
    };
    let Some(t) = trade_time else {
        return Ok(None);
    };
    Ok(Some((sym, price, t)))
}

fn parse_binance_trade_borrowed(text: &str) -> Option<(std::borrow::Cow<'_, str>, Decimal, i64)> {
    match parse_binance_trade_fast(text) {
        Ok(res) => res.map(|(sym, px, t)| (std::borrow::Cow::Borrowed(sym), px, t)),
        Err(()) => {
            let v: serde_json::Value = serde_json::from_str(text).ok()?;
            if v.get("e").and_then(|e| e.as_str()) != Some("trade") {
                return None;
            }
            let symbol = v.get("s")?.as_str()?.to_string();
            let price = Decimal::from_str(v.get("p")?.as_str()?).ok()?;
            let trade_time = v.get("T")?.as_i64()?;
            Some((std::borrow::Cow::Owned(symbol), price, trade_time))
        }
    }
}

/// Parse a Binance combined `@trade` payload into (symbol, price, trade_time).
/// Format: {"e":"trade","s":"BTCUSDT","p":"60000.00","T":1234567890,...}
pub fn parse_binance_trade(text: &str) -> Option<(String, Decimal, i64)> {
    parse_binance_trade_borrowed(text).map(|(sym, px, t)| (sym.into_owned(), px, t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_binance_trade_with_trade_time() {
        let msg = r#"{"e":"trade","s":"BTCUSDT","p":"60000.50","q":"0.01","T":1700000000000}"#;
        let (sym, px, t) = parse_binance_trade(msg).unwrap();
        assert_eq!(sym, "BTCUSDT");
        assert_eq!(px, Decimal::from_str("60000.50").unwrap());
        assert_eq!(t, 1_700_000_000_000);
    }

    #[test]
    fn ignores_non_trade_messages() {
        assert!(parse_binance_trade(r#"{"e":"24hrTicker","s":"BTCUSDT"}"#).is_none());
        assert!(parse_binance_trade("not json").is_none());
    }

    #[test]
    fn default_bases_put_geo_unrestricted_vision_host_second() {
        let b = parse_ws_bases(None);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0], "wss://stream.binance.com:9443/ws");
        assert_eq!(b[1], "wss://data-stream.binance.vision/ws");
    }

    #[test]
    fn override_bases_are_trimmed_and_validated() {
        let b = parse_ws_bases(Some(" wss://a.example/ws/ , bogus,ws://b.example/ws "));
        assert_eq!(b, vec!["wss://a.example/ws", "ws://b.example/ws"]);
        // Nothing usable falls back to the defaults rather than an empty list.
        assert_eq!(parse_ws_bases(Some("bogus, ")), parse_ws_bases(None));
        assert_eq!(parse_ws_bases(Some("")), parse_ws_bases(None));
    }

    #[test]
    fn ws_url_joins_combined_streams() {
        let s = vec!["btcusdt@trade".to_string(), "ethusdt@trade".to_string()];
        assert_eq!(
            build_ws_url("wss://data-stream.binance.vision/ws/", &s),
            "wss://data-stream.binance.vision/ws/btcusdt@trade/ethusdt@trade"
        );
    }

    #[test]
    fn missing_trade_time_is_rejected() {
        // Binance trade frames always carry T; a frame without it is malformed.
        assert!(parse_binance_trade(r#"{"e":"trade","s":"BTCUSDT","p":"60000.50"}"#).is_none());
    }

    #[test]
    fn dynamic_spot_assets_are_authoritative_normalized_and_order_independent() {
        let fallback = vec!["BTC".into(), "ETH".into()];
        // `None` keeps boot fallback (normalized + sorted).
        assert_eq!(
            resolve_active_spot_assets(None, &fallback),
            vec!["BTC", "ETH"]
        );
        // `Some` overrides fallback cleanly, even when narrowed or emptied.
        assert_eq!(
            resolve_active_spot_assets(
                Some(vec!["sol".into(), "BTC".into(), "sol".into()]),
                &fallback
            ),
            vec!["BTC", "SOL"]
        );
        assert!(resolve_active_spot_assets(Some(Vec::new()), &fallback).is_empty());
        assert_eq!(
            build_binance_streams(&["BTC".into(), "DOGE".into()]),
            vec!["btcusdt@trade", "dogeusdt@trade"]
        );
    }

    #[test]
    fn spot_conflator_keeps_only_latest_tick_per_asset_under_burst() {
        let conflator = SpotConflator::new();
        conflator.push("BTC", Decimal::from_str("60000.1").unwrap(), 100, 95);
        conflator.push("ETH", Decimal::from_str("3000.5").unwrap(), 101, 96);
        conflator.push("BTC", Decimal::from_str("60012.9").unwrap(), 105, 102);

        let mut drained = Vec::new();
        conflator.drain_into(&mut drained);
        assert_eq!(drained.len(), 2);
        let btc = drained.iter().find(|u| u.asset == "BTC").unwrap();
        assert_eq!(btc.price, Decimal::from_str("60012.9").unwrap());
        assert_eq!(btc.ts_ms, 105);
        assert_eq!(btc.trade_time, Some(102));
        let eth = drained.iter().find(|u| u.asset == "ETH").unwrap();
        assert_eq!(eth.price, Decimal::from_str("3000.5").unwrap());
    }

    #[test]
    fn zero_dom_trade_parser_handles_whitespace_nested_and_truncated_frames() {
        let spaced = r#" { "e" : "trade" , "s" : "ETHUSDT" , "p" : "2500.25" , "T" : 1700000001234 , "m" : true } "#;
        let (sym, px, t) = parse_binance_trade(spaced).unwrap();
        assert_eq!(sym, "ETHUSDT");
        assert_eq!(px, Decimal::from_str("2500.25").unwrap());
        assert_eq!(t, 1_700_000_001_234);

        // Truncated frame must still be rejected cleanly.
        assert!(
            parse_binance_trade(r#"{"e":"trade","s":"BTCUSDT","p":"60000.50","T":1700"#).is_none()
        );
    }
}
