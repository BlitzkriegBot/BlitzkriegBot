//! Ghost detection (step 2 of `reconcile_scoped`).
//! Moved verbatim from `reconcile.rs` (pure code motion).
//!
//! Issue #55: ghost orders must NOT be closed through `ome.mark_terminal`
//! directly. The terminal transition is routed through `Core::cancel` for the
//! `Cancelled` path (its #7 terminal guard + reservation release + venue cancel
//! queue + emit) and, for the non-cancel terminal states (`Filled` /
//! `ForceClosed`), through `release_order_bookkeeping` + `mark_terminal` — the
//! same bookkeeping `Core::cancel` runs — so no reservation outlives its order
//! and an already-terminal order is never silently overwritten (#54's release
//! guard on `mark_terminal` applies here too).

use crate::model::*;
use crate::service::Core;
use rust_decimal::Decimal;

use super::types::{ReconcileAction, ReconcileReport, VenueSnapshot};

/// Orders we still consider live are snapshot first so the OME is not borrowed
/// while we mutate it.
pub(super) fn detect_ghosts(
    core: &mut Core,
    snap: &VenueSnapshot,
    skip: &std::collections::HashSet<OrderId>,
    trades_degraded: bool,
    report: &mut ReconcileReport,
) -> CoreResult<()> {
    if trades_degraded {
        tracing::warn!(
            "reconcile ghost sweep skipped: venue trade history degraded (5xx); keeping live orders intact until trades recover"
        );
        return Ok(());
    }
    let open: std::collections::HashSet<&str> =
        snap.open_order_ids.iter().map(String::as_str).collect();
    let candidates: Vec<(OrderId, Option<OrderId>)> = core
        .ome
        .live_orders()
        .into_iter()
        .map(|o| (o.order_id.clone(), o.venue_order_id.clone()))
        .collect();

    // Guard against degraded/truncated empty `/data/orders` snapshots.
    // `/data/trades` carries 24h history so `snap.trades` is normally non-empty
    // in production; check whether ANY of our currently live venue orders
    // traded in this snapshot instead of checking `snap.trades.is_empty()`.
    let live_venue_ids: std::collections::HashSet<&str> = candidates
        .iter()
        .filter(|(cid, _)| !skip.contains(cid))
        .filter_map(|(_, vid)| vid.as_deref())
        .collect();
    let live_venue_orders = live_venue_ids.len();
    let any_live_order_in_trades = snap
        .trades
        .iter()
        .any(|t| live_venue_ids.contains(t.venue_order_id.as_str()));
    let single_grace_ms = core.policies.reconcile.single_order_empty_open_grace_ms;
    let single_live_order_in_grace = single_grace_ms > 0
        && live_venue_orders == 1
        && candidates
            .iter()
            .filter(|(cid, vid)| !skip.contains(cid) && vid.is_some())
            .all(|(cid, _)| {
                core.ome.get(cid).is_some_and(|o| {
                    o.filled_size <= Decimal::ZERO
                        && snap.now_ms.saturating_sub(o.submitted_at_ms) < single_grace_ms
                })
            });
    if open.is_empty()
        && !any_live_order_in_trades
        && (live_venue_orders >= 2 || single_live_order_in_grace)
    {
        tracing::warn!(
            live_venue_orders,
            "reconcile ghost sweep skipped: venue returned empty open_order_ids with no matching live-order fills"
        );
        return Ok(());
    }

    for (core_id, venue_id) in candidates {
        if skip.contains(&core_id) {
            continue;
        }
        let Some(venue_id) = venue_id else {
            continue;
        };
        if open.contains(venue_id.as_str()) {
            continue;
        }
        let fresh_status = core
            .ome
            .get(&core_id)
            .map(|o| (o.status, o.filled_size, o.size));
        match fresh_status {
            Some((status, filled, size)) if status == OrderStatus::Filled || filled >= size => {
                if status != OrderStatus::Filled {
                    let order = core
                        .ome
                        .get(&core_id)
                        .cloned()
                        .expect("ghost order just observed live");
                    core.ensure_release_exact(&order)?;
                    let was_live = order.status.is_live();
                    core.ome.mark_terminal_with_evidence(
                        &core_id,
                        OrderStatus::Filled,
                        crate::model::TerminalEvidenceSource::VenueFill {
                            venue_order_id: venue_id.clone(),
                        },
                        snap.now_ms,
                    )?;
                    core.release_order_bookkeeping(&order, was_live, "reconcile")?;
                    core.clear_pending_escalation(&core_id);
                }
                report.actions.push(ReconcileAction::MarkedFilled {
                    core_order_id: core_id,
                });
            }
            Some((_, filled, _)) if filled > Decimal::ZERO => {
                let order = core
                    .ome
                    .get(&core_id)
                    .cloned()
                    .expect("ghost order just observed live");
                // Guard partially-filled live orders against transient REST
                // indexing lag with the same 10s grace window unless we
                // explicitly requested cancellation.
                let partial_grace_ms = core.policies.reconcile.partial_fill_ghost_grace_ms;
                if partial_grace_ms > 0
                    && !order.cancel_requested
                    && snap.now_ms.saturating_sub(order.submitted_at_ms) < partial_grace_ms
                {
                    continue;
                }
                if core.policies.reconcile.defensive_venue_cancel_on_ghost
                    && !order.cancel_requested
                {
                    let venue = core.execution_venue_of(order.account_id.as_str(), &order.token_id);
                    let _ = core.queue_venue_cancel(venue, venue_id.clone());
                }
                core.ensure_release_exact(&order)?;
                let was_live = order.status.is_live();
                core.ome.mark_terminal_with_evidence(
                    &core_id,
                    OrderStatus::Cancelled,
                    crate::model::TerminalEvidenceSource::VenueCancelAck {
                        venue_order_id: venue_id.clone(),
                    },
                    snap.now_ms,
                )?;
                core.release_order_bookkeeping(&order, was_live, "reconcile")?;
                core.clear_pending_escalation(&core_id);
                core.emit_order(&core_id);
                report.actions.push(ReconcileAction::MarkedCancelled {
                    core_order_id: core_id,
                });
            }
            _ => {
                let submitted_at_ms = core
                    .ome
                    .get(&core_id)
                    .map(|o| o.submitted_at_ms)
                    .unwrap_or(0);
                if snap.now_ms - submitted_at_ms < 10_000 {
                    continue;
                }
                let order = core
                    .ome
                    .get(&core_id)
                    .cloned()
                    .expect("ghost order just observed live");
                if core.policies.reconcile.defensive_venue_cancel_on_ghost
                    && !order.cancel_requested
                {
                    let venue = core.execution_venue_of(order.account_id.as_str(), &order.token_id);
                    let _ = core.queue_venue_cancel(venue, venue_id.clone());
                }
                core.ensure_release_exact(&order)?;
                let was_live = order.status.is_live();
                core.ome.mark_terminal_with_evidence(
                    &core_id,
                    OrderStatus::ForceClosed,
                    crate::model::TerminalEvidenceSource::ReconciledGhost,
                    snap.now_ms,
                )?;
                core.release_order_bookkeeping(&order, was_live, "reconcile")?;
                core.clear_pending_escalation(&core_id);
                report.suspect_ghost_ids.push(core_id.clone());
                report.actions.push(ReconcileAction::MarkedForceClosed {
                    core_order_id: core_id,
                });
            }
        }
    }

    Ok(())
}
