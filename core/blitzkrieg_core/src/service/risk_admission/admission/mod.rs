use super::*;
use crate::service::intent_gate::IntentGate;

impl Core {
    // ── Orders ─────────────────────────────────────────────────────────────
    pub fn place(
        &mut self,
        req: OrderRequest,
        maker_timeout_ms: i64,
        now_ms: i64,
    ) -> CoreResult<(OrderId, OrderStatus)> {
        let outcome = self.place_inner(req, maker_timeout_ms, now_ms, true)?;
        Ok((outcome.order_id, outcome.status))
    }

    /// [`Core::place`] with the full outcome: the id, the status AND — when the
    /// kernel itself refused the leg after accepting it (a dry/read-only taker
    /// the book cannot fill) — the structured reason for that refusal.
    ///
    /// `orders.place` answers from this (#180) so a caller is never handed a
    /// bare `REJECTED`; everything in-tree keeps the tuple shape, which is what
    /// the strategy/engine paths use.
    pub fn place_outcome(
        &mut self,
        req: OrderRequest,
        maker_timeout_ms: i64,
        now_ms: i64,
    ) -> CoreResult<PlaceOutcome> {
        self.place_inner(req, maker_timeout_ms, now_ms, true)
    }

    /// Submit a leg that COMPLETES an already-open position rather than starting
    /// a new one — the maker→taker escalation of the same entry.
    ///
    /// The entry gates (`can_open`, breaker) exist to stop a SECOND position on
    /// an asset. When the maker leg filled only partially, the position already
    /// exists, so `can_open` rejects the escalated remainder with "Already in
    /// {asset}" and the leg is silently dropped: the venue-driven partial fill
    /// stays half-filled forever. A LIVE-only defect — dry maker fills are always
    /// full fills. The risk gate still applies to the escalated notional.
    pub(crate) fn place_escalated(
        &mut self,
        req: OrderRequest,
        now_ms: i64,
    ) -> CoreResult<(OrderId, OrderStatus)> {
        let outcome = self.place_inner(req, 0, now_ms, false)?;
        Ok((outcome.order_id, outcome.status))
    }

    /// Every refusal this kernel makes about an order funnels through here, so
    /// the one error slot (#180) is updated whichever gate said no — and so the
    /// slot can never be skipped because one path forgot to record.
    pub(crate) fn place_inner(
        &mut self,
        req: OrderRequest,
        maker_timeout_ms: i64,
        now_ms: i64,
        entry_gates: bool,
    ) -> CoreResult<PlaceOutcome> {
        let req_audit = req.clone();
        let outcome = self.place_gated(req, maker_timeout_ms, now_ms, entry_gates);
        if let Err(e) = &outcome {
            self.rejection_log.record(&req_audit, e, now_ms);
            self.note_error(e, now_ms);
        }
        // Replay fast path: a placed order is a live order — the escalation
        // sweep and the audit input changed.
        if outcome.is_ok() && self.replay_sched() {
            self.fast_path.fast_orders_dirty = true;
        }
        outcome
    }

    /// Structured recent order rejections (newest first), optionally scoped to one account.
    pub fn recent_rejections(
        &self,
        limit: usize,
        account_id: Option<&str>,
    ) -> Vec<crate::risk::rejection_log::RejectedOrderRecord> {
        self.rejection_log.recent(limit, account_id)
    }

    /// Monotonic count of all order rejections recorded in this process.
    pub fn total_rejections_recorded(&self) -> u64 {
        self.rejection_log.total_recorded()
    }

    /// E28 (§9.2, G5): a CLOSE is inventory-bound — the open position for a
    /// token belongs to exactly one account, and a close order naming another
    /// account would settle money into a book that never paid for the shares.
    /// Refused, never re-routed: re-routing would be the implicit-ledger
    /// accident (§9.3) under a different name. Opens are unaffected (a BUY
    /// commits its own book's cash); an exit for a token with NO open
    /// position anywhere passes here and is handled by the fill projection
    /// as before. The judgment is per-account first: the REQUEST'S OWN
    /// account holding the token is the legitimate close (the fill lands on
    /// that account's row); the refusal fires only when the request names an
    /// account that holds NOTHING while the token sits in a SIBLING book —
    /// that order would settle into the wrong book.
    pub(crate) fn refuse_cross_account_close(&self, req: &OrderRequest) -> CoreResult<()> {
        if req.side != Side::Sell || !crate::risk::is_close_intent(&req.internal_key) {
            return Ok(());
        }
        let own = self
            .positions
            .open_positions()
            .iter()
            .any(|p| p.token_id == req.token_id && p.account_id == req.account_id);
        if own {
            return Ok(());
        }
        if let Some(p) = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.token_id == req.token_id)
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!(
                    "cross-account close refused: position {} on token {} belongs to \
                     account `{}`, the order names `{}`",
                    p.id, p.token_id, p.account_id, req.account_id
                ),
            ));
        }
        Ok(())
    }

    /// Account↔venue binding (first batch): an order whose token belongs to a
    /// DIFFERENT venue's live round market than the account is pinned to is
    /// refused, naming both venues. Untagged on either side passes — an
    /// unbound account (`venue == ""`, the zero-config default) trades
    /// anywhere, and an order whose token belongs to no labelled market (the
    /// engine down, a legacy corpus) carries no venue evidence to judge. The
    /// venue read is the ORDER'S EXECUTION VENUE (`execution_venue_of`):
    /// a shared token carries one row per venue, and judging on a token-only
    /// read alone would refuse on the ambiguity (or pick the wrong row) —
    /// the account's binding names its own row, the same admission blindness
    /// the engine's `scope_admits_token` resolves.
    pub(crate) fn refuse_cross_venue_order(&self, req: &OrderRequest) -> CoreResult<()> {
        let Some(account) = self.accounts.account(&req.account_id) else {
            // Unknown accounts are refused by the ledger lookup right after;
            // nothing venue-shaped to check here.
            return Ok(());
        };
        let bound = account.venue.as_str();
        if bound.is_empty() {
            return Ok(());
        }
        let token_venue = self.execution_venue_of(req.account_id.as_str(), &req.token_id);
        if token_venue.is_empty() || token_venue == bound {
            return Ok(());
        }
        Err(CoreError::new(
            CoreErrorCode::InvalidParams,
            format!(
                "cross-venue order refused: account `{}` is bound to venue `{bound}` but the \
                 order's token {} belongs to venue `{token_venue}`",
                req.account_id, req.token_id
            ),
        ))
    }

    /// The account's SUBSCRIBED round-duration families — the set of
    /// (venue, duration_sec) pairs this account is allowed to trade — as the
    /// admission gate sees it. THIS PR (B1c) the account book carries no
    /// subscription field (pre-B1d env rows have no rounds key; B1d adds it),
    /// so the set is EMPTY for every account: an empty set means "no declared
    /// restriction", and the gate admits everything — today's behaviour,
    /// byte-identical. B1d assembles the real set here (the comment above the
    /// return is the single seam); hot management (subscribe/unsubscribe at
    /// runtime) lands in B2.
    pub(crate) fn account_duration_subscriptions(
        &self,
        account_id: &AccountId,
    ) -> HashSet<(String, i64)> {
        // Test override first (the gate's teeth must stay constructible
        // without a config surface).
        #[cfg(test)]
        if let Some(subs) = &self.test_duration_subscriptions {
            return subs.clone();
        }
        // B1d 装配：真订阅集 = 账户族声明 rounds × venue 绑定。每个声明的
        // duration 与该账户绑定的 venue 组成一对；未绑 venue（空）账户的
        // 声明作用于所有 venue —— 一行 duration 膨胀为当前 live 市场里该
        // duration 的每个 venue（抖动的 venue 集合由 live 市场承载，声明
        // 本身保持 venue 无关）。空 rounds = 未声明任何限制 ⇒ 空表 ⇒ 门
        // 全放行（回放/单族部署的逐字节不变量）。热管理（增族/移族）
        // 落在 B2。
        let Some(account) = self.accounts.account(account_id) else {
            return HashSet::new();
        };
        if account.rounds.is_empty() {
            return HashSet::new();
        }
        let bound_venue = account.venue.as_str();
        let mut out = HashSet::new();
        if !bound_venue.is_empty() {
            for &dur in &account.rounds {
                out.insert((bound_venue.to_string(), dur));
            }
            return out;
        }
        // Unbound: the declaration speaks for every venue the live book
        // currently labels with each declared duration. A venue with no
        // live market at that duration gets no pair — nothing to admit
        // there anyway.
        if let Some(e) = self.engine.as_ref() {
            for m in e.scanner().markets() {
                if m.round_duration_sec > 0 && account.rounds.contains(&m.round_duration_sec) {
                    out.insert((m.venue.clone(), m.round_duration_sec));
                }
            }
        }
        out
    }

    /// Duration-family admission gate (B1c): an order whose (venue, duration)
    /// family is NOT in the account's subscribed family set is refused with
    /// the AccountLimit vocabulary — the same admission dimension family as
    /// `refuse_cross_venue_order` (which binds the venue axis; this binds the
    /// duration axis on top), NOT a new public contract hop (#559/#568's
    /// untouched list is about new hops, not about extending the account
    /// admission chain's existing dimensions).
    ///
    /// Exemptions copy the frozen-gate precedent (the #174 hatch):
    ///  - CLOSE intents always pass — a position admitted when the family was
    ///    subscribed must never be trapped by a later unsubscribe;
    ///  - an account with NO declared family set (the zero-config / pre-B1d
    ///    shape, and today's always-shape) admits everything — an empty set
    ///    is "no restriction declared", not "subscribed to nothing";
    ///  - an order whose token belongs to no labelled live market (the engine
    ///    down, a legacy corpus) carries no family evidence to judge, so it
    ///    passes — whatever refuses it must be another gate with its own
    ///    reason (same stance the venue guard takes for untagged tokens).
    ///
    /// Placement: the `place_gated` chain calls this right AFTER
    /// `refuse_cross_venue_order` and BEFORE the risk/equity gates, so a
    /// family refusal surfaces before notional is reserved against the
    /// ledger. The call convention, the order and the semantics of every
    /// existing gate are untouched.
    pub(crate) fn refuse_unsubscribed_duration(&self, req: &OrderRequest) -> CoreResult<()> {
        if crate::risk::is_close_order(req) {
            return Ok(());
        }
        let subs = self.account_duration_subscriptions(&req.account_id);
        if subs.is_empty() {
            // No declared subscription set ⇒ no restriction ⇒ admit. Today's
            // behaviour for every account until B1d wires the real set.
            return Ok(());
        }
        // The venue read is the ORDER'S EXECUTION VENUE: a shared token
        // carries one row per venue, and the placing account's binding names
        // its own row — a token-only read could not pick between the
        // candidates (the same blindness the venue guard above sheds).
        let token_venue = self.execution_venue_of(req.account_id.as_str(), &req.token_id);
        if token_venue.is_empty() {
            // No labelled market, no family evidence — same stance as the
            // venue guard's untagged-token pass.
            return Ok(());
        }
        let duration = self.duration_of_token_for_admission_on_venue(&token_venue, &req.token_id);
        if subs.contains(&(token_venue.clone(), duration)) {
            return Ok(());
        }
        Err(CoreError::new(
            CoreErrorCode::AccountLimit,
            format!(
                "unsubscribed round family: account `{}` has no (venue, duration) subscription \
                 for (`{token_venue}`, {duration}s) — order's token {} refused (close intents \
                 are exempt)",
                req.account_id, req.token_id
            ),
        ))
    }

    /// Trading-assets admission gate: an order whose asset is NOT in the
    /// account's subscribed asset set (`Account::assets`) is refused with
    /// `AccountLimit`. Close intents are always exempt, and an empty
    /// `Account::assets` (or blank `req.asset`) means unrestricted.
    pub(crate) fn refuse_unsubscribed_asset(&self, req: &OrderRequest) -> CoreResult<()> {
        if crate::risk::is_close_order(req) {
            return Ok(());
        }
        let Some(account) = self.accounts.account(&req.account_id) else {
            return Ok(());
        };
        if account.assets.is_empty() {
            return Ok(());
        }
        let asset = req.asset.trim().to_ascii_uppercase();
        if asset.is_empty() {
            return Ok(());
        }
        if account
            .assets
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&asset))
        {
            return Ok(());
        }
        Err(CoreError::new(
            CoreErrorCode::AccountLimit,
            format!(
                "unsubscribed trading asset: account `{}` only trades {:?}, refusing `{asset}` \
                 on token {} (close intents are exempt)",
                req.account_id, account.assets, req.token_id
            ),
        ))
    }

    /// Align order size to whole integer shares across BOTH DRY and LIVE
    /// modes (zero fractional shares permitted, zero DRY/LIVE divergence),
    /// preventing fractional-lot venue rejections and reservation/fill drift.
    pub(crate) fn align_order_size_for_venue(&self, req: &mut OrderRequest) -> CoreResult<()> {
        let truncated = blitzkrieg_market_api::unified_execution::floor_binary_shares(req.size);
        if truncated < blitzkrieg_market_api::unified_execution::BINARY_CONTRACT_SHARE_STEP {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!(
                    "order size {} rounds to zero under integer-share rule",
                    req.size
                ),
            ));
        }
        req.size = truncated;
        Ok(())
    }

    /// The round-length family a token's market declares on `venue`, in seconds,
    /// as the admission gate reads it. Resolves the venue-qualified dual-key row
    /// first so shared-token `feed_source` consumers (e.g. `polysimulator`
    /// sharing token ids with `polymarket` under RFC-661 M1) read their own
    /// row's duration instead of hitting token-only ambiguity (`0s`).
    pub(crate) fn duration_of_token_for_admission_on_venue(
        &self,
        venue: &str,
        token_id: &str,
    ) -> i64 {
        self.engine
            .as_ref()
            .and_then(|e| {
                (!venue.is_empty())
                    .then(|| e.market_for_token_on_venue(venue, token_id))
                    .flatten()
                    .or_else(|| e.market_for_token(token_id))
            })
            .map(|m| m.round_duration_sec)
            .unwrap_or(0)
    }

    /// Test seam for the B1c gate's teeth: stages a subscription set that
    /// [`Self::account_duration_subscriptions`] returns for every account.
    /// The real per-account assembly is B1d's (the Account struct gains its
    /// rounds field there); this override exists so the gate's two verdicts
    /// (subscribed / unsubscribed) are provable TODAY, red-green, before any
    /// config surface exists. Never compiled outside tests — production reads
    /// the constant empty set.
    #[cfg(test)]
    pub(crate) fn stage_duration_subscriptions_for_test(&mut self, subs: HashSet<(String, i64)>) {
        self.test_duration_subscriptions = Some(subs);
    }

    /// #774 test seam: stage a fill that reaches the OME after the escalation
    /// sweep has taken its `size - filled_size` snapshot, but before it cancels
    /// the maker — the venue-race window the sweep's fresh re-read exists for.
    /// A single-threaded unit test has no interleaving point there, so the
    /// staged fill is applied at that seam by `run_escalation_sweep`. Never
    /// compiled outside tests.
    #[cfg(test)]
    pub(crate) fn stage_escalation_snapshot_fill_for_test(&mut self, fill: Fill) {
        self.test_escalation_snapshot_fill = Some(fill);
    }

    pub(crate) fn refuse_maintenance_entry(
        &self,
        req: &OrderRequest,
        now_ms: i64,
    ) -> CoreResult<()> {
        if req.side == Side::Buy
            && !crate::risk::is_close_order(req)
            && let Some(reason) = self.maintenance_guard.blocks_new_entries(now_ms)
        {
            return Err(CoreError::new(CoreErrorCode::RiskRejected, reason));
        }
        Ok(())
    }

    pub(crate) fn place_gated(
        &mut self,
        mut req: OrderRequest,
        maker_timeout_ms: i64,
        now_ms: i64,
        entry_gates: bool,
    ) -> CoreResult<PlaceOutcome> {
        let ctx = self.build_admission_context(&req, entry_gates, now_ms);
        let track_entry =
            ctx.entry_gates && !ctx.is_hedge_taker_rescue && !crate::risk::is_close_order(&req);
        if track_entry {
            self.stats.funnel.entry_attempts += 1;
        }
        if let Err(e) = self.stage_pre_flight_guards(&ctx, &req, now_ms) {
            if track_entry {
                self.stats.funnel.rejected_stage1_preflight += 1;
            }
            return Err(e);
        }
        if let Err(e) = self.stage_account_and_venue_gates(&ctx, &mut req, now_ms) {
            if track_entry {
                self.stats.funnel.rejected_stage2_account_venue += 1;
            }
            return Err(e);
        }
        let fv_prob_for_calib = if crate::engine_split::alpha_risk_split_v1_enabled() {
            match self.stage_entry_split_v1(&ctx, &mut req, now_ms) {
                Ok(v) => v,
                Err((origin, code, e)) => {
                    if track_entry {
                        self.stats.funnel.record_stage3_rejection(origin, code);
                    }
                    return Err(e);
                }
            }
        } else {
            match self.stage_entry_risk_and_smart_route(&ctx, &req, now_ms) {
                Ok(v) => v,
                Err(e) => {
                    if track_entry {
                        let (origin, code) =
                            crate::engine_split::classify_stage3_rejection(&e.message);
                        self.stats.funnel.record_stage3_rejection(origin, code);
                    }
                    return Err(e);
                }
            }
        };
        if let Err(e) = self.check_taker_buy_share_amplification(&ctx, &req) {
            if track_entry {
                self.stats.funnel.record_stage3_rejection(
                    crate::engine_split::EngineOrigin::RiskEngine,
                    "risk.share_amplification".to_string(),
                );
            }
            return Err(e);
        }
        match self.stage_sell_liquidity_and_gap_fill(&ctx, &req, now_ms) {
            Ok(Some(standing)) => {
                if track_entry {
                    self.stats.funnel.entry_replayed += 1;
                }
                return Ok(standing);
            }
            Ok(None) => {}
            Err(e) => {
                if track_entry {
                    self.stats.funnel.rejected_stage4_liquidity += 1;
                }
                return Err(e);
            }
        }

        // ── Issue #185: the durable intent gate ─────────────────────────────
        // Every refusal gate and the #848 replace have had their turn above;
        // the next statement is the first WRITE (a reservation). Claiming the
        // intent HERE is what makes the guard honest: a duplicate is answered
        // from the first submit's recorded result and can never reach the
        // reservation or the OME. `Open` = nothing claimed (a close, an
        // escalation, or a core with no store wired) — unchanged behaviour.
        let intent_owned = match self.intent_gate(&req, now_ms) {
            Ok(IntentGate::Open) => None,
            Ok(IntentGate::Replay(outcome)) => {
                if track_entry {
                    self.stats.funnel.entry_replayed += 1;
                }
                return Ok(outcome);
            }
            Ok(IntentGate::ReplayRefusal(err)) => {
                if track_entry {
                    self.stats.funnel.rejected_stage5_submit += 1;
                }
                return Err(err);
            }
            Ok(IntentGate::Claimed(key)) => Some(key),
            Err(e) => {
                if track_entry {
                    self.stats.funnel.rejected_stage5_submit += 1;
                }
                return Err(e);
            }
        };

        let id = self.new_order_id();
        let buy = req.side == Side::Buy;
        let req_account = req.account_id.clone();
        let req_token = req.token_id.clone();

        // Reserve BUY notional up front (prevents over-commitment). E28: the
        // reservation commits cash in the REQUEST'S OWN book.
        if buy {
            let reserve_res = self
                .accounts
                .get_mut(&req.account_id)
                .and_then(|l| l.reserve(&id, req.price * req.size));
            if let Err(e) = reserve_res {
                if track_entry {
                    self.stats.funnel.rejected_stage5_submit += 1;
                }
                return Err(e);
            }
        }

        // #351 order lifecycle: the decision is THIS instant; the leg arrives
        // at the venue `taker_latency_ms` later and its report lands
        // `taker_rtt_ms` after that. Zero dials = all three collapse to
        // `now_ms`, the historic immediate-fill behaviour.
        let execute_at = now_ms.saturating_add(self.config.fill_model.taker_latency_ms.max(0));
        let report_at = execute_at.saturating_add(self.config.fill_model.taker_rtt_ms.max(0));

        let req_account_str = req.account_id.as_str().to_string();
        let arrival_ask = if buy && !crate::risk::is_close_intent(&req.internal_key) {
            self.books
                .get(&req.token_id)
                .and_then(|b| b.best_ask())
                .filter(|p| *p > Decimal::ZERO)
        } else {
            None
        };

        if let Err(e) = self.ome.submit(SubmitParams {
            decision_at_ms: now_ms,
            execute_at_ms: execute_at,
            report_at_ms: report_at,
            order_id: id.clone(),
            request: req,
            submitted_at_ms: now_ms,
            maker_timeout_ms,
            // B1b: the order's round-length family, resolved three-state off
            // the token's market and the account's grid.
            round_duration_sec: self.round_family_of_token(&req_account_str, &req_token),
        }) {
            // #537: same rollback contract as the pre-submit path — a submit
            // refusal must not strand the notional it just reserved.
            if buy && let Some(l) = self.accounts.get_mut(&req_account).ok() {
                l.release(&id);
            }
            // #185: no order exists behind this claim — release it so a later
            // attempt inside the round window is not refused by a phantom.
            if let Some(key) = &intent_owned {
                self.abandon_intent(key, now_ms);
            }
            if track_entry {
                self.stats.funnel.rejected_stage5_submit += 1;
            }
            return Err(e);
        }
        if let Some(ask) = arrival_ask {
            if self.pending_arrival_ask.len() >= 512 {
                self.pending_arrival_ask.clear();
            }
            self.pending_arrival_ask.insert(id.clone(), ask);
        }
        let rejection = match self.place_after_submit(&id, maker_timeout_ms, now_ms) {
            Ok(r) => r,
            Err(e) => {
                // The order IS registered in the OME now: record it as the
                // intent's result before propagating, or a duplicate would be
                // free to place a second order for an order that exists. The
                // status read reflects whatever transition the error left.
                if let Some(key) = &intent_owned {
                    let status = self
                        .ome
                        .get(&id)
                        .map(|o| o.status)
                        .unwrap_or(OrderStatus::Pending);
                    self.settle_intent_ordered(
                        key,
                        &PlaceOutcome {
                            order_id: id.clone(),
                            status,
                            rejection: Some(e.clone()),
                        },
                        now_ms,
                    );
                }
                if track_entry {
                    self.stats.funnel.rejected_stage5_submit += 1;
                }
                return Err(e);
            }
        };

        let status = self
            .ome
            .get(&id)
            .map(|o| o.status)
            .unwrap_or(OrderStatus::Pending);
        if rejection.is_none()
            && let Some(pred_prob) = fv_prob_for_calib
        {
            if self.pending_fv_predictions.len() >= 1024 {
                self.pending_fv_predictions.clear();
            }
            self.pending_fv_predictions
                .insert((req_account_str.clone(), req_token.clone()), pred_prob);
        }
        self.emit_order(&id);
        if !self.replay_sched()
            && rejection.is_none()
            && status != OrderStatus::Rejected
            && let Some(order) = self.ome.get(&id).cloned()
        {
            let side_label = match order.side {
                Side::Buy => "买入",
                Side::Sell => "卖出",
            };
            let notional = (order.price * order.size).round_dp(2);
            let venue = self
                .accounts
                .account(&order.account_id)
                .map(|a| a.venue.clone())
                .filter(|v| !v.is_empty());
            let dir_upper = order.direction.to_ascii_uppercase();
            self.emit_alert(blitzkrieg_market_api::SystemAlertEvent {
                level: blitzkrieg_market_api::AlertLevel::Warn,
                event_type: blitzkrieg_market_api::AlertEventType::OrderPlaced,
                account_id: Some(order.account_id.as_str().to_string()),
                venue,
                message: format!(
                    "{side_label} {} {} | 策略: {} | 价格: ${} × {} 股 (约 ${}) | 模式: {:?} | 状态: {:?}",
                    order.asset,
                    dir_upper,
                    order.strategy,
                    order.price.round_dp(4),
                    order.size.round_dp(2),
                    notional,
                    order.mode,
                    status,
                ),
                timestamp_ms: now_ms,
            });
        }
        if self.policies.execution.wakes_external_executor() {
            self.order_activity_notify.notify_waiters();
        }
        let outcome = PlaceOutcome {
            order_id: id,
            status,
            rejection,
        };
        // #185: record the FIRST submit's real result, so every duplicate
        // replays exactly this (same order id, same status, same rejection).
        if let Some(key) = &intent_owned {
            self.settle_intent_ordered(key, &outcome, now_ms);
        }
        if track_entry {
            if outcome.rejection.is_some() {
                self.stats.funnel.entry_submitted_rejected += 1;
            } else {
                self.stats.funnel.entry_admitted += 1;
            }
        }
        Ok(outcome)
    }

    /// Configure the High-Conviction directional routing gate & instantaneous
    /// liquidity-cliff route sleep parameters at runtime.
    pub fn set_high_conviction_gate(&mut self, cfg: crate::spot_panic::HighConvictionConfig) {
        self.spot_panic_guard.set_high_conviction_config(cfg);
    }
}

mod engine_split_entry;
mod execution;
mod pipeline;
