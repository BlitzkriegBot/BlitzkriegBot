//! Feed layer — Rust-native market data ingestion (P4).
//!
//! Two sources, both with reconnect:
//!   - Polymarket orderbook: REST `POST /books` polling (see [`DEFAULT_POLL_MS`]
//!     for why this is deliberately *not* the venue's WebSocket market channel).
//!   - Binance spot: a raw `tokio-tungstenite` connection to the combined
//!     `@trade` stream, parsed into per-asset spot ticks for the momentum filter.
//!
//! Everything is translated into `MarketHost` calls (the market seam), so this
//! module no longer touches `Core` directly and can move into a market extension
//! unchanged. Node no longer has to push `books.*` / `spot.price`; those IPC
//! methods remain for tests and as a manual override.
//!
//! The authenticated *user* channel (order and fill events) stays on WebSocket,
//! in `venue.rs`: it carries only this bot's own orders rather than a whole
//! market, so it costs almost nothing, and a fill wants to arrive as an event
//! rather than on a poll boundary.

use blitzkrieg_bk_contract::net::now_ms;
use blitzkrieg_bk_contract::{BookUpdate, MarketHost, PollUrgency};
use rust_decimal::Decimal;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// Default interval for polling `POST /books`, in milliseconds.
///
/// The venue's market *WebSocket* channel has no message-type filter, no
/// negotiated compression and no per-token throttle. Measured on this bot's own
/// subscription it costs 33-40 GB/day per socket, and 98.8% of those bytes are
/// `price_change` frames that repeat a quote already received: a 10-second
/// sample for one token carried 706 quote-bearing entries with exactly 1
/// distinct value (88.2 entries/s against 0.12 real changes/s), i.e. 99.9% of
/// the wire was re-sends. That is what put ~250 GB/day through the VPN.
///
/// `POST /books` returns full depth for many tokens in a single request and
/// carries a venue timestamp. It was measured at 20 KB for all 8 round tokens
/// uncompressed (1.75 GB/day at a 1 s poll, ~6 GB/day at 300 ms); the poll now
/// asks for gzip (`books_fetch`), which the CLOB honours at roughly 5-6x, and
/// logs its measured wire bytes once a minute. Against 33-40 GB/day for the
/// socket either way, and it is a *snapshot*
/// API, so there is no subscription to release and therefore nothing that can
/// leak on a round rollover. Interval is `POLYMARKET_POLL_MS`.
const DEFAULT_POLL_MS: u64 = 300;

/// Inactive-family snapshot poll. Matches the kernel family-feed plane
/// (`PLACEHOLDER_REFRESH_MS`): 5 minutes, plus an immediate poll whenever
/// the placeholder token set changes (a roll).
const PLACEHOLDER_POLL_MS: u64 = 300_000;

/// Floor on the poll interval. A typo (or an over-eager setting) otherwise turns
/// straight back into the bandwidth problem this replaced, so the knob has a
/// bottom: even at the floor the feed costs ~5x less than the WebSocket did.
const MIN_POLL_MS: u64 = 250;

/// Ceiling on the poll interval, and the cap for the 429 backoff below.
const MAX_POLL_MS: u64 = 60_000;

/// Live-set interval while the kernel is [`PollUrgency::Relaxed`]: nothing
/// held and no live round near its end. A slower configured cadence is kept.
const RELAXED_POLL_MS: u64 = 1_000;

/// Live-set interval while the kernel is [`PollUrgency::Critical`]: a taker
/// leg in flight or a round in its final seconds. Never below the floor, and
/// a faster configured cadence is kept.
const CRITICAL_POLL_MS: u64 = 250;

/// The live-set interval for one urgency tier on top of the configured
/// cadence `base_ms`: Relaxed slows to [`RELAXED_POLL_MS`], Active is the
/// configured cadence, Critical speeds up to [`CRITICAL_POLL_MS`].
fn cadence_ms(base_ms: u64, urgency: PollUrgency) -> u64 {
    match urgency {
        PollUrgency::Relaxed => base_ms.max(RELAXED_POLL_MS),
        PollUrgency::Active => base_ms,
        PollUrgency::Critical => base_ms.clamp(MIN_POLL_MS, CRITICAL_POLL_MS),
    }
}

fn urgency_name(urgency: PollUrgency) -> &'static str {
    match urgency {
        PollUrgency::Relaxed => "relaxed",
        PollUrgency::Active => "active",
        PollUrgency::Critical => "critical",
    }
}

/// Resolves when the kernel publishes a different urgency; never resolves
/// for a loop without one (the placeholder poller, tests).
async fn urgency_changed(rx: &mut Option<tokio::sync::watch::Receiver<PollUrgency>>) -> bool {
    match rx {
        Some(rx) => rx.changed().await.is_ok(),
        None => std::future::pending().await,
    }
}

/// Resolves when the WebSocket stream health changes; never resolves when WS is
/// disabled (placeholder poller, tests, or `POLYMARKET_BOOK_WS=0`).
async fn ws_health_changed(rx: &mut Option<tokio::sync::watch::Receiver<bool>>) -> bool {
    match rx {
        Some(rx) => rx.changed().await.is_ok(),
        None => std::future::pending().await,
    }
}

/// Bound on a single poll. A request that never returns would silently stop the
/// book advancing, which the engine reports only as an unpricable market; a
/// timeout turns it into a logged event instead.
const REQUEST_TIMEOUT_MS: u64 = 5_000;

/// The engine's *compiled default* `max_orderbook_stale_ms` (`engine.rs`,
/// `DEFAULT_MAX_ORDERBOOK_STALE_MS`): it refuses to price a book it considers
/// older than this. Kept here as a named constant so the poll-cadence guard and
/// its test state the dependency explicitly rather than carrying a bare `8000`.
///
/// The kernel's budget is configurable (`--max-orderbook-stale-ms` /
/// `BK_MAX_ORDERBOOK_STALE_MS`, issue #205) and this crate must not depend on
/// `blitzkrieg-core`, so the warning below resolves the operator's value from the
/// same environment variable and falls back to this constant — the value the
/// kernel itself uses when the variable is unset. Only the fallback and the
/// compile-time cadence assert are frozen at build time.
const ENGINE_MAX_ORDERBOOK_STALE_MS: u64 = 8_000;

/// Upper bound the kernel accepts for the budget (`MAX_ORDERBOOK_STALE_MS_CEILING`
/// in `engine.rs`). A larger value aborts the kernel at startup, so it cannot be
/// the budget in force and is treated here as unset.
const MAX_ORDERBOOK_STALE_MS_CEILING: i64 = 600_000;

/// Latency allowance folded into the staleness warning below. The poll loop
/// sleeps a full interval *after* each response, so the achieved period is
/// `interval + request latency`. A cold request was measured at 657 ms (client
/// build, TLS, first call); warm keep-alive calls are far cheaper. This is the
/// value the warning assumes, chosen generous so the warning is not purely
/// theoretical.
const LATENCY_ALLOWANCE_MS: u64 = 500;

/// Resolve `POLYMARKET_POLL_MS`.
///
/// Unset, non-numeric and `0` all fall back to [`DEFAULT_POLL_MS`] rather than to
/// "no delay", so a malformed value can only ever cost the default cadence, never
/// become a busy loop against the venue. Values outside the supported band are
/// clamped into it for the same reason.
fn parse_poll_ms(raw: Option<&str>) -> u64 {
    raw.map(str::trim)
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .unwrap_or(DEFAULT_POLL_MS)
        .clamp(MIN_POLL_MS, MAX_POLL_MS)
}

/// The engine's freshness budget in force, resolved from
/// `BK_MAX_ORDERBOOK_STALE_MS`, or `None` when there is no budget to warn about.
///
/// The kernel validates the same variable loudly (a non-numeric, negative or
/// over-ceiling value aborts startup with exit 2, and `0` turns the freshness
/// check OFF); this reader only has to agree with what the kernel does *not*
/// reject, because the two run in one process:
///
/// - unset / empty / unparseable / out of band -> the compiled default, which is
///   the kernel's own fallback (the rejected cases cannot be running);
/// - `0` -> `None`: the freshness check is disabled, so a slow poll cannot leave
///   the engine with an unpricable book and there is nothing to warn about;
/// - positive -> that many milliseconds.
fn parse_stale_budget(raw: Option<&str>) -> Option<u64> {
    match raw.map(str::trim) {
        None | Some("") => Some(ENGINE_MAX_ORDERBOOK_STALE_MS),
        Some(v) => match v.parse::<i64>() {
            Ok(0) => None,
            Ok(ms) if ms > 0 && ms <= MAX_ORDERBOOK_STALE_MS_CEILING => Some(ms as u64),
            _ => Some(ENGINE_MAX_ORDERBOOK_STALE_MS),
        },
    }
}

/// The budget currently in force, read from the environment once per call site.
fn effective_stale_budget_ms() -> Option<u64> {
    parse_stale_budget(std::env::var("BK_MAX_ORDERBOOK_STALE_MS").ok().as_deref())
}

/// Whether a poll interval leaves the engine a priceable book, and why not.
///
/// Polling slower than the engine's freshness budget leaves the book unpricable
/// between polls, which surfaces as "the bot stopped trading" rather than as a
/// configuration error; this is what lets the feed say which it is. The latency
/// allowance is included because the loop sleeps *after* each response, so the
/// achieved period is `interval + latency`, not the interval alone.
///
/// Pure so the guard can be tested directly: driving it through `spawn_feed`
/// would need a full `MarketHost` stub for one log line. `budget_ms` is `None`
/// when the kernel's freshness check is off (`--max-orderbook-stale-ms 0`), in
/// which case no cadence can starve it.
fn cadence_warning_with(poll_ms: u64, budget_ms: Option<u64>) -> Option<String> {
    let budget = budget_ms?;
    if poll_ms + LATENCY_ALLOWANCE_MS <= budget {
        return None;
    }
    Some(format!(
        "poly poll interval {poll_ms}ms (plus up to {LATENCY_ALLOWANCE_MS}ms request latency) \
         is close to or past the engine's {budget}ms orderbook \
         staleness budget: the engine will have a stale book for part of every poll cycle"
    ))
}

/// [`cadence_warning_with`] against the budget the kernel is actually running
/// with (`BK_MAX_ORDERBOOK_STALE_MS`, else the compiled default).
fn cadence_warning(poll_ms: u64) -> Option<String> {
    cadence_warning_with(poll_ms, effective_stale_budget_ms())
}

/// One book of a batch: `(token_id, min_order_size, bids, asks)` — the same
/// shape `MarketHost::on_books` carries, named so the event/loop literals stay
/// readable. `min_order_size` rides the venue's own `/books` answer (issue
/// #932): a `None` means the venue said nothing about a minimum this round.
pub type BatchBook = (
    String,
    Option<Decimal>,
    Vec<(Decimal, Decimal)>,
    Vec<(Decimal, Decimal)>,
);

/// Market-data event produced by the feed loops, consumed by the pump which
/// forwards each one onto the [`MarketHost`].
#[derive(Debug, Clone)]
pub enum FeedEvent {
    /// Single-token book (one event per `on_book`): kept for the Info/Spot
    /// pump shape and any future single-book source.
    Book {
        token_id: String,
        bids: Vec<(Decimal, Decimal)>,
        asks: Vec<(Decimal, Decimal)>,
        now_ms: i64,
    },
    /// 盘口批次原子化：一次 `POST /books` 拿到的整批 book，`now_ms` 是本批
    /// 统一时间戳。整批一次 `on_books` 进核 —— 逐 token 发射会在主机两次
    /// 持锁的间隙把「up 新 down 旧」的撕裂快照暴露给策略评估。
    Books {
        books: Vec<BatchBook>,
        now_ms: i64,
    },
    Info(String),
}

/// Default maximum queue-residence lag (ms) before a queued market tick is
/// dropped at dequeue. Aligned with the core market host budget so low-spec
/// VPS instances do not drop live orderbook batches during transient CPU or
/// lock stalls while still guarding against stale snapshots.
pub const DEFAULT_MAX_TICK_LAG_MS: i64 = 2_000;

const MIN_EPOCH_MS: i64 = 1_000_000_000_000;

/// Resolve the tick-lag drop threshold from `BK_MAX_TICK_LAG_MS` (`0` disables).
pub fn resolve_max_tick_lag_ms(raw: Option<&str>) -> i64 {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => s
            .parse::<i64>()
            .ok()
            .filter(|&ms| ms >= 0)
            .unwrap_or(DEFAULT_MAX_TICK_LAG_MS),
        None => DEFAULT_MAX_TICK_LAG_MS,
    }
}

/// Returns `true` when a real wall-clock tick has aged past `budget_ms` in the
/// internal queue. Synthetic small timestamps used by offline tests are exempt.
pub fn is_tick_lag_stale(tick_ts_ms: i64, now_ms: i64, budget_ms: i64) -> bool {
    budget_ms > 0 && tick_ts_ms >= MIN_EPOCH_MS && now_ms.saturating_sub(tick_ts_ms) > budget_ms
}

/// Drain and coalesce a burst of queued `FeedEvent`s into a single latest-per-token
/// batch so WebSocket bursts never back up the FIFO channel behind `core.lock()`.
///
/// Latest update wins per `token_id` while preserving any earlier `Some(min_order_size)`
/// in the same burst when a subsequent WS delta omits it (`None`). `FeedEvent::Info`
/// items encountered in the burst are logged immediately.
fn coalesce_feed_burst(
    first: FeedEvent,
    ev_rx: &mut mpsc::Receiver<FeedEvent>,
) -> Option<(Vec<BookUpdate>, i64, usize)> {
    let mut by_token: std::collections::HashMap<String, BookUpdate> =
        std::collections::HashMap::new();
    let mut latest_ts_ms: i64 = 0;
    let mut frames: usize = 0;

    let mut fold = |ev: FeedEvent| match ev {
        FeedEvent::Book {
            token_id,
            bids,
            asks,
            now_ms,
        } => {
            frames += 1;
            latest_ts_ms = latest_ts_ms.max(now_ms);
            let prev_min = by_token.get(&token_id).and_then(|u| u.min_order_size);
            by_token.insert(
                token_id.clone(),
                BookUpdate {
                    token_id,
                    bids,
                    asks,
                    ts_ms: now_ms,
                    min_order_size: prev_min,
                },
            );
        }
        FeedEvent::Books { books, now_ms } => {
            frames += 1;
            latest_ts_ms = latest_ts_ms.max(now_ms);
            for (token_id, min_order_size, bids, asks) in books {
                let merged_min = min_order_size
                    .or_else(|| by_token.get(&token_id).and_then(|u| u.min_order_size));
                by_token.insert(
                    token_id.clone(),
                    BookUpdate {
                        token_id,
                        bids,
                        asks,
                        ts_ms: now_ms,
                        min_order_size: merged_min,
                    },
                );
            }
        }
        FeedEvent::Info(msg) => {
            tracing::info!(feed = %msg, "feed");
        }
    };

    fold(first);
    while let Ok(next) = ev_rx.try_recv() {
        fold(next);
    }

    if by_token.is_empty() {
        None
    } else {
        Some((by_token.into_values().collect(), latest_ts_ms, frames))
    }
}

/// Run all feeds, forwarding every update to the [`MarketHost`]. `token_ids` is
/// the initial subscription set; the caller may add more via [`FeedHandle`].
pub async fn spawn_feed(host: Arc<dyn MarketHost>, token_ids: Vec<String>) -> FeedHandle {
    let (ev_tx, ev_rx) = mpsc::channel::<FeedEvent>(1024);
    let max_tick_lag_ms =
        resolve_max_tick_lag_ms(std::env::var("BK_MAX_TICK_LAG_MS").ok().as_deref());

    // Event pump: feed → host (the market seam). Drains and coalesces any
    // queued WS/REST burst per token before acquiring `core.lock()` once.
    {
        let host = host.clone();
        let mut ev_rx = ev_rx;
        tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                let Some((updates, latest_ts_ms, frames)) = coalesce_feed_burst(ev, &mut ev_rx)
                else {
                    continue;
                };
                let dequeue_now = blitzkrieg_bk_contract::net::now_ms();
                if is_tick_lag_stale(latest_ts_ms, dequeue_now, max_tick_lag_ms) {
                    tracing::warn!(
                        batch_len = updates.len(),
                        coalesced_frames = frames,
                        tick_ts_ms = latest_ts_ms,
                        lag_ms = dequeue_now.saturating_sub(latest_ts_ms),
                        budget_ms = max_tick_lag_ms,
                        "stale book batch dropped at feed dequeue"
                    );
                    continue;
                }
                host.on_books(updates, latest_ts_ms).await;
            }
        });
    }

    let (ctl_tx, ctl_rx) = mpsc::channel::<Vec<String>>(16);

    // Polymarket orderbook feed. Endpoint and cadence are resolved here rather
    // than inside the loop so the loop takes both as plain arguments and can be
    // exercised against a local server in tests. `CLOB_API_URL` is the same
    // variable the venue actor reads, so one setting covers the whole CLOB API.
    let endpoints = crate::nex::resolve_endpoints();
    let rest_url = endpoints.clob_url;
    let poll_ms = parse_poll_ms(std::env::var("POLYMARKET_POLL_MS").ok().as_deref());
    let ws_mode =
        crate::ws_book::parse_book_ws_mode(std::env::var("POLYMARKET_BOOK_WS").ok().as_deref());
    let ws_url = if endpoints.ws_url == crate::venue::DEFAULT_WS_URL {
        crate::ws_book::DEFAULT_MARKET_WS_URL.into()
    } else {
        endpoints.ws_url
    };
    let (urgency_tx, urgency_rx) = tokio::sync::watch::channel(PollUrgency::default());

    let (ws_tx, ws_healthy_rx) = if ws_mode != crate::ws_book::WsMode::Off {
        let (ws_ctl_tx, ws_ctl_rx) = mpsc::channel::<Vec<String>>(16);
        let (ws_healthy_tx, ws_healthy_rx) = tokio::sync::watch::channel(false);
        let ev_tx_ws = ev_tx.clone();
        let tokens_ws = token_ids.clone();
        let ws_url_task = ws_url.clone();
        let urgency_rx_ws = urgency_rx.clone();
        tokio::spawn(async move {
            crate::ws_book::poly_ws_loop(
                tokens_ws,
                ev_tx_ws,
                ws_ctl_rx,
                ws_url_task,
                ws_mode,
                urgency_rx_ws,
                ws_healthy_tx,
            )
            .await;
        });
        (Some(ws_ctl_tx), Some(ws_healthy_rx))
    } else {
        (None, None)
    };

    {
        let ev_tx = ev_tx.clone();
        let tokens = token_ids.clone();
        let rest_url = rest_url.clone();
        tokio::spawn(async move {
            poly_rest_loop_with_ws(
                tokens,
                ev_tx,
                ctl_rx,
                rest_url,
                poll_ms,
                Some(urgency_rx),
                ws_healthy_rx,
            )
            .await;
        });
    }

    {
        let rest_url = rest_url.clone();
        tokio::spawn(async move {
            clock_probe_loop(rest_url).await;
        });
    }

    let (ph_tx, ph_rx) = mpsc::channel::<Vec<String>>(16);
    {
        let ev_tx = ev_tx.clone();
        let rest_url = rest_url.clone();
        tokio::spawn(async move {
            // Starts empty: waits for the first placeholder set, polls it
            // immediately, then every PLACEHOLDER_POLL_MS.
            poly_rest_loop(Vec::new(), ev_tx, ph_rx, rest_url, PLACEHOLDER_POLL_MS).await;
        });
    }

    let start_msg = if ws_mode != crate::ws_book::WsMode::Off {
        format!(
            "poly feed started: ws mode={} + rest reconcile (ws_url={ws_url}, rest_fallback_ms={poll_ms}, reconcile_ms={})",
            ws_mode.as_str(),
            crate::ws_book::WS_REST_RECONCILE_MS
        )
    } else {
        format!("poly rest feed polling every {poll_ms}ms (ws disabled)")
    };
    let _ = ev_tx.send(FeedEvent::Info(start_msg)).await;
    if let Some(warning) = cadence_warning(poll_ms) {
        let _ = ev_tx.send(FeedEvent::Info(warning)).await;
    }

    FeedHandle {
        tx: ctl_tx,
        ws_tx,
        placeholder_tx: ph_tx,
        urgency_tx: Arc::new(urgency_tx),
        last_live: std::sync::Arc::new(std::sync::Mutex::new(None)),
        last_placeholder: std::sync::Arc::new(std::sync::Mutex::new(None)),
        _ev: ev_tx,
    }
}

/// Handle for subscribing additional tokens at runtime (new rounds).
#[derive(Debug, Clone)]
pub struct FeedHandle {
    tx: mpsc::Sender<Vec<String>>,
    ws_tx: Option<mpsc::Sender<Vec<String>>>,
    placeholder_tx: mpsc::Sender<Vec<String>>,
    urgency_tx: Arc<tokio::sync::watch::Sender<PollUrgency>>,
    last_live: std::sync::Arc<std::sync::Mutex<Option<Vec<String>>>>,
    last_placeholder: std::sync::Arc<std::sync::Mutex<Option<Vec<String>>>>,
    _ev: mpsc::Sender<FeedEvent>,
}

impl FeedHandle {
    /// Replace the Polymarket orderbook subscription set (new round tokens).
    pub async fn subscribe(&self, tokens: Vec<String>) {
        {
            let mut guard = self.last_live.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = guard.as_ref()
                && same_token_set(prev, &tokens)
            {
                return;
            }
            *guard = Some(tokens.clone());
        }
        crate::venue::prewarm_hint(&tokens);
        if let Some(ws_tx) = &self.ws_tx {
            let _ = ws_tx.send(tokens.clone()).await;
        }
        let _ = self.tx.send(tokens).await;
    }
}

impl blitzkrieg_bk_contract::SubscriptionControl for FeedHandle {
    fn set_tokens(&self, tokens: Vec<String>) {
        // Non-async control surface: `try_send` avoids blocking the host's tick.
        // Unchanged sets are dropped so a discovery republish cannot fill the
        // channel or cut the poll interval (a real rollover still goes through).
        try_send_if_changed(&self.tx, self.ws_tx.as_ref(), &self.last_live, tokens, true);
    }
    fn set_placeholder_tokens(&self, tokens: Vec<String>) {
        try_send_if_changed(
            &self.placeholder_tx,
            None,
            &self.last_placeholder,
            tokens,
            false,
        );
    }
    fn set_poll_urgency(&self, urgency: PollUrgency) {
        // Published on every maintenance pass: only a change wakes the poller.
        self.urgency_tx.send_if_modified(|current| {
            if *current == urgency {
                return false;
            }
            *current = urgency;
            true
        });
    }
}

// ── Polymarket orderbook via REST polling ───────────────────────────────────

/// Median and max of `local_now_ms - venue_ms`.
///
/// The archive stamps a book with the local clock (see the poll loop), so a
/// later reader cannot recover how far behind the venue's own `timestamp` the
/// snapshot was when it arrived. This summary is what the poll log line
/// records. Empty input is `None`. The median is the upper median
/// (`lags[len/2]` after sorting).
fn venue_lag_summary(now_ms: i64, venue_ms: &[i64]) -> Option<(i64, i64)> {
    if venue_ms.is_empty() {
        return None;
    }
    let mut lags: Vec<i64> = venue_ms.iter().map(|ts| now_ms - *ts).collect();
    lags.sort_unstable();
    let med = lags[lags.len() / 2];
    let max = *lags.last()?;
    Some((med, max))
}

/// One successful poll, in a stable `key=value` shape the run log can be
/// grepped for. `lat_ms` is local request time. `venue_lag_*` is
/// local-clock minus the venue book timestamp (clock skew and path delay
/// together; the NTP probe separates the skew).
fn poll_ok_line(lat_ms: u128, now_ms: i64, venue_ms: &[i64], tokens: usize) -> String {
    match venue_lag_summary(now_ms, venue_ms) {
        Some((med, max)) => format!(
            "poly poll ok lat_ms={lat_ms} venue_lag_ms={med} venue_lag_max_ms={max} tokens={tokens}"
        ),
        None => format!("poly poll ok lat_ms={lat_ms} tokens={tokens}"),
    }
}

/// Compare subscription sets as sets: order and duplicate entries must not
/// retrigger a fetch. `publish_family_feed_subscriptions` re-sends the same
/// placeholder tokens on every discovery tick; treating that as a rollover
/// would cut the 300 s placeholder wait down to the discovery cadence.
pub(crate) fn same_token_set(a: &[String], b: &[String]) -> bool {
    let mut a = a.to_vec();
    let mut b = b.to_vec();
    a.sort();
    b.sort();
    a.dedup();
    b.dedup();
    a == b
}

/// Push `tokens` only when the set actually changed. Unchanged republishes
/// must not fill the control channel or cut the poller wait.
///
/// The cache is advanced ONLY after the send succeeds. It used to be written
/// first, which turned one full-channel `try_send` into PERMANENT suppression:
/// the cache claimed the set was delivered, so every later identical republish
/// was de-duplicated away and the poller kept serving the previous round's
/// tokens until some *different* set happened along. A dropped control message
/// is a transient failure; the dedup cache must not record it as success.
fn try_send_if_changed(
    tx: &mpsc::Sender<Vec<String>>,
    ws_tx: Option<&mpsc::Sender<Vec<String>>>,
    last: &std::sync::Mutex<Option<Vec<String>>>,
    tokens: Vec<String>,
    prewarm: bool,
) {
    let mut guard = last.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(prev) = guard.as_ref()
        && same_token_set(prev, &tokens)
    {
        return;
    }
    match tx.try_send(tokens.clone()) {
        Ok(()) => {
            if let Some(ws_tx) = ws_tx {
                let _ = ws_tx.try_send(tokens.clone());
            }
            if prewarm {
                crate::venue::prewarm_hint(&tokens);
            }
            *guard = Some(tokens)
        }
        Err(e) => {
            // Leave the cache untouched so the next republish retries, and make
            // the drop visible: a silently unsent subscription means the feed
            // polls a stale token set while the kernel believes it published
            // this one (R7.1 L4 — a failed dependency must not look like success).
            tracing::warn!(
                tokens = tokens.len(),
                error = %e,
                "subscription control send dropped (channel full or closed) — \
                 token-set cache NOT advanced, the next publish will retry"
            );
        }
    }
}

/// Periodically probe `GET /time` on the CLOB host to keep [`crate::clock_guard::CLOCK_GUARD`]
/// calibrated against true venue wall-clock time, independent of quiet orderbook
/// mutation timestamps (`book.timestamp`).
async fn clock_probe_loop(host: String) {
    let client = match crate::books_fetch::BooksClient::new(&host) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "clock probe client init failed");
            return;
        }
    };
    let interval = Duration::from_millis(crate::clock_guard::CLOCK_PROBE_INTERVAL_MS as u64);
    loop {
        let sent_ms = now_ms();
        match tokio::time::timeout(
            Duration::from_millis(REQUEST_TIMEOUT_MS),
            client.server_time(),
        )
        .await
        {
            Ok(Ok(server_s)) => {
                let offset =
                    crate::clock_guard::offset_from_server_time(sent_ms, now_ms(), server_s);
                crate::clock_guard::CLOCK_GUARD.record_offset_ms(offset);
            }
            Ok(Err(e)) => {
                tracing::debug!(error = %e, "periodic /time clock probe failed");
            }
            Err(_) => {
                tracing::debug!(
                    timeout_ms = REQUEST_TIMEOUT_MS,
                    "periodic /time clock probe timed out"
                );
            }
        }
        tokio::time::sleep(interval).await;
    }
}

/// Poll `POST /books` for the current token set.
///
/// Replaces the venue's WebSocket market channel; see [`DEFAULT_POLL_MS`] for
/// the measurements behind that. Two consequences are worth stating because they
/// are what make the trade acceptable:
///
/// * **Nothing is retained between rounds.** A REST fetch is stateless, so a
///   rollover is just a new token set — there is no subscription to release, no
///   refcount to keep balanced, and no socket that can outlive its round.
/// * **The engine's cadence assumptions still hold.** Trend confirmation
///   (`signal.rs`) gates on elapsed time (`spanned_ms >= window_ms * 0.9`) and
///   scores `above / total` over the samples inside that window. Polling at 1 s
///   yields a uniformly spaced sample series, so the ratio stays a faithful
///   time-weighted average of "is the mid above the threshold"; it is not a
///   sample-count gate that a lower rate could starve.
async fn poly_rest_loop(
    tokens: Vec<String>,
    ev_tx: mpsc::Sender<FeedEvent>,
    ctl_rx: mpsc::Receiver<Vec<String>>,
    host: String,
    base_ms: u64,
) {
    poly_rest_loop_paced(tokens, ev_tx, ctl_rx, host, base_ms, None).await;
}

/// [`poly_rest_loop`] with the kernel's urgency: the interval follows
/// [`cadence_ms`] for the published tier. A faster tier cuts the current wait
/// at once; a slower one applies from the next poll. A 429 backoff is never
/// cut short by a tier change.
async fn poly_rest_loop_paced(
    tokens: Vec<String>,
    ev_tx: mpsc::Sender<FeedEvent>,
    ctl_rx: mpsc::Receiver<Vec<String>>,
    host: String,
    base_ms: u64,
    urgency_rx: Option<tokio::sync::watch::Receiver<PollUrgency>>,
) {
    poly_rest_loop_with_ws(tokens, ev_tx, ctl_rx, host, base_ms, urgency_rx, None).await;
}

/// [`poly_rest_loop_paced`] coordinated with the WebSocket book stream: while
/// `ws_healthy_rx` reports `true`, REST relaxes to low-frequency reconciliation
/// (`WS_REST_RECONCILE_MS`); as soon as WS drops (`false`), REST immediately
/// cuts the current wait and resumes fast adaptive polling.
async fn poly_rest_loop_with_ws(
    mut tokens: Vec<String>,
    ev_tx: mpsc::Sender<FeedEvent>,
    mut ctl_rx: mpsc::Receiver<Vec<String>>,
    host: String,
    base_ms: u64,
    mut urgency_rx: Option<tokio::sync::watch::Receiver<PollUrgency>>,
    mut ws_healthy_rx: Option<tokio::sync::watch::Receiver<bool>>,
) {
    use crate::books_fetch::{BandwidthMeter, BooksClient, Fetched};
    use polymarket_client_sdk_v2::clob::types::request::OrderBookSummaryRequest;
    use polymarket_client_sdk_v2::types::U256;

    // A fresh client is a fresh connection pool. Kept as a closure so a
    // timed-out poll can drop a wedged keep-alive: after a stall, the same
    // pool kept timing out at 5s while a brand-new connection to POST /books
    // answered in ~200ms. Rebuilding is what lets the next poll through.
    let open_client = |host: &str| BooksClient::new(host);
    let mut client = match open_client(&host) {
        Ok(c) => c,
        Err(e) => {
            let _ = ev_tx
                .send(FeedEvent::Info(format!("poly rest client: {e}")))
                .await;
            return;
        }
    };

    const MAX_VENUE_BOOK_LAG_MS: i64 = 5_000;
    let tier_ms = |rx: &Option<tokio::sync::watch::Receiver<PollUrgency>>,
                   ws_rx: &Option<tokio::sync::watch::Receiver<bool>>| {
        if ws_rx.as_ref().is_some_and(|w| *w.borrow()) {
            base_ms.max(crate::ws_book::WS_REST_RECONCILE_MS)
        } else {
            match rx {
                Some(rx) => cadence_ms(base_ms, *rx.borrow()),
                None => base_ms,
            }
        }
    };
    let mut interval_ms = tier_ms(&urgency_rx, &ws_healthy_rx);
    let mut rate_limited = false;
    let mut meter = BandwidthMeter::new(
        if base_ms >= PLACEHOLDER_POLL_MS {
            "placeholder"
        } else {
            "live"
        },
        now_ms(),
    );
    loop {
        // Parse the token set into ids. A set with nothing parseable in it is
        // treated exactly like an empty one: there is nothing to ask the venue
        // for, so the only correct move is to wait for a usable set instead of
        // spinning on requests that cannot be built.
        let ids: Vec<U256> = tokens
            .iter()
            .filter_map(|t| U256::from_str(t).ok())
            .collect();
        if ids.is_empty() {
            match ctl_rx.recv().await {
                Some(t) => tokens = t,
                None => return,
            }
            continue;
        }

        let requests: Vec<OrderBookSummaryRequest> = ids
            .iter()
            .map(|id| OrderBookSummaryRequest::builder().token_id(*id).build())
            .collect();

        let started = std::time::Instant::now();
        match tokio::time::timeout(
            Duration::from_millis(REQUEST_TIMEOUT_MS),
            client.order_books(&requests),
        )
        .await
        {
            Ok(Ok(Fetched {
                books,
                wire_bytes,
                decoded_bytes,
            })) => {
                let lat_ms = started.elapsed().as_millis();
                let bandwidth_line = meter.record(wire_bytes, decoded_bytes, now_ms());
                // Recovered: back to the cadence for the current tier.
                interval_ms = tier_ms(&urgency_rx, &ws_healthy_rx);
                rate_limited = false;
                // 盘口批次原子化：先收集整批，再一次 send —— 批内共享一个
                // 本地时钟时间戳，pump 侧一次 `on_books` 整批进核。逐 token
                // send 的旧路径会在两次持锁的间隙把撕裂快照暴露给策略评估
                // （up 是本批、down 还是上一批），这正是跨腿折价幻觉的来源。
                // 单次响应的解析仍是纯本地计算（无 await），收集不引入额外
                // 的批内时间漂移。
                let now = now_ms();
                let mut batch: Vec<BatchBook> = Vec::with_capacity(books.len());
                let mut venue_ms: Vec<i64> = Vec::with_capacity(books.len());
                // Use the true /time-calibrated clock offset (never derive clock
                // skew from `book.timestamp`, which lags by seconds in quiet
                // markets and falsely trips the live signing guard).
                let calibrated_offset_ms = crate::clock_guard::CLOCK_GUARD.last_offset_ms();
                for book in books {
                    let b_ts = book.timestamp.timestamp_millis();
                    venue_ms.push(b_ts);
                    if let Some(offset) = calibrated_offset_ms {
                        let lag_ms = (now - b_ts) - offset;
                        if lag_ms > MAX_VENUE_BOOK_LAG_MS {
                            tracing::warn!(
                                token = %book.asset_id,
                                lag_ms,
                                max_lag_ms = MAX_VENUE_BOOK_LAG_MS,
                                "dropping stale venue book snapshot (venue_ts lag exceeded budget)"
                            );
                            continue;
                        }
                    }
                    let bids: Vec<(Decimal, Decimal)> =
                        book.bids.iter().map(|l| (l.price, l.size)).collect();
                    let asks: Vec<(Decimal, Decimal)> =
                        book.asks.iter().map(|l| (l.price, l.size)).collect();
                    // Stamped with the local clock, not the venue's `timestamp`.
                    // `fresh_book` compares a book's stamp against the engine's own
                    // clock, so stamping with the venue's would make this bot's
                    // ability to price anything depend on the venue's clock being
                    // aligned with ours. Staleness is already bounded by the poll
                    // cadence: if a poll fails or hangs, no event is emitted and the
                    // book correctly ages out on its own.
                    //
                    // The venue stamp is NOT dropped on the floor: it rides the
                    // poll log line (`venue_lag_ms`) so a capture can tell a slow
                    // path from a quiet book. It stays out of the archive line,
                    // which replays byte-for-byte on the local clock alone.
                    // #932: the venue's own minimum rides the batch — None
                    // only when the venue's answer lacks the field.
                    batch.push((
                        book.asset_id.to_string(),
                        Some(book.min_order_size),
                        bids,
                        asks,
                    ));
                }
                let n = batch.len();
                if !batch.is_empty()
                    && ev_tx
                        .send(FeedEvent::Books {
                            books: batch,
                            now_ms: now,
                        })
                        .await
                        .is_err()
                {
                    return; // host is gone
                }
                if n > 0
                    && ev_tx
                        .send(FeedEvent::Info(poll_ok_line(lat_ms, now, &venue_ms, n)))
                        .await
                        .is_err()
                {
                    return;
                }
                if let Some(line) = bandwidth_line
                    && ev_tx.send(FeedEvent::Info(line)).await.is_err()
                {
                    return;
                }
            }
            Ok(Err(e)) => {
                let lat_ms = started.elapsed().as_millis();
                let limited = e.is_rate_limited();
                let _ = ev_tx
                    .send(FeedEvent::Info(format!(
                        "poly rest poll lat_ms={lat_ms}: {e}"
                    )))
                    .await;
                if limited {
                    rate_limited = true;
                    interval_ms = interval_ms.saturating_mul(2).min(MAX_POLL_MS);
                } else {
                    // Not a 429: the socket, not the venue's limiter, failed.
                    // Drop it. A 429 keeps the client — the pool is fine, the
                    // cadence is what has to slow down.
                    match open_client(&host) {
                        Ok(c) => client = c,
                        Err(err) => {
                            let _ = ev_tx
                                .send(FeedEvent::Info(format!("poly rest client: {err}")))
                                .await;
                            return;
                        }
                    }
                }
            }
            Err(_) => {
                let lat_ms = started.elapsed().as_millis();
                let _ = ev_tx
                    .send(FeedEvent::Info(format!(
                        "poly rest poll timed out after {REQUEST_TIMEOUT_MS}ms lat_ms={lat_ms} ({} tokens); rebuilding client",
                        ids.len()
                    )))
                    .await;
                match open_client(&host) {
                    Ok(c) => client = c,
                    Err(err) => {
                        let _ = ev_tx
                            .send(FeedEvent::Info(format!("poly rest client: {err}")))
                            .await;
                        return;
                    }
                }
            }
        }

        // Wait out the interval. A *changed* token set (roll, promote,
        // demote, first subscribe) cuts the wait so the new round is fetched
        // immediately. An unchanged republish must not: the placeholder
        // poller is on a 300 s cadence, and the host re-publishes the same
        // set on every discovery tick.
        // Anchor cadence to request start so HTTP RTT does not stack on top of
        // `interval_ms`, while keeping a 50 ms floor against tight-loop bursts.
        let min_next = std::time::Instant::now() + Duration::from_millis(50);
        let mut deadline = (started + Duration::from_millis(interval_ms)).max(min_next);
        loop {
            let remain = deadline.saturating_duration_since(std::time::Instant::now());
            if remain.is_zero() {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(remain) => { break; }
                alive = urgency_changed(&mut urgency_rx) => {
                    if !alive {
                        // The kernel side is gone: keep the configured cadence.
                        urgency_rx = None;
                        continue;
                    }
                    let urgency = urgency_rx
                        .as_ref()
                        .map_or(PollUrgency::default(), |rx| *rx.borrow());
                    let next = tier_ms(&urgency_rx, &ws_healthy_rx);
                    let _ = ev_tx
                        .send(FeedEvent::Info(format!(
                            "poly rest cadence urgency={} interval_ms={next}",
                            urgency_name(urgency)
                        )))
                        .await;
                    if !rate_limited && next < interval_ms {
                        interval_ms = next;
                        deadline = (started + Duration::from_millis(next)).max(min_next);
                    }
                }
                alive = ws_health_changed(&mut ws_healthy_rx) => {
                    if !alive {
                        ws_healthy_rx = None;
                    }
                    let ws_healthy = ws_healthy_rx.as_ref().is_some_and(|rx| *rx.borrow());
                    let next = tier_ms(&urgency_rx, &ws_healthy_rx);
                    let _ = ev_tx
                        .send(FeedEvent::Info(format!(
                            "poly rest cadence ws_healthy={ws_healthy} interval_ms={next}"
                        )))
                        .await;
                    if !rate_limited && next < interval_ms {
                        interval_ms = next;
                        deadline = (started + Duration::from_millis(next)).max(min_next);
                    }
                }
                update = ctl_rx.recv() => match update {
                    Some(t) => {
                        if same_token_set(&tokens, &t) {
                            continue;
                        }
                        tokens = t;
                        break;
                    }
                    None => return,
                },
            }
        }
    }
}

// ── Compile-time cadence assertions ─────────────────────────────────────────

/// The engine's freshness budget has to stay well clear of the poll interval,
/// or a perfectly healthy poller reads to the engine as a dead feed. Checked at
/// compile time so an edit to either constant fails the build instead of waiting
/// to be noticed as "the bot stopped trading".
///
/// This pins the *shipped defaults* only: an operator who lowers
/// `--max-orderbook-stale-ms` below the poll interval can still starve the engine
/// (by design — that is their stated intent), and [`cadence_warning`] says so at
/// startup rather than letting the build forbid it.
const _: () = {
    assert!(
        DEFAULT_POLL_MS * 4 <= ENGINE_MAX_ORDERBOOK_STALE_MS,
        "the default poll interval must leave at least a 4x margin under the engine's \
         staleness budget"
    );
    assert!(
        MIN_POLL_MS < DEFAULT_POLL_MS,
        "the floor must not override the default"
    );
    assert!(
        MAX_POLL_MS > DEFAULT_POLL_MS,
        "the ceiling must not override the default"
    );
    assert!(MIN_POLL_MS > 0, "zero would be a busy loop, not a floor");
    assert!(
        RELAXED_POLL_MS * 4 <= ENGINE_MAX_ORDERBOOK_STALE_MS,
        "the relaxed cadence must stay well inside the engine's staleness budget"
    );
    assert!(
        CRITICAL_POLL_MS >= MIN_POLL_MS,
        "the critical cadence may not undercut the floor"
    );
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU16, Ordering};

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    /// A venue-shaped token id: 77 decimal digits, as the CLOB and Gamma both
    /// use.
    ///
    /// Deliberately *not* the zero-padded hex form. The SDK parses token ids into
    /// `U256` and re-serializes them canonically as decimal, so a padded or
    /// hex-form id would be echoed back in a different form than it was sent —
    /// which is exactly the class of mismatch that would silently key a book
    /// under an id the engine never looks up. Real ids already round-trip, and
    /// this shape keeps that property under test.
    fn token(n: u8) -> String {
        let base = "2174263314346390629056905015582624153306727273689761495048815684794993883645";
        format!("{base}{n}")
    }

    /// Depth as the feed forwards it: the bids and asks for one token.
    type Depth = (Vec<(Decimal, Decimal)>, Vec<(Decimal, Decimal)>);

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    fn content_length(head: &str) -> usize {
        head.lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if !k.eq_ignore_ascii_case("content-length") {
                    return None;
                }
                v.trim().parse().ok()
            })
            .unwrap_or(0)
    }

    /// One `POST /books` response body: an array of book summaries, one per
    /// requested token, in the wire shape the real CLOB returns.
    fn books_json(ids: &[String]) -> String {
        let books: Vec<serde_json::Value> = ids
            .iter()
            .map(|id| {
                serde_json::json!({
                    "market": "0x0000000000000000000000000000000000000000000000000000000000000001",
                    "asset_id": id,
                    "timestamp": "1700000000000",
                    "hash": "deadbeef",
                    "bids": [{"price": "0.40", "size": "10"}],
                    "asks": [{"price": "0.50", "size": "5"}],
                    "min_order_size": "5",
                    "neg_risk": true,
                    "tick_size": "0.01",
                    "last_trade_price": "0.45"
                })
            })
            .collect();
        serde_json::to_string(&books).expect("serialize books")
    }

    /// One request the fake venue saw: the instant it landed, and the token ids
    /// it asked for.
    type SeenRequest = (std::time::Instant, Vec<String>);

    /// A throwaway HTTP/1.1 server that answers `POST /books` and records the
    /// token ids each request asked for.
    ///
    /// Hand-rolled rather than pulling in a test HTTP framework: the contract
    /// under test is just "POST an array of token ids, get an array of books
    /// back", and the SDK client takes its host as a parameter, so a small
    /// responder keeps this test dependency-free.
    struct FakeClob {
        url: String,
        /// Every request the venue saw, with the instant it was recorded. The
        /// timestamps are what let the backoff test assert on the *interval*
        /// between requests — the limiter's definition — rather than counting
        /// requests inside a wall-clock window, a shape that reads a loaded
        /// scheduler as a broken limiter (#320).
        requests: Arc<tokio::sync::Mutex<Vec<SeenRequest>>>,
        /// Whether any request offered `Accept-Encoding: gzip`.
        offered_gzip: Arc<std::sync::atomic::AtomicBool>,
        _stop: tokio::sync::oneshot::Sender<()>,
    }

    impl FakeClob {
        async fn start(status: u16) -> Self {
            Self::start_with(status, false).await
        }

        /// `gzip`: answer a request that offers gzip with a gzipped body and
        /// `Content-Encoding: gzip`, as the real CLOB does.
        async fn start_with(status: u16, gzip: bool) -> Self {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let addr = listener.local_addr().expect("addr");
            let requests = Arc::new(tokio::sync::Mutex::new(Vec::new()));
            let status = Arc::new(AtomicU16::new(status));
            let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
            let srv_requests = Arc::clone(&requests);
            let srv_status = Arc::clone(&status);
            let offered_gzip = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let srv_offered = Arc::clone(&offered_gzip);
            // Signal so `start()` does not return until the accept loop is actually
            // accepting: on a current_thread runtime, a `tokio::spawn`ed task does
            // not run until the spawning task yields, so without this the client
            // would connect before the server is listening and hang forever.
            let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
            let srv_ready = ready_tx;

            tokio::spawn(async move {
                let _ = srv_ready.send(());
                loop {
                    let accepted = tokio::select! {
                        a = listener.accept() => a,
                        _ = &mut stop_rx => break,
                    };
                    match accepted {
                        Ok((tcp, _peer)) => {
                            let reqs = Arc::clone(&srv_requests);
                            let status = Arc::clone(&srv_status);
                            let offered = Arc::clone(&srv_offered);
                            tokio::spawn(async move {
                                let mut tcp = tcp;
                                // Headers first, then exactly `Content-Length` body bytes:
                                // the body follows the headers on the same connection and
                                // is not guaranteed to arrive in the same read.
                                let mut buf: Vec<u8> = Vec::new();
                                let mut tmp = [0u8; 4096];
                                let mut head = String::new();
                                let body = loop {
                                    if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                                        head = String::from_utf8_lossy(&buf[..pos]).to_string();
                                        let len = content_length(&head);
                                        if buf.len() >= pos + 4 + len {
                                            break buf[pos + 4..pos + 4 + len].to_vec();
                                        }
                                    }
                                    match tcp.read(&mut tmp).await {
                                        Ok(0) | Err(_) => break Vec::new(),
                                        Ok(n) => buf.extend_from_slice(&tmp[..n]),
                                    }
                                };
                                let ids: Vec<String> =
                                    serde_json::from_slice::<Vec<serde_json::Value>>(&body)
                                        .map(|v| {
                                            v.iter()
                                                .filter_map(|e| {
                                                    e.get("token_id")
                                                        .and_then(|t| t.as_str())
                                                        .map(str::to_string)
                                                })
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                reqs.lock()
                                    .await
                                    .push((std::time::Instant::now(), ids.clone()));

                                let code = status.load(Ordering::SeqCst);
                                let (reason, payload) = if code == 200 {
                                    ("200 OK", books_json(&ids))
                                } else {
                                    (
                                        "429 Too Many Requests",
                                        String::from("{\"error\":\"rate limited\"}"),
                                    )
                                };
                                let wants_gzip = head.lines().any(|l| {
                                    l.split_once(':').is_some_and(|(k, v)| {
                                        k.eq_ignore_ascii_case("accept-encoding")
                                            && v.to_ascii_lowercase().contains("gzip")
                                    })
                                });
                                if wants_gzip {
                                    offered.store(true, Ordering::SeqCst);
                                }
                                let (encoding, payload): (&str, Vec<u8>) = if gzip && wants_gzip {
                                    use std::io::Write;
                                    let mut enc = flate2::write::GzEncoder::new(
                                        Vec::new(),
                                        flate2::Compression::default(),
                                    );
                                    enc.write_all(payload.as_bytes()).expect("gzip");
                                    ("Content-Encoding: gzip\r\n", enc.finish().expect("gzip"))
                                } else {
                                    ("", payload.into_bytes())
                                };
                                let mut resp = format!(
                                    "HTTP/1.1 {reason}\r\nContent-Type: application/json\r\n\
                                 {encoding}Content-Length: {}\r\nConnection: close\r\n\r\n",
                                    payload.len()
                                )
                                .into_bytes();
                                resp.extend_from_slice(&payload);
                                let _ = tcp.write_all(&resp).await;
                                let _ = tcp.flush().await;
                            });
                        }
                        Err(_) => break,
                    }
                }
            });

            let _ = ready_rx.await;

            Self {
                url: format!("http://{addr}"),
                requests,
                offered_gzip,
                _stop: stop_tx,
            }
        }

        async fn seen(&self) -> Vec<SeenRequest> {
            self.requests.lock().await.clone()
        }

        /// Wait until at least `n` requests have arrived, then return all of them.
        async fn wait_for_requests(&self, n: usize) -> Vec<SeenRequest> {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let seen = self.seen().await;
                if seen.len() >= n {
                    return seen;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "only {} poll(s) arrived within 5s, wanted {n}: {seen:?}",
                    seen.len()
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    /// A poll must deliver a book per subscribed token, with the venue's depth
    /// intact: the REST response replaces the book wholesale, so dropping levels
    /// here would silently narrow what every strategy sees. 盘口批次原子化：
    /// 整批书必须以一个 `FeedEvent::Books` 一次性交付 —— 每本同批时间戳，
    /// 深度原样携带。
    #[tokio::test]
    async fn poll_delivers_a_book_for_every_subscribed_token() {
        let srv = FakeClob::start(200).await;
        let a = token(1);
        let b = token(2);
        let (ev_tx, mut ev_rx) = mpsc::channel::<FeedEvent>(16);
        let (_ctl_tx, ctl_rx) = mpsc::channel::<Vec<String>>(4);
        let handle = tokio::spawn(poly_rest_loop(
            vec![a.clone(), b.clone()],
            ev_tx,
            ctl_rx,
            srv.url.clone(),
            250,
        ));
        // Give the current_thread runtime a tick so the FakeClob accept loop
        // reaches listener.accept() before the client connects; without it the
        // connect hangs (no task yields between spawn and first poll).
        tokio::time::sleep(Duration::from_millis(5)).await;

        // 第一条 book 事件必须是整批 Books（两 token 一条事件、同一时间戳）。
        let ev = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
            .await
            .expect("no book arrived within 5s")
            .expect("feed closed");
        handle.abort();
        let FeedEvent::Books {
            books,
            now_ms: batch_ts,
        } = ev
        else {
            panic!("expected a batch Books event, got {ev:?}");
        };
        assert_eq!(books.len(), 2, "the whole poll batch rides one event");
        let mut seen: HashMap<String, Depth> = HashMap::new();
        for (token_id, _min, bids, asks) in books {
            seen.insert(token_id, (bids, asks));
        }
        let (bids, asks) = seen.get(&a).expect("no book for the first token");
        assert_eq!(bids, &vec![(dec("0.40"), dec("10"))]);
        assert_eq!(asks, &vec![(dec("0.50"), dec("5"))]);
        assert!(seen.contains_key(&b), "no book for the second token");
        assert!(batch_ts > 0, "the batch carries a real timestamp");

        // The latency line follows the book batch. It must not be the first
        // event — the test above pins that — and it must name the request
        // time and the venue-stamp lag the archive itself does not keep.
        let info = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
            .await
            .expect("no poll log within 2s")
            .expect("feed closed");
        let FeedEvent::Info(line) = info else {
            panic!("expected the poll log after the batch, got {info:?}");
        };
        assert!(
            line.starts_with("poly poll ok "),
            "poll log must be the stable key=value line, got {line}"
        );
        assert!(line.contains("lat_ms="), "{line}");
        assert!(line.contains("tokens=2"), "{line}");
        assert!(
            line.contains("venue_lag_ms="),
            "venue timestamp must survive as a lag, got {line}"
        );
    }

    #[test]
    fn venue_lag_summary_is_upper_median_and_max() {
        assert_eq!(venue_lag_summary(1_000, &[]), None);
        // lags: 900, 800, 100 → sorted 100, 800, 900; upper median index 1.
        assert_eq!(venue_lag_summary(1_000, &[100, 200, 900]), Some((800, 900)));
        // A local clock behind the venue is a negative lag, not clamped to 0.
        assert_eq!(venue_lag_summary(1_000, &[1_050]), Some((-50, -50)));
        let line = poll_ok_line(42, 1_000, &[900], 1);
        assert_eq!(
            line,
            "poly poll ok lat_ms=42 venue_lag_ms=100 venue_lag_max_ms=100 tokens=1"
        );
    }

    /// The poll offers gzip and reads a gzipped answer: the books arrive intact
    /// from a compressed body, which is what cuts the feed's wire bytes.
    #[tokio::test]
    async fn the_poll_asks_for_gzip_and_reads_a_gzipped_answer() {
        let srv = FakeClob::start_with(200, true).await;
        let a = token(1);
        let (ev_tx, mut ev_rx) = mpsc::channel::<FeedEvent>(16);
        let (_ctl_tx, ctl_rx) = mpsc::channel::<Vec<String>>(4);
        let handle = tokio::spawn(poly_rest_loop(
            vec![a.clone()],
            ev_tx,
            ctl_rx,
            srv.url.clone(),
            250,
        ));
        tokio::time::sleep(Duration::from_millis(5)).await;
        let ev = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
            .await
            .expect("no book arrived within 5s")
            .expect("feed closed");
        handle.abort();
        assert!(
            srv.offered_gzip.load(Ordering::SeqCst),
            "the poll must offer Accept-Encoding: gzip"
        );
        let FeedEvent::Books { books, .. } = ev else {
            panic!("expected a batch Books event, got {ev:?}");
        };
        assert_eq!(books.len(), 1);
        let (token_id, _min, bids, asks) = &books[0];
        assert_eq!(token_id, &a);
        assert_eq!(bids, &vec![(dec("0.40"), dec("10"))]);
        assert_eq!(asks, &vec![(dec("0.50"), dec("5"))]);
    }

    #[test]
    fn the_urgency_tiers_map_onto_the_configured_cadence() {
        assert_eq!(cadence_ms(300, PollUrgency::Relaxed), 1_000);
        assert_eq!(cadence_ms(300, PollUrgency::Active), 300);
        assert_eq!(cadence_ms(300, PollUrgency::Critical), 250);
        // A slower configured cadence is never sped up by Relaxed or Active.
        assert_eq!(cadence_ms(2_000, PollUrgency::Relaxed), 2_000);
        assert_eq!(cadence_ms(2_000, PollUrgency::Active), 2_000);
        // The floor holds for Critical.
        assert_eq!(cadence_ms(MIN_POLL_MS, PollUrgency::Critical), MIN_POLL_MS);
    }

    /// A relaxed poller waits the relaxed interval; a switch to Critical cuts
    /// the wait at once instead of finishing the slow sleep.
    #[tokio::test]
    async fn a_faster_urgency_cuts_the_relaxed_wait() {
        let srv = FakeClob::start(200).await;
        let (ev_tx, mut ev_rx) = mpsc::channel::<FeedEvent>(64);
        let (_ctl_tx, ctl_rx) = mpsc::channel::<Vec<String>>(4);
        let (urgency_tx, urgency_rx) = tokio::sync::watch::channel(PollUrgency::Relaxed);
        let handle = tokio::spawn(poly_rest_loop_paced(
            vec![token(1)],
            ev_tx,
            ctl_rx,
            srv.url.clone(),
            300,
            Some(urgency_rx),
        ));
        tokio::spawn(async move { while ev_rx.recv().await.is_some() {} });
        tokio::time::sleep(Duration::from_millis(5)).await;
        let first = srv.wait_for_requests(1).await[0].0;
        // Still relaxed 400 ms later: no second poll yet (1 s interval).
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(srv.seen().await.len(), 1, "relaxed must not poll at 300 ms");
        urgency_tx.send(PollUrgency::Critical).unwrap();
        let seen = srv.wait_for_requests(2).await;
        handle.abort();
        let gap = seen[1].0.duration_since(first);
        assert!(
            gap < Duration::from_millis(800),
            "Critical must cut the 1 s relaxed wait; the gap was {gap:?}"
        );
    }

    /// A round rollover must switch the polled set over, and must not keep asking
    /// for the expired round's tokens.
    #[tokio::test]
    async fn rollover_polls_only_the_new_token_set() {
        let srv = FakeClob::start(200).await;
        let a = token(1);
        let b = token(2);
        let (ev_tx, _ev_rx) = mpsc::channel::<FeedEvent>(64);
        let (ctl_tx, ctl_rx) = mpsc::channel::<Vec<String>>(4);
        let handle = tokio::spawn(poly_rest_loop(
            vec![a.clone()],
            ev_tx,
            ctl_rx,
            srv.url.clone(),
            250,
        ));
        tokio::time::sleep(Duration::from_millis(5)).await;

        let first = srv.wait_for_requests(1).await;
        assert_eq!(
            first[0].1,
            vec![a.clone()],
            "the first poll must use the first token set"
        );

        ctl_tx.send(vec![b.clone()]).await.expect("send rollover");
        let after = srv.wait_for_requests(2).await;
        handle.abort();

        let latest = &after.last().expect("at least one later poll").1;
        assert!(
            latest.contains(&b),
            "the new round must be polled; polls={after:?}"
        );
        assert!(
            !latest.contains(&a),
            "the previous round must stop being polled; polls={after:?}"
        );
    }

    /// Re-sending the same token set must not cut the poll interval. The host
    /// re-publishes placeholder tokens on every discovery tick; if that were
    /// treated as a rollover, the 300 s placeholder cadence would collapse
    /// to the discovery cadence (~5 s), which is the traffic-economy bug
    /// measured after #126.
    #[tokio::test]
    async fn unchanged_token_set_does_not_cut_the_poll_interval() {
        let srv = FakeClob::start(200).await;
        let a = token(1);
        let (ev_tx, _ev_rx) = mpsc::channel::<FeedEvent>(64);
        let (ctl_tx, ctl_rx) = mpsc::channel::<Vec<String>>(4);
        let interval = Duration::from_millis(250);
        let handle = tokio::spawn(poly_rest_loop(
            vec![a.clone()],
            ev_tx,
            ctl_rx,
            srv.url.clone(),
            250,
        ));
        // Yield to the accept loop before the client connects: on the
        // current_thread runtime the first connect hangs until the FakeClob
        // task reaches `listener.accept()` (same startup tick as the other
        // poll tests). Without it the opening request never lands.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let first = srv.wait_for_requests(1).await;
        assert_eq!(first.len(), 1, "one opening poll");

        // Several identical republishes, including a reordered duplicate.
        ctl_tx.send(vec![a.clone()]).await.expect("send same set");
        ctl_tx
            .send(vec![a.clone(), a.clone()])
            .await
            .expect("send same set with dup");
        tokio::time::sleep(Duration::from_millis(80)).await;
        let mid = srv.seen().await.len();
        assert_eq!(
            mid, 1,
            "an unchanged set must not trigger a fetch before the interval elapses; polls so far={mid}"
        );

        // After the interval, the regular cadence should fire once more.
        tokio::time::sleep(interval + Duration::from_millis(120)).await;
        let after_wait = srv.seen().await.len();
        handle.abort();
        assert!(
            after_wait >= 2,
            "the cadence must still poll after the interval; polls={after_wait}"
        );
        // And must not have burst: two polls in ~250+80+120 ms is expected,
        // a cut-the-wait bug would have produced extra polls from the sends.
        assert!(
            after_wait <= 3,
            "unchanged republishes must not burst; polls={after_wait}"
        );
    }

    /// A changed set must still cut the wait (roll / promote / demote).
    #[tokio::test]
    async fn changed_token_set_still_cuts_the_wait() {
        let srv = FakeClob::start(200).await;
        let a = token(1);
        let b = token(2);
        let (ev_tx, _ev_rx) = mpsc::channel::<FeedEvent>(64);
        let (ctl_tx, ctl_rx) = mpsc::channel::<Vec<String>>(4);
        let handle = tokio::spawn(poly_rest_loop(
            vec![a.clone()],
            ev_tx,
            ctl_rx,
            srv.url.clone(),
            5_000, // long interval: a cut must be the only way to see poll 2 quickly
        ));
        // Same startup tick: with no yield the first connect can hang against
        // an accept loop that has not armed yet, and the 5 s interval makes
        // that a full timeout rather than a retry.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let _ = srv.wait_for_requests(1).await;
        ctl_tx.send(vec![b.clone()]).await.expect("send new set");
        let after = srv.wait_for_requests(2).await;
        handle.abort();
        let latest = &after.last().expect("second poll").1;
        assert!(
            latest.contains(&b) && !latest.contains(&a),
            "a real set change must poll immediately; polls={after:?}"
        );
    }

    /// A token set with nothing parseable in it must not become a request loop.
    /// `FeedEvent` cannot express "invalid", so the failure mode would otherwise
    /// be a busy loop against the venue at whatever rate the CPU allows.
    #[tokio::test]
    async fn an_unparseable_token_set_waits_instead_of_spinning() {
        let srv = FakeClob::start(200).await;
        let (ev_tx, _ev_rx) = mpsc::channel::<FeedEvent>(64);
        let (_ctl_tx, ctl_rx) = mpsc::channel::<Vec<String>>(4);
        let handle = tokio::spawn(poly_rest_loop(
            vec!["not-a-token".to_string()],
            ev_tx,
            ctl_rx,
            srv.url.clone(),
            250,
        ));

        tokio::time::sleep(Duration::from_millis(400)).await;
        let polls = srv.seen().await.len();
        handle.abort();
        assert_eq!(
            polls, 0,
            "a set with no parseable token id must not be polled at all"
        );
    }

    /// A 429 must reduce the call rate rather than retry into the limit.
    ///
    /// The venue advertised no rate-limit headers and answered 15 consecutive
    /// 1/second calls with 200, so this path guards a limit that has not been
    /// observed rather than one that has.
    ///
    /// Anchored on observed requests and judged by the gap between them (#320):
    /// the limiter's definition is the delay between polls, and that delay only
    /// ever *grows* when the scheduler is loaded. The previous revision slept a
    /// fixed 900 ms and counted requests in it, so a busy machine that had not
    /// yet issued its first poll read as "the poller gave up" — a false red
    /// reproduced at 24/24 under 8-way load (and removed by this shape).
    #[tokio::test]
    async fn a_rate_limited_poll_backs_off() {
        let srv = FakeClob::start(429).await;
        let (ev_tx, mut ev_rx) = mpsc::channel::<FeedEvent>(64);
        let (_ctl_tx, ctl_rx) = mpsc::channel::<Vec<String>>(4);
        let handle = tokio::spawn(poly_rest_loop(
            vec![token(1)],
            ev_tx,
            ctl_rx,
            srv.url.clone(),
            MIN_POLL_MS,
        ));
        tokio::time::sleep(Duration::from_millis(5)).await;

        // Wait for each poll to actually land before judging it. "It must keep
        // trying" is thus observed, not budgeted: if the poller stops after one
        // request, the wait itself fails with "only N poll(s) arrived".
        srv.wait_for_requests(1).await;
        let after_first = srv.wait_for_requests(2).await;
        let after_second = srv.wait_for_requests(3).await;
        handle.abort();

        // Doubling from the 250 ms floor: the gap after the first 429 is ~500 ms,
        // after the second ~1000 ms. tokio timers never fire early, so both are
        // lower bounds a loaded machine can only stretch — that is what makes
        // these assertions load-proof. 450/900 ms separate cleanly from a limiter
        // that ignored 429 (gaps would stay at ~250 ms) and from one that backs
        // off only once (the second gap would stay at ~500 ms).
        let first_gap = after_first[1].0 - after_first[0].0;
        assert!(
            first_gap >= Duration::from_millis(450),
            "429 must reduce the poll rate; the first gap was {first_gap:?}"
        );
        let second_gap = after_second[2].0 - after_second[1].0;
        assert!(
            second_gap >= Duration::from_millis(900),
            "the backoff must keep doubling; the second gap was {second_gap:?}"
        );
        assert!(
            !ev_rx
                .try_recv()
                .is_ok_and(|e| matches!(e, FeedEvent::Book { .. } | FeedEvent::Books { .. })),
            "a rate-limited response must not produce a book"
        );
    }

    #[test]
    fn poll_ms_falls_back_to_the_default() {
        // Every "I did not really set this" shape must land on the default, so a
        // typo cannot become a busy loop.
        assert_eq!(parse_poll_ms(None), DEFAULT_POLL_MS);
        assert_eq!(parse_poll_ms(Some("")), DEFAULT_POLL_MS);
        assert_eq!(parse_poll_ms(Some("  ")), DEFAULT_POLL_MS);
        assert_eq!(parse_poll_ms(Some("0")), DEFAULT_POLL_MS);
        assert_eq!(parse_poll_ms(Some("-1")), DEFAULT_POLL_MS);
        assert_eq!(parse_poll_ms(Some("1s")), DEFAULT_POLL_MS);
        assert_eq!(parse_poll_ms(Some("1000ms")), DEFAULT_POLL_MS);
    }

    #[test]
    fn poll_ms_is_clamped_into_the_supported_band() {
        assert_eq!(parse_poll_ms(Some("1")), MIN_POLL_MS);
        assert_eq!(parse_poll_ms(Some("100")), MIN_POLL_MS);
        assert_eq!(parse_poll_ms(Some(" 2000 ")), 2_000);
        assert_eq!(parse_poll_ms(Some("9999999")), MAX_POLL_MS);
    }

    /// The default cadence must not trip its own warning: a shipped default that
    /// logs a warning on every start is a warning nobody reads.
    #[test]
    fn the_default_cadence_is_inside_the_engines_staleness_budget() {
        let budget = Some(ENGINE_MAX_ORDERBOOK_STALE_MS);
        assert_eq!(cadence_warning_with(DEFAULT_POLL_MS, budget), None);
        assert_eq!(cadence_warning_with(MIN_POLL_MS, budget), None);
    }

    /// A cadence that would leave the engine unpricable between polls must be
    /// reported, including one that is only *just* over once latency is added.
    #[test]
    fn a_cadence_past_the_staleness_budget_is_reported() {
        let budget = ENGINE_MAX_ORDERBOOK_STALE_MS;
        // Exactly at the boundary, with the latency allowance folded in, is
        // already too slow.
        let boundary = budget - LATENCY_ALLOWANCE_MS;
        assert_eq!(
            cadence_warning_with(boundary, Some(budget)),
            None,
            "the boundary itself is still fine"
        );
        assert!(
            cadence_warning_with(boundary + 1, Some(budget)).is_some(),
            "one millisecond past the boundary leaves no fresh book and must warn"
        );
        assert!(cadence_warning_with(budget, Some(budget)).is_some());
        assert!(cadence_warning_with(MAX_POLL_MS, Some(budget)).is_some());
    }

    /// Issue #205: the warning has to track the budget in force, not the compiled
    /// one. The same poll interval is fine under a widened budget and must warn
    /// under a tightened one — otherwise the operator who tightens the knob gets
    /// the "bot stopped trading" mystery the guard exists to explain.
    #[test]
    fn the_cadence_warning_tracks_the_configured_budget() {
        let poll = DEFAULT_POLL_MS;
        assert_eq!(
            cadence_warning_with(poll, Some(ENGINE_MAX_ORDERBOOK_STALE_MS)),
            None
        );
        assert_eq!(cadence_warning_with(poll, Some(60_000)), None);
        let tight = poll + LATENCY_ALLOWANCE_MS - 1;
        assert!(
            cadence_warning_with(poll, Some(tight)).is_some(),
            "a budget the poll cycle cannot meet must warn"
        );
        // `--max-orderbook-stale-ms 0` disables the check: no budget, nothing to
        // starve, so no warning even at the slowest cadence.
        assert_eq!(cadence_warning_with(MAX_POLL_MS, None), None);
    }

    /// `parse_stale_budget` has to agree with what the kernel lets through: the
    /// values it rejects at startup (exit 2) can never be the budget in force, so
    /// they fall back to the compiled default, and `0` means "check off".
    #[test]
    fn the_stale_budget_reader_agrees_with_the_kernel() {
        assert_eq!(
            parse_stale_budget(None),
            Some(ENGINE_MAX_ORDERBOOK_STALE_MS)
        );
        assert_eq!(
            parse_stale_budget(Some("")),
            Some(ENGINE_MAX_ORDERBOOK_STALE_MS)
        );
        assert_eq!(
            parse_stale_budget(Some("  ")),
            Some(ENGINE_MAX_ORDERBOOK_STALE_MS)
        );
        assert_eq!(parse_stale_budget(Some("1000")), Some(1_000));
        assert_eq!(parse_stale_budget(Some(" 15000 ")), Some(15_000));
        assert_eq!(parse_stale_budget(Some("0")), None);
        // Rejected by the kernel, so never the value in force.
        assert_eq!(
            parse_stale_budget(Some("-1")),
            Some(ENGINE_MAX_ORDERBOOK_STALE_MS)
        );
        assert_eq!(
            parse_stale_budget(Some("8s")),
            Some(ENGINE_MAX_ORDERBOOK_STALE_MS)
        );
        assert_eq!(
            parse_stale_budget(Some("600001")),
            Some(ENGINE_MAX_ORDERBOOK_STALE_MS)
        );
        assert_eq!(parse_stale_budget(Some("600000")), Some(600_000));
    }

    /// The ceiling has to keep the knob's own bounds honest: a max below the
    /// default would make the clamp silently rewrite the default. The constants
    /// themselves are checked in the compile-time block above; this exercises
    /// the clamp that depends on them.
    #[test]
    fn the_poll_band_does_not_rewrite_the_default() {
        assert_eq!(
            parse_poll_ms(Some(&DEFAULT_POLL_MS.to_string())),
            DEFAULT_POLL_MS
        );
    }

    #[tokio::test]
    async fn ws_health_relaxes_rest_and_disconnect_wakes_it_immediately() {
        let srv = FakeClob::start(200).await;
        let (ev_tx, mut ev_rx) = mpsc::channel::<FeedEvent>(64);
        let (_ctl_tx, ctl_rx) = mpsc::channel::<Vec<String>>(4);
        let (ws_tx, ws_rx) = tokio::sync::watch::channel(true);
        let handle = tokio::spawn(poly_rest_loop_with_ws(
            vec![token(1)],
            ev_tx,
            ctl_rx,
            srv.url.clone(),
            250,
            None,
            Some(ws_rx),
        ));
        tokio::spawn(async move { while ev_rx.recv().await.is_some() {} });
        tokio::time::sleep(Duration::from_millis(5)).await;

        let first = srv.wait_for_requests(1).await[0].0;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            srv.seen().await.len(),
            1,
            "REST must relax while WS is healthy"
        );

        ws_tx.send(false).unwrap();
        let seen = srv.wait_for_requests(2).await;
        handle.abort();
        let gap = seen[1].0.duration_since(first);
        assert!(
            gap < Duration::from_millis(1_200),
            "WS disconnect must immediately cut the 3 s reconcile wait; gap={gap:?}"
        );
    }

    #[test]
    fn stale_tick_lag_filter_drops_only_aged_real_epoch_ticks() {
        let now = 1_796_000_000_000i64;
        assert!(!is_tick_lag_stale(now - 500, now, 500));
        assert!(is_tick_lag_stale(now - 501, now, 500));
        assert!(!is_tick_lag_stale(now - 5_000, now, 0));
        assert!(!is_tick_lag_stale(20_000, now, 500));
        assert_eq!(resolve_max_tick_lag_ms(None), 2_000);
        assert_eq!(resolve_max_tick_lag_ms(Some("200")), 200);
        assert_eq!(resolve_max_tick_lag_ms(Some("0")), 0);
    }

    #[tokio::test]
    async fn coalesce_feed_burst_keeps_latest_per_token_and_preserves_min_size() {
        let (tx, mut rx) = mpsc::channel::<FeedEvent>(16);
        let a = token(1);
        let b = token(2);

        tx.send(FeedEvent::Books {
            books: vec![(
                a.clone(),
                Some(dec("5")),
                vec![(dec("0.40"), dec("10"))],
                vec![(dec("0.50"), dec("5"))],
            )],
            now_ms: 1_000,
        })
        .await
        .unwrap();
        tx.send(FeedEvent::Info("ignored in coalesced batch".to_string()))
            .await
            .unwrap();
        tx.send(FeedEvent::Books {
            books: vec![
                (
                    a.clone(),
                    None,
                    vec![(dec("0.42"), dec("12"))],
                    vec![(dec("0.48"), dec("8"))],
                ),
                (
                    b.clone(),
                    Some(dec("10")),
                    vec![(dec("0.51"), dec("20"))],
                    vec![(dec("0.59"), dec("15"))],
                ),
            ],
            now_ms: 1_050,
        })
        .await
        .unwrap();

        let first = rx.recv().await.unwrap();
        let (updates, latest_ts, frames) =
            coalesce_feed_burst(first, &mut rx).expect("coalesced batch");
        assert_eq!(frames, 2);
        assert_eq!(latest_ts, 1_050);
        assert_eq!(updates.len(), 2);

        let by_tok: HashMap<String, BookUpdate> = updates
            .into_iter()
            .map(|u| (u.token_id.clone(), u))
            .collect();
        let ua = by_tok.get(&a).expect("token a");
        assert_eq!(ua.bids, vec![(dec("0.42"), dec("12"))]);
        assert_eq!(ua.asks, vec![(dec("0.48"), dec("8"))]);
        assert_eq!(
            ua.min_order_size,
            Some(dec("5")),
            "WS delta with None must preserve earlier min_order_size in the same burst"
        );
        let ub = by_tok.get(&b).expect("token b");
        assert_eq!(ub.min_order_size, Some(dec("10")));
    }

    #[tokio::test]
    async fn quiet_orderbook_timestamps_do_not_trip_clock_guard() {
        let before = crate::clock_guard::CLOCK_GUARD.last_offset_ms();
        let before_server_time = crate::clock_guard::CLOCK_GUARD.use_server_time();

        let srv = FakeClob::start(200).await;
        let a = token(1);
        let (ev_tx, mut ev_rx) = mpsc::channel::<FeedEvent>(16);
        let (_ctl_tx, ctl_rx) = mpsc::channel::<Vec<String>>(4);
        let handle = tokio::spawn(poly_rest_loop(vec![a], ev_tx, ctl_rx, srv.url.clone(), 250));
        tokio::time::sleep(Duration::from_millis(5)).await;
        let _ = srv.wait_for_requests(1).await;
        let _ = tokio::time::timeout(Duration::from_millis(300), ev_rx.recv()).await;
        handle.abort();

        assert_eq!(
            crate::clock_guard::CLOCK_GUARD.last_offset_ms(),
            before,
            "orderbook polling must not mutate CLOCK_GUARD offset"
        );
        assert_eq!(
            crate::clock_guard::CLOCK_GUARD.use_server_time(),
            before_server_time,
            "quiet book timestamps must never flip CLOCK_GUARD"
        );
    }
}
