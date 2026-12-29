//! Live bridge — connects a market plugin's `OrderExecutor` to the host.
//!
//! Runs only in live mode. It submits locally-accepted orders, drains the venue's
//! user-WS events into the host, and runs the periodic REST reconciliation sweep.
//! Everything goes through the `MarketHost` seam, so this module needs no core
//! types and lives entirely inside the Polymarket extension.
//!
//! If credentials are absent it stays inert, so a live binary without keys still
//! serves the socket.

use crate::cancel_guard::{CANCEL_LATENCY_WARN_MS, CancelIsolationGate, CancelLatencyTracker};
use crate::redeem::{self, RedeemConfig, RedeemOutcome};
use crate::venue::{VenueEvent, spawn_from_env};
use alloy::primitives::Address;
use blitzkrieg_bk_contract::net::now_ms;
use blitzkrieg_bk_contract::{
    CoreError, CoreErrorCode, MarketHost, ReconcileSnapshot, RedemptionFailure, RedemptionRequest,
};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Minimum spacing between failure-triggered capability probes, so a
/// persistently broken venue cannot turn the probe itself into a storm.
const PROBE_COOLDOWN_MS: i64 = 60_000;

/// Consecutive reconciliation sweeps that may fail before the bridge reports
/// the sweep channel itself as broken: the host freezes trading on it (E31-b).
const SWEEP_FAILURE_FREEZE: u32 = 3;

/// Redemptions and merges signed and broadcast at once. Each on-chain call
/// consumes the wallet's EOA nonce (and, for 1-of-1 Gnosis Safe proxies, the
/// Safe's on-chain `nonce()`). Strictly serializing (`1`) guarantees two
/// spawned tasks can never race the same nonce on Polygon.
const REDEEM_MAX_IN_FLIGHT: usize = 1;

/// Spawn the live bridge if credentials are present. `markets` only gates the
/// spawn (live with no markets = REST-only reconciliation); the user-WS
/// subscribes to the account-wide user stream so fills for later rounds are
/// never missed.
pub async fn spawn_if_configured(
    host: Arc<dyn MarketHost>,
    markets: Vec<String>,
) -> anyhow::Result<Option<tokio::task::JoinHandle<()>>> {
    if std::env::var("POLYMARKET_PRIVATE_KEY").is_err()
        || std::env::var("POLYMARKET_FUNDER_ADDRESS").is_err()
    {
        eprintln!(
            "polymarket-extension: live mode but POLYMARKET_* credentials absent — venue bridge disabled"
        );
        return Ok(None);
    }

    let (evt_tx, mut evt_rx) = mpsc::channel::<VenueEvent>(256);
    let venue = Arc::new(spawn_from_env(markets, evt_tx).await?);
    let (signer, funder) = (venue.signer.clone(), venue.funder.clone());

    // Redemption config, read once: a settled claim is redeemed on-chain by the
    // bridge itself when an endpoint is available, and reported as MANUAL
    // (loudly, and only once per claim) when it is not — never left silently
    // un-redeemed while the ledger waits for cash.
    let redeem_cfg = match (Address::from_str(&signer), Address::from_str(&funder)) {
        (Ok(s), Ok(h)) => RedeemConfig::from_env(s, h),
        (s, h) => Err(RedemptionFailure {
            message: format!("signer/funder address unreadable: {s:?} / {h:?}"),
            manual: true,
        }),
    };
    match &redeem_cfg {
        // Never echo the endpoint: it is operator config and may carry a key.
        Ok(c) => eprintln!(
            "polymarket-extension: on-chain redemption enabled (endpoint set, holder {})",
            c.holder
        ),
        Err(f) => eprintln!(
            "polymarket-extension: on-chain redemption NOT configured ({}); settled claims will \
             be reported as requiring manual redemption",
            f.message
        ),
    }

    // Seed the ledger from the venue so the reserve gate reflects real cash.
    match venue.balance().await {
        Ok(b) => {
            host.seed_balance("polymarket", b).await;
            eprintln!(
                "polymarket-extension: live bridge ready signer={signer} funder={funder} balance={b}"
            );
        }
        Err(e) => eprintln!("polymarket-extension: live balance fetch failed: {e}"),
    }

    // Startup capability self-check: if the venue paths trading needs are
    // broken (bad credentials, geoblock, venue down) the host freezes trading
    // BEFORE any order can go out — the same freeze an in-run probe triggers.
    match venue.self_check().await {
        Ok(report) => {
            if !report.ok {
                eprintln!("polymarket-extension: startup self-check FAILED");
            }
            host.on_self_check("polymarket", report).await;
        }
        Err(e) => eprintln!("polymarket-extension: startup self-check failed to run: {e}"),
    }

    // Startup orphan sweep: any order the venue still holds that the core does
    // NOT know about is an orphan (left by a crash or a previous process). Cancel
    // it before trading resumes so the bot can never walk away from a resting
    // order it does not track. Runs exactly once, at start.
    match venue.snapshot().await {
        Ok(snap) => {
            let venue_open = snap.open_order_ids;
            let known: std::collections::HashSet<String> =
                host.known_venue_order_ids().await.into_iter().collect();
            let orphans: Vec<String> = venue_open
                .into_iter()
                .filter(|id| !known.contains(id))
                .collect();
            let mut cancelled = 0usize;
            if orphans.len() >= 2 {
                match venue.cancel_batch(orphans.clone()).await {
                    Ok(outcome) => {
                        for id in &outcome.canceled {
                            cancelled += 1;
                            host.note_orphan_cancelled(id).await;
                            eprintln!("polymarket-extension: batch-cancelled orphan order {id}");
                        }
                        for (id, reason) in outcome.not_canceled {
                            eprintln!(
                                "polymarket-extension: startup batch orphan cancel did not cancel {id} ({reason}), retrying single cancel"
                            );
                            match venue.cancel(id.clone()).await {
                                Ok(()) => {
                                    cancelled += 1;
                                    host.note_orphan_cancelled(&id).await;
                                    eprintln!("polymarket-extension: cancelled orphan order {id}");
                                }
                                Err(e) => {
                                    eprintln!(
                                        "polymarket-extension: failed to cancel orphan {id}: {e}"
                                    );
                                    host.report_error(CoreError::new(
                                        CoreErrorCode::VenueError,
                                        format!("orphan cancel failed for {id}: {e}"),
                                    ))
                                    .await;
                                }
                            }
                        }
                    }
                    Err(batch_err) => {
                        eprintln!(
                            "polymarket-extension: batch orphan cancel failed ({batch_err}), falling back to per-order cancel"
                        );
                        for id in orphans {
                            match venue.cancel(id.clone()).await {
                                Ok(()) => {
                                    cancelled += 1;
                                    host.note_orphan_cancelled(&id).await;
                                    eprintln!("polymarket-extension: cancelled orphan order {id}");
                                }
                                Err(e) => {
                                    eprintln!(
                                        "polymarket-extension: failed to cancel orphan {id}: {e}"
                                    );
                                    host.report_error(CoreError::new(
                                        CoreErrorCode::VenueError,
                                        format!("orphan cancel failed for {id}: {e}"),
                                    ))
                                    .await;
                                }
                            }
                        }
                    }
                }
            } else {
                for id in orphans {
                    match venue.cancel(id.clone()).await {
                        Ok(()) => {
                            cancelled += 1;
                            host.note_orphan_cancelled(&id).await;
                            eprintln!("polymarket-extension: cancelled orphan order {id}");
                        }
                        Err(e) => {
                            eprintln!("polymarket-extension: failed to cancel orphan {id}: {e}");
                            host.report_error(CoreError::new(
                                CoreErrorCode::VenueError,
                                format!("orphan cancel failed for {id}: {e}"),
                            ))
                            .await;
                        }
                    }
                }
            }
            if cancelled > 0 {
                eprintln!(
                    "polymarket-extension: startup sweep cancelled {cancelled} orphan order(s)"
                );
            }
        }
        Err(e) => eprintln!(
            "polymarket-extension: startup orphan sweep skipped (snapshot failed: {e}; raw={:?})",
            e.raw
        ),
    }

    let recent_placements: Arc<std::sync::Mutex<Vec<(String, i64)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let placements_in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    // Decouple periodic REST reconciliation, settlements, redemptions, and merges
    // onto a dedicated background task so order egress never stalls behind slow GETs.
    tokio::spawn(polymarket_reconcile_loop(
        Arc::clone(&host),
        Arc::clone(&venue),
        Arc::clone(&recent_placements),
        Arc::clone(&placements_in_flight),
        redeem_cfg,
    ));

    // Coalescing background balance sync: fills notify this task instead of
    // blocking user-WS ingestion behind slow REST queries.
    let balance_sync_notify = Arc::new(tokio::sync::Notify::new());
    tokio::spawn({
        let host = Arc::clone(&host);
        let venue = Arc::clone(&venue);
        let notify = Arc::clone(&balance_sync_notify);
        async move {
            loop {
                notify.notified().await;
                sync_venue_balance(&host, &venue).await;
            }
        }
    });

    // Venue events (fills, order live/cancelled) get their own task: a fill is
    // applied the moment the user stream delivers it instead of waiting for an
    // in-flight `venue.place().await` on the egress loop. A fill that beats its
    // order's acceptance is held by the OME's unknown-order buffer.
    tokio::spawn({
        let host = Arc::clone(&host);
        let notify = Arc::clone(&balance_sync_notify);
        async move {
            while let Some(ev) = evt_rx.recv().await {
                dispatch_venue_event(&host, &notify, ev).await;
            }
        }
    });

    let handle = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut place_failures: u32 = 0;
        let mut rate_limit_streak: u32 = 0;
        let mut next_probe_ok_ms: i64 = 0;
        let mut rate_limit_until_ms: i64 = 0;
        let self_check_in_flight = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut cancel_gate = CancelIsolationGate::default();
        let mut cancel_latency = CancelLatencyTracker::default();
        let mut rate_limited_idle = false;

        // Persistent non-blocking JoinSets eliminate egress head-of-line blocking:
        // an in-flight 300ms-1,000ms order or cancel HTTP RTT never stalls newly
        // arriving urgent TP/SL exits, cancels, or sibling-asset entries.
        enum CancelBatchResult {
            Single {
                id: String,
                started: Instant,
                res: blitzkrieg_bk_contract::CoreResult<()>,
            },
            Batch {
                ids: Vec<String>,
                started: Instant,
                res: blitzkrieg_bk_contract::CoreResult<crate::venue::CancelBatchOutcome>,
            },
        }
        struct PlaceTaskOutcome {
            core_order_id: String,
            token_id: String,
            res: blitzkrieg_bk_contract::CoreResult<crate::venue::VenuePlace>,
        }
        let mut in_flight_cancels: tokio::task::JoinSet<CancelBatchResult> =
            tokio::task::JoinSet::new();
        let mut in_flight_places: tokio::task::JoinSet<PlaceTaskOutcome> =
            tokio::task::JoinSet::new();
        let mut in_flight_place_ids: std::collections::HashMap<tokio::task::Id, String> =
            std::collections::HashMap::new();

        loop {
            let mut should_drain_queues = false;
            if rate_limited_idle {
                // Avoid 100% CPU `core.lock()` busy-spin during HTTP 429 backoff
                // when only throttled non-urgent BUY entries remain pending.
                let remaining_ms =
                    rate_limit_until_ms.saturating_sub(now_ms()).clamp(10, 250) as u64;
                tokio::select! {
                    biased;
                    Some(joined) = in_flight_cancels.join_next(), if !in_flight_cancels.is_empty() => {
                        handle_cancel_completion(
                            &host,
                            &venue,
                            &mut cancel_gate,
                            &mut cancel_latency,
                            &mut in_flight_cancels,
                            joined,
                        ).await;
                    }
                    Some(joined) = in_flight_places.join_next_with_id(), if !in_flight_places.is_empty() => {
                        handle_place_join(
                            &host,
                            &venue,
                            &self_check_in_flight,
                            &mut cancel_gate,
                            &recent_placements,
                            &placements_in_flight,
                            &mut in_flight_place_ids,
                            &mut place_failures,
                            &mut rate_limit_streak,
                            &mut next_probe_ok_ms,
                            &mut rate_limit_until_ms,
                            joined,
                        ).await;
                    }
                    // hft-allow-sleep: bounded HTTP 429 rate-limit backoff preventing core.lock() busy-spin
                    _ = tokio::time::sleep(std::time::Duration::from_millis(remaining_ms)) => {
                        rate_limited_idle = false;
                        should_drain_queues = true;
                    }
                    _ = tick.tick() => {
                        rate_limited_idle = false;
                        should_drain_queues = true;
                    }
                }
            } else if let Some(wake) = host.wait_order_activity_for("polymarket") {
                tokio::select! {
                    biased;
                    Some(joined) = in_flight_cancels.join_next(), if !in_flight_cancels.is_empty() => {
                        handle_cancel_completion(
                            &host,
                            &venue,
                            &mut cancel_gate,
                            &mut cancel_latency,
                            &mut in_flight_cancels,
                            joined,
                        ).await;
                        should_drain_queues = true;
                    }
                    Some(joined) = in_flight_places.join_next_with_id(), if !in_flight_places.is_empty() => {
                        handle_place_join(
                            &host,
                            &venue,
                            &self_check_in_flight,
                            &mut cancel_gate,
                            &recent_placements,
                            &placements_in_flight,
                            &mut in_flight_place_ids,
                            &mut place_failures,
                            &mut rate_limit_streak,
                            &mut next_probe_ok_ms,
                            &mut rate_limit_until_ms,
                            joined,
                        ).await;
                        should_drain_queues = true;
                    }
                    _ = wake => {
                        should_drain_queues = true;
                    }
                    _ = tick.tick() => {
                        should_drain_queues = true;
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    Some(joined) = in_flight_cancels.join_next(), if !in_flight_cancels.is_empty() => {
                        handle_cancel_completion(
                            &host,
                            &venue,
                            &mut cancel_gate,
                            &mut cancel_latency,
                            &mut in_flight_cancels,
                            joined,
                        ).await;
                    }
                    Some(joined) = in_flight_places.join_next_with_id(), if !in_flight_places.is_empty() => {
                        handle_place_join(
                            &host,
                            &venue,
                            &self_check_in_flight,
                            &mut cancel_gate,
                            &recent_placements,
                            &placements_in_flight,
                            &mut in_flight_place_ids,
                            &mut place_failures,
                            &mut rate_limit_streak,
                            &mut next_probe_ok_ms,
                            &mut rate_limit_until_ms,
                            joined,
                        ).await;
                    }
                    _ = tick.tick() => {
                        should_drain_queues = true;
                    }
                }
            }

            if !should_drain_queues {
                continue;
            }

            cancel_gate.begin_tick(now_ms());

            // 1) Cancels always dispatch immediately onto the concurrent cancel
            //    JoinSet (never throttled by 429 entry backoff and never blocking
            //    sibling order or urgent exit dispatch).
            let cancel_ids = host.take_pending_cancels("polymarket").await;
            if !cancel_ids.is_empty() {
                let cancel_started = Instant::now();
                let venue_c = Arc::clone(&venue);
                if cancel_ids.len() == 1 {
                    let id = cancel_ids.into_iter().next().unwrap_or_default();
                    in_flight_cancels.spawn(async move {
                        let res = venue_c.cancel(id.clone()).await;
                        CancelBatchResult::Single {
                            id,
                            started: cancel_started,
                            res,
                        }
                    });
                } else {
                    let ids = cancel_ids;
                    in_flight_cancels.spawn(async move {
                        let res = venue_c.cancel_batch(ids.clone()).await;
                        CancelBatchResult::Batch {
                            ids,
                            started: cancel_started,
                            res,
                        }
                    });
                }
            }

            // 1b) Submit locally-accepted orders immediately onto the persistent
            //     place JoinSet so urgent exits & sibling entries fire in parallel
            //     with zero head-of-line delay.
            let place_now = now_ms();
            if !cancel_gate.is_globally_held() {
                let pending = host.take_pending_orders("polymarket").await;
                let rate_limited = place_now < rate_limit_until_ms;
                let mut skipped_for_429 = false;
                let mut urgent_allowed = Vec::new();
                let mut normal_allowed = Vec::new();
                for order in pending {
                    let is_urgent_exit = order.side == blitzkrieg_bk_contract::Side::Sell
                        || order.internal_key.starts_with("exit-hedge:")
                        || order.internal_key.starts_with("exit-hedge-maker:")
                        || order.internal_key.starts_with("exit-hedge-escape:");
                    if rate_limited && !is_urgent_exit {
                        skipped_for_429 = true;
                        continue;
                    }
                    if cancel_gate.is_token_blocked(&order.token_id, place_now) {
                        let err = CoreError::new(
                            CoreErrorCode::VenueError,
                            format!(
                                "per-token cancel isolation active for token {} — holding replacement order",
                                order.token_id
                            ),
                        );
                        host.on_order_rejected(&order.core_order_id, Some(err))
                            .await;
                    } else if is_urgent_exit {
                        urgent_allowed.push(order);
                    } else {
                        normal_allowed.push(order);
                    }
                }
                if urgent_allowed.is_empty() && normal_allowed.is_empty() && skipped_for_429 {
                    rate_limited_idle = true;
                }
                let total_allowed = urgent_allowed.len() + normal_allowed.len();
                if total_allowed > 0 {
                    placements_in_flight
                        .fetch_add(total_allowed, std::sync::atomic::Ordering::SeqCst);
                    // Spawn urgent exits first onto the priority lane so TP/SL
                    // & hedge orders never queue behind normal entries.
                    for order in urgent_allowed {
                        let venue_p = Arc::clone(&venue);
                        let core_order_id = order.core_order_id.clone();
                        let token_id = order.token_id.clone();
                        let tracked_id = core_order_id.clone();
                        let abort_h = in_flight_places.spawn(async move {
                            let res = venue_p.place_urgent(order).await;
                            PlaceTaskOutcome {
                                core_order_id,
                                token_id,
                                res,
                            }
                        });
                        in_flight_place_ids.insert(abort_h.id(), tracked_id);
                    }
                    for order in normal_allowed {
                        let venue_p = Arc::clone(&venue);
                        let core_order_id = order.core_order_id.clone();
                        let token_id = order.token_id.clone();
                        let tracked_id = core_order_id.clone();
                        let abort_h = in_flight_places.spawn(async move {
                            let res = venue_p.place(order).await;
                            PlaceTaskOutcome {
                                core_order_id,
                                token_id,
                                res,
                            }
                        });
                        in_flight_place_ids.insert(abort_h.id(), tracked_id);
                    }
                }
            } else if cancel_gate.is_globally_held() {
                eprintln!(
                    "polymarket-extension: untracked venue cancel failure active — order placement held globally this tick"
                );
            }
        }

        async fn handle_cancel_completion(
            host: &Arc<dyn MarketHost>,
            venue: &Arc<crate::venue::LiveVenue>,
            cancel_gate: &mut CancelIsolationGate,
            cancel_latency: &mut CancelLatencyTracker,
            in_flight_cancels: &mut tokio::task::JoinSet<CancelBatchResult>,
            joined: Result<CancelBatchResult, tokio::task::JoinError>,
        ) {
            match joined {
                Ok(CancelBatchResult::Single { id, started, res }) => {
                    match res {
                        Ok(()) => {
                            cancel_gate.record_cancel_ok(&id);
                            host.note_orphan_cancelled(&id).await;
                        }
                        Err(e) => {
                            cancel_gate.record_cancel_failed(&id, now_ms());
                            eprintln!("polymarket-extension: venue cancel failed for {id}: {e}");
                            host.report_error(e).await;
                        }
                    }
                    let elapsed_ms = started.elapsed().as_millis() as u64;
                    cancel_latency.record(elapsed_ms);
                    let p95 = cancel_latency.p95_ms();
                    if elapsed_ms >= CANCEL_LATENCY_WARN_MS || p95 >= CANCEL_LATENCY_WARN_MS {
                        eprintln!(
                            "polymarket-extension: cancel latency high count=1 rtt_ms={elapsed_ms} p50_ms={} p95_ms={p95}",
                            cancel_latency.p50_ms()
                        );
                    }
                }
                Ok(CancelBatchResult::Batch { ids, started, res }) => {
                    let cancel_count = ids.len();
                    match res {
                        Ok(outcome) => {
                            for id in &outcome.canceled {
                                cancel_gate.record_cancel_ok(id);
                                host.note_orphan_cancelled(id).await;
                            }
                            for (id, reason) in outcome.not_canceled {
                                cancel_gate.record_cancel_failed(&id, now_ms());
                                let err = CoreError::new(
                                    CoreErrorCode::VenueError,
                                    format!("venue batch cancel refused {id}: {reason}"),
                                );
                                eprintln!(
                                    "polymarket-extension: venue batch cancel did not cancel {id}: {reason}"
                                );
                                host.report_error(err).await;
                            }
                            let elapsed_ms = started.elapsed().as_millis() as u64;
                            cancel_latency.record(elapsed_ms);
                            let p95 = cancel_latency.p95_ms();
                            if elapsed_ms >= CANCEL_LATENCY_WARN_MS || p95 >= CANCEL_LATENCY_WARN_MS
                            {
                                eprintln!(
                                    "polymarket-extension: cancel latency high count={cancel_count} rtt_ms={elapsed_ms} p50_ms={} p95_ms={p95}",
                                    cancel_latency.p50_ms()
                                );
                            }
                        }
                        Err(batch_err) => {
                            eprintln!(
                                "polymarket-extension: batch cancel of {cancel_count} orders failed ({batch_err}), falling back to concurrent single cancels"
                            );
                            for id in ids {
                                let venue_c = Arc::clone(venue);
                                let retry_started = Instant::now();
                                in_flight_cancels.spawn(async move {
                                    let res = venue_c.cancel(id.clone()).await;
                                    CancelBatchResult::Single {
                                        id,
                                        started: retry_started,
                                        res,
                                    }
                                });
                            }
                        }
                    }
                }
                Err(e) => {
                    cancel_gate.record_cancel_failed("", now_ms());
                    eprintln!("polymarket-extension: cancel task join error: {e}");
                }
            }
        }

        #[allow(clippy::too_many_arguments)]
        async fn handle_place_join(
            host: &Arc<dyn MarketHost>,
            venue: &Arc<crate::venue::LiveVenue>,
            self_check_in_flight: &Arc<std::sync::atomic::AtomicBool>,
            cancel_gate: &mut CancelIsolationGate,
            recent_placements: &Arc<std::sync::Mutex<Vec<(String, i64)>>>,
            placements_in_flight: &Arc<std::sync::atomic::AtomicUsize>,
            in_flight_place_ids: &mut std::collections::HashMap<tokio::task::Id, String>,
            place_failures: &mut u32,
            rate_limit_streak: &mut u32,
            next_probe_ok_ms: &mut i64,
            rate_limit_until_ms: &mut i64,
            joined: Result<(tokio::task::Id, PlaceTaskOutcome), tokio::task::JoinError>,
        ) {
            placements_in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            match joined {
                Ok((
                    task_id,
                    PlaceTaskOutcome {
                        core_order_id,
                        token_id,
                        res,
                    },
                )) => {
                    in_flight_place_ids.remove(&task_id);
                    handle_place_outcome(
                        host,
                        venue,
                        self_check_in_flight,
                        cancel_gate,
                        recent_placements,
                        place_failures,
                        rate_limit_streak,
                        next_probe_ok_ms,
                        rate_limit_until_ms,
                        core_order_id,
                        token_id,
                        res,
                    )
                    .await;
                }
                Err(e) => {
                    let task_id = e.id();
                    eprintln!("polymarket-extension: place task join error: {e}");
                    if let Some(core_order_id) = in_flight_place_ids.remove(&task_id) {
                        host.on_place_timeout(&core_order_id).await;
                        host.report_error(CoreError::new(
                            CoreErrorCode::Timeout,
                            format!(
                                "place task panicked for order {core_order_id} — holding reservation until reconcile"
                            ),
                        ))
                        .await;
                    }
                }
            }
        }
    });

    Ok(Some(handle))
}

async fn sync_venue_balance(host: &Arc<dyn MarketHost>, venue: &Arc<crate::venue::LiveVenue>) {
    match venue.balance().await {
        Ok(free) => host.venue_free_balance("polymarket", free).await,
        Err(e) => host.report_error(e).await,
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_place_outcome(
    host: &Arc<dyn MarketHost>,
    venue: &Arc<crate::venue::LiveVenue>,
    self_check_in_flight: &Arc<std::sync::atomic::AtomicBool>,
    cancel_gate: &mut CancelIsolationGate,
    recent_placements: &Arc<std::sync::Mutex<Vec<(String, i64)>>>,
    place_failures: &mut u32,
    rate_limit_streak: &mut u32,
    next_probe_ok_ms: &mut i64,
    rate_limit_until_ms: &mut i64,
    core_order_id: String,
    token_id: String,
    res: blitzkrieg_bk_contract::CoreResult<crate::venue::VenuePlace>,
) {
    match res {
        Ok(p) => {
            *place_failures = 0;
            *rate_limit_streak = 0;
            cancel_gate.register_placed(&p.venue_order_id, &token_id);
            if let Ok(mut guard) = recent_placements.lock() {
                guard.push((p.venue_order_id.clone(), now_ms()));
            }
            host.on_order_accepted(&core_order_id, &p.venue_order_id)
                .await;
        }
        Err(e) if e.code == CoreErrorCode::Timeout => {
            *place_failures = place_failures.saturating_add(1);
            host.on_place_timeout(&core_order_id).await;
            host.report_error(e).await;
        }
        Err(e) if e.code == CoreErrorCode::RateLimited => {
            *rate_limit_streak = rate_limit_streak.saturating_add(1).min(5);
            let backoff_ms = (250i64 << (*rate_limit_streak - 1)).min(5_000);
            *rate_limit_until_ms = now_ms().saturating_add(backoff_ms);
            host.on_order_rejected(&core_order_id, Some(e.clone()))
                .await;
            host.report_error(e).await;
        }
        Err(e) => {
            let is_benign_book_reject = matches!(
                e.code,
                CoreErrorCode::WouldCross | CoreErrorCode::InsufficientFunds
            );
            if !is_benign_book_reject {
                *place_failures = place_failures.saturating_add(1);
            }
            host.on_order_rejected(&core_order_id, Some(e.clone()))
                .await;
            host.report_error(e).await;
            if !is_benign_book_reject
                && *place_failures >= 3
                && now_ms() >= *next_probe_ok_ms
                && !self_check_in_flight.swap(true, std::sync::atomic::Ordering::AcqRel)
            {
                *next_probe_ok_ms = now_ms() + PROBE_COOLDOWN_MS;
                let bg_venue = Arc::clone(venue);
                let bg_host = Arc::clone(host);
                let bg_flag = Arc::clone(self_check_in_flight);
                tokio::spawn(async move {
                    match bg_venue.self_check().await {
                        Ok(report) => bg_host.on_self_check("polymarket", report).await,
                        Err(e) => bg_host.report_error(e).await,
                    }
                    bg_flag.store(false, std::sync::atomic::Ordering::Release);
                });
            }
        }
    }
}

async fn dispatch_venue_event(
    host: &Arc<dyn MarketHost>,
    balance_sync_notify: &Arc<tokio::sync::Notify>,
    ev: VenueEvent,
) {
    match ev {
        VenueEvent::Fill(fill) => {
            host.on_fill(fill).await;
            // Coalesce balance sync onto a background task so rapid fills never
            // stall user-WS ingestion behind slow REST queries.
            balance_sync_notify.notify_one();
        }
        VenueEvent::OrderLive { venue_order_id } => host.on_order_live(&venue_order_id).await,
        VenueEvent::OrderCancelled { venue_order_id } => {
            host.on_order_cancelled(&venue_order_id).await
        }
        VenueEvent::ReconcileReport(msg) => {
            tracing::warn!(target: "polymarket", "{msg}");
        }
        VenueEvent::Fatal(msg) => {
            eprintln!("polymarket-extension: venue fatal: {msg}");
            host.report_error(CoreError::new(CoreErrorCode::VenueError, msg))
                .await;
        }
    }
}

async fn polymarket_reconcile_loop(
    host: Arc<dyn MarketHost>,
    venue: Arc<crate::venue::LiveVenue>,
    recent_placements: Arc<std::sync::Mutex<Vec<(String, i64)>>>,
    placements_in_flight: Arc<std::sync::atomic::AtomicUsize>,
    redeem_cfg: Result<RedeemConfig, RedemptionFailure>,
) {
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut since_reconcile = 0u32;
    let mut sweep_failures: u32 = 0;
    let mut redeems: tokio::task::JoinSet<String> = tokio::task::JoinSet::new();
    let mut in_flight_claim_ids: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let mut redeem_queue: std::collections::VecDeque<RedemptionRequest> =
        std::collections::VecDeque::new();
    let mut merge_queue: std::collections::VecDeque<blitzkrieg_bk_contract::MergeRequest> =
        std::collections::VecDeque::new();

    loop {
        tick.tick().await;

        let mut sync_balance_now = false;
        let queries = host.take_settlement_queries().await;
        if !queries.is_empty() {
            match venue.resolutions(queries).await {
                Ok(resolutions) => {
                    if !resolutions.is_empty() {
                        sync_balance_now = true;
                    }
                    for resolution in resolutions {
                        host.on_market_resolution(resolution).await;
                    }
                }
                Err(e) => eprintln!(
                    "polymarket-extension: settlement query failed: {e} (raw={:?})",
                    e.raw
                ),
            }
        }

        while let Some(done) = redeems.try_join_next() {
            if let Ok(finished_id) = done {
                in_flight_claim_ids.remove(&finished_id);
            }
            sync_balance_now = true;
        }

        if redeems.len() < REDEEM_MAX_IN_FLIGHT && redeem_queue.is_empty() {
            let due = host.take_pending_redemptions().await;
            for req in due {
                let key = format!("redeem:{}", req.id);
                if !in_flight_claim_ids.contains(&key)
                    && !redeem_queue.iter().any(|q| q.id == req.id)
                {
                    redeem_queue.push_back(req);
                }
            }
        }
        while redeems.len() < REDEEM_MAX_IN_FLIGHT {
            let Some(request) = redeem_queue.pop_front() else {
                break;
            };
            let key = format!("redeem:{}", request.id);
            in_flight_claim_ids.insert(key.clone());
            let host = Arc::clone(&host);
            let redeem_cfg = redeem_cfg.clone();
            redeems.spawn(async move {
                let outcome = match &redeem_cfg {
                    Ok(config) => redeem::redeem_claim(config, &request).await,
                    Err(failure) => RedeemOutcome::Failed {
                        message: failure.message.clone(),
                        manual: failure.manual,
                    },
                };
                let result = redeem::to_result(&request, outcome, now_ms());
                host.on_redemption_result(result).await;
                key
            });
        }

        if redeems.len() < REDEEM_MAX_IN_FLIGHT && merge_queue.is_empty() {
            let due = host.take_pending_merges().await;
            for req in due {
                let key = format!("merge:{}", req.id);
                if !in_flight_claim_ids.contains(&key)
                    && !merge_queue.iter().any(|q| q.id == req.id)
                {
                    merge_queue.push_back(req);
                }
            }
        }
        while redeems.len() < REDEEM_MAX_IN_FLIGHT {
            let Some(request) = merge_queue.pop_front() else {
                break;
            };
            let key = format!("merge:{}", request.id);
            in_flight_claim_ids.insert(key.clone());
            let host = Arc::clone(&host);
            let redeem_cfg = redeem_cfg.clone();
            redeems.spawn(async move {
                let result = match &redeem_cfg {
                    Ok(config) => match redeem::merge_pairs(config, &request).await {
                        Ok(receipt) => blitzkrieg_bk_contract::MergeResult::success(
                            &request,
                            &receipt.tx_hash,
                            receipt.block_number,
                            now_ms(),
                        ),
                        Err(failure) => blitzkrieg_bk_contract::MergeResult::failure(
                            &request,
                            &failure.message,
                            failure.manual,
                            now_ms(),
                        ),
                    },
                    Err(failure) => blitzkrieg_bk_contract::MergeResult::failure(
                        &request,
                        &failure.message,
                        failure.manual,
                        now_ms(),
                    ),
                };
                host.on_merge_result(result).await;
                key
            });
        }
        while let Some(done) = redeems.try_join_next() {
            if let Ok(finished_id) = done {
                in_flight_claim_ids.remove(&finished_id);
            }
            sync_balance_now = true;
        }

        if sync_balance_now {
            sync_venue_balance(&host, &venue).await;
        }

        since_reconcile += 1;
        if since_reconcile >= 10 {
            since_reconcile = 0;
            let (snap_res, bal_res) = tokio::join!(venue.snapshot(), venue.balance());
            match snap_res {
                Ok(snap) => {
                    let open_order_ids = snap.open_order_ids;
                    let trades = snap.trades;
                    let trades_degraded = snap.trades_degraded;
                    if !trades_degraded {
                        sweep_failures = 0;
                    }
                    let known: std::collections::HashSet<String> =
                        host.known_venue_order_ids().await.into_iter().collect();
                    let now = now_ms();
                    let grace_ms = host.orphan_grace_ms().max(15_000);
                    let in_flight =
                        placements_in_flight.load(std::sync::atomic::Ordering::SeqCst) > 0;
                    let orphans: Vec<String> = if in_flight {
                        Vec::new()
                    } else {
                        let mut guard = recent_placements
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.retain(|(_, at)| now - *at < grace_ms);
                        open_order_ids
                            .iter()
                            .filter(|id| {
                                !known.contains(*id) && !guard.iter().any(|(rid, _)| rid == *id)
                            })
                            .cloned()
                            .collect()
                    };
                    if orphans.len() >= 2 {
                        match venue.cancel_batch(orphans.clone()).await {
                            Ok(outcome) => {
                                for id in &outcome.canceled {
                                    eprintln!(
                                        "polymarket-extension: batch-cancelled orphan order {id}"
                                    );
                                    host.note_orphan_cancelled(id).await;
                                }
                                for (id, reason) in outcome.not_canceled {
                                    eprintln!(
                                        "polymarket-extension: periodic batch orphan cancel did not cancel {id} ({reason}), retrying single cancel"
                                    );
                                    match venue.cancel(id.clone()).await {
                                        Ok(()) => {
                                            eprintln!(
                                                "polymarket-extension: cancelled orphan order {id}"
                                            );
                                            host.note_orphan_cancelled(&id).await;
                                        }
                                        Err(e) => {
                                            eprintln!(
                                                "polymarket-extension: failed to cancel orphan {id}: {e}"
                                            );
                                            host.report_error(CoreError::new(
                                                CoreErrorCode::VenueError,
                                                format!("orphan cancel failed for {id}: {e}"),
                                            ))
                                            .await;
                                        }
                                    }
                                }
                            }
                            Err(batch_err) => {
                                eprintln!(
                                    "polymarket-extension: periodic batch orphan cancel failed ({batch_err}), falling back to per-order cancel"
                                );
                                for id in orphans {
                                    match venue.cancel(id.clone()).await {
                                        Ok(()) => {
                                            eprintln!(
                                                "polymarket-extension: cancelled orphan order {id}"
                                            );
                                            host.note_orphan_cancelled(&id).await;
                                        }
                                        Err(e) => {
                                            eprintln!(
                                                "polymarket-extension: failed to cancel orphan {id}: {e}"
                                            );
                                            host.report_error(CoreError::new(
                                                CoreErrorCode::VenueError,
                                                format!("orphan cancel failed for {id}: {e}"),
                                            ))
                                            .await;
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        for id in orphans {
                            match venue.cancel(id.clone()).await {
                                Ok(()) => {
                                    eprintln!("polymarket-extension: cancelled orphan order {id}");
                                    host.note_orphan_cancelled(&id).await;
                                }
                                Err(e) => {
                                    eprintln!(
                                        "polymarket-extension: failed to cancel orphan {id}: {e}"
                                    );
                                    host.report_error(CoreError::new(
                                        CoreErrorCode::VenueError,
                                        format!("orphan cancel failed for {id}: {e}"),
                                    ))
                                    .await;
                                }
                            }
                        }
                    }
                    host.on_reconcile(ReconcileSnapshot {
                        open_order_ids,
                        trades,
                        now_ms: now_ms(),
                        trades_degraded,
                    })
                    .await;
                }
                Err(e) => {
                    sweep_failures = sweep_failures.saturating_add(1);
                    eprintln!("polymarket-extension: sweep failed ({sweep_failures}): {e}");
                    if sweep_failures >= SWEEP_FAILURE_FREEZE {
                        host.on_reconcile_failed("polymarket", e.clone()).await;
                    } else {
                        host.report_error(e).await;
                    }
                }
            }
            match bal_res {
                Ok(free) => host.venue_free_balance("polymarket", free).await,
                Err(e) => host.report_error(e).await,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::REDEEM_MAX_IN_FLIGHT;

    #[test]
    fn onchain_redeem_and_merge_are_strictly_serialized_per_wallet() {
        assert_eq!(
            REDEEM_MAX_IN_FLIGHT, 1,
            "concurrent redeem/merge tasks would race EOA and Gnosis Safe nonces on Polygon"
        );
    }
}
