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
        if self.policies.execution.terminates_cancel_locally() {
            // No venue decides this order: the simulated cancel IS the fact.
            self.ome.mark_terminal_with_evidence(
                id,
                OrderStatus::Cancelled,
                crate::model::TerminalEvidenceSource::SimulatedCancel,
                now_ms,
            )?;
            self.release_order_bookkeeping(&order, was_live, "cancel")?;
            self.order_amend_log
                .record(crate::orderflow_obs::OrderAmendRecord {
                    timestamp_ms: now_ms,
                    order_id: order.order_id.clone(),
                    replaced_by_order_id: None,
                    account_id: order.account_id.to_string(),
                    strategy: order.strategy.clone(),
                    token_id: order.token_id.clone(),
                    action: "cancel".to_string(),
                    old_price: order.price,
                    new_price: None,
                    reason: "simulated_cancel".to_string(),
                });
            let venue = self.execution_venue_of(order.account_id.as_str(), &order.token_id);
            self.unified_audit.record(
                now_ms,
                &venue,
                order.account_id.as_str(),
                self.unified_audit_stage(),
                crate::unified_kernel::audit_log::ExecutionAuditEvent::CancelRequested {
                    client_order_id: order.order_id.clone(),
                    venue_order_id: order.venue_order_id.clone(),
                    reason: "simulated_cancel".to_string(),
                },
            );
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
                self.order_amend_log
                    .record(crate::orderflow_obs::OrderAmendRecord {
                        timestamp_ms: now_ms,
                        order_id: order.order_id.clone(),
                        replaced_by_order_id: None,
                        account_id: order.account_id.to_string(),
                        strategy: order.strategy.clone(),
                        token_id: order.token_id.clone(),
                        action: "cancel_requested".to_string(),
                        old_price: order.price,
                        new_price: None,
                        reason: "venue_cancel_queued".to_string(),
                    });
                let venue = self.execution_venue_of(order.account_id.as_str(), &order.token_id);
                self.unified_audit.record(
                    now_ms,
                    &venue,
                    order.account_id.as_str(),
                    self.unified_audit_stage(),
                    crate::unified_kernel::audit_log::ExecutionAuditEvent::CancelRequested {
                        client_order_id: order.order_id.clone(),
                        venue_order_id: order.venue_order_id.clone(),
                        reason: "venue_cancel_queued".to_string(),
                    },
                );
                self.emit_order(id);
                Ok(())
            }
            None => {
                // The venue never acknowledged this order (or we never got the
                // ack). Nothing to cancel by id, and "no ack" is not "no order":
                // enter Probing and let the venue answer.
                self.ome.mark_place_uncertain(id, now_ms)?;
                self.ome.mark_cancel_requested(id, now_ms)?;
                self.order_amend_log
                    .record(crate::orderflow_obs::OrderAmendRecord {
                        timestamp_ms: now_ms,
                        order_id: order.order_id.clone(),
                        replaced_by_order_id: None,
                        account_id: order.account_id.to_string(),
                        strategy: order.strategy.clone(),
                        token_id: order.token_id.clone(),
                        action: "cancel_probing".to_string(),
                        old_price: order.price,
                        new_price: None,
                        reason: "unacked_place_probing".to_string(),
                    });
                let venue = self.execution_venue_of(order.account_id.as_str(), &order.token_id);
                self.unified_audit.record(
                    now_ms,
                    &venue,
                    order.account_id.as_str(),
                    self.unified_audit_stage(),
                    crate::unified_kernel::audit_log::ExecutionAuditEvent::CancelRequested {
                        client_order_id: order.order_id.clone(),
                        venue_order_id: order.venue_order_id.clone(),
                        reason: "unacked_place_probing".to_string(),
                    },
                );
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

    /// Build the unified order-flow observability snapshot (L2 queue estimates,
    /// Maker/Taker separate accounting, and cancel/amend audit trail).
    pub fn order_flow_snapshot(
        &self,
        account_id: Option<&str>,
        amend_limit: usize,
    ) -> crate::orderflow_obs::OrderFlowSnapshot {
        let mut live_orders = Vec::new();
        for o in self.ome.live_orders() {
            if let Some(acct) = account_id
                && o.account_id.as_str() != acct
            {
                continue;
            }
            let remaining = (o.size - o.filled_size).max(Decimal::ZERO);
            let queue = crate::orderflow_obs::estimate_queue_and_fill(
                self.books.get(&o.token_id),
                o.side,
                o.price,
                remaining,
            );
            live_orders.push(crate::orderflow_obs::LiveOrderFlowRow {
                order_id: o.order_id.clone(),
                account_id: o.account_id.to_string(),
                strategy: o.strategy.clone(),
                token_id: o.token_id.clone(),
                side: match o.side {
                    Side::Buy => "BUY".to_string(),
                    Side::Sell => "SELL".to_string(),
                },
                fill_policy: format!("{:?}", o.mode),
                price: o.price,
                size: o.size,
                filled_size: o.filled_size,
                status: format!("{:?}", o.status),
                submitted_at_ms: o.submitted_at_ms,
                queue,
            });
        }
        live_orders.sort_by_key(|r| std::cmp::Reverse(r.submitted_at_ms));
        let all_orders = self.ome.all();
        let scoped_orders = all_orders
            .into_iter()
            .filter(|o| account_id.is_none_or(|acct| o.account_id.as_str() == acct));
        let maker_taker = crate::orderflow_obs::summarize_maker_taker(scoped_orders);
        let recent_amends = self
            .order_amend_log
            .recent(amend_limit)
            .into_iter()
            .filter(|a| account_id.is_none_or(|acct| a.account_id == acct))
            .collect();
        crate::orderflow_obs::OrderFlowSnapshot {
            live_orders,
            maker_taker,
            total_amends_recorded: self.order_amend_log.total_recorded(),
            recent_amends,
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
    pub(crate) fn clear_pending_escalation(&mut self, id: &str) {
        self.pending_escalations.remove(id);
    }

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
        // deferred taker escalation for the final unfilled remainder using a
        // fresh book walk and risk-guard check (never a stale pre-cancel price).
        if let Some((mut req, cap)) = self.pending_escalations.remove(id) {
            let fresh = self.ome.remaining(id);
            if fresh > Decimal::ZERO {
                req.size = fresh;
                let fresh_worst = self
                    .marketable_walk(req.side, &req.token_id, fresh, cap, now_ms)
                    .map(|(_, worst)| worst);
                let Some(worst) = fresh_worst else {
                    tracing::warn!(
                        order = %id,
                        strategy = %req.strategy,
                        cap = %cap,
                        "deferred escalated leg skipped after cancel ack: live book no longer covers remainder within cap"
                    );
                    return Ok(());
                };
                req.price = worst;
                if let Err(reason) = self.escalation_guard(&req, worst) {
                    tracing::warn!(
                        order = %id,
                        strategy = %req.strategy,
                        price = %worst,
                        reason = %reason,
                        "deferred escalated leg refused by fresh risk guard after cancel ack"
                    );
                    return Ok(());
                }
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
        let account_id = self
            .core_id_for_venue(&venue_order_id)
            .and_then(|cid| self.ome.get(&cid))
            .map(|o| o.account_id.as_str().to_string())
            .unwrap_or_default();
        self.queue_venue_cancel_for_account(venue, account_id, venue_order_id)
    }

    pub(crate) fn queue_venue_cancel_for_account(
        &mut self,
        venue: String,
        account_id: String,
        venue_order_id: String,
    ) -> CoreResult<()> {
        if self
            .pending_venue_cancels
            .iter()
            .any(|(_, _, id)| id == &venue_order_id)
        {
            return Ok(());
        }
        if self.pending_venue_cancels.len() >= crate::service::MAX_PENDING_VENUE_CANCELS {
            return Err(CoreError::new(
                CoreErrorCode::Internal,
                "venue-cancel queue full",
            ));
        }
        self.pending_venue_cancels
            .push((venue, account_id, venue_order_id));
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
            .any(|(v, _, _)| v == venue || (untagged_fallback && v.is_empty()))
    }

    pub fn has_pending_venue_cancels_for_account(
        &self,
        venue: &str,
        account_id: &str,
        untagged_fallback: bool,
        legacy_all: bool,
    ) -> bool {
        self.pending_venue_cancels.iter().any(|(v, acct, _)| {
            let acct_match = acct == account_id || acct.is_empty();
            acct_match && (legacy_all || v == venue || (untagged_fallback && v.is_empty()))
        })
    }

    pub fn take_pending_venue_cancels(&mut self) -> Vec<String> {
        self.pending_cancels_len
            .store(0, std::sync::atomic::Ordering::Release);
        std::mem::take(&mut self.pending_venue_cancels)
            .into_iter()
            .map(|(_, _, id)| id)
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
        for (v, acct, id) in std::mem::take(&mut self.pending_venue_cancels) {
            if v == venue || (untagged_fallback && v.is_empty()) {
                taken.push(id);
            } else {
                rest.push((v, acct, id));
            }
        }
        self.pending_venue_cancels = rest;
        self.pending_cancels_len.store(
            self.pending_venue_cancels.len(),
            std::sync::atomic::Ordering::Release,
        );
        taken
    }

    pub fn take_pending_venue_cancels_for_account(
        &mut self,
        venue: &str,
        account_id: &str,
        untagged_fallback: bool,
        legacy_all: bool,
    ) -> Vec<String> {
        let mut taken = Vec::new();
        let mut rest = Vec::new();
        for (v, acct, id) in std::mem::take(&mut self.pending_venue_cancels) {
            let acct_match = acct == account_id || acct.is_empty();
            if acct_match && (legacy_all || v == venue || (untagged_fallback && v.is_empty())) {
                taken.push(id);
            } else {
                rest.push((v, acct, id));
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
}

mod maintenance;
