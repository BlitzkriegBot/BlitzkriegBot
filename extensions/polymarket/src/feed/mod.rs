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

use blitzkrieg_bk_contract::{BookUpdate, MarketHost, PollUrgency};
use rust_decimal::Decimal;
use std::sync::Arc;
mod clock;
mod rest;

use clock::clock_probe_loop;
#[cfg(test)]
use rest::poly_rest_loop_paced;
use rest::{poly_rest_loop, poly_rest_loop_with_ws};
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
/// One token's L2 book in a batch delivered to the [`MarketHost`], carrying
/// optional venue minimum size, upstream venue revision timestamp, and channel
/// authority priority so cross-channel REST/WS races cannot roll back quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchBook {
    pub token_id: String,
    pub min_order_size: Option<Decimal>,
    pub bids: Vec<(Decimal, Decimal)>,
    pub asks: Vec<(Decimal, Decimal)>,
    pub source_ts_ms: Option<i64>,
    pub source_priority: Option<u8>,
}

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

fn book_levels_equal(a: &[(Decimal, Decimal)], b: &[(Decimal, Decimal)]) -> bool {
    if a == b {
        return true;
    }
    a.len() == b.len() && a.len() > 1 && a.iter().zip(b.iter().rev()).all(|(x, y)| x == y)
}

fn should_replace_book_update(existing: &BookUpdate, incoming: &BookUpdate) -> bool {
    match (
        existing.source_ts_ms.filter(|&t| t > 0),
        incoming.source_ts_ms.filter(|&t| t > 0),
    ) {
        (Some(ex_ts), Some(in_ts)) => {
            if in_ts < ex_ts {
                false
            } else if in_ts > ex_ts {
                true
            } else {
                incoming.source_priority.unwrap_or(0) >= existing.source_priority.unwrap_or(0)
            }
        }
        _ => true,
    }
}

#[derive(Debug, Clone)]
struct FeedBookWatermark {
    source_ts_ms: i64,
    source_priority: u8,
    bids: Vec<(Decimal, Decimal)>,
    asks: Vec<(Decimal, Decimal)>,
}

/// Cross-channel per-token revision filter maintained by the Polymarket feed
/// pump across bursts so stale in-flight REST snapshots are dropped before
/// reaching `MarketHost::on_books`.
#[derive(Debug, Default)]
struct FeedBookMonotonicGuard {
    watermarks: std::collections::HashMap<String, FeedBookWatermark>,
}

impl FeedBookMonotonicGuard {
    fn filter_batch(&mut self, updates: Vec<BookUpdate>) -> Vec<BookUpdate> {
        let mut accepted = Vec::with_capacity(updates.len());
        for u in updates {
            let Some(in_ts) = u.source_ts_ms.filter(|&t| t > 0) else {
                accepted.push(u);
                continue;
            };
            let in_prio = u.source_priority.unwrap_or(0);
            if let Some(prev) = self.watermarks.get_mut(&u.token_id) {
                if in_ts < prev.source_ts_ms {
                    tracing::debug!(
                        token_id = %u.token_id,
                        incoming_source_ts_ms = in_ts,
                        watermark_source_ts_ms = prev.source_ts_ms,
                        incoming_priority = in_prio,
                        watermark_priority = prev.source_priority,
                        "dropped stale polymarket feed update with older venue timestamp"
                    );
                    continue;
                }
                if in_ts == prev.source_ts_ms && in_prio < prev.source_priority {
                    if !book_levels_equal(&prev.bids, &u.bids)
                        || !book_levels_equal(&prev.asks, &u.asks)
                    {
                        tracing::debug!(
                            token_id = %u.token_id,
                            source_ts_ms = in_ts,
                            incoming_priority = in_prio,
                            watermark_priority = prev.source_priority,
                            "dropped conflicting lower-priority same-ms polymarket feed update"
                        );
                        continue;
                    }
                    // Identical quiet-book poll: forward for freshness without
                    // lowering the recorded channel priority.
                    accepted.push(u);
                    continue;
                }
                prev.source_ts_ms = in_ts;
                prev.source_priority = in_prio;
                prev.bids = u.bids.clone();
                prev.asks = u.asks.clone();
                accepted.push(u);
            } else {
                self.watermarks.insert(
                    u.token_id.clone(),
                    FeedBookWatermark {
                        source_ts_ms: in_ts,
                        source_priority: in_prio,
                        bids: u.bids.clone(),
                        asks: u.asks.clone(),
                    },
                );
                accepted.push(u);
            }
        }
        accepted
    }
}

/// Drain and coalesce a burst of queued `FeedEvent`s into a single latest-per-token
/// batch so WebSocket bursts never back up the FIFO channel behind `core.lock()`.
///
/// Newest venue revision wins per `token_id` (falling back to arrival order when
/// untimed) while preserving any `Some(min_order_size)` carried by either side
/// in the same burst. `FeedEvent::Info` items are logged immediately.
fn coalesce_feed_burst(
    first: FeedEvent,
    ev_rx: &mut mpsc::Receiver<FeedEvent>,
) -> Option<(Vec<BookUpdate>, i64, usize)> {
    let mut by_token: std::collections::HashMap<String, BookUpdate> =
        std::collections::HashMap::new();
    let mut latest_ts_ms: i64 = 0;
    let mut frames: usize = 0;

    let mut merge_update = |incoming: BookUpdate| {
        if let Some(existing) = by_token.get_mut(&incoming.token_id) {
            if should_replace_book_update(existing, &incoming) {
                let merged_min = incoming.min_order_size.or(existing.min_order_size);
                *existing = BookUpdate {
                    min_order_size: merged_min,
                    ..incoming
                };
            } else if existing.min_order_size.is_none() && incoming.min_order_size.is_some() {
                existing.min_order_size = incoming.min_order_size;
            }
        } else {
            by_token.insert(incoming.token_id.clone(), incoming);
        }
    };

    let mut fold = |ev: FeedEvent| match ev {
        FeedEvent::Book {
            token_id,
            bids,
            asks,
            now_ms,
        } => {
            frames += 1;
            latest_ts_ms = latest_ts_ms.max(now_ms);
            merge_update(BookUpdate {
                token_id,
                bids,
                asks,
                ts_ms: now_ms,
                min_order_size: None,
                source_ts_ms: None,
                source_priority: None,
            });
        }
        FeedEvent::Books { books, now_ms } => {
            frames += 1;
            latest_ts_ms = latest_ts_ms.max(now_ms);
            for b in books {
                merge_update(BookUpdate {
                    token_id: b.token_id,
                    bids: b.bids,
                    asks: b.asks,
                    ts_ms: now_ms,
                    min_order_size: b.min_order_size,
                    source_ts_ms: b.source_ts_ms,
                    source_priority: b.source_priority,
                });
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
    // queued WS/REST burst per token before acquiring `core.lock()` once,
    // enforcing cross-channel per-token revision monotonicity across bursts.
    {
        let host = host.clone();
        let mut ev_rx = ev_rx;
        tokio::spawn(async move {
            let mut monotonic_guard = FeedBookMonotonicGuard::default();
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
                let updates = monotonic_guard.filter_batch(updates);
                if updates.is_empty() {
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

    let (ws_tx, ws_healthy_rx, hot_tokens_tx, priority_tokens_tx) =
        if ws_mode != crate::ws_book::WsMode::Off {
            let (ws_ctl_tx, ws_ctl_rx) = mpsc::channel::<Vec<String>>(16);
            let (ws_healthy_tx, ws_healthy_rx) = tokio::sync::watch::channel(false);
            let (hot_tx, hot_rx) = if ws_mode == crate::ws_book::WsMode::Auto {
                let (tx, rx) = tokio::sync::watch::channel(Vec::new());
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };
            let (priority_tx, priority_rx) = if ws_mode == crate::ws_book::WsMode::Auto {
                let (tx, rx) = tokio::sync::watch::channel(Vec::new());
                (Some(Arc::new(tx)), Some(rx))
            } else {
                (None, None)
            };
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
                    hot_rx,
                    priority_rx,
                )
                .await;
            });
            let rest_ws_rx = if ws_mode == crate::ws_book::WsMode::Always {
                Some(ws_healthy_rx)
            } else {
                None
            };
            (Some(ws_ctl_tx), rest_ws_rx, hot_tx, priority_tx)
        } else {
            (None, None, None, None)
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
                hot_tokens_tx,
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
        priority_tokens_tx,
        last_live: std::sync::Arc::new(std::sync::Mutex::new(LastDelivered::default())),
        last_placeholder: std::sync::Arc::new(std::sync::Mutex::new(LastDelivered::default())),
        _ev: ev_tx,
    }
}

/// Per-channel cache of the last token set successfully delivered to REST and
/// WS control queues. Tracked independently so a transient WS queue-full drop
/// is retried on the next republish without suppressing WS or re-sending REST.
#[derive(Debug, Default)]
struct LastDelivered {
    rest: Option<Vec<String>>,
    ws: Option<Vec<String>>,
}

/// Handle for subscribing additional tokens at runtime (new rounds).
#[derive(Debug, Clone)]
pub struct FeedHandle {
    tx: mpsc::Sender<Vec<String>>,
    ws_tx: Option<mpsc::Sender<Vec<String>>>,
    placeholder_tx: mpsc::Sender<Vec<String>>,
    urgency_tx: Arc<tokio::sync::watch::Sender<PollUrgency>>,
    priority_tokens_tx: Option<Arc<tokio::sync::watch::Sender<Vec<String>>>>,
    last_live: std::sync::Arc<std::sync::Mutex<LastDelivered>>,
    last_placeholder: std::sync::Arc<std::sync::Mutex<LastDelivered>>,
    _ev: mpsc::Sender<FeedEvent>,
}

impl FeedHandle {
    /// Replace the Polymarket orderbook subscription set (new round tokens).
    pub async fn subscribe(&self, tokens: Vec<String>) {
        let (rest_changed, ws_changed) = {
            let guard = self.last_live.lock().unwrap_or_else(|e| e.into_inner());
            let rest_changed = !guard
                .rest
                .as_ref()
                .is_some_and(|prev| same_token_set(prev, &tokens));
            let ws_changed = self.ws_tx.is_some()
                && !guard
                    .ws
                    .as_ref()
                    .is_some_and(|prev| same_token_set(prev, &tokens));
            (rest_changed, ws_changed)
        };
        if !rest_changed && !ws_changed {
            return;
        }
        if rest_changed {
            crate::venue::prewarm_hint(&tokens);
        }
        let ws_ok = if let Some(ws_tx) = &self.ws_tx
            && ws_changed
        {
            ws_tx.send(tokens.clone()).await.is_ok()
        } else {
            false
        };
        let rest_ok = if rest_changed {
            self.tx.send(tokens.clone()).await.is_ok()
        } else {
            false
        };
        let mut guard = self.last_live.lock().unwrap_or_else(|e| e.into_inner());
        if rest_ok {
            guard.rest = Some(tokens.clone());
        }
        if ws_ok {
            guard.ws = Some(tokens);
        }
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
    fn set_priority_tokens(&self, tokens: Vec<String>) {
        if let Some(tx) = &self.priority_tokens_tx {
            tx.send_if_modified(|current| {
                if same_token_set(current, &tokens) {
                    return false;
                }
                *current = tokens;
                true
            });
        }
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
    last: &std::sync::Mutex<LastDelivered>,
    tokens: Vec<String>,
    prewarm: bool,
) {
    let mut guard = last.lock().unwrap_or_else(|e| e.into_inner());
    let rest_changed = !guard
        .rest
        .as_ref()
        .is_some_and(|prev| same_token_set(prev, &tokens));
    let ws_changed = ws_tx.is_some()
        && !guard
            .ws
            .as_ref()
            .is_some_and(|prev| same_token_set(prev, &tokens));
    if !rest_changed && !ws_changed {
        return;
    }
    if rest_changed {
        match tx.try_send(tokens.clone()) {
            Ok(()) => {
                if prewarm {
                    crate::venue::prewarm_hint(&tokens);
                }
                guard.rest = Some(tokens.clone());
            }
            Err(e) => {
                // Leave the REST cache untouched so the next republish retries, and
                // make the drop visible: a silently unsent subscription means the
                // feed polls a stale token set while the kernel believes it
                // published this one (R7.1 L4 — a failed dependency must not look
                // like success).
                tracing::warn!(
                    tokens = tokens.len(),
                    error = %e,
                    "subscription control send dropped (channel full or closed) — \
                     REST token-set cache NOT advanced, the next publish will retry"
                );
            }
        }
    }
    if let Some(ws_tx) = ws_tx
        && ws_changed
    {
        match ws_tx.try_send(tokens.clone()) {
            Ok(()) => {
                guard.ws = Some(tokens);
            }
            Err(e) => {
                tracing::warn!(
                    tokens = tokens.len(),
                    error = %e,
                    "WS subscription control send dropped (channel full or closed) — \
                     WS token-set cache NOT advanced, the next publish will retry"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::str::FromStr;
    use std::sync::atomic::{AtomicU16, Ordering};
    use std::time::Duration;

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
        for b in books {
            assert_eq!(b.source_priority, Some(BookUpdate::SOURCE_PRIORITY_REST));
            assert!(b.source_ts_ms.is_some_and(|t| t > 0));
            seen.insert(b.token_id, (b.bids, b.asks));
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
        let book = &books[0];
        assert_eq!(book.token_id, a);
        assert_eq!(book.bids, vec![(dec("0.40"), dec("10"))]);
        assert_eq!(book.asks, vec![(dec("0.50"), dec("5"))]);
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
            None,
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
            books: vec![BatchBook {
                token_id: a.clone(),
                min_order_size: Some(dec("5")),
                bids: vec![(dec("0.40"), dec("10"))],
                asks: vec![(dec("0.50"), dec("5"))],
                source_ts_ms: Some(1_700_000_001_000),
                source_priority: Some(BookUpdate::SOURCE_PRIORITY_REST),
            }],
            now_ms: 1_000,
        })
        .await
        .unwrap();
        tx.send(FeedEvent::Info("ignored in coalesced batch".to_string()))
            .await
            .unwrap();
        tx.send(FeedEvent::Books {
            books: vec![
                BatchBook {
                    token_id: a.clone(),
                    min_order_size: None,
                    bids: vec![(dec("0.42"), dec("12"))],
                    asks: vec![(dec("0.48"), dec("8"))],
                    source_ts_ms: Some(1_700_000_001_050),
                    source_priority: Some(BookUpdate::SOURCE_PRIORITY_WS),
                },
                BatchBook {
                    token_id: b.clone(),
                    min_order_size: Some(dec("10")),
                    bids: vec![(dec("0.51"), dec("20"))],
                    asks: vec![(dec("0.59"), dec("15"))],
                    source_ts_ms: Some(1_700_000_001_050),
                    source_priority: Some(BookUpdate::SOURCE_PRIORITY_REST),
                },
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
    async fn coalesce_feed_burst_refuses_older_rest_snapshot_overwriting_newer_ws() {
        let (tx, mut rx) = mpsc::channel::<FeedEvent>(16);
        let tok = token(1);

        // Newer WS update enters the queue first (venue_ts = 2_000).
        tx.send(FeedEvent::Books {
            books: vec![BatchBook {
                token_id: tok.clone(),
                min_order_size: None,
                bids: vec![(dec("0.58"), dec("20"))],
                asks: vec![(dec("0.60"), dec("20"))],
                source_ts_ms: Some(1_700_000_002_000),
                source_priority: Some(BookUpdate::SOURCE_PRIORITY_WS),
            }],
            now_ms: 2_010,
        })
        .await
        .unwrap();
        // In-flight REST response arrives later (local now_ms = 2_050) but carries
        // an older venue timestamp (venue_ts = 1_500) with a stale crossing ask.
        tx.send(FeedEvent::Books {
            books: vec![BatchBook {
                token_id: tok.clone(),
                min_order_size: Some(dec("5")),
                bids: vec![(dec("0.44"), dec("10"))],
                asks: vec![(dec("0.45"), dec("10"))],
                source_ts_ms: Some(1_700_000_001_500),
                source_priority: Some(BookUpdate::SOURCE_PRIORITY_REST),
            }],
            now_ms: 2_050,
        })
        .await
        .unwrap();

        let first = rx.recv().await.unwrap();
        let (updates, _latest_ts, frames) =
            coalesce_feed_burst(first, &mut rx).expect("coalesced batch");
        assert_eq!(frames, 2);
        assert_eq!(updates.len(), 1);
        assert_eq!(
            updates[0].asks,
            vec![(dec("0.60"), dec("20"))],
            "older REST snapshot must never roll back newer WS quotes inside a burst"
        );
        assert_eq!(updates[0].source_ts_ms, Some(1_700_000_002_000));
        assert_eq!(
            updates[0].min_order_size,
            Some(dec("5")),
            "min_order_size metadata from the REST poll is still preserved"
        );
    }

    #[test]
    fn monotonic_guard_drops_older_and_conflicting_same_ms_rest_across_batches() {
        let mut guard = FeedBookMonotonicGuard::default();
        let tok = token(1);

        let mk = |ask: &str, vts: i64, prio: u8, min: Option<&str>| BookUpdate {
            token_id: tok.clone(),
            bids: vec![(dec("0.40"), dec("10"))],
            asks: vec![(dec(ask), dec("10"))],
            ts_ms: vts + 10,
            min_order_size: min.map(dec),
            source_ts_ms: Some(vts),
            source_priority: Some(prio),
        };

        // 1. Fresh WS update establishes watermark at vts=2000 (WS).
        let out1 = guard.filter_batch(vec![mk(
            "0.60",
            1_700_000_002_000,
            BookUpdate::SOURCE_PRIORITY_WS,
            None,
        )]);
        assert_eq!(out1.len(), 1);
        assert_eq!(out1[0].asks, vec![(dec("0.60"), dec("10"))]);

        // 2. Older in-flight REST poll (vts=1500) is dropped completely.
        let out2 = guard.filter_batch(vec![mk(
            "0.45",
            1_700_000_001_500,
            BookUpdate::SOURCE_PRIORITY_REST,
            Some("5"),
        )]);
        assert!(out2.is_empty(), "strictly older REST poll must be dropped");

        // 3. Conflicting same-ms REST poll (vts=2000, different ask) is dropped.
        let out3 = guard.filter_batch(vec![mk(
            "0.45",
            1_700_000_002_000,
            BookUpdate::SOURCE_PRIORITY_REST,
            Some("5"),
        )]);
        assert!(
            out3.is_empty(),
            "conflicting same-ms REST snapshot must not overwrite WS"
        );

        // 4. Identical quiet-book REST poll (vts=2000, same levels) passes for
        // freshness without downgrading WS authority.
        let out4 = guard.filter_batch(vec![mk(
            "0.60",
            1_700_000_002_000,
            BookUpdate::SOURCE_PRIORITY_REST,
            Some("5"),
        )]);
        assert_eq!(out4.len(), 1);

        // 5. Another conflicting same-ms REST poll is STILL blocked (priority stayed WS).
        let out5 = guard.filter_batch(vec![mk(
            "0.45",
            1_700_000_002_000,
            BookUpdate::SOURCE_PRIORITY_REST,
            None,
        )]);
        assert!(out5.is_empty());

        // 6. Newer REST update (vts=3000) advances watermark cleanly (WS failover).
        let out6 = guard.filter_batch(vec![mk(
            "0.58",
            1_700_000_003_000,
            BookUpdate::SOURCE_PRIORITY_REST,
            Some("5"),
        )]);
        assert_eq!(out6.len(), 1);
        assert_eq!(out6[0].asks, vec![(dec("0.58"), dec("10"))]);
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

    #[test]
    fn ws_retry_latest_set() {
        let (rest_tx, mut rest_rx) = mpsc::channel::<Vec<String>>(4);
        let (ws_tx, mut ws_rx) = mpsc::channel::<Vec<String>>(1);
        let last = std::sync::Mutex::new(LastDelivered::default());

        // Pre-fill WS control channel so the first WS try_send hits Full.
        ws_tx.try_send(vec![token(9)]).unwrap();

        let set_a = vec![token(1), token(2)];
        try_send_if_changed(&rest_tx, Some(&ws_tx), &last, set_a.clone(), false);

        // REST succeeded and received set_a; WS still only holds the blocking item.
        assert_eq!(rest_rx.try_recv().unwrap(), set_a);
        assert!(rest_rx.try_recv().is_err());
        assert_eq!(ws_rx.try_recv().unwrap(), vec![token(9)]);
        assert!(ws_rx.try_recv().is_err());

        // Republishing the exact same token set (even reordered) must retry WS
        // delivery without re-sending a duplicate message to REST.
        let set_a_reordered = vec![token(2), token(1)];
        try_send_if_changed(
            &rest_tx,
            Some(&ws_tx),
            &last,
            set_a_reordered.clone(),
            false,
        );

        assert!(rest_rx.try_recv().is_err(), "REST must not be re-sent");
        assert_eq!(ws_rx.try_recv().unwrap(), set_a_reordered);

        // Once both caches match, another identical republish is a no-op.
        try_send_if_changed(&rest_tx, Some(&ws_tx), &last, set_a, false);
        assert!(rest_rx.try_recv().is_err());
        assert!(ws_rx.try_recv().is_err());
    }

    #[test]
    fn rest_failure_preserves_cache_for_retry() {
        let (rest_tx, mut rest_rx) = mpsc::channel::<Vec<String>>(1);
        let (ws_tx, mut ws_rx) = mpsc::channel::<Vec<String>>(4);
        let last = std::sync::Mutex::new(LastDelivered::default());

        // Pre-fill REST control channel so REST try_send fails with Full.
        rest_tx.try_send(vec![token(9)]).unwrap();

        let set_a = vec![token(1), token(2)];
        try_send_if_changed(&rest_tx, Some(&ws_tx), &last, set_a.clone(), false);

        // WS succeeded; REST still holds only the blocking item.
        assert_eq!(ws_rx.try_recv().unwrap(), set_a);
        assert!(ws_rx.try_recv().is_err());
        assert_eq!(rest_rx.try_recv().unwrap(), vec![token(9)]);
        assert!(rest_rx.try_recv().is_err());

        // Republishing the same set must retry REST without re-sending WS.
        try_send_if_changed(&rest_tx, Some(&ws_tx), &last, set_a.clone(), false);
        assert_eq!(rest_rx.try_recv().unwrap(), set_a);
        assert!(ws_rx.try_recv().is_err(), "WS must not be re-sent");
    }
}
