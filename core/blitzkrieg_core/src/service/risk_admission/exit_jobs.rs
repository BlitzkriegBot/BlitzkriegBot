//! The strategy-exit submission pipeline, split from `exits.rs` verbatim
//! (issue #963: the #780 file-size ratchet — pure code motion, no logic
//! edits). The intent half resolves `StrategyExitIntent`s into [`ExitJob`]s
//! and the submission half places them; `run_exit_checks` (which stays in
//! `exits.rs`, adding the policy-ladder and residual halves) and the engine
//! cycle's same-cycle submission (`submit_strategy_exits_now`, the #963 exit
//! priority fix) share BOTH halves here.

use super::exits::{
    exit_reason_from_strategy_tag, position_pnl_pct, reason_is_profit_side,
    strategy_signal_sell_bid,
};
use super::*;
use crate::position::OpenPosition;

/// A unit of closing work resolved against a concrete open position.
///
/// #963: hoisted from `run_exit_checks`'s local scope so the strategy-signal
/// half of the exit pipeline (`exit_jobs_from_strategy_intents` +
/// `submit_exit_jobs`) can also serve the engine cycle's same-cycle intent
/// submission — an exit signal born in `engine_evaluate` must not wait behind
/// the entries that same cycle places.
#[derive(Clone)]
pub(crate) struct ExitJob {
    pub(crate) position_id: String,
    pub(crate) token: String,
    pub(crate) condition_id: String,
    pub(crate) price: Decimal,
    pub(crate) reason: ExitReason,
    pub(crate) use_maker: bool,
    /// #915: the strategy's own maker-TP limit (validated against the
    /// live book in the submission loop before it is used). `None` =
    /// the kernel's own maker pricing (`maker_exit_price`).
    pub(crate) exit_price: Option<Decimal>,
    pub(crate) internal_key: String,
    pub(crate) strategy: String,
    pub(crate) asset: String,
    pub(crate) direction: String,
    /// E28 (§9.2): the account the closing SELL spends from — the
    /// position's own book, so an exit can never debit another account.
    pub(crate) account_id: AccountId,
    /// Issue #464: shares to sell (`None` = the whole sellable
    /// position, every path's historical behavior). A ladder step's
    /// tranche rides here from the `ExitRequest`.
    pub(crate) close_shares: Option<Decimal>,
    pub(crate) exit_origin: crate::engine_split::ExitOrigin,
    pub(crate) origin_reason_code: String,
}

/// Minimum remaining time before binary round expiry required before placing or
/// keeping any opposite-leg synthetic hedge BUY (`exit-hedge:`, `exit-hedge-maker:`,
/// `exit-hedge-escape:`). Inside the final 15 seconds, binary markets collapse to
/// binary extremes and opposite-leg buying risks buying worthless dust right
/// before settlement.
pub(crate) const HEDGE_EXIT_MIN_TIME_LEFT_MS: i64 = 15_000;

/// Suffix on the `exit-hedge-escape:` key of the one maker-first quote an
/// emergency-stop hedge rests before crossing as a taker. It keeps every
/// existing hedge-key gate (close-intent, kill-switch bypass, venue adapters)
/// applying to it, while the escape-maker logic ignores it.
const STOP_HEDGE_MAKER_SUFFIX: &str = ":first";

fn is_stop_hedge_maker_key(key: &str) -> bool {
    key.starts_with("exit-hedge-escape:") && key.ends_with(STOP_HEDGE_MAKER_SUFFIX)
}

/// What a maker-first stop hedge started against, kept per position so the
/// escalation checks can tell an adverse move from noise. Its presence also
/// means the position already had its one maker wait.
#[derive(Debug, Clone)]
pub(crate) struct HedgeStopMakerStart {
    pub(crate) started_ms: i64,
    /// Held leg best bid when the maker was placed.
    pub(crate) held_bid: Decimal,
    /// Opposite leg best ask when the maker was placed.
    pub(crate) opp_ask: Decimal,
}

/// Maximum limit cushion above opposite-leg `opp_vwap` allowed on a Taker
/// `exit-hedge:` BUY. Polymarket CLOB FAK/FOK BUY orders sign `makerAmount = size * limit`
/// USDC and spend up to that USDC budget when price-improved, so keeping `opp_limit`
/// tightly bounded near `opp_vwap` prevents share-count amplification.
const HEDGE_EXIT_MAX_LIMIT_OVER_VWAP: Decimal = Decimal::from_parts(5, 0, 0, false, 2);

impl Core {
    /// #963: submit strategy-signal close intents IMMEDIATELY, before this
    /// cycle's entries are placed. The live engine cycle drains exit intents
    /// from the strategies in the same call that places their entries; the
    /// deferred path (extend `strategy_exits`, consume next tick's
    /// `run_exit_checks`) let the entry win the same-cycle race every time —
    /// the exit signal waited a full maintenance interval behind the very
    /// orders it races for liquidity. Replays keep the deferred path (the
    /// #390 scheduling shape is output-pinned); merge intents stay deferred
    /// too (a pair collection is settlement work, not a liquidity race).
    pub(crate) fn submit_strategy_exits_now(
        &mut self,
        intents: Vec<crate::strategies::StrategyExitIntent>,
        now_ms: i64,
    ) {
        let (merge_intents, sell_intents): (Vec<_>, Vec<_>) =
            intents.into_iter().partition(|i| i.reason == "merge");
        self.strategy_exits.extend(merge_intents);
        let mut has_job: HashSet<String> = HashSet::new();
        let jobs = self.exit_jobs_from_strategy_intents(sell_intents, &mut has_job, now_ms);
        self.submit_exit_jobs(jobs, now_ms);
        // Immediately merge any complete UP+DOWN pair created by a same-cycle
        // synthetic hedge-exit before the next 25ms tick can re-emit a strategy
        // close intent on the original leg and tear the locked pair apart.
        self.auto_merge_hedge_exit_pairs(now_ms);
    }

    /// Resolve strategy-signal close intents into [`ExitJob`]s: the intent half
    /// of `run_exit_checks` (position resolution, the fresh-bid pricing gate,
    /// the maker-first advisory gates, reason mapping). Verbatim from the loop
    /// it replaces (pure code motion, #963).
    pub(crate) fn exit_jobs_from_strategy_intents(
        &mut self,
        intents: Vec<crate::strategies::StrategyExitIntent>,
        has_job: &mut HashSet<String>,
        now_ms: i64,
    ) -> Vec<ExitJob> {
        let mut jobs: Vec<ExitJob> = Vec::new();
        // Strategy-signal exits: resolve the token to a live position and price
        // off its latest valuation, exactly like a manual flatten. The intent's
        // OWN account is the first key (账户↔venue 解耦: two scopes can hold
        // the same token; the close must land on the intending scope's row),
        // and the job's internal key carries the account segment so two
        // accounts' exit ladders never collide in the place-cooldown/dedup
        // map. A legacy intent (no account — the pre-fanout shape) resolves
        // to `default`, the same row it always hit.
        for intent in intents {
            // #915: the strategy MAY ride its own maker-TP limit
            // (`exit_price`) on the intent. It is honoured ONLY when the same
            // maker-first gate stack accepts the close as a maker — a price
            // advisory can never convert a taker exit into a maker one.
            let strategy_exit_price = intent
                .exit_price
                .as_deref()
                .and_then(|s| Decimal::from_str_exact(s).ok());
            let intent_account = AccountId::from(intent.account_id.as_str());
            let Some(pos) = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.token_id == intent.token_id && p.account_id == intent_account)
                .cloned()
            else {
                continue;
            };
            if self.sdare_governs_position(&pos) {
                continue;
            }
            if exit_reason_from_strategy_tag(&intent.reason) == ExitReason::ThesisDeathExit
                && pos.expires_at_ms > 0
                && now_ms >= pos.expires_at_ms
            {
                continue;
            }
            if !has_job.insert(pos.id.clone()) {
                continue; // an automated/policy exit already closes it this cycle
            }
            if self.is_already_paired_hedge_exit_position(&pos) {
                tracing::debug!(
                    target: "exit",
                    position_id = %pos.id,
                    token = %pos.token_id,
                    strategy = %pos.strategy,
                    "strategy exit skipped: position is already hedge-paired awaiting auto-merge"
                );
                continue;
            }
            let strategy_close_shares = self.partial_naked_close_shares(&pos);
            // Best bid only. A missing or stale bid must not fall through to
            // the mid or to `current_price` (a display mark). The strategy
            // already judged the exit off this same bid; selling a different
            // number would book a profit nobody was offering.
            let max_book_age_sec = self.exit_config_for(&pos.account_id).max_book_age_sec;
            let Some(price) =
                strategy_signal_sell_bid(self.books.get(&pos.token_id), now_ms, max_book_age_sec)
            else {
                // 2026-11-08 pre-release find: a restored position whose book
                // never freshens re-emits this intent every engine tick, and
                // the per-tick INFO ran at hundreds of lines/second for
                // minutes (~2M lines from one boot). Log the state CHANGE:
                // once per position while the withhold holds, cleared as soon
                // as a fresh bid resolves it again.
                if self.withheld_exit_logged.insert(pos.id.clone()) {
                    tracing::info!(
                        token = %pos.token_id,
                        strategy = %pos.strategy,
                        "strategy exit withheld: no fresh best bid (will not sell the mid)"
                    );
                }
                continue;
            };
            // Fresh bid back: the next withhold for this position is news
            // again.
            self.withheld_exit_logged.remove(&pos.id);
            let tag: String = intent
                .reason
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .take(32)
                .collect();
            // #935 fix 1: the strategy's own reason is what the ledger records
            // when this close fills. Only tags that map to a real `ExitReason`
            // variant pass through; an unknown tag keeps the historic blanket
            // `StrategySignal` stamp (old files are never rewritten either
            // way, so history stays stable).
            let reason = exit_reason_from_strategy_tag(&intent.reason);
            // Anti-instant-spread-stop-loss guard: strategy-emitted `stop_loss`
            // intents must respect the account's `exit_grace_sec` (default 3s)
            // whenever the live two-sided mid has not crashed past the kernel's
            // stop_loss_pct, so a fresh maker fill is never instantaneously
            // dumped as a Taker on tick 0–2s by the initial bid-ask spread.
            // `ThesisDeathExit`, `TakeProfit`, `TimeExit`, and real crashes
            // are unaffected.
            let exit_cfg = self.exit_config_for(&pos.account_id);
            if reason == ExitReason::StopLoss {
                let grace = exit_cfg.exit_grace_sec;
                let hold_sec = (now_ms.saturating_sub(pos.entered_at_ms)) / 1_000;
                if grace > 0 && hold_sec < grace {
                    let stop_pct = if self
                        .engine
                        .as_ref()
                        .is_some_and(|e| e.strategy_holds_to_settlement(&pos.strategy))
                    {
                        exit_cfg.holder_stop_pct
                    } else {
                        exit_cfg.stop_loss_pct
                    };
                    let mid_crashed = self.books.get(&pos.token_id).is_some_and(|b| {
                        let view = crate::exit_policy::BookView::from_book(b, b.received_ms);
                        view.mid_price > Decimal::ZERO
                            && stop_pct > Decimal::ZERO
                            && crate::exit_policy::pnl_pct(view.mid_price, pos.entry_price)
                                <= -stop_pct
                    });
                    if !mid_crashed {
                        tracing::debug!(
                            token = %pos.token_id,
                            strategy = %pos.strategy,
                            hold_sec,
                            grace,
                            "strategy stop_loss withheld during exit_grace_sec window"
                        );
                        continue;
                    }
                }
            }
            // #935 fix 2: a TP-class close may rest as a maker (the advisory
            // rides the intent; the gate + the driver's own `use_maker` have
            // to agree). Stops and time outs never convert — #915's
            // counterfactual showed a resting stop does not protect a
            // crashing leg (0/2), so `use_maker` on those reasons is ignored
            // no matter what the strategy declared.
            // #939: the depth-loss half. `reason_is_profit_side` passes a
            // `trailing_stop` tag from the ROUND side of the ledger, but the
            // trailing math itself anchors nothing at entry (`gave_back`
            // constrains peak−cur only; manifest knobs like arm=0/give=500
            // fire it below the entry too) — gate on the position's own
            // holders' PnL mark instead: a close the kernel is ALREADY below
            // its entry on is a loss to be escaped, not a profit to bank.
            // Resting it above the bid would repeat #915's "stop resting,
            // 0/2 filled" (the maker-first maker never crosses a falling
            // touch until `maker_timeout_ms` escalates it), so when the
            // position is underwater the advisory degrades to the taker
            // sweep right here.
            let pnl_pct = position_pnl_pct(&pos);
            let use_maker = intent.use_maker
            && reason_is_profit_side(reason)
            && exit_cfg.strategy_exit_maker_first
            // #939 labor-core kernel PnL guard: proceeds at-or-above entry only.
            && pnl_pct >= Decimal::ZERO;
            if intent.use_maker && !use_maker {
                tracing::debug!(
                    token = %pos.token_id,
                    strategy = %pos.strategy,
                    reason = %intent.reason,
                    pnl_pct = %pnl_pct,
                    "maker-first exit advisory not applied (reason class, kernel gate, or underwater)"
                );
            }
            // #915: the intent's own price is candidate material ONLY in the
            // maker path. Taker closes always price off the fresh best bid
            // (the #180 rule — the kernel sells at what a buyer offers, never
            // at a number a strategy quoted); a `Some` price on a taker
            // conversion is advisory-only and silently unused, matching how
            // `use_maker` degrades.
            let exit_price = if use_maker { strategy_exit_price } else { None };
            jobs.push(ExitJob {
                position_id: pos.id.clone(),
                token: pos.token_id.clone(),
                condition_id: pos.condition_id.clone(),
                price,
                reason,
                use_maker,
                // #915: the strategy's own post-only limit rides the job —
                // the submission loop validates it against the live book
                // before using it.
                exit_price,
                internal_key: exit_intent_key("exit-strategy", &pos, &tag),
                strategy: pos.strategy.clone(),
                asset: pos.asset.clone(),
                direction: pos.direction.as_str().to_string(),
                // E28 (§9.2): the strategy-signal exit spends from the
                // position's own account.
                account_id: pos.account_id.clone(),
                close_shares: strategy_close_shares,
                exit_origin: crate::engine_split::ExitOrigin::AlphaStrategyExit,
                origin_reason_code: format!("alpha.exit.strategy.{tag}"),
            });
        }

        jobs
    }

    /// Submit resolved [`ExitJob`]s: the submission half of `run_exit_checks`
    /// (live-sell dedup, reject backoff, sizing, maker/taker pricing, place).
    /// Verbatim from the loop it replaces (pure code motion, #963).
    /// Cancel any resting single-leg opening BUY orders on `(account_id, token)`
    /// when an exit begins so residual partially-filled or resting Maker entries
    /// cannot refill into a position we are actively closing.
    fn cancel_resting_entry_buys_for_exit(
        &mut self,
        account_id: &AccountId,
        token: &str,
        now_ms: i64,
    ) {
        let ids: Vec<String> = self
            .ome
            .live_for(token, Side::Buy)
            .into_iter()
            .filter(|o| {
                o.status.is_live()
                    && !o.cancel_requested
                    && o.account_id == *account_id
                    && !o.strategy.starts_with("pair_")
                    && !crate::risk::is_close_intent(&o.internal_key)
            })
            .map(|o| o.order_id.clone())
            .collect();
        for id in ids {
            if let Err(e) = self.cancel(&id, now_ms) {
                tracing::debug!(
                    target: "exit",
                    order = %id,
                    token = %token,
                    error = %e.message,
                    "failed to cancel resting opening BUY on exit"
                );
            }
        }
    }

    /// Sort exit jobs by unified orchestrator priority (`P0/P1 Risk > P2/P3 Alpha`)
    /// and deduplicate competing exits for the same `position_id`, keeping the
    /// highest-priority job so an Alpha exit can never preempt a Risk exit.
    fn prioritize_exit_jobs(mut jobs: Vec<ExitJob>) -> Vec<ExitJob> {
        jobs.sort_by_key(|job| {
            crate::engine_split::classify_exit_priority(job.exit_origin, &job.origin_reason_code)
        });
        let mut seen_positions: HashSet<String> = HashSet::with_capacity(jobs.len());
        let mut out = Vec::with_capacity(jobs.len());
        for job in jobs {
            if job.position_id.is_empty() || seen_positions.insert(job.position_id.clone()) {
                out.push(job);
            }
        }
        out
    }

    pub(crate) fn submit_exit_jobs(&mut self, jobs: Vec<ExitJob>, now_ms: i64) {
        let jobs = Self::prioritize_exit_jobs(jobs);
        for job in jobs {
            self.abort_pending_entry_batches_for_token(&job.token);
            self.cancel_resting_entry_buys_for_exit(&job.account_id, &job.token, now_ms);
            // Retire any resting `exit-harvest-maker:` partial profit-harvesting
            // SELLs on this token/account before an emergency exit takes over.
            let harvest_cancel_ids: Vec<String> = self
                .ome
                .live_for(&job.token, Side::Sell)
                .into_iter()
                .filter(|o| {
                    o.status.is_live()
                        && !o.cancel_requested
                        && o.account_id == job.account_id
                        && o.internal_key.starts_with("exit-harvest-maker:")
                })
                .map(|o| o.order_id.clone())
                .collect();
            for hid in harvest_cancel_ids {
                let _ = self.cancel(&hid, now_ms);
            }
            let already_live = self
                .ome
                .live_for(&job.token, Side::Sell)
                .into_iter()
                .any(|o| o.status.is_live() && o.account_id == job.account_id);
            if already_live {
                continue;
            }
            // The venue already refused this exit a moment ago: let the
            // backoff run instead of re-POSTing every tick (the 380+-rejection
            // storm this guards against). Silent skip — the rejection was
            // already accounted for when it happened.
            if self.placement_blocked(&job.internal_key, now_ms) {
                continue;
            }
            // #464: a ladder tranche sells exactly its floor-to-grid size
            // (never more than the position still holds); `None` sells the
            // whole sellable position — every no-ladder path, unchanged.
            let size = if let Some(tranche) = job.close_shares {
                let Some(whole) = self.positions.sell_shares(&job.position_id) else {
                    continue;
                };
                tranche.min(whole)
            } else {
                let Some(size) = self.positions.sell_shares(&job.position_id) else {
                    continue;
                };
                size
            };
            let naked_cap = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.id == job.position_id && p.account_id == job.account_id)
                .and_then(|p| self.partial_naked_close_shares(p));
            let size = naked_cap.map_or(size, |cap| size.min(cap)).trunc();
            if size < Decimal::ONE {
                continue;
            }
            // #963: a maker-first exit rests as `MakerThenTaker` under the
            // exit's OWN escalation clock (`exit_maker_timeout_ms`, shipped
            // 250 ms) — it used to rest as a pure `Maker` and NEVER escalate,
            // while entries waited at most the 5 s entry default. The exit
            // the operator most wants filled had no deadline at all. A
            // negative timeout keeps the pure-maker posture (the operator's
            // off switch); `0` falls back to the entry default, the pre-#963
            // shape. Stops and every other taker sweep are unchanged.
            let mode = if job.use_maker {
                FillPolicy::MakerThenTaker
            } else {
                FillPolicy::Taker
            };
            // A FOK sell must fill in FULL at or above its limit; priced at
            // the touch it dies on the first thin tick (thin books race the
            // quote). Selling LOWER only widens the marketable range — the
            // venue still fills at the bid or better, so the slip is a floor
            // for where we agree to sell, not a price we pay.
            //
            // #496: a resting (maker) sell priced AT the bid is a crossing
            // post-only order — the venue refuses it every time, so a live TP
            // exit could never rest (the rejection storm #163 only backs off;
            // dry's close-intent exemption masked it). The resting sell goes
            // one tick ABOVE the bid, clamped to stay strictly inside the
            // ask (a price at/above the ask would cross the other side and
            // be refused too). No bid or no book: there is nothing to rest
            // against, so the job's judged price stands and the venue's own
            // refusal (or the dry book aging) reports it.
            //
            // #915: a strategy-quoted maker limit (`exit_price`) is honoured
            // only when it is post-only-safe against the LIVE book — strictly
            // above the best bid (resting, never crossing) and at or below
            // the best ask (never crossing the other side). Anything else
            // (no book, no bid,<=bid,>=ask) falls back to the kernel's own
            // maker pricing: the advisory can choose where to rest among the
            // legal grid points, it cannot widen what the kernel pays for.
            let exit_cfg = self.exit_config_for(&job.account_id);
            let stub_bid_floor = self
                .books
                .get(&job.token)
                .and_then(|b| b.best_bid())
                .filter(|b| *b >= Decimal::new(5, 2))
                .map(|best_bid| {
                    let max_drop = (exit_cfg.max_bid_wick_pct / Decimal::ONE_HUNDRED)
                        .clamp(Decimal::new(15, 2), Decimal::new(50, 2));
                    (best_bid * (Decimal::ONE - max_drop))
                        .max(Decimal::new(5, 2))
                        .round_dp(2)
                })
                .unwrap_or_else(|| Decimal::new(1, 2));
            let mut walked_bid_px: Option<Decimal> = None;
            let mut direct_sell_size = size;
            let price = if mode == FillPolicy::Taker {
                let effective_slip_ticks = if matches!(
                    job.reason,
                    ExitReason::ThesisDeathExit | ExitReason::StopLoss | ExitReason::ForceExit
                ) {
                    self.config.exit_taker_slip_ticks.max(3)
                } else {
                    self.config.exit_taker_slip_ticks
                };
                let base = marketable_exit_price(job.price, effective_slip_ticks);
                let is_ev_salvage = job.internal_key.starts_with("exit-ev:");
                if !is_ev_salvage
                    && matches!(
                        job.reason,
                        ExitReason::ThesisDeathExit | ExitReason::StopLoss | ExitReason::ForceExit
                    )
                {
                    // Unified liquidity-aware partial exit (identical across Dry
                    // and Live): walk the bid book above `stub_bid_floor` to cover
                    // `size`; when available depth is thinner than `size`, downsize
                    // the protective SELL to the integer executable depth instead
                    // of rejecting the entire exit request.
                    if let Some((_, worst)) =
                        self.marketable_walk(Side::Sell, &job.token, size, stub_bid_floor, now_ms)
                    {
                        walked_bid_px = Some(worst);
                        marketable_exit_price(worst, effective_slip_ticks)
                            .max(stub_bid_floor)
                            .min(base)
                    } else if let Some((_, worst, partial_size)) = self.marketable_walk_up_to(
                        Side::Sell,
                        &job.token,
                        size,
                        Decimal::ONE,
                        stub_bid_floor,
                        now_ms,
                    ) {
                        direct_sell_size = partial_size;
                        walked_bid_px = Some(worst);
                        marketable_exit_price(worst, effective_slip_ticks)
                            .max(stub_bid_floor)
                            .min(base)
                    } else if let Some(lowest_safe_bid) = self.books.get(&job.token).and_then(|b| {
                        b.bids
                            .iter()
                            .filter(|(p, s)| *p >= stub_bid_floor && *s > Decimal::ZERO)
                            .map(|(p, _)| *p)
                            .min()
                    }) {
                        walked_bid_px = Some(lowest_safe_bid);
                        marketable_exit_price(lowest_safe_bid, effective_slip_ticks)
                            .max(stub_bid_floor)
                            .min(base)
                    } else {
                        base.max(stub_bid_floor)
                    }
                } else {
                    base
                }
            } else {
                match job.exit_price {
                    Some(quoted) => {
                        // #915: live book only. A quote is post-only-safe
                        // when it rests STRICTLY above the best bid (never
                        // crossing) at or under a LIVE best ask (never
                        // crossing the other side) — otherwise the kernel's
                        // own maker pricing takes over. The 0.99 / 0.01
                        // clamp is the same cell the path's other legs use.
                        let safe = self
                            .books
                            .get(&job.token)
                            .map(|b| {
                                b.best_bid()
                                    .zip(b.best_ask().filter(|a| *a > Decimal::ZERO))
                                    .is_some_and(|(bid, ask)| quoted > bid && quoted <= ask)
                            })
                            .unwrap_or(false);
                        let price = if safe {
                            quoted
                        } else {
                            tracing::debug!(
                                token = %job.token,
                                quoted = %quoted,
                                "strategy maker-TP limit not post-only-safe — kernel pricing takes over"
                            );
                            self.maker_exit_price(&job.token, job.price)
                        };
                        price.min(Decimal::new(99, 2)).max(Decimal::new(1, 2))
                    }
                    None => self.maker_exit_price(&job.token, job.price),
                }
            };
            // Protect `thesis_death_exit` against single-tick liquidity air
            // pockets: check both top-of-book `job.price` and the walked
            // resting bid level (before slip-tick cushion) against the live mid.
            if job.reason == ExitReason::ThesisDeathExit
                && let Some(book) = self.books.get(&job.token)
            {
                let view = crate::exit_policy::BookView::from_book(book, book.received_ms);
                let threshold = exit_cfg.max_bid_wick_pct;
                let check_px = match walked_bid_px {
                    Some(w) if w > Decimal::ZERO => job.price.min(w),
                    _ => job.price,
                };
                if view.mid_price > Decimal::ZERO
                    && check_px > Decimal::ZERO
                    && check_px < view.mid_price
                {
                    let wick_pct =
                        (view.mid_price - check_px) / view.mid_price * Decimal::ONE_HUNDRED;
                    if wick_pct > threshold {
                        let entry_price = self
                            .positions
                            .open_positions()
                            .iter()
                            .find(|p| p.id == job.position_id)
                            .map(|p| p.entry_price)
                            .unwrap_or(Decimal::ZERO);
                        let stop_pct = if self
                            .engine
                            .as_ref()
                            .is_some_and(|e| e.strategy_holds_to_settlement(&job.strategy))
                        {
                            exit_cfg.holder_stop_pct
                        } else {
                            exit_cfg.stop_loss_pct
                        };
                        let mid_confirmed_crash = entry_price > Decimal::ZERO
                            && stop_pct > Decimal::ZERO
                            && view.mid_price < entry_price
                            && ((entry_price - view.mid_price) / entry_price
                                * Decimal::ONE_HUNDRED)
                                >= stop_pct;
                        let repeat_ms = self
                            .config
                            .positions
                            .stop_suppression_repeat_sec
                            .max(1)
                            .saturating_mul(1_000);
                        let should_warn = self
                            .thesis_wick_warned_at
                            .get(&job.position_id)
                            .is_none_or(|last| now_ms.saturating_sub(*last) >= repeat_ms);
                        if should_warn {
                            self.thesis_wick_warned_at
                                .insert(job.position_id.clone(), now_ms);
                            self.thesis_wick_warn_count += 1;
                            tracing::warn!(
                                target: "exit",
                                position_id = %job.position_id,
                                token = %job.token,
                                strategy = %job.strategy,
                                bid = %job.price,
                                mid = %view.mid_price,
                                wick_pct = %wick_pct.round_dp(2),
                                threshold_pct = %threshold,
                                mid_confirmed_crash,
                                "thesis_death_exit dislocated bid detected"
                            );
                        }
                        if !mid_confirmed_crash {
                            continue;
                        }
                    }
                }
            }
            // Smart Synthetic Hedge Exit ("用对冲来止损"): when enabled, first
            // retire any resting 0%-fee profit-side `exit-hedge-maker:` BUY on
            // the partner token (freeing its cash reservation and avoiding
            // double-fills), then compare direct SELL on the held leg's bid
            // book against Taker BUYing the opposite binary leg to lock `$1.00`
            // settlement. If a live Taker `exit-hedge:` BUY is already in
            // flight for this position's partner token, wait for it instead of
            // double-selling.
            if exit_cfg.hedge_exit_enabled {
                if self
                    .positions
                    .open_positions()
                    .iter()
                    .find(|p| p.id == job.position_id && p.account_id == job.account_id)
                    .is_some_and(|p| self.is_already_paired_hedge_exit_position(p))
                {
                    tracing::debug!(
                        target: "exit",
                        position_id = %job.position_id,
                        token = %job.token,
                        reason = ?job.reason,
                        "submit_exit_jobs skipped direct SELL: position is already hedge-paired awaiting auto-merge"
                    );
                    continue;
                }
                if self.has_live_hedge_exit_buy(&job) {
                    continue;
                }
                if self.has_live_stop_hedge_maker(&job) {
                    let why = match self.hedge_stop_maker_started.get(&job.position_id) {
                        Some(start) => {
                            self.stop_hedge_maker_escalation(&job, start, &exit_cfg, now_ms)
                        }
                        None => Some("no_start_record"),
                    };
                    let Some(why) = why else { continue };
                    tracing::info!(
                        target: "exit",
                        position_id = %job.position_id,
                        reason = ?job.reason,
                        escalate_because = why,
                        waited_ms = self
                            .hedge_stop_maker_started
                            .get(&job.position_id)
                            .map_or(0, |s| now_ms.saturating_sub(s.started_ms)),
                        "stop hedge maker wait ended: crossing as taker"
                    );
                    if self.cancel_resting_hedge_exit_makers_for_job(&job, now_ms) {
                        continue;
                    }
                }
                let has_escape_maker = self.has_live_hedge_escape_maker(&job);
                if has_escape_maker {
                    // A passive `exit-hedge-escape:` maker is resting because
                    // the direct bid book was hollow and Taker hedging exceeded
                    // the combined-cost cap. Do NOT let it permanently silence
                    // urgent stops: if either a Taker hedge or a healthy direct
                    // bid walk is now available, cancel the passive escape and
                    // escalate; otherwise keep it resting rather than dumping
                    // into a hollow book.
                    let can_taker_hedge = self
                        .try_build_hedge_exit_order(&job, size, now_ms)
                        .is_some();
                    let direct_bid_healthy = self
                        .marketable_walk(Side::Sell, &job.token, size, stub_bid_floor, now_ms)
                        .is_some();
                    if !can_taker_hedge && !direct_bid_healthy {
                        continue;
                    }
                    if self.cancel_resting_hedge_exit_makers_for_job(&job, now_ms) {
                        continue;
                    }
                } else if self.cancel_resting_hedge_exit_makers_for_job(&job, now_ms) {
                    continue;
                }
                if let Some(hedge_order) = self.try_build_hedge_exit_order(&job, size, now_ms) {
                    if let Some((maker, start)) =
                        self.try_build_stop_hedge_maker(&job, &hedge_order, &exit_cfg, now_ms)
                    {
                        match self.place(maker, -1, now_ms) {
                            Ok(_) => {
                                tracing::info!(
                                    target: "exit",
                                    position_id = %job.position_id,
                                    reason = ?job.reason,
                                    held_bid = %start.held_bid,
                                    opp_ask = %start.opp_ask,
                                    "stop hedge maker rested before crossing"
                                );
                                self.hedge_stop_maker_started
                                    .insert(job.position_id.clone(), start);
                                continue;
                            }
                            Err(e) => tracing::debug!(
                                target: "exit",
                                position_id = %job.position_id,
                                error = %e.message,
                                "stop hedge maker refused: crossing as taker"
                            ),
                        }
                    }
                    if let Err(e) = self.place(hedge_order, 0, now_ms) {
                        self.emit_error(e);
                    } else {
                        continue;
                    }
                } else if let Some(escape_order) =
                    self.try_build_hedge_maker_escape_order(&job, size, now_ms)
                {
                    if let Err(e) = self.place(escape_order, -1, now_ms) {
                        self.emit_error(e);
                    } else {
                        continue;
                    }
                }
            } else {
                // Even if toggled off mid-position, cancel any leftover
                // resting `exit-hedge-maker:` order before executing a direct
                // SELL so no orphaned opposite-leg buy fills afterwards.
                let _ = self.cancel_resting_hedge_exit_makers_for_job(&job, now_ms);
            }
            // Depth-aware batched scale-out for large direct SELLs: when the
            // remaining exit size exceeds 45% of live bid depth above
            // `stub_bid_floor`, cap this tick's direct SELL batch so large
            // positions unload progressively without sweeping a thin bid book
            // in one catastrophic impact candle.
            let is_atomic_arb_or_pair = job.strategy == "cross_venue_arb"
                || job.strategy.starts_with("pair_")
                || crate::position::is_hedge_strategy(&job.strategy)
                || self
                    .engine
                    .as_ref()
                    .is_some_and(|e| e.strategy_atomic_batch(&job.strategy));
            if crate::exit_policy::tiered_scale_exec_enabled()
                && !is_atomic_arb_or_pair
                && direct_sell_size >= crate::exit_policy::EXIT_BATCH_MIN_SHARES
                && let Some(book) = self.books.get(&job.token)
            {
                let avail_bid_depth: Decimal = book
                    .bids
                    .iter()
                    .filter(|(p, s)| *p >= stub_bid_floor && *s > Decimal::ZERO)
                    .map(|(_, s)| *s)
                    .sum();
                let min_shares = self
                    .config
                    .account_min_shares
                    .get(job.account_id.as_str())
                    .copied()
                    .unwrap_or(self.config.min_shares)
                    .max(Decimal::from(5));
                let batched = crate::exit_policy::plan_exit_sell_batch(
                    direct_sell_size,
                    price,
                    avail_bid_depth,
                    min_shares,
                );
                if batched < direct_sell_size {
                    tracing::info!(
                        target: "exit",
                        position_id = %job.position_id,
                        token = %job.token,
                        requested_shares = %direct_sell_size,
                        batch_shares = %batched,
                        avail_bid_depth = %avail_bid_depth,
                        "depth-aware batched scale-out capped direct SELL slice"
                    );
                    direct_sell_size = batched;
                }
            }
            // Skip direct Taker SELL into a sub-penny / empty live bid book so
            // we do not spam `no_bid_liquidity_at_limit` rejections.
            if mode == FillPolicy::Taker
                && self
                    .books
                    .get(&job.token)
                    .and_then(|b| b.best_bid())
                    .is_some_and(|b| b < Decimal::new(1, 2))
            {
                tracing::debug!(
                    target: "exit",
                    position_id = %job.position_id,
                    token = %job.token,
                    strategy = %job.strategy,
                    "direct taker sell skipped: live best bid below $0.01 floor"
                );
                continue;
            }
            let exit_maker_timeout_ms = exit_cfg.exit_maker_timeout_ms;
            let audit_intent_id = job.internal_key.clone();
            let audit_pos_id = job.position_id.clone();
            let audit_account_id = job.account_id.as_str().to_string();
            let audit_token = job.token.clone();
            let audit_reason = format!("{:?}", job.reason);
            let audit_observed_px = self
                .books
                .get(&job.token)
                .and_then(|b| b.best_bid())
                .unwrap_or(job.price);
            let audit_exec_depth = self
                .books
                .get(&job.token)
                .map(|b| b.marketable_depth(Side::Sell, price))
                .unwrap_or(Decimal::ZERO);
            let audit_venue = self.execution_venue_of(job.account_id.as_str(), &job.token);
            let audit_exit_origin = job.exit_origin;
            let audit_origin_reason_code = job.origin_reason_code.clone();
            let order = OrderRequest {
                token_id: job.token.clone(),
                condition_id: job.condition_id,
                side: Side::Sell,
                mode,
                price,
                size: direct_sell_size,
                internal_key: job.internal_key,
                strategy: job.strategy,
                asset: job.asset,
                direction: job.direction,
                round_slot: 0,
                // E28 (§9.2): the closing SELL spends from the position's own
                // account (carried on the job from the position).
                account_id: job.account_id,
            };
            // Record the intended exit reason so a full sell fill closes with it
            // (bounded and cleaned up by the close: issue #190).
            self.note_exit_reason(&job.token, job.reason);
            // #963: the exit's own maker→taker clock rides here — a taker
            // job ignores it (nothing to escalate), a maker job arms its
            // escalation at `exit_maker_timeout_ms` instead of resting
            // forever.
            match self.place(order, exit_maker_timeout_ms, now_ms) {
                Ok((oid, _)) => {
                    if audit_intent_id.starts_with("exit-sdare:") {
                        self.sdare_note_exit_submitted(&audit_account_id);
                    }
                    self.exit_audit
                        .record(crate::unified_kernel::exit_audit::ExitAuditRecord {
                        exit_intent_id: audit_intent_id,
                        position_id: audit_pos_id,
                        account_id: audit_account_id,
                        venue_id: audit_venue,
                        instrument_id: audit_token,
                        event_kind:
                            crate::unified_kernel::exit_audit::ExitAuditEventKind::OrderSubmitted,
                        event_ts_ms: now_ms,
                        trigger_reason: audit_reason,
                        trigger_timestamp: now_ms,
                        observed_price: audit_observed_px,
                        requested_quantity: size,
                        executable_depth: audit_exec_depth,
                        submitted_quantity: direct_sell_size,
                        filled_quantity: Decimal::ZERO,
                        remaining_quantity: size,
                        average_fill_price: None,
                        rejection_reason: None,
                        escalation_count: 0,
                        execution_latency: Some(0),
                        realized_slippage: None,
                        terminal_status:
                            crate::unified_kernel::exit_audit::ExitTerminalStatus::InProgress,
                        client_order_id: Some(oid),
                        venue_order_id: None,
                        trade_id: None,
                        decision_id: None,
                        audit_correlation_id: None,
                        decision_priority: None,
                        exit_risk_state: None,
                        exit_origin: Some(audit_exit_origin),
                        origin_reason_code: Some(audit_origin_reason_code),
                    });
                }
                Err(e) => {
                    if audit_intent_id.starts_with("exit-sdare:") {
                        self.sdare_note_exit_reject(
                            &audit_account_id,
                            &audit_token,
                            &e.message,
                            now_ms,
                        );
                    }
                    self.exit_audit
                        .record(crate::unified_kernel::exit_audit::ExitAuditRecord {
                            exit_intent_id: audit_intent_id,
                            position_id: audit_pos_id,
                            account_id: audit_account_id,
                            venue_id: audit_venue,
                            instrument_id: audit_token,
                            event_kind:
                                crate::unified_kernel::exit_audit::ExitAuditEventKind::OrderRejected,
                            event_ts_ms: now_ms,
                            trigger_reason: audit_reason,
                            trigger_timestamp: now_ms,
                            observed_price: audit_observed_px,
                            requested_quantity: size,
                            executable_depth: audit_exec_depth,
                            submitted_quantity: direct_sell_size,
                            filled_quantity: Decimal::ZERO,
                            remaining_quantity: size,
                            average_fill_price: None,
                            rejection_reason: Some(e.message.clone()),
                            escalation_count: 0,
                            execution_latency: Some(0),
                            realized_slippage: None,
                            terminal_status:
                                crate::unified_kernel::exit_audit::ExitTerminalStatus::Failed,
                            client_order_id: None,
                            venue_order_id: None,
                            trade_id: None,
                            decision_id: None,
                            audit_correlation_id: None,
                            decision_priority: None,
                            exit_risk_state: None,
                            exit_origin: Some(audit_exit_origin),
                            origin_reason_code: Some(audit_origin_reason_code),
                        });
                    self.emit_error(e);
                }
            }
        }
    }

    /// Total shares currently open on the opposite binary leg for the same
    /// `(account_id, condition_id)`.
    pub(super) fn opposite_leg_shares_for_position(&self, pos: &OpenPosition) -> Decimal {
        if pos.condition_id.is_empty() {
            return Decimal::ZERO;
        }
        let partner_token = self.resolve_partner_token_for_position(pos);
        self.positions
            .open_positions()
            .iter()
            .filter(|other| {
                other.id != pos.id
                    && other.account_id == pos.account_id
                    && other.condition_id == pos.condition_id
                    && other.shares > Decimal::ZERO
                    && (other.direction != pos.direction
                        || partner_token
                            .as_deref()
                            .is_some_and(|tok| other.token_id == tok))
            })
            .map(|other| other.shares)
            .sum()
    }

    /// Uncovered (naked) shares remaining on `pos` after subtracting any open
    /// opposite-leg shares on the same `(account_id, condition_id)`.
    pub(super) fn naked_shares_for_position(&self, pos: &OpenPosition) -> Decimal {
        let opp = self.opposite_leg_shares_for_position(pos);
        (pos.shares - opp).max(Decimal::ZERO)
    }

    /// When a non-hedge, non-`pair_` directional position has a PARTIAL
    /// opposite-leg fill (`0 < opp_shares < pos.shares`) leaving at least 1
    /// full uncovered share, returns `Some(naked_shares.trunc())` so protective
    /// exits close strictly the uncovered remainder without disturbing the
    /// already-paired complete set. Returns `None` when no opposite leg exists.
    pub(crate) fn partial_naked_close_shares(&self, pos: &OpenPosition) -> Option<Decimal> {
        if pos.condition_id.is_empty()
            || crate::position::is_hedge_strategy(&pos.strategy)
            || pos.strategy.starts_with("pair_")
        {
            return None;
        }
        let opp = self.opposite_leg_shares_for_position(pos);
        if opp <= Decimal::ZERO {
            return None;
        }
        Some((pos.shares - opp).max(Decimal::ZERO).trunc())
    }

    /// True when a non-hedge, non-`pair_` open position under an account with
    /// `hedge_exit_enabled == true` is FULLY covered by open opposite-direction
    /// shares on the same `(account_id, condition_id)` (`naked < 1` share)
    /// awaiting `auto_merge_hedge_exit_pairs`. Partial opposite fills leave
    /// `naked >= 1` and MUST remain eligible for protective exits on the
    /// uncovered remainder.
    pub(crate) fn is_already_paired_hedge_exit_position(&self, pos: &OpenPosition) -> bool {
        if pos.condition_id.is_empty()
            || crate::position::is_hedge_strategy(&pos.strategy)
            || pos.strategy.starts_with("pair_")
        {
            return false;
        }
        if !self.exit_config_for(&pos.account_id).hedge_exit_enabled {
            return false;
        }
        let opp = self.opposite_leg_shares_for_position(pos);
        opp > Decimal::ZERO && (pos.shares - opp).max(Decimal::ZERO).trunc() < Decimal::ONE
    }

    /// Resolve the opposite binary token ID for an open position (preferring
    /// `pos.partner_token_id`, falling back to the engine's live market pair).
    pub(crate) fn resolve_partner_token_for_position(&self, pos: &OpenPosition) -> Option<String> {
        if !pos.partner_token_id.is_empty() && pos.partner_token_id != pos.token_id {
            return Some(pos.partner_token_id.clone());
        }
        self.engine
            .as_ref()
            .and_then(|e| e.market_for_token(&pos.token_id))
            .and_then(|m| {
                let opp = if m.up_token_id == pos.token_id {
                    &m.down_token_id
                } else if m.down_token_id == pos.token_id {
                    &m.up_token_id
                } else {
                    return None;
                };
                (!opp.is_empty() && *opp != pos.token_id).then(|| opp.clone())
            })
    }

    /// True when an active Taker `exit-hedge:` BUY order is already in flight
    /// on this position's opposite binary leg for the same account. Resting
    /// passive `exit-hedge-maker:` and `exit-hedge-escape:` orders do NOT
    /// unconditionally block escalation.
    fn has_live_hedge_exit_buy(&self, job: &ExitJob) -> bool {
        let Some(pos) = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.id == job.position_id)
        else {
            return false;
        };
        let Some(partner_token) = self.resolve_partner_token_for_position(pos) else {
            return false;
        };
        self.ome
            .live_for(&partner_token, Side::Buy)
            .into_iter()
            .any(|o| {
                o.status.is_live()
                    && !o.cancel_requested
                    && o.account_id == job.account_id
                    && o.internal_key.starts_with("exit-hedge:")
            })
    }

    /// True when a passive `exit-hedge-escape:` Maker BUY order is resting on
    /// this position's opposite binary leg.
    fn has_live_hedge_escape_maker(&self, job: &ExitJob) -> bool {
        let Some(pos) = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.id == job.position_id)
        else {
            return false;
        };
        let Some(partner_token) = self.resolve_partner_token_for_position(pos) else {
            return false;
        };
        self.ome
            .live_for(&partner_token, Side::Buy)
            .into_iter()
            .any(|o| {
                o.status.is_live()
                    && !o.cancel_requested
                    && o.account_id == job.account_id
                    && o.internal_key.starts_with("exit-hedge-escape:")
                    && !is_stop_hedge_maker_key(&o.internal_key)
            })
    }

    /// True when this position's maker-first stop-hedge quote is resting on
    /// the opposite leg.
    fn has_live_stop_hedge_maker(&self, job: &ExitJob) -> bool {
        let Some(pos) = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.id == job.position_id)
        else {
            return false;
        };
        let Some(partner_token) = self.resolve_partner_token_for_position(pos) else {
            return false;
        };
        self.ome
            .live_for(&partner_token, Side::Buy)
            .into_iter()
            .any(|o| {
                o.status.is_live()
                    && !o.cancel_requested
                    && o.account_id == job.account_id
                    && is_stop_hedge_maker_key(&o.internal_key)
            })
    }

    /// Why a resting maker-first stop hedge must cross as a taker NOW, or
    /// `None` to keep waiting. A stop must not be delayed by its own maker, so
    /// any one of these ends the wait: the configured timeout, an adverse move
    /// (held bid down / opposite ask up by `hedge_stop_maker_adverse` since the
    /// quote was placed; the stop line is being crossed further and the quote
    /// is being left behind), the round closing in on the no-hedge window
    /// (`HEDGE_EXIT_MIN_TIME_LEFT_MS` plus one timeout), or a book we can no
    /// longer read.
    fn stop_hedge_maker_escalation(
        &self,
        job: &ExitJob,
        start: &HedgeStopMakerStart,
        cfg: &crate::exit_policy::ExitConfig,
        now_ms: i64,
    ) -> Option<&'static str> {
        let timeout = cfg.hedge_stop_maker_timeout_ms;
        let adverse = cfg.hedge_stop_maker_adverse;
        if timeout <= 0 || adverse <= Decimal::ZERO {
            return Some("disabled");
        }
        if now_ms.saturating_sub(start.started_ms) >= timeout {
            return Some("timeout");
        }
        let Some(pos) = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.id == job.position_id && p.account_id == job.account_id)
        else {
            return Some("position_gone");
        };
        if pos.expires_at_ms > 0
            && pos.expires_at_ms.saturating_sub(now_ms) < HEDGE_EXIT_MIN_TIME_LEFT_MS + timeout
        {
            return Some("near_expiry");
        }
        let Some(held_bid) = self.books.get(&job.token).and_then(|b| b.best_bid()) else {
            return Some("held_book_gone");
        };
        if start.held_bid - held_bid >= adverse {
            return Some("held_bid_adverse");
        }
        let Some(opp_ask) = self
            .resolve_partner_token_for_position(pos)
            .and_then(|t| self.books.get(&t).and_then(|b| b.best_ask()))
        else {
            return Some("opp_book_gone");
        };
        if opp_ask - start.opp_ask >= adverse {
            return Some("opp_ask_adverse");
        }
        None
    }

    /// Maker-first variant of an emergency-stop hedge BUY that
    /// [`Self::try_build_hedge_exit_order`] already approved as a taker: the
    /// same opposite leg and size, rested post-only just inside the spread at
    /// 0% fee. Declines (taker goes ahead unchanged) when the feature is off,
    /// the reason is not an emergency stop, this position already had its
    /// wait, the round is too close to expiry for a wait, the held bid is
    /// hollow (flash dump: no time to queue), the opposite book has no
    /// two-sided quote, or `entry + maker price >= 1.00` (a loss-locking pair
    /// is never rested for; only the taker path's own edge test may take it).
    fn try_build_stop_hedge_maker(
        &self,
        job: &ExitJob,
        taker: &OrderRequest,
        cfg: &crate::exit_policy::ExitConfig,
        now_ms: i64,
    ) -> Option<(OrderRequest, HedgeStopMakerStart)> {
        if !matches!(
            job.reason,
            ExitReason::StopLoss
                | ExitReason::ThesisDeathExit
                | ExitReason::ForceExit
                | ExitReason::BreakevenLock
        ) || cfg.hedge_stop_maker_timeout_ms <= 0
            || cfg.hedge_stop_maker_adverse <= Decimal::ZERO
            || self.hedge_stop_maker_started.contains_key(&job.position_id)
        {
            return None;
        }
        let pos = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.id == job.position_id && p.account_id == job.account_id)?;
        if pos.expires_at_ms > 0
            && pos.expires_at_ms.saturating_sub(now_ms)
                < HEDGE_EXIT_MIN_TIME_LEFT_MS + 2 * cfg.hedge_stop_maker_timeout_ms
        {
            return None;
        }
        let held_book = self.books.get(&job.token)?;
        let held_bid = held_book.best_bid()?;
        held_book.sell_sweep_vwap(taker.size)?;
        let opp_book = self.books.get(&taker.token_id)?;
        let (opp_bid, opp_ask) = (opp_book.best_bid()?, opp_book.best_ask()?);
        let tick = Decimal::new(1, 2);
        let px = (opp_bid + tick).min(opp_ask - tick).round_dp(2);
        if px < Decimal::new(3, 2) || px < opp_bid || pos.entry_price + px >= Decimal::ONE {
            return None;
        }
        if self.accounts.ledger_of(&job.account_id).ok()?.available() < px * taker.size {
            return None;
        }
        let mut req = taker.clone();
        req.mode = FillPolicy::Maker;
        req.price = px;
        req.internal_key = format!(
            "exit-hedge-escape:{}:{}:{:?}{}",
            job.account_id.as_str(),
            job.token,
            job.reason,
            STOP_HEDGE_MAKER_SUFFIX
        );
        if self.placement_blocked(&req.internal_key, now_ms) {
            return None;
        }
        Some((
            req,
            HedgeStopMakerStart {
                started_ms: now_ms,
                held_bid,
                opp_ask,
            },
        ))
    }

    /// Cancel any resting `exit-hedge-maker:` BUY orders on `partner_token` for
    /// `job.account_id`. Returns `true` if any cancelled order is still awaiting
    /// venue cancel confirmation (`!is_terminal()`, live mode), signaling the
    /// caller to defer the replacement Taker order to the next tick so we never
    /// double-fill.
    fn cancel_resting_hedge_exit_makers_for_job(&mut self, job: &ExitJob, now_ms: i64) -> bool {
        let Some(pos) = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.id == job.position_id)
            .cloned()
        else {
            return false;
        };
        let Some(partner_token) = self.resolve_partner_token_for_position(&pos) else {
            return false;
        };
        let maker_ids: Vec<String> = self
            .ome
            .live_for(&partner_token, Side::Buy)
            .into_iter()
            .filter(|o| {
                o.status.is_live()
                    && o.account_id == job.account_id
                    && (o.internal_key.starts_with("exit-hedge-maker:")
                        || o.internal_key.starts_with("exit-hedge-escape:"))
            })
            .map(|o| o.order_id.clone())
            .collect();
        let mut waiting_ack = false;
        for id in maker_ids {
            let already_cancelling = self.ome.get(&id).is_some_and(|o| o.cancel_requested);
            if !already_cancelling && let Err(e) = self.cancel(&id, now_ms) {
                tracing::debug!(
                    target: "exit",
                    order = %id,
                    error = %e.message,
                    "failed to cancel resting exit-hedge-maker before escalation"
                );
            }
            if self.ome.get(&id).is_some_and(|o| !o.status.is_terminal()) {
                waiting_ack = true;
            }
        }
        waiting_ack
    }

    /// Build a synthetic hedge-exit BUY order on the opposite binary leg when
    /// `hedge_exit_enabled` is on and buying the opposite leg locks at least as
    /// much net value as direct selling (or held-leg bids are hollow), with
    /// sufficient free cash in the position's account.
    pub(crate) fn try_build_hedge_exit_order(
        &self,
        job: &ExitJob,
        size: Decimal,
        now_ms: i64,
    ) -> Option<OrderRequest> {
        if size <= Decimal::ZERO {
            return None;
        }
        let pos = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.id == job.position_id && p.account_id == job.account_id)?
            .clone();
        if pos.expires_at_ms > 0
            && pos.expires_at_ms.saturating_sub(now_ms) < HEDGE_EXIT_MIN_TIME_LEFT_MS
        {
            return None;
        }
        let size = size.min(pos.shares.trunc());
        if size <= Decimal::ZERO {
            return None;
        }
        if pos.condition_id.is_empty()
            || crate::position::is_hedge_strategy(&pos.strategy)
            || pos.strategy.starts_with("pair_")
        {
            return None;
        }
        let partner_token = self.resolve_partner_token_for_position(&pos)?;
        // Never double-hedge shares already covered by an open opposite leg;
        // if a partial opposite fill left uncovered naked shares, hedge strictly
        // up to the naked remainder.
        let naked = self.naked_shares_for_position(&pos).trunc();
        if naked < Decimal::ONE {
            return None;
        }
        let size = size.min(naked);
        if size < Decimal::ONE {
            return None;
        }
        // Skip if a live non-cancelling BUY already exists on the opposite leg.
        if self
            .ome
            .live_for(&partner_token, Side::Buy)
            .into_iter()
            .any(|o| o.status.is_live() && !o.cancel_requested && o.account_id == job.account_id)
        {
            return None;
        }
        let hedge_key = format!(
            "exit-hedge:{}:{}:{:?}",
            job.account_id.as_str(),
            job.token,
            job.reason
        );
        if self.placement_blocked(&hedge_key, now_ms) {
            return None;
        }
        let exit_cfg = self.exit_config_for(&job.account_id);
        let opp_book = self.books.get(&partner_token)?;
        if exit_cfg.max_book_age_sec > 0
            && opp_book.received_ms > 0
            && now_ms.saturating_sub(opp_book.received_ms) > exit_cfg.max_book_age_sec * 1_000
        {
            return None;
        }
        let (opp_vwap, opp_worst_ask) =
            opp_book.walk_marketable(Side::Buy, Decimal::new(99, 2), size)?;
        if opp_worst_ask <= Decimal::ZERO || opp_worst_ask >= Decimal::ONE {
            return None;
        }
        if opp_vwap < crate::risk::MIN_BUY_PRICE_FLOOR
            || opp_worst_ask < crate::risk::MIN_BUY_PRICE_FLOOR
        {
            return None;
        }
        let opp_best_ask = opp_book.best_ask().unwrap_or(opp_vwap);
        let opp_impact = (opp_vwap - opp_best_ask).max(Decimal::ZERO);
        if opp_impact > crate::exit_policy::DEFAULT_HEDGE_EXIT_MAX_OPP_IMPACT {
            tracing::debug!(
                target: "exit",
                position_id = %job.position_id,
                partner_token = %partner_token,
                opp_best_ask = %opp_best_ask,
                opp_vwap = %opp_vwap.round_dp(4),
                opp_impact = %opp_impact.round_dp(4),
                cap = %crate::exit_policy::DEFAULT_HEDGE_EXIT_MAX_OPP_IMPACT,
                "hedge-exit taker rejected: opposite-leg sweep impact exceeds cap"
            );
            return None;
        }
        let is_emergency_stop = matches!(
            job.reason,
            ExitReason::StopLoss | ExitReason::ThesisDeathExit | ExitReason::ForceExit
        );
        let is_profit_lock = matches!(
            job.reason,
            ExitReason::TrailingStop | ExitReason::BreakevenLock | ExitReason::RatchetFloor
        );
        let fees = crate::exit_policy::fee_schedule();
        let hedge_fee = fees.fee_per_share(opp_vwap);
        let hedge_net = Decimal::ONE - opp_vwap - hedge_fee;
        if hedge_net <= Decimal::ZERO {
            return None;
        }
        // Compare against actual L2 direct-sell net proceeds on the held leg.
        // If held-leg bid depth cannot even cover `size` (`None`), the bid book
        // is hollow (flash-dump scenario) and synthetic hedge wins immediately.
        let sell_net = self
            .books
            .get(&job.token)
            .and_then(|b| b.sell_sweep_vwap(size))
            .map(|(sell_vwap, _)| sell_vwap - fees.fee_per_share(sell_vwap));
        let combined_cost = pos.entry_price + opp_vwap + hedge_fee;
        if is_emergency_stop {
            // Emergency stop-loss exits evaluate marginal recovery rather than
            // sunk-cost `entry_price + opp_vwap` (`A + B` is naturally > 1.00
            // on a stop-loss, and high-entry positions like 0.80 must not be
            // trapped when rescuing at opp_vwap = 0.60).
            if hedge_net < crate::exit_policy::DEFAULT_HEDGE_STOP_MIN_NET_RECOVERY {
                tracing::debug!(
                    target: "exit",
                    position_id = %job.position_id,
                    partner_token = %partner_token,
                    opp_vwap = %opp_vwap.round_dp(4),
                    hedge_net = %hedge_net.round_dp(4),
                    floor = %crate::exit_policy::DEFAULT_HEDGE_STOP_MIN_NET_RECOVERY,
                    "hedge-exit stop rejected: marginal net recovery below floor"
                );
                return None;
            }
            if sell_net.is_none()
                && opp_vwap >= crate::exit_policy::DEFAULT_HEDGE_STOP_HOLLOW_TAKER_MAX_OPP_VWAP
            {
                tracing::debug!(
                    target: "exit",
                    position_id = %job.position_id,
                    partner_token = %partner_token,
                    opp_vwap = %opp_vwap.round_dp(4),
                    cap = %crate::exit_policy::DEFAULT_HEDGE_STOP_HOLLOW_TAKER_MAX_OPP_VWAP,
                    "hedge-exit stop deferred on hollow bid: extreme opposite spike yields to Maker escape"
                );
                return None;
            }
        } else {
            if combined_cost > crate::exit_policy::DEFAULT_HEDGE_EXIT_MAX_COMBINED_COST
                && (sell_net.is_none() || opp_vwap >= Decimal::new(90, 2))
            {
                tracing::debug!(
                    target: "exit",
                    position_id = %job.position_id,
                    partner_token = %partner_token,
                    entry_price = %pos.entry_price,
                    opp_vwap = %opp_vwap.round_dp(4),
                    combined_cost = %combined_cost.round_dp(4),
                    cap = %crate::exit_policy::DEFAULT_HEDGE_EXIT_MAX_COMBINED_COST,
                    "hedge-exit taker rejected: combined cost exceeds cap"
                );
                return None;
            }
            if sell_net.is_some()
                && combined_cost > crate::exit_policy::DEFAULT_HEDGE_EXIT_LIQUID_MAX_COMBINED_COST
            {
                tracing::debug!(
                    target: "exit",
                    position_id = %job.position_id,
                    partner_token = %partner_token,
                    entry_price = %pos.entry_price,
                    opp_vwap = %opp_vwap.round_dp(4),
                    combined_cost = %combined_cost.round_dp(4),
                    cap = %crate::exit_policy::DEFAULT_HEDGE_EXIT_LIQUID_MAX_COMBINED_COST,
                    "hedge-exit taker rejected on liquid bid: combined cost exceeds cap"
                );
                return None;
            }
        }
        if let Some(direct_sell_net) = sell_net {
            // Emergency stops route to opposite-leg BUY on a tie (>=) for
            // immediate fill certainty. Non-emergency pullback profit-locks
            // require a strict edge margin over liquid direct SELL to avoid
            // opposite-leg fee churn on symmetric books (while still rescuing
            // immediately when held bid is hollow).
            let hedge_wins = if is_emergency_stop {
                if combined_cost >= Decimal::ONE {
                    // Loss-locking pair (A+B >= 1.00): prefer selling the held
                    // leg unless the hedge recovers materially more.
                    hedge_net
                        >= direct_sell_net
                            + crate::exit_policy::DEFAULT_HEDGE_STOP_LOSS_PAIR_MIN_EDGE
                } else if opp_vwap >= Decimal::new(80, 2) {
                    hedge_net >= direct_sell_net + Decimal::new(2, 2)
                } else {
                    hedge_net >= direct_sell_net
                }
            } else if is_profit_lock {
                hedge_net
                    >= direct_sell_net + crate::exit_policy::DEFAULT_HEDGE_EXIT_PROFIT_LOCK_MIN_EDGE
            } else {
                hedge_net > direct_sell_net
            };
            if !hedge_wins {
                return None;
            }
        }
        let slip_ticks = self.config.exit_taker_slip_ticks.max(1);
        let max_limit_from_vwap = opp_vwap + HEDGE_EXIT_MAX_LIMIT_OVER_VWAP;
        let opp_limit = (opp_worst_ask + Decimal::new(slip_ticks, 2))
            .min(max_limit_from_vwap)
            .min(Decimal::new(99, 2));
        let required_cash = (opp_limit + fees.fee_per_share(opp_limit)) * size;
        let available_cash = self.accounts.ledger_of(&job.account_id).ok()?.available();
        if available_cash < required_cash {
            tracing::debug!(
                target: "exit",
                position_id = %job.position_id,
                partner_token = %partner_token,
                available_cash = %available_cash,
                required_cash = %required_cash,
                "hedge-exit skipped (insufficient free cash); falling back to direct SELL"
            );
            return None;
        }
        let opp_direction = if job.direction.eq_ignore_ascii_case("up") {
            "down".to_string()
        } else {
            "up".to_string()
        };
        tracing::info!(
            target: "exit",
            position_id = %job.position_id,
            token = %job.token,
            partner_token = %partner_token,
            reason = ?job.reason,
            size = %size,
            opp_vwap = %opp_vwap.round_dp(4),
            opp_limit = %opp_limit,
            hedge_net = %hedge_net.round_dp(4),
            direct_sell_net = ?sell_net.map(|v| v.round_dp(4)),
            "smart hedge-exit routed: BUY opposite leg instead of direct SELL"
        );
        Some(OrderRequest {
            token_id: partner_token,
            condition_id: job.condition_id.clone(),
            side: Side::Buy,
            mode: FillPolicy::Taker,
            price: opp_limit,
            size,
            internal_key: hedge_key,
            strategy: job.strategy.clone(),
            asset: job.asset.clone(),
            direction: opp_direction,
            round_slot: pos.round_slot,
            account_id: job.account_id.clone(),
        })
    }

    /// Maker escape hatch for protective exits (`StopLoss | ThesisDeathExit | ForceExit`)
    /// when the held leg's bid book is hollow (`sell_sweep_vwap(size).is_none()`) and
    /// Taker hedge-exit was rejected (e.g., opposite-leg sweep impact or combined cost
    /// exceeded hard caps). Posts a 0%-fee post-only `FillPolicy::Maker` opposite-leg
    /// BUY capped strictly inside `DEFAULT_HEDGE_EXIT_MAX_COMBINED_COST` and below
    /// `opp_best_ask` so the opposite leg can absorb bounces without blowing up cost.
    pub(crate) fn try_build_hedge_maker_escape_order(
        &self,
        job: &ExitJob,
        size: Decimal,
        now_ms: i64,
    ) -> Option<OrderRequest> {
        if size <= Decimal::ZERO
            || !matches!(
                job.reason,
                ExitReason::StopLoss | ExitReason::ThesisDeathExit | ExitReason::ForceExit
            )
        {
            return None;
        }
        let held_bid_hollow = self
            .books
            .get(&job.token)
            .and_then(|b| b.sell_sweep_vwap(size))
            .is_none();
        if !held_bid_hollow {
            return None;
        }
        let pos = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.id == job.position_id && p.account_id == job.account_id)?
            .clone();
        if pos.expires_at_ms > 0
            && pos.expires_at_ms.saturating_sub(now_ms) < HEDGE_EXIT_MIN_TIME_LEFT_MS
        {
            return None;
        }
        let size = size.min(pos.shares.trunc());
        if size <= Decimal::ZERO {
            return None;
        }
        if pos.condition_id.is_empty()
            || crate::position::is_hedge_strategy(&pos.strategy)
            || pos.strategy.starts_with("pair_")
        {
            return None;
        }
        let partner_token = self.resolve_partner_token_for_position(&pos)?;
        let naked = self.naked_shares_for_position(&pos).trunc();
        if naked < Decimal::ONE {
            return None;
        }
        let size = size.min(naked);
        if size < Decimal::ONE {
            return None;
        }
        if self
            .ome
            .live_for(&partner_token, Side::Buy)
            .into_iter()
            .any(|o| o.status.is_live() && !o.cancel_requested && o.account_id == job.account_id)
        {
            return None;
        }
        let escape_key = format!(
            "exit-hedge-escape:{}:{}:{:?}",
            job.account_id.as_str(),
            job.token,
            job.reason
        );
        if self.placement_blocked(&escape_key, now_ms) {
            return None;
        }
        let exit_cfg = self.exit_config_for(&job.account_id);
        let opp_book = self.books.get(&partner_token)?;
        if exit_cfg.max_book_age_sec > 0
            && opp_book.received_ms > 0
            && now_ms.saturating_sub(opp_book.received_ms) > exit_cfg.max_book_age_sec * 1_000
        {
            return None;
        }
        let one_cent = Decimal::new(1, 2);
        let opp_best_ask = opp_book.best_ask().filter(|px| *px > one_cent)?;
        let cost_cap_px =
            (crate::exit_policy::DEFAULT_HEDGE_EXIT_MAX_COMBINED_COST - pos.entry_price - one_cent)
                .min(Decimal::new(95, 2));
        let target_px = (opp_best_ask - one_cent)
            .min(cost_cap_px)
            .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::ToZero);
        if target_px < Decimal::new(3, 2) || target_px >= opp_best_ask {
            return None;
        }
        let required_cash = target_px * size;
        if required_cash < Decimal::ONE {
            return None;
        }
        let available_cash = self.accounts.ledger_of(&job.account_id).ok()?.available();
        if available_cash < required_cash {
            return None;
        }
        let opp_direction = if job.direction.eq_ignore_ascii_case("up") {
            "down".to_string()
        } else {
            "up".to_string()
        };
        tracing::info!(
            target: "exit",
            position_id = %job.position_id,
            token = %job.token,
            partner_token = %partner_token,
            reason = ?job.reason,
            size = %size,
            target_px = %target_px,
            opp_best_ask = %opp_best_ask,
            "hedge-exit Maker escape hatch placed on opposite leg (0% fee, hollow held bid)"
        );
        Some(OrderRequest {
            token_id: partner_token,
            condition_id: job.condition_id.clone(),
            side: Side::Buy,
            mode: FillPolicy::Maker,
            price: target_px,
            size,
            internal_key: escape_key,
            strategy: job.strategy.clone(),
            asset: job.asset.clone(),
            direction: opp_direction,
            round_slot: pos.round_slot,
            account_id: job.account_id.clone(),
        })
    }

    /// True when at least 3 sibling crypto assets (excluding `pos.asset`) in
    /// the same round are decisively decided AGAINST `pos.direction`, judged by
    /// either sibling opposite-leg `best_bid >= opp_bid_thresh` OR sibling spot
    /// displacement against `pos.direction` by `>= spot_bps` vs round open.
    pub(crate) fn is_counter_consensus_against(
        &self,
        pos: &OpenPosition,
        now_ms: i64,
        opp_bid_thresh: Decimal,
        spot_bps: f64,
    ) -> bool {
        let held_asset = pos.asset.trim().to_ascii_uppercase();
        if held_asset.is_empty() {
            return false;
        }
        let held_is_up = pos.direction == SignalDirection::Up;
        let dur_sec = self.position_eff_round_sec(pos.account_id.as_str(), pos);
        let eff_dur = if dur_sec > 0 { dur_sec } else { 300 };

        let mut sibling_decided: HashMap<String, bool> = HashMap::new();

        for (asset, against_bps) in self.spot_panic_guard.sibling_spot_against_bps(
            &held_asset,
            held_is_up,
            pos.round_slot,
            eff_dur,
            now_ms,
        ) {
            let entry = sibling_decided.entry(asset).or_insert(false);
            if against_bps >= spot_bps {
                *entry = true;
            }
        }

        if let Some(engine) = self.engine.as_ref() {
            let max_book_age_ms = self
                .exit_config_for(&pos.account_id)
                .max_book_age_sec
                .saturating_mul(1_000);
            for m in engine.scanner().markets() {
                let m_asset = m.asset.trim().to_ascii_uppercase();
                if m_asset.is_empty() || m_asset == held_asset {
                    continue;
                }
                let m_dur = if m.round_duration_sec > 0 {
                    m.round_duration_sec
                } else {
                    eff_dur
                };
                if m_dur != eff_dur {
                    continue;
                }
                if pos.round_slot > 0 && m.round_slot > 0 && m.round_slot != pos.round_slot {
                    continue;
                }
                let opp_tok = if held_is_up {
                    &m.down_token_id
                } else {
                    &m.up_token_id
                };
                if let Some(book) = self.books.get(opp_tok) {
                    let fresh = max_book_age_ms <= 0
                        || book.received_ms <= 0
                        || now_ms.saturating_sub(book.received_ms) <= max_book_age_ms;
                    if fresh && let Some(bid) = book.best_bid() {
                        let entry = sibling_decided.entry(m_asset).or_insert(false);
                        if bid >= opp_bid_thresh {
                            *entry = true;
                        }
                    }
                }
            }
        }

        let tracked = sibling_decided.len();
        let decided_against = sibling_decided.values().filter(|&&d| d).count();
        tracked >= 3 && decided_against >= 3
    }

    /// Phase 2 Profit-Hedge Maker Escape Hatch ("盈利单预挂 0% 手续费对手腿 Maker 保险单"):
    ///
    /// When `hedge_exit_enabled` is on for an account:
    /// 1. Cleans up any resting `exit-hedge-maker:` BUY whose held position is
    ///    gone, already paired, no longer profitable, currently exiting, or
    ///    whose account disabled `hedge_exit_enabled` — immediately releasing
    ///    reserved cash.
    /// 2. For every profitable directional position (`held_mark > entry_price`
    ///    and unrealized PnL >= +1%), maintains a post-only `FillPolicy::Maker`
    ///    BUY on `partner_token_id` priced to lock target take-profit (or
    ///    trailing profit) at 0% Maker fee (`entry + opp_price <= 0.99`,
    ///    strictly `< opp_best_ask`). Reprices only when target moves by >= 2
    ///    cents (debounced >= 2s) or position size changes.
    pub(crate) fn sync_hedge_exit_makers(&mut self, now_ms: i64) {
        const REPRICE_DEBOUNCE_MS: i64 = 2_000;
        let min_reprice_delta = Decimal::new(2, 2);
        let one_cent = Decimal::new(1, 2);
        let max_px = Decimal::new(99, 2);

        // Pass 1: cancel stale, disabled, paired, or no-longer-profitable
        // `exit-hedge-maker:` orders so reserved cash is freed immediately.
        let open_snapshot: Vec<OpenPosition> = self.positions.open_positions().to_vec();
        let stale_makers: Vec<(String, Option<String>)> = self
            .ome
            .live_orders()
            .into_iter()
            .filter(|o| {
                o.status.is_live()
                    && !o.cancel_requested
                    && o.side == Side::Buy
                    && (o.internal_key.starts_with("exit-hedge-maker:")
                        || o.internal_key.starts_with("exit-hedge-escape:"))
            })
            .filter_map(|o| {
                let is_escape = o.internal_key.starts_with("exit-hedge-escape:");
                let is_stop_maker = is_stop_hedge_maker_key(&o.internal_key);
                let exit_cfg = self.exit_config_for(&o.account_id);
                if !exit_cfg.hedge_exit_enabled {
                    return Some((o.order_id.clone(), None));
                }
                let held = open_snapshot.iter().find(|p| {
                    p.account_id == o.account_id
                        && p.condition_id == o.condition_id
                        && p.shares > Decimal::ZERO
                        && self.resolve_partner_token_for_position(p).as_deref()
                            == Some(o.token_id.as_str())
                });
                let Some(pos) = held else {
                    return Some((o.order_id.clone(), None));
                };
                if pos.expires_at_ms > 0
                    && pos.expires_at_ms.saturating_sub(now_ms) < HEDGE_EXIT_MIN_TIME_LEFT_MS
                {
                    return Some((o.order_id.clone(), Some(pos.id.clone())));
                }
                let opp_shares: Decimal = open_snapshot
                    .iter()
                    .filter(|other| {
                        other.id != pos.id
                            && other.account_id == pos.account_id
                            && other.condition_id == pos.condition_id
                            && other.shares > Decimal::ZERO
                            && (other.token_id == o.token_id || other.direction != pos.direction)
                    })
                    .map(|other| other.shares)
                    .sum();
                let fully_paired = opp_shares > Decimal::ZERO
                    && (pos.shares - opp_shares).max(Decimal::ZERO).trunc() < Decimal::ONE;
                if fully_paired {
                    return Some((o.order_id.clone(), Some(pos.id.clone())));
                }
                let exiting = self
                    .ome
                    .live_for(&pos.token_id, Side::Sell)
                    .into_iter()
                    .any(|s| s.status.is_live() && s.account_id == pos.account_id)
                    || self
                        .ome
                        .live_for(&o.token_id, Side::Buy)
                        .into_iter()
                        .any(|b| {
                            b.status.is_live()
                                && !b.cancel_requested
                                && b.account_id == pos.account_id
                                && b.internal_key.starts_with("exit-hedge:")
                        });
                if exiting {
                    return Some((o.order_id.clone(), Some(pos.id.clone())));
                }
                if is_stop_maker {
                    // The stop's one maker wait is never re-quoted. When the
                    // stop signal lapsed before escalation fired, retire the
                    // quote at the timeout so it cannot fill into a hedge the
                    // position no longer needs.
                    if now_ms.saturating_sub(o.submitted_at_ms)
                        >= exit_cfg.hedge_stop_maker_timeout_ms.max(1)
                    {
                        return Some((o.order_id.clone(), Some(pos.id.clone())));
                    }
                } else if is_escape {
                    // Refresh stale passive escape makers when the opposite
                    // best ask shifts by >= 2c so they do not sit dead far
                    // from the book while the position bleeds.
                    if let Some(opp_ask) = self
                        .books
                        .get(&o.token_id)
                        .and_then(|b| b.best_ask())
                        .filter(|px| *px > one_cent)
                    {
                        let cost_cap_px = (crate::exit_policy::DEFAULT_HEDGE_EXIT_MAX_COMBINED_COST
                            - pos.entry_price
                            - one_cent)
                            .min(Decimal::new(95, 2));
                        let target_px = (opp_ask - one_cent)
                            .min(cost_cap_px)
                            .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::ToZero);
                        if target_px >= Decimal::new(3, 2)
                            && target_px < opp_ask
                            && (target_px - o.price).abs() >= min_reprice_delta
                            && now_ms.saturating_sub(o.submitted_at_ms) >= REPRICE_DEBOUNCE_MS
                        {
                            return Some((o.order_id.clone(), Some(pos.id.clone())));
                        }
                    }
                } else {
                    let held_mark = self
                        .books
                        .get(&pos.token_id)
                        .and_then(|b| b.best_bid())
                        .filter(|px| *px > Decimal::ZERO)
                        .unwrap_or_else(|| pos.mark_or_zero());
                    if pos.entry_price <= Decimal::ZERO || held_mark <= pos.entry_price {
                        return Some((o.order_id.clone(), Some(pos.id.clone())));
                    }
                }
                None
            })
            .collect();
        for (id, pos_id) in stale_makers {
            if let Err(e) = self.cancel(&id, now_ms) {
                tracing::debug!(
                    target: "exit",
                    order = %id,
                    error = %e.message,
                    "failed to cancel stale exit-hedge-maker order"
                );
            } else if let Some(pid) = pos_id {
                self.hedge_exit_maker_cooldown_ms.insert(pid, now_ms);
            }
        }

        // Pass 2: maintain a resting 0%-fee Maker BUY on the opposite leg for
        // every profitable directional position whose account has
        // `hedge_exit_enabled == true`.
        for pos in open_snapshot {
            if self.sdare_governs_position(&pos) {
                continue;
            }
            let exit_cfg = self.exit_config_for(&pos.account_id);
            if !exit_cfg.hedge_exit_enabled {
                continue;
            }
            if self
                .hedge_exit_maker_cooldown_ms
                .get(&pos.id)
                .is_some_and(|&last| now_ms.saturating_sub(last) < REPRICE_DEBOUNCE_MS)
            {
                continue;
            }
            let holds_to_settlement = self
                .engine
                .as_ref()
                .is_some_and(|e| e.strategy_holds_to_settlement(&pos.strategy));
            if pos.shares <= Decimal::ZERO
                || pos.entry_price <= Decimal::ZERO
                || pos.condition_id.is_empty()
                || (pos.expires_at_ms > 0
                    && pos.expires_at_ms.saturating_sub(now_ms) < HEDGE_EXIT_MIN_TIME_LEFT_MS)
                || crate::position::is_hedge_strategy(&pos.strategy)
                || pos.strategy.starts_with("pair_")
                || (holds_to_settlement && pos.entry_price >= Decimal::new(80, 2))
            {
                continue;
            }
            let Some(partner_token) = self.resolve_partner_token_for_position(&pos) else {
                continue;
            };
            let naked_shares = self.naked_shares_for_position(&pos).trunc();
            if naked_shares < Decimal::from(5) {
                continue;
            }
            let has_active_exit = self
                .ome
                .live_for(&pos.token_id, Side::Sell)
                .into_iter()
                .any(|o| {
                    o.status.is_live()
                        && o.account_id == pos.account_id
                        && !o.internal_key.starts_with("exit-harvest-maker:")
                })
                || self
                    .ome
                    .live_for(&partner_token, Side::Buy)
                    .into_iter()
                    .any(|o| {
                        o.status.is_live()
                            && !o.cancel_requested
                            && o.account_id == pos.account_id
                            && !o.internal_key.starts_with("exit-hedge-maker:")
                    });
            if has_active_exit {
                continue;
            }
            let held_mark = self
                .books
                .get(&pos.token_id)
                .and_then(|b| b.best_bid())
                .filter(|px| *px > Decimal::ZERO)
                .unwrap_or_else(|| pos.mark_or_zero());
            if held_mark <= pos.entry_price {
                continue;
            }
            let pnl_pct = (held_mark - pos.entry_price) / pos.entry_price * Decimal::ONE_HUNDRED;
            if pnl_pct < Decimal::ONE {
                continue;
            }
            let Some(opp_book) = self.books.get(&partner_token) else {
                continue;
            };
            if exit_cfg.max_book_age_sec > 0
                && opp_book.received_ms > 0
                && now_ms.saturating_sub(opp_book.received_ms) > exit_cfg.max_book_age_sec * 1_000
            {
                continue;
            }
            let Some(opp_best_ask) = opp_book.best_ask().filter(|px| *px > one_cent) else {
                continue;
            };
            // Target held-leg take-profit price: prefer strategy's explicit
            // `target_exit_price`; for hold-to-settlement strategies let rising
            // winners ride toward 0.90 (preserving +100%..+260% right-tail
            // convexity on cheap options) instead of hard-capping at +100%.
            let effective_exit_cfg = if holds_to_settlement {
                exit_cfg.holder_view()
            } else {
                exit_cfg.clone()
            };
            let explicit_target = pos
                .target_exit_price
                .filter(|t| *t > pos.entry_price && *t < Decimal::ONE);
            // High-probability hold-to-settlement entries (>= 0.80) without an
            // explicit strategy TP target must ride to 0%-fee $1.00 settlement:
            // posting a passive opposite-leg merge at 0.90 caps upside to +2-3c
            // while retaining full -80..-90c tail exposure.
            if holds_to_settlement
                && explicit_target.is_none()
                && pos.entry_price >= Decimal::new(80, 2)
            {
                continue;
            }
            let tp_held = if let Some(t) = explicit_target {
                t
            } else if holds_to_settlement {
                Decimal::new(90, 2)
                    .max(pos.entry_price + one_cent)
                    .min(max_px)
            } else if exit_cfg.take_profit_pct > Decimal::ZERO {
                (pos.entry_price * (Decimal::ONE + exit_cfg.take_profit_pct / Decimal::ONE_HUNDRED))
                    .min(max_px)
            } else if exit_cfg.ceiling_tp_price > pos.entry_price
                && exit_cfg.ceiling_tp_price < Decimal::ONE
            {
                exit_cfg.ceiling_tp_price
            } else {
                (pos.entry_price * Decimal::new(125, 2)).min(max_px)
            };
            let base_tp_opp = (Decimal::ONE - tp_held).round_dp(2);
            // Guarantee strictly positive NET locked profit after any Taker entry
            // fee (`entry + opp + entry_fee <= 0.99`), strictly passive post-only
            // resting (`opp < opp_best_ask`), and skip `$0.01-$0.02` opposite-leg
            // penny floors where holding to `$1.00` expiry avoids nuisance drag.
            let min_maker_opp_px = Decimal::new(3, 2);
            let fees = crate::exit_policy::fee_schedule();
            let entry_fee_per_share = if pos.was_maker_entry {
                Decimal::ZERO
            } else if pos.flows.opened_shares > Decimal::ZERO
                && pos.flows.entry_fee_usd > Decimal::ZERO
            {
                pos.flows.entry_fee_usd / pos.flows.opened_shares
            } else {
                fees.fee_per_share(pos.entry_price)
            };
            let max_profit_opp =
                (Decimal::ONE - pos.entry_price - entry_fee_per_share - one_cent).round_dp(2);
            let post_only_cap = (opp_best_ask - one_cent)
                .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::ToZero);
            // Calibrated two-stage 0%-fee profit-hedge Maker approach:
            // - Uninterrupted runners below `+75%` keep resting passively at
            //   `base_tp_opp` so normal low-profit breathing does not cap upside.
            // - Stage 1 (pullback lock): once peak gain reaches `+35%` and live
            //   gain pulls back by `>= 10pp` from peak, step immediately to
            //   `opp_best_ask - 0.01` (capped by `max_profit_opp`) to bank 0%-fee
            //   net profit before a reversal runs into stop-loss.
            // - Stage 2 (direct lock): once unrealized gain reaches `+75%` or
            //   held mark surges near `$1.00` (`>= 0.85`), step immediately while
            //   momentum is still pushing the opposite leg into our passive bid.
            let (direct_arm_pct, pullback_arm_pct, pullback_drop_pct) =
                crate::exit_policy::profit_hedge_maker_thresholds(&pos.strategy);
            let peak_pnl_pct = pos.state.high_pnl_pct.max(pnl_pct);
            let pullback_maker_armed = effective_exit_cfg.trailing_enabled
                && peak_pnl_pct >= pullback_arm_pct
                && (peak_pnl_pct - pnl_pct) >= pullback_drop_pct;
            let profit_maker_armed = effective_exit_cfg.trailing_enabled
                && (peak_pnl_pct >= direct_arm_pct || pullback_maker_armed);
            let near_settlement_lock =
                pos.entry_price < Decimal::new(80, 2) && held_mark >= Decimal::new(93, 2);
            let dynamic_opp = if profit_maker_armed || near_settlement_lock {
                base_tp_opp.max(post_only_cap)
            } else {
                base_tp_opp
            };
            let target_px = dynamic_opp
                .min(max_profit_opp)
                .min(post_only_cap)
                .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::ToZero);
            // Skip dead far-away passive anchors (e.g. `base_tp_opp = 0.10` when
            // opposite best ask sits at 0.50–0.85) so they don't tie up cash or
            // churn cancel/replace loops before profit momentum arrives.
            if target_px < min_maker_opp_px
                || target_px >= opp_best_ask
                || pos.entry_price + target_px > max_px
                || (opp_best_ask - target_px) > Decimal::new(25, 2)
            {
                continue;
            }

            let existing = self
                .ome
                .live_for(&partner_token, Side::Buy)
                .into_iter()
                .find(|o| {
                    o.status.is_live()
                        && o.account_id == pos.account_id
                        && o.internal_key.starts_with("exit-hedge-maker:")
                })
                .map(|o| {
                    (
                        o.order_id.clone(),
                        o.price,
                        (o.size - o.filled_size).max(Decimal::ZERO),
                        o.submitted_at_ms,
                        o.cancel_requested,
                    )
                });
            if let Some((oid, cur_px, cur_remaining, submitted_at, cancelling)) = existing {
                if cancelling {
                    continue;
                }
                // Compare remaining resting shares (not original order size) against
                // naked_shares so partial fills do not trigger cancel-replace loops.
                let size_changed = (cur_remaining - naked_shares).abs() >= Decimal::ONE;
                let price_moved = (cur_px - target_px).abs() >= min_reprice_delta;
                if (!size_changed && !price_moved)
                    || now_ms.saturating_sub(submitted_at) < REPRICE_DEBOUNCE_MS
                {
                    continue;
                }
                if self.cancel(&oid, now_ms).is_err() {
                    continue;
                }
                self.hedge_exit_maker_cooldown_ms
                    .insert(pos.id.clone(), now_ms);
                if self.ome.get(&oid).is_some_and(|o| !o.status.is_terminal()) {
                    continue;
                }
            }

            let hedge_size = naked_shares;
            if hedge_size < Decimal::from(5) {
                continue;
            }
            let required_cash = target_px * hedge_size;
            if required_cash < Decimal::ONE {
                continue;
            }
            let Ok(available_cash) = self
                .accounts
                .ledger_of(&pos.account_id)
                .map(|l| l.available())
            else {
                continue;
            };
            if available_cash < required_cash {
                continue;
            }
            let opp_direction = if pos.direction == SignalDirection::Up {
                "down".to_string()
            } else {
                "up".to_string()
            };
            let req = OrderRequest {
                token_id: partner_token.clone(),
                condition_id: pos.condition_id.clone(),
                side: Side::Buy,
                mode: FillPolicy::Maker,
                price: target_px,
                size: hedge_size,
                internal_key: format!(
                    "exit-hedge-maker:{}:{}:{}",
                    pos.account_id.as_str(),
                    pos.id,
                    now_ms
                ),
                strategy: pos.strategy.clone(),
                asset: pos.asset.clone(),
                direction: opp_direction,
                round_slot: pos.round_slot,
                account_id: pos.account_id.clone(),
            };
            match self.place(req, -1, now_ms) {
                Ok((oid, status)) => {
                    self.hedge_exit_maker_cooldown_ms
                        .insert(pos.id.clone(), now_ms);
                    tracing::info!(
                        target: "exit",
                        order = %oid,
                        ?status,
                        position_id = %pos.id,
                        partner_token = %partner_token,
                        target_px = %target_px,
                        size = %hedge_size,
                        pnl_pct = %pnl_pct.round_dp(2),
                        "profit-hedge maker escape hatch placed on opposite leg (0% fee)"
                    );
                }
                Err(e) => {
                    self.hedge_exit_maker_cooldown_ms
                        .insert(pos.id.clone(), now_ms);
                    tracing::debug!(
                        target: "exit",
                        position_id = %pos.id,
                        partner_token = %partner_token,
                        error = %e.message,
                        "profit-hedge maker escape hatch skipped"
                    );
                }
            }
        }
    }

    /// Automatically merge complete UP+DOWN pairs created by Smart Synthetic
    /// Hedge Exit (`exit-hedge:`) or Profit-Hedge Maker Escape Hatch
    /// (`exit-hedge-maker:`) for ordinary (non-hedge) strategies whenever
    /// `hedge_exit_enabled` is on. Burns complete sets immediately into
    /// `$1.00/pair` collateral (`ExitReason::Merge`), records combined pair
    /// PnL into the strategy breaker, and lets the UI collapse both legs into
    /// a single hedged `PAIR` order instead of two separate settlement rows.
    pub(crate) fn auto_merge_hedge_exit_pairs(&mut self, now_ms: i64) {
        let open_snapshot = self.positions.open_positions();
        if open_snapshot.len() < 2 {
            return;
        }
        let mut seen: HashSet<(AccountId, String)> = HashSet::new();
        let mut candidates: Vec<(AccountId, String, String)> = Vec::new();
        for pos in open_snapshot {
            if pos.shares <= Decimal::ZERO
                || pos.condition_id.is_empty()
                || crate::position::is_hedge_strategy(&pos.strategy)
                || pos.strategy.starts_with("pair_")
            {
                continue;
            }
            if !self.exit_config_for(&pos.account_id).hedge_exit_enabled {
                continue;
            }
            let key = (pos.account_id.clone(), pos.condition_id.clone());
            if seen.contains(&key) {
                continue;
            }
            let has_opposite = open_snapshot.iter().any(|other| {
                other.id != pos.id
                    && other.account_id == pos.account_id
                    && other.condition_id == pos.condition_id
                    && other.direction != pos.direction
                    && other.shares > Decimal::ZERO
            });
            if has_opposite {
                seen.insert(key);
                candidates.push((
                    pos.account_id.clone(),
                    pos.condition_id.clone(),
                    pos.token_id.clone(),
                ));
            }
        }

        let supports_negrisk_merge = self.policies.venue_caps.supports_negrisk_auto_merge;
        for (account_id, condition_id, sample_token_id) in candidates {
            let neg_risk = self
                .engine
                .as_ref()
                .and_then(|e| e.neg_risk_of(&sample_token_id))
                .unwrap_or(false);
            // When NegRisk merge is not supported on-chain, deleting both
            // positions from `positions.open` here would strand winning shares
            // away from expiry settlement redemption. Let paired NegRisk legs
            // settle cleanly through `sync_settlement_watch` instead.
            if !supports_negrisk_merge && neg_risk {
                continue;
            }
            let Some(outcome) =
                self.positions
                    .merge_condition_for_account(&account_id, &condition_id, now_ms)
            else {
                continue;
            };
            if outcome.pairs_merged > Decimal::ZERO {
                let claim_id = self.settlement.note_merge_burned(
                    &outcome.condition_id,
                    outcome.account_id.as_str(),
                    &outcome.venue,
                    neg_risk,
                    outcome.pairs_merged,
                    now_ms,
                );
                tracing::info!(
                    target: "exit",
                    condition = %outcome.condition_id,
                    pairs = %outcome.pairs_merged,
                    claim = %claim_id,
                    "hedge-exit auto-merged complete UP+DOWN pair into $1.00 collateral"
                );
            }
            self.persist_positions();
            let mut merged_pnl_by_strategy: std::collections::BTreeMap<String, Decimal> =
                std::collections::BTreeMap::new();
            for closed in &outcome.closed {
                *merged_pnl_by_strategy
                    .entry(closed.strategy.clone())
                    .or_insert(Decimal::ZERO) += closed.net_pnl_usd;
                self.on_position_closed_with_breaker(closed, now_ms, false);
            }
            for (strategy, net_pair_pnl) in merged_pnl_by_strategy {
                self.record_breaker_outcome(&strategy, &outcome.account_id, net_pair_pnl, now_ms);
            }
        }
    }
}

#[cfg(test)]
mod hedge_exit_tests {
    use super::*;
    use crate::model::{FillPolicy, OrderRole, Side, SignalDirection};
    use crate::position::OpenParams;
    use crate::service::CoreConfig;
    use rust_decimal_macros::dec;

    fn make_dry_core_with_balance(balance: Decimal, hedge_exit_enabled: bool) -> Core {
        let mut cfg = CoreConfig {
            dry_seed_balance: balance,
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ..Default::default()
        };
        cfg.positions.exit.hedge_exit_enabled = hedge_exit_enabled;
        Core::new(cfg)
    }

    fn seed_open_up_position(core: &mut Core, shares: Decimal) -> String {
        let pos = core.positions.open(
            OpenParams {
                strategy: "trend_follow".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Up,
                token_id: "tok_up".into(),
                condition_id: "cond_btc_5m".into(),
                entry_price: dec!(0.50),
                was_maker: true,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_dn".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            1_000,
        );
        core.positions.apply_entry_fill(
            &pos.id,
            shares,
            dec!(0.50),
            Decimal::ZERO,
            OrderRole::Maker,
        );
        pos.id
    }

    fn make_stop_job(pos_id: &str) -> ExitJob {
        ExitJob {
            position_id: pos_id.into(),
            token: "tok_up".into(),
            condition_id: "cond_btc_5m".into(),
            price: dec!(0.20),
            reason: ExitReason::StopLoss,
            use_maker: false,
            exit_price: None,
            internal_key: "exit:default:tok_up:StopLoss".into(),
            strategy: "trend_follow".into(),
            asset: "BTC".into(),
            direction: "up".into(),
            account_id: crate::model::default_account_id(),
            close_shares: None,
            exit_origin: crate::engine_split::ExitOrigin::RiskSystemicExit,
            origin_reason_code: "risk.exit.stop_loss".into(),
        }
    }

    #[test]
    fn hedge_exit_routes_to_opposite_buy_on_flash_dump_slippage() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // Held UP leg bid book collapsed (-80% fill at 0.10 for 20 shares).
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.10), dec!(50))],
            vec![(dec!(0.22), dec!(50))],
            10_000,
        );
        // Opposite DOWN leg ask book offers 0.78 -> synthetic recovery 1 - 0.78 = 0.22 (-56%).
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.76), dec!(50))],
            vec![(dec!(0.78), dec!(50))],
            10_000,
        );
        let job = make_stop_job(&pos_id);
        let req = core
            .try_build_hedge_exit_order(&job, dec!(20), 10_000)
            .expect("should route to opposite-leg BUY");
        assert_eq!(req.side, Side::Buy);
        assert_eq!(req.token_id, "tok_dn");
        assert_eq!(req.direction, "down");
        assert_eq!(req.mode, FillPolicy::Taker);
        assert!(req.internal_key.starts_with("exit-hedge:"));
        assert_eq!(req.size, dec!(20));
    }

    #[test]
    fn hedge_exit_routes_to_opposite_buy_when_held_bid_book_is_hollow() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // Held UP leg has only 5 shares of bid depth (< 20 shares needed).
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.20), dec!(5))],
            vec![(dec!(0.25), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.78), dec!(50))],
            vec![(dec!(0.80), dec!(50))],
            10_000,
        );
        let job = make_stop_job(&pos_id);
        let req = core
            .try_build_hedge_exit_order(&job, dec!(20), 10_000)
            .expect("hollow held bid book should route to opposite-leg BUY");
        assert_eq!(req.token_id, "tok_dn");
        assert_eq!(req.side, Side::Buy);
    }

    #[test]
    fn hedge_exit_falls_back_to_sell_when_direct_sell_is_better() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // Held UP leg has thick bid at 0.25; opposite DOWN ask is expensive at 0.80 (1-0.80 = 0.20 < 0.25).
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.25), dec!(100))],
            vec![(dec!(0.26), dec!(100))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.74), dec!(100))],
            vec![(dec!(0.80), dec!(100))],
            10_000,
        );
        let job = make_stop_job(&pos_id);
        assert!(
            core.try_build_hedge_exit_order(&job, dec!(20), 10_000)
                .is_none(),
            "direct SELL yields strictly better net proceeds"
        );
    }

    #[test]
    fn hedge_exit_falls_back_to_sell_when_cash_is_insufficient() {
        let mut core = make_dry_core_with_balance(dec!(5), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.10), dec!(50))],
            vec![(dec!(0.22), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.76), dec!(50))],
            vec![(dec!(0.78), dec!(50))],
            10_000,
        );
        let job = make_stop_job(&pos_id);
        assert!(
            core.try_build_hedge_exit_order(&job, dec!(20), 10_000)
                .is_none(),
            "insufficient free cash must fall back cleanly to direct SELL"
        );
    }

    #[test]
    fn hedge_exit_disabled_keeps_normal_sell_path() {
        let mut core = make_dry_core_with_balance(dec!(100), false);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.10), dec!(50))],
            vec![(dec!(0.22), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.76), dec!(50))],
            vec![(dec!(0.78), dec!(50))],
            10_000,
        );
        let job = make_stop_job(&pos_id);
        core.submit_exit_jobs(vec![job], 10_000);
        // Should have placed a SELL on tok_up, never a BUY on tok_dn.
        assert!(
            core.ome.live_for("tok_dn", Side::Buy).is_empty(),
            "must not submit opposite-leg BUY when hedge_exit_enabled is false"
        );
    }

    #[test]
    fn hedge_exit_submits_and_bypasses_kill_switch_and_entry_caps() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.10), dec!(50))],
            vec![(dec!(0.22), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.76), dec!(50))],
            vec![(dec!(0.78), dec!(50))],
            10_000,
        );
        // Engage kill switch: new entries are frozen, but hedge-exit BUY must still pass.
        core.risk.kill("emergency");
        let job = make_stop_job(&pos_id);
        core.submit_exit_jobs(vec![job], 10_000);
        // In dry mode, the taker BUY on tok_dn fills immediately and opens the paired DOWN leg!
        let has_dn_pos = core
            .positions
            .open_positions()
            .iter()
            .any(|p| p.token_id == "tok_dn" && p.shares == dec!(20));
        assert!(
            has_dn_pos,
            "hedge-exit BUY should fill on tok_dn to lock $1.00 complete set even under kill switch"
        );
    }

    /// Normal stop: held bid 0.30 (deep enough to sell), opposite 0.68 / 0.70.
    /// Entry 0.20 keeps `entry + opposite < 1.00`, so the hedge is approved.
    fn seed_stop_hedge_books(core: &mut Core, now_ms: i64) -> String {
        let pos = core.positions.open(
            OpenParams {
                strategy: "trend_follow".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Up,
                token_id: "tok_up".into(),
                condition_id: "cond_btc_5m".into(),
                entry_price: dec!(0.20),
                was_maker: true,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_dn".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            1_000,
        );
        core.positions.apply_entry_fill(
            &pos.id,
            dec!(20),
            dec!(0.20),
            Decimal::ZERO,
            OrderRole::Maker,
        );
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.30), dec!(100))],
            vec![(dec!(0.32), dec!(100))],
            now_ms,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.68), dec!(100))],
            vec![(dec!(0.70), dec!(100))],
            now_ms,
        );
        pos.id
    }

    fn stop_maker_orders(core: &Core) -> Vec<&crate::model::TrackedOrder> {
        core.ome
            .live_for("tok_dn", Side::Buy)
            .into_iter()
            .filter(|o| is_stop_hedge_maker_key(&o.internal_key))
            .collect()
    }

    fn has_dn_position(core: &Core) -> bool {
        core.positions
            .open_positions()
            .iter()
            .any(|p| p.token_id == "tok_dn" && p.shares == dec!(20))
    }

    #[test]
    fn stop_hedge_rests_maker_first_then_fills_as_maker() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_stop_hedge_books(&mut core, 10_000);
        core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_000);
        let makers = stop_maker_orders(&core);
        assert_eq!(makers.len(), 1, "stop hedge must rest a maker first");
        assert_eq!(makers[0].mode, FillPolicy::Maker);
        // Just inside the spread: bid 0.68 + 1 tick = 0.69 < ask 0.70.
        assert_eq!(makers[0].price, dec!(0.69));
        assert!(
            !has_dn_position(&core),
            "no taker fill while the maker waits"
        );
        assert!(
            core.ome
                .live_for("tok_up", Side::Sell)
                .into_iter()
                .all(|o| !o.status.is_live()),
            "no direct SELL while the maker waits"
        );
        // Re-running the job inside the wait changes nothing.
        core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_200);
        assert_eq!(stop_maker_orders(&core).len(), 1);
        // The opposite ask drops to the quote: the maker fills.
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.67), dec!(100))],
            vec![(dec!(0.69), dec!(100))],
            10_400,
        );
        assert!(has_dn_position(&core), "maker fill completes the hedge");
        assert!(stop_maker_orders(&core).is_empty());
    }

    #[test]
    fn stop_hedge_maker_escalates_to_taker_after_timeout() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_stop_hedge_books(&mut core, 10_000);
        let timeout = core.config.positions.exit.hedge_stop_maker_timeout_ms;
        core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_000);
        assert_eq!(stop_maker_orders(&core).len(), 1);
        // One ms before the timeout: still waiting.
        core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_000 + timeout - 1);
        assert_eq!(stop_maker_orders(&core).len(), 1);
        assert!(!has_dn_position(&core));
        // At the timeout: maker retired, taker crosses.
        core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_000 + timeout);
        assert!(stop_maker_orders(&core).is_empty());
        assert!(
            has_dn_position(&core),
            "timeout must escalate to a taker hedge"
        );
    }

    #[test]
    fn stop_hedge_maker_escalates_immediately_on_adverse_move() {
        for held_falls in [true, false] {
            let mut core = make_dry_core_with_balance(dec!(100), true);
            let pos_id = seed_stop_hedge_books(&mut core, 10_000);
            core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_000);
            assert_eq!(stop_maker_orders(&core).len(), 1);
            if held_falls {
                // Held bid 0.30 -> 0.27 (>= 0.02): the stop line is being crossed.
                core.book_snapshot(
                    "tok_up",
                    vec![(dec!(0.27), dec!(100))],
                    vec![(dec!(0.29), dec!(100))],
                    10_100,
                );
            } else {
                // Opposite ask 0.70 -> 0.73 (>= 0.02): the quote is left behind.
                core.book_snapshot(
                    "tok_dn",
                    vec![(dec!(0.71), dec!(100))],
                    vec![(dec!(0.73), dec!(100))],
                    10_100,
                );
            }
            core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_100);
            assert!(
                stop_maker_orders(&core).is_empty(),
                "adverse move must retire the maker well inside the timeout"
            );
            if held_falls {
                assert!(
                    has_dn_position(&core),
                    "held bid falling must cross as a taker hedge at once"
                );
            } else {
                // The opposite leg is now dearer than selling the held leg, so
                // the ordinary routing sells the held leg (no waiting either).
                assert!(!has_dn_position(&core));
                assert!(
                    !core
                        .positions
                        .open_positions()
                        .iter()
                        .any(|p| p.token_id == "tok_up"),
                    "opposite ask rising must leave via the direct SELL at once"
                );
            }
        }
    }

    #[test]
    fn stop_hedge_never_waits_when_it_would_delay_the_stop() {
        // Near expiry: not enough runway for a maker wait -> taker at once.
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_stop_hedge_books(&mut core, 10_000);
        let timeout = core.config.positions.exit.hedge_stop_maker_timeout_ms;
        let now = 300_000 - HEDGE_EXIT_MIN_TIME_LEFT_MS - 2 * timeout + 1;
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.30), dec!(100))],
            vec![(dec!(0.32), dec!(100))],
            now,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.68), dec!(100))],
            vec![(dec!(0.70), dec!(100))],
            now,
        );
        core.submit_exit_jobs(vec![make_stop_job(&pos_id)], now);
        assert!(stop_maker_orders(&core).is_empty());
        assert!(
            has_dn_position(&core),
            "near expiry the taker hedge goes straight out"
        );

        // Knob off: the original taker behaviour, byte for byte.
        let mut core = make_dry_core_with_balance(dec!(100), true);
        core.config.positions.exit.hedge_stop_maker_timeout_ms = 0;
        let pos_id = seed_stop_hedge_books(&mut core, 10_000);
        core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_000);
        assert!(stop_maker_orders(&core).is_empty());
        assert!(has_dn_position(&core));

        // Hollow held bid (flash dump): no queueing, taker at once.
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_stop_hedge_books(&mut core, 10_000);
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.30), dec!(5))],
            vec![(dec!(0.32), dec!(100))],
            10_000,
        );
        core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_000);
        assert!(stop_maker_orders(&core).is_empty());
        assert!(has_dn_position(&core));
    }

    #[test]
    fn stop_hedge_maker_is_skipped_when_pair_would_cost_a_dollar_or_more() {
        // Entry 0.50 + quote 0.69 = 1.19 >= 1.00: never rest a loss-locking
        // pair as a maker; the taker edge test alone decides.
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.10), dec!(50))],
            vec![(dec!(0.12), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.68), dec!(100))],
            vec![(dec!(0.70), dec!(100))],
            10_000,
        );
        core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_000);
        assert!(stop_maker_orders(&core).is_empty());
        assert!(core.hedge_stop_maker_started.is_empty());
    }

    #[test]
    fn profit_hedge_maker_places_resting_zero_fee_opposite_buy_and_cleans_up_on_loss() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        core.config.positions.exit.take_profit_pct = dec!(50); // TP held = 0.75 -> opp = 0.25
        let _pos_id = seed_open_up_position(&mut core, dec!(20));
        // Held UP rallied from 0.50 -> 0.65 (+30% in profit); DOWN ask is 0.36.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.65), dec!(50))],
            vec![(dec!(0.66), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.34), dec!(50))],
            vec![(dec!(0.36), dec!(50))],
            10_000,
        );
        core.sync_hedge_exit_makers(10_000);
        let live_makers: Vec<_> = core
            .ome
            .live_for("tok_dn", Side::Buy)
            .into_iter()
            .filter(|o| o.internal_key.starts_with("exit-hedge-maker:"))
            .collect();
        assert_eq!(
            live_makers.len(),
            1,
            "should place 1 resting Maker BUY on tok_dn"
        );
        assert_eq!(live_makers[0].mode, FillPolicy::Maker);
        assert_eq!(live_makers[0].price, dec!(0.25));
        assert_eq!(live_makers[0].size, dec!(20));

        // Now UP drops back underwater to 0.45 -> Maker BUY must be cancelled to free cash.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.45), dec!(50))],
            vec![(dec!(0.46), dec!(50))],
            12_000,
        );
        core.sync_hedge_exit_makers(12_000);
        let live_after = core.ome.live_for("tok_dn", Side::Buy);
        assert!(
            live_after.is_empty(),
            "resting exit-hedge-maker must cancel immediately when position drops out of profit"
        );
    }

    #[test]
    fn profit_hedge_maker_cancels_and_escalates_to_taker_hedge_on_stop_loss() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        core.config.positions.exit.take_profit_pct = dec!(50);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // 1. Position enters profit -> resting exit-hedge-maker placed on tok_dn @ 0.25
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.65), dec!(50))],
            vec![(dec!(0.66), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.34), dec!(50))],
            vec![(dec!(0.36), dec!(50))],
            10_000,
        );
        core.sync_hedge_exit_makers(10_000);
        assert_eq!(core.ome.live_for("tok_dn", Side::Buy).len(), 1);

        // 2. Sudden flash dump! UP bid collapses to 0.10, DOWN ask jumps to 0.78.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.10), dec!(50))],
            vec![(dec!(0.22), dec!(50))],
            11_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.76), dec!(50))],
            vec![(dec!(0.78), dec!(50))],
            11_000,
        );
        // Stop-loss fires: must cancel the resting Maker BUY and immediately
        // fill the Taker hedge-exit BUY on tok_dn!
        let job = make_stop_job(&pos_id);
        core.submit_exit_jobs(vec![job], 11_000);
        assert!(
            core.ome.live_for("tok_dn", Side::Buy).is_empty(),
            "resting Maker BUY must be retired and Taker BUY filled"
        );
        let has_dn_pos = core
            .positions
            .open_positions()
            .iter()
            .any(|p| p.token_id == "tok_dn" && p.shares == dec!(20));
        assert!(
            has_dn_pos,
            "Taker hedge-exit BUY must fill immediately after cancelling resting Maker"
        );
    }

    #[test]
    fn hedge_exit_tie_prefers_hedge_for_stop_but_sell_for_take_profit() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // Exact price tie: held bid = 0.25, opposite ask = 0.75 (1 - 0.75 = 0.25;
        // symmetric fee at p and 1-p -> identical net proceeds).
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.25), dec!(100))],
            vec![(dec!(0.26), dec!(100))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.74), dec!(100))],
            vec![(dec!(0.75), dec!(100))],
            10_000,
        );
        // Entry 0.50 + opp 0.75 + fee >= 1.00: the pair can only Merge at a
        // loss, so a tie must sell the held leg (no second taker fee).
        let stop_job = make_stop_job(&pos_id);
        assert!(
            core.try_build_hedge_exit_order(&stop_job, dec!(20), 10_000)
                .is_none(),
            "emergency StopLoss on a loss-locking pair (A+B >= 1.00) must sell the held leg on a tie"
        );
        // Same tie on a cheap entry (A+B < 1.00) still routes to the hedge.
        let cheap = core.positions.open(
            OpenParams {
                strategy: "trend_follow".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Up,
                token_id: "tok_up".into(),
                condition_id: "cond_btc_5m_cheap".into(),
                entry_price: dec!(0.20),
                was_maker: true,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_dn".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            1_000,
        );
        core.positions.apply_entry_fill(
            &cheap.id,
            dec!(20),
            dec!(0.20),
            Decimal::ZERO,
            OrderRole::Maker,
        );
        let mut cheap_job = make_stop_job(&cheap.id);
        cheap_job.condition_id = "cond_btc_5m_cheap".into();
        assert!(
            core.try_build_hedge_exit_order(&cheap_job, dec!(20), 10_000)
                .is_some(),
            "emergency StopLoss on a profitable pair (A+B < 1.00) still prefers the hedge on a tie"
        );
        let mut tp_job = make_stop_job(&pos_id);
        tp_job.reason = ExitReason::TakeProfit;
        assert!(
            core.try_build_hedge_exit_order(&tp_job, dec!(20), 10_000)
                .is_none(),
            "profit-side TakeProfit must require strictly better net proceeds than direct SELL"
        );
    }

    #[test]
    fn profit_hedge_maker_skips_penny_floor_below_three_cents() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        core.config.positions.exit.take_profit_pct = dec!(35);
        // High-probability position entered at 0.85 -> TP held clamps to 0.99 -> tp_opp = 0.01.
        let pos = core.positions.open(
            OpenParams {
                strategy: "trend_follow".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Up,
                token_id: "tok_up".into(),
                condition_id: "cond_btc_5m".into(),
                entry_price: dec!(0.85),
                was_maker: true,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_dn".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            1_000,
        );
        core.positions.apply_entry_fill(
            &pos.id,
            dec!(10),
            dec!(0.85),
            Decimal::ZERO,
            OrderRole::Maker,
        );
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.95), dec!(50))],
            vec![(dec!(0.96), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.04), dec!(50))],
            vec![(dec!(0.05), dec!(50))],
            10_000,
        );
        core.sync_hedge_exit_makers(10_000);
        assert!(
            core.ome.live_for("tok_dn", Side::Buy).is_empty(),
            "must not place $0.01-$0.02 penny opposite-leg Maker BUY on near-certain winners"
        );
    }

    #[test]
    fn locked_hedge_exit_pair_does_not_block_same_asset_entry_cap() {
        let mut cfg = CoreConfig {
            dry_seed_balance: dec!(100),
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ..Default::default()
        };
        cfg.positions.exit.hedge_exit_enabled = true;
        cfg.positions.max_positions = 1;
        cfg.positions.max_positions_per_asset = 1;
        let mut core = Core::new(cfg);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // Before hedge-exit fills, BTC asset slot is full.
        assert!(
            core.positions
                .can_open_for_strategy(
                    "default",
                    Some("trend_follow"),
                    Some("BTC"),
                    Some(SignalDirection::Up),
                    10_000,
                )
                .is_err()
        );
        // Flash-dump stop-loss fills the opposite leg (tok_dn, 20 shares).
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.10), dec!(50))],
            vec![(dec!(0.22), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.76), dec!(50))],
            vec![(dec!(0.78), dec!(50))],
            10_000,
        );
        core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_000);
        // Now both legs (UP 20 + DOWN 20) form a locked risk-free pair: slot is freed!
        assert!(
            core.positions
                .can_open_for_strategy(
                    "default",
                    Some("trend_follow"),
                    Some("BTC"),
                    Some(SignalDirection::Up),
                    10_500,
                )
                .is_ok(),
            "locked hedge-exit complete set must not block max_positions / max_positions_per_asset"
        );
    }

    #[test]
    fn hedge_exit_auto_merges_complete_pair_into_single_merge_outcome() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // Flash-dump stop-loss fills opposite DOWN leg (20 shares @ 0.78).
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.10), dec!(50))],
            vec![(dec!(0.22), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.76), dec!(50))],
            vec![(dec!(0.78), dec!(50))],
            10_000,
        );
        core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_000);
        assert_eq!(core.positions.open_positions().len(), 2);

        // Auto-merge burns both legs immediately into $1.00/pair collateral with ExitReason::Merge.
        core.auto_merge_hedge_exit_pairs(10_500);
        assert!(
            core.positions.open_positions().is_empty(),
            "auto-merge must close both UP and DOWN hedge-exit legs"
        );
        assert_eq!(core.positions.closed_positions().len(), 2);
        assert!(
            core.positions
                .closed_positions()
                .iter()
                .all(|t| t.exit_reason == ExitReason::Merge),
            "both merged legs must carry ExitReason::Merge so UI collapses them into one PAIR row"
        );
    }

    #[test]
    fn profit_hedge_maker_throttles_rapid_flicker_cancel_replace_loop() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        core.config.positions.exit.take_profit_pct = dec!(50);
        let _pos_id = seed_open_up_position(&mut core, dec!(20));
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.34), dec!(50))],
            vec![(dec!(0.36), dec!(50))],
            10_000,
        );
        for i in 0..20 {
            let ts = 10_000 + i * 15;
            let bid = if i % 2 == 0 { dec!(0.52) } else { dec!(0.50) };
            core.book_snapshot(
                "tok_up",
                vec![(bid, dec!(50))],
                vec![(bid + dec!(0.01), dec!(50))],
                ts,
            );
            core.sync_hedge_exit_makers(ts);
        }
        let total_orders = core
            .ome
            .all()
            .into_iter()
            .filter(|o| o.internal_key.starts_with("exit-hedge-maker:"))
            .count();
        assert_eq!(
            total_orders, 1,
            "rapid 15ms flicker must not churn exit-hedge-maker orders inside 2s cooldown"
        );
    }

    #[test]
    fn hedge_exit_profit_locks_require_edge_on_liquid_tie_but_rescue_on_hollow_bid() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // Exact tie on profitable pullback with liquid held bid: held bid = 0.60,
        // opposite ask = 0.40 (identical net proceeds -> fall back to direct SELL
        // to avoid opposite-leg Taker fee churn and unnecessary Merge cycles).
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.60), dec!(100))],
            vec![(dec!(0.61), dec!(100))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.39), dec!(100))],
            vec![(dec!(0.40), dec!(100))],
            10_000,
        );
        for reason in [
            ExitReason::TrailingStop,
            ExitReason::BreakevenLock,
            ExitReason::RatchetFloor,
        ] {
            let mut job = make_stop_job(&pos_id);
            job.reason = reason;
            assert!(
                core.try_build_hedge_exit_order(&job, dec!(20), 10_000)
                    .is_none(),
                "{reason:?} must fall back to liquid direct SELL on an exact tie"
            );
        }

        // When opposite ask offers a real net edge (0.39 -> 1c better), route to hedge BUY.
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.38), dec!(100))],
            vec![(dec!(0.39), dec!(100))],
            10_500,
        );
        let mut edge_job = make_stop_job(&pos_id);
        edge_job.reason = ExitReason::TrailingStop;
        let edge_req = core
            .try_build_hedge_exit_order(&edge_job, dec!(20), 10_500)
            .expect("TrailingStop must route to hedge BUY when net edge clears threshold");
        assert_eq!(edge_req.token_id, "tok_dn");
        assert_eq!(edge_req.side, Side::Buy);

        // When held bid book is hollow, profit-lock exits rescue immediately via hedge BUY.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.60), dec!(5))],
            vec![(dec!(0.61), dec!(100))],
            11_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.39), dec!(100))],
            vec![(dec!(0.40), dec!(100))],
            11_000,
        );
        let mut hollow_job = make_stop_job(&pos_id);
        hollow_job.reason = ExitReason::BreakevenLock;
        let hollow_req = core
            .try_build_hedge_exit_order(&hollow_job, dec!(20), 11_000)
            .expect("BreakevenLock must still rescue via hedge BUY when held bid is hollow");
        assert_eq!(hollow_req.token_id, "tok_dn");
        assert_eq!(hollow_req.side, Side::Buy);
    }

    #[test]
    fn hedge_exit_rejects_liquid_loss_reverse_merge_above_liquid_combined_cap() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // Entry = 0.50, liquid held bid = 0.17, opposite ask = 0.82 (< 0.90)
        // -> combined_cost = 0.50 + 0.82 + fee > 1.30 liquid cap.
        // Must reject loss-state Taker reverse-hedge and fall back to liquid direct SELL.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.17), dec!(100))],
            vec![(dec!(0.18), dec!(100))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.81), dec!(100))],
            vec![(dec!(0.82), dec!(100))],
            10_000,
        );
        let stop_job = make_stop_job(&pos_id);
        assert!(
            core.try_build_hedge_exit_order(&stop_job, dec!(20), 10_000)
                .is_none(),
            "liquid loss-state reverse merge above 1.30 combined cost must fall back to direct SELL"
        );
    }

    #[test]
    fn emergency_stop_hedge_evaluates_marginal_recovery_even_when_a_plus_b_exceeds_138() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        // High-price binary entry at 0.80 (common winner-confirmation entry).
        let pos = core.positions.open(
            OpenParams {
                strategy: "btc_vol_breakout_5m_taker".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Up,
                token_id: "tok_up".into(),
                condition_id: "cond_high_entry".into(),
                entry_price: dec!(0.80),
                expires_at_ms: 300_000,
                was_maker: false,
                target_exit_price: None,
                account_id: crate::model::default_account_id(),
                venue: "polymarket".into(),
                partner_token_id: "tok_dn".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            1_000,
        );
        core.positions.apply_entry_fill(
            &pos.id,
            dec!(10),
            dec!(0.80),
            Decimal::ZERO,
            OrderRole::Taker,
        );
        // Flash crash: held UP bid is thin/worse (0.35), opposite DOWN ask is 0.60
        // -> A + B = 0.80 + 0.60 = 1.40 > 1.38, but marginal hedge recovery (~0.39)
        // strictly beats direct SELL (~0.34) and rescues capital cleanly 1:1.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.35), dec!(50))],
            vec![(dec!(0.40), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.58), dec!(50))],
            vec![(dec!(0.60), dec!(50))],
            10_000,
        );
        let stop_job = make_stop_job(&pos.id);
        let req = core
            .try_build_hedge_exit_order(&stop_job, dec!(10), 10_000)
            .expect("emergency stop hedge must rescue high-entry position when marginal recovery beats direct SELL");
        assert_eq!(req.token_id, "tok_dn");
        assert_eq!(req.side, Side::Buy);
        assert_eq!(req.size, dec!(10));

        // Near-zero opposite ask (0.99 -> marginal net recovery < 0.01) must still be rejected.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.01), dec!(1))],
            vec![(dec!(0.05), dec!(50))],
            11_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.98), dec!(50))],
            vec![(dec!(0.99), dec!(50))],
            11_000,
        );
        assert!(
            core.try_build_hedge_exit_order(&stop_job, dec!(10), 11_000)
                .is_none(),
            "emergency stop hedge must reject 0.99 opposite ask recovering < 1c"
        );
    }

    #[test]
    fn profit_hedge_maker_arms_at_75_pct_and_covers_taker_entry_fee() {
        let mut core = make_dry_core_with_balance(dec!(200), true);
        // Factory backstop take_profit_pct = 100% -> for entry 0.35, base_tp_opp = 0.30.
        core.config.positions.exit.take_profit_pct = dec!(100);
        let pos = core.positions.open(
            OpenParams {
                strategy: "ask_exhaustion_5m_maker".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Up,
                token_id: "tok_up".into(),
                condition_id: "cond_btc_5m".into(),
                entry_price: dec!(0.35),
                was_maker: false,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_dn".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            1_000,
        );
        core.positions.apply_entry_fill(
            &pos.id,
            dec!(20),
            dec!(0.35),
            Decimal::ZERO,
            OrderRole::Taker,
        );

        // 1. Modest gain below +75% (+57.1%: 0.35 -> 0.55, opp_ask = 0.46):
        //    stays patiently at base_tp_opp (0.30) without capping normal breathing.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.55), dec!(100))],
            vec![(dec!(0.56), dec!(100))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.44), dec!(100))],
            vec![(dec!(0.46), dec!(100))],
            10_000,
        );
        core.sync_hedge_exit_makers(10_000);
        let m1 = core.ome.live_for("tok_dn", Side::Buy);
        assert_eq!(m1.len(), 1);
        assert_eq!(m1[0].price, dec!(0.30));

        // 2. Once gain hits >= +75% (+77.1%: 0.35 -> 0.62, opp_ask = 0.39),
        //    immediately steps 0%-fee Maker BUY to opp_ask - 0.01 = 0.38 while
        //    momentum pushes into the passive bid (no dead pullback wait).
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.62), dec!(100))],
            vec![(dec!(0.63), dec!(100))],
            13_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.37), dec!(100))],
            vec![(dec!(0.39), dec!(100))],
            13_000,
        );
        core.sync_hedge_exit_makers(13_000);
        let m_armed = core.ome.live_for("tok_dn", Side::Buy);
        assert_eq!(m_armed.len(), 1);
        assert_eq!(m_armed[0].price, dec!(0.38));

        // 3. Entry-fee guard: when a Taker entry at 0.24 (fee ~0.013/share)
        //    rallies >= +75% (+79.2% at 0.43) and then pulls back to 0.25 (opp_ask = 0.76),
        //    max_profit_opp must subtract entry_fee_per_share so the resting
        //    Maker BUY caps at 0.74 (not 0.75) and never fills at a net loss.
        let mut core_fee = make_dry_core_with_balance(dec!(200), true);
        core_fee.config.positions.exit.take_profit_pct = dec!(100);
        let pos_fee = core_fee.positions.open(
            OpenParams {
                strategy: "obi_pressure_5m_maker".into(),
                asset: "ETH".into(),
                direction: SignalDirection::Up,
                token_id: "tok_up".into(),
                condition_id: "cond_eth_fee".into(),
                entry_price: dec!(0.24),
                was_maker: false,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_dn".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            1_000,
        );
        let entry_fee_usd = crate::exit_policy::fee_schedule().fee_per_share(dec!(0.24)) * dec!(20);
        core_fee.positions.apply_entry_fill(
            &pos_fee.id,
            dec!(20),
            dec!(0.24),
            entry_fee_usd,
            OrderRole::Taker,
        );
        core_fee.book_snapshot(
            "tok_up",
            vec![(dec!(0.43), dec!(100))],
            vec![(dec!(0.44), dec!(100))],
            5_000,
        );
        let books = &core_fee.books;
        let peak_books = |tok: &str| {
            books
                .get(tok)
                .map(|b| crate::exit_policy::BookView::from_book(b, b.received_ms))
        };
        core_fee.positions.valuate(&peak_books, 5_000);
        core_fee.book_snapshot(
            "tok_up",
            vec![(dec!(0.25), dec!(100))],
            vec![(dec!(0.26), dec!(100))],
            10_000,
        );
        core_fee.book_snapshot(
            "tok_dn",
            vec![(dec!(0.74), dec!(100))],
            vec![(dec!(0.76), dec!(100))],
            10_000,
        );
        core_fee.sync_hedge_exit_makers(10_000);
        let m_fee = core_fee.ome.live_for("tok_dn", Side::Buy);
        assert_eq!(m_fee.len(), 1);
        let expected_cap = (Decimal::ONE
            - dec!(0.24)
            - crate::exit_policy::fee_schedule().fee_per_share(dec!(0.24))
            - dec!(0.01))
        .round_dp(2);
        assert_eq!(m_fee[0].price, expected_cap);
        assert!(
            m_fee[0].price < dec!(0.75),
            "entry-fee guard must cap opposite Maker BUY strictly below gross breakeven 0.75, got {}",
            m_fee[0].price
        );

        // 4. Near-settlement surge (0.35 -> 0.86 >= 0.85, opp_ask = 0.15):
        //    steps passively to opp_ask - 0.01 = 0.14 to lock right-tail gain at 0% fee,
        //    and auto-merges into $1.00 collateral once filled.
        let mut core_hi = make_dry_core_with_balance(dec!(200), true);
        core_hi.config.positions.exit.take_profit_pct = dec!(100);
        let pos_hi = core_hi.positions.open(
            OpenParams {
                strategy: "obi_pressure_5m_maker".into(),
                asset: "SOL".into(),
                direction: SignalDirection::Up,
                token_id: "tok_up".into(),
                condition_id: "cond_sol_5m".into(),
                entry_price: dec!(0.35),
                was_maker: false,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_dn".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            1_000,
        );
        core_hi.positions.apply_entry_fill(
            &pos_hi.id,
            dec!(20),
            dec!(0.35),
            Decimal::ZERO,
            OrderRole::Taker,
        );
        core_hi.book_snapshot(
            "tok_up",
            vec![(dec!(0.86), dec!(100))],
            vec![(dec!(0.87), dec!(100))],
            10_000,
        );
        core_hi.book_snapshot(
            "tok_dn",
            vec![(dec!(0.13), dec!(100))],
            vec![(dec!(0.15), dec!(100))],
            10_000,
        );
        core_hi.sync_hedge_exit_makers(10_000);
        let m2 = core_hi.ome.live_for("tok_dn", Side::Buy);
        assert_eq!(m2.len(), 1);
        assert_eq!(m2[0].price, dec!(0.14));

        core_hi.book_snapshot(
            "tok_up",
            vec![(dec!(0.89), dec!(100))],
            vec![(dec!(0.90), dec!(100))],
            13_000,
        );
        core_hi.book_snapshot(
            "tok_dn",
            vec![(dec!(0.10), dec!(100))],
            vec![(dec!(0.12), dec!(100))],
            13_000,
        );
        core_hi.auto_merge_hedge_exit_pairs(13_000);
        assert!(
            core_hi.positions.open_positions().is_empty(),
            "filled 0%-fee near-settlement profit-hedge maker must auto-merge into $1.00 collateral"
        );
        assert_eq!(core_hi.positions.closed_positions().len(), 2);
        assert!(
            core_hi
                .positions
                .closed_positions()
                .iter()
                .all(|t| t.exit_reason == ExitReason::Merge)
        );
    }

    #[test]
    fn submit_strategy_exits_now_auto_merges_and_never_tears_paired_hedge_exit() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let _pos_id = seed_open_up_position(&mut core, dec!(20));
        // Flash-dump book where synthetic hedge-exit BUY wins over direct SELL.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.10), dec!(50))],
            vec![(dec!(0.22), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.76), dec!(50))],
            vec![(dec!(0.78), dec!(50))],
            10_000,
        );
        let intent = crate::strategies::StrategyExitIntent {
            token_id: "tok_up".into(),
            reason: "thesis_death_exit".into(),
            use_maker: false,
            exit_price: None,
            account_id: "default".into(),
        };
        // First tick: hedge-exit BUY fills on tok_dn AND auto-merges immediately in the same call.
        core.submit_strategy_exits_now(vec![intent.clone()], 10_000);
        assert!(
            core.positions.open_positions().is_empty(),
            "submit_strategy_exits_now must auto-merge the paired hedge-exit immediately"
        );
        assert_eq!(core.positions.closed_positions().len(), 2);
        assert!(
            core.positions
                .closed_positions()
                .iter()
                .all(|t| t.exit_reason == ExitReason::Merge),
            "both legs must close via Merge, never ThesisDeathExit direct SELL"
        );

        // Second tick 25ms later with duplicate thesis_death_exit intent: no-op, zero SELLs.
        core.submit_strategy_exits_now(vec![intent], 10_025);
        assert!(
            core.ome.all().into_iter().all(|o| o.side != Side::Sell),
            "duplicate 25ms thesis_death_exit must never emit a direct SELL"
        );
    }

    #[test]
    fn submit_exit_jobs_skips_direct_sell_on_already_paired_hedge_exit_position() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // Manually open the paired opposite leg (simulating a hedge-exit fill before merge).
        let opp = core.positions.open(
            OpenParams {
                strategy: "trend_follow".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Down,
                token_id: "tok_dn".into(),
                condition_id: "cond_btc_5m".into(),
                entry_price: dec!(0.78),
                was_maker: false,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_up".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            10_000,
        );
        core.positions.apply_entry_fill(
            &opp.id,
            dec!(20),
            dec!(0.78),
            Decimal::ZERO,
            OrderRole::Taker,
        );
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.20), dec!(50))],
            vec![(dec!(0.22), dec!(50))],
            10_025,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.78), dec!(50))],
            vec![(dec!(0.80), dec!(50))],
            10_025,
        );
        // Defense-in-depth: even if submit_exit_jobs is called directly before auto-merge,
        // it must skip direct SELL instead of falling through when try_build_hedge_exit_order returns None.
        let mut job = make_stop_job(&pos_id);
        job.reason = ExitReason::ThesisDeathExit;
        core.submit_exit_jobs(vec![job], 10_025);
        assert!(
            core.ome.all().into_iter().all(|o| o.side != Side::Sell),
            "already-paired hedge-exit position must never fall through to direct SELL"
        );
        assert_eq!(
            core.positions.open_positions().len(),
            2,
            "both paired legs must remain intact for auto-merge"
        );
    }

    #[test]
    fn profit_hedge_maker_arms_on_pullback_from_35_pct_peak() {
        let mut core = make_dry_core_with_balance(dec!(200), true);
        core.config.positions.exit.take_profit_pct = dec!(100);
        let pos = core.positions.open(
            OpenParams {
                strategy: "ask_exhaustion_5m_maker".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Up,
                token_id: "tok_up".into(),
                condition_id: "cond_btc_pb".into(),
                entry_price: dec!(0.35),
                was_maker: false,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_dn".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            1_000,
        );
        core.positions.apply_entry_fill(
            &pos.id,
            dec!(20),
            dec!(0.35),
            Decimal::ZERO,
            OrderRole::Taker,
        );

        // 1. Uninterrupted rally to +60% (0.35 -> 0.56): zero pullback, stays at base_tp_opp (0.30).
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.56), dec!(100))],
            vec![(dec!(0.57), dec!(100))],
            5_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.43), dec!(100))],
            vec![(dec!(0.45), dec!(100))],
            5_000,
        );
        {
            let books = &core.books;
            let view = |tok: &str| {
                books
                    .get(tok)
                    .map(|b| crate::exit_policy::BookView::from_book(b, b.received_ms))
            };
            core.positions.valuate(&view, 5_000);
        }
        core.sync_hedge_exit_makers(5_000);
        let m1 = core.ome.live_for("tok_dn", Side::Buy);
        assert_eq!(m1.len(), 1);
        assert_eq!(m1[0].price, dec!(0.30));

        // 2. Pulls back >= 10pp from +60% peak to +48.6% (0.52, opp_ask = 0.49):
        //    pullback-stepped 0%-fee profit-hedge Maker immediately steps to opp_ask - 0.01 = 0.48.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.52), dec!(100))],
            vec![(dec!(0.53), dec!(100))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.47), dec!(100))],
            vec![(dec!(0.49), dec!(100))],
            10_000,
        );
        core.sync_hedge_exit_makers(10_000);
        let m_pb = core.ome.live_for("tok_dn", Side::Buy);
        assert_eq!(m_pb.len(), 1);
        assert_eq!(m_pb[0].price, dec!(0.48));
    }

    #[test]
    fn reversion_fade_uses_wider_profit_hedge_maker_comfort_zone() {
        let mut core = make_dry_core_with_balance(dec!(200), true);
        core.config.positions.exit.take_profit_pct = dec!(100);
        let pos = core.positions.open(
            OpenParams {
                strategy: "reversion_fade_5m_maker".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Up,
                token_id: "tok_up".into(),
                condition_id: "cond_rev_cz".into(),
                entry_price: dec!(0.35),
                was_maker: true,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_dn".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            1_000,
        );
        core.positions.apply_entry_fill(
            &pos.id,
            dec!(20),
            dec!(0.35),
            Decimal::ZERO,
            OrderRole::Maker,
        );

        // +77.1% (0.35 -> 0.62) would arm default +75% strategies, but reversion_fade
        // has a wider (120%, 65%, 15pp) comfort zone so it stays patiently at base_tp_opp (0.30).
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.62), dec!(100))],
            vec![(dec!(0.63), dec!(100))],
            5_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.37), dec!(100))],
            vec![(dec!(0.39), dec!(100))],
            5_000,
        );
        {
            let books = &core.books;
            let view = |tok: &str| {
                books
                    .get(tok)
                    .map(|b| crate::exit_policy::BookView::from_book(b, b.received_ms))
            };
            core.positions.valuate(&view, 5_000);
        }
        core.sync_hedge_exit_makers(5_000);
        let m_hold = core.ome.live_for("tok_dn", Side::Buy);
        assert_eq!(m_hold.len(), 1);
        assert_eq!(m_hold[0].price, dec!(0.30));

        // Pullback of >= 15pp from +77.1% peak (>= 65% pullback arm) to +57.1% (0.55,
        // opp_ask = 0.46) arms reversion_fade's pullback lock at opp_ask - 0.01 = 0.45.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.55), dec!(100))],
            vec![(dec!(0.56), dec!(100))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.44), dec!(100))],
            vec![(dec!(0.46), dec!(100))],
            10_000,
        );
        core.sync_hedge_exit_makers(10_000);
        let m_pb = core.ome.live_for("tok_dn", Side::Buy);
        assert_eq!(m_pb.len(), 1);
        assert_eq!(m_pb[0].price, dec!(0.45));
    }

    #[test]
    fn auto_merge_hedge_exit_pairs_scopes_merge_by_account_and_ignores_disabled_or_partial_siblings()
     {
        let acct_a = AccountId::from("default");
        let acct_b = AccountId::from("acct_b");
        let make_account = |id: &str| crate::account::Account {
            id: AccountId::from(id),
            name: id.into(),
            market_type: blitzkrieg_market_api::MarketType::Prediction,
            status: crate::account::AccountStatus::Active,
            credential_keys: crate::account::CredentialKeys::default(),
            venue: "polymarket".into(),
            trading_enabled: true,
            strategies: Vec::new(),
            rounds: Vec::new(),
            assets: Vec::new(),
            opening_equity: None,
            updated_at_ms: 0,
        };
        let book = crate::account::AccountLedgers::new(
            vec![make_account("default"), make_account("acct_b")],
            acct_a.clone(),
        );
        let mut cfg = CoreConfig {
            dry_seed_balance: dec!(500),
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ..Default::default()
        };
        // Account A ("default") disables hedge-exit auto-merge; Account B enables it.
        cfg.positions.exit.hedge_exit_enabled = false;
        let mut cfg_b = cfg.positions.exit.clone();
        cfg_b.hedge_exit_enabled = true;
        let mut core = Core::with_account_book(cfg, book);
        core.config
            .positions
            .account_exit
            .insert(acct_b.as_str().to_string(), cfg_b);

        let open_leg = |core: &mut Core,
                        account_id: &AccountId,
                        condition_id: &str,
                        token_id: &str,
                        partner_id: &str,
                        direction: SignalDirection,
                        price: Decimal,
                        ts: i64| {
            let pos = core.positions.open(
                OpenParams {
                    strategy: "trend_follow".into(),
                    asset: "BTC".into(),
                    direction,
                    token_id: token_id.into(),
                    condition_id: condition_id.into(),
                    entry_price: price,
                    was_maker: true,
                    target_exit_price: None,
                    expires_at_ms: 300_000,
                    account_id: account_id.clone(),
                    venue: "polymarket".into(),
                    partner_token_id: partner_id.into(),
                    round_duration_sec: 300,
                    round_slot: 100,
                },
                ts,
            );
            core.positions.apply_entry_fill(
                &pos.id,
                dec!(10),
                price,
                Decimal::ZERO,
                OrderRole::Maker,
            );
        };

        // Case 1: Account A (disabled) inserts UP+DOWN on cond_shared first,
        // then Account B (enabled) inserts UP+DOWN on cond_shared.
        open_leg(
            &mut core,
            &acct_a,
            "cond_shared",
            "tok_up_1",
            "tok_dn_1",
            SignalDirection::Up,
            dec!(0.48),
            1_000,
        );
        open_leg(
            &mut core,
            &acct_a,
            "cond_shared",
            "tok_dn_1",
            "tok_up_1",
            SignalDirection::Down,
            dec!(0.48),
            1_001,
        );
        open_leg(
            &mut core,
            &acct_b,
            "cond_shared",
            "tok_up_1",
            "tok_dn_1",
            SignalDirection::Up,
            dec!(0.47),
            1_002,
        );
        open_leg(
            &mut core,
            &acct_b,
            "cond_shared",
            "tok_dn_1",
            "tok_up_1",
            SignalDirection::Down,
            dec!(0.47),
            1_003,
        );

        // Case 2: Account A inserts ONLY UP on cond_partial first,
        // then Account B inserts UP+DOWN on cond_partial.
        open_leg(
            &mut core,
            &acct_a,
            "cond_partial",
            "tok_up_2",
            "tok_dn_2",
            SignalDirection::Up,
            dec!(0.50),
            1_004,
        );
        open_leg(
            &mut core,
            &acct_b,
            "cond_partial",
            "tok_up_2",
            "tok_dn_2",
            SignalDirection::Up,
            dec!(0.45),
            1_005,
        );
        open_leg(
            &mut core,
            &acct_b,
            "cond_partial",
            "tok_dn_2",
            "tok_up_2",
            SignalDirection::Down,
            dec!(0.45),
            1_006,
        );

        core.auto_merge_hedge_exit_pairs(10_000);

        // Account B merged all 4 of its legs across both conditions; Account A's 3 legs stay open.
        assert_eq!(core.positions.open_positions().len(), 3);
        assert!(
            core.positions
                .open_positions()
                .iter()
                .all(|p| p.account_id == acct_a),
            "only disabled account A's legs should remain open"
        );
        assert_eq!(core.positions.closed_positions().len(), 4);
        assert!(
            core.positions
                .closed_positions()
                .iter()
                .all(|c| c.account_id == acct_b && c.exit_reason == ExitReason::Merge),
            "only enabled account B's pairs should close via Merge"
        );
    }

    #[test]
    fn auto_exits_disabled_skips_hedge_exit_makers_and_auto_merge_on_tick() {
        let mut cfg = CoreConfig {
            dry_seed_balance: dec!(200),
            auto_exits_enabled: false,
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ..Default::default()
        };
        cfg.positions.exit.hedge_exit_enabled = true;
        cfg.positions.exit.take_profit_pct = dec!(50);
        let mut core = Core::new(cfg);

        // Seed a profitable single UP position that would trigger sync_hedge_exit_makers when auto_exits_enabled=true.
        let _up_id = seed_open_up_position(&mut core, dec!(20));
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.65), dec!(50))],
            vec![(dec!(0.66), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.34), dec!(50))],
            vec![(dec!(0.36), dec!(50))],
            10_000,
        );

        core.tick(10_000).expect("tick succeeds");
        assert!(
            core.ome.all().is_empty(),
            "auto_exits_enabled=false must not place automatic exit-hedge-maker orders on tick"
        );

        // Now add the paired DOWN leg on the same condition; tick must NOT auto-merge while auto_exits_enabled=false.
        let dn = core.positions.open(
            OpenParams {
                strategy: "trend_follow".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Down,
                token_id: "tok_dn".into(),
                condition_id: "cond_btc_5m".into(),
                entry_price: dec!(0.36),
                was_maker: true,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_up".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            10_500,
        );
        core.positions.apply_entry_fill(
            &dn.id,
            dec!(20),
            dec!(0.36),
            Decimal::ZERO,
            OrderRole::Maker,
        );

        core.tick(11_000).expect("tick succeeds");
        assert_eq!(
            core.positions.open_positions().len(),
            2,
            "auto_exits_enabled=false must not auto-merge hedge-exit pairs on tick"
        );
        assert!(core.positions.closed_positions().is_empty());
        assert!(core.ome.all().is_empty());
    }

    #[test]
    fn hedge_exit_rejects_taker_when_opp_book_impact_exceeds_cap() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // Held UP bid collapsed to 0.10.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.10), dec!(50))],
            vec![(dec!(0.22), dec!(50))],
            10_000,
        );
        // Opposite DOWN ask has thin top 2 shares at 0.72 and 50 shares at 0.82:
        // VWAP for 20 shares = (2*0.72 + 18*0.82)/20 = 0.81 -> impact 0.09 > 0.05 cap.
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.70), dec!(50))],
            vec![(dec!(0.72), dec!(2)), (dec!(0.82), dec!(50))],
            10_000,
        );
        let job = make_stop_job(&pos_id);
        assert!(
            core.try_build_hedge_exit_order(&job, dec!(20), 10_000)
                .is_none(),
            "Taker hedge-exit must reject when opposite-leg sweep impact exceeds 5c cap"
        );
    }

    #[test]
    fn hedge_exit_rejects_taker_when_combined_cost_exceeds_cap_and_posts_maker_escape_on_hollow_bid()
     {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // Held UP bid book is hollow (only 2 shares < 20 needed).
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.08), dec!(2))],
            vec![(dec!(0.15), dec!(50))],
            10_000,
        );
        // Opposite DOWN ask is 0.92 -> combined cost 0.50 + 0.92 + fee > 1.38 cap.
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.90), dec!(50))],
            vec![(dec!(0.92), dec!(50))],
            10_000,
        );
        let job = make_stop_job(&pos_id);
        assert!(
            core.try_build_hedge_exit_order(&job, dec!(20), 10_000)
                .is_none(),
            "Taker hedge-exit must reject when combined cost exceeds 1.38 cap on hollow bid"
        );
        // submit_exit_jobs must fall back to 0%-fee post-only Maker escape on tok_dn
        // capped at min(0.92 - 0.01, 1.38 - 0.50 - 0.01) = 0.87.
        core.submit_exit_jobs(vec![job], 10_000);
        let escapes: Vec<_> = core
            .ome
            .live_for("tok_dn", Side::Buy)
            .into_iter()
            .filter(|o| o.internal_key.starts_with("exit-hedge-escape:"))
            .collect();
        assert_eq!(
            escapes.len(),
            1,
            "should post 1 Maker escape order on tok_dn"
        );
        assert_eq!(escapes[0].mode, FillPolicy::Maker);
        assert_eq!(escapes[0].price, dec!(0.87));
        assert_eq!(escapes[0].size, dec!(20));
        assert!(
            core.ome.live_for("tok_up", Side::Sell).is_empty(),
            "must not dump direct SELL into hollow bid once Maker escape is posted"
        );
    }

    #[test]
    fn hedge_exit_maker_escape_cleans_up_when_position_closes_or_pairs() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.08), dec!(2))],
            vec![(dec!(0.15), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.90), dec!(50))],
            vec![(dec!(0.92), dec!(50))],
            10_000,
        );
        core.submit_exit_jobs(vec![make_stop_job(&pos_id)], 10_000);
        assert_eq!(core.ome.live_for("tok_dn", Side::Buy).len(), 1);

        // While position is still open & underwater, sync_hedge_exit_makers must KEEP the escape order.
        core.sync_hedge_exit_makers(11_000);
        assert_eq!(
            core.ome.live_for("tok_dn", Side::Buy).len(),
            1,
            "underwater Maker escape must remain resting while held position is still open"
        );

        // Once paired with an opposite leg, sync_hedge_exit_makers must cancel the escape order.
        let opp = core.positions.open(
            OpenParams {
                strategy: "trend_follow".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Down,
                token_id: "tok_dn".into(),
                condition_id: "cond_btc_5m".into(),
                entry_price: dec!(0.87),
                was_maker: true,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_up".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            12_000,
        );
        core.positions.apply_entry_fill(
            &opp.id,
            dec!(20),
            dec!(0.87),
            Decimal::ZERO,
            OrderRole::Maker,
        );
        core.sync_hedge_exit_makers(12_500);
        assert!(
            core.ome.live_for("tok_dn", Side::Buy).is_empty(),
            "Maker escape must cancel immediately once position becomes paired"
        );
    }

    #[test]
    fn hedge_exit_and_maker_escape_reject_expired_positions_and_dust_opposite_books() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(20));
        // Position expires_at_ms is 300_000. At now_ms = 306_000 (+6s post-expiry),
        // neither Taker hedge-exit nor Maker escape may build a BUY order.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.08), dec!(2))],
            vec![(dec!(0.15), dec!(50))],
            306_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.76), dec!(50))],
            vec![(dec!(0.78), dec!(50))],
            306_000,
        );
        let job = make_stop_job(&pos_id);
        assert!(
            core.try_build_hedge_exit_order(&job, dec!(20), 306_000)
                .is_none(),
            "expired position must never build a Taker hedge-exit BUY"
        );
        assert!(
            core.try_build_hedge_maker_escape_order(&job, dec!(20), 306_000)
                .is_none(),
            "expired position must never build a Maker hedge-escape BUY"
        );

        // Before expiry (10_000), a dust opposite-leg ask ($0.001 or $0.02) must
        // also be rejected by MIN_BUY_PRICE_FLOOR.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.10), dec!(2))],
            vec![(dec!(0.20), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.001), dec!(50))],
            vec![(dec!(0.001), dec!(5000))],
            10_000,
        );
        assert!(
            core.try_build_hedge_exit_order(&job, dec!(20), 10_000)
                .is_none(),
            "dust opposite ask ($0.001 < $0.03) must never build a Taker hedge-exit BUY"
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.01), dec!(50))],
            vec![(dec!(0.02), dec!(5000))],
            10_000,
        );
        assert!(
            core.try_build_hedge_exit_order(&job, dec!(20), 10_000)
                .is_none(),
            "dust opposite ask ($0.02 < $0.03) must never build a Taker hedge-exit BUY"
        );
    }

    #[test]
    fn hedge_exit_enforces_near_expiry_cutoff_tight_limit_and_1_to_1_share_cap() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        let pos_id = seed_open_up_position(&mut core, dec!(5));
        let job = make_stop_job(&pos_id);

        // Opposite book has deep $0.08 liquidity AND a resting $0.99 tail ask.
        // Before the walk_marketable fix, opp_worst_ask returned $0.99 and
        // submitted a $0.99 FAK BUY that blew up Polymarket makerAmount.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.08), dec!(2))],
            vec![(dec!(0.15), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.06), dec!(50))],
            vec![(dec!(0.08), dec!(500)), (dec!(0.99), dec!(500))],
            10_000,
        );
        let req = core
            .try_build_hedge_exit_order(&job, dec!(10), 10_000)
            .expect("valid mid-round hedge exit must build");
        assert_eq!(
            req.size,
            dec!(5),
            "hedge BUY size must be strictly clamped 1:1 to held position shares (5, not 10)"
        );
        assert!(
            req.price <= dec!(0.13),
            "opp_limit must track true touched ask ($0.08 + slip), NEVER $0.99 tail ask: got {}",
            req.price
        );

        // Inside final 15s before expiry (expires_at_ms = 300_000, now_ms = 290_000 -> 10s left):
        // Taker hedge-exit and Maker escape must both refuse.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.08), dec!(2))],
            vec![(dec!(0.15), dec!(50))],
            290_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.76), dec!(50))],
            vec![(dec!(0.78), dec!(50))],
            290_000,
        );
        assert!(
            core.try_build_hedge_exit_order(&job, dec!(5), 290_000)
                .is_none(),
            "near-expiry (<15s) position must not submit Taker hedge-exit BUY"
        );
        assert!(
            core.try_build_hedge_maker_escape_order(&job, dec!(5), 290_000)
                .is_none(),
            "near-expiry (<15s) position must not submit Maker hedge-escape BUY"
        );

        // Post-expiry strategy ThesisDeathExit intent must produce ZERO ExitJobs.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.99), dec!(50))],
            vec![(dec!(0.999), dec!(50))],
            301_318,
        );
        let mut has_job = HashSet::new();
        let jobs = core.exit_jobs_from_strategy_intents(
            vec![crate::strategies::StrategyExitIntent {
                token_id: "tok_up".into(),
                reason: "thesis_death_exit".into(),
                use_maker: false,
                exit_price: None,
                account_id: "default".into(),
            }],
            &mut has_job,
            301_318,
        );
        assert!(
            jobs.is_empty(),
            "post-expiry strategy exit intent must produce zero ExitJobs"
        );
    }

    #[test]
    fn partial_opposite_fill_does_not_suppress_stoploss_on_naked_shares() {
        let mut core = make_dry_core_with_balance(dec!(500), true);
        let up_id = seed_open_up_position(&mut core, dec!(113));
        // Simulate a partial 31.59-share opposite-leg fill (e.g. partial Maker
        // fill leaving 81.41 naked UP shares uncovered).
        let dn_pos = core.positions.open(
            OpenParams {
                strategy: "trend_follow".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Down,
                token_id: "tok_dn".into(),
                condition_id: "cond_btc_5m".into(),
                entry_price: dec!(0.40),
                was_maker: true,
                target_exit_price: None,
                expires_at_ms: 300_000,
                account_id: crate::model::default_account_id(),
                venue: String::new(),
                partner_token_id: "tok_up".into(),
                round_duration_sec: 300,
                round_slot: 100,
            },
            2_000,
        );
        core.positions.apply_entry_fill(
            &dn_pos.id,
            dec!(31.59),
            dec!(0.40),
            Decimal::ZERO,
            OrderRole::Maker,
        );

        let up_open = core
            .positions
            .open_positions()
            .iter()
            .find(|p| p.id == up_id)
            .cloned()
            .expect("up position open");
        let dn_open = core
            .positions
            .open_positions()
            .iter()
            .find(|p| p.id == dn_pos.id)
            .cloned()
            .expect("down position open");

        // Dominant UP leg still has 81 naked shares -> MUST NOT be treated as paired!
        assert!(!core.is_already_paired_hedge_exit_position(&up_open));
        assert_eq!(core.partial_naked_close_shares(&up_open), Some(dec!(81)));
        // Smaller DOWN leg is fully covered by UP -> MUST stay protected as paired!
        assert!(core.is_already_paired_hedge_exit_position(&dn_open));
        assert_eq!(core.partial_naked_close_shares(&dn_open), Some(dec!(0)));

        // A StopLoss hedge order for UP must cover strictly the 81 naked shares.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.10), dec!(200))],
            vec![(dec!(0.18), dec!(200))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.78), dec!(200))],
            vec![(dec!(0.80), dec!(200))],
            10_000,
        );
        let job = make_stop_job(&up_id);
        let req = core
            .try_build_hedge_exit_order(&job, dec!(113), 10_000)
            .expect("partial opposite fill must still allow StopLoss hedge on naked remainder");
        assert_eq!(req.token_id, "tok_dn");
        assert_eq!(req.size, dec!(81));

        // Strategy thesis_death intent on UP must carry close_shares = Some(81)
        // and produce zero jobs on fully-covered DOWN.
        let mut has_job = HashSet::new();
        let jobs = core.exit_jobs_from_strategy_intents(
            vec![
                crate::strategies::StrategyExitIntent {
                    token_id: "tok_up".into(),
                    reason: "thesis_death_exit".into(),
                    use_maker: false,
                    exit_price: None,
                    account_id: "default".into(),
                },
                crate::strategies::StrategyExitIntent {
                    token_id: "tok_dn".into(),
                    reason: "thesis_death_exit".into(),
                    use_maker: false,
                    exit_price: None,
                    account_id: "default".into(),
                },
            ],
            &mut has_job,
            10_000,
        );
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].token, "tok_up");
        assert_eq!(jobs[0].close_shares, Some(dec!(81)));
    }

    #[test]
    fn liquidity_aware_partial_stop_loss_exits_71_shares_across_partial_depth_then_remaining() {
        let mut core = make_dry_core_with_balance(dec!(100), false);
        let pos_id = seed_open_up_position(&mut core, dec!(71));
        // Only 67.34 shares of bid depth available at $0.25 (< 71 held shares).
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.25), dec!(67.34))],
            vec![(dec!(0.27), dec!(100))],
            10_000,
        );
        let job = make_stop_job(&pos_id);
        core.submit_exit_jobs(vec![job], 10_000);

        // Must submit 67 integer shares (never reject whole 71-share exit),
        // fill 67 shares immediately, and leave 4 shares open for follow-up exit.
        let remaining: Decimal = core
            .positions
            .open_positions()
            .iter()
            .filter(|p| p.id == pos_id)
            .map(|p| p.shares)
            .sum();
        assert_eq!(
            remaining,
            dec!(4),
            "71-share stop-loss with 67.34 bid depth must fill 67 integer shares and leave 4 open"
        );
        assert!(
            !core.exit_audit_logger().tail_recent(10).is_empty(),
            "partial stop-loss submission must emit durable exit audit records"
        );

        // Fresh liquidity arrives for the remaining 4 shares -> second exit closes to 0.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.24), dec!(20))],
            vec![(dec!(0.26), dec!(100))],
            11_000,
        );
        let mut job2 = make_stop_job(&pos_id);
        job2.price = dec!(0.24);
        job2.internal_key = "exit:default:tok_up:StopLoss:rem".into();
        core.submit_exit_jobs(vec![job2], 11_000);
        let remaining_after: Decimal = core
            .positions
            .open_positions()
            .iter()
            .filter(|p| p.id == pos_id)
            .map(|p| p.shares)
            .sum();
        assert_eq!(
            remaining_after,
            Decimal::ZERO,
            "follow-up stop-loss must exit the remaining 4 shares cleanly"
        );
    }

    #[test]
    fn local_simulator_fak_partial_fill_on_closing_taker_sell() {
        let mut core = make_dry_core_with_balance(dec!(100), false);
        let pos_id = seed_open_up_position(&mut core, dec!(71));
        // Bid book only has 50 shares at $0.25; direct closing Taker SELL for 71
        // shares must execute FAK partial-fill semantics (fill 50, cancel 21 remainder)
        // matching Live Polymarket SdkOrderType::FAK.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.25), dec!(50))],
            vec![(dec!(0.27), dec!(100))],
            10_000,
        );
        let req = OrderRequest {
            token_id: "tok_up".into(),
            condition_id: "cond_btc_5m".into(),
            side: Side::Sell,
            mode: FillPolicy::Taker,
            price: dec!(0.22),
            size: dec!(71),
            internal_key: "exit:default:tok_up:StopLoss:fak".into(),
            strategy: "trend_follow".into(),
            asset: "BTC".into(),
            direction: "up".into(),
            round_slot: 0,
            account_id: crate::model::default_account_id(),
        };
        let (oid, status) = core
            .place(req, 0, 10_000)
            .expect("FAK partial close must succeed");
        assert_eq!(status, crate::model::OrderStatus::Cancelled);
        let tracked = core.ome.get(&oid).expect("order tracked in OME");
        assert_eq!(tracked.filled_size, dec!(50));
        let remaining: Decimal = core
            .positions
            .open_positions()
            .iter()
            .filter(|p| p.id == pos_id)
            .map(|p| p.shares)
            .sum();
        assert_eq!(
            remaining,
            dec!(21),
            "FAK partial close of 71 shares against 50-share bid must leave 21 shares open"
        );
    }

    #[test]
    fn profit_hedge_maker_skips_high_prob_holder_entries_to_preserve_settlement_upside() {
        let mut core = make_dry_core_with_balance(dec!(200), true);
        core.positions.set_holder_stop_overrides(
            [("btc_vol_breakout_5m_taker".into(), dec!(60))]
                .into_iter()
                .collect(),
        );
        let mut req = OrderRequest {
            token_id: "tok_up".into(),
            condition_id: "cond_btc_5m".into(),
            side: Side::Buy,
            mode: FillPolicy::Taker,
            price: dec!(0.88),
            size: dec!(20),
            internal_key: "entry:default:tok_up:hi".into(),
            strategy: "btc_vol_breakout_5m_taker".into(),
            asset: "BTC".into(),
            direction: "up".into(),
            round_slot: 0,
            account_id: crate::model::default_account_id(),
        };
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.87), dec!(100))],
            vec![(dec!(0.88), dec!(100))],
            5_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.10), dec!(100))],
            vec![(dec!(0.12), dec!(100))],
            5_000,
        );
        core.place(req.clone(), 0, 5_000)
            .expect("open 0.88 position");
        req.token_id = "tok_dn".into();
        // UP rallies to 0.92; opposite ask is 0.08 -> must NOT cap a 0.88 holder with passive merge.
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.92), dec!(100))],
            vec![(dec!(0.93), dec!(100))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.07), dec!(100))],
            vec![(dec!(0.08), dec!(100))],
            10_000,
        );
        core.sync_hedge_exit_makers(10_000);
        let live_makers: Vec<_> = core
            .ome
            .live_for("tok_dn", Side::Buy)
            .into_iter()
            .filter(|o| o.internal_key.starts_with("exit-hedge-maker:"))
            .collect();
        assert!(
            live_makers.is_empty(),
            "high-prob >= 0.80 hold-to-settlement entries must not post passive profit-hedge makers"
        );
    }

    #[test]
    fn prioritize_exit_jobs_orders_risk_ahead_of_alpha_and_dedups_per_position() {
        let mk_job = |pos_id: &str, origin: crate::engine_split::ExitOrigin, code: &str| ExitJob {
            position_id: pos_id.to_string(),
            token: format!("tok_{pos_id}"),
            strategy: "test_strat".to_string(),
            asset: "BTC".to_string(),
            direction: "up".to_string(),
            reason: ExitReason::StopLoss,
            internal_key: format!("exit:{pos_id}:{code}"),
            price: dec!(0.50),
            use_maker: false,
            exit_price: None,
            close_shares: None,
            exit_origin: origin,
            origin_reason_code: code.to_string(),
            account_id: AccountId::from("default"),
            condition_id: format!("cond_{pos_id}"),
        };

        let jobs = vec![
            mk_job(
                "pos_alpha_tp",
                crate::engine_split::ExitOrigin::AlphaStrategyExit,
                "alpha.exit.take_profit",
            ),
            mk_job(
                "pos_dup",
                crate::engine_split::ExitOrigin::AlphaStrategyExit,
                "alpha.exit.thesis_death",
            ),
            mk_job(
                "pos_risk_sl",
                crate::engine_split::ExitOrigin::RiskSystemicExit,
                "risk.exit.stop_loss",
            ),
            mk_job(
                "pos_dup",
                crate::engine_split::ExitOrigin::RiskSystemicExit,
                "risk.exit.hard_floor",
            ),
        ];

        let sorted = Core::prioritize_exit_jobs(jobs);
        assert_eq!(sorted.len(), 3);
        assert_eq!(sorted[0].position_id, "pos_dup");
        assert_eq!(sorted[0].origin_reason_code, "risk.exit.hard_floor");
        assert_eq!(sorted[1].position_id, "pos_risk_sl");
        assert_eq!(sorted[2].position_id, "pos_alpha_tp");
    }

    #[test]
    fn profit_hedge_maker_floors_subcent_ask_and_skips_sub_dollar_notional() {
        let open_pos = |core: &mut Core, shares: Decimal| {
            let pos = core.positions.open(
                OpenParams {
                    strategy: "trend_follow".into(),
                    asset: "HYPE".into(),
                    direction: SignalDirection::Up,
                    token_id: "tok_up".into(),
                    condition_id: "cond_hype_5m".into(),
                    entry_price: dec!(0.76),
                    was_maker: true,
                    target_exit_price: None,
                    expires_at_ms: 300_000,
                    account_id: crate::model::default_account_id(),
                    venue: String::new(),
                    partner_token_id: "tok_dn".into(),
                    round_duration_sec: 300,
                    round_slot: 100,
                },
                1_000,
            );
            core.positions.apply_entry_fill(
                &pos.id,
                shares,
                dec!(0.76),
                Decimal::ZERO,
                OrderRole::Maker,
            );
        };

        // Case A: 20 sh @ 0.76, opp ask 0.077 -> floored to 0.06 ($1.20 >= $1.00).
        let mut core_a = make_dry_core_with_balance(dec!(100), true);
        open_pos(&mut core_a, dec!(20));
        core_a.book_snapshot(
            "tok_up",
            vec![(dec!(0.94), dec!(50))],
            vec![(dec!(0.95), dec!(50))],
            10_000,
        );
        core_a.book_snapshot(
            "tok_dn",
            vec![(dec!(0.05), dec!(50))],
            vec![(dec!(0.077), dec!(50))],
            10_000,
        );
        core_a.sync_hedge_exit_makers(10_000);
        let makers_a: Vec<_> = core_a
            .ome
            .live_for("tok_dn", Side::Buy)
            .into_iter()
            .filter(|o| o.internal_key.starts_with("exit-hedge-maker:"))
            .collect();
        assert_eq!(makers_a.len(), 1);
        assert_eq!(makers_a[0].price, dec!(0.06));
        assert!(makers_a[0].price < dec!(0.077));

        // Case B: 15 sh @ 0.76, opp ask 0.047 -> floored to 0.03 ($0.45 < $1.00) -> skipped.
        let mut core_b = make_dry_core_with_balance(dec!(100), true);
        open_pos(&mut core_b, dec!(15));
        core_b.book_snapshot(
            "tok_up",
            vec![(dec!(0.95), dec!(50))],
            vec![(dec!(0.96), dec!(50))],
            10_000,
        );
        core_b.book_snapshot(
            "tok_dn",
            vec![(dec!(0.02), dec!(50))],
            vec![(dec!(0.047), dec!(50))],
            10_000,
        );
        core_b.sync_hedge_exit_makers(10_000);
        let makers_b: Vec<_> = core_b
            .ome
            .live_for("tok_dn", Side::Buy)
            .into_iter()
            .filter(|o| o.internal_key.starts_with("exit-hedge-maker:"))
            .collect();
        assert!(
            makers_b.is_empty(),
            "sub-$1.00 hedge maker order must be skipped"
        );
    }

    #[test]
    fn profit_hedge_maker_keeps_resting_order_after_partial_fill_matches_naked_shares() {
        let mut core = make_dry_core_with_balance(dec!(100), true);
        core.config.positions.exit.take_profit_pct = dec!(50);
        let _pos_id = seed_open_up_position(&mut core, dec!(22));
        core.book_snapshot(
            "tok_up",
            vec![(dec!(0.65), dec!(50))],
            vec![(dec!(0.66), dec!(50))],
            10_000,
        );
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.24), dec!(50))],
            vec![(dec!(0.36), dec!(50))],
            10_000,
        );
        core.sync_hedge_exit_makers(10_000);
        let initial: Vec<_> = core
            .ome
            .live_for("tok_dn", Side::Buy)
            .into_iter()
            .filter(|o| o.internal_key.starts_with("exit-hedge-maker:"))
            .collect();
        assert_eq!(initial.len(), 1);
        let oid1 = initial[0].order_id.clone();
        assert_eq!(initial[0].size, dec!(22));
        assert_eq!(initial[0].price, dec!(0.25));

        // Simulate a 2-share partial fill via book cross on tok_dn at 0.25.
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.24), dec!(50))],
            vec![(dec!(0.25), dec!(2))],
            11_000,
        );
        let after_fill = core.ome.get(&oid1).expect("order still tracked");
        assert!(after_fill.status.is_live());
        assert_eq!(after_fill.filled_size, dec!(2));
        let up_pos = core
            .positions
            .open_positions()
            .iter()
            .find(|p| p.token_id == "tok_up")
            .unwrap()
            .clone();
        assert_eq!(core.naked_shares_for_position(&up_pos), dec!(20));

        // Restore ask well past REPRICE_DEBOUNCE_MS; resting order must stay put.
        core.book_snapshot(
            "tok_dn",
            vec![(dec!(0.24), dec!(50))],
            vec![(dec!(0.36), dec!(50))],
            15_000,
        );
        core.sync_hedge_exit_makers(15_000);
        assert!(
            core.ome
                .get(&oid1)
                .is_some_and(|o| o.status.is_live() && !o.cancel_requested)
        );
        let total = core
            .ome
            .all()
            .into_iter()
            .filter(|o| o.internal_key.starts_with("exit-hedge-maker:"))
            .count();
        assert_eq!(
            total, 1,
            "partial fill must not trigger cancel-replace storm"
        );
    }
}
