//! Per-account SDARE (Shadow-Driven Adaptive Risk Engine) runtime orchestration.
//!
//! Wires `HardRiskKernel` (Layer 1) and `AdaptiveRiskEngine` (Layer 2) into the
//! live/dry/replay exit loop with strict per-account isolation, SQLite
//! persistence (`risk.sdare.config`), fail-safe circuit breakers, single
//! in-flight exit locking, integer-share dust prevention, and real
//! counterfactual recording.

use crate::model::{AccountId, CoreError, CoreErrorCode, CoreResult, ExitReason, Side};
use crate::position::{ClosedPosition, OpenPosition};
use crate::risk::account_store::SDARE_CONFIG_SETTING;
use crate::risk::adaptive_engine::{
    AccountSdareState, SdareModeSource, SdarePersistedConfig, SdareStatusView,
};
use crate::risk::adaptive_profit::ProfitProtectionInput;
use crate::risk::counterfactual::{CounterfactualGroup, CounterfactualTradeRecord};
use crate::risk::hard_kernel::{AdaptiveControlMode, HardRiskSnapshot};
use crate::risk::thesis_death::ThesisPositionContext;
use crate::schema::{Event, SetSdareParams, SetSdareResult};
use crate::service::helpers::exit_intent_key;
use crate::service::risk_admission::exit_jobs::ExitJob;
use crate::store::AccountScope;
use blitzkrieg_market_api::risk_decision::{
    ArbitratedRiskIntent, ExitRiskState, RecommendedAction, RiskDecisionOrigin,
};
use blitzkrieg_market_api::thesis::MarketMicrostructureState;
use rust_decimal::Decimal;
use std::collections::HashSet;

use super::Core;

/// Polymarket / binary venue minimum executable share lot for partial exits.
const SDARE_MIN_EXECUTABLE_SHARES: i64 = 5;

impl Core {
    /// Immutable view of an account's SDARE runtime state (if initialized).
    pub fn sdare_state(&self, account_id: &str) -> Option<&AccountSdareState> {
        let acct = Self::normalize_sdare_account(account_id);
        self.account_sdare.get(acct.as_str())
    }

    /// Factory-default SDARE state for an account with no persisted
    /// `risk.sdare.config` row:
    /// - Production / durable-store sessions (`self.store.is_some()` and not
    ///   offline replay, identical across `dry` and `live`): `Active`.
    /// - Offline replay and store-less in-process harnesses: `ShadowAudit`
    ///   unless explicitly switched via `risk.setSdare`.
    fn default_sdare_state(&self) -> AccountSdareState {
        if self.store.is_some() && !self.replay_sched() {
            AccountSdareState::new_active_default()
        } else {
            AccountSdareState::new_shadow_default()
        }
    }

    /// Mutable reference to an account's SDARE runtime state, lazily creating
    /// the default state when absent.
    pub fn sdare_state_mut(&mut self, account_id: &str) -> &mut AccountSdareState {
        let acct = Self::normalize_sdare_account(account_id);
        let default_state = self.default_sdare_state();
        self.account_sdare.entry(acct).or_insert(default_state)
    }

    /// True iff `account_id` is in `Active` SDARE mode and genuinely governing
    /// routine exits for its open positions.
    pub fn sdare_is_governing_routine_exits(&self, account_id: &str) -> bool {
        let acct = Self::normalize_sdare_account(account_id);
        self.account_sdare.get(acct.as_str()).map_or_else(
            || self.default_sdare_state().is_governing_routine_exits(),
            AccountSdareState::is_governing_routine_exits,
        )
    }

    /// True iff `pos` is in SDARE's routine exit evaluation scope.
    ///
    /// Hedge legs, `pair_*` strategies, and strategies configured with
    /// `holds_to_settlement` are excluded from SDARE evaluation and continue
    /// using their dedicated settlement/holder stop paths.
    pub fn sdare_position_eligible(&self, pos: &OpenPosition) -> bool {
        pos.shares > Decimal::ZERO
            && pos.entry_price > Decimal::ZERO
            && !crate::position::is_hedge_strategy(&pos.strategy)
            && !pos.strategy.starts_with("pair_")
            && !self
                .engine
                .as_ref()
                .is_some_and(|e| e.strategy_holds_to_settlement(&pos.strategy))
    }

    /// True iff SDARE is actively governing routine exits for this specific
    /// position (account is in `Active` mode AND position is SDARE-eligible).
    pub fn sdare_governs_position(&self, pos: &OpenPosition) -> bool {
        self.sdare_is_governing_routine_exits(pos.account_id.as_str())
            && self.sdare_position_eligible(pos)
    }

    /// Per-account Two-World SDARE status snapshot for `risk.limits` and
    /// `risk.setSdare` receipts.
    pub fn sdare_status_view_for(
        &self,
        account_id: &str,
        max_recent_audits: usize,
    ) -> SdareStatusView {
        let acct = Self::normalize_sdare_account(account_id);
        if let Some(st) = self.account_sdare.get(acct.as_str()) {
            st.status_view(acct.as_str(), max_recent_audits)
        } else {
            self.default_sdare_state()
                .status_view(acct.as_str(), max_recent_audits)
        }
    }

    fn normalize_sdare_account(account_id: &str) -> String {
        let trimmed = account_id.trim();
        if trimmed.is_empty() {
            crate::model::default_account_id().to_string()
        } else {
            trimmed.to_string()
        }
    }

    /// Keep legacy default-account fields (`self.hard_risk_kernel` and
    /// `self.adaptive_risk_engine`) synchronized with `account_sdare["default"]`
    /// so any caller inspecting them sees live state.
    pub(crate) fn sync_default_sdare_mirrors(&mut self, account_id: &str) {
        let default_id = crate::model::default_account_id();
        if account_id == default_id.as_str()
            && let Some(st) = self.account_sdare.get(default_id.as_str())
        {
            self.hard_risk_kernel = st.kernel.clone();
            self.adaptive_risk_engine = st.engine.clone();
        }
    }

    /// Cancel all resting SDARE-originated exit orders (`exit-sdare:` prefix)
    /// for `account_id`, returning how many orders were cancelled.
    ///
    /// Leaves `HardRiskKernel::open_exit_exposures` intact so any unfinished
    /// exposure remains explicitly tracked until closed or reconciled.
    pub fn sdare_cancel_resting_exits(&mut self, account_id: &str, now_ms: i64) -> usize {
        let acct = AccountId::from(Self::normalize_sdare_account(account_id).as_str());
        let ids: Vec<String> = self
            .ome
            .live_orders()
            .into_iter()
            .filter(|o| {
                o.status.is_live()
                    && !o.cancel_requested
                    && o.account_id == acct
                    && o.internal_key.starts_with("exit-sdare:")
            })
            .map(|o| o.order_id.clone())
            .collect();
        let mut cancelled = 0usize;
        for id in ids {
            match self.cancel(&id, now_ms) {
                Ok(_) => cancelled += 1,
                Err(e) => {
                    tracing::warn!(
                        target: "risk",
                        account = %acct,
                        order = %id,
                        error = %e.message,
                        "sdare: failed to cancel resting exit-sdare order"
                    );
                }
            }
        }
        cancelled
    }

    /// Apply a per-account SDARE mode or threshold update (`risk.setSdare`).
    ///
    /// Plan-first: validates target account and every numeric threshold before
    /// mutating runtime state or persisting to SQLite `account_settings` under
    /// `risk.sdare.config`. Never modifies `execution_policy` or
    /// `account_exit_policy`.
    pub fn apply_sdare_set(
        &mut self,
        params: &SetSdareParams,
        actor: &str,
        now_ms: i64,
    ) -> CoreResult<SetSdareResult> {
        let target = self.resolve_set_target(params.account_id.as_deref(), "risk.setSdare")?;

        if !params.reset_defaults
            && params.control_mode.is_none()
            && params.adaptive_profit.is_none()
            && params.thesis_death.is_none()
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                "risk.setSdare requires controlMode, adaptiveProfit, thesisDeath, or resetDefaults",
            ));
        }

        let current_cfg = self
            .account_sdare
            .get(target.as_str())
            .map(AccountSdareState::persisted_config)
            .unwrap_or_default();
        let previous_mode = current_cfg.control_mode;

        let mut next_cfg = if params.reset_defaults {
            SdarePersistedConfig {
                control_mode: params.control_mode.unwrap_or(AdaptiveControlMode::Active),
                ..SdarePersistedConfig::default()
            }
        } else {
            current_cfg.clone()
        };

        if let Some(mode) = params.control_mode {
            next_cfg.control_mode = mode;
        }
        if let Some(p) = &params.adaptive_profit {
            if let Some(v) = p.min_activation_mfe_pct {
                next_cfg.adaptive_profit.min_activation_mfe_pct = v;
            }
            if let Some(v) = p.base_giveback_ratio {
                next_cfg.adaptive_profit.base_giveback_ratio = v;
            }
            if let Some(v) = p.tight_giveback_ratio {
                next_cfg.adaptive_profit.tight_giveback_ratio = v;
            }
            if let Some(v) = p.expiry_compression_sec {
                next_cfg.adaptive_profit.expiry_compression_sec = v;
            }
            if let Some(v) = p.thin_liquidity_ratio {
                next_cfg.adaptive_profit.thin_liquidity_ratio = v;
            }
            if let Some(v) = p.partial_reduce_fraction {
                next_cfg.adaptive_profit.partial_reduce_fraction = v;
            }
            if let Some(v) = p.decision_ttl_ms {
                next_cfg.adaptive_profit.decision_ttl_ms = v;
            }
        }
        if let Some(t) = &params.thesis_death {
            if let Some(v) = t.min_entry_obi {
                next_cfg.thesis_death.min_entry_obi = v;
            }
            if let Some(v) = t.obi_collapse_threshold {
                next_cfg.thesis_death.obi_collapse_threshold = v;
            }
            if let Some(v) = t.spot_reversal_bps {
                next_cfg.thesis_death.spot_reversal_bps = v;
            }
            if let Some(v) = t.liquidity_collapse_ratio {
                next_cfg.thesis_death.liquidity_collapse_ratio = v;
            }
            if let Some(v) = t.spread_widening_mult {
                next_cfg.thesis_death.spread_widening_mult = v;
            }
            if let Some(v) = t.max_price_impact_ratio {
                next_cfg.thesis_death.max_price_impact_ratio = v;
            }
            if let Some(v) = t.weakening_threshold {
                next_cfg.thesis_death.weakening_threshold = v;
            }
            if let Some(v) = t.dead_threshold {
                next_cfg.thesis_death.dead_threshold = v;
            }
            if let Some(v) = t.decision_ttl_ms {
                next_cfg.thesis_death.decision_ttl_ms = v;
            }
        }

        if let Err(msg) = next_cfg.validate() {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("{msg}; nothing was applied"),
            ));
        }

        // Persist to SQLite `account_settings` first when a store is wired so
        // disk failure never leaves memory ahead of durable state.
        let persisted = if let Some(store) = self.store.as_deref() {
            let encoded = serde_json::to_string(&next_cfg).map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("failed to serialize SDARE config: {e}"),
                )
            })?;
            let acct_id = AccountId::from(target.as_str());
            store
                .put_setting(
                    AccountScope::new(&acct_id),
                    SDARE_CONFIG_SETTING,
                    Some(&encoded),
                )
                .map_err(|e| {
                    CoreError::new(
                        CoreErrorCode::Internal,
                        format!("failed to persist SDARE config: {e}"),
                    )
                })?;
            true
        } else {
            false
        };

        // Mutate live runtime state for `target` only.
        {
            let st = self.sdare_state_mut(&target);
            st.kernel.set_mode(next_cfg.control_mode);
            st.engine.set_configs(
                next_cfg.thesis_death.clone(),
                next_cfg.adaptive_profit.clone(),
            );
            st.mode_source = SdareModeSource::Operator;
            if persisted {
                st.persisted_mode = Some(next_cfg.control_mode);
            }
            // Explicit operator mode/config update resets circuit-breaker counters.
            st.consecutive_exit_rejects = 0;
            st.eval_total_count = 0;
            st.eval_missing_price_count = 0;
            if next_cfg.control_mode != AdaptiveControlMode::Frozen {
                st.freeze_reason = None;
            }
        }

        // Leaving `Active` immediately cancels resting `exit-sdare:` orders while
        // preserving `open_exit_exposures` in `HardRiskKernel`.
        let cancelled_exit_orders = if previous_mode == AdaptiveControlMode::Active
            && next_cfg.control_mode != AdaptiveControlMode::Active
        {
            self.sdare_cancel_resting_exits(&target, now_ms)
        } else {
            0
        };

        self.sync_default_sdare_mirrors(&target);

        let reason = params
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        tracing::info!(
            target: "risk",
            account = %target,
            actor = %actor,
            previous_mode = ?previous_mode,
            control_mode = ?next_cfg.control_mode,
            cancelled_exit_orders,
            persisted,
            reason = ?reason,
            "risk.setSdare applied"
        );

        let sdare = self.sdare_status_view_for(&target, 20);
        Ok(SetSdareResult {
            account_id: target,
            previous_mode,
            control_mode: next_cfg.control_mode,
            cancelled_exit_orders,
            persisted,
            persistence: if persisted { "store" } else { "none" },
            effect: "live",
            at_ms: now_ms,
            actor: actor.to_string(),
            reason,
            sdare,
        })
    }

    /// Evaluate all eligible open positions through each account's SDARE
    /// `HardRiskKernel` + `AdaptiveRiskEngine`.
    ///
    /// Runs across all 4 modes so live telemetry (`active_positions`,
    /// `recent_decisions`, `evaluated_at_ms`) stays truthful even in
    /// `ShadowAudit`, `Frozen`, or `RolledBack`, while strictly emitting
    /// `ExitJob`s ONLY when:
    /// - Layer 1 `HardRiskCommand` triggers a mandatory exit (`P1`), OR
    /// - Layer 2 advisory wins in `Active` mode.
    pub(crate) fn sdare_evaluate_open_positions(
        &mut self,
        has_job: &mut HashSet<String>,
        now_ms: i64,
    ) -> Vec<ExitJob> {
        let open_snapshot: Vec<OpenPosition> = self.positions.open_positions().to_vec();
        if open_snapshot.is_empty() {
            return Vec::new();
        }

        let mut jobs: Vec<ExitJob> = Vec::new();
        let mut newly_frozen_accounts: Vec<(String, String)> = Vec::new();
        let mut touched_accounts: HashSet<String> = HashSet::new();

        for pos in &open_snapshot {
            if !self.sdare_position_eligible(pos) {
                continue;
            }
            if pos.expires_at_ms > 0 && now_ms >= pos.expires_at_ms {
                continue;
            }

            let acct_str = pos.account_id.as_str().to_string();
            touched_accounts.insert(acct_str.clone());
            let exit_cfg = self.exit_config_for(&pos.account_id);
            let max_book_age_ms = exit_cfg.max_book_age_sec.max(0).saturating_mul(1_000);

            let (market, current_bid, current_price_opt, bid_depth, book_fresh) =
                self.build_sdare_market_state(pos, max_book_age_ms, now_ms);

            // Check missing-price fail-safe circuit breaker.
            let price_present = current_price_opt.is_some_and(|p| p > Decimal::ZERO) && book_fresh;
            let tripped_freeze = {
                let st = self.sdare_state_mut(&acct_str);
                if st.note_eval_observation(now_ms, price_present) {
                    st.freeze_reason.clone()
                } else {
                    None
                }
            };
            if let Some(reason) = tripped_freeze {
                newly_frozen_accounts.push((acct_str.clone(), reason));
            }

            // Deterministic Layer 1 HardRiskSnapshot (P0/P1 supremacy).
            let hold_sec = (now_ms.saturating_sub(pos.entered_at_ms)) / 1_000;
            let past_grace = hold_sec >= exit_cfg.exit_grace_sec;
            let judge_px = current_bid
                .filter(|p| *p > Decimal::ZERO)
                .or(current_price_opt);
            let mut hard_floor_breached = false;
            let mut hard_stop_detail: Option<String> = None;
            if book_fresh
                && past_grace
                && let Some(px) = judge_px
                && px > Decimal::ZERO
            {
                if exit_cfg.floor_stop_price > Decimal::ZERO && px <= exit_cfg.floor_stop_price {
                    hard_floor_breached = true;
                    hard_stop_detail = Some(format!(
                        "floor_stop_price {} breached at {}",
                        exit_cfg.floor_stop_price, px
                    ));
                } else if self.is_catastrophic_stop_bypass(pos, px, &exit_cfg, now_ms) {
                    hard_floor_breached = true;
                    hard_stop_detail = Some(format!(
                        "catastrophic hard floor breached at {} (entry {})",
                        px, pos.entry_price
                    ));
                }
            }

            let hard_snap = HardRiskSnapshot {
                account_id: acct_str.clone(),
                position_id: pos.id.clone(),
                instrument_id: pos.token_id.clone(),
                kill_switch_active: self.is_killed(),
                account_frozen: self
                    .account_gates()
                    .get(&acct_str)
                    .is_some_and(|g| g.blocked),
                daily_loss_tripped: self
                    .positions
                    .daily_loss_tripped_for(pos.account_id.as_str()),
                loss_breaker_halted: self.breaker.is_halted(&pos.strategy, now_ms),
                hard_floor_stop_breached: hard_floor_breached,
                hard_stop_detail,
            };

            let ctx = ThesisPositionContext {
                decision_id: format!("sdare:{}:{}", pos.id, now_ms),
                audit_correlation_id: format!("corr:{}:{}", pos.id, now_ms),
                account_id: acct_str.clone(),
                position_id: pos.id.clone(),
                strategy_id: pos.strategy.clone(),
                instrument_id: pos.token_id.clone(),
                held_shares: pos.shares.trunc(),
                input_snapshot_hash: format!(
                    "tok:{}:ts:{}:px:{}",
                    pos.token_id,
                    market.book_ts_ms,
                    current_price_opt
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "none".into())
                ),
            };

            let peak_price = {
                let from_high = pos.entry_price
                    * (Decimal::ONE + pos.state.high_pnl_pct / Decimal::ONE_HUNDRED);
                current_price_opt
                    .map(|p| from_high.max(p))
                    .unwrap_or(from_high)
                    .max(pos.entry_price)
            };
            let trough_price = {
                let from_low =
                    pos.entry_price * (Decimal::ONE + pos.state.low_pnl_pct / Decimal::ONE_HUNDRED);
                current_price_opt
                    .map(|p| from_low.min(p))
                    .unwrap_or(from_low)
                    .min(pos.entry_price)
            };
            let time_to_expiry_sec = (pos.expires_at_ms > 0)
                .then(|| pos.expires_at_ms.saturating_sub(now_ms).max(0) / 1_000);
            let entry_bid_depth = pos
                .entry_thesis
                .as_ref()
                .map(|t| t.entry_bid_depth)
                .filter(|d| *d > Decimal::ZERO)
                .unwrap_or(bid_depth);

            let profit_in = ProfitProtectionInput {
                entry_price: pos.entry_price,
                current_price: current_price_opt.unwrap_or(Decimal::ZERO),
                peak_price,
                trough_price,
                time_to_expiry_sec,
                entry_bid_depth,
                current_bid_depth: bid_depth,
                current_spread: market.current_spread,
                current_regime: market.current_regime.clone(),
                thesis_state: blitzkrieg_market_api::risk_decision::ThesisHealthState::Unknown,
                book_ts_ms: market.book_ts_ms,
                observed_at_ms: now_ms,
                data_complete: market.data_complete && current_price_opt.is_some(),
            };

            let result = {
                let st = self.sdare_state_mut(&acct_str);
                st.engine.evaluate_position(
                    &mut st.kernel,
                    &hard_snap,
                    &ctx,
                    pos.entry_thesis.as_ref(),
                    &market,
                    Some(&profit_in),
                )
            };

            let Some(intent) = result.dispatch_intent else {
                continue;
            };

            // Enforce single in-flight exit lock & no double-sell.
            if has_job.contains(&pos.id)
                || self.is_already_paired_hedge_exit_position(pos)
                || self
                    .ome
                    .has_live_for_account(&pos.account_id, &pos.token_id, Side::Sell)
            {
                continue;
            }

            let partial_naked_cap = self.partial_naked_close_shares(pos);
            if partial_naked_cap.is_some_and(|n| n < Decimal::ONE) {
                continue;
            }

            let Some(exec_price) = current_bid
                .filter(|p| *p > Decimal::ZERO)
                .or(current_price_opt.filter(|p| *p > Decimal::ZERO))
            else {
                continue;
            };

            let (reason, tag, close_shares, exit_origin, origin_reason_code) = match intent {
                ArbitratedRiskIntent::HardCommand(cmd) => {
                    if !cmd.action.is_exposure_reducing() {
                        continue;
                    }
                    (
                        ExitReason::StopLoss,
                        "hard_floor",
                        partial_naked_cap,
                        crate::engine_split::ExitOrigin::RiskSystemicExit,
                        "risk.exit.hard_floor".to_string(),
                    )
                }
                ArbitratedRiskIntent::AdvisoryDecision(dec) => {
                    let (base_reason, origin) = match dec.origin {
                        RiskDecisionOrigin::ThesisDeathDetector => (
                            ExitReason::ThesisDeathExit,
                            crate::engine_split::ExitOrigin::AlphaStrategyExit,
                        ),
                        RiskDecisionOrigin::AdaptiveProfitProtection => (
                            ExitReason::TrailingStop,
                            crate::engine_split::ExitOrigin::AlphaStrategyExit,
                        ),
                        _ => (
                            ExitReason::StopLoss,
                            crate::engine_split::ExitOrigin::RiskSystemicExit,
                        ),
                    };
                    let origin_prefix = match origin {
                        crate::engine_split::ExitOrigin::AlphaStrategyExit => "alpha.exit",
                        crate::engine_split::ExitOrigin::RiskSystemicExit => "risk.exit",
                    };
                    match dec.recommended_action {
                        RecommendedAction::ExitPosition { .. } => {
                            let tag = match dec.origin {
                                RiskDecisionOrigin::ThesisDeathDetector => "thesis_death",
                                RiskDecisionOrigin::AdaptiveProfitProtection => "profit_exit",
                                _ => "advisory_exit",
                            };
                            (
                                base_reason,
                                tag,
                                partial_naked_cap,
                                origin,
                                format!("{origin_prefix}.{tag}"),
                            )
                        }
                        RecommendedAction::ReducePosition {
                            target_reduce_shares,
                            ..
                        } => {
                            let min_lot = self
                                .config
                                .share_band_for(&acct_str)
                                .0
                                .max(Decimal::from(SDARE_MIN_EXECUTABLE_SHARES));
                            let held = partial_naked_cap
                                .map_or(pos.shares, |c| pos.shares.min(c))
                                .trunc();
                            let reduce = target_reduce_shares.floor();
                            if held < min_lot {
                                continue;
                            }
                            let remainder = held - reduce;
                            let (full_tag, partial_tag) = match dec.origin {
                                RiskDecisionOrigin::ThesisDeathDetector => {
                                    ("thesis_reduce_full", "thesis_reduce")
                                }
                                _ => ("profit_reduce_full", "profit_reduce"),
                            };
                            if reduce < min_lot || remainder < min_lot {
                                // Merge into a full exit to guarantee zero unsellable dust.
                                (
                                    base_reason,
                                    full_tag,
                                    partial_naked_cap,
                                    origin,
                                    format!("{origin_prefix}.{full_tag}"),
                                )
                            } else {
                                (
                                    base_reason,
                                    partial_tag,
                                    Some(reduce),
                                    origin,
                                    format!("{origin_prefix}.{partial_tag}"),
                                )
                            }
                        }
                        _ => continue,
                    }
                }
            };

            has_job.insert(pos.id.clone());
            jobs.push(ExitJob {
                position_id: pos.id.clone(),
                token: pos.token_id.clone(),
                condition_id: pos.condition_id.clone(),
                price: exec_price,
                reason,
                use_maker: false,
                exit_price: None,
                internal_key: exit_intent_key("exit-sdare", pos, tag),
                strategy: pos.strategy.clone(),
                asset: pos.asset.clone(),
                direction: pos.direction.as_str().to_string(),
                account_id: pos.account_id.clone(),
                close_shares,
                exit_origin,
                origin_reason_code,
            });
        }

        // Handle any accounts whose missing-price breaker tripped into Frozen.
        for (acct, reason) in newly_frozen_accounts {
            let cancelled = self.sdare_cancel_resting_exits(&acct, now_ms);
            let msg = format!(
                "sdare_circuit_breaker_frozen [{acct}]: {reason} (cancelled {cancelled} resting exit-sdare order(s))"
            );
            tracing::warn!(target: "risk", account = %acct, %reason, cancelled, "SDARE circuit breaker tripped to Frozen");
            self.emit(Event::RiskAlert {
                code: CoreErrorCode::RiskRejected,
                message: msg,
            });
        }

        for acct in touched_accounts {
            self.sync_default_sdare_mirrors(&acct);
        }

        jobs
    }

    fn build_sdare_market_state(
        &self,
        pos: &OpenPosition,
        max_book_age_ms: i64,
        now_ms: i64,
    ) -> (
        MarketMicrostructureState,
        Option<Decimal>,
        Option<Decimal>,
        Decimal,
        bool,
    ) {
        let regime = self.spot_panic_guard.level().as_str().to_string();
        let current_spot_price = self.fair_value_engine.latest_spot_price(&pos.asset);

        let Some(book) = self.books.get(&pos.token_id) else {
            let state = MarketMicrostructureState {
                current_obi: None,
                current_spread: None,
                current_bid_depth: Decimal::ZERO,
                current_ask_depth: Decimal::ZERO,
                current_spot_price,
                current_spot_lead_bps: None,
                current_regime: regime,
                current_conditional_expectancy: None,
                current_price: pos.mark(),
                realized_price_impact_bps: None,
                expected_price_impact_bps: None,
                observed_at_ms: now_ms,
                book_ts_ms: 0,
                data_complete: false,
            };
            return (state, None, pos.mark(), Decimal::ZERO, false);
        };

        let book_fresh = book.received_ms > 0
            && (max_book_age_ms <= 0 || now_ms.saturating_sub(book.received_ms) <= max_book_age_ms);
        let best_bid = book.best_bid().filter(|p| *p > Decimal::ZERO);
        let best_ask = book.best_ask().filter(|p| *p > Decimal::ZERO);
        let current_spread = match (best_bid, best_ask) {
            (Some(b), Some(a)) if a >= b => Some((a - b).round_dp(6)),
            _ => None,
        };
        let bid_depth: Decimal = book
            .bids
            .iter()
            .filter(|(p, s)| *p > Decimal::ZERO && *s > Decimal::ZERO)
            .map(|(_, s)| *s)
            .sum();
        let ask_depth: Decimal = book
            .asks
            .iter()
            .filter(|(p, s)| *p > Decimal::ZERO && *s > Decimal::ZERO)
            .map(|(_, s)| *s)
            .sum();
        let total_depth = bid_depth + ask_depth;
        let current_obi = if total_depth > Decimal::ZERO {
            Some(((bid_depth - ask_depth) / total_depth).round_dp(6))
        } else {
            None
        };
        let current_price = best_bid.or(best_ask).or_else(|| pos.mark());
        let data_complete = book_fresh && best_bid.is_some() && current_obi.is_some();

        let state = MarketMicrostructureState {
            current_obi,
            current_spread,
            current_bid_depth: bid_depth,
            current_ask_depth: ask_depth,
            current_spot_price,
            current_spot_lead_bps: None,
            current_regime: regime,
            current_conditional_expectancy: None,
            current_price,
            realized_price_impact_bps: None,
            expected_price_impact_bps: None,
            observed_at_ms: now_ms,
            book_ts_ms: book.received_ms,
            data_complete,
        };
        (state, best_bid, current_price, bid_depth, book_fresh)
    }

    /// Note a successfully submitted SDARE exit order, clearing consecutive
    /// rejection streak for that account.
    pub(crate) fn sdare_note_exit_submitted(&mut self, account_id: &str) {
        let acct = Self::normalize_sdare_account(account_id);
        let st = self.sdare_state_mut(&acct);
        st.note_exit_success();
        self.sync_default_sdare_mirrors(&acct);
    }

    /// Note a real fill delta on an `exit-sdare:` order. Only real fills
    /// advance `ExitRiskState::PartiallyExiting`; unconfirmed submissions never
    /// mark an exit completed.
    pub(crate) fn sdare_note_exit_fill(
        &mut self,
        account_id: &str,
        position_id: &str,
        remaining_shares: Decimal,
    ) {
        let acct = Self::normalize_sdare_account(account_id);
        let st = self.sdare_state_mut(&acct);
        st.note_exit_success();
        if remaining_shares > Decimal::ZERO {
            let _ = st
                .kernel
                .transition_exit_state(position_id, ExitRiskState::PartiallyExiting);
        }
        self.sync_default_sdare_mirrors(&acct);
    }

    /// Note a venue or kernel rejection on an `exit-sdare:` order. Marks the
    /// position's exit state `ExitBlocked` (open risk exposure) and trips the
    /// account's SDARE circuit breaker to `Frozen` once consecutive rejects
    /// reach `SDARE_EXIT_REJECT_FREEZE_THRESHOLD`.
    pub(crate) fn sdare_note_exit_reject(
        &mut self,
        account_id: &str,
        token_id: &str,
        reason: &str,
        now_ms: i64,
    ) {
        let acct = Self::normalize_sdare_account(account_id);
        let pos_id = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.account_id.as_str() == acct && p.token_id == token_id)
            .map(|p| p.id.clone());

        let tripped = {
            let st = self.sdare_state_mut(&acct);
            if let Some(pid) = pos_id.as_deref() {
                let _ = st
                    .kernel
                    .transition_exit_state(pid, ExitRiskState::ExitBlocked);
            }
            st.note_exit_reject(reason)
        };

        if tripped {
            let cancelled = self.sdare_cancel_resting_exits(&acct, now_ms);
            let msg = format!(
                "sdare_circuit_breaker_frozen [{acct}]: consecutive exit rejects ({reason}); cancelled {cancelled} resting exit-sdare order(s)"
            );
            tracing::warn!(
                target: "risk",
                account = %acct,
                %reason,
                cancelled,
                "SDARE circuit breaker tripped to Frozen on exit rejects"
            );
            self.emit(Event::RiskAlert {
                code: CoreErrorCode::RiskRejected,
                message: msg,
            });
        }
        self.sync_default_sdare_mirrors(&acct);
    }

    /// Clean up SDARE telemetry and record a real counterfactual exit sample
    /// when a position fully closes.
    pub(crate) fn sdare_on_position_closed(&mut self, closed: &ClosedPosition, now_ms: i64) {
        let acct = Self::normalize_sdare_account(closed.account_id.as_str());
        let regime = self.spot_panic_guard.level().as_str().to_string();
        let st = self.sdare_state_mut(&acct);
        st.engine.remove_position(&closed.id);
        if st.kernel.exit_risk_state(&closed.id).is_some() {
            let _ = st
                .kernel
                .transition_exit_state(&closed.id, ExitRiskState::ExitCompleted);
        }
        let group = if st.is_governing_routine_exits() {
            CounterfactualGroup::AdaptiveStopNewExecRegime
        } else {
            CounterfactualGroup::FixedStopNewExec
        };
        let sold = (closed.shares - closed.dust_shares).max(Decimal::ZERO);
        let latency_ms = closed
            .exited_at_ms
            .saturating_sub(closed.entered_at_ms)
            .max(0);
        st.engine
            .counterfactual_mut()
            .record(CounterfactualTradeRecord {
                position_id: closed.id.clone(),
                strategy_id: closed.strategy.clone(),
                regime,
                group,
                requested_exit_shares: closed.shares,
                filled_exit_shares: sold,
                exit_completed: closed.dust_shares <= Decimal::ZERO,
                net_pnl_usd: closed.net_pnl_usd,
                exit_latency_ms: latency_ms,
                slippage_bps: Decimal::ZERO,
                recorded_at_ms: now_ms,
            });
        self.sync_default_sdare_mirrors(&acct);
    }
}
