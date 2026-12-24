//! Chainlink 60-second TWAP reference-price feed.
//!
//! Primary transport: Polymarket PolyBolt (`wss://ws-live-v2.polymarket.com/ws`),
//! channel `price.crypto.twap` with `window_seconds = 60` (the official Chainlink
//! 60-second time-weighted average price used by binary crypto up/down market
//! settlement). Authenticated with Polymarket L2 CLOB credentials from env
//! (`POLYMARKET_API_KEY` / `POLYMARKET_SECRET` / `POLYMARKET_PASSPHRASE`, or
//! `CLOB_API_KEY` / `CLOB_SECRET` / `CLOB_PASSPHRASE`).
//!
//! Credential-free fallback: when no CLOB L2 credentials are present (e.g.
//! dry-run without keys), connects to Polymarket public RTDS
//! (`wss://ws-live-data.polymarket.com`), subscribing to
//! `crypto_prices_twap_sixty` (native 60s Chainlink TWAP) and
//! `crypto_prices_chainlink` (raw Chainlink ticks fed through a local 60-second
//! step-function TWAP window when native TWAP frames are absent).

use alloy::signers::Signer as _;
use alloy::signers::local::LocalSigner;
use blitzkrieg_bk_contract::{MarketHost, SpotUpdate};
use futures_util::{SinkExt, StreamExt};
use polymarket_client_sdk_v2::auth::ExposeSecret as _;
use polymarket_client_sdk_v2::clob::{Client as ClobClient, Config as ClobConfig};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::str::FromStr;
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

/// Official Polymarket PolyBolt endpoint carrying Chainlink 60s TWAP.
pub const POLYBOLT_WS_URL: &str = "wss://ws-live-v2.polymarket.com/ws";
/// Legacy public RTDS endpoint (Polymarket retired price topics here in favor of PolyBolt).
pub const RTDS_WS_URL: &str = "wss://ws-live-data.polymarket.com";
/// Credential-free global Binance market-data WebSocket base (no geo-block, no API key).
pub const BINANCE_PUBLIC_WS_BASE: &str = "wss://data-stream.binance.vision/stream";
/// Credential-free Coinbase Exchange public ticker WebSocket fallback.
pub const COINBASE_PUBLIC_WS_URL: &str = "wss://ws-feed.exchange.coinbase.com";
/// Suffix distinguishing zero-lag raw CEX spot ticks from 60s settlement TWAP.
pub const RAW_SPOT_SUFFIX: &str = ":RAW";
/// Minimum per-asset emit interval for zero-lag raw CEX spot ticks (100 ms = up to 10 Hz).
const RAW_SPOT_EMIT_MIN_MS: i64 = 100;
/// Minimum per-asset emit interval for high-frequency public spot feeds (250 ms = up to 4 Hz).
const PUBLIC_SPOT_EMIT_MIN_MS: i64 = 250;
/// Settlement TWAP window in seconds.
pub const TWAP_WINDOW_SECS: u64 = 60;
const TWAP_WINDOW_MS: i64 = (TWAP_WINDOW_SECS as i64) * 1_000;

const RECONNECT_MIN_SEC: u64 = 2;
const RECONNECT_MAX_SEC: u64 = 30;
const DRAIN_RECONNECT_SEC: u64 = 3;
/// Maximum silence without a fresh price tick on the PolyBolt stream before
/// forcing a reconnect. PONGs, pings, and stale ticks must NOT reset this.
const POLYBOLT_DATA_IDLE_TIMEOUT_SEC: u64 = 15;
/// Drop spot ticks whose venue `trade_time` lags the local clock beyond this
/// budget so delayed replays cannot masquerade as fresh `now_ms()` spot.
const MAX_SPOT_TRADE_TIME_LAG_MS: i64 = 10_000;
const POLYBOLT_PING_SEC: u64 = 30;
const RTDS_PING_SEC: u64 = 5;
/// Maximum silence without a real price tick on the public RTDS stream before
/// forcing a reconnect + resubscribe. Transport PONGs or non-tick frames must
/// NOT reset this deadline, otherwise a zombie subscription that answers PONG
/// while emitting zero price ticks stalls spot-dependent strategies forever.
const RTDS_DATA_IDLE_TIMEOUT_SEC: u64 = 20;

fn is_spot_tick_stale(trade_time_ms: i64, local_now_ms: i64) -> bool {
    trade_time_ms > 0 && local_now_ms.saturating_sub(trade_time_ms) > MAX_SPOT_TRADE_TIME_LAG_MS
}

/// Shared fresh-tick liveness watchdog for all spot WebSocket sessions
/// (PolyBolt, RTDS, and Public Spot). Transport PING/PONG frames and lagged
/// ticks never refresh `last_data_rx`, preventing zombie fake-healthy streams.
struct SpotDataWatchdog {
    timeout: Duration,
    last_data_rx: Instant,
    saw_tick: bool,
    label: &'static str,
}

impl SpotDataWatchdog {
    fn new(timeout_secs: u64, label: &'static str) -> Self {
        Self {
            timeout: Duration::from_secs(timeout_secs),
            last_data_rx: Instant::now(),
            saw_tick: false,
            label,
        }
    }

    fn remaining_idle(&self) -> Duration {
        self.timeout
            .checked_sub(self.last_data_rx.elapsed())
            .unwrap_or(Duration::ZERO)
    }

    fn saw_tick(&self) -> bool {
        self.saw_tick
    }

    fn accept_tick(&mut self, trade_time_ms: i64, local_now_ms: i64, asset: &str) -> bool {
        if is_spot_tick_stale(trade_time_ms, local_now_ms) {
            tracing::warn!(
                target: "chainlink",
                source = self.label,
                asset,
                trade_time_ms,
                local_now_ms,
                max_lag_ms = MAX_SPOT_TRADE_TIME_LAG_MS,
                "dropping stale spot tick"
            );
            return false;
        }
        let silence_ms = self.last_data_rx.elapsed().as_millis();
        if self.saw_tick && silence_ms >= WS_SILENCE_LOG_MS {
            tracing::warn!(
                target: "chainlink",
                source = self.label,
                "ws gap silence_ms={silence_ms} asset={asset}"
            );
        }
        self.saw_tick = true;
        self.last_data_rx = Instant::now();
        true
    }
}
const WS_SILENCE_LOG_MS: u128 = 5_000;
/// Prefer native RTDS `crypto_prices_twap_sixty` when it ticked within this window.
const NATIVE_TWAP_PRECEDENCE_MS: i64 = 10_000;
/// PolyBolt connection limit: 64 channel+filter pairs per socket.
const MAX_SUBSCRIPTIONS_PER_CONN: usize = 64;

/// Parsed Chainlink price tick ready for `MarketHost::on_spot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainlinkTick {
    pub asset: String,
    pub price: Decimal,
    pub trade_time: i64,
    pub source: Option<String>,
}

/// Polymarket L2 CLOB credentials for PolyBolt authentication.
#[derive(Clone, PartialEq, Eq)]
struct ClobCreds {
    api_key: String,
    secret: String,
    passphrase: String,
}

impl ClobCreds {
    fn from_env() -> Option<Self> {
        let first_non_empty = |keys: &[&str]| -> Option<String> {
            keys.iter().find_map(|k| {
                std::env::var(k)
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
            })
        };
        let api_key = first_non_empty(&["POLYMARKET_API_KEY", "CLOB_API_KEY"])?;
        let secret = first_non_empty(&["POLYMARKET_SECRET", "CLOB_SECRET"])?;
        let passphrase = first_non_empty(&["POLYMARKET_PASSPHRASE", "CLOB_PASSPHRASE"])?;
        Some(Self {
            api_key,
            secret,
            passphrase,
        })
    }
}

fn private_key_from_env() -> Option<String> {
    std::env::var("POLYMARKET_PRIVATE_KEY")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

async fn derive_clob_creds_from_private_key(pk: &str) -> Result<ClobCreds, String> {
    let signer = LocalSigner::from_str(pk)
        .map_err(|e| format!("invalid POLYMARKET_PRIVATE_KEY: {e}"))?
        .with_chain_id(Some(polymarket_client_sdk_v2::POLYGON));
    let clob_url = ["POLYMARKET_CLOB_URL", "CLOB_API_URL"]
        .iter()
        .find_map(|k| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_else(|| "https://clob.polymarket.com".to_string());
    let client = ClobClient::new(
        &clob_url,
        ClobConfig::builder().use_server_time(true).build(),
    )
    .map_err(|e| format!("clob client init failed: {e}"))?;
    let derived = client
        .create_or_derive_api_key(&signer, None)
        .await
        .map_err(|e| format!("create_or_derive_api_key failed: {e}"))?;
    Ok(ClobCreds {
        api_key: derived.key().to_string(),
        secret: derived.secret().expose_secret().to_string(),
        passphrase: derived.passphrase().expose_secret().to_string(),
    })
}

/// Select effective PolyBolt L2 credentials.
///
/// When `POLYMARKET_PRIVATE_KEY` is configured, never fall back to static
/// `POLYMARKET_API_KEY/SECRET/PASSPHRASE` env vars (which may hold stale
/// Builder/Relayer keys that PolyBolt rejects with `auth_invalid`).
fn select_polybolt_creds(
    has_private_key: bool,
    derived: Option<ClobCreds>,
    static_env: Option<ClobCreds>,
) -> Option<ClobCreds> {
    if has_private_key { derived } else { static_env }
}

/// Normalize a PolyBolt (`btcusd`) or RTDS (`btc/usd`) symbol into the kernel's
/// uppercase base asset (`BTC`).
pub fn normalize_asset(symbol: &str) -> Option<String> {
    let clean = symbol.trim().to_ascii_uppercase();
    if clean.is_empty() {
        return None;
    }
    let base = clean
        .split_once('/')
        .map(|(b, _)| b)
        .or_else(|| clean.strip_suffix("USDT"))
        .or_else(|| clean.strip_suffix("USD"))
        .unwrap_or(clean.as_str())
        .trim();
    if base.is_empty() {
        None
    } else {
        Some(base.to_string())
    }
}

/// Format an uppercase asset (`BTC`) into PolyBolt's lowercase USD symbol (`btcusd`).
pub fn polybolt_symbol(asset: &str) -> String {
    let base = normalize_asset(asset).unwrap_or_else(|| asset.trim().to_ascii_uppercase());
    format!("{}usd", base.to_ascii_lowercase())
}

/// Format an uppercase asset (`BTC`) into RTDS Chainlink's slash symbol (`btc/usd`).
pub fn rtds_symbol(asset: &str) -> String {
    let base = normalize_asset(asset).unwrap_or_else(|| asset.trim().to_ascii_uppercase());
    format!("{}/usd", base.to_ascii_lowercase())
}

/// Build the PolyBolt L2 auth frame.
pub fn build_polybolt_auth_frame(api_key: &str, secret: &str, passphrase: &str) -> String {
    json!({
        "op": "auth",
        "rid": "a1",
        "auth": {
            "apiKey": api_key,
            "secret": secret,
            "passphrase": passphrase,
        }
    })
    .to_string()
}

/// Build a single PolyBolt batch subscribe frame for 60s Chainlink TWAP.
pub fn build_polybolt_twap_subscribe(assets: &[String]) -> String {
    let subs: Vec<Value> = assets
        .iter()
        .take(MAX_SUBSCRIPTIONS_PER_CONN)
        .map(|a| {
            json!({
                "channel": "price.crypto.twap",
                "filter": {
                    "symbol": polybolt_symbol(a),
                    "window_seconds": TWAP_WINDOW_SECS,
                }
            })
        })
        .collect();
    json!({
        "op": "subscribe",
        "rid": "s1",
        "subscriptions": subs,
    })
    .to_string()
}

/// Build an RTDS subscribe frame for `crypto_prices_twap_sixty` and
/// `crypto_prices_chainlink`.
///
/// Public RTDS keys subscriptions per topic, so sending multiple per-symbol
/// filter entries for the same topic collapses to a single symbol on the
/// server (leaving ETH/SOL silent while BTC streams). Subscribe unfiltered per
/// topic (`filters: ""`) and filter to the configured asset set locally.
pub fn build_rtds_subscribe(_assets: &[String]) -> String {
    json!({
        "action": "subscribe",
        "subscriptions": [
            {
                "topic": "crypto_prices_twap_sixty",
                "type": "*",
                "filters": "",
            },
            {
                "topic": "crypto_prices_chainlink",
                "type": "*",
                "filters": "",
            },
        ],
    })
    .to_string()
}

/// Normalize the configured asset list into the uppercase set accepted by the
/// RTDS reader loop. An empty set admits every parsed asset.
fn rtds_allowed_assets(assets: &[String]) -> HashSet<String> {
    assets.iter().filter_map(|a| normalize_asset(a)).collect()
}

/// Parse a decimal from either a JSON string or JSON number. If `allow_e18` is
/// true and the parsed value is >= 10^15 (RTDS E18 fixed-point TWAP), scale it
/// down by 10^18.
fn parse_decimal_value(v: &Value, allow_e18: bool) -> Option<Decimal> {
    let raw = match v {
        Value::String(s) => Decimal::from_str(s.trim()).ok()?,
        Value::Number(n) => Decimal::from_str(&n.to_string()).ok()?,
        _ => return None,
    };
    if raw <= Decimal::ZERO {
        return None;
    }
    if allow_e18 {
        // RTDS `crypto_prices_twap_sixty` encoded prices as 1e18 integers.
        let e15 = Decimal::from(1_000_000_000_000_000i64);
        let e18 = Decimal::from(1_000_000_000_000_000_000i64);
        if raw >= e15 {
            return Some((raw / e18).normalize());
        }
    }
    Some(raw.normalize())
}

/// Parse a PolyBolt data frame (`v == 1`, `channel == "price.crypto.twap"`).
///
/// For snapshot frames (`snapshot == true`), returns the latest point in
/// `payload.data`. For live frames, prefers `full_accuracy_value` over float
/// `value` as documented by Polymarket PolyBolt.
pub fn parse_polybolt_frame(text: &str) -> Option<ChainlinkTick> {
    let v: Value = serde_json::from_str(text).ok()?;
    parse_polybolt_value(&v)
}

/// [`parse_polybolt_frame`] on an already-parsed frame, so the socket loop
/// parses each text frame once.
pub fn parse_polybolt_value(v: &Value) -> Option<ChainlinkTick> {
    if v.get("v").and_then(Value::as_u64) != Some(1) {
        return None;
    }
    if v.get("channel").and_then(Value::as_str) != Some("price.crypto.twap") {
        return None;
    }
    let payload = v.get("payload")?;
    let asset = normalize_asset(payload.get("symbol")?.as_str()?)?;
    let source = payload
        .get("source")
        .and_then(Value::as_str)
        .map(str::to_string);

    if v.get("snapshot").and_then(Value::as_bool) == Some(true) {
        let data = payload.get("data")?.as_array()?;
        let latest = data
            .iter()
            .filter_map(|pt| {
                let ts = pt.get("timestamp")?.as_i64()?;
                let px = pt
                    .get("full_accuracy_value")
                    .and_then(|x| parse_decimal_value(x, false))
                    .or_else(|| pt.get("value").and_then(|x| parse_decimal_value(x, false)))?;
                Some((ts, px))
            })
            .max_by_key(|(ts, _)| *ts)?;
        return Some(ChainlinkTick {
            asset,
            price: latest.1,
            trade_time: latest.0,
            source,
        });
    }

    let price = payload
        .get("full_accuracy_value")
        .and_then(|x| parse_decimal_value(x, false))
        .or_else(|| {
            payload
                .get("value")
                .and_then(|x| parse_decimal_value(x, false))
        })?;
    let trade_time = payload
        .get("timestamp")
        .and_then(Value::as_i64)
        .or_else(|| v.get("ts").and_then(Value::as_i64))?;
    Some(ChainlinkTick {
        asset,
        price,
        trade_time,
        source,
    })
}

/// RTDS message classification: native 60s TWAP vs raw Chainlink tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtdsTick {
    Twap60(ChainlinkTick),
    RawChainlink(ChainlinkTick),
}

/// Parse a Polymarket RTDS `crypto_prices_twap_sixty` or
/// `crypto_prices_chainlink` frame.
pub fn parse_rtds_frame(text: &str) -> Option<RtdsTick> {
    let v: Value = serde_json::from_str(text).ok()?;
    let topic = v.get("topic")?.as_str()?;
    let is_twap = match topic {
        "crypto_prices_twap_sixty" => true,
        "crypto_prices_chainlink" => false,
        _ => return None,
    };
    let payload = v.get("payload")?;
    let asset = normalize_asset(payload.get("symbol")?.as_str()?)?;
    let price = payload
        .get("full_accuracy_value")
        .and_then(|x| parse_decimal_value(x, is_twap))
        .or_else(|| {
            payload
                .get("value")
                .and_then(|x| parse_decimal_value(x, is_twap))
        })?;
    let trade_time = payload
        .get("timestamp")
        .and_then(Value::as_i64)
        .or_else(|| v.get("timestamp").and_then(Value::as_i64))?;
    let tick = ChainlinkTick {
        asset,
        price,
        trade_time,
        source: Some("chainlink".to_string()),
    };
    if is_twap {
        Some(RtdsTick::Twap60(tick))
    } else {
        Some(RtdsTick::RawChainlink(tick))
    }
}

/// Build the Binance combined-stream URL for the configured assets (`btcusdt@bookTicker`, etc.).
pub fn build_binance_public_url(base: &str, assets: &[String]) -> String {
    let mut streams: Vec<String> = assets
        .iter()
        .filter_map(|a| normalize_asset(a))
        .map(|a| format!("{}usdt@bookTicker", a.to_ascii_lowercase()))
        .collect();
    streams.sort();
    streams.dedup();
    if streams.is_empty() {
        streams = vec![
            "btcusdt@bookTicker".into(),
            "ethusdt@bookTicker".into(),
            "solusdt@bookTicker".into(),
            "xrpusdt@bookTicker".into(),
        ];
    }
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}streams={}", streams.join("/"))
}

/// Build a Coinbase Exchange public ticker subscribe frame for the configured assets.
pub fn build_coinbase_subscribe(assets: &[String]) -> String {
    let mut products: Vec<String> = assets
        .iter()
        .filter_map(|a| normalize_asset(a))
        .map(|a| format!("{a}-USD"))
        .collect();
    products.sort();
    products.dedup();
    if products.is_empty() {
        products = vec![
            "BTC-USD".into(),
            "ETH-USD".into(),
            "SOL-USD".into(),
            "XRP-USD".into(),
        ];
    }
    json!({
        "type": "subscribe",
        "product_ids": products,
        "channels": ["ticker"],
    })
    .to_string()
}

/// Parse a Binance combined-stream `bookTicker` frame into a raw spot tick
/// using the `(best_bid + best_ask) / 2` midpoint.
pub fn parse_binance_public_frame(text: &str, now_ms: i64) -> Option<ChainlinkTick> {
    let v: Value = serde_json::from_str(text).ok()?;
    let data = v.get("data").unwrap_or(&v);
    let sym = data.get("s").and_then(Value::as_str)?;
    let asset = normalize_asset(sym)?;
    let bid = data.get("b").and_then(|x| parse_decimal_value(x, false))?;
    let ask = data.get("a").and_then(|x| parse_decimal_value(x, false))?;
    let mid = ((bid + ask) / Decimal::from(2)).round_dp(8).normalize();
    let trade_time = data
        .get("E")
        .and_then(Value::as_i64)
        .or_else(|| data.get("T").and_then(Value::as_i64))
        .unwrap_or(now_ms);
    Some(ChainlinkTick {
        asset,
        price: mid,
        trade_time,
        source: Some("binance_public_twap60".to_string()),
    })
}

/// Parse a Coinbase Exchange `ticker` frame into a raw spot tick.
pub fn parse_coinbase_public_frame(text: &str, now_ms: i64) -> Option<ChainlinkTick> {
    let v: Value = serde_json::from_str(text).ok()?;
    if v.get("type").and_then(Value::as_str) != Some("ticker") {
        return None;
    }
    let product_id = v.get("product_id").and_then(Value::as_str)?;
    let asset = normalize_asset(product_id.split('-').next()?)?;
    let price = v.get("price").and_then(|x| parse_decimal_value(x, false))?;
    let trade_time = now_ms;
    Some(ChainlinkTick {
        asset,
        price,
        trade_time,
        source: Some("coinbase_public_twap60".to_string()),
    })
}

/// Step-function 60-second time-weighted average price (TWAP) tracker.
/// Used only as a local fallback when raw `crypto_prices_chainlink` ticks arrive
/// without native `crypto_prices_twap_sixty` frames.
#[derive(Debug, Default)]
pub struct TwapWindow {
    samples: VecDeque<(i64, Decimal)>,
}

impl TwapWindow {
    pub fn push(&mut self, ts_ms: i64, price: Decimal) {
        if let Some((last_ts, _)) = self.samples.back()
            && ts_ms < *last_ts
        {
            return;
        }
        self.samples.push_back((ts_ms, price));
        let cutoff = ts_ms.saturating_sub(TWAP_WINDOW_MS);
        // Keep one sample at or before `cutoff` to anchor the left boundary.
        while self.samples.len() >= 2 && self.samples[1].0 <= cutoff {
            self.samples.pop_front();
        }
    }

    /// Compute the time-weighted average over `[now_ms - 60_000, now_ms]`.
    pub fn twap_60s(&self, now_ms: i64) -> Option<Decimal> {
        if self.samples.is_empty() {
            return None;
        }
        if self.samples.len() == 1 {
            return Some(self.samples[0].1);
        }
        let start = now_ms.saturating_sub(TWAP_WINDOW_MS);
        let mut weighted_sum = Decimal::ZERO;
        let mut total_ms: i64 = 0;

        for i in 0..self.samples.len() {
            let (t0, px) = self.samples[i];
            let t1 = if i + 1 < self.samples.len() {
                self.samples[i + 1].0
            } else {
                now_ms
            };
            let seg_start = t0.max(start);
            let seg_end = t1.min(now_ms);
            if seg_end > seg_start {
                let dt = seg_end - seg_start;
                weighted_sum += px * Decimal::from(dt);
                total_ms += dt;
            }
        }
        if total_ms > 0 {
            Some(
                (weighted_sum / Decimal::from(total_ms))
                    .round_dp(8)
                    .normalize(),
            )
        } else {
            self.samples.back().map(|(_, px)| *px)
        }
    }
}

/// How often to poll `MarketHost::spot_assets()` so changing trading pairs in
/// WebUI dynamically re-subscribes the Chainlink TWAP and companion raw spot
/// streams without restarting the kernel.
const ASSET_POLL_SEC: u64 = 2;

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

/// Run the Chainlink 60s TWAP feed loop forever.
///
/// Emits each 60-second average price update to `MarketHost::on_spot` with the
/// oracle timestamp as `trade_time`. Subscribed assets dynamically track
/// `MarketHost::spot_assets()` (falling back to `initial_assets` only when the
/// host returns `None`).
pub async fn chainlink_twap_loop(
    host: std::sync::Arc<dyn MarketHost>,
    initial_assets: Vec<String>,
) -> ! {
    let mut attempt: u32 = 0;
    let mut public_source_idx: usize = 0;
    let mut polybolt_backoff_until: Option<Instant> = None;
    let mut last_rejected_creds: Option<ClobCreds> = None;
    let mut last_rejected_pk: Option<String> = None;
    let mut derived_cache: Option<(String, ClobCreds)> = None;
    let mut logged_idle = false;
    loop {
        let assets = resolve_active_spot_assets(host.spot_assets().await, &initial_assets);
        if assets.is_empty() {
            if !logged_idle {
                tracing::info!(
                    target: "chainlink",
                    "no trading assets selected — TWAP feed idling until assets are enabled"
                );
                logged_idle = true;
            }
            tokio::time::sleep(Duration::from_secs(ASSET_POLL_SEC)).await;
            continue;
        }
        logged_idle = false;

        if polybolt_backoff_until.is_some_and(|until| Instant::now() >= until) {
            polybolt_backoff_until = None;
            last_rejected_pk = None;
            last_rejected_creds = None;
        }
        let env_pk = private_key_from_env();
        let mut derived_creds: Option<ClobCreds> = None;
        if let Some(ref pk) = env_pk {
            if last_rejected_pk.as_deref() != Some(pk.as_str()) {
                if let Some((cached_pk, cached_creds)) = derived_cache.as_ref()
                    && cached_pk == pk
                {
                    derived_creds = Some(cached_creds.clone());
                } else {
                    match derive_clob_creds_from_private_key(pk).await {
                        Ok(derived) => {
                            tracing::info!(
                                target: "chainlink",
                                "derived PolyBolt CLOB L2 credentials from POLYMARKET_PRIVATE_KEY automatically"
                            );
                            derived_cache = Some((pk.clone(), derived.clone()));
                            derived_creds = Some(derived);
                            polybolt_backoff_until = None;
                            last_rejected_creds = None;
                            last_rejected_pk = None;
                        }
                        Err(e) => {
                            tracing::warn!(
                                target: "chainlink",
                                "auto-derive CLOB L2 credentials from POLYMARKET_PRIVATE_KEY failed: {e}; falling back to public spot 60s TWAP for 2m before retrying"
                            );
                            last_rejected_pk = Some(pk.clone());
                            polybolt_backoff_until =
                                Some(Instant::now() + Duration::from_secs(120));
                        }
                    }
                }
            }
        } else {
            derived_cache = None;
            last_rejected_pk = None;
        }
        let creds = select_polybolt_creds(env_pk.is_some(), derived_creds, ClobCreds::from_env());
        if creds.is_some() && last_rejected_creds.as_ref() != creds.as_ref() {
            polybolt_backoff_until = None;
            last_rejected_creds = None;
        }
        let polybolt_ready =
            creds.is_some() && polybolt_backoff_until.is_none_or(|until| Instant::now() >= until);
        let outcome = if polybolt_ready {
            let c = creds.as_ref().expect("checked is_some");
            let url = std::env::var("CHAINLINK_WS_URL")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| POLYBOLT_WS_URL.to_string());
            let raw_cex_enabled = std::env::var("BK_RAW_CEX_SPOT")
                .ok()
                .map(|v| {
                    !matches!(
                        v.trim().to_ascii_lowercase().as_str(),
                        "0" | "false" | "off" | "no"
                    )
                })
                .unwrap_or(true);
            let companion = raw_cex_enabled.then(|| {
                let h = std::sync::Arc::clone(&host);
                let a = assets.clone();
                tokio::spawn(async move {
                    run_raw_cex_companion_loop(h, a).await;
                })
            });
            let res = run_polybolt_session(&host, &url, &assets, &initial_assets, c).await;
            if let Some(handle) = companion {
                handle.abort();
            }
            res
        } else if let Some(rtds_url) = std::env::var("CHAINLINK_RTDS_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
        {
            tracing::info!(
                target: "chainlink",
                "using explicit CHAINLINK_RTDS_URL ({rtds_url})"
            );
            run_rtds_session(&host, &rtds_url, &assets, &initial_assets).await
        } else {
            let source = if public_source_idx.is_multiple_of(2) {
                PublicSpotSource::Binance
            } else {
                PublicSpotSource::Coinbase
            };
            tracing::info!(
                target: "chainlink",
                "using credential-free public spot 60s TWAP fallback (source={source:?}); configure POLYMARKET_PRIVATE_KEY (or CLOB L2 credentials) for official PolyBolt price.crypto.twap"
            );
            let res = run_public_spot_session(
                &host,
                source,
                &assets,
                &initial_assets,
                last_rejected_creds.as_ref(),
                last_rejected_pk.as_deref(),
                polybolt_backoff_until,
            )
            .await;
            if matches!(res, SessionEnd::Error) {
                public_source_idx = public_source_idx.wrapping_add(1);
            }
            res
        };

        match outcome {
            SessionEnd::AssetsChanged => {
                attempt = 0;
            }
            SessionEnd::CredentialsHotReloaded => {
                polybolt_backoff_until = None;
                last_rejected_creds = None;
                last_rejected_pk = None;
                attempt = 0;
            }
            SessionEnd::AuthRejected(reason) => {
                tracing::warn!(
                    target: "chainlink",
                    "PolyBolt rejected credentials/policy ({reason}); falling back to public spot 60s TWAP for 5m before retrying PolyBolt"
                );
                last_rejected_creds = creds;
                if env_pk.is_some() {
                    derived_cache = None;
                    last_rejected_pk = env_pk;
                }
                polybolt_backoff_until = Some(Instant::now() + Duration::from_secs(300));
                attempt = 0;
            }
            SessionEnd::ServerDrain => {
                tracing::info!(
                    target: "chainlink",
                    "server draining (4003) — reconnecting in {DRAIN_RECONNECT_SEC}s"
                );
                tokio::time::sleep(Duration::from_secs(DRAIN_RECONNECT_SEC)).await;
                attempt = 0;
            }
            SessionEnd::HealthyThenDisconnected => {
                attempt = 0;
                tokio::time::sleep(Duration::from_secs(RECONNECT_MIN_SEC)).await;
            }
            SessionEnd::Error => {
                if polybolt_ready && attempt >= 2 {
                    tracing::warn!(
                        target: "chainlink",
                        "PolyBolt unavailable after {attempt} retries — falling back to public spot 60s TWAP for 2m"
                    );
                    polybolt_backoff_until = Some(Instant::now() + Duration::from_secs(120));
                    attempt = 0;
                    continue;
                }
                let pause = (RECONNECT_MIN_SEC.saturating_mul(1u64 << attempt.min(4)))
                    .min(RECONNECT_MAX_SEC);
                attempt = attempt.saturating_add(1);
                tokio::time::sleep(Duration::from_secs(pause)).await;
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum PublicSpotSource {
    Binance,
    Coinbase,
}

async fn run_public_spot_session(
    host: &std::sync::Arc<dyn MarketHost>,
    source: PublicSpotSource,
    assets: &[String],
    fallback_assets: &[String],
    rejected_creds: Option<&ClobCreds>,
    rejected_pk: Option<&str>,
    polybolt_backoff_until: Option<Instant>,
) -> SessionEnd {
    let started = Instant::now();
    let url = match source {
        PublicSpotSource::Binance => {
            let base = std::env::var("CHAINLINK_PUBLIC_SPOT_URL")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| BINANCE_PUBLIC_WS_BASE.to_string());
            build_binance_public_url(&base, assets)
        }
        PublicSpotSource::Coinbase => COINBASE_PUBLIC_WS_URL.to_string(),
    };
    let (ws, _) = match crate::proxy::connect(&url).await {
        Ok(ok) => ok,
        Err(e) => {
            tracing::warn!(target: "chainlink", "public spot ({source:?}) connect failed: {e}");
            return SessionEnd::Error;
        }
    };
    let (mut write, mut read) = ws.split();
    if matches!(source, PublicSpotSource::Coinbase) {
        let sub_frame = build_coinbase_subscribe(assets);
        if let Err(e) = write.send(Message::text(sub_frame)).await {
            tracing::warn!(target: "chainlink", "coinbase subscribe send failed: {e}");
            return SessionEnd::Error;
        }
    }

    emit_connected_marker(host).await;
    tracing::info!(
        target: "chainlink",
        "connected to public spot 60s TWAP fallback ({source:?}) for {} asset(s)",
        assets.len()
    );

    let mut ping = tokio::time::interval(Duration::from_secs(POLYBOLT_PING_SEC));
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ping.tick().await;

    let mut cred_poll = tokio::time::interval(Duration::from_secs(2));
    cred_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    cred_poll.tick().await;

    let mut watchdog = SpotDataWatchdog::new(RTDS_DATA_IDLE_TIMEOUT_SEC, "public_spot");
    let allowed_assets = rtds_allowed_assets(assets);
    let mut twap_windows: HashMap<String, TwapWindow> = HashMap::new();
    let mut last_emit_ms: HashMap<String, i64> = HashMap::new();
    let mut last_raw_emit_ms: HashMap<String, i64> = HashMap::new();

    loop {
        let idle = watchdog.remaining_idle();
        tokio::select! {
            _ = cred_poll.tick() => {
                let latest = resolve_active_spot_assets(host.spot_assets().await, fallback_assets);
                if latest.as_slice() != assets {
                    tracing::info!(
                        target: "chainlink",
                        old = ?assets,
                        new = ?latest,
                        "trading assets changed — reconnecting public spot ({source:?}) TWAP fallback"
                    );
                    return SessionEnd::AssetsChanged;
                }
                let fresh_pk = private_key_from_env();
                let backoff_expired =
                    polybolt_backoff_until.is_some_and(|until| Instant::now() >= until);
                let pk_upgraded = fresh_pk.as_deref().is_some_and(|pk| rejected_pk != Some(pk));
                let l2_upgraded = fresh_pk.is_none()
                    && ClobCreds::from_env().is_some_and(|c| rejected_creds != Some(&c));
                let retry_due =
                    backoff_expired && (fresh_pk.is_some() || ClobCreds::from_env().is_some());
                if pk_upgraded || l2_upgraded || retry_due {
                    tracing::info!(
                        target: "chainlink",
                        "PolyBolt credentials ready — upgrading from public spot ({source:?}) fallback to official PolyBolt price.crypto.twap"
                    );
                    return SessionEnd::CredentialsHotReloaded;
                }
            }
            _ = ping.tick() => {
                if let Err(e) = write.send(Message::Ping(Vec::new().into())).await {
                    tracing::warn!(target: "chainlink", "public spot ({source:?}) ping failed: {e}");
                    break;
                }
            }
            _ = tokio::time::sleep(idle) => {
                tracing::warn!(
                    target: "chainlink",
                    "public spot ({source:?}) data idle timeout after {RTDS_DATA_IDLE_TIMEOUT_SEC}s — switching source"
                );
                break;
            }
            next = read.next() => {
                match next {
                    Some(Ok(Message::Text(txt))) => {
                        let now = blitzkrieg_bk_contract::net::now_ms();
                        let parsed = match source {
                            PublicSpotSource::Binance => parse_binance_public_frame(&txt, now),
                            PublicSpotSource::Coinbase => parse_coinbase_public_frame(&txt, now),
                        };
                        if let Some(tick) = parsed {
                            if !watchdog.accept_tick(tick.trade_time, now, &tick.asset) {
                                continue;
                            }
                            if !allowed_assets.is_empty() && !allowed_assets.contains(&tick.asset) {
                                continue;
                            }
                            // Fast microstructure plane: emit zero-lag raw CEX tick
                            // (`{ASSET}:RAW`) so regime guards, Quote Fade, and Asian
                            // Fair Value see live spot without 30s TWAP group delay.
                            let should_emit_raw = last_raw_emit_ms
                                .get(&tick.asset)
                                .is_none_or(|&prev| now.saturating_sub(prev) >= RAW_SPOT_EMIT_MIN_MS);
                            if should_emit_raw {
                                last_raw_emit_ms.insert(tick.asset.clone(), now);
                                host.on_spot(SpotUpdate {
                                    asset: format!("{}{RAW_SPOT_SUFFIX}", tick.asset),
                                    price: tick.price,
                                    ts_ms: now,
                                    trade_time: Some(tick.trade_time),
                                })
                                .await;
                            }
                            let win = twap_windows.entry(tick.asset.clone()).or_default();
                            win.push(tick.trade_time, tick.price);
                            let should_emit = last_emit_ms
                                .get(&tick.asset)
                                .is_none_or(|&prev| now.saturating_sub(prev) >= PUBLIC_SPOT_EMIT_MIN_MS);
                            if should_emit && let Some(avg) = win.twap_60s(tick.trade_time) {
                                last_emit_ms.insert(tick.asset.clone(), now);
                                host.on_spot(SpotUpdate {
                                    asset: tick.asset,
                                    price: avg,
                                    ts_ms: now,
                                    trade_time: Some(tick.trade_time),
                                })
                                .await;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        let _ = write.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }

    if started.elapsed() > Duration::from_secs(60) && watchdog.saw_tick() {
        SessionEnd::HealthyThenDisconnected
    } else {
        SessionEnd::Error
    }
}

/// Companion raw-spot loop spawned alongside PolyBolt in Live mode so the
/// kernel receives BOTH official PolyBolt Chainlink 60s TWAP AND zero-lag raw
/// CEX spot (`{ASSET}:RAW`) simultaneously.
async fn run_raw_cex_companion_loop(host: std::sync::Arc<dyn MarketHost>, assets: Vec<String>) {
    let mut source_idx: u64 = 0;
    let mut backoff = RECONNECT_MIN_SEC;
    loop {
        let source = if source_idx.is_multiple_of(2) {
            PublicSpotSource::Binance
        } else {
            PublicSpotSource::Coinbase
        };
        let healthy = run_raw_cex_session(&host, source, &assets).await;
        if healthy {
            backoff = RECONNECT_MIN_SEC;
        } else {
            source_idx = source_idx.wrapping_add(1);
            tokio::time::sleep(Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(RECONNECT_MAX_SEC);
        }
    }
}

async fn run_raw_cex_session(
    host: &std::sync::Arc<dyn MarketHost>,
    source: PublicSpotSource,
    assets: &[String],
) -> bool {
    let url = match source {
        PublicSpotSource::Binance => {
            let base = std::env::var("CHAINLINK_PUBLIC_SPOT_URL")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| BINANCE_PUBLIC_WS_BASE.to_string());
            build_binance_public_url(&base, assets)
        }
        PublicSpotSource::Coinbase => COINBASE_PUBLIC_WS_URL.to_string(),
    };
    let (ws, _) = match crate::proxy::connect(&url).await {
        Ok(pair) => pair,
        Err(e) => {
            tracing::debug!(
                target: "chainlink",
                "raw CEX companion ({source:?}) connect failed: {e}"
            );
            return false;
        }
    };
    let (mut write, mut read) = ws.split();
    if matches!(source, PublicSpotSource::Coinbase) {
        let sub = build_coinbase_subscribe(assets);
        if write.send(Message::text(sub)).await.is_err() {
            return false;
        }
    }
    let allowed_assets: HashSet<String> = assets.iter().map(|a| a.to_uppercase()).collect();
    let mut last_raw_emit_ms: HashMap<String, i64> = HashMap::new();
    let mut watchdog = SpotDataWatchdog::new(
        RTDS_DATA_IDLE_TIMEOUT_SEC,
        match source {
            PublicSpotSource::Binance => "binance-raw",
            PublicSpotSource::Coinbase => "coinbase-raw",
        },
    );
    let started = Instant::now();
    loop {
        let idle = watchdog.remaining_idle();
        tokio::select! {
            _ = tokio::time::sleep(idle) => {
                break;
            }
            next = read.next() => {
                match next {
                    Some(Ok(Message::Text(txt))) => {
                        let now = blitzkrieg_bk_contract::net::now_ms();
                        let parsed = match source {
                            PublicSpotSource::Binance => parse_binance_public_frame(&txt, now),
                            PublicSpotSource::Coinbase => parse_coinbase_public_frame(&txt, now),
                        };
                        if let Some(tick) = parsed {
                            if !watchdog.accept_tick(tick.trade_time, now, &tick.asset) {
                                continue;
                            }
                            if !allowed_assets.is_empty() && !allowed_assets.contains(&tick.asset) {
                                continue;
                            }
                            let should_emit_raw = last_raw_emit_ms
                                .get(&tick.asset)
                                .is_none_or(|&prev| now.saturating_sub(prev) >= RAW_SPOT_EMIT_MIN_MS);
                            if should_emit_raw {
                                last_raw_emit_ms.insert(tick.asset.clone(), now);
                                host.on_spot(SpotUpdate {
                                    asset: format!("{}{RAW_SPOT_SUFFIX}", tick.asset),
                                    price: tick.price,
                                    ts_ms: now,
                                    trade_time: Some(tick.trade_time),
                                })
                                .await;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        let _ = write.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
    started.elapsed() > Duration::from_secs(60) && watchdog.saw_tick()
}

enum SessionEnd {
    AssetsChanged,
    CredentialsHotReloaded,
    AuthRejected(String),
    ServerDrain,
    HealthyThenDisconnected,
    Error,
}

async fn emit_connected_marker(host: &std::sync::Arc<dyn MarketHost>) {
    host.on_spot(SpotUpdate {
        asset: "__connect__".into(),
        price: Decimal::ZERO,
        ts_ms: blitzkrieg_bk_contract::net::now_ms(),
        trade_time: None,
    })
    .await;
}

async fn run_polybolt_session(
    host: &std::sync::Arc<dyn MarketHost>,
    url: &str,
    assets: &[String],
    fallback_assets: &[String],
    creds: &ClobCreds,
) -> SessionEnd {
    let started = Instant::now();
    let (ws, _) = match crate::proxy::connect(url).await {
        Ok(ok) => ok,
        Err(e) => {
            tracing::warn!(target: "chainlink", "polybolt connect failed: {e}");
            return SessionEnd::Error;
        }
    };
    let (mut write, mut read) = ws.split();

    let auth_frame = build_polybolt_auth_frame(&creds.api_key, &creds.secret, &creds.passphrase);
    if let Err(e) = write.send(Message::text(auth_frame)).await {
        tracing::warn!(target: "chainlink", "polybolt auth send failed: {e}");
        return SessionEnd::Error;
    }

    // Wait for {"op":"authed"} within 10s.
    let auth_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let Some(rem) = auth_deadline.checked_duration_since(Instant::now()) else {
            tracing::warn!(target: "chainlink", "polybolt auth timed out");
            return SessionEnd::Error;
        };
        match tokio::time::timeout(rem, read.next()).await {
            Ok(Some(Ok(Message::Text(txt)))) => {
                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                    match v.get("op").and_then(Value::as_str) {
                        Some("authed") => break,
                        Some("error") => {
                            let code = v.get("code").and_then(Value::as_str).unwrap_or("unknown");
                            if code == "auth_unavailable" {
                                tracing::warn!(target: "chainlink", "polybolt auth_unavailable — retrying on fresh socket");
                                return SessionEnd::Error;
                            }
                            return SessionEnd::AuthRejected(code.to_string());
                        }
                        _ => {}
                    }
                }
            }
            Ok(Some(Ok(Message::Ping(p)))) => {
                let _ = write.send(Message::Pong(p)).await;
            }
            Ok(Some(Ok(Message::Close(f)))) => {
                let code = f.as_ref().map(|c| u16::from(c.code));
                if matches!(code, Some(4001 | 4008)) {
                    return SessionEnd::AuthRejected(format!("close {}", code.unwrap()));
                }
                return SessionEnd::Error;
            }
            Ok(Some(Err(e))) => {
                tracing::warn!(target: "chainlink", "polybolt auth read error: {e}");
                return SessionEnd::Error;
            }
            Ok(None) | Err(_) => return SessionEnd::Error,
            _ => {}
        }
    }

    let sub_frame = build_polybolt_twap_subscribe(assets);
    if let Err(e) = write.send(Message::text(sub_frame)).await {
        tracing::warn!(target: "chainlink", "polybolt subscribe send failed: {e}");
        return SessionEnd::Error;
    }

    emit_connected_marker(host).await;
    tracing::info!(
        target: "chainlink",
        "connected to PolyBolt price.crypto.twap ({TWAP_WINDOW_SECS}s) for {} asset(s)",
        assets.len().min(MAX_SUBSCRIPTIONS_PER_CONN)
    );

    let mut ping = tokio::time::interval(Duration::from_secs(POLYBOLT_PING_SEC));
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ping.tick().await;

    let mut asset_poll = tokio::time::interval(Duration::from_secs(ASSET_POLL_SEC));
    asset_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    asset_poll.tick().await;

    let mut watchdog = SpotDataWatchdog::new(POLYBOLT_DATA_IDLE_TIMEOUT_SEC, "polybolt");

    loop {
        let idle = watchdog.remaining_idle();
        tokio::select! {
            _ = asset_poll.tick() => {
                let latest = resolve_active_spot_assets(host.spot_assets().await, fallback_assets);
                if latest.as_slice() != assets {
                    tracing::info!(
                        target: "chainlink",
                        old = ?assets,
                        new = ?latest,
                        "trading assets changed — reconnecting PolyBolt TWAP stream"
                    );
                    return SessionEnd::AssetsChanged;
                }
            }
            _ = ping.tick() => {
                if let Err(e) = write.send(Message::text(r#"{"op":"ping"}"#)).await {
                    tracing::warn!(target: "chainlink", "polybolt ping failed: {e}");
                    break;
                }
            }
            _ = tokio::time::sleep(idle) => {
                tracing::warn!(
                    target: "chainlink",
                    "polybolt data idle timeout after {POLYBOLT_DATA_IDLE_TIMEOUT_SEC}s (no fresh price ticks) — reconnecting"
                );
                break;
            }
            next = read.next() => {
                match next {
                    Some(Ok(Message::Text(txt))) => {
                        let parsed = serde_json::from_str::<Value>(&txt).ok();
                        if let Some(v) = parsed.as_ref() {
                            if let Some(op) = v.get("op").and_then(Value::as_str) {
                                match op {
                                    "subscribed" => {
                                        let ch = v.get("channel").and_then(Value::as_str).unwrap_or("");
                                        let prov = v.get("provider").and_then(Value::as_str).unwrap_or("chainlink");
                                        tracing::info!(target: "chainlink", "subscribed channel={ch} provider={prov}");
                                        continue;
                                    }
                                    "pong" => {
                                        continue;
                                    }
                                    "error" => {
                                        let code = v.get("code").and_then(Value::as_str).unwrap_or("unknown");
                                        tracing::warn!(target: "chainlink", "polybolt server error: {code}");
                                        if matches!(code, "auth_invalid" | "bad_op" | "bad_channel" | "bad_filter" | "sub_limit" | "rate_limited" | "auth_attempts") {
                                            return SessionEnd::AuthRejected(code.to_string());
                                        }
                                        continue;
                                    }
                                    _ => {}
                                }
                            }
                            if let Some(dropped) = v.get("dropped").and_then(Value::as_u64)
                                && dropped > 0
                            {
                                tracing::warn!(target: "chainlink", "polybolt dropped={dropped} frames");
                            }
                        }
                        if let Some(tick) = parsed.as_ref().and_then(parse_polybolt_value) {
                            let local_now = blitzkrieg_bk_contract::net::now_ms();
                            if !watchdog.accept_tick(tick.trade_time, local_now, &tick.asset) {
                                continue;
                            }
                            host.on_spot(SpotUpdate {
                                asset: tick.asset,
                                price: tick.price,
                                ts_ms: local_now,
                                trade_time: Some(tick.trade_time),
                            })
                            .await;
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        let _ = write.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(f))) => {
                        let code = f.as_ref().map(|c| u16::from(c.code));
                        tracing::warn!(target: "chainlink", "polybolt closed code={code:?}");
                        return match code {
                            Some(4001 | 4008) => SessionEnd::AuthRejected(format!("close {}", code.unwrap())),
                            Some(4003) => SessionEnd::ServerDrain,
                            _ => if started.elapsed() > Duration::from_secs(60) {
                                SessionEnd::HealthyThenDisconnected
                            } else {
                                SessionEnd::Error
                            },
                        };
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        tracing::warn!(target: "chainlink", "polybolt ws error: {e}");
                        break;
                    }
                    None => break,
                }
            }
        }
    }

    if started.elapsed() > Duration::from_secs(60) {
        SessionEnd::HealthyThenDisconnected
    } else {
        SessionEnd::Error
    }
}

async fn run_rtds_session(
    host: &std::sync::Arc<dyn MarketHost>,
    url: &str,
    assets: &[String],
    fallback_assets: &[String],
) -> SessionEnd {
    let started = Instant::now();
    let (ws, _) = match crate::proxy::connect(url).await {
        Ok(ok) => ok,
        Err(e) => {
            tracing::warn!(target: "chainlink", "rtds connect failed: {e}");
            return SessionEnd::Error;
        }
    };
    let (mut write, mut read) = ws.split();
    let sub_frame = build_rtds_subscribe(assets);
    if let Err(e) = write.send(Message::text(sub_frame)).await {
        tracing::warn!(target: "chainlink", "rtds subscribe send failed: {e}");
        return SessionEnd::Error;
    }

    emit_connected_marker(host).await;
    tracing::info!(
        target: "chainlink",
        "connected to RTDS fallback (crypto_prices_twap_sixty + crypto_prices_chainlink) for {} asset(s)",
        assets.len()
    );

    let mut ping = tokio::time::interval(Duration::from_secs(RTDS_PING_SEC));
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ping.tick().await;

    let mut asset_poll = tokio::time::interval(Duration::from_secs(ASSET_POLL_SEC));
    asset_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    asset_poll.tick().await;

    let mut watchdog = SpotDataWatchdog::new(RTDS_DATA_IDLE_TIMEOUT_SEC, "rtds");
    let allowed_assets = rtds_allowed_assets(assets);
    let mut twap_windows: HashMap<String, TwapWindow> = HashMap::new();
    let mut last_native_twap_ms: HashMap<String, i64> = HashMap::new();

    loop {
        let idle = watchdog.remaining_idle();
        tokio::select! {
            _ = asset_poll.tick() => {
                let latest = resolve_active_spot_assets(host.spot_assets().await, fallback_assets);
                if latest.as_slice() != assets {
                    tracing::info!(
                        target: "chainlink",
                        old = ?assets,
                        new = ?latest,
                        "trading assets changed — reconnecting RTDS stream"
                    );
                    return SessionEnd::AssetsChanged;
                }
            }
            _ = ping.tick() => {
                if let Err(e) = write.send(Message::text("PING")).await {
                    tracing::warn!(target: "chainlink", "rtds PING failed: {e}");
                    break;
                }
            }
            _ = tokio::time::sleep(idle) => {
                tracing::warn!(
                    target: "chainlink",
                    "rtds data idle timeout after {RTDS_DATA_IDLE_TIMEOUT_SEC}s (no price ticks) — reconnecting"
                );
                break;
            }
            next = read.next() => {
                match next {
                    Some(Ok(Message::Text(txt))) => {
                        let trimmed = txt.trim();
                        if trimmed.eq_ignore_ascii_case("PONG")
                            || trimmed.eq_ignore_ascii_case("PING")
                        {
                            continue;
                        }
                        if let Ok(v) = serde_json::from_str::<Value>(&txt)
                            && let Some(code) = v.get("statusCode").and_then(Value::as_u64)
                            && code >= 400
                        {
                            let msg = v
                                .get("body")
                                .and_then(|b| b.get("message"))
                                .and_then(Value::as_str)
                                .unwrap_or("unknown");
                            tracing::warn!(
                                target: "chainlink",
                                "rtds server rejected subscription statusCode={code} message={msg}"
                            );
                            break;
                        }
                        if let Some(parsed) = parse_rtds_frame(&txt) {
                            let now = blitzkrieg_bk_contract::net::now_ms();
                            let (tick_asset, tick_time) = match &parsed {
                                RtdsTick::Twap60(t) | RtdsTick::RawChainlink(t) => (&t.asset, t.trade_time),
                            };
                            if !watchdog.accept_tick(tick_time, now, tick_asset) {
                                continue;
                            }
                            if !allowed_assets.is_empty() && !allowed_assets.contains(tick_asset) {
                                continue;
                            }
                            let emit = match parsed {
                                RtdsTick::Twap60(tick) => {
                                    last_native_twap_ms.insert(tick.asset.clone(), now);
                                    Some(tick)
                                }
                                RtdsTick::RawChainlink(tick) => {
                                    let win = twap_windows.entry(tick.asset.clone()).or_default();
                                    win.push(tick.trade_time, tick.price);
                                    let native_fresh = last_native_twap_ms
                                        .get(&tick.asset)
                                        .is_some_and(|&t| now.saturating_sub(t) < NATIVE_TWAP_PRECEDENCE_MS);
                                    if native_fresh {
                                        None
                                    } else {
                                        win.twap_60s(tick.trade_time).map(|avg| ChainlinkTick {
                                            asset: tick.asset,
                                            price: avg,
                                            trade_time: tick.trade_time,
                                            source: tick.source,
                                        })
                                    }
                                }
                            };
                            if let Some(tick) = emit {

                                host.on_spot(SpotUpdate {
                                    asset: tick.asset,
                                    price: tick.price,
                                    ts_ms: now,
                                    trade_time: Some(tick.trade_time),
                                })
                                .await;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        let _ = write.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }

    if started.elapsed() > Duration::from_secs(60) {
        SessionEnd::HealthyThenDisconnected
    } else {
        SessionEnd::Error
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_polybolt_and_rtds_symbols() {
        assert_eq!(normalize_asset("btcusd").as_deref(), Some("BTC"));
        assert_eq!(normalize_asset("eth/usd").as_deref(), Some("ETH"));
        assert_eq!(normalize_asset("SOL/USD").as_deref(), Some("SOL"));
        assert_eq!(normalize_asset("xrpusdt").as_deref(), Some("XRP"));
        assert_eq!(normalize_asset(""), None);
        assert_eq!(polybolt_symbol("BTC"), "btcusd");
        assert_eq!(rtds_symbol("ETH"), "eth/usd");
    }

    #[test]
    fn parses_polybolt_live_twap_frame_with_exact_decimal() {
        let msg = r#"{"v":1,"channel":"price.crypto.twap","seq":2,"ts":1792143001050,"payload":{"symbol":"btcusd","value":64131.5,"full_accuracy_value":"64131.50001234","timestamp":1792143001000,"source":"chainlink"}}"#;
        let tick = parse_polybolt_frame(msg).expect("live twap frame");
        assert_eq!(tick.asset, "BTC");
        assert_eq!(tick.price, Decimal::from_str("64131.50001234").unwrap());
        assert_eq!(tick.trade_time, 1_792_143_001_000);
        assert_eq!(tick.source.as_deref(), Some("chainlink"));
    }

    #[test]
    fn parses_polybolt_snapshot_picking_latest_point() {
        let msg = r#"{"v":1,"channel":"price.crypto.twap","seq":1,"ts":1792143000120,"snapshot":true,"payload":{"symbol":"ethusd","source":"chainlink","data":[{"timestamp":1792142999000,"value":3100.0,"full_accuracy_value":"3100.10000000"},{"timestamp":1792143000000,"value":3102.25,"full_accuracy_value":"3102.25000000"}]}}"#;
        let tick = parse_polybolt_frame(msg).expect("snapshot twap frame");
        assert_eq!(tick.asset, "ETH");
        assert_eq!(tick.price, Decimal::from_str("3102.25").unwrap());
        assert_eq!(tick.trade_time, 1_792_143_000_000);
    }

    #[test]
    fn ignores_non_twap_polybolt_channels() {
        let msg = r#"{"v":1,"channel":"price.crypto","seq":2,"ts":1792143001050,"payload":{"symbol":"btcusd","full_accuracy_value":"64131.5","timestamp":1792143001000,"source":"chainlink"}}"#;
        assert!(parse_polybolt_frame(msg).is_none());
    }

    #[test]
    fn parses_rtds_twap_e18_and_decimal_and_raw_chainlink() {
        // E18 fixed-point TWAP (64125.50 * 1e18)
        let e18 = r#"{"topic":"crypto_prices_twap_sixty","type":"update","timestamp":1792143000000,"payload":{"symbol":"btc/usd","timestamp":1792143000000,"value":"64125500000000000000000"}}"#;
        match parse_rtds_frame(e18) {
            Some(RtdsTick::Twap60(t)) => {
                assert_eq!(t.asset, "BTC");
                assert_eq!(t.price, Decimal::from_str("64125.5").unwrap());
                assert_eq!(t.trade_time, 1_792_143_000_000);
            }
            other => panic!("expected Twap60, got {other:?}"),
        }

        // Plain decimal raw Chainlink tick
        let raw = r#"{"topic":"crypto_prices_chainlink","type":"update","timestamp":1792143001000,"payload":{"symbol":"sol/usd","timestamp":1792143001000,"value":182.45}}"#;
        match parse_rtds_frame(raw) {
            Some(RtdsTick::RawChainlink(t)) => {
                assert_eq!(t.asset, "SOL");
                assert_eq!(t.price, Decimal::from_str("182.45").unwrap());
            }
            other => panic!("expected RawChainlink, got {other:?}"),
        }
    }

    #[test]
    fn local_twap_window_computes_60s_time_weighted_average() {
        let mut win = TwapWindow::default();
        // t=0: price 100 for 20s, t=20s: price 130 for 40s -> (100*20 + 130*40)/60 = 120
        win.push(1_000_000, Decimal::from(100));
        win.push(1_020_000, Decimal::from(130));
        assert_eq!(win.twap_60s(1_060_000), Some(Decimal::from(120)));

        // At t=120s, the t=0 sample is fully outside [60s, 120s], so average is 130.
        win.push(1_120_000, Decimal::from(130));
        assert_eq!(win.twap_60s(1_120_000), Some(Decimal::from(130)));
    }

    #[test]
    fn builds_polybolt_60s_twap_subscribe_frame() {
        let frame = build_polybolt_twap_subscribe(&["BTC".into(), "ETH".into()]);
        let v: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(v["op"], "subscribe");
        let subs = v["subscriptions"].as_array().unwrap();
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0]["channel"], "price.crypto.twap");
        assert_eq!(subs[0]["filter"]["symbol"], "btcusd");
        assert_eq!(subs[0]["filter"]["window_seconds"], 60);
    }

    #[test]
    fn builds_unfiltered_rtds_subscribe_for_multi_asset_sessions() {
        let frame = build_rtds_subscribe(&["BTC".into(), "ETH".into(), "SOL".into(), "XRP".into()]);
        let v: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(v["action"], "subscribe");
        let subs = v["subscriptions"].as_array().unwrap();
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0]["topic"], "crypto_prices_twap_sixty");
        assert_eq!(subs[0]["type"], "*");
        assert_eq!(subs[0]["filters"], "");
        assert_eq!(subs[1]["topic"], "crypto_prices_chainlink");
        assert_eq!(subs[1]["type"], "*");
        assert_eq!(subs[1]["filters"], "");
    }

    #[test]
    fn rtds_allowed_assets_normalizes_and_filters_configured_symbols() {
        let allowed = rtds_allowed_assets(&["btc".into(), "ETH/USD".into(), "solusd".into()]);
        assert!(allowed.contains("BTC"));
        assert!(allowed.contains("ETH"));
        assert!(allowed.contains("SOL"));
        assert!(!allowed.contains("DOGE"));
    }
    #[test]
    fn builds_public_spot_binance_url_and_coinbase_subscribe() {
        let assets = vec!["BTC".into(), "ethusd".into(), "SOL".into()];
        let url = build_binance_public_url(BINANCE_PUBLIC_WS_BASE, &assets);
        assert!(url.starts_with("wss://data-stream.binance.vision/stream?streams="));
        assert!(url.contains("btcusdt@bookTicker"));
        assert!(url.contains("ethusdt@bookTicker"));
        assert!(url.contains("solusdt@bookTicker"));

        let cb: Value = serde_json::from_str(&build_coinbase_subscribe(&assets)).unwrap();
        assert_eq!(cb["type"], "subscribe");
        let prods: Vec<&str> = cb["product_ids"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(prods, vec!["BTC-USD", "ETH-USD", "SOL-USD"]);
    }

    #[test]
    fn parses_binance_book_ticker_and_coinbase_ticker_frames() {
        let binance_frame = r#"{"stream":"btcusdt@bookTicker","data":{"u":1,"s":"BTCUSDT","b":"90000.00","B":"1.2","a":"90002.00","A":"0.8"}}"#;
        let bt = parse_binance_public_frame(binance_frame, 1_775_000_000_000).unwrap();
        assert_eq!(bt.asset, "BTC");
        assert_eq!(bt.price, Decimal::from(90_001));
        assert_eq!(bt.trade_time, 1_775_000_000_000);

        let coinbase_frame = r#"{"type":"ticker","product_id":"ETH-USD","price":"3250.50","time":"2026-12-01T02:00:00.000000Z"}"#;
        let ct = parse_coinbase_public_frame(coinbase_frame, 1_775_000_000_000).unwrap();
        assert_eq!(ct.asset, "ETH");
        assert_eq!(ct.price, Decimal::from_str("3250.50").unwrap());
        assert!(ct.trade_time > 1_700_000_000_000);
    }

    #[test]
    fn select_polybolt_creds_ignores_static_env_when_private_key_is_set() {
        let static_builder = ClobCreds {
            api_key: "builder-key".into(),
            secret: "builder-secret".into(),
            passphrase: "builder-pass".into(),
        };
        let derived_l2 = ClobCreds {
            api_key: "l2-key".into(),
            secret: "l2-secret".into(),
            passphrase: "l2-pass".into(),
        };

        assert!(select_polybolt_creds(true, None, Some(static_builder.clone())).is_none());
        assert!(
            select_polybolt_creds(true, Some(derived_l2.clone()), Some(static_builder.clone()))
                == Some(derived_l2)
        );
        assert!(
            select_polybolt_creds(false, None, Some(static_builder.clone()))
                == Some(static_builder)
        );
    }

    #[test]
    fn spot_tick_staleness_drops_lagged_ticks_and_passes_fresh_or_zero() {
        let now = 1_796_735_000_000i64;
        assert!(!is_spot_tick_stale(0, now));
        assert!(!is_spot_tick_stale(now - 500, now));
        assert!(!is_spot_tick_stale(now - MAX_SPOT_TRADE_TIME_LAG_MS, now));
        assert!(is_spot_tick_stale(
            now - MAX_SPOT_TRADE_TIME_LAG_MS - 1,
            now
        ));
    }

    #[test]
    fn dynamic_spot_assets_are_authoritative_normalized_and_order_independent() {
        let fallback = vec!["BTC".into(), "ETH".into()];
        assert_eq!(
            resolve_active_spot_assets(None, &fallback),
            vec!["BTC", "ETH"]
        );
        assert_eq!(
            resolve_active_spot_assets(
                Some(vec!["doge".into(), "BTC".into(), "DOGE".into()]),
                &fallback
            ),
            vec!["BTC", "DOGE"]
        );
        assert!(resolve_active_spot_assets(Some(Vec::new()), &fallback).is_empty());
    }
}
