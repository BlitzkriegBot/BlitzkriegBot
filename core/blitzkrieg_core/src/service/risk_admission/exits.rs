use super::exit_jobs::ExitJob;
use super::*;

/// The limit a strategy-signal SELL may be priced from: the book's best bid,
/// and only while that book is still inside the exit path's pricing window.
///
/// A mid, a remembered mark, and a dark bid side are not buyers. The old
/// strategy-exit path priced off `current_price`, which falls through to the
/// mid (and then to the last mark) whenever the bid is missing — the same
/// phantom the F6 ladder already refuses. Callers treat `None` as "do not
/// place". An unstamped book (`received_ms <= 0`) has no age to judge and
/// counts as fresh, matching [`crate::exit_policy::book_is_fresh`].
pub(crate) fn strategy_signal_sell_bid(
    book: Option<&Book>,
    now_ms: i64,
    max_book_age_sec: i64,
) -> Option<Decimal> {
    let book = book?;
    if book.received_ms > 0 {
        let age = now_ms.saturating_sub(book.received_ms);
        if age > max_book_age_sec.saturating_mul(1_000) {
            return None;
        }
    }
    book.best_bid().filter(|b| *b > Decimal::ZERO)
}

/// #935 fix 1: map a strategy's own exit tag onto the ledger's `ExitReason`.
///
/// The strategy-signal channel used to stamp EVERY close
/// `ExitReason::StrategySignal` while the strategy's tag survived only inside
/// the order's internal key — a take-profit close and a panic close were
/// indistinguishable everywhere the ledger is read. Real tags from the shipped
/// emitters map to the variant they name; an unknown tag keeps the historic
/// blanket stamp (open emission, no invented categories).
pub(crate) fn exit_reason_from_strategy_tag(reason: &str) -> ExitReason {
    match reason {
        "take_profit" | "take_profit_price" => ExitReason::TakeProfit,
        "trailing_stop" => ExitReason::TrailingStop,
        "time_exit" => ExitReason::TimeExit,
        // #1075: `stop_loss` (a real stop fill) and
        // `stop_blocked_no_liquidity` (a stop the kernel could not place for
        // lack of a fresh bid) are separate ledger variants — both are
        // protective-stop events, but only the former is a fill. They must NOT
        // be collapsed into one `StopLoss`, or the audit trail cannot tell
        // "stop breached" from "stop could not be executed".
        "stop_loss" => ExitReason::StopLoss,
        "stop_blocked_no_liquidity" => ExitReason::StopBlockedNoLiquidity,
        // #961: the Lua runtime emits this tag ONLY for a forced thesis-death
        // close (the strategy's own exits table cannot mint it — the runtime
        // injects the row itself when the declared death predicate fires), so
        // the ledger label is as authoritative as `settlement`.
        "thesis_death_exit" => ExitReason::ThesisDeathExit,
        _ => ExitReason::StrategySignal,
    }
}

/// #935 fix 2's reason half: only the PROFIT side of the exit table may take
/// the maker-first advisory. A tag mapped to a stop-ish variant is ignored by
/// design — #915's counterfactual showed a resting stop does not protect a
/// crashing leg (0/2 fills), so "use_maker" on the protective side stays dead
/// even if a strategy declares it.
pub(crate) fn reason_is_profit_side(reason: ExitReason) -> bool {
    matches!(reason, ExitReason::TakeProfit | ExitReason::TrailingStop)
}

/// #939: the position's holders' PnL mark, in the kernel's own exit-discipline
/// unit (the same `((price − entry)/entry)*100` shape `exit_policy::pnl_pct`
/// judges every rule on).
///
/// The mark is the position's latest OBSERVED price (best bid when a book
/// lives, else the remembered observation). Entry price <= 0 keeps the mark at
/// zero (a degenerate open can never be held "underwater" by arithmetic).
///
/// Issue #176: an UNOBSERVED position has no mark, and reports `0` — the same
/// value the pre-existing `entry_price <= 0` guard produces. It must not read
/// as "exactly at entry" (that was the defect), but this value only feeds the
/// maker-first advisory gate (`pnl >= 0`), where an unknown mark errs toward
/// the taker sweep — the conservative side.
pub(crate) fn position_pnl_pct(pos: &crate::position::OpenPosition) -> Decimal {
    crate::exit_policy::pnl_pct(pos.mark_or_zero(), pos.entry_price)
}

impl Core {
    /// Withdraw an order (#184 rewrite of the #1291 shape).
    ///
    /// 「入队 ≠ 已撤」. What this does depends on what evidence the order can
    /// actually produce:
    ///
    ///  - **Dry / ReadOnly** — no venue exists, so the simulated cancel IS the
    ///    terminal fact. Stamp `Cancelled` with `SimulatedCancel`, then release
    ///    bookkeeping. Nothing is claimed about a venue (R7.1 L2).
    ///  - **Live, venue acknowledged the place** — queue the real venue cancel
    ///    and mark `cancel_requested`, but keep the order LIVE and keep the
    ///    reservation. The venue can still fill it while the DELETE is in
    ///    flight; releasing now is exactly the 250 ms over-exposure the audit
    ///    measured. [`Self::confirm_venue_cancel`] releases when the venue
    ///    answers, and `reconcile_for_venue` is the backstop if that answer is
    ///    dropped.
    ///  - **Live, venue never acknowledged the place** — there is no venue id
    ///    to cancel and a POST timeout proves nothing about the venue's book
    ///    (#462). The order enters `Probing`: it stays live, keeps its money,
    ///    and `note_probe_attempt` records every probe the transport answers.
    ///    A bounded number of `Unknown` probes later the sweep reports the
    ///    order as unverifiable instead of inventing a cancellation.
    ///
    /// Queue backpressure aborts BEFORE any local change (issue #8 / #18): an
    /// order never becomes locally withdrawn while its venue copy rests with no
    /// cancel in flight.
    pub fn cancel(&mut self, id: &str, now_ms: i64) -> CoreResult<()> {
        let order = self
            .ome
            .get(id)
            .cloned()
            .ok_or_else(|| CoreError::new(CoreErrorCode::UnknownOrder, id))?;
        if order.status.is_terminal() {
            // #7: 终态不可被撤单覆写。单已成交/拒绝/失败/强平，迟到的撤单
            // 回执 (venue `on_order_cancelled` → `cancel`) 不应把诚实的终态
            // 改回 `Cancelled`。幂等地忽略，状态机单向。
            return Ok(());
        }
        let was_live = order.status.is_live();
        // Issue #8 / #18: hand the venue cancel to the bridge BEFORE any local
        // terminal transition. If the queue is at cap the cancel cannot be
        // enqueued (backpressure) — abort here so the order is never marked
        // `Cancelled` locally while it still rests on the venue (a ghost order
        // with no cancel in flight). This runs in EVERY mode: an order that
        // carries a venue id has a venue-side copy by definition, and a dry
        // order never has one.
        if let Some(vid) = order.venue_order_id.as_ref() {
            let venue = self.execution_venue_of(order.account_id.as_str(), &order.token_id);
            self.queue_venue_cancel(venue, vid.to_string())?;
        }
        if self.config.mode.settles_locally() {
            // No venue decides this order: the simulated cancel IS the fact.
            self.ome.mark_terminal_with_evidence(
                id,
                OrderStatus::Cancelled,
                crate::model::TerminalEvidenceSource::SimulatedCancel,
                now_ms,
            )?;
            self.release_order_bookkeeping(&order, was_live, "cancel")?;
            self.emit_order(id);
            return Ok(());
        }
        match order.venue_order_id.as_ref() {
            Some(_) => {
                // The venue holds this order and the DELETE is queued. Mark the
                // withdrawal in flight WITHOUT terminalising: a fill can still
                // land while the cancel travels, and the reservation must
                // outlive that window.
                self.ome.mark_cancel_requested(id, now_ms)?;
                self.emit_order(id);
                Ok(())
            }
            None => {
                // The venue never acknowledged this order (or we never got the
                // ack). Nothing to cancel by id, and "no ack" is not "no order":
                // enter Probing and let the venue answer.
                self.ome.mark_place_uncertain(id, now_ms)?;
                self.ome.mark_cancel_requested(id, now_ms)?;
                self.emit_order(id);
                self.emit(Event::RiskAlert {
                    code: blitzkrieg_market_api::CoreErrorCode::Timeout,
                    message: format!(
                        "cancel for {id}: the venue never acknowledged this place — \
                         probing instead of assuming it is gone; reservation kept"
                    ),
                });
                Ok(())
            }
        }
    }

    /// #184: the venue acknowledged a cancel. This is the ONLY moment a live
    /// withdrawal may release money, because only now is the order provably
    /// off the venue's book.
    ///
    /// Idempotent: a confirm for an already-terminal order whose reservation is
    /// gone is a no-op; a confirm for an order that reached an HONEST terminal
    /// status first (Filled, most importantly) is refused — the fill is the
    /// truth and the late confirm must not rewrite it (#7).
    pub fn confirm_venue_cancel(
        &mut self,
        id: &str,
        venue_order_id: &str,
        now_ms: i64,
    ) -> CoreResult<()> {
        let order = self
            .ome
            .get(id)
            .cloned()
            .ok_or_else(|| CoreError::new(CoreErrorCode::UnknownOrder, id))?;
        if order.status.is_terminal() {
            self.pending_escalations.remove(id);
            // A fill or a kernel close already ended this order. Never rewrite.
            tracing::warn!(
                order = %id,
                venue_order_id = %venue_order_id,
                status = ?order.status,
                "venue cancel confirm for an order that already ended — status kept, nothing released again"
            );
            return Ok(());
        }
        let was_live = order.status.is_live();
        self.ome.mark_terminal_with_evidence(
            id,
            OrderStatus::Cancelled,
            crate::model::TerminalEvidenceSource::VenueCancelAck {
                venue_order_id: venue_order_id.to_string(),
            },
            now_ms,
        )?;
        // The durable evidence is written; only now may the money move.
        self.release_order_bookkeeping(&order, was_live, "venue cancel confirm")?;
        self.emit_order(id);
        // Now that the venue confirmed the maker is off the book, dispatch any
        // deferred taker escalation for the final unfilled remainder.
        if let Some(mut req) = self.pending_escalations.remove(id) {
            let fresh = self.ome.remaining(id);
            if fresh > Decimal::ZERO {
                req.size = fresh;
                if let Err(e) = self.place_escalated(req, now_ms) {
                    tracing::warn!(
                        order = %id,
                        error = %e,
                        "deferred escalated leg refused after venue cancel ack"
                    );
                }
            }
        }
        Ok(())
    }

    /// 撤销目标账户的全部 live 挂单（防幽灵单），不强平仓位。
    /// 任一撤单失败即中止并返回错误；调用方决定如何处理。
    /// 返回被撤单的笔数。
    pub(crate) fn cancel_all_live_orders_for_account(
        &mut self,
        account_id: &str,
        now_ms: i64,
    ) -> CoreResult<usize> {
        use blitzkrieg_market_api::AccountId;
        let acct = AccountId::from(account_id);
        let order_ids: Vec<String> = self
            .ome
            .live_orders()
            .iter()
            .filter(|o| o.account_id == acct && o.status.is_live())
            .map(|o| o.order_id.clone())
            .collect();
        let mut n = 0usize;
        for id in &order_ids {
            self.cancel(id, now_ms)?;
            n += 1;
        }
        Ok(n)
    }

    /// #184 pre-flight: prove the release is going to be EXACT before any
    /// terminal fact is written.
    ///
    /// A terminal transition has two writes — the status+evidence row, then
    /// the money. If the money half turns out to be impossible, aborting at
    /// that point leaves a terminal order with its reservation still held (a
    /// stray hold `run_accounting_audit` halts entries on). The only way to
    /// keep the pair atomic from the book's point of view is to refuse BEFORE
    /// the row is written, which is what this peek buys. `Ok(())` when the
    /// order holds nothing (never reserved — the #55 fixture shape) or holds
    /// exactly its outstanding commitment.
    pub(crate) fn ensure_release_exact(
        &self,
        order: &crate::model::TrackedOrder,
    ) -> CoreResult<()> {
        if order.side != Side::Buy {
            return Ok(());
        }
        let remaining = (order.size - order.filled_size).max(Decimal::ZERO);
        let expected = order.price.checked_mul(remaining).ok_or_else(|| {
            CoreError::new(
                CoreErrorCode::InvalidParams,
                format!(
                    "order {} reservation notional overflow (price {} x remaining {})",
                    order.order_id, order.price, remaining
                ),
            )
        })?;
        let Ok(l) = self.accounts.ledger_of(&order.account_id) else {
            // No book for this account: the order never entered the money
            // system, so there is nothing to release and nothing to validate.
            return Ok(());
        };
        let held = l.held(&order.order_id);
        if held != Decimal::ZERO && held != expected {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!(
                    "order {} release mismatch: ledger holds {held}, outstanding commitment {expected}",
                    order.order_id
                ),
            ));
        }
        Ok(())
    }

    /// Release every bookkeeping hold an order took when it was placed.
    ///
    /// The terminal transition has TWO callers — an explicit [`Self::cancel`]
    /// and the reconcile sweep's `Cancelled`/`ForceClosed` repair (#776) — and
    /// they must run the SAME bookkeeping: a reservation released on one path
    /// but not the other outlives its order, and `run_accounting_audit` flags
    /// the stray hold, halts new entries and never lets go. Keeping one
    /// implementation here is the whole point of the extraction.
    ///
    /// Correctness: the notional released from the ledger must equal the
    /// order's own outstanding commitment (`price * remaining`) — never more
    /// (cash would be created out of thin air) and never less (a stray hold
    /// the audit would flag and halt entries on). A mismatch returns `Err`
    /// and aborts the terminal transition.
    ///
    /// Returns the cash notional released from the ledger.
    ///
    /// `was_live` is the same guard the cancel path spelled inline: only an
    /// order that actually rested may lift the token's repeat suppression (the
    /// hold-to-settlement gap-fill gate) or dirty the replay schedule. Every
    /// release below is itself idempotent (a keyed remove / a `dead` flag set),
    /// so a second sweep over an already-terminal order is a no-op.
    pub(crate) fn release_order_bookkeeping(
        &mut self,
        order: &crate::model::TrackedOrder,
        was_live: bool,
        why: &str,
    ) -> CoreResult<Decimal> {
        self.ensure_release_exact(order)?;
        let mut released = Decimal::ZERO;
        if order.side == Side::Buy {
            // E28: the reservation is released in the ORDER'S OWN book — a
            // terminal transition must never refund another account's cash.
            let remaining = (order.size - order.filled_size).max(Decimal::ZERO);
            let expected = order.price.checked_mul(remaining).ok_or_else(|| {
                CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!(
                        "order {} reservation notional overflow (price {} x remaining {})",
                        order.order_id, order.price, remaining
                    ),
                )
            })?;
            if let Ok(l) = self.accounts.get_mut(&order.account_id) {
                released = l.release(&order.order_id);
                // Nothing was ever reserved for this order (a ghost cleaned up
                // before any money write — issue #55's fixture) or an earlier
                // transition already released it idempotently: no cash moved,
                // nothing to validate. Whenever money DID move it must match
                // the order's own outstanding commitment exactly — never more
                // (cash creation) or less (a stray hold the audit halts on) —
                // otherwise the terminal transition aborts.
                if released != Decimal::ZERO && released != expected {
                    return Err(CoreError::new(
                        CoreErrorCode::InvalidParams,
                        format!(
                            "order {} release mismatch: ledger released {released}, outstanding commitment {expected}",
                            order.order_id
                        ),
                    ));
                }
            }
            // No ledger book for this account: the order never entered the
            // money system, so nothing was ever reserved — nothing to release
            // and nothing to validate (a ghost cleaned up before any money
            // write, e.g. issue #55's fixture). A genuine drift — a
            // reservation taken and then drained while the order still
            // commits — keeps its book and is caught by `released !=
            // expected` above.
            // E-VA: the same precision for the strategy's VIRTUAL pot — the
            // order's whole remaining hold leaves the book.
            self.virtual_release_order(order);
        }
        // RFC 568 阶段一：死亡事实（撤单/对账终态）喂配对簿。
        self.pair_on_order_event(&order.internal_key, Decimal::ZERO, true);
        if was_live {
            // The token's repeat-suppression ends with the order: a terminal
            // entry leaves no resting order behind, so a later cycle may
            // re-attempt (the strategy's own latch still bounds it to one
            // attempt per book). Only hold-to-settlement strategies release
            // through this gate — see `release_pending_token_for_strategy`.
            if let Some(engine) = self.engine.as_mut() {
                engine.release_pending_token_for_strategy(
                    order.account_id.as_str(),
                    &order.strategy,
                    &order.token_id,
                );
            }
            // Replay fast path: a live order just left the book — the
            // escalation sweep and the audit input changed.
            if self.replay_sched() {
                self.fast_path.fast_orders_dirty = true;
            }
        }
        tracing::debug!(
            order = order.order_id.as_str(),
            why,
            released = %released,
            "terminal order bookkeeping released"
        );
        Ok(released)
    }

    /// Enqueue one venue cancel (deduped by id, bounded so a pathological loop
    /// cannot grow it without bound). The live bridge drains it every tick.
    /// `venue` labels the entry for the per-venue executor drain (`""` =
    /// untagged — routes to the active plugin's drain, the single-plugin
    /// behaviour).
    ///
    /// Issue #8 / #18: when the queue is at cap the cancel is NOT silently dropped.
    /// This returns `Err` (backpressure) instead, so the caller knows the venue
    /// cancel was not enqueued and must not treat the order as locally
    /// cancelled. A cancelled-but-never-sent order is a ghost order nobody can
    /// find (#1291). A failure here is also the retry boundary: the extension
    /// re-queues a failed venue cancel via [`MarketHost::requeue_venue_cancel`]
    /// so a transient venue failure is retried on the next tick instead of
    /// leaving the order permanently uncancelled.
    pub(crate) fn queue_venue_cancel(
        &mut self,
        venue: String,
        venue_order_id: String,
    ) -> CoreResult<()> {
        if self
            .pending_venue_cancels
            .iter()
            .any(|(_, id)| id == &venue_order_id)
        {
            return Ok(());
        }
        if self.pending_venue_cancels.len() >= crate::service::MAX_PENDING_VENUE_CANCELS {
            return Err(CoreError::new(
                CoreErrorCode::Internal,
                "venue-cancel queue full",
            ));
        }
        self.pending_venue_cancels.push((venue, venue_order_id));
        self.pending_cancels_len.store(
            self.pending_venue_cancels.len(),
            std::sync::atomic::Ordering::Release,
        );
        self.order_activity_notify.notify_waiters();
        Ok(())
    }

    /// Clone the event-driven wakeup notifier for live order executors.
    pub fn order_activity_notify(&self) -> std::sync::Arc<tokio::sync::Notify> {
        std::sync::Arc::clone(&self.order_activity_notify)
    }

    pub fn pending_cancels_len(&self) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
        std::sync::Arc::clone(&self.pending_cancels_len)
    }

    /// Drain the venue-cancel queue: once. The bridge must forward each id as
    /// a real `DELETE /order` — see [`Self::cancel`].
    pub fn has_pending_venue_cancels_for_venue(
        &self,
        venue: &str,
        untagged_fallback: bool,
        legacy_all: bool,
    ) -> bool {
        if legacy_all {
            return !self.pending_venue_cancels.is_empty();
        }
        self.pending_venue_cancels
            .iter()
            .any(|(v, _)| v == venue || (untagged_fallback && v.is_empty()))
    }

    pub fn take_pending_venue_cancels(&mut self) -> Vec<String> {
        self.pending_cancels_len
            .store(0, std::sync::atomic::Ordering::Release);
        std::mem::take(&mut self.pending_venue_cancels)
            .into_iter()
            .map(|(_, id)| id)
            .collect()
    }

    /// The multi-plugin drain: every cancel id whose order's round market
    /// names `venue`, plus the UNTAGGED ids when `venue` is the host's active
    /// plugin (the single-plugin fallback the orders drain uses). Take-once
    /// per entry: a sibling executor never sees an id this drain returned.
    pub fn take_pending_venue_cancels_for_venue(
        &mut self,
        venue: &str,
        untagged_fallback: bool,
    ) -> Vec<String> {
        let mut taken = Vec::new();
        let mut rest = Vec::new();
        for (v, id) in std::mem::take(&mut self.pending_venue_cancels) {
            if v == venue || (untagged_fallback && v.is_empty()) {
                taken.push(id);
            } else {
                rest.push((v, id));
            }
        }
        self.pending_venue_cancels = rest;
        self.pending_cancels_len.store(
            self.pending_venue_cancels.len(),
            std::sync::atomic::Ordering::Release,
        );
        taken
    }

    /// E31-c: retire the RESTING remainder of a partially filled order while
    /// keeping the already-filled part in the position book. The strategy
    /// decides WHEN; the kernel guarantees the venue-side cancel rides along.
    pub fn cancel_remaining(&mut self, order_id: &str, now_ms: i64) -> CoreResult<()> {
        self.cancel(order_id, now_ms)
    }

    /// E31-c: flatten the position behind an order — sell every share the
    /// fills have accrued so far, at that position's latest valuation.
    pub fn close_filled(&mut self, order_id: &str, now_ms: i64) -> CoreResult<usize> {
        let token = self
            .ome
            .get(order_id)
            .map(|o| o.token_id.clone())
            .ok_or_else(|| CoreError::new(CoreErrorCode::UnknownOrder, order_id.to_string()))?;
        let position = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.token_id == token)
            .map(|p| p.id.clone())
            .ok_or_else(|| {
                CoreError::new(
                    CoreErrorCode::UnknownOrder,
                    format!("no open position behind order {order_id}"),
                )
            })?;
        self.flatten(Some(&position), ExitReason::Manual, now_ms)
    }

    pub fn cancel_all(&mut self, token_id: Option<&str>, now_ms: i64) -> CoreResult<usize> {
        let ids: Vec<String> = self
            .ome
            .live_orders()
            .into_iter()
            .filter(|o| token_id.map(|t| o.token_id == t).unwrap_or(true))
            .map(|o| o.order_id.clone())
            .collect();
        for id in &ids {
            self.cancel(id, now_ms)?;
        }
        Ok(ids.len())
    }

    /// Force-close positions: a specific id, or all when id is None. Returns how
    /// many were closed. Exits are SELL orders; in dry mode they cross at the
    /// latest book bid, in live mode the venue bridge submits them.
    /// `reason` 落在该仓位的平仓记录里（`on_position_closed` → `trade_db`），
    /// 与强平动作一同审计；手动平仓/撤单残余平仓传 `ExitReason::Manual`。
    pub fn flatten(
        &mut self,
        position_id: Option<&str>,
        reason: ExitReason,
        now_ms: i64,
    ) -> CoreResult<usize> {
        let targets: Vec<FlattenTarget> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| position_id.map(|id| p.id == id).unwrap_or(true))
            .map(|p| {
                (
                    p.id.clone(),
                    p.token_id.clone(),
                    p.condition_id.clone(),
                    p.shares,
                    p.strategy.clone(),
                    p.asset.clone(),
                    p.direction.as_str().to_string(),
                    // #176: no observation reads 0, the same spelling the
                    // pre-#176 scalar used for "no mark". This slot is unused
                    // by the close below (named `_current`).
                    p.mark_or_zero(),
                    // E28 (§9.2): the manual close spends from the position's
                    // own account.
                    p.account_id.clone(),
                )
            })
            .collect();
        let mut closed = 0usize;
        for (id, token, condition, shares, strategy, asset, direction, _current, account_id) in
            targets
        {
            // Already have a live sell for this account+token? skip.
            if self
                .ome
                .live_for(&token, Side::Sell)
                .into_iter()
                .any(|o| o.status.is_live() && o.account_id == account_id)
            {
                continue;
            }
            // Price the exit off the CURRENT book, not the stale valuation:
            // `current_price` is a mid ≈ what the shares are worth, not what
            // a resting bid is offering, so an FOK there never crosses live.
            // The walk names the worst bid level that covers the size. With
            // no bids at all nothing can fill — the request falls back to the
            // grid floor and the settle/venue rejects it honestly.
            let price = self
                .marketable_walk(Side::Sell, &token, shares, Decimal::new(1, 2), now_ms)
                .map(|(_, worst)| worst)
                .filter(|p| *p > Decimal::ZERO)
                .unwrap_or(Decimal::new(1, 2));
            self.note_exit_reason(&token, reason);
            let order = OrderRequest {
                token_id: token,
                condition_id: condition,
                side: Side::Sell,
                mode: FillPolicy::Taker,
                price,
                size: shares,
                internal_key: format!("flatten:{id}"),
                strategy,
                asset,
                direction,
                round_slot: 0,
                // E28 (§9.2): the closing sell spends from the position's own
                // account — a cross-account flatten must never touch another
                // book.
                account_id,
            };
            if let Err(e) = self.place(order, 0, now_ms) {
                self.emit_error(e);
            } else {
                closed += 1;
            }
        }
        Ok(closed)
    }

    /// #1154: 轮次切换立即生效的前两步——撤单 → 市价强平，fail-closed。
    /// 1. 撤销该账户在途轮市场上的全部 live 挂单（任一失败即中止）；
    /// 2. 逐仓位市价卖出强平，实际成交按真实价入账（`on_position_closed` →
    ///    trades 流水，`exit_reason = operator_grid_switch`）；任何仓位未能
    ///    强平如实返回错误，此时网格**尚未切换**。
    ///
    /// 返回被强平的仓位数。
    pub(crate) fn cancel_and_flatten_account(
        &mut self,
        account_id: &str,
        now_ms: i64,
        actor: &str,
    ) -> CoreResult<usize> {
        use blitzkrieg_market_api::AccountId;
        let acct = AccountId::from(account_id);
        let positions: Vec<crate::position::OpenPosition> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| p.account_id == acct)
            .cloned()
            .collect();
        let tokens: std::collections::HashSet<String> =
            positions.iter().map(|p| p.token_id.clone()).collect();

        // ① 撤单：该账户在途轮市场上的全部 resting 挂单。
        let order_ids: Vec<String> = self
            .ome
            .live_orders()
            .iter()
            .filter(|o| {
                o.account_id == acct && o.status.is_live() && tokens.contains(o.token_id.as_str())
            })
            .map(|o| o.order_id.clone())
            .collect();
        for id in &order_ids {
            self.cancel(id, now_ms)?;
        }

        // ② 强平：各仓位按市价卖出，实际成交如实入账；未全部平掉如实报错，
        //    网格不切（fail-closed，不静默）。
        for position in &positions {
            self.flatten(Some(&position.id), ExitReason::OperatorGridSwitch, now_ms)?;
        }
        let still_open: Vec<String> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| p.account_id == acct)
            .map(|p| p.id.clone())
            .collect();
        if !still_open.is_empty() {
            return Err(CoreError::new(
                CoreErrorCode::Internal,
                format!(
                    "round_duration.set: 强平未全部成交，已按实际成交入账，网格未切换；未平仓位：{}",
                    still_open.join(", ")
                ),
            ));
        }
        tracing::info!(
            target: "risk",
            actor = %actor,
            account = %account_id,
            cancelled = order_ids.len(),
            closed = positions.len(),
            "round duration switch: 撤单+市价强平完成，可切入新网格",
        );
        Ok(positions.len())
    }

    // ── Maintenance: pending-fill retry + maker→taker escalation + exits ────
    pub fn tick(&mut self, now_ms: i64) -> CoreResult<()> {
        // Scheduled venue maintenance pre-drain: once per configured window,
        // actively cancel resting opening BUY orders before the venue drops.
        if !self.replay_sched()
            && let Some(win) = self.maintenance_guard.take_due_drain(now_ms)
        {
            let buy_ids: Vec<String> = self
                .ome
                .live_orders()
                .iter()
                .filter(|o| {
                    o.status.is_live()
                        && o.side == Side::Buy
                        && !crate::risk::is_close_intent(&o.internal_key)
                })
                .map(|o| o.order_id.clone())
                .collect();
            let mut cancelled = 0usize;
            for id in &buy_ids {
                if self.cancel(id, now_ms).is_ok() {
                    cancelled += 1;
                }
            }
            let msg = format!(
                "maintenance_window_pre_drain: cancelled {cancelled}/{} resting opening BUY order(s) ahead of window [{}, {}]",
                buy_ids.len(),
                win.start_ms,
                win.end_ms
            );
            tracing::warn!("{msg}");
            self.emit(Event::RiskAlert {
                code: CoreErrorCode::RiskRejected,
                message: msg.clone(),
            });
            self.emit_alert(blitzkrieg_market_api::SystemAlertEvent {
                level: blitzkrieg_market_api::AlertLevel::Warn,
                event_type: blitzkrieg_market_api::AlertEventType::Custom(
                    "maintenance_window_pre_drain".to_string(),
                ),
                account_id: None,
                venue: None,
                message: msg,
                timestamp_ms: now_ms,
            });
        }
        // Spot Panic & Liquidity Vacuum Guard: advance cooldown clock, emit
        // state transitions, and one-shot cancel resting opening BUY orders for
        // non-exempt strategies upon entering Panic Mode.
        if !self.replay_sched() {
            self.spot_panic_guard.tick(now_ms);
            let transitions = self.spot_panic_guard.take_transitions();
            let had_transition = !transitions.is_empty();
            for tr in transitions {
                let tag = match tr.to {
                    crate::spot_panic::SpotPanicLevel::Panic => "spot_panic_halt",
                    crate::spot_panic::SpotPanicLevel::Elevated => "spot_panic_elevated",
                    crate::spot_panic::SpotPanicLevel::Unsure => "spot_panic_unsure",
                    crate::spot_panic::SpotPanicLevel::Normal => "spot_panic_recovered",
                };
                let level = if tr.to == crate::spot_panic::SpotPanicLevel::Panic {
                    blitzkrieg_market_api::AlertLevel::Critical
                } else {
                    blitzkrieg_market_api::AlertLevel::Warn
                };
                tracing::warn!(
                    from = tr.from.as_str(),
                    to = tr.to.as_str(),
                    reason = %tr.reason,
                    "spot panic guard regime transition"
                );
                self.emit(Event::RiskAlert {
                    code: CoreErrorCode::RiskRejected,
                    message: format!("{tag}: {}", tr.reason),
                });
                self.emit_alert(blitzkrieg_market_api::SystemAlertEvent {
                    level,
                    event_type: blitzkrieg_market_api::AlertEventType::Custom(tag.to_string()),
                    account_id: None,
                    venue: None,
                    message: tr.reason,
                    timestamp_ms: tr.at_ms,
                });
            }
            if had_transition && self.spot_panic_guard.auto_route_enabled() {
                let _ = self.apply_auto_strategy_routing("regime_transition", now_ms);
            }
            if let Some(reason) = self.spot_panic_guard.take_due_drain() {
                let buy_ids: Vec<String> = self
                    .ome
                    .live_orders()
                    .iter()
                    .filter(|o| {
                        o.status.is_live()
                            && o.side == Side::Buy
                            && !crate::risk::is_close_intent(&o.internal_key)
                            && !self.spot_panic_guard.is_strategy_exempt(&o.strategy)
                    })
                    .map(|o| o.order_id.clone())
                    .collect();
                let mut cancelled = 0usize;
                for id in &buy_ids {
                    if self.cancel(id, now_ms).is_ok() {
                        cancelled += 1;
                    }
                }
                tracing::warn!(
                    cancelled,
                    total = buy_ids.len(),
                    %reason,
                    "spot_panic_halt: cancelled resting opening BUY orders"
                );
            }
        }
        // A folded run of identical rejections lands once its window closes.
        self.intent_audit.flush_due(now_ms);
        // #351: advance in-flight taker legs — the tick path covers rounds
        // where the clock moves without data events (the replay tail keeps
        // reporting legs after the last event). A no-op when no leg waits.
        self.drain_inflight_takers(now_ms);
        // Evict stale expired-round orderbooks (> 2h idle, no open position or
        // live order) and closed-position wick warning stamps so 7x24 runs on
        // 2H2G hosts keep bounded RSS. O(1) fast-path when below threshold.
        if self.books.len() > 256 {
            const BOOK_EVICT_AGE_MS: i64 = 2 * 3_600 * 1_000;
            let cutoff = now_ms.saturating_sub(BOOK_EVICT_AGE_MS);
            let active_tokens: std::collections::HashSet<&str> = self
                .positions
                .open_positions()
                .iter()
                .map(|p| p.token_id.as_str())
                .chain(
                    self.ome
                        .live_orders()
                        .into_iter()
                        .map(|o| o.token_id.as_str()),
                )
                .collect();
            self.books.retain(|tok, book| {
                book.received_ms <= 0
                    || book.received_ms >= cutoff
                    || active_tokens.contains(tok.as_str())
            });
        }
        if self.thesis_wick_warned_at.len() > 64 {
            let open_ids: std::collections::HashSet<&str> = self
                .positions
                .open_positions()
                .iter()
                .map(|p| p.id.as_str())
                .collect();
            self.thesis_wick_warned_at
                .retain(|pid, _| open_ids.contains(pid.as_str()));
        }
        // Flush the market-data archive at most once a second, so a reader of the
        // live file stays close behind without paying a write syscall every tick
        // (P-1.3).
        if let Some(a) = self.event_archive.as_mut() {
            a.flush_if_due(now_ms, 1000);
            // Refresh cached volume free-space at the same 1s cadence. status()
            // and the panel banner read that cache; they must not `statvfs`
            // on the 10ms tick path (DRE-6).
            a.refresh_free_bytes_if_due(now_ms, 1000);
        }
        // Issue #669: the archive's stop (disk floor / lock / io / session cap)
        // is otherwise a single journal warn line — the external operator who
        // reported it found the silent corpus loss FIVE DAYS later with a manual
        // `df`. Fold the live recording state through the last-seen slot and
        // say it OUT LOUD on the `true → false` edge, exactly once: the risk
        // alert carries the stop reason and what is being lost (backtest
        // corpus). Staying stopped is silent; the panel banner reads
        // `stats.archive` continuously. `false → true` cannot happen (a stopped
        // archive never restarts) but resets the slot defensively.
        if let Some(a) = self.event_archive.as_ref() {
            // Read recording() — not status() — here. status() used to call
            // statvfs on every 10ms tick against the archive volume.
            let recording = a.recording();
            if self.archive_recording_last && !recording {
                let message = "事件归档停录——回测语料不再记录；请清理磁盘或调整归档上限后重启会话"
                    .to_string();
                eprintln!("core: {message}");
                tracing::error!("{}", message);
                self.note_error(
                    &CoreError::new(CoreErrorCode::Internal, message.clone()),
                    now_ms,
                );
                self.emit(Event::RiskAlert {
                    code: CoreErrorCode::Internal,
                    message,
                });
            }
            self.archive_recording_last = recording;
        }

        // E29 (§12.2): the still-growing bars push at most 1/s per
        // `(symbol, interval)` — the "正在长" preview a chart draws translucent.
        // CLOSED bars are pushed by `engine_on_data` the instant they close and
        // are NEVER subject to this throttle (a swallowed close would leave the
        // chart missing that bar forever). The throttle is per bucket on the
        // CORE's clock, shared by every subscribed session.
        // Replay gate (issue #409 P0, 39.5× measured): the pass is skipped
        // wholesale under `replay_sched()`. Its events are live-panel
        // decoration and NOTHING in a replay consumes them — the backtest
        // drain matches every event it cares about by name and drops
        // `KlineUpdate` in `_ => {}`; the `next_replay_wake_ms` probe has
        // never armed a wake for this pass (its only throttle state is the
        // local 1/s fold); and `engine_on_data` pushes CLOSED bars on its
        // own path, untouched by this gate. The per-bucket 1/s fold, the
        // "one bar one push" contract and the close-vs-preview split are all
        // live semantics; dropping them in replay changes no byte of the
        // report — the A/B in docs/perf/backtest-perf-plan.md measured the
        // output bit-identical with the pass off.
        // Low-spec VPS profile also skips the cosmetic 1s growing-bar preview
        // broadcast (closed bars still push immediately on `engine_on_data`).
        if !self.replay_sched()
            && !self.config.low_spec_mode
            && self.config.performance.enable_kline_preview
        {
            let mut due_bars: Vec<crate::kline::Kline> = Vec::new();
            if let Some(engine) = self.engine.as_ref() {
                for bar in engine.kline_current_bars_iter() {
                    let due = self
                        .kline_preview_last_ms
                        .get(bar.symbol.as_str())
                        .and_then(|by_iv| by_iv.iter().find(|(iv, _)| *iv == bar.interval))
                        .is_none_or(|(_, last)| now_ms - *last >= 1_000);
                    if due {
                        due_bars.push(bar.clone());
                    }
                }
            }
            for bar in due_bars {
                let by_iv = match self.kline_preview_last_ms.get_mut(bar.symbol.as_str()) {
                    Some(v) => v,
                    None => self
                        .kline_preview_last_ms
                        .entry(bar.symbol.clone())
                        .or_default(),
                };
                if let Some((_, last)) = by_iv.iter_mut().find(|(iv, _)| *iv == bar.interval) {
                    *last = now_ms;
                } else {
                    by_iv.push((bar.interval, now_ms));
                }
                self.emit(Event::KlineUpdate { kline: bar });
            }
        }

        // Retry buffered fills (orders registered since the event arrived).
        let pending = self.ome.drain_pending(now_ms)?;
        for outcome in pending {
            self.report_fill_outcome(outcome, now_ms);
        }

        // Settlement (issue #175): a position past its market's expiry has to
        // become cash, and only the news of the market's resolution can do it.
        // Runs before the audit so the money a settlement moves is accounted in
        // the same round it happens (the ordering is free: `drive_settlement` is
        // a no-op in live mode, where resolutions arrive from the venue).
        // Replay fast path: the whole pass is a pure function of the position
        // set and the two deadline clocks (query re-query, redemption retry) —
        // skipped until the position set changes, the earliest expiry passes,
        // or a deadline arrives. A skipped tick would have dispatched nothing
        // and stamped nothing, so every dispatch keeps its exact stamp.
        // A pending merge claim joins the deadlines: its dispatch clock must
        // keep ticking even when nothing else in the pass moves.
        let settlement_pass = !self.replay_sched()
            || self.fast_path.fast_positions_dirty
            || now_ms >= self.fast_path.fast_next_expiry_ms
            || now_ms >= self.settlement.next_query_deadline_ms()
            || now_ms >= self.settlement.next_redemption_ms()
            || now_ms >= self.settlement.next_merge_ms();
        if settlement_pass {
            self.drive_settlement(now_ms);
            // A market we are watching whose verdict never arrives strands the
            // position: say so once per episode (the panel carries
            // `blindSinceMs` continuously, this is the alert). The blind edge
            // only changes when queries/answers move, so riding the same gate
            // delays the alert at most to the next deadline tick.
            self.alert_if_settlement_blind(now_ms);
            // #684: same gate, one step further — a market the venue will
            // STRUCTURALLY never answer (expired rounds drop out of the updown
            // list) cannot be settled by waiting. The sweep only fires when
            // `unanswered_since` names it, so a healthy book pays one
            // hash-set build per settlement pass and nothing else.
            self.run_expiry_fallback_sweep(now_ms);
            // Issue #991 boundary 1: receivable aging — one edge warn when the
            // oldest fallback claim crosses BK_RECEIVABLE_MAX_AGE_MS. Rides
            // the same settlement-pass gate: the claim set only moves here.
            self.check_receivable_aging(now_ms);
        }

        // Accounting audit (issue #189): the kernel's own periodic three-way money
        // check, so drift is caught (and blocks new entries) even when nothing
        // external is polling. Cheap: sums over live orders and open positions.
        if self.config.audit_interval_sec > 0 {
            let due = self.audit.last_at_ms == 0
                || now_ms - self.audit.last_at_ms >= self.config.audit_interval_sec * 1000;
            if due {
                self.run_accounting_audit(now_ms);
            }
        }

        // Resume entries when a per-strategy breaker cooldown elapses (KI-10):
        // each strategy resumes independently and is reported by name.
        for strategy in self.breaker.maybe_resume_all(now_ms) {
            self.emit(Event::RiskAlert {
                code: CoreErrorCode::RiskRejected,
                message: format!(
                    "breaker cooldown elapsed — resuming new entries for strategy {strategy}"
                ),
            });
        }

        // 探针 10s 汇总（任务二 1-3，受控时钟）：tick 断流 / spot 失效的周期
        // 判定只由调用方传入的 `now_ms` 驱动——生产是墙钟，回放是虚拟时钟，
        // 同一函数、同一节奏，无墙钟窗口（memory: wallclock-test-flake 处方）。
        // 只观测：warn + 计数，不拦截任何东西。
        if self.probe_summary_due(now_ms) {
            self.probe_run_summary(now_ms);
        } else {
            // 非汇总 tick：汇总读过的窗口自此重新计数。
            self.probe_health.probe_ticks.clear_window_if_consumed();
        }

        // Persist finalized near-miss records (blocked signals + their paths).
        if let Some(path) = self.config.near_miss_path.clone() {
            let recs = self
                .engine
                .as_mut()
                .map(|e| e.take_near_misses(now_ms))
                .unwrap_or_default();
            if !recs.is_empty() {
                if let Some(worker) = self.async_persist.as_ref() {
                    worker.enqueue_near_misses(std::path::PathBuf::from(&path), recs);
                } else if let Err(e) =
                    crate::shadow::persist_near_misses(std::path::Path::new(&path), &recs)
                {
                    tracing::warn!(error = %e, path = %path, "near-miss persist failed");
                }
            }
        }

        // #173: roll the daily-loss budget at the UTC day boundary BEFORE the
        // exit checks, so a close that lands on the new day is counted in it
        // — and report the state that gates entries: the roll itself (audit
        // trail), a restored/just-tripped breaker, and #177's withheld stops.
        self.roll_daily_budget(now_ms);
        self.emit_daily_trip();

        // Evaluate exits for every open position and place a closing SELL.
        self.run_exit_checks(now_ms)?;
        // Replay fast path: the dirty-token set is consumed by this cycle's
        // valuation — clear it here (not inside run_exit_checks, whose early
        // returns would skip the clear) so it never becomes a permanent
        // over-approximation. Inserts landing between here and the next
        // tick's exit pass are events that arrive after this point by
        // construction, so nothing is lost. #390 (nofast): the same set wakes
        // the deadline-scheduled ladder, so it is cleared here on the nofast
        // path too — after `run_exit_checks` had its look.
        self.fast_path.fast_dirty_tokens.clear();
        if self.replay_sched() && !self.config.backtest_fast {
            // #390 (merged maintenance): re-arm the single maintenance
            // deadline — the merged pass's own 1 s beat (report stamps are
            // quantised here in the base) plus the earliest position expiry
            // (time-to-expiry rules). Between these, a quiet grid re-observes
            // the previous run's inputs; dirty tokens wake the pass early on
            // their own.
            self.fast_path.fast_next_exit_deadline_ms = self
                .positions
                .next_maintenance_deadline_ms(now_ms, EXIT_REPORT_BEAT_MS)
                .unwrap_or(i64::MAX);
        }

        // #177: a protective stop the wick guard withheld is an event, not a
        // silent no-op — review must be able to see "should have triggered".
        self.emit_suppressed_stops();

        // #457: an order resting on an EXPIRED round can never fill — close it
        // BEFORE the escalation sweep, so a dead round is never chased.
        // Live-clock only (see the sweep's own replay note).
        self.run_expiry_sweep(now_ms);
        // Cancel stale or runaway single-leg resting Maker opening BUY orders
        // before they get picked off by adverse selection on reversals.
        self.run_stale_maker_entry_sweep(now_ms);
        // E-VA companion: a pair leg whose partner is gone (filled one way,
        // cancelled the other) past the landing grace window is a naked leg —
        // alert once, flatten it. Governed atomic scopes only; live path
        // only (the nofast replay loop keeps its own shape).
        self.run_pair_orphan_sweep(now_ms);
        // Escalate due maker_then_taker orders: cancel maker, cross as taker.
        // Replay fast path: the sweep over every live order runs only when
        // the order set changed, or when the earliest armed escalation
        // deadline has arrived — between those, no `escalate_at_ms` can be
        // due (arming never moves a deadline earlier than the sweep that
        // would notice it recomputes the floor).
        if !self.replay_sched()
            || self.fast_path.fast_orders_dirty
            || now_ms >= self.fast_path.fast_next_escalation_ms
        {
            self.run_escalation_sweep(now_ms)?;
            if self.replay_sched() {
                self.fast_path.fast_orders_dirty = false;
                self.fast_path.fast_next_escalation_ms = self.ome.next_escalation_ms();
            }
        }
        Ok(())
    }

    /// #461 Fix 2/4: the COMPLETE risk verdict an escalated taker leg must
    /// pass before the maker is touched. Both escalation paths (the timer
    /// sweep and the post-only WouldCross reaction) share this ONE function —
    /// there is no third vocabulary.
    ///
    /// Layers, in order:
    ///   1. `check_with_equity` with the REAL account balance — the bare
    ///      `risk.check` the paths used before passed equity 0, which
    ///      silently disabled the #202 equity-relative cap at the exact
    ///      moment the order chases the worst price on the book;
    ///   2. `judge_entry` (the nine systemic limits) when any bound is armed
    ///      — the same verdict the arbitration pipeline hands strategy
    ///      entries, so chasing cannot outrun a cap the entry obeyed;
    ///   3. the PAIR-COST hard cap: for an entry whose condition already has
    ///      a counterpart position (a maker leg that filled or is filling),
    ///      `pair_paid + chase_cost <= $1.00` — a binary pair redeems exactly
    ///      $1, so a higher total is a GUARANTEED loss, not a risk. The
    ///      "entry gate forbids" comment in `PositionManager::merge_condition`
    ///      asserted this invariant; this is the code that makes it true.
    ///
    /// Returns Err with the reason; the caller keeps the maker resting (timer
    /// path) or books the rejection (WouldCross path) — the escalation intent
    /// survives either way via the normal re-arm/backoff machinery.
    pub(crate) fn escalation_guard(
        &self,
        req: &OrderRequest,
        chase_price: Decimal,
    ) -> Result<(), String> {
        // 1. The ordinary submission gate, with the account's real equity.
        let equity = self
            .accounts
            .ledger_of(&req.account_id)
            .map(|l| l.balance())
            .unwrap_or(Decimal::ZERO);
        if let Err(e) = self.risk.check_with_equity(req, equity) {
            return Err(e.message);
        }
        // 2. The systemic per-account limits (issue #983: no global caps).
        //    Armed bounds judge this entry exactly as the pipeline would judge
        //    a fresh strategy entry — ENTRIES only: a close-intent leg (the
        //    maker→taker escalation of a resting exit, #963) is the way OUT of
        //    a position, and the sizing caps bound NEW exposure, never the way
        //    out (#174 — the same doctrine `check_with_equity` applies to the
        //    kill switch above). A max_position_size < 1 or a single-loss cap
        //    smaller than one share's stop must never trap an exit.
        let account_limits = self.risk.account_limits(req.account_id.as_str());
        if account_limits.any_armed() && !is_close_intent(&req.internal_key) {
            // Same doctrine as the pipeline gate: a holder's bound stop is
            // the wide containment width the walker will actually enforce.
            // #963: the ordinary path sizes against the WIDEST stop the ramp
            // ever produces (the base — a fresh position's stop IS the base,
            // and the ramp only tightens with time held), not the tightest:
            // passing 0 sized against the 10% floor while the ladder
            // enforced the 12% base — a 1.2× hole in the single-loss cap.
            let holder = self
                .engine
                .as_ref()
                .is_some_and(|e| e.strategy_holds_to_settlement(&req.strategy));
            let exit_cfg = self.exit_config_for(&req.account_id);
            let bound_stop_pct = if holder {
                crate::exit_policy::holder_effective_stop_pct(0, &exit_cfg)
            } else {
                crate::exit_policy::effective_stop_pct(exit_cfg.stop_loss_pct, i64::MAX, &exit_cfg)
            };
            if let crate::risk::limits::EntryJudgment::Reject { detail, .. } =
                crate::risk::limits::judge_entry_account(
                    account_limits,
                    chase_price,
                    req.size,
                    bound_stop_pct,
                )
            {
                return Err(detail);
            }
        }
        // 3. The pair-cost cap. Only entries (BUY) chase; a condition with no
        //    counterpart position has nothing to sum against (a fresh pair is
        //    the strategy's own <1.00 decision). Per-share: one UP share plus
        //    one DOWN share redeems exactly $1.00. 跨账户双腿：分母只看本
        //    账户的对手腿（同一账本内赎回 $1）。
        if req.side == Side::Buy
            && let Some(paid) = self.counterpart_pair_basis(
                &req.condition_id,
                &req.asset,
                &parse_direction(&req.direction),
                &req.account_id,
            )
        {
            let total = paid + chase_price;
            if total > Decimal::ONE {
                return Err(format!(
                    "pair-cost cap: counterpart leg basis {paid}/share + chasing at \
                     {chase_price} = {total} > $1.00 a pair redeems — the merge would \
                     lock in a loss"
                ));
            }
        }
        Ok(())
    }

    /// Escalate due maker_then_taker orders: cancel the resting maker, cross
    /// the remainder as a taker. Extracted from `tick` so the replay fast
    /// path can gate the sweep (order-set dirty OR earliest deadline due)
    /// without duplicating the submission rules.
    pub(crate) fn run_escalation_sweep(&mut self, now_ms: i64) -> CoreResult<()> {
        let due: Vec<EscalationTarget> = self
            .ome
            .live_orders()
            .into_iter()
            .filter(|o| o.escalate_at_ms.map(|t| t <= now_ms).unwrap_or(false))
            .map(|o| {
                (
                    o.order_id.clone(),
                    o.side,
                    o.size - o.filled_size,
                    o.token_id.clone(),
                    o.condition_id.clone(),
                    o.strategy.clone(),
                    o.asset.clone(),
                    o.direction.clone(),
                    o.round_slot,
                    // The maker's own timeout, rebuilt from when it was
                    // armed: a re-armed clock waits the same interval again.
                    o.escalate_at_ms.unwrap_or(now_ms) - o.submitted_at_ms,
                    // E28 (§9.2): the taker leg spends from the maker's account.
                    o.account_id.clone(),
                    // #963: whether the maker was a CLOSE — the escalated
                    // taker must keep the close-intent status (the kill
                    // switch, the family gate and the escalation guard all
                    // hatch closes), which the plain `{id}:escalated` key of
                    // an entry leg does not carry.
                    is_close_intent(&o.internal_key),
                )
            })
            .collect();
        // #774 test seam: a fill that lands exactly between the snapshot just
        // taken and the cancel below. Production has no mutation point there
        // (the sweep runs under the core lock), so the regression test stages
        // the fill and it is applied — through the ordinary fill path — here.
        #[cfg(test)]
        if let Some(fill) = self.test_escalation_snapshot_fill.take() {
            self.ingest_fill(fill, now_ms)?;
        }
        for (
            id,
            side,
            remaining,
            token,
            condition,
            strategy,
            asset,
            direction,
            slot,
            timeout,
            account_id,
            close_leg,
        ) in due
        {
            if remaining <= Decimal::ZERO {
                continue;
            }
            // Reprice the taker leg from the CURRENT book before touching the
            // maker: the resting limit is a passive price — a live FOK stated
            // there would be killed, so escalating to it just moves the
            // failure. If the book cannot cover the remaining size even at
            // the extreme of the grid, leave the maker resting and re-arm the
            // clock: no venue traffic, the entry intent stays alive.
            let cap = if side == Side::Buy {
                Decimal::new(99, 2)
            } else {
                Decimal::new(1, 2)
            };
            let Some((_, worst)) = self.marketable_walk(side, &token, remaining, cap, now_ms)
            else {
                self.ome.set_escalation(&id, now_ms + timeout)?;
                continue;
            };
            // issue 568 阶段一：定时 escalation 的追单是同一入腿事实链的
            // 续段 —— 成交/死亡事实寻址回声明腿（原腿 cancel 的死亡事实已
            // 落账；续段 key 在追单 place 前登记，其 Taker 成交照旧记账）。
            self.pair_book.bind_continuation(
                &strategy,
                account_id.as_str(),
                &token,
                &format!("{id}:escalated"),
            );
            // #963: a CLOSE leg's chase keeps the close-intent status under
            // the dedicated `exit-escalated:` prefix — the plain
            // `{id}:escalated` key of an entry leg would strip every close
            // hatch (kill switch, family gate, the guard's systemic
            // exemption) from the one order that must never be trapped.
            let escalated_key = if close_leg {
                format!("exit-escalated:{id}")
            } else {
                format!("{id}:escalated")
            };
            let mut req = OrderRequest {
                token_id: token,
                condition_id: condition,
                side,
                mode: FillPolicy::Taker,
                price: worst,
                size: remaining,
                internal_key: escalated_key,
                strategy,
                asset,
                direction,
                round_slot: slot,
                // E28 (§9.2): the escalated leg spends from the maker's own
                // account.
                account_id: account_id.clone(),
            };
            // The maker is about to be cancelled to make room for this leg, so
            // the FULL risk verdict gets the first word — the same verdict the
            // submission path will apply a moment later (#461: real equity +
            // systemic limits + the pair-cost cap, one function for both
            // escalation paths). `marketable_walk` only asks whether the
            // book HAS depth at the grid's extreme; it does not ask whether
            // this core may afford it. With a per-order notional cap, the
            // affordable price is `cap / size`, and a book that only offers
            // depth above it (a one-sided 0.99 ask is the everyday case) makes
            // a naive escalation cancel the maker and THEN get refused: the
            // entry is destroyed rather than deferred, and the propagated
            // error aborts the whole tick. Skipping instead keeps the resting
            // maker alive and re-arms the clock — the same semantics as the
            // no-depth branch above — while saying so once per order.
            if let Err(reason) = self.escalation_guard(&req, worst) {
                if self.escalation_skips.insert(id.clone()) {
                    tracing::info!(
                        order = %id,
                        strategy = %req.strategy,
                        price = %worst,
                        size = %remaining,
                        reason = %reason,
                        "escalation skipped: the chase is refused by the full risk guard; maker leg kept resting"
                    );
                }
                self.ome.set_escalation(&id, now_ms + timeout)?;
                continue;
            }
            self.escalation_skips.remove(&id);
            self.cancel(&id, now_ms)?;
            // Wait for venue cancel confirmation before placing the escalated
            // taker leg in live mode: `Core::cancel` leaves a venue-acked order
            // non-terminal (`CancelRequested`) until the exchange acknowledges
            // the cancel. Placing the replacement before that ACK can double-fill
            // if the maker fills while the cancel is in flight.
            if self.ome.get(&id).is_some_and(|o| !o.status.is_terminal()) {
                tracing::info!(
                    order = %id,
                    strategy = %req.strategy,
                    "escalation waiting for venue cancel ack before placing taker leg"
                );
                self.pending_escalations.insert(id.clone(), req);
                self.ome.set_escalation(&id, now_ms + timeout)?;
                continue;
            }
            let fresh = self.ome.remaining(&id);
            if fresh <= Decimal::ZERO {
                tracing::info!(
                    order = %id,
                    strategy = %req.strategy,
                    stale_size = %req.size,
                    "escalation finished as fully filled: the maker filled between the snapshot and the cancel; no replacement placed"
                );
                continue;
            }
            req.size = fresh;
            // Past the gate, a placement can still fail (a reservation, a
            // venue refusal). The maker is already gone, so that entry is
            // lost — but ONE dead escalation must not abort the maintenance
            // pass: the remaining due orders still have their turn.
            if let Err(e) = self.place_escalated(req, now_ms) {
                tracing::warn!(
                    order = %id,
                    error = %e,
                    "the escalated leg was refused after the maker was cancelled"
                );
            }
        }
        // Forget the skip marks of orders that are no longer live: the set is
        // keyed by order id, and a fresh id is minted for every order.
        let ome = &self.ome;
        self.escalation_skips
            .retain(|id| ome.get(id).is_some_and(|o| o.status.is_live()));
        self.pending_escalations
            .retain(|id, _| ome.get(id).is_some_and(|o| o.status.is_live()));
        Ok(())
    }

    /// Check exits and submit a closing SELL for each triggered position.
    ///
    /// Two sources converge on ONE submission loop so both are subject to the
    /// same rules (live-sell dedup, `sell_shares`, risk/ledger/sign in `place`):
    ///  - the kernel's automated exit policy (`check_exits`), suppressed by
    ///    `auto_exits_enabled = false`;
    ///  - explicit strategy close intents (`StrategySignal`), which like a
    ///    manual flatten are honoured even when automated exits are disabled,
    ///    but still cannot bypass the kill switch/risk/dedup/position checks.
    pub(crate) fn run_exit_checks(&mut self, now_ms: i64) -> CoreResult<()> {
        // Consume this cycle's intents up front: an intent on a token with no
        // open position is dropped, never left to fire on a later position.
        let intents = std::mem::take(&mut self.strategy_exits);
        if self.positions.open_positions().is_empty() {
            return Ok(());
        }

        // MERGE interception (task 2.2): a strategy close intent tagged "merge"
        // is a pair-COLLECTION request, not a market exit. Complete UP+DOWN
        // pairs of the intent's condition are burned into their on-chain
        // collateral ($1 per pair) immediately — no order is placed, no ladder
        // prices it, the on-chain merge IS the fill, exactly like settlement's
        // redemption. Unpaired remainders stay open for settlement; an intent
        // with no complete pair behind it is dropped like every intent.
        // Runs BEFORE any book borrow: a merge is priced by construction
        // ($0.50 per leg), never off a quote.
        // Read the live books through a shared immutable borrow instead of
        // cloning the whole map per tick: the valuate/check_exits closure only
        // needs the few tokens behind open positions, not every mirrored book.
        // (Scoped before the merge interception: the closure must drop before
        // the merge's `&mut self` calls.)
        // Issue #390 (replay scheduling, marks only): the base's every-tick
        // valuate advances `current_price`/`prev_price`/`last_book_ts` before
        // its ladder runs, and consumers priced off the mark between the two
        // passes (strategy-signal exits below) see the fresh quote. The merged
        // replay pass reproduces that ordering with a mark-only refresh —
        // dirty tokens on a skip tick (only their book changed), every
        // position on a run tick — and leaves the counter ratchet to the
        // interval backfill inside the ladder.
        if !self.config.backtest_fast {
            let marks_all = !self.config.replay_scheduling
                || !self.fast_path.fast_dirty_tokens.is_empty()
                || now_ms >= self.fast_path.fast_next_exit_deadline_ms;
            // Issue #390: the scalar projection (BookView) instead of the
            // full snapshot — the marks refresh reads best_bid/mid_price/
            // timestamp only, so the two owned level-vector clones and the
            // token String per position per tick are gone. `from_book` does
            // the five Decimal reductions ONCE per mirrored book (the
            // closure runs once per position; identical inputs, Copy output).
            // #462: the timestamp passed is the book's own RECEIVED time —
            // stamping `now_ms` here would make every book age zero and
            // blind the freshness gate to feed outages.
            let book_fn = |token: &str| {
                self.books
                    .get(token)
                    .map(|b| crate::exit_policy::BookView::from_book(b, b.received_ms))
            };
            self.positions.refresh_marks(
                &book_fn,
                now_ms,
                marks_all,
                &self.fast_path.fast_dirty_tokens,
            );
        }
        let (merge_intents, sell_intents): (Vec<_>, Vec<_>) =
            intents.into_iter().partition(|i| i.reason == "merge");
        for intent in merge_intents {
            // (account, token)-keyed: two scopes can hold the same token and a
            // merge intent must burn the pair the intending scope's account owns.
            let intent_account = AccountId::from(intent.account_id.as_str());
            let Some(condition_id) = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.token_id == intent.token_id && p.account_id == intent_account)
                .map(|p| p.condition_id.clone())
            else {
                continue;
            };
            let Some(outcome) = self.positions.merge_condition(&condition_id, now_ms) else {
                tracing::info!(
                    condition = %condition_id,
                    "merge intent: no complete pair to burn (one-sided or cross-account) — legs stay open"
                );
                continue;
            };
            if outcome.pairs_merged > Decimal::ZERO {
                // #461: the burned pairs are a RECEIVABLE, not cash. On-chain
                // the CTF merge mints USDC only when the transaction mines;
                // crediting `balance` at intent time said the wallet held
                // money it did not hold — the audit's venue leg (live) or the
                // local cash identity (dry) goes red, correctly. The claim
                // rides the settlement book's journal, so a restart between
                // the burn and the receipt keeps the $1/pair.
                let neg_risk = self
                    .engine
                    .as_ref()
                    .and_then(|e| e.neg_risk_of(&intent.token_id))
                    .unwrap_or(false);
                let claim_id = self.settlement.note_merge_burned(
                    &outcome.condition_id,
                    outcome.account_id.as_str(),
                    // #647: the venue the burned pairs sit on — the legs' own
                    // execution-venue stamp, so the merge request drains to
                    // the executor that can run this CTF merge (and to no
                    // sibling's bridge).
                    &outcome.venue,
                    neg_risk,
                    outcome.pairs_merged,
                    now_ms,
                );
                tracing::info!(
                    condition = %outcome.condition_id,
                    pairs = %outcome.pairs_merged,
                    claim = %claim_id,
                    "merge burned complete pairs — collateral pending on-chain confirmation"
                );
            }
            self.persist_positions();
            for closed in &outcome.closed {
                self.on_position_closed(closed, now_ms);
            }
            tracing::info!(
                condition = %outcome.condition_id,
                pairs = %outcome.pairs_merged,
                cash_usd = %outcome.cash_credited_usd,
                unpaired = %outcome.unpaired_shares,
                "merged complete pairs into collateral"
            );
        }

        // Always re-value open positions from the latest books so the dashboard's
        // unrealized PnL / HWM move even when automated exits are disabled.
        // Replay fast path (--backtest-fast): when EVERY registered strategy
        // holds to settlement and the kernel settles locally, every ladder
        // verdict against an open position is discarded by the settlement-
        // holders filter below — the ladder is pure per-tick waste. The fast
        // path re-values only dirty tokens and skips the ladder + the E31-b
        // scan entirely (a holder never places a working sell, so the
        // residual backstop has nothing to answer between events). A mixed
        // book (any non-holder registered) keeps the full historical pass.
        let all_hold = self.config.backtest_fast
            && self.config.mode.settles_locally()
            && self
                .engine
                .as_ref()
                .is_some_and(|e| e.all_strategies_hold_to_settlement());
        // Issue #390: the scalar projection (BookView) instead of the full
        // snapshot — the ladder reads best_bid/best_ask/mid_price/depths/
        // timestamp and never the level vectors, so the two owned clones and
        // the token String per position per tick disappear; the reductions
        // run once per mirrored book and the Copy result is passed by value.
        // #462: the timestamp is the book's own RECEIVED time (see the marks
        // closure above) — the ladder must not re-arm a stale quote.
        let book_fn = |token: &str| {
            self.books
                .get(token)
                .map(|b| crate::exit_policy::BookView::from_book(b, b.received_ms))
        };
        if all_hold {
            self.positions.valuate_dirty_tokens(
                &book_fn,
                now_ms,
                &self.fast_path.fast_dirty_tokens,
            );
        } else if !self.config.replay_scheduling || self.config.backtest_fast {
            // Legacy spelling (live kernels and plain --backtest-fast without
            // all-hold): the base's every-tick valuate, unchanged.
            //
            // Issue #390 (replay scheduling): this pass is MERGED into the
            // gated ladder below — its state update there runs at the 2×
            // backfill rate (the base advances the counter ratchet twice per
            // tick: once here, once in the ladder), and the mark-only refresh
            // above carries `current_price`/`prev_price`/`last_book_ts`.
            // Running the full valuate too would double the ratchet again on
            // run ticks and is pure idempotent re-observation on skip ticks.
            self.positions.valuate(&book_fn, now_ms);
        }
        let intents = sell_intents;

        let mut jobs: Vec<ExitJob> = Vec::new();
        let mut has_job: HashSet<String> = HashSet::new();

        // Unified single-source-of-truth exit path for hold-to-settlement
        // strategies across BOTH dry and live modes (zero mode divergence):
        //   - Single-leg positions are governed directly by
        //     `PositionManager::check_exits_interval` using
        //     `ExitConfig::holder_view()` (`holder_stop_pct`,
        //     `ceiling_tp_price`, `simple_exit_enabled = true`,
        //     `trailing_enabled = false`, `min_time_left_sec = 0`).
        //   - Complete-set pair-arb positions (both UP and DOWN held on the
        //     same `(account_id, condition_id)`) are protected from ladder
        //     exits identically in dry and live so neither mode breaks a
        //     riskless $1 pair merge/redemption.
        //   - Offline replay (`replay_sched()`) keeps its legacy skip for
        //     byte-identical historical backtest baselines.
        let settlement_holders: HashSet<String> = if !all_hold {
            self.positions
                .open_positions()
                .iter()
                .map(|p| p.strategy.clone())
                .filter(|s| {
                    self.engine
                        .as_ref()
                        .is_some_and(|e| e.strategy_holds_to_settlement(s))
                })
                .collect()
        } else {
            HashSet::new()
        };
        let holds_settlement =
            |pos: &crate::position::OpenPosition| settlement_holders.contains(&pos.strategy);

        if self.config.auto_exits_enabled && !all_hold {
            // Issue #390 (replay nofast): the ladder runs on its deadline
            // schedule instead of every tick — dirty tokens (a book arrived
            // for a held position), the exit-deadline clock (expiry/
            // force-exit/throttle beats), or the 1 s report beat that keeps
            // every time-quantised alert stamp the every-tick pass produced.
            // The nofast replay observes every verdict, so the schedule below
            // is output-preserving by construction: a skipped tick's only
            // durable effect on the ladder is the counter ratchet, which the
            // interval-compensated state update backfills. Every timestamp
            // still stamps the tick that actually fires.
            // `interval_mode` is the #390 merged-maintenance spelling —
            // nofast replay ONLY. The fast path stays on the legacy
            // per-tick `valuate_one`: its all-holder filter discards every
            // ladder verdict anyway, so the merged pass buys it nothing,
            // while the per-position run ledger the merged pass maintains
            // showed up as a measurable regression (68s → 90s full corpus).
            let (ladder_run, interval_mode) = if self.config.backtest_fast {
                (true, false)
            } else if self.config.replay_scheduling {
                (
                    !self.fast_path.fast_dirty_tokens.is_empty()
                        || now_ms >= self.fast_path.fast_next_exit_deadline_ms,
                    true,
                )
            } else {
                (true, false)
            };
            for req in self.positions.check_exits_interval(
                &book_fn,
                now_ms,
                ladder_run,
                interval_mode,
                self.config.tick_schedule_ms,
                &self.fast_path.fast_dirty_tokens,
            ) {
                let Some(pos) = self
                    .positions
                    .open_positions()
                    .iter()
                    .find(|p| p.id == req.position_id)
                    .cloned()
                else {
                    continue;
                };
                if holds_settlement(&pos) {
                    if self.replay_sched() {
                        continue;
                    }
                    let is_pair_leg = self.positions.open_positions().iter().any(|other| {
                        other.id != pos.id
                            && other.account_id == pos.account_id
                            && other.condition_id == pos.condition_id
                    });
                    if is_pair_leg {
                        continue;
                    }
                }
                if req.reason == ExitReason::StopLoss {
                    let acct_exit = self
                        .config
                        .positions
                        .account_exit
                        .get(pos.account_id.as_str())
                        .unwrap_or(&self.config.positions.exit);
                    if acct_exit.stop_require_spot_flip
                        && self
                            .engine
                            .as_ref()
                            .and_then(|e| e.spot_moved_against(&pos.asset, pos.direction, now_ms))
                            == Some(false)
                    {
                        tracing::debug!(
                            position_id = %pos.id,
                            asset = %pos.asset,
                            direction = pos.direction.as_str(),
                            "conditional stop-loss withheld: spot has not flipped against position"
                        );
                        continue;
                    }
                }
                has_job.insert(pos.id.clone());
                jobs.push(ExitJob {
                    position_id: pos.id.clone(),
                    token: pos.token_id.clone(),
                    condition_id: pos.condition_id.clone(),
                    price: req.exit_price,
                    reason: req.reason,
                    use_maker: req.use_maker,
                    // The automated ladder's verdicts carry their own
                    // pricing — never a strategy-quoted limit.
                    exit_price: None,
                    internal_key: exit_intent_key("exit", &pos, &format!("{:?}", req.reason)),
                    strategy: pos.strategy.clone(),
                    asset: pos.asset.clone(),
                    direction: pos.direction.as_str().to_string(),
                    // E28 (§9.2): the automated exit spends from the position's
                    // own account.
                    account_id: pos.account_id.clone(),
                    // #464: a ladder step's tranche (None = the whole
                    // position, every no-ladder path unchanged).
                    close_shares: req.close_shares,
                });
            }
        }

        // Strategy-signal exits: the SAME intent resolution the live engine
        // cycle uses for its same-cycle submission (#963
        // `exit_jobs_from_strategy_intents`), deduped against this cycle's
        // ladder jobs through `has_job`.
        jobs.extend(self.exit_jobs_from_strategy_intents(intents, &mut has_job, now_ms));

        // E31-b residual backstop: a working exit can be outgrown by its
        // position (a late entry fill lands while the sell is resting), and
        // once the sell completes the residual has NO working sell and the
        // exit policy may stay silent (e.g. the profit target already passed).
        // Any position with a sell that filled after the position opened and
        // no live sell now gets an explicit re-close of the remainder.
        // Fast path: a holder never places a working sell on these tokens,
        // so between dirty cycles there is no residual to re-close — the
        // scan is skipped with the ladder (still runs on the non-fast path
        // and whenever any non-holder strategy is registered).
        // Issue #390 (replay scheduling): the scan's inputs move only when an
        // ORDER event lands (a sell fills, a late entry fills) or when the
        // ladder actually ran (its verdicts can place/complete sells) —
        // gating it to those ticks reproduces the every-tick scan: a quiet
        // tick re-reads the same (live sells, filled-since, open positions)
        // and would emit nothing. `fast_orders_dirty` is the #388 order-set
        // wake, maintained on both replay paths.
        let residual_scan = if self.config.backtest_fast {
            true
        } else if self.config.replay_scheduling {
            self.fast_path.fast_orders_dirty || now_ms >= self.fast_path.fast_next_exit_deadline_ms
        } else {
            true
        };
        if self.config.auto_exits_enabled && !all_hold && residual_scan {
            // Issue #464: a ladder tranche's SELL is a PARTIAL exit — while it
            // works, the position has shares left on purpose. The residual
            // backstop below re-closes exactly such remainders, so a ladder
            // book would be re-flattened wholesale one tick after every
            // step. A position whose token has a working or recently filled
            // ladder SELL stays out of this scan until the ladder's own next
            // step (or stop) takes it the rest of the way. No-ladder runs
            // never carry tranches, so their scan is untouched.
            let ladder_tranche_keys: HashSet<(AccountId, String)> = jobs
                .iter()
                .filter(|j| j.close_shares.is_some())
                .map(|j| (j.account_id.clone(), j.token.clone()))
                .collect();
            for pos in self.positions.open_positions().to_vec() {
                if !has_job.insert(pos.id.clone()) {
                    continue;
                }
                if ladder_tranche_keys.contains(&(pos.account_id.clone(), pos.token_id.clone())) {
                    continue;
                }
                let has_live_sell = self
                    .ome
                    .live_for(&pos.token_id, Side::Sell)
                    .into_iter()
                    .any(|o| o.status.is_live() && o.account_id == pos.account_id);
                if has_live_sell {
                    continue;
                }
                let closed_here = self.ome.has_filled_sell_since_for_account(
                    &pos.account_id,
                    &pos.token_id,
                    pos.entered_at_ms,
                );
                if !closed_here {
                    continue;
                }
                // #176: the residual-exit reference price needs a number. An
                // unobserved position keeps the legacy 0.01 floor so the
                // resting sell is priced somewhere sane; when a real quote
                // exists, the observed mark wins. (This is an ORDER price, not
                // a booked settlement number — no ledger value is derived.)
                let price = if pos.mark_or_zero() > Decimal::ZERO {
                    pos.mark_or_zero()
                } else {
                    Decimal::new(1, 2)
                };
                jobs.push(ExitJob {
                    position_id: pos.id.clone(),
                    token: pos.token_id.clone(),
                    condition_id: pos.condition_id.clone(),
                    price,
                    reason: ExitReason::ForceExit,
                    use_maker: false,
                    exit_price: None,
                    internal_key: exit_intent_key("exit-residual", &pos, ""),
                    strategy: pos.strategy.clone(),
                    asset: pos.asset.clone(),
                    direction: pos.direction.as_str().to_string(),
                    // E28 (§9.2): the residual re-close spends from the
                    // position's own account.
                    account_id: pos.account_id.clone(),
                    close_shares: None,
                });
            }
        }

        self.submit_exit_jobs(jobs, now_ms);
        Ok(())
    }
}
