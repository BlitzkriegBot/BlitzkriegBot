//! Zero-cost, statically dispatched order-admission pipeline.
//!
//! Decomposes the monolithic `Core::place_gated` refusal ladder into five
//! cohesive, independently auditable stages sharing a stack-only
//! [`AdmissionContext`] — zero dynamic dispatch, zero extra allocations, and
//! identical gate ordering, error codes, and exemptions.

use super::*;

/// Immutable per-order flags computed once before the admission pipeline runs.
#[derive(Debug, Clone, Copy)]
pub(super) struct AdmissionContext {
    pub(super) entry_gates: bool,
    pub(super) is_hedge_exit: bool,
    pub(super) is_hedge_taker_rescue: bool,
    pub(super) is_pair_strategy: bool,
}

impl Core {
    /// Derive the immutable [`AdmissionContext`] for one submission attempt.
    pub(super) fn build_admission_context(
        &self,
        req: &OrderRequest,
        entry_gates: bool,
        now_ms: i64,
    ) -> AdmissionContext {
        let is_hedge_exit =
            req.side == Side::Buy && crate::risk::is_hedge_exit_key(&req.internal_key);
        let is_hedge_taker_rescue = self.is_hedge_taker_rescue(req, now_ms) || is_hedge_exit;
        let is_pair_strategy = req.strategy.starts_with("pair_")
            || self
                .engine
                .as_ref()
                .is_some_and(|e| e.strategy_atomic_batch(&req.strategy));
        AdmissionContext {
            entry_gates,
            is_hedge_exit,
            is_hedge_taker_rescue,
            is_pair_strategy,
        }
    }

    /// Single authoritative predicate identifying market-neutral pair collectors,
    /// market makers, and declared atomic-batch strategies.
    pub(super) fn is_pair_collector_strategy(&self, strategy: &str) -> bool {
        crate::position::is_hedge_strategy(strategy)
            || crate::risk::bulkhead::StrategyCategory::classify(strategy)
                == crate::risk::bulkhead::StrategyCategory::MarketMaking
            || self
                .engine
                .as_ref()
                .is_some_and(|e| e.strategy_atomic_batch(strategy))
    }

    /// Count consecutive realized directional losses across ALL strategies for
    /// `account_id` within a rolling 20-minute window, returning
    /// `(consecutive_losses, distinct_strategies, latest_loss_exited_at_ms)`.
    /// Ignores market-neutral pair/hedge collectors and `ExitReason::Merge`
    /// accounting legs so normal pair merges never trip false loss streaks.
    pub(crate) fn recent_directional_loss_streak(
        &self,
        account_id: &AccountId,
        now_ms: i64,
    ) -> (u32, usize, i64) {
        const LOSS_STREAK_WINDOW_MS: i64 = 20 * 60 * 1_000;
        let mut streak = 0u32;
        let mut distinct_strategies: HashSet<&str> = HashSet::new();
        let mut latest_loss_ms = 0i64;
        for c in self.positions.closed_positions().iter().rev() {
            if c.account_id != *account_id {
                continue;
            }
            if c.exit_reason == ExitReason::Merge || self.is_pair_collector_strategy(&c.strategy) {
                continue;
            }
            if now_ms > 0
                && c.exited_at_ms > 0
                && now_ms.saturating_sub(c.exited_at_ms) > LOSS_STREAK_WINDOW_MS
            {
                break;
            }
            if c.net_pnl_usd < Decimal::ZERO {
                streak = streak.saturating_add(1);
                distinct_strategies.insert(c.strategy.as_str());
                if c.exited_at_ms > latest_loss_ms {
                    latest_loss_ms = c.exited_at_ms;
                }
            } else {
                break;
            }
        }
        (streak, distinct_strategies.len(), latest_loss_ms)
    }

    /// Single authoritative remaining-time helper for Smart-Routing & Fair-Value
    /// admission gates (prefers engine clock, falls back to round window).
    pub(super) fn round_time_left_sec(
        &self,
        req: &OrderRequest,
        round_dur_sec: i64,
        now_ms: i64,
    ) -> i64 {
        let round_dur_ms = round_dur_sec.max(1).saturating_mul(1_000);
        self.engine
            .as_ref()
            .map(|e| e.last_time_left_sec())
            .filter(|&tl| tl > 0)
            .unwrap_or_else(|| {
                if req.round_slot > 0 {
                    let round_end_ms = if req.round_slot >= crate::round_id::VENUE_TS_FLOOR {
                        req.round_slot
                            .saturating_mul(1_000)
                            .saturating_add(round_dur_ms)
                    } else {
                        (req.round_slot + 1).saturating_mul(round_dur_ms)
                    };
                    round_end_ms.saturating_sub(now_ms) / 1_000
                } else {
                    0
                }
            })
    }

    /// Universal Polymarket CLOB share-amplification guard for ALL Taker BUY
    /// orders (entries, hedge exits, rescues, escalations, pair chases):
    /// Polymarket FAK/FOK BUY orders sign `makerAmount = size * limit` USDC and
    /// spend up to that USDC budget when price-improved, filling
    /// `(size * limit) / best_ask` shares. Runs after account/breaker/collapse
    /// gates and before any reservation or venue submission.
    pub(super) fn check_taker_buy_share_amplification(
        &self,
        ctx: &AdmissionContext,
        req: &OrderRequest,
    ) -> CoreResult<()> {
        if req.side == Side::Buy
            && req.mode == FillPolicy::Taker
            && let Some(best_ask) = self
                .books
                .get(&req.token_id)
                .and_then(|b| b.best_ask())
                .filter(|px| *px > Decimal::ZERO)
        {
            let implied_max_shares = (req.size * req.price) / best_ask;
            let (max_over_ask, max_share_mult) = if ctx.is_hedge_exit {
                (Decimal::new(5, 2), Decimal::new(125, 2))
            } else {
                (Decimal::new(15, 2), Decimal::from(3))
            };
            if req.price > best_ask + max_over_ask && implied_max_shares > req.size * max_share_mult
            {
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!(
                        "taker_buy_share_amplification_guard: refusing Taker BUY on {} with limit {} vs best_ask {} (size {} could amplify to {} shares on FAK BUY)",
                        req.token_id,
                        req.price,
                        best_ask,
                        req.size,
                        implied_max_shares.round_dp(2)
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Stage 1: read-only mode, maintenance window, microstructure toxicity,
    /// latency decay, entry slippage, and rejection cooldown.
    pub(super) fn stage_pre_flight_guards(
        &mut self,
        ctx: &AdmissionContext,
        req: &OrderRequest,
        now_ms: i64,
    ) -> CoreResult<()> {
        if !self.policies.admission.execution_enabled {
            return Err(CoreError::new(
                CoreErrorCode::ReadOnlyNoExecution,
                "read-only core refuses execution: no order is registered, no \
                 simulated fill is booked and no position is opened",
            ));
        }
        // Hard market-expiry cutoff for ALL BUY orders (including hedge exits
        // and rescues): once a binary round has reached or passed expiry, its
        // order book collapses to dead-token dust (e.g. $0.001) and no BUY may
        // ever be sent to the venue. Closing SELLs remain unaffected.
        if req.side == Side::Buy {
            if let Some(market) = self.engine.as_ref().and_then(|e| {
                e.market_for_account_token(req.account_id.as_str(), &req.token_id)
                    .or_else(|| e.market_for_token(&req.token_id))
            }) && market.expires_at_ms > 0
                && now_ms >= market.expires_at_ms
            {
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!(
                        "market_expired_no_buy: refusing BUY on expired market {} (expires_at_ms={}, now_ms={}, strategy={})",
                        req.token_id, market.expires_at_ms, now_ms, req.strategy
                    ),
                ));
            }
            if req.round_slot >= crate::round_id::VENUE_TS_FLOOR {
                let dur_sec = self.round_family_of_token(req.account_id.as_str(), &req.token_id);
                let round_end_ms = crate::round_id::round_end_ms(req.round_slot, dur_sec);
                if round_end_ms > 0 && now_ms >= round_end_ms {
                    return Err(CoreError::new(
                        CoreErrorCode::RiskRejected,
                        format!(
                            "market_expired_no_buy: refusing BUY on expired round_slot {} (round_end_ms={}, dur_sec={}s, now_ms={}, strategy={})",
                            req.round_slot, round_end_ms, dur_sec, now_ms, req.strategy
                        ),
                    ));
                }
            }
        }
        // Scheduled venue maintenance-window guard: block new opening BUY
        // entries during PreDrain / InWindow / PostCooldown (including
        // escalated opening entries); exits and hedge taker rescues are exempt.
        if !ctx.is_hedge_taker_rescue {
            self.refuse_maintenance_entry(req, now_ms)?;
        }
        // Microstructure Toxicity Guard & Latency Decay Penalty: opening BUY
        // entries only — closes and market-neutral pair collectors are exempt.
        if ctx.entry_gates
            && req.side == Side::Buy
            && !crate::risk::is_close_order(req)
            && !ctx.is_pair_strategy
            && let Some(book) = self.books.get(&req.token_id)
        {
            // 1) Toxicity Guard: if best-ask sell-wall depth surged >= 10x in
            //    one tick, treat as toxic flow dumping into bids and refuse.
            if let Some(ratio) = book.ask_surge_ratio()
                && ratio >= Decimal::from(10)
            {
                let msg = format!(
                    "toxic_flow_ask_surge: best-ask depth jumped {ratio:.1}x on {} (strategy {}) — refusing opening buy",
                    req.token_id, req.strategy
                );
                self.emit_alert(blitzkrieg_market_api::SystemAlertEvent {
                    level: blitzkrieg_market_api::AlertLevel::Warn,
                    event_type: blitzkrieg_market_api::AlertEventType::SlippageRejected,
                    account_id: Some(req.account_id.as_str().to_string()),
                    venue: None,
                    message: msg.clone(),
                    timestamp_ms: now_ms,
                });
                return Err(CoreError::new(CoreErrorCode::WouldCross, msg));
            }
            // 2) Latency Decay Penalty (Taker BUY only): deduct EW-RLS expected
            //    adverse drift for this host's P90 delay; refuse if net crossing
            //    price exceeds limit. Passive Maker BUY orders always rest
            //    strictly below best_ask by design and must never be evaluated
            //    against a taker crossing condition.
            if req.mode == FillPolicy::Taker {
                let decay_bps = self.shadow_evolution.latency_edge_buffer_bps();
                if decay_bps > Decimal::ZERO
                    && let Some(best_ask) = book.best_ask()
                    && best_ask > Decimal::ZERO
                {
                    let drift = best_ask * decay_bps / Decimal::from(10_000u32);
                    if best_ask + drift > req.price {
                        return Err(CoreError::new(
                            CoreErrorCode::WouldCross,
                            format!(
                                "latency_decay_negative_edge: best_ask {best_ask} + P90 decay {drift:.4} ({decay_bps} bps) > buy limit {} (strategy {})",
                                req.price, req.strategy
                            ),
                        ));
                    }
                }
            }
        }
        // Per-account close-only guardrail (SQLite `runtime.close_only`):
        // blocks opening BUY entries (including escalated opening entries)
        // while allowing SELL exits and verified hedge rescues.
        if req.side == Side::Buy
            && !ctx.is_hedge_taker_rescue
            && !crate::risk::is_close_order(req)
            && self.config.effective_close_only(req.account_id.as_str())
        {
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                format!(
                    "account_close_only: account `{}` is in close-only mode — refusing new BUY entry for {} (SELL exits remain allowed)",
                    req.account_id, req.token_id
                ),
            ));
        }
        // Mode-agnostic strategy-level entry isolation: when a strategy is
        // explicitly listed in `entry_isolated_strategies`, freezes new
        // opening BUY entries identically in Dry and Live while preserving
        // closing SELL exits and verified hedge rescues.
        if req.side == Side::Buy
            && !ctx.is_hedge_taker_rescue
            && !crate::risk::is_close_order(req)
            && self.config.is_strategy_entry_isolated(&req.strategy)
        {
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                format!(
                    "strategy_entry_isolated: strategy `{}` is entry-isolated — refusing new BUY entry for {} (closing SELL exits and hedge rescues remain allowed)",
                    req.strategy, req.token_id
                ),
            ));
        }
        // Entry-only adverse slippage guard: reject entries whose limit pays
        // worse than live top-of-book beyond `max_slippage_tolerance` (BUY
        // above best_ask, SELL below best_bid). Passive Maker quotes placed
        // inside or behind the spread are favorable pricing, not adverse
        // slippage. Exits and risk stop-losses are NEVER blocked here. A
        // missing or empty opposite side of the book also fails closed.
        let effective_max_slip = self
            .config
            .effective_max_slippage_tolerance(req.account_id.as_str());
        if ctx.entry_gates
            && !ctx.is_hedge_taker_rescue
            && !crate::risk::is_close_order(req)
            && effective_max_slip > Decimal::ZERO
        {
            let ref_price = self
                .books
                .get(&req.token_id)
                .and_then(|book| match req.side {
                    Side::Buy => book.best_ask(),
                    Side::Sell => book.best_bid(),
                });
            match ref_price {
                Some(book_price) => {
                    let slippage = match req.side {
                        Side::Buy => (req.price - book_price).max(Decimal::ZERO),
                        Side::Sell => (book_price - req.price).max(Decimal::ZERO),
                    };
                    if slippage > effective_max_slip {
                        let msg = format!(
                            "entry slippage guard rejected {} ({:?}): order_price={} book_price={} diff={} > max={}",
                            req.token_id,
                            req.side,
                            req.price,
                            book_price,
                            slippage,
                            effective_max_slip
                        );
                        self.emit_alert(blitzkrieg_market_api::SystemAlertEvent {
                            level: blitzkrieg_market_api::AlertLevel::Warn,
                            event_type: blitzkrieg_market_api::AlertEventType::SlippageRejected,
                            account_id: Some(req.account_id.as_str().to_string()),
                            venue: None,
                            message: msg.clone(),
                            timestamp_ms: now_ms,
                        });
                        return Err(CoreError::new(CoreErrorCode::RiskRejected, msg));
                    }
                }
                None => {
                    let msg = format!(
                        "entry slippage guard rejected {} ({:?}): missing or empty opposite book",
                        req.token_id, req.side
                    );
                    return Err(CoreError::new(CoreErrorCode::RiskRejected, msg));
                }
            }
        }
        // An intent the venue just refused waits out its backoff locally —
        // re-POSTing at full tick rate is exactly the rejection storm this
        // guards against. Manual attempts are only paused while the backoff
        // window is running (≤ 30s), never permanently abandoned.
        if !ctx.is_hedge_taker_rescue
            && let Some(cd) = self.place_cooldowns.get(&req.internal_key)
            && now_ms < cd.next_ok_ms
        {
            return Err(crate::model::CoreError::new(
                blitzkrieg_market_api::CoreErrorCode::RiskRejected,
                format!(
                    "intent {} in rejection cooldown ({}ms left): {}",
                    req.internal_key,
                    cd.next_ok_ms - now_ms,
                    cd.last_error
                ),
            ));
        }
        Ok(())
    }

    /// Stage 2: account posture gate, cross-account close, cross-venue binding,
    /// duration-family subscription, venue size alignment, equity cap, systemic
    /// limits, and round-duration conflict.
    pub(super) fn stage_account_and_venue_gates(
        &mut self,
        ctx: &AdmissionContext,
        req: &mut OrderRequest,
        now_ms: i64,
    ) -> CoreResult<()> {
        // E28 Gate 2 (§9.1): the account's posture gates the place BEFORE the
        // risk gates consult equity — only `Active` places new entries; closes
        // pass every posture except `ReadOnly` (a freeze must never trap a
        // position). This is the submission-path enforcement point; the
        // arbitration pipeline carries the same check earlier for strategy
        // intents (defense in depth, one vocabulary: ACCOUNT_LIMIT).
        // Gate 2: runtime account gate (single verb). Config posture is derived
        // into AccountGates at boot and on every config write
        // (`reconcile_config_gate_for`); `account_gate_permits` is the sole
        // entry enforcement. Verified hedge rescues still pass through here so
        // `ConfigReadOnly` is never bypassed.
        self.account_gate_permits(req, now_ms)?;
        // G5: a close settles into the book that PAID for the shares — a
        // close order naming another account is refused, never re-routed.
        self.refuse_cross_account_close(req)?;
        // Account↔venue binding (first batch): an account pinned to venue V
        // may not trade a token that belongs to venue W's round market —
        // money must not leave through a book that was never wired to that
        // venue. Unbound accounts (venue == "") and orders whose token
        // belongs to no labelled live market pass untouched, so the 0.2
        // single-plugin behaviour is bit-identical. The account.switch
        // linkage (switching accounts switching the default plugin) is left
        // for the next batch — the "switch" semantics (session vs process
        // level) are still ambiguous and must not be guessed here.
        self.refuse_cross_venue_order(req)?;
        // Duration-family admission (B1c): the same account-admission chain
        // extended to the (venue, duration) axis — an order of a round-length
        // family the account has not subscribed is refused (AccountLimit),
        // closes exempt. Until B1d wires the real subscription set no account
        // declares one, so this admits everything today — the hook is placed
        // now, in position, and takes its teeth from B1d's assembly.
        self.refuse_unsubscribed_duration(req)?;
        self.refuse_unsubscribed_asset(req)?;
        self.align_order_size_for_venue(req)?;
        // Hard 1:1 share-match invariant for every synthetic hedge-exit BUY
        // (`exit-hedge:`, `exit-hedge-maker:`, `exit-hedge-escape:`): a hedge
        // leg must strictly match an open, non-expired opposite-leg position on
        // the same `(account_id, condition_id)` and may NEVER buy more shares
        // than the held leg it is hedging.
        if ctx.is_hedge_exit {
            let held_opposite_shares: Decimal = self
                .positions
                .open_positions()
                .iter()
                .filter(|p| {
                    p.account_id == req.account_id
                        && !req.condition_id.is_empty()
                        && p.condition_id == req.condition_id
                        && p.token_id != req.token_id
                        && p.shares > Decimal::ZERO
                        && (p.expires_at_ms == 0 || now_ms < p.expires_at_ms)
                })
                .map(|p| p.shares)
                .sum();
            if held_opposite_shares <= Decimal::ZERO {
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!(
                        "hedge_exit_no_held_leg: refusing hedge BUY for {} (condition={}, account={}) with no open non-expired opposite leg",
                        req.token_id, req.condition_id, req.account_id
                    ),
                ));
            }
            if req.size > held_opposite_shares {
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!(
                        "hedge_exit_size_exceeds_held_shares: refusing hedge BUY size {} > held opposite shares {} (token={}, condition={})",
                        req.size, held_opposite_shares, req.token_id, req.condition_id
                    ),
                ));
            }
        }
        // #202: the equity-relative per-order cap is a percentage of the account
        // AT SUBMISSION, so the gate is handed the live balance rather than a
        // remembered copy of it. E28: the account is the one the request names —
        // an unknown account is refused, never implicitly created.
        self.risk.check_with_equity_exempt(
            req,
            self.accounts.ledger_of(&req.account_id)?.balance(),
            ctx.is_hedge_taker_rescue,
        )?;
        // #461 Fix 2/4: the systemic nine judge EVERY opening entry here —
        // manual `orders.place` included (hedge taker rescues are exempt).
        if req.side == Side::Buy {
            let account_limits = self.risk.account_limits(req.account_id.as_str());
            if !ctx.is_hedge_taker_rescue && account_limits.any_armed() {
                // issue #983: systemic limits are per-account only — no
                // process-wide facts needed.
                // The bound stop is the discipline that will ACTUALLY fire:
                // a hold-to-settlement strategy's ladder walks the wide
                // containment width, so the cap judges on that number too
                // (the same doctrine the PHYSICS projection binds).
                //
                // issue #963: the ordinary path sizes against the WIDEST stop
                // the ramp ever produces (`time_left >= start` → the base —
                // what a fresh position's stop actually IS,
                // `decide_exit_verdict`), not the tightest. Passing 0 here
                // used to size against the 10% floor while the ladder
                // enforced the 12% base for the position's first minutes — a
                // 1.2× hole in the one hard limit the operator names. The
                // ramp only TIGHTENS with time held, so the base is the
                // always-safe worst case for any entry instant.
                let holder = self
                    .engine
                    .as_ref()
                    .is_some_and(|e| e.strategy_holds_to_settlement(&req.strategy));
                // Use the same `time_left_sec` the arbitration pipeline used (from
                // `engine.last_time_left_sec()`), so the submission gate's shrink
                // matches the pipeline's audit. Passing `i64::MAX` here always
                // resolves to the base stop %, while the pipeline may tighten the
                // stop when `time_left_sec < stop_tighten_start_sec` — that split
                // made `place_gated` re-shrink an already-shrunk entry, so the
                // audit's `approved` no longer matched the placed order's `size`.
                let time_left_sec = self
                    .engine
                    .as_ref()
                    .map(|e| e.last_time_left_sec())
                    .unwrap_or(i64::MAX);
                let exit_cfg = self.exit_config_for(&req.account_id);
                let bound_stop_pct = if ctx.is_pair_strategy {
                    Decimal::ZERO
                } else if holder {
                    crate::exit_policy::holder_effective_stop_pct(time_left_sec, &exit_cfg)
                } else {
                    crate::exit_policy::effective_stop_pct(
                        exit_cfg.stop_loss_pct,
                        time_left_sec,
                        &exit_cfg,
                    )
                };
                match crate::risk::limits::judge_entry_account(
                    account_limits,
                    req.price,
                    req.size,
                    bound_stop_pct,
                ) {
                    crate::risk::limits::EntryJudgment::Pass => {}
                    crate::risk::limits::EntryJudgment::Reduce { approved, limit } => {
                        tracing::info!(
                            strategy = %req.strategy,
                            requested = %req.size,
                            approved = %approved,
                            limit,
                            "systemic: entry shrunk at the submission gate"
                        );
                        req.size = approved;
                        self.align_order_size_for_venue(req)?;
                    }
                    crate::risk::limits::EntryJudgment::Reject { detail, .. } => {
                        return Err(CoreError::new(CoreErrorCode::RiskRejected, detail));
                    }
                }
            }
            // Issue 1140: market_decl vs account grid conflict — a market that
            // declares a duration family different from the account's anchor
            // grid (`ACCOUNT_<ID>_ROUND_DURATION_SEC`, explicitly set) must not
            // be entered. This prevents the grid pollution that caused #1139's
            // losses (config said 15m, execution traded 5m). Only applies when
            // the account has an explicit anchor; falling back to the default
            // grid is not a conflict — the market's declaration is used for
            // the family stamp (B1b three-state). Reject with both values so
            // the operator can see the mismatch.
            if req.side == Side::Buy
                && let Some(engine) = self.engine.as_ref()
                && let Some(market) =
                    engine.market_for_account_token(req.account_id.as_str(), &req.token_id)
                && let market_decl = market.round_duration_sec
                && market_decl > 0
                && let Some(account_grid) = self
                    .config
                    .account_round_durations
                    .get(req.account_id.as_str())
                && *account_grid > 0
                && market_decl != *account_grid
            {
                // Cross-venue arb spans two leg accounts that may anchor on
                // different round durations (e.g. polymarket 300s + kalshi 900s).
                // Admit the leg when it is a configured atomic cross-venue arb
                // leg and the market's duration matches the shared arb duration
                // (or legacy partner leg's grid).
                let arb_partner_grid_ok = engine.strategy_atomic_batch(&req.strategy)
                    && self.arb_leg_config.as_ref().is_some_and(|arb| {
                        let acct = req.account_id.as_str();
                        arb.leg_account_for_venue(&market.venue) == Some(acct)
                            && (arb.round_duration_sec == Some(market_decl) || {
                                let partner = if acct == arb.leg_a_account.trim() {
                                    arb.leg_b_account.trim()
                                } else {
                                    arb.leg_a_account.trim()
                                };
                                let partner_grid = self.account_round_duration(partner);
                                partner_grid == market_decl
                            })
                    });
                if !arb_partner_grid_ok {
                    return Err(CoreError::new(
                        CoreErrorCode::RiskRejected,
                        format!(
                            "round duration conflict: market `{}` declares {market_decl}s \
                             but account `{}` anchors on {account_grid}s — \
                             refuse entry (fail-closed: align the account's \
                             ACCOUNT_<ID>_ROUND_DURATION_SEC with the market's family)",
                            req.token_id,
                            req.account_id,
                            account_grid = *account_grid
                        ),
                    ));
                }
            }
        }

        Ok(())
    }

    /// Stage 3 & 4: opening-BUY risk, breaker, hedge regime, serial pair lock,
    /// same-direction round cap, Smart Routing L2/EV/regime/dedup, toxic pause,
    /// lifecycle retirement, Asian TWAP fair value negative-EV veto, and
    /// high-conviction gate. Returns the recorded fair probability (if any).
    pub(super) fn stage_entry_risk_and_smart_route(
        &mut self,
        ctx: &AdmissionContext,
        req: &OrderRequest,
        now_ms: i64,
    ) -> CoreResult<Option<Decimal>> {
        if !ctx.entry_gates || req.side != Side::Buy || ctx.is_hedge_exit {
            return Ok(None);
        }
        let direction = parse_direction(&req.direction);
        let is_pair_or_arb = self.is_pair_or_arb_entry(req, direction);
        self.check_stage3_core_risk_guards(ctx, req, now_ms, direction, is_pair_or_arb)?;
        let mut fv_prob_for_calib: Option<Decimal> = None;
        self.stage_smart_route_and_fair_value(
            req,
            now_ms,
            direction,
            is_pair_or_arb,
            true,
            &mut fv_prob_for_calib,
        )?;
        Ok(fv_prob_for_calib)
    }

    pub(super) fn check_stage3_core_risk_guards(
        &mut self,
        ctx: &AdmissionContext,
        req: &OrderRequest,
        now_ms: i64,
        direction: crate::model::SignalDirection,
        is_pair_or_arb: bool,
    ) -> CoreResult<()> {
        // Market-Making Phase 0 shadow-only fail-closed gate: block opening
        // BUY entries for `StrategyCategory::MarketMaking` strategies (e.g.
        // `passive_market_maker`) on live cores and engine-driven dry cores
        // until Slow-MM live entries are explicitly unlocked. Exits/closes
        // and historical replay backtests are never blocked here.
        if !crate::risk::is_close_intent(&req.internal_key)
            && (self
                .policies
                .admission
                .enforce_mm_shadow_gate_without_engine
                || self.engine.is_some())
        {
            self.check_market_making_live_gate(req)?;
        }
        // Adverse-selection ("falling knife") guard for high-probability
        // favorite Taker BUY entries: when a strategy submits a high-price
        // Taker BUY (>= 0.70) and the live mirrored book's best ask has
        // already collapsed >= 25% below the limit (e.g. intent 0.93 while
        // ask dropped to 0.33 or 0.06), crossing the book would buy a dead
        // outcome under the guise of "price improvement". Refuse with
        // WouldCross (does not count toward venue-reject freeze).
        // LIVE pre-flight ask-liquidity guard: if the live book has no
        // resting ask or the best ask is strictly above a Taker BUY limit,
        // a FAK/FOK order has zero executable counterparty — reject locally
        // without burning an API round-trip or triggering rejection storms.
        if self.policies.admission.enforce_taker_liquidity_preflight
            && req.mode == FillPolicy::Taker
            && let Some(book) = self.books.get(&req.token_id)
        {
            match book.best_ask() {
                None => {
                    return Err(CoreError::new(
                        CoreErrorCode::WouldCross,
                        format!(
                            "no_ask_liquidity_at_limit: empty ask book for taker buy limit {} (strategy {}, token {})",
                            req.price, req.strategy, req.token_id
                        ),
                    ));
                }
                Some(best_ask) if best_ask <= Decimal::ZERO || best_ask > req.price => {
                    return Err(CoreError::new(
                        CoreErrorCode::WouldCross,
                        format!(
                            "no_ask_liquidity_at_limit: live best ask {best_ask} exceeds taker buy limit {} (strategy {}, token {})",
                            req.price, req.strategy, req.token_id
                        ),
                    ));
                }
                Some(_) => {
                    let (crosses, depth) = book.crossing_depth(Side::Buy, req.price);
                    if !crosses || depth <= Decimal::ZERO {
                        return Err(CoreError::new(
                            CoreErrorCode::WouldCross,
                            format!(
                                "no_ask_liquidity_at_limit: zero executable ask depth at taker buy limit {} (strategy {}, token {})",
                                req.price, req.strategy, req.token_id
                            ),
                        ));
                    }
                }
            }
        }
        if !ctx.is_pair_strategy
            && req.mode == FillPolicy::Taker
            && req.price >= Decimal::new(80, 2)
            && let Some(book) = self.books.get(&req.token_id)
            && let Some(best_ask) = book.best_ask()
            && best_ask > Decimal::ZERO
            && best_ask <= req.price * Decimal::new(75, 2)
        {
            return Err(CoreError::new(
                CoreErrorCode::WouldCross,
                format!(
                    "adverse_book_collapse: live best ask {best_ask} dropped >25% below \
                         high-price taker buy limit {} (strategy {}, token {}) — refusing \
                         falling-knife entry",
                    req.price, req.strategy, req.token_id
                ),
            ));
        }
        // KI-10: only the ORDER'S OWN strategy's streak can block it — a
        // losing leg no longer vetoes every other strategy's entries.
        // Exposure-reducing hedge taker rescues are exempt so a tripped
        // breaker never traps an already-open naked leg.
        if !ctx.is_hedge_taker_rescue && self.breaker.is_halted(&req.strategy, now_ms) {
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                format!(
                    "breaker active until {} for strategy {}",
                    self.breaker.halted_until_ms(&req.strategy),
                    req.strategy
                ),
            ));
        }
        let account_breaker = crate::risk::limits::account_breaker_key(req.account_id.as_str());
        if !ctx.is_hedge_taker_rescue && self.breaker.is_halted(&account_breaker, now_ms) {
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                format!(
                    "breaker active until {} for account {}",
                    self.breaker.halted_until_ms(&account_breaker),
                    req.account_id.as_str()
                ),
            ));
        }
        let is_hedge_req = crate::position::is_hedge_strategy(&req.strategy);
        if crate::service::is_hedge_cockpit_profile(&req.strategy)
            && !ctx.is_hedge_taker_rescue
            && !crate::risk::is_close_intent(&req.internal_key)
            && !self.hedge_config.enabled
        {
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                "hedge cockpit disabled",
            ));
        }
        // Hedge Market Regime Gate (live/dry and `--auto-route` replay):
        // blocks FRESH opening `pair_*` entries during macro stress,
        // TrendShock, single-asset 6s/30s/60s/180s/300s breakout, or
        // negative-EV speculative strangle quoting (`ask_up + ask_dn > 0.995`
        // or skewed `leg_price > 0.50`), while NEVER blocking gap-fill
        // completions (`is_naked_leg_requote`), taker rescues, merges, or exits.
        let live_or_auto_route = true;
        if live_or_auto_route
            && is_hedge_req
            && !ctx.is_hedge_taker_rescue
            && !self.is_naked_leg_requote(req, now_ms)
            && !crate::risk::is_close_intent(&req.internal_key)
        {
            if let Some(reason) = self
                .hedge_regime_guard
                .blocks_fresh_entry(&req.asset, now_ms)
            {
                return Err(CoreError::new(CoreErrorCode::RiskRejected, reason));
            }
            let live_ask = self.books.get(&req.token_id).and_then(|b| b.best_ask());
            let opp_ask = self
                .engine
                .as_ref()
                .and_then(|e| e.market_for_token(&req.token_id))
                .and_then(|m| {
                    let opp_tok = if m.up_token_id == req.token_id {
                        &m.down_token_id
                    } else {
                        &m.up_token_id
                    };
                    self.books.get(opp_tok).and_then(|b| b.best_ask())
                });
            // True simultaneous dual-ask discount (`ask_up + ask_dn <= 0.995`)
            // applies to Taker cross-book entries only; passive Maker pair
            // quoting (`pair_*_5m_maker`) rests bids below the ask on normal
            // `1.00-1.02` books and is already governed by `max_pair_cost`
            // plus `blocks_fresh_entry` (TrendShock / breakout / book shock).
            let require_ask_discount = req.mode == FillPolicy::Taker
                && self.spot_panic_guard.auto_route_enabled()
                && self.hedge_config.regime_gate_enabled;
            if let Some(reason) = self.hedge_regime_guard.blocks_fresh_pair_ev(
                &req.asset,
                req.price,
                live_ask,
                opp_ask,
                require_ask_discount,
            ) {
                return Err(CoreError::new(CoreErrorCode::RiskRejected, reason));
            }
        }
        // Serial single-asset pair lock (live/dry and `--auto-route` replay, tied to regime gate):
        // at most one non-arb, non-atomic-batch `pair_*` condition may be
        // actively resting or unpaired per account at any time, preventing
        // simultaneous multi-coin blowups from a single macro candle while
        // still allowing both legs of the same condition (UP + DOWN),
        // gap-fill/rescue orders, and declared atomic_batch strategies.
        let is_atomic_batch = self
            .engine
            .as_ref()
            .is_some_and(|e| e.strategy_atomic_batch(&req.strategy));
        if live_or_auto_route
            && self.hedge_config.regime_gate_enabled
            && is_hedge_req
            && !is_atomic_batch
            && req.strategy != crate::service::helpers::ARB_STRATEGY
            && !ctx.is_hedge_taker_rescue
            && !self.is_naked_leg_requote(req, now_ms)
            && !crate::risk::is_close_intent(&req.internal_key)
            && !req.condition_id.is_empty()
        {
            let busy_order_asset = self.ome.live_orders().into_iter().find_map(|o| {
                (o.status.is_live()
                    && !o.cancel_requested
                    && o.side == Side::Buy
                    && o.account_id == req.account_id
                    && crate::position::is_hedge_strategy(&o.strategy)
                    && o.strategy != crate::service::helpers::ARB_STRATEGY
                    && !crate::risk::is_close_intent(&o.internal_key)
                    && !o.condition_id.is_empty()
                    && o.condition_id != req.condition_id)
                    .then(|| o.asset.clone())
            });
            if let Some(other_asset) = busy_order_asset {
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!(
                        "hedge_serial_pair_lock: {other_asset} 对冲挂单尚未配对完成，暂缓并发开仓 {}",
                        req.asset
                    ),
                ));
            }
            let open_pos = self.positions.open_positions();
            let busy_unpaired_asset = open_pos.iter().find_map(|p| {
                if (p.expires_at_ms > 0 && p.expires_at_ms <= now_ms)
                    || p.account_id != req.account_id
                    || !crate::position::is_hedge_strategy(&p.strategy)
                    || p.strategy == crate::service::helpers::ARB_STRATEGY
                    || p.condition_id.is_empty()
                    || p.condition_id == req.condition_id
                    || p.shares <= Decimal::ZERO
                {
                    return None;
                }
                let opp_shares: Decimal = open_pos
                    .iter()
                    .filter(|other| {
                        other.account_id == p.account_id
                            && other.condition_id == p.condition_id
                            && other.direction != p.direction
                    })
                    .map(|other| other.shares)
                    .sum();
                (p.shares != opp_shares).then(|| p.asset.clone())
            });
            if let Some(other_asset) = busy_unpaired_asset {
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!(
                        "hedge_serial_pair_lock: {other_asset} 存在未配平单腿，暂缓并发开仓 {}",
                        req.asset
                    ),
                ));
            }
        }
        if is_hedge_req
            && !ctx.is_hedge_taker_rescue
            && req.strategy != crate::service::helpers::ARB_STRATEGY
            && self.hedge_config.max_order_notional_usd > Decimal::ZERO
        {
            let order_notional = req.price * req.size;
            if order_notional > self.hedge_config.max_order_notional_usd {
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!(
                        "hedge order notional {order_notional} > max {}",
                        self.hedge_config.max_order_notional_usd
                    ),
                ));
            }
        }
        if is_hedge_req && !ctx.is_hedge_taker_rescue && self.hedge_config.max_positions > 0 {
            let hedge_live = self
                .positions
                .open_positions()
                .iter()
                .filter(|p| {
                    p.expires_at_ms > now_ms
                        && p.account_id == req.account_id
                        && crate::position::is_hedge_strategy(&p.strategy)
                })
                .count();
            if hedge_live >= self.hedge_config.max_positions {
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!("hedge max positions ({})", self.hedge_config.max_positions),
                ));
            }
        }
        if is_hedge_req
            && !ctx.is_hedge_taker_rescue
            && self.hedge_config.max_positions_per_asset > 0
        {
            let hedge_asset_live = self
                .positions
                .open_positions()
                .iter()
                .filter(|p| {
                    p.expires_at_ms > now_ms
                        && p.account_id == req.account_id
                        && p.asset == req.asset
                        && crate::position::is_hedge_strategy(&p.strategy)
                })
                .count();
            if hedge_asset_live >= self.hedge_config.max_positions_per_asset as usize {
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!("Already in {}", req.asset),
                ));
            }
        }
        if let Err(reason) = self.positions.can_open_for_strategy(
            req.account_id.as_str(),
            Some(&req.strategy),
            Some(&req.asset),
            Some(direction),
            now_ms,
        ) {
            // PAIR-COMPLETION exemption (hold-to-settlement strategies
            // only): the one-position-per-asset / max-positions gate would
            // reject the second leg or partial-fill remainder of a complete
            // set, but UP + DOWN of the SAME condition is market-neutral —
            // the pair pays $1 at settlement regardless of the outcome, so
            // it is not a doubling of exposure.
            let pair_completion = (reason.starts_with("Already in")
                || reason.starts_with("Max positions"))
                && (ctx.is_pair_strategy
                    || self
                        .engine
                        .as_ref()
                        .is_some_and(|e| e.strategy_holds_to_settlement(&req.strategy)))
                && (self.is_naked_leg_requote(req, now_ms)
                    || self.positions.open_positions().iter().any(|p| {
                        p.asset == req.asset
                            && p.condition_id == req.condition_id
                            && p.strategy == req.strategy
                            && (p.direction != direction || p.shares < req.size)
                    }));
            if !pair_completion {
                return Err(CoreError::new(CoreErrorCode::RiskRejected, reason));
            }
            tracing::info!(
                strategy = %req.strategy,
                asset = %req.asset,
                direction = req.direction,
                "pair-completion entry allowed past capacity gate (hold-to-settlement)"
            );
        }
        // Same-direction per-round correlation cap: prevents multiple
        // directional strategies from stacking 3–4 correlated BTC/ETH/SOL/XRP
        // bets in the same direction within one 5m/15m round. Market-neutral
        // pair collectors, pair-completion legs, atomic cross-venue arb legs,
        // and manual `operator` orders are exempt from rejection.
        let is_operator_manual = req.strategy.eq_ignore_ascii_case("operator");
        let is_pair_collector = |strategy: &str| self.is_pair_collector_strategy(strategy);
        let (recent_loss_streak, distinct_loss_strategies, last_loss_at_ms) =
            if !is_pair_or_arb && !is_operator_manual {
                self.recent_directional_loss_streak(&req.account_id, now_ms)
            } else {
                (0, 0, 0)
            };
        let base_same_dir_cap = self.config.positions.max_same_direction_per_round;
        let today_idx = crate::position::utc_day_index(now_ms);
        let account_day_realized: Decimal = self
            .positions
            .closed_positions()
            .iter()
            .filter(|c| {
                c.account_id == req.account_id
                    && crate::position::utc_day_index(c.exited_at_ms) == today_idx
            })
            .map(|c| c.net_pnl_usd)
            .sum();
        let acct_equity = self
            .accounts
            .ledger_of(&req.account_id)
            .ok()
            .map(|l| l.balance())
            .unwrap_or(Decimal::ZERO);
        let daily_dd_breached = acct_equity > Decimal::ZERO
            && account_day_realized < -(acct_equity * Decimal::new(2, 2));
        let regime_cap =
            if self.spot_panic_guard.is_enabled() && self.spot_panic_guard.auto_route_enabled() {
                self.spot_panic_guard
                    .effective_same_direction_cap(&req.asset, base_same_dir_cap)
            } else {
                base_same_dir_cap
            };
        let defensive_round_cap = (self.spot_panic_guard.is_enabled()
            && self.spot_panic_guard.auto_route_enabled()
            && recent_loss_streak >= 2)
            || daily_dd_breached;
        let same_dir_cap = if regime_cap > 1 && defensive_round_cap {
            1
        } else {
            regime_cap
        };
        if same_dir_cap > 0 && !is_pair_or_arb && !is_operator_manual {
            let target_slot = if req.round_slot > 0 {
                req.round_slot
            } else {
                self.books_round_slot(&req.token_id).unwrap_or(0)
            };
            let req_dur_sec = self.round_family_of_token(req.account_id.as_str(), &req.token_id);
            let req_dur_ms = req_dur_sec.max(1).saturating_mul(1_000);
            let slot_window_ms = |slot: i64, dur_ms: i64| -> (i64, i64) {
                if slot >= crate::round_id::VENUE_TS_FLOOR {
                    let start = slot.saturating_mul(1_000);
                    (start, start.saturating_add(dur_ms))
                } else {
                    let start = slot.saturating_mul(dur_ms);
                    (start, start.saturating_add(dur_ms))
                }
            };
            let (req_start_ms, req_end_ms) = if target_slot > 0 {
                slot_window_ms(target_slot, req_dur_ms)
            } else {
                (now_ms, now_ms.saturating_add(req_dur_ms))
            };
            // Count same-slot AND strictly time-overlapping cross-horizon
            // exposure (e.g. concurrent 5m + 15m + 1h same-direction crypto
            // bets) while allowing consecutive non-overlapping next rounds.
            let windows_overlap = |other_slot: i64, other_end_ms: i64, other_dur_ms: i64| -> bool {
                if target_slot == 0 || other_slot == 0 || other_slot == target_slot {
                    return true;
                }
                let (other_start, other_end) = if other_end_ms > 0 {
                    let start = if other_slot >= crate::round_id::VENUE_TS_FLOOR {
                        other_slot.saturating_mul(1_000)
                    } else {
                        other_end_ms.saturating_sub(other_dur_ms)
                    };
                    (start, other_end_ms)
                } else {
                    slot_window_ms(other_slot, other_dur_ms)
                };
                other_start < req_end_ms && req_start_ms < other_end
            };
            let open_same_dir = self
                .positions
                .open_positions()
                .iter()
                .filter(|p| {
                    let p_dur_ms = p
                        .effective_round_duration_sec(None, self.config.default_round_duration_sec)
                        .max(1)
                        .saturating_mul(1_000);
                    p.expires_at_ms > now_ms
                        && p.account_id == req.account_id
                        && p.direction == direction
                        && p_dur_ms == req_dur_ms
                        && !is_pair_collector(&p.strategy)
                        && windows_overlap(p.round_slot, p.expires_at_ms, p_dur_ms)
                })
                .count();
            let resting_same_dir = self
                .ome
                .live_orders()
                .into_iter()
                .filter(|o| {
                    let o_dur_ms = self
                        .round_family_of_token(o.account_id.as_str(), &o.token_id)
                        .max(1)
                        .saturating_mul(1_000);
                    o.side == Side::Buy
                        && o.status.is_live()
                        && !crate::risk::is_close_intent(&o.internal_key)
                        && o.internal_key != req.internal_key
                        && o.account_id == req.account_id
                        && parse_direction(&o.direction) == direction
                        && o_dur_ms == req_dur_ms
                        && !is_pair_collector(&o.strategy)
                        && windows_overlap(o.round_slot, 0, o_dur_ms)
                })
                .count();
            let mut closed_loss_keys: HashSet<(&str, &str)> = HashSet::new();
            for c in self.positions.closed_positions() {
                if c.account_id == req.account_id
                    && c.direction == direction
                    && !is_pair_collector(&c.strategy)
                    && c.net_pnl_usd < Decimal::ZERO
                    && c.entered_at_ms >= req_start_ms
                    && c.entered_at_ms < req_end_ms
                {
                    closed_loss_keys.insert((c.condition_id.as_str(), c.strategy.as_str()));
                }
            }
            let closed_same_dir_losses = closed_loss_keys.len();
            let total_same_dir = open_same_dir + resting_same_dir + closed_same_dir_losses;
            if total_same_dir >= same_dir_cap {
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!(
                        "same_direction_round_cap: account `{}` already has {total_same_dir}/{same_dir_cap} live/stopped {} positions/orders overlapping round {target_slot} — refusing correlated stack (strategy {})",
                        req.account_id,
                        direction.as_str(),
                        req.strategy
                    ),
                ));
            }
        }
        // Cross-strategy consecutive-loss cooldown under Smart Routing: halts
        // market-wide whipsaw cascades when 3+ directional losses occur across
        // >= 2 distinct strategies within 20m (preserving KI-10 single-strategy
        // isolation), pausing new directional entries for at least 1 round (5m).
        if !is_pair_or_arb
            && !is_operator_manual
            && !ctx.is_hedge_taker_rescue
            && self.spot_panic_guard.is_enabled()
            && self.spot_panic_guard.auto_route_enabled()
            && (self.config.positions.stop_loss_cooldown_sec > 0
                || self.config.positions.loss_cooldown_sec > 0)
            && recent_loss_streak >= 3
            && distinct_loss_strategies >= 2
            && last_loss_at_ms > 0
        {
            let cooldown_ms = self
                .config
                .positions
                .stop_loss_cooldown_sec
                .max(300)
                .saturating_mul(1_000);
            let until_ms = last_loss_at_ms.saturating_add(cooldown_ms);
            if now_ms < until_ms {
                let rem_secs = (until_ms.saturating_sub(now_ms) + 999) / 1_000;
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!(
                        "smart_route_loss_streak_cooldown: account `{}` hit {recent_loss_streak} consecutive directional losses across strategies — pausing directional entries for {rem_secs}s (strategy {})",
                        req.account_id, req.strategy
                    ),
                ));
            }
        }
        // Spot-panic fail-closed entry gate (Unsure / Panic), per-asset 1m
        // shock gate, high-volatility regime entry price cap, and structural
        // +EV Smart Routing quality gate (peak reversal, short-window adverse
        // momentum, cross-asset consensus, whipsaw, favorite floor).
        // Runs live/dry and in backtest replay when `auto_route` is on.
        Ok(())
    }

    /// Stage 4: Smart Routing quality/L2/regime/dedup, toxic-fill pause,
    /// lifecycle graveyard, Asian TWAP fair value veto, and high-conviction gate.
    #[allow(clippy::too_many_arguments)]
    fn stage_smart_route_and_fair_value(
        &self,
        req: &OrderRequest,
        now_ms: i64,
        direction: crate::model::SignalDirection,
        is_pair_or_arb: bool,
        live_or_auto_route: bool,
        fv_prob_for_calib: &mut Option<Decimal>,
    ) -> CoreResult<()> {
        self.check_stage4_risk_guards(req, now_ms, direction, is_pair_or_arb, live_or_auto_route)?;
        *fv_prob_for_calib = self.check_stage4_alpha_guards(
            req,
            now_ms,
            direction,
            is_pair_or_arb,
            live_or_auto_route,
        )?;
        Ok(())
    }

    /// Stage 4 Risk Engine checks (spot panic, asset 1m shock, high-vol price cap,
    /// same-condition directional deduplication, and toxic-fill pause).
    pub(super) fn check_stage4_risk_guards(
        &self,
        req: &OrderRequest,
        now_ms: i64,
        direction: crate::model::SignalDirection,
        is_pair_or_arb: bool,
        live_or_auto_route: bool,
    ) -> CoreResult<()> {
        let is_pair_collector = |strategy: &str| self.is_pair_collector_strategy(strategy);
        if live_or_auto_route {
            if let Some(reason) = self
                .spot_panic_guard
                .blocks_new_entry(&req.strategy, now_ms)
            {
                return Err(CoreError::new(CoreErrorCode::RiskRejected, reason));
            }
            if !is_pair_or_arb
                && let Some(reason) =
                    self.spot_panic_guard
                        .blocks_asset_entry(&req.asset, &req.strategy, now_ms)
            {
                return Err(CoreError::new(CoreErrorCode::RiskRejected, reason));
            }
            if !is_pair_or_arb
                && let Some(reason) = self
                    .spot_panic_guard
                    .blocks_high_vol_entry_price(req.price, &req.strategy)
            {
                return Err(CoreError::new(CoreErrorCode::RiskRejected, reason));
            }
        }
        if live_or_auto_route && !is_pair_or_arb {
            // Same-condition directional deduplication under Smart Routing:
            // prevents correlated directional strategies (maker, taker, or mined)
            // from stacking duplicate bets onto the same round condition.
            if self.spot_panic_guard.is_enabled()
                && self.spot_panic_guard.auto_route_enabled()
                && (req.strategy.ends_with("_maker")
                    || req.strategy.ends_with("_taker")
                    || req.strategy.starts_with("mined_"))
                && crate::risk::bulkhead::StrategyCategory::classify(&req.strategy)
                    == crate::risk::bulkhead::StrategyCategory::Directional
                && !is_pair_collector(&req.strategy)
                && !req.condition_id.is_empty()
            {
                let dup_open = self.positions.open_positions().iter().any(|p| {
                    p.account_id == req.account_id
                        && p.condition_id == req.condition_id
                        && p.direction == direction
                        && p.shares > Decimal::ZERO
                        && !is_pair_collector(&p.strategy)
                });
                let dup_live = self.ome.live_orders().into_iter().any(|o| {
                    o.account_id == req.account_id
                        && o.side == Side::Buy
                        && o.status.is_live()
                        && !o.cancel_requested
                        && o.internal_key != req.internal_key
                        && !crate::risk::is_close_intent(&o.internal_key)
                        && o.condition_id == req.condition_id
                        && parse_direction(&o.direction) == direction
                        && !is_pair_collector(&o.strategy)
                });
                if dup_open || dup_live {
                    return Err(CoreError::new(
                        CoreErrorCode::RiskRejected,
                        format!(
                            "smart_route_condition_dedup: account `{}` already holds directional exposure on condition `{}` (strategy `{}`)",
                            req.account_id, req.condition_id, req.strategy
                        ),
                    ));
                }
            }
        }
        if live_or_auto_route
            && !is_pair_or_arb
            && let Some(&until_ms) = self.toxic_paused_until_ms.get(&req.strategy)
            && now_ms < until_ms
        {
            let rem = (until_ms - now_ms + 999) / 1_000;
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                format!(
                    "toxic_fill_rate_pause: strategy `{}` paused for adverse-selection ({rem}s remaining)",
                    req.strategy
                ),
            ));
        }
        Ok(())
    }

    /// Stage 4 Alpha Engine checks (smart route v3 admission, entry price cap,
    /// EV/L2/regime signal quality, lifecycle graveyard, Asian TWAP fair value
    /// extreme dislocation veto, and high-conviction gate).
    pub(super) fn check_stage4_alpha_guards(
        &self,
        req: &OrderRequest,
        now_ms: i64,
        direction: crate::model::SignalDirection,
        is_pair_or_arb: bool,
        live_or_auto_route: bool,
    ) -> CoreResult<Option<Decimal>> {
        let mut fv_prob_for_calib: Option<Decimal> = None;
        let fv_prob_for_calib = &mut fv_prob_for_calib;
        if live_or_auto_route {
            if !is_pair_or_arb {
                let token_regime = self
                    .token_regimes
                    .get(&req.token_id)
                    .map(|(_, machine)| machine.state());
                if let Some(reason) = self.spot_panic_guard.blocks_smart_route_v3_admission(
                    &req.asset,
                    &req.strategy,
                    token_regime,
                ) {
                    return Err(CoreError::new(CoreErrorCode::RiskRejected, reason));
                }
            }
            if !is_pair_or_arb
                && let Some(reason) = self
                    .spot_panic_guard
                    .blocks_smart_route_entry_price(req.price, &req.strategy)
            {
                return Err(CoreError::new(CoreErrorCode::RiskRejected, reason));
            }
            if !is_pair_or_arb && self.spot_panic_guard.soft_entry_filters_enabled() {
                let book = self.books.get(&req.token_id);
                let live_bid = book.and_then(|b| b.best_bid());
                let live_ask = book.and_then(|b| b.best_ask());
                let is_up = matches!(direction, crate::model::SignalDirection::Up);
                let round_dur_sec =
                    self.round_family_of_token(req.account_id.as_str(), &req.token_id);
                let tl_sec = self.round_time_left_sec(req, round_dur_sec, now_ms);
                if !self.spot_panic_guard.high_conviction_config().enabled
                    && let Some(reason) = self.spot_panic_guard.blocks_smart_route_ev_quality(
                        &req.asset,
                        &req.strategy,
                        is_up,
                        req.price,
                        live_bid,
                        live_ask,
                        tl_sec,
                        now_ms,
                    )
                {
                    return Err(CoreError::new(CoreErrorCode::RiskRejected, reason));
                }
                if !self.spot_panic_guard.high_conviction_config().enabled
                    && let Some(b) = book
                {
                    let l2_bid_depth_usd = if b.bids.is_empty() {
                        Some(Decimal::ZERO)
                    } else {
                        let bid_floor = live_bid
                            .map(|bb| (bb - Decimal::new(15, 2)).max(Decimal::ZERO))
                            .unwrap_or(Decimal::ZERO);
                        let actionable: Decimal = b
                            .bids
                            .iter()
                            .filter(|(p, _)| *p >= bid_floor)
                            .map(|(p, s)| *p * *s)
                            .sum();
                        Some(actionable)
                    };
                    let top3_obi = b.top_n_imbalance(crate::spot_panic::L2_OBI_TOP_LEVELS);
                    let taker_vwap_impact = if req.mode == FillPolicy::Taker {
                        live_ask.filter(|a| *a > Decimal::ZERO).map(|ask| {
                            b.buy_sweep_vwap(req.size)
                                .map_or(Decimal::ONE, |(vwap, _)| (vwap - ask).max(Decimal::ZERO))
                        })
                    } else {
                        None
                    };
                    if let Some(reason) = self.spot_panic_guard.blocks_smart_route_l2_quality(
                        &req.strategy,
                        req.mode == FillPolicy::Taker,
                        live_bid,
                        live_ask,
                        l2_bid_depth_usd,
                        taker_vwap_impact,
                        top3_obi,
                    ) {
                        return Err(CoreError::new(CoreErrorCode::RiskRejected, reason));
                    }
                }
                if !self.spot_panic_guard.high_conviction_config().enabled
                    && let Some(reason) = self.spot_panic_guard.blocks_smart_route_regime_signal(
                        &req.asset,
                        &req.strategy,
                        is_up,
                        req.round_slot,
                        round_dur_sec,
                        now_ms,
                    )
                {
                    return Err(CoreError::new(CoreErrorCode::RiskRejected, reason));
                }
            }
        }
        if live_or_auto_route && !is_pair_or_arb {
            if self
                .lifecycle_registry
                .is_blocked_by_graveyard(&req.strategy)
            {
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!(
                        "lifecycle_strategy_retired: strategy `{}` retired by statistical lifecycle gate",
                        req.strategy
                    ),
                ));
            }
            let round_dur_sec = self.round_family_of_token(req.account_id.as_str(), &req.token_id);
            let tl_sec = self.round_time_left_sec(req, round_dur_sec, now_ms);
            let is_up = matches!(direction, crate::model::SignalDirection::Up);
            let fv_est = if tl_sec > 0 {
                self.fair_value_engine.estimate_fair_prob_for_duration(
                    &req.asset,
                    is_up,
                    req.round_slot,
                    round_dur_sec,
                    tl_sec,
                    now_ms,
                )
            } else {
                None
            };
            if let Some(ref est) = fv_est {
                let l2_buy_px = if req.mode == FillPolicy::Taker {
                    self.books
                        .get(&req.token_id)
                        .and_then(|b| b.buy_sweep_vwap(req.size))
                        .map_or(req.price, |(vwap, _)| req.price.max(vwap))
                } else {
                    req.price
                };
                let fee_per_share = if req.mode == FillPolicy::Maker {
                    Decimal::ZERO
                } else {
                    crate::exit_policy::fee_schedule().fee_per_share(l2_buy_px)
                };
                let slip_per_share = if req.mode == FillPolicy::Maker {
                    self.maker_markout
                        .expected_maker_adverse_cost(&req.strategy)
                } else {
                    self.realized_slippage
                        .expected_taker_slippage(&req.strategy)
                };
                let eff_px = l2_buy_px + fee_per_share + slip_per_share;
                // Extreme-dislocation guardrail: reject high-price entries
                // only when the analytical fair probability is on the wrong
                // side of strike (< 0.50) and lags effective price by > 0.35.
                // Avoids rejecting valid 0.85-0.94 favorites due to local
                // strike-capture approximation or fat-tail Student-t4 skew.
                if est.fair_prob < rust_decimal_macros::dec!(0.50)
                    && eff_px - est.fair_prob > rust_decimal_macros::dec!(0.35)
                {
                    return Err(CoreError::new(
                        CoreErrorCode::RiskRejected,
                        format!(
                            "fair_value_negative_ev: eff_px {eff_px:.4} severely exceeds wrong-side Asian TWAP fair_prob {:.4} (strategy `{}`)",
                            est.fair_prob, req.strategy
                        ),
                    ));
                }
                *fv_prob_for_calib = Some(est.fair_prob);
            } else if self.spot_panic_guard.auto_route_enabled()
                && tl_sec > 0
                && self.fair_value_engine.has_raw_spot_for(&req.asset)
                && !self
                    .fair_value_engine
                    .has_fresh_raw_spot(&req.asset, now_ms)
            {
                return Err(CoreError::new(
                    CoreErrorCode::RiskRejected,
                    format!(
                        "fair_value_unavailable: spot feed active for `{}` but fair_prob estimate is missing or stale (strategy `{}`)",
                        req.asset, req.strategy
                    ),
                ));
            }
            // High-Conviction Gate: when strict mode is enabled, refuse marginal
            // directional opportunities unless L2 bid depth is thick, 5s underlying
            // spot is calm, and predicted win probability strictly exceeds 90%.
            let hc_cfg = self.spot_panic_guard.high_conviction_config();
            if hc_cfg.enabled {
                let l2_bid_depth_usd: Decimal = self
                    .books
                    .get(&req.token_id)
                    .map(|b| b.bids.iter().map(|(p, s)| *p * *s).sum())
                    .unwrap_or(Decimal::ZERO);
                let spot_move_5s_bps = self
                    .spot_panic_guard
                    .short_window_spot_move_bps(&req.asset, now_ms);
                let empirical_win_prob = self
                    .recent_verified_trades
                    .get(&req.strategy)
                    .filter(|h| h.len() >= 20)
                    .map(|h| {
                        let wins =
                            h.iter().filter(|t| t.net_pnl_usd > Decimal::ZERO).count() as u64;
                        Decimal::from(wins) / Decimal::from(h.len() as u64)
                    });
                let predicted_win_prob =
                    fv_est.as_ref().map(|e| e.fair_prob).or(empirical_win_prob);
                let is_mm =
                    req.strategy.contains("market_maker") || req.strategy.starts_with("slow_mm");
                let verdict = crate::spot_panic::evaluate_high_conviction(
                    hc_cfg,
                    &crate::spot_panic::HighConvictionInput {
                        strategy: &req.strategy,
                        l2_bid_depth_usd,
                        spot_move_5s_bps,
                        predicted_win_prob,
                        liquidity_cliff_reason: self
                            .spot_panic_guard
                            .is_liquidity_cliff_sleeping(now_ms),
                        is_exempt_delta_neutral: is_pair_or_arb || is_mm,
                    },
                );
                if let Some(reason) = verdict.reject_reason() {
                    return Err(CoreError::new(
                        CoreErrorCode::RiskRejected,
                        reason.to_string(),
                    ));
                }
            }
        }

        Ok(*fv_prob_for_calib)
    }

    /// Stage 5: live bid-liquidity guard for taker SELL exits and naked pair
    /// leg gap-fill replacement / debounce. Returns `Some(outcome)` when an
    /// identical or debounced resting order satisfies the request directly.
    pub(super) fn stage_sell_liquidity_and_gap_fill(
        &mut self,
        ctx: &AdmissionContext,
        req: &OrderRequest,
        now_ms: i64,
    ) -> CoreResult<Option<PlaceOutcome>> {
        // LIVE pre-flight bid-liquidity guard for Taker SELL (including exits):
        // if the mirrored book has no bid at or above the sell limit, a FAK
        // sell is guaranteed to be rejected by the venue with no counterparty.
        // Reject locally with WouldCross so we neither spam the CLOB nor trap
        // a protective stop-loss inside a multi-second venue backoff.
        if self.policies.admission.enforce_taker_liquidity_preflight
            && req.side == Side::Sell
            && req.mode == FillPolicy::Taker
            && let Some(book) = self.books.get(&req.token_id)
        {
            match book.best_bid() {
                None => {
                    return Err(CoreError::new(
                        CoreErrorCode::WouldCross,
                        format!(
                            "no_bid_liquidity_at_limit: empty bid book for taker sell limit {} (strategy {}, token {})",
                            req.price, req.strategy, req.token_id
                        ),
                    ));
                }
                Some(best_bid) if best_bid <= Decimal::ZERO || best_bid < req.price => {
                    return Err(CoreError::new(
                        CoreErrorCode::WouldCross,
                        format!(
                            "no_bid_liquidity_at_limit: live best bid {best_bid} below taker sell limit {} (strategy {}, token {})",
                            req.price, req.strategy, req.token_id
                        ),
                    ));
                }
                Some(_) => {
                    let (crosses, depth) = book.crossing_depth(Side::Sell, req.price);
                    if !crosses || depth <= Decimal::ZERO {
                        return Err(CoreError::new(
                            CoreErrorCode::WouldCross,
                            format!(
                                "no_bid_liquidity_at_limit: zero executable bid depth at taker sell limit {} (strategy {}, token {})",
                                req.price, req.strategy, req.token_id
                            ),
                        ));
                    }
                }
            }
        }

        // issue #848 — the pair completion gap-fill's REPLACE: a retry of a
        // naked pair leg whose sibling FILLED collides with the leg's own
        // still-resting order under the SAME internal key (the key is
        // kernel-derived: `strategy:asset:direction:slot` — the strategy
        // layer cannot rekey). The dedup guard's purpose — never two live
        // orders under one key — is honoured by RETIRING the resting order
        // through the standard cancel path (reservation release, pair-book
        // death fact, venue cancel) before the retry submits, so the OME
        // always holds at most one live order per key. Two shapes:
        //  - the retry DIFFERS from the resting order (price/size — the
        //    fresh-book requote): cancel, then fall through and place;
        //  - the retry is byte-identical (a re-emit while the requote is
        //    already standing): answer Ok with the standing order — the
        //    intent IS on the book; a per-cycle refusal storm would be
        //    noise, not protection.
        // Everything else (no live order under the key, or a same-key
        // resubmit without a filled sibling — a plain duplicate entry)
        // keeps today's dedup refusal byte-identically. The predicate sits
        // AFTER every refusal gate above, so a doomed retry never cancels
        // the resting order it meant to replace.
        if ctx.entry_gates && req.side == Side::Buy {
            if let Some(resting_id) = self.ome.live_id_for(&req.internal_key) {
                let resting = self.ome.get(&resting_id);
                let differs = resting
                    .map(|o| {
                        o.price != req.price
                            || (o.size - o.filled_size) != req.size
                            || o.mode != req.mode
                    })
                    .unwrap_or(true);
                if self.is_naked_leg_requote(req, now_ms) {
                    if differs {
                        // Debounce passive Maker gap-fill price-jitter churn:
                        // keep the resting Maker order (and its queue priority)
                        // for at least 2s when only the price moved and the
                        // remaining size is unchanged. Crisis Taker rescues
                        // (`FillPolicy::Taker`) and size changes always replace
                        // immediately.
                        const GAP_FILL_REPRICE_DEBOUNCE_MS: i64 = 2_000;
                        let is_passive_price_jitter = resting.is_some_and(|o| {
                            o.mode == FillPolicy::Maker
                                && req.mode == FillPolicy::Maker
                                && (o.size - o.filled_size) == req.size
                                && now_ms.saturating_sub(o.submitted_at_ms)
                                    < GAP_FILL_REPRICE_DEBOUNCE_MS
                        });
                        if is_passive_price_jitter {
                            let (id, status) = resting
                                .map(|o| (o.order_id.clone(), o.status))
                                .expect("looked up above");
                            return Ok(Some(PlaceOutcome {
                                order_id: id,
                                status,
                                rejection: None,
                            }));
                        }
                        tracing::info!(
                            strategy = %req.strategy,
                            token = %req.token_id,
                            resting = %resting_id,
                            price = %req.price,
                            size = %req.size,
                            "pair completion gap-fill: retiring the resting leg order, \
                             the requote replaces it (same internal key, one live order)"
                        );
                        // #185: the intent row still names the order being
                        // retired. Supersede it BEFORE the cancel, so a duplicate
                        // replays the REPLACEMENT (recorded below), never the dead
                        // id; a failed cancel leaves the row re-claimable and the
                        // retry finds the resting order here again.
                        self.supersede_intent(req, now_ms);
                        self.cancel(&resting_id, now_ms)?;
                    } else {
                        let (id, status) = resting
                            .map(|o| (o.order_id.clone(), o.status))
                            .expect("looked up above");
                        return Ok(Some(PlaceOutcome {
                            order_id: id,
                            status,
                            rejection: None,
                        }));
                    }
                }
            } else if self.is_naked_leg_requote(req, now_ms) {
                tracing::info!(
                    strategy = %req.strategy,
                    token = %req.token_id,
                    price = %req.price,
                    size = %req.size,
                    "pair completion gap-fill: superseding prior dead leg intent \
                     (no live resting order, naked counterpart remains)"
                );
                self.supersede_intent(req, now_ms);
            }
        }

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_context_classifies_hedge_exit_and_pair_strategy() {
        let core = Core::new(crate::service::CoreConfig::default());
        let req = OrderRequest {
            token_id: "tok".into(),
            condition_id: "cond".into(),
            side: Side::Buy,
            mode: FillPolicy::Maker,
            price: Decimal::new(50, 2),
            size: Decimal::from(10),
            internal_key: "exit-hedge:tok:1".into(),
            strategy: "pair_btc_5m_maker".into(),
            asset: "BTC".into(),
            direction: "up".into(),
            round_slot: 100,
            account_id: AccountId::from("default"),
        };
        let ctx = core.build_admission_context(&req, true, 10_000);
        assert!(ctx.entry_gates);
        assert!(ctx.is_hedge_exit);
        assert!(ctx.is_hedge_taker_rescue);
        assert!(ctx.is_pair_strategy);
    }

    #[test]
    fn stage_pre_flight_guards_blocks_post_expiry_buys_including_hedge_exits() {
        let mut core = Core::new(crate::service::CoreConfig::default());
        // Incident fixture: BTC 5m round 12:00-12:05 ET (slot = 1_798_131_600,
        // end = 1_798_131_900_000), order arrives 6s after expiry at 1_798_131_906_000.
        let round_slot = 1_798_131_600_i64;
        let post_expiry_ms = 1_798_131_906_000_i64;
        let before_expiry_ms = 1_798_131_890_000_i64;

        let hedge_buy = OrderRequest {
            token_id: "tok_btc_dn".into(),
            condition_id: "cond_btc_5m".into(),
            side: Side::Buy,
            mode: FillPolicy::Taker,
            price: Decimal::new(50, 2),
            size: Decimal::from(10),
            internal_key: "exit-hedge:default:tok_btc_up:StopLoss".into(),
            strategy: "trend_follow".into(),
            asset: "BTC".into(),
            direction: "down".into(),
            round_slot,
            account_id: AccountId::from("default"),
        };
        let ctx = core.build_admission_context(&hedge_buy, true, before_expiry_ms);
        let err = core
            .stage_pre_flight_guards(&ctx, &hedge_buy, post_expiry_ms)
            .unwrap_err();
        assert_eq!(err.code, CoreErrorCode::RiskRejected);
        assert!(
            err.message.contains("market_expired_no_buy"),
            "expected market_expired_no_buy, got: {}",
            err.message
        );
        // Before expiry, the same hedge BUY passes stage 1.
        core.stage_pre_flight_guards(&ctx, &hedge_buy, before_expiry_ms)
            .expect("pre-expiry BUY must pass stage 1");

        // Closing SELL after expiry is still allowed by stage 1.
        let close_sell = OrderRequest {
            side: Side::Sell,
            internal_key: "exit:default:tok_btc_up:StopLoss".into(),
            ..hedge_buy
        };
        let sell_ctx = core.build_admission_context(&close_sell, false, post_expiry_ms);
        core.stage_pre_flight_guards(&sell_ctx, &close_sell, post_expiry_ms)
            .expect("closing SELL must not be blocked by market_expired_no_buy");
    }

    #[test]
    fn taker_buy_share_amplification_guard_blocks_wide_limit_over_live_ask() {
        let mut core = Core::new(crate::service::CoreConfig::default());
        core.book_snapshot(
            "tok_btc_up",
            vec![(Decimal::new(4, 2), Decimal::from(50))],
            vec![(Decimal::new(5, 2), Decimal::from(500))],
            10_000,
        );
        // Limit 0.99 on a 0.05 ask would let Polymarket FAK spend $9.90 / $0.05 = 198 shares
        // for a 10-share order — must be hard-rejected even for hedge exits.
        let wide_hedge = OrderRequest {
            token_id: "tok_btc_up".into(),
            condition_id: "cond_btc".into(),
            side: Side::Buy,
            mode: FillPolicy::Taker,
            price: Decimal::new(99, 2),
            size: Decimal::from(10),
            internal_key: "exit-hedge:default:tok_btc_dn:ThesisDeathExit".into(),
            strategy: "early_impulse_5m_taker".into(),
            asset: "BTC".into(),
            direction: "up".into(),
            round_slot: 0,
            account_id: AccountId::from("default"),
        };
        let ctx = core.build_admission_context(&wide_hedge, true, 10_000);
        let err = core
            .check_taker_buy_share_amplification(&ctx, &wide_hedge)
            .unwrap_err();
        assert_eq!(err.code, CoreErrorCode::RiskRejected);
        assert!(
            err.message.contains("taker_buy_share_amplification_guard"),
            "expected share amplification refusal, got: {}",
            err.message
        );

        // Tight limit ($0.07 on $0.05 ask -> +2c <= 5c) passes the guard.
        let tight_hedge = OrderRequest {
            price: Decimal::new(7, 2),
            ..wide_hedge
        };
        core.check_taker_buy_share_amplification(&ctx, &tight_hedge)
            .expect("tight Taker BUY limit within 5c of ask must pass");
    }

    #[test]
    fn hedge_exit_enforces_strict_1_to_1_share_match_against_held_opposite_leg() {
        let mut core = Core::new(crate::service::CoreConfig::default());
        core.accounts.active_ledger_mut().seed(Decimal::from(100));
        let mut req = OrderRequest {
            token_id: "tok_btc_up".into(),
            condition_id: "cond_btc".into(),
            side: Side::Buy,
            mode: FillPolicy::Taker,
            price: Decimal::new(20, 2),
            size: Decimal::from(5),
            internal_key: "exit-hedge:default:tok_btc_dn:StopLoss".into(),
            strategy: "early_impulse_5m_taker".into(),
            asset: "BTC".into(),
            direction: "up".into(),
            round_slot: 0,
            account_id: AccountId::from("default"),
        };
        let ctx = core.build_admission_context(&req, true, 10_000);
        // No open opposite leg -> refused.
        let err = core
            .stage_account_and_venue_gates(&ctx, &mut req, 10_000)
            .unwrap_err();
        assert!(
            err.message.contains("hedge_exit_no_held_leg"),
            "expected hedge_exit_no_held_leg, got: {}",
            err.message
        );

        // Open 5 shares of Down on cond_btc.
        let pos = core.positions.open(
            crate::position::OpenParams {
                strategy: "early_impulse_5m_taker".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Down,
                token_id: "tok_btc_dn".into(),
                partner_token_id: "tok_btc_up".into(),
                condition_id: "cond_btc".into(),
                entry_price: Decimal::new(80, 2),
                was_maker: false,
                expires_at_ms: 300_000,
                round_slot: 0,
                round_duration_sec: 300,
                target_exit_price: None,
                account_id: AccountId::from("default"),
                venue: "polymarket".into(),
            },
            1_000,
        );
        core.positions.apply_entry_fill(
            &pos.id,
            Decimal::from(5),
            Decimal::new(80, 2),
            Decimal::ZERO,
            OrderRole::Taker,
        );

        // Requesting 10 hedge shares against 5 held shares -> refused.
        let mut oversized = OrderRequest {
            size: Decimal::from(10),
            ..req.clone()
        };
        let err2 = core
            .stage_account_and_venue_gates(&ctx, &mut oversized, 10_000)
            .unwrap_err();
        assert!(
            err2.message.contains("hedge_exit_size_exceeds_held_shares"),
            "expected hedge_exit_size_exceeds_held_shares, got: {}",
            err2.message
        );

        // Requesting exact 5 hedge shares against 5 held shares -> admitted.
        core.stage_account_and_venue_gates(&ctx, &mut req, 10_000)
            .expect("1:1 share-matched hedge BUY must pass");
    }

    #[allow(clippy::too_many_arguments)]
    fn record_closed_directional_trade(
        core: &mut Core,
        strategy: &str,
        asset: &str,
        condition_id: &str,
        entry_px: Decimal,
        exit_px: Decimal,
        reason: ExitReason,
        exited_at_ms: i64,
    ) {
        let pos = core.positions.open(
            crate::position::OpenParams {
                strategy: strategy.into(),
                asset: asset.into(),
                direction: SignalDirection::Up,
                token_id: format!("tok_{asset}_{condition_id}"),
                partner_token_id: format!("tok_{asset}_{condition_id}_opp"),
                condition_id: condition_id.into(),
                entry_price: entry_px,
                was_maker: false,
                expires_at_ms: exited_at_ms + 300_000,
                round_slot: 0,
                round_duration_sec: 300,
                target_exit_price: None,
                account_id: AccountId::from("default"),
                venue: "polymarket".into(),
            },
            exited_at_ms - 30_000,
        );
        core.positions.apply_entry_fill(
            &pos.id,
            Decimal::from(10),
            entry_px,
            Decimal::ZERO,
            OrderRole::Taker,
        );
        core.positions
            .close(&pos.id, exit_px, reason, false, exited_at_ms, "venue");
    }

    #[test]
    fn smart_route_adaptive_round_cap_tightens_to_one_after_recent_loss() {
        let mut cfg = crate::service::CoreConfig::default();
        cfg.positions.max_same_direction_per_round = 2;
        cfg.positions.stop_loss_cooldown_sec = 0;
        cfg.positions.loss_cooldown_sec = 0;
        cfg.positions.exit_cooldown_sec = 0;
        cfg.positions.asset_cooldown_sec = 0;
        let mut core = Core::new(cfg);
        core.spot_panic_guard.set_auto_route(true);

        let slot = 1_798_140_000_i64;
        let now_ms = slot * 1_000 + 60_000;

        // Open 1 active BTC UP position in this round.
        let pos = core.positions.open(
            crate::position::OpenParams {
                strategy: "btc_vol_breakout_5m_taker".into(),
                asset: "BTC".into(),
                direction: SignalDirection::Up,
                token_id: "tok_btc_up".into(),
                partner_token_id: "tok_btc_dn".into(),
                condition_id: "cond_btc_round".into(),
                entry_price: Decimal::new(82, 2),
                was_maker: false,
                expires_at_ms: (slot + 300) * 1_000,
                round_slot: slot,
                round_duration_sec: 300,
                target_exit_price: None,
                account_id: AccountId::from("default"),
                venue: "polymarket".into(),
            },
            now_ms - 5_000,
        );
        core.positions.apply_entry_fill(
            &pos.id,
            Decimal::from(10),
            Decimal::new(82, 2),
            Decimal::ZERO,
            OrderRole::Taker,
        );

        let eth_req = OrderRequest {
            token_id: "tok_eth_up".into(),
            condition_id: "cond_eth_round".into(),
            side: Side::Buy,
            mode: FillPolicy::Taker,
            price: Decimal::new(82, 2),
            size: Decimal::from(10),
            internal_key: "eth_up_test".into(),
            strategy: "btc_vol_breakout_5m_taker".into(),
            asset: "ETH".into(),
            direction: "up".into(),
            round_slot: slot,
            account_id: AccountId::from("default"),
        };
        let ctx = core.build_admission_context(&eth_req, true, now_ms);

        // Clean state (0 recent losses): base cap 2 allows 2nd same-direction position.
        core.stage_entry_risk_and_smart_route(&ctx, &eth_req, now_ms)
            .expect("clean state should allow 2nd same-direction entry under cap=2");

        // Record 2 consecutive directional losses within 20m on earlier rounds.
        record_closed_directional_trade(
            &mut core,
            "elevated_vol_breakout_maker",
            "SOL",
            "cond_sol_prev",
            Decimal::new(85, 2),
            Decimal::new(60, 2),
            ExitReason::StopLoss,
            now_ms - 120_000,
        );
        record_closed_directional_trade(
            &mut core,
            "elevated_vol_breakout_maker",
            "XRP",
            "cond_xrp_prev",
            Decimal::new(85, 2),
            Decimal::new(60, 2),
            ExitReason::StopLoss,
            now_ms - 60_000,
        );

        // Now adaptive cap tightens from 2 -> 1, blocking the 2nd correlated entry.
        let err = core
            .stage_entry_risk_and_smart_route(&ctx, &eth_req, now_ms)
            .unwrap_err();
        assert!(
            err.message.contains("same_direction_round_cap"),
            "expected adaptive same_direction_round_cap after recent loss, got: {}",
            err.message
        );
    }

    #[test]
    fn smart_route_cross_strategy_loss_streak_cooldown_halts_cascade_and_ignores_merges() {
        let mut cfg = crate::service::CoreConfig::default();
        cfg.positions.stop_loss_cooldown_sec = 60;
        cfg.positions.loss_cooldown_sec = 0;
        cfg.positions.exit_cooldown_sec = 0;
        cfg.positions.asset_cooldown_sec = 0;
        let mut core = Core::new(cfg);
        core.spot_panic_guard.set_auto_route(true);

        let base_ms = 1_798_150_000_000_i64;
        // 3 consecutive directional losses across 3 different strategies within 6 minutes.
        record_closed_directional_trade(
            &mut core,
            "btc_vol_breakout_5m_taker",
            "BTC",
            "cond_1",
            Decimal::new(86, 2),
            Decimal::new(60, 2),
            ExitReason::StopLoss,
            base_ms,
        );
        record_closed_directional_trade(
            &mut core,
            "elevated_vol_breakout_maker",
            "ETH",
            "cond_2",
            Decimal::new(85, 2),
            Decimal::new(58, 2),
            ExitReason::StopLoss,
            base_ms + 120_000,
        );
        record_closed_directional_trade(
            &mut core,
            "early_impulse_5m_taker",
            "SOL",
            "cond_3",
            Decimal::new(78, 2),
            Decimal::new(50, 2),
            ExitReason::StopLoss,
            base_ms + 240_000,
        );
        // A merge accounting leg must NOT reset or perturb the directional loss streak.
        record_closed_directional_trade(
            &mut core,
            "pair_passive_5m_maker",
            "XRP",
            "cond_merge",
            Decimal::new(60, 2),
            Decimal::new(50, 2),
            ExitReason::Merge,
            base_ms + 250_000,
        );

        let check_ms = base_ms + 360_000; // 120s after 3rd loss (< 300s cross-strategy cooldown)
        let (streak, distinct, latest_ms) =
            core.recent_directional_loss_streak(&AccountId::from("default"), check_ms);
        assert_eq!(streak, 3);
        assert_eq!(distinct, 3);
        assert_eq!(latest_ms, base_ms + 240_000);

        let req = OrderRequest {
            token_id: "tok_sol_up".into(),
            condition_id: "cond_sol_next".into(),
            side: Side::Buy,
            mode: FillPolicy::Taker,
            price: Decimal::new(82, 2),
            size: Decimal::from(10),
            internal_key: "sol_next".into(),
            strategy: "sol_xrp_late_confirm_taker".into(),
            asset: "SOL".into(),
            direction: "up".into(),
            round_slot: (check_ms / 1_000 / 300) * 300,
            account_id: AccountId::from("default"),
        };
        let ctx = core.build_admission_context(&req, true, check_ms);
        let err = core
            .stage_entry_risk_and_smart_route(&ctx, &req, check_ms)
            .unwrap_err();
        assert!(
            err.message.contains("smart_route_loss_streak_cooldown"),
            "expected smart_route_loss_streak_cooldown, got: {}",
            err.message
        );

        // Once 300s elapse after the 3rd loss, cooldown expires and entries resume.
        let after_cooldown_ms = base_ms + 240_000 + 301_000;
        core.stage_entry_risk_and_smart_route(&ctx, &req, after_cooldown_ms)
            .expect("entry should be admitted after 300s cross-strategy cooldown expires");

        // A winning directional trade immediately resets the loss streak to 0.
        record_closed_directional_trade(
            &mut core,
            "sol_xrp_late_confirm_taker",
            "SOL",
            "cond_win",
            Decimal::new(82, 2),
            Decimal::new(100, 2),
            ExitReason::TakeProfit,
            after_cooldown_ms + 10_000,
        );
        let (streak_after_win, _, _) = core.recent_directional_loss_streak(
            &AccountId::from("default"),
            after_cooldown_ms + 20_000,
        );
        assert_eq!(streak_after_win, 0);
    }

    #[test]
    fn post_loss_sizing_throttle_scales_down_on_loss_streak() {
        let mut core = Core::new(crate::service::CoreConfig::default());
        core.set_balance(Decimal::from(1000));
        core.spot_panic_guard.set_auto_route(true);

        let now_ms = 1_798_160_000_000_i64;
        let slot = (now_ms / 1_000 / 300) * 300;
        let base_req = OrderRequest {
            token_id: "tok_btc_scale".into(),
            condition_id: "cond_btc_scale".into(),
            side: Side::Buy,
            mode: FillPolicy::Taker,
            price: Decimal::new(82, 2),
            size: Decimal::from(100),
            internal_key: "scale_test".into(),
            strategy: "btc_vol_breakout_5m_taker".into(),
            asset: "BTC".into(),
            direction: "up".into(),
            round_slot: slot,
            account_id: AccountId::from("default"),
        };

        // 0 recent losses -> baseline size.
        let mut r0 = base_req.clone();
        assert!(core.apply_tiered_quant_sizing(
            &mut r0,
            "btc_vol_breakout_5m_taker",
            100,
            true,
            now_ms
        ));

        // 1 recent loss -> strictly smaller than 0-loss size (0.75x throttle + disables clean floor boost).
        record_closed_directional_trade(
            &mut core,
            "btc_vol_breakout_5m_taker",
            "ETH",
            "cond_l1",
            Decimal::new(85, 2),
            Decimal::new(60, 2),
            ExitReason::StopLoss,
            now_ms - 60_000,
        );
        let mut r1 = base_req.clone();
        assert!(core.apply_tiered_quant_sizing(
            &mut r1,
            "btc_vol_breakout_5m_taker",
            100,
            true,
            now_ms
        ));
        assert!(
            r1.size < r0.size,
            "1 recent loss must throttle size below clean baseline ({} vs {})",
            r1.size,
            r0.size
        );

        // 2 recent losses -> strictly smaller than 1-loss size (0.50x throttle).
        record_closed_directional_trade(
            &mut core,
            "elevated_vol_breakout_maker",
            "SOL",
            "cond_l2",
            Decimal::new(85, 2),
            Decimal::new(60, 2),
            ExitReason::StopLoss,
            now_ms - 30_000,
        );
        let mut r2 = base_req;
        assert!(core.apply_tiered_quant_sizing(
            &mut r2,
            "btc_vol_breakout_5m_taker",
            100,
            true,
            now_ms
        ));
        assert!(
            r2.size < r1.size,
            "2 recent losses must throttle size below 1-loss size ({} vs {})",
            r2.size,
            r1.size
        );
    }

    #[test]
    fn strategy_entry_isolation_is_mode_agnostic_across_dry_and_live() {
        let make_req = |side: Side, strategy: &str, key: &str| OrderRequest {
            token_id: "tok_btc_up".into(),
            condition_id: "cond_btc".into(),
            side,
            mode: FillPolicy::Taker,
            price: Decimal::new(50, 2),
            size: Decimal::from(10),
            internal_key: key.into(),
            strategy: strategy.into(),
            asset: "BTC".into(),
            direction: "up".into(),
            round_slot: 0,
            account_id: AccountId::from("default"),
        };
        let buy_req = make_req(Side::Buy, "mid_reversion_5m_taker", "open:mid_rev:1");
        let sell_req = make_req(
            Side::Sell,
            "mid_reversion_5m_taker",
            "exit:default:tok_btc_up:StopLoss",
        );
        let hedge_req = make_req(
            Side::Buy,
            "mid_reversion_5m_taker",
            "exit-hedge:default:tok_btc_up:StopLoss",
        );

        // Default config has no Dry/Live fork: mid_reversion_5m_taker passes in both.
        for mode in [Mode::Dry, Mode::Live] {
            let mut core = Core::new(crate::service::CoreConfig {
                mode,
                ..Default::default()
            });
            let ctx = core.build_admission_context(&buy_req, true, 10_000);
            core.stage_pre_flight_guards(&ctx, &buy_req, 10_000)
                .expect("default config must allow mid_reversion identically in Dry and Live");
        }

        // When explicitly configured, isolation applies identically in Dry AND Live
        // while preserving closing SELL exits and hedge-exit rescues.
        for mode in [Mode::Dry, Mode::Live] {
            let mut core = Core::new(crate::service::CoreConfig {
                mode,
                entry_isolated_strategies: vec!["mid_reversion_5m_taker".into()],
                ..Default::default()
            });
            let buy_ctx = core.build_admission_context(&buy_req, true, 10_000);
            let err = core
                .stage_pre_flight_guards(&buy_ctx, &buy_req, 10_000)
                .unwrap_err();
            assert_eq!(err.code, CoreErrorCode::RiskRejected);
            assert!(err.message.contains("strategy_entry_isolated"));

            let sell_ctx = core.build_admission_context(&sell_req, false, 10_000);
            core.stage_pre_flight_guards(&sell_ctx, &sell_req, 10_000)
                .expect("closing SELL must remain allowed");

            let hedge_ctx = core.build_admission_context(&hedge_req, true, 10_000);
            core.stage_pre_flight_guards(&hedge_ctx, &hedge_req, 10_000)
                .expect("hedge-exit BUY rescue must remain allowed");
        }
    }
}
