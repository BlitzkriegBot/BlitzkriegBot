//! Depth-aware progressive batched scale-in scheduler for large opening BUY
//! orders.
//!
//! Small orders stay 1 atomic order. Medium/Heavy/SuperHeavy orders (or orders
//! exceeding 35% of live actionable L2 ask depth) submit Batch 1 immediately
//! and queue remaining integer-share batches in `Core::pending_entry_batches`,
//! draining on virtual `now_ms` ticks (100% identical across Live, Dry, and
//! Backtest).
//!
//! Before releasing each follow-up batch, the scheduler re-checks:
//! 1. Round time remaining (`>= 25s`) and macro/per-asset/token Smart Routing v3;
//! 2. Account gate / kill state and no active exit on the same token;
//! 3. Price-runaway guard (`best_ask <= initial_price + 0.03`) and adverse-move
//!    guard (`best_bid >= initial_price - 0.04` and underlying spot has not
//!    flipped against our direction) — aborting remaining batches instead of
//!    chasing breakouts or averaging down into a reversal.

use super::Core;
use crate::exit_policy::{
    ENTRY_BATCH_INTERVAL_MS, ENTRY_BATCH_MAX_ADVERSE_USD, ENTRY_BATCH_MAX_CHASE_USD,
    ENTRY_BATCH_MIN_TIME_LEFT_SEC, plan_entry_batches, tiered_scale_exec_enabled,
};
use crate::model::{FillPolicy, OrderRequest, OrderStatus, Side};
use rust_decimal::Decimal;
use std::collections::VecDeque;

/// Maximum bounded queued follow-up entry batches across all accounts.
const MAX_PENDING_ENTRY_BATCHES: usize = 64;

/// Queued follow-up slice of a large opening BUY order.
#[derive(Debug, Clone)]
pub(crate) struct PendingEntryBatch {
    pub(crate) template: OrderRequest,
    pub(crate) remaining_batches: VecDeque<Decimal>,
    pub(crate) initial_price: Decimal,
    pub(crate) maker_timeout_ms: i64,
    pub(crate) started_at_ms: i64,
    pub(crate) next_release_ms: i64,
    pub(crate) next_batch_idx: usize,
    pub(crate) total_batches: usize,
    pub(crate) expires_at_ms: i64,
}

impl Core {
    /// Split a large opening BUY request into progressive integer-share batches
    /// when `BK_TIERED_SCALE_EXEC` is enabled. Mutates `req.size` to Batch 1
    /// and returns `Some(PendingEntryBatch)` to enqueue after Batch 1 succeeds.
    pub(crate) fn plan_and_slice_entry_request(
        &self,
        req: &mut OrderRequest,
        maker_timeout_ms: i64,
        time_left_sec: i64,
        now_ms: i64,
    ) -> Option<PendingEntryBatch> {
        if !tiered_scale_exec_enabled()
            || req.side != Side::Buy
            || crate::risk::is_close_intent(&req.internal_key)
            || crate::position::is_hedge_strategy(&req.strategy)
            || req.strategy.starts_with("pair_")
            || req.strategy == "cross_venue_arb"
            || self
                .engine
                .as_ref()
                .is_some_and(|e| e.strategy_atomic_batch(&req.strategy))
        {
            return None;
        }
        let account_equity = self.account_total_equity(&req.account_id);
        let min_shares = self
            .config
            .account_min_shares
            .get(req.account_id.as_str())
            .copied()
            .unwrap_or(self.config.min_shares)
            .max(Decimal::ONE);
        let ask_depth_shares = self.books.get(&req.token_id).map(|book| {
            let cap_px = (req.price + Decimal::new(1, 2)).min(Decimal::new(99, 2));
            book.asks
                .iter()
                .filter(|(p, s)| *p <= cap_px && *s > Decimal::ZERO)
                .take(3)
                .map(|(_, s)| *s)
                .sum::<Decimal>()
        });
        let batches = plan_entry_batches(
            req.size,
            req.price,
            account_equity,
            ask_depth_shares.filter(|d| *d > Decimal::ZERO),
            min_shares,
        );
        if batches.len() <= 1 {
            return None;
        }
        let total_batches = batches.len();
        let mut iter = batches.into_iter();
        let first_size = iter.next()?;
        let remaining: VecDeque<Decimal> = iter.collect();
        if remaining.is_empty() {
            return None;
        }
        let expires_at_ms = if time_left_sec > 0 {
            now_ms.saturating_add(time_left_sec.saturating_mul(1_000))
        } else {
            0
        };
        let template = req.clone();
        req.size = first_size;
        tracing::info!(
            target: "strategy",
            strategy = %template.strategy,
            asset = %template.asset,
            token = %template.token_id,
            batch1_shares = %first_size,
            total_shares = %template.size,
            total_batches,
            ask_depth = ?ask_depth_shares,
            "batched scale-in entry planned: submitting batch 1/{total_batches}"
        );
        Some(PendingEntryBatch {
            template,
            remaining_batches: remaining,
            initial_price: req.price,
            maker_timeout_ms,
            started_at_ms: now_ms,
            next_release_ms: now_ms.saturating_add(ENTRY_BATCH_INTERVAL_MS),
            next_batch_idx: 2,
            total_batches,
            expires_at_ms,
        })
    }

    /// Enqueue a pending follow-up entry batch plan (bounded queue).
    pub(crate) fn enqueue_pending_entry_batch(&mut self, batch: PendingEntryBatch) {
        if self.pending_entry_batches.len() >= MAX_PENDING_ENTRY_BATCHES {
            self.pending_entry_batches.pop_front();
        }
        self.pending_entry_batches.push_back(batch);
    }

    /// Cancel all queued follow-up entry batches for a specific token (e.g.
    /// when a protective exit, thesis-death, or cancel fires on that token).
    pub(crate) fn abort_pending_entry_batches_for_token(&mut self, token_id: &str) {
        self.pending_entry_batches
            .retain(|b| b.template.token_id != token_id);
    }

    /// Clear all queued follow-up entry batches (e.g. Panic/Unsure halt or kill).
    pub(crate) fn clear_pending_entry_batches(&mut self) {
        self.pending_entry_batches.clear();
    }

    /// Drain due progressive entry batches on `Core::tick(now_ms)`.
    /// Re-verifies risk, Smart Routing v3, live book slippage, and spot
    /// alignment before releasing each follow-up slice.
    pub(crate) fn drain_pending_entry_batches(&mut self, now_ms: i64) {
        if self.pending_entry_batches.is_empty() {
            return;
        }
        if self.is_killed()
            || matches!(
                self.spot_panic_guard.level(),
                crate::spot_panic::SpotPanicLevel::Panic
                    | crate::spot_panic::SpotPanicLevel::Unsure
            )
        {
            self.pending_entry_batches.clear();
            return;
        }

        let mut kept = VecDeque::with_capacity(self.pending_entry_batches.len());
        while let Some(mut plan) = self.pending_entry_batches.pop_front() {
            if plan.remaining_batches.is_empty() {
                continue;
            }
            if plan.next_release_ms > now_ms {
                kept.push_back(plan);
                continue;
            }
            if let Some(reason) = self.pending_batch_abort_reason(&plan, now_ms) {
                tracing::info!(
                    target: "strategy",
                    strategy = %plan.template.strategy,
                    asset = %plan.template.asset,
                    token = %plan.template.token_id,
                    batch_idx = plan.next_batch_idx,
                    total_batches = plan.total_batches,
                    reason,
                    "batched scale-in aborted remaining slices"
                );
                continue;
            }
            // Wait for any in-flight prior BUY batch on this token to settle
            // before posting the next slice (prevents overlapping resting orders).
            let has_live_buy = self
                .ome
                .live_for(&plan.template.token_id, Side::Buy)
                .into_iter()
                .any(|o| o.status.is_live() && o.account_id == plan.template.account_id);
            if has_live_buy {
                plan.next_release_ms = now_ms.saturating_add(ENTRY_BATCH_INTERVAL_MS);
                kept.push_back(plan);
                continue;
            }
            // Require confirmed filled exposure from the prior batch before
            // scaling in further (if Batch 1 was rejected/cancelled with 0 fill,
            // abort remaining slices cleanly).
            let has_open_pos = self.positions.open_positions().iter().any(|p| {
                p.account_id == plan.template.account_id
                    && p.token_id == plan.template.token_id
                    && p.shares > Decimal::ZERO
            });
            if !has_open_pos {
                tracing::info!(
                    target: "strategy",
                    strategy = %plan.template.strategy,
                    asset = %plan.template.asset,
                    token = %plan.template.token_id,
                    batch_idx = plan.next_batch_idx,
                    "batched scale-in aborted: prior batch did not establish open position"
                );
                continue;
            }

            let Some(next_size) = plan.remaining_batches.pop_front() else {
                continue;
            };
            let mut batch_req = plan.template.clone();
            batch_req.size = next_size;
            batch_req.internal_key =
                format!("{}:b{}", plan.template.internal_key, plan.next_batch_idx);
            // Refresh batch limit price conservatively against current book
            // without exceeding `initial_price + ENTRY_BATCH_MAX_CHASE_USD`.
            if let Some(book) = self.books.get(&batch_req.token_id) {
                if batch_req.mode == FillPolicy::Taker {
                    if let Some(best_ask) = book.best_ask()
                        && best_ask > Decimal::ZERO
                    {
                        let max_px = (plan.initial_price + ENTRY_BATCH_MAX_CHASE_USD)
                            .min(Decimal::new(99, 2));
                        batch_req.price = best_ask.min(max_px);
                    }
                } else if let (Some(bb), Some(ba)) = (book.best_bid(), book.best_ask())
                    && bb > Decimal::ZERO
                    && ba > bb
                {
                    let passive = (bb + Decimal::new(1, 2))
                        .min(ba - Decimal::new(1, 2))
                        .max(bb);
                    let max_px = (plan.initial_price + Decimal::new(1, 2)).min(Decimal::new(99, 2));
                    batch_req.price = passive.min(max_px);
                }
            }

            // Follow-up slices of an already-admitted position use `entry_gates = false`
            // (matching `place_escalated`) so `can_open` ("Already in asset") and
            // `same_dir_cap` do not reject Batch 2..N of the same entry, while
            // Stage 1/2 risk, equity, systemic limits, integer-share alignment,
            // expiry, close-only, and share-amplification guards all stay enforced.
            match self.place_inner(batch_req, plan.maker_timeout_ms, now_ms, false) {
                Ok(outcome) => {
                    tracing::info!(
                        target: "strategy",
                        strategy = %plan.template.strategy,
                        asset = %plan.template.asset,
                        token = %plan.template.token_id,
                        batch_idx = plan.next_batch_idx,
                        total_batches = plan.total_batches,
                        shares = %next_size,
                        order_id = %outcome.order_id,
                        status = ?outcome.status,
                        "batched scale-in slice submitted"
                    );
                    if outcome.status != OrderStatus::Rejected
                        && outcome.rejection.is_none()
                        && !plan.remaining_batches.is_empty()
                    {
                        plan.next_batch_idx += 1;
                        plan.next_release_ms = now_ms.saturating_add(ENTRY_BATCH_INTERVAL_MS);
                        kept.push_back(plan);
                    }
                }
                Err(err) => {
                    tracing::info!(
                        target: "strategy",
                        strategy = %plan.template.strategy,
                        asset = %plan.template.asset,
                        batch_idx = plan.next_batch_idx,
                        reason = %err.message,
                        "batched scale-in slice refused; aborting remaining slices"
                    );
                }
            }
        }
        self.pending_entry_batches = kept;
    }

    fn pending_batch_abort_reason(
        &self,
        plan: &PendingEntryBatch,
        now_ms: i64,
    ) -> Option<&'static str> {
        let req = &plan.template;
        if plan.expires_at_ms > 0 {
            let tl_sec = (plan.expires_at_ms - now_ms) / 1_000;
            if tl_sec < ENTRY_BATCH_MIN_TIME_LEFT_SEC {
                return Some("near_expiry");
            }
        }
        if self.account_gate_permits(req, now_ms).is_err() {
            return Some("account_gate_blocked");
        }
        let acct_breaker = crate::risk::limits::account_breaker_key(req.account_id.as_str());
        if self.breaker.is_halted(&req.strategy, now_ms)
            || self.breaker.is_halted(&acct_breaker, now_ms)
        {
            return Some("breaker_halted");
        }
        // Abort if an exit SELL is already working or filled on this token.
        let has_live_sell = self
            .ome
            .live_for(&req.token_id, Side::Sell)
            .into_iter()
            .any(|o| o.status.is_live() && o.account_id == req.account_id);
        if has_live_sell {
            return Some("exit_active");
        }
        let recently_closed = self
            .positions
            .closed_positions()
            .iter()
            .rev()
            .take(16)
            .any(|c| {
                c.account_id == req.account_id
                    && c.token_id == req.token_id
                    && c.exited_at_ms >= plan.started_at_ms
            });
        if recently_closed {
            return Some("position_already_exited");
        }
        // Re-verify Smart Routing v3 3-layer eligibility.
        if self.spot_panic_guard.auto_route_enabled() {
            let macro_level = self.spot_panic_guard.level();
            let (spot_regime, vol_tier) = self.spot_panic_guard.asset_regime(&req.asset);
            let tok_regime = self
                .token_regimes
                .get(&req.token_id)
                .map(|(_, r)| r.state());
            if crate::spot_panic::evaluate_v3_route_admission(
                &req.strategy,
                &req.asset,
                macro_level,
                spot_regime,
                vol_tier,
                tok_regime,
            )
            .is_err()
            {
                return Some("smart_route_v3_changed");
            }
        }
        // Re-verify live orderbook: no toxic ask surge, no price runaway, and no adverse collapse.
        let Some(book) = self.books.get(&req.token_id) else {
            return Some("book_missing");
        };
        if book
            .ask_surge_ratio()
            .is_some_and(|r| r >= Decimal::from(10))
        {
            return Some("toxic_ask_surge");
        }
        if let Some(best_ask) = book.best_ask()
            && best_ask > plan.initial_price + ENTRY_BATCH_MAX_CHASE_USD
        {
            return Some("price_ran_away");
        }
        if let Some(best_bid) = book.best_bid()
            && best_bid > Decimal::ZERO
            && best_bid < plan.initial_price - ENTRY_BATCH_MAX_ADVERSE_USD
        {
            return Some("adverse_bid_drop");
        }
        // Abort if underlying CEX spot reversed against our open direction.
        let dir = crate::service::parse_direction(&req.direction);
        if self
            .engine
            .as_ref()
            .and_then(|e| e.spot_moved_against(&req.asset, dir, now_ms))
            == Some(true)
        {
            return Some("spot_flipped_against");
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::default_account_id;
    use crate::service::CoreConfig;
    use rust_decimal_macros::dec;

    fn test_core_with_book(
        token: &str,
        bid: Decimal,
        ask: Decimal,
        depth: Decimal,
        ts: i64,
    ) -> Core {
        let mut cfg = CoreConfig {
            dry_seed_balance: dec!(1000),
            min_shares: dec!(5),
            ..CoreConfig::default()
        };
        cfg.risk.max_order_notional = dec!(300);
        cfg.risk.max_order_notional_pct = dec!(35);
        cfg.positions.max_same_direction_per_round = 1;
        let mut core = Core::new(cfg);
        core.book_snapshot(token, vec![(bid, depth)], vec![(ask, depth)], ts);
        core
    }

    #[test]
    fn heavy_entry_batches_merge_cleanly_into_single_position_and_abort_on_adverse_drop() {
        let ts0 = 1_700_000_000_000i64;
        let tok = "tok-btc-up-batch";
        let mut core = test_core_with_book(tok, dec!(0.79), dec!(0.80), dec!(500), ts0);

        let mut req = OrderRequest {
            token_id: tok.into(),
            condition_id: "cond-btc-batch".into(),
            side: Side::Buy,
            mode: FillPolicy::Taker,
            price: dec!(0.80),
            size: dec!(120), // $96 = Heavy (9.6% equity) -> 3 integer batches
            internal_key: "strat:btc:5700200:up".into(),
            strategy: "btc_vol_breakout_5m_taker".into(),
            asset: "BTC".into(),
            direction: "up".into(),
            round_slot: 5_700_200,
            account_id: default_account_id(),
        };

        let pending = core
            .plan_and_slice_entry_request(&mut req, 0, 120, ts0)
            .expect("Heavy $96 order must plan multi-batch scale-in");
        assert_eq!(pending.total_batches, 3);
        let batch1_sz = req.size;
        let batch2_sz = pending.remaining_batches[0];
        let batch3_sz = pending.remaining_batches[1];
        assert_eq!(batch1_sz + batch2_sz + batch3_sz, dec!(120));

        // Submit Batch 1 -> fills and opens 1 position.
        let (_, st1) = core.place(req, 0, ts0).expect("batch 1 must succeed");
        assert_eq!(st1, OrderStatus::Filled);
        core.enqueue_pending_entry_batch(pending);
        assert_eq!(core.positions.open_positions().len(), 1);
        assert_eq!(core.positions.open_positions()[0].shares, batch1_sz);

        // Drain Batch 2 after ENTRY_BATCH_INTERVAL_MS -> must NOT be blocked by
        // "Already in BTC" or same_dir_cap=1, and must merge into the SAME position!
        let ts1 = ts0 + ENTRY_BATCH_INTERVAL_MS;
        core.drain_pending_entry_batches(ts1);
        assert_eq!(core.positions.open_positions().len(), 1);
        assert_eq!(
            core.positions.open_positions()[0].shares,
            batch1_sz + batch2_sz
        );
        assert_eq!(core.pending_entry_batches.len(), 1);

        // Now book drops adversely (> 4c below initial 0.80 -> bid 0.74) before Batch 3:
        // Batch 3 must auto-abort cleanly instead of averaging down into a reversal!
        let ts2 = ts1 + ENTRY_BATCH_INTERVAL_MS;
        core.book_snapshot(
            tok,
            vec![(dec!(0.74), dec!(500))],
            vec![(dec!(0.75), dec!(500))],
            ts2,
        );
        core.drain_pending_entry_batches(ts2);
        assert!(
            core.pending_entry_batches.is_empty(),
            "adverse bid drop must abort remaining batch 3"
        );
        assert_eq!(
            core.positions.open_positions()[0].shares,
            batch1_sz + batch2_sz,
            "aborted batch 3 must not add shares"
        );
    }
}
