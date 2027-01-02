//! Per-account SDARE (Shadow-Driven Adaptive Risk Engine) runtime orchestration.
//!
//! Wires `HardRiskKernel` (Layer 1) and `AdaptiveRiskEngine` (Layer 2) into the
//! live/dry/replay exit loop with strict per-account isolation, SQLite
//! persistence (`risk.sdare.config`), fail-safe circuit breakers, single
//! in-flight exit locking, integer-share dust prevention, and real
//! counterfactual recording.

use crate::fair_value::{
    DEFAULT_ROUND_SEC, EV_EXIT_MIN_BID_FLOOR, EV_EXIT_MIN_TIME_LEFT_SEC,
    EV_EXIT_SALVAGE_MAX_FAIR_PROB, EvExitKind, FairValueEstimate, evaluate_ev_exit_signal,
};
use crate::model::{
    AccountId, CoreError, CoreErrorCode, CoreResult, ExitReason, FillPolicy, OrderRequest, Side,
    SignalDirection,
};
use crate::position::{ClosedPosition, OpenPosition};
use crate::risk::account_store::SDARE_CONFIG_SETTING;
use crate::risk::adaptive_engine::{
    AccountSdareState, SdareModeSource, SdarePersistedConfig, SdareStatusView,
};
use crate::risk::adaptive_profit::{BinaryProfitContext, ProfitExitKind, ProfitProtectionInput};
use crate::risk::counterfactual::{CounterfactualGroup, CounterfactualTradeRecord};
use crate::risk::hard_kernel::{AdaptiveControlMode, HardRiskSnapshot};
use crate::risk::thesis_death::ThesisPositionContext;
use crate::schema::{Event, SetSdareParams, SetSdareResult};
use crate::service::helpers::exit_intent_key;
use crate::service::risk_admission::exit_jobs::{ExitJob, HEDGE_EXIT_MIN_TIME_LEFT_MS};
use crate::store::AccountScope;
use blitzkrieg_market_api::risk_decision::{
    ArbitratedRiskIntent, ExitRiskState, RecommendedAction, RiskDecisionOrigin,
};
use blitzkrieg_market_api::thesis::MarketMicrostructureState;
use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use std::collections::HashSet;

use super::Core;

/// Polymarket / binary venue minimum executable share lot for partial exits.
const SDARE_MIN_EXECUTABLE_SHARES: i64 = 5;
/// High-entry binary threshold (>= 0.70) where late-round spot reversal carries
/// extreme asymmetric wipeout risk (e.g. risking 0.76-0.85 to make 0.15-0.24).
const SDARE_HIGH_ENTRY_BRAKE_MIN_ENTRY: Decimal = Decimal::from_parts(70, 0, 0, false, 2);
/// Fair win probability ceiling (<= 0.48) at which a high-entry thesis has
/// crossed into negative-expectancy territory and SDARE must brake immediately.
const SDARE_HIGH_ENTRY_BRAKE_MAX_FAIR_PROB: Decimal = Decimal::from_parts(48, 0, 0, false, 2);
/// Maximum acceptable liquidation discount below `fair_prob` (5c) for the
/// high-entry reversal brake so we salvage on fair/near-fair bids without
/// dumping into temporary micro-wicks.
const SDARE_HIGH_ENTRY_BRAKE_MAX_DISCOUNT: Decimal = Decimal::from_parts(5, 0, 0, false, 2);

/// Execution mode for SDARE 2.0 proactive multi-tier profit-taking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SdareProactiveTpMode {
    Off,
    /// Pure 0%-fee post-only Maker SELL for all proactive profit tranches.
    MakerOnly,
    /// 0%-fee post-only Maker for routine tranches; fast Maker-then-Taker only
    /// when bid strictly overpays Fair Value (+3c) or hits ceiling >= 0.97.
    Hybrid,
    /// Fast Maker-then-Taker (250ms) for all proactive profit tranches.
    Fast,
}

/// Fair-Value reversal loss-cut mode inside SDARE 2.0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SdareFvBrakeMode {
    Off,
    /// Legacy full-exit high-entry brake (entry >= 0.70, fp <= 0.48, disc <= 5c).
    V1,
    /// Strict EV salvage: exit 100% only when net_recover >= fair_prob (fp <= 0.48)
    /// or on deep thesis collapse (fp <= 0.30, disc <= 4c).
    EvStrict,
    /// Size-scaled progressive EV loss-cut: +EV salvage (100%), Heavy Stage-1
    /// 50% de-risk (fp <= 0.44, disc <= 3c), Stage-2 full exit (fp <= 0.30, disc <= 4c).
    Progressive,
}

/// Runtime policy knobs for SDARE 2.0 (env-overridable for causal L2 ablation;
/// defaults reflect the empirically validated unified SDARE 2.0 posture).
#[derive(Debug, Clone, Copy)]
struct SdareV2Policy {
    govern_holders: bool,
    holder_fv_shield: bool,
    proactive_tp: SdareProactiveTpMode,
    proactive_min_tl_sec: i64,
    ratchet_enabled: bool,
    ratchet_giveback_cap: Decimal,
    ratchet_max_fair_prob: Decimal,
    fv_brake: SdareFvBrakeMode,
}

impl SdareV2Policy {
    fn mode_override() -> Option<AdaptiveControlMode> {
        match std::env::var("BK_SDARE_MODE")
            .ok()?
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "active" | "on" | "1" | "true" => Some(AdaptiveControlMode::Active),
            "shadow" | "shadow_audit" | "off" | "0" | "false" => {
                Some(AdaptiveControlMode::ShadowAudit)
            }
            "frozen" => Some(AdaptiveControlMode::Frozen),
            _ => None,
        }
    }

    fn active() -> Self {
        #[cfg(not(test))]
        {
            static CACHED: std::sync::OnceLock<SdareV2Policy> = std::sync::OnceLock::new();
            *CACHED.get_or_init(Self::from_env)
        }
        #[cfg(test)]
        {
            Self::from_env()
        }
    }

    fn from_env() -> Self {
        let env_bool = |key: &str, default: bool| -> bool {
            match std::env::var(key) {
                Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "on" | "yes" => true,
                    "0" | "false" | "off" | "no" => false,
                    _ => default,
                },
                Err(_) => default,
            }
        };
        let env_dec = |key: &str, default: Decimal| -> Decimal {
            std::env::var(key)
                .ok()
                .and_then(|v| v.trim().parse::<Decimal>().ok())
                .unwrap_or(default)
        };
        let env_i64 = |key: &str, default: i64| -> i64 {
            std::env::var(key)
                .ok()
                .and_then(|v| v.trim().parse::<i64>().ok())
                .unwrap_or(default)
        };
        let proactive_tp = match std::env::var("BK_SDARE_PROACTIVE_TP")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "off" | "none" | "0" => SdareProactiveTpMode::Off,
            "maker" | "maker_only" | "maker-only" => SdareProactiveTpMode::MakerOnly,
            "fast" | "hybrid_fast" | "250ms" => SdareProactiveTpMode::Fast,
            "hybrid" => SdareProactiveTpMode::Hybrid,
            _ => SdareProactiveTpMode::Hybrid,
        };
        let fv_brake = match std::env::var("BK_SDARE_FV_BRAKE")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "off" | "none" | "0" => SdareFvBrakeMode::Off,
            "v1" | "legacy" => SdareFvBrakeMode::V1,
            "ev_strict" | "ev-strict" | "strict" => SdareFvBrakeMode::EvStrict,
            "progressive" | "prog" => SdareFvBrakeMode::Progressive,
            _ => SdareFvBrakeMode::Progressive,
        };
        Self {
            govern_holders: env_bool("BK_SDARE_GOVERN_HOLDERS", false),
            holder_fv_shield: env_bool("BK_SDARE_HOLDER_FV_SHIELD", true),
            proactive_tp,
            proactive_min_tl_sec: env_i64("BK_SDARE_PROACTIVE_MIN_TL", 75),
            ratchet_enabled: env_bool("BK_SDARE_RATCHET", true),
            ratchet_giveback_cap: env_dec("BK_SDARE_RATCHET_GIVEBACK", Decimal::new(55, 2)),
            ratchet_max_fair_prob: env_dec("BK_SDARE_RATCHET_MAX_FP", Decimal::new(60, 2)),
            fv_brake,
        }
    }
}

/// Resolve the boot-time default SDARE mode, honoring `BK_SDARE_MODE` when set.
pub(crate) fn resolve_boot_sdare_mode(
    has_store: bool,
    replay_scheduling: bool,
) -> AdaptiveControlMode {
    if let Some(override_mode) = SdareV2Policy::mode_override() {
        return override_mode;
    }
    if has_store && !replay_scheduling {
        AdaptiveControlMode::Active
    } else {
        AdaptiveControlMode::ShadowAudit
    }
}

impl Core {
    /// Immutable view of an account's SDARE runtime state (if initialized).
    pub fn sdare_state(&self, account_id: &str) -> Option<&AccountSdareState> {
        let acct = Self::normalize_sdare_account(account_id);
        self.account_sdare.get(acct.as_str())
    }

    /// Factory-default SDARE state for an account with no persisted
    /// `risk.sdare.config` row:
    /// - Honors `BK_SDARE_MODE` when explicitly set (enabling identical SDARE
    ///   execution across Stone backtest, Dry, and Live).
    /// - Production / durable-store sessions (`self.store.is_some()` and not
    ///   offline replay, identical across `dry` and `live`): `Active`.
    /// - Offline replay and store-less in-process harnesses: `ShadowAudit`
    ///   unless explicitly switched via `BK_SDARE_MODE` or `risk.setSdare`.
    fn default_sdare_state(&self) -> AccountSdareState {
        let mode = resolve_boot_sdare_mode(self.store.is_some(), self.replay_sched());
        AccountSdareState::new_factory_default(mode)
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
    /// Hedge legs, `pair_*` strategies, and atomic multi-leg pair batches stay
    /// excluded so riskless `$1.00` complete-set merges are never broken.
    /// All directional strategies — including `holds_to_settlement` binary
    /// strategies — are governed by SDARE 2.0 when `govern_holders` is enabled,
    /// except when an operator explicitly opts a `holds_to_settlement` strategy
    /// into pure settlement (`holder_stop_pct <= 0`).
    pub fn sdare_position_eligible(&self, pos: &OpenPosition) -> bool {
        let policy = SdareV2Policy::active();
        let atomic_batch = self
            .engine
            .as_ref()
            .is_some_and(|e| e.strategy_atomic_batch(&pos.strategy));
        let holds_settlement = self
            .engine
            .as_ref()
            .is_some_and(|e| e.strategy_holds_to_settlement(&pos.strategy));
        let pure_settlement_holder = holds_settlement
            && self.exit_config_for(&pos.account_id).holder_stop_pct <= Decimal::ZERO;
        let holder_excluded =
            (!policy.govern_holders && holds_settlement) || pure_settlement_holder;
        pos.shares > Decimal::ZERO
            && pos.entry_price > Decimal::ZERO
            && !crate::position::is_hedge_strategy(&pos.strategy)
            && !pos.strategy.starts_with("pair_")
            && !atomic_batch
            && !holder_excluded
    }

    /// True iff `pos` is a `holds_to_settlement` directional position excluded
    /// from routine SDARE profit/OBI governance (`govern_holders = false`), yet
    /// eligible for the systemic Fair-Value Tail-Loss Shield (`fp <= 0.48` +EV
    /// salvage / deep-collapse / heavy stage-1 de-risk).
    ///
    /// Pure-settlement holders (`holder_stop_pct <= 0`), hedge legs, `pair_*`
    /// strategies, and atomic batches remain strictly excluded.
    pub fn sdare_holder_fv_shield_eligible(&self, pos: &OpenPosition) -> bool {
        let policy = SdareV2Policy::active();
        if !policy.holder_fv_shield || policy.govern_holders {
            return false;
        }
        let atomic_batch = self
            .engine
            .as_ref()
            .is_some_and(|e| e.strategy_atomic_batch(&pos.strategy));
        let holds_settlement = self
            .engine
            .as_ref()
            .is_some_and(|e| e.strategy_holds_to_settlement(&pos.strategy));
        let pure_settlement_holder = holds_settlement
            && self.exit_config_for(&pos.account_id).holder_stop_pct <= Decimal::ZERO;
        holds_settlement
            && !pure_settlement_holder
            && pos.shares > Decimal::ZERO
            && pos.entry_price > Decimal::ZERO
            && !crate::position::is_hedge_strategy(&pos.strategy)
            && !pos.strategy.starts_with("pair_")
            && !atomic_batch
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
                    && (o.internal_key.starts_with("exit-sdare:")
                        || o.internal_key.starts_with("exit-harvest-maker:sdare:"))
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
            st.consecutive_missing_price_count = 0;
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

        let policy = SdareV2Policy::active();
        let mut jobs: Vec<ExitJob> = Vec::new();
        let mut newly_frozen_accounts: Vec<(String, String)> = Vec::new();
        let mut touched_accounts: HashSet<String> = HashSet::new();

        // Sweep stale passive `exit-harvest-maker:sdare:` profit-taking orders
        // (near expiry, paired, or drifted >= 3c above live best bid).
        let stale_sdare_makers: Vec<(String, String)> = self
            .ome
            .live_orders()
            .into_iter()
            .filter(|o| {
                o.status.is_live()
                    && !o.cancel_requested
                    && o.side == Side::Sell
                    && o.internal_key.starts_with("exit-harvest-maker:sdare:")
            })
            .filter_map(|o| {
                let Some(pos) = open_snapshot.iter().find(|p| {
                    p.account_id == o.account_id
                        && p.token_id == o.token_id
                        && p.shares > Decimal::ZERO
                }) else {
                    return Some((o.order_id.clone(), String::new()));
                };
                if self.is_already_paired_hedge_exit_position(pos) {
                    return Some((o.order_id.clone(), pos.id.clone()));
                }
                let tl_ms = if pos.expires_at_ms > 0 {
                    pos.expires_at_ms.saturating_sub(now_ms)
                } else {
                    i64::MAX
                };
                if tl_ms < 15_000 {
                    return Some((o.order_id.clone(), pos.id.clone()));
                }
                let Some(book) = self.books.get(&pos.token_id) else {
                    return Some((o.order_id.clone(), pos.id.clone()));
                };
                let bid = book.best_bid().unwrap_or(Decimal::ZERO);
                if bid <= Decimal::ZERO || (o.price - bid) >= Decimal::new(3, 2) {
                    return Some((o.order_id.clone(), pos.id.clone()));
                }
                if now_ms.saturating_sub(o.submitted_at_ms) >= 4_000
                    && (o.price - bid) >= Decimal::new(2, 2)
                    && bid < Decimal::new(95, 2)
                {
                    return Some((o.order_id.clone(), pos.id.clone()));
                }
                None
            })
            .collect();
        for (oid, pid) in stale_sdare_makers {
            if self.cancel(&oid, now_ms).is_ok() && !pid.is_empty() {
                self.maker_harvest_cooldown_ms.insert(pid, now_ms);
            }
        }

        for pos in &open_snapshot {
            let full_sdare_eligible = self.sdare_position_eligible(pos);
            let holder_fv_shield_only =
                !full_sdare_eligible && self.sdare_holder_fv_shield_eligible(pos);
            if !full_sdare_eligible && !holder_fv_shield_only {
                continue;
            }
            if pos.expires_at_ms > 0 && now_ms >= pos.expires_at_ms {
                continue;
            }

            let acct_str = pos.account_id.as_str().to_string();
            let exit_cfg = self.exit_config_for(&pos.account_id);
            let max_book_age_ms = exit_cfg.max_book_age_sec.max(0).saturating_mul(1_000);

            if holder_fv_shield_only {
                if !self.config.auto_exits_enabled
                    || !self.sdare_is_governing_routine_exits(&acct_str)
                {
                    continue;
                }
                let has_non_harvest_live_sell = self
                    .ome
                    .live_for(&pos.token_id, Side::Sell)
                    .into_iter()
                    .any(|o| {
                        o.status.is_live()
                            && o.account_id == pos.account_id
                            && !o.internal_key.starts_with("exit-harvest-maker:")
                    });
                if has_job.contains(&pos.id)
                    || self.is_already_paired_hedge_exit_position(pos)
                    || has_non_harvest_live_sell
                {
                    continue;
                }
                let partial_naked_cap = self.partial_naked_close_shares(pos);
                if partial_naked_cap.is_some_and(|n| n < Decimal::ONE) {
                    continue;
                }
                let hold_sec = (now_ms.saturating_sub(pos.entered_at_ms)) / 1_000;
                if hold_sec < exit_cfg.exit_grace_sec {
                    continue;
                }
                let (
                    _market,
                    _current_bid,
                    _current_price_opt,
                    _bid_depth,
                    book_fresh,
                    fair_value_opt,
                    partner_hedge_ask,
                ) = self.build_sdare_market_state(pos, max_book_age_ms, now_ms);
                if !book_fresh {
                    continue;
                }
                let Some((reason, tag, close_shares, exec_price, use_maker)) = self
                    .evaluate_sdare_fair_value_brake(
                        pos,
                        fair_value_opt,
                        partner_hedge_ask,
                        partial_naked_cap,
                        policy.fv_brake,
                    )
                    .filter(|(r, _, _, _, _)| *r == ExitReason::ThesisDeathExit)
                else {
                    continue;
                };
                if let Some((est, tl_sec)) = fair_value_opt {
                    tracing::info!(
                        target: "risk",
                        account = %acct_str,
                        position_id = %pos.id,
                        asset = %pos.asset,
                        strategy = %pos.strategy,
                        entry = %pos.entry_price,
                        fair_prob = %est.fair_prob,
                        tl_sec,
                        brake_px = %exec_price,
                        close_shares = ?close_shares,
                        tag,
                        "sdare holder fair-value tail-loss shield triggered"
                    );
                }
                has_job.insert(pos.id.clone());
                jobs.push(ExitJob {
                    position_id: pos.id.clone(),
                    token: pos.token_id.clone(),
                    condition_id: pos.condition_id.clone(),
                    price: exec_price,
                    reason,
                    use_maker,
                    exit_price: None,
                    internal_key: exit_intent_key("exit-sdare", pos, tag),
                    strategy: pos.strategy.clone(),
                    asset: pos.asset.clone(),
                    direction: pos.direction.as_str().to_string(),
                    account_id: pos.account_id.clone(),
                    close_shares,
                    exit_origin: crate::engine_split::ExitOrigin::RiskSystemicExit,
                    origin_reason_code: format!("risk.exit.holder_{tag}"),
                });
                continue;
            }

            touched_accounts.insert(acct_str.clone());

            let (
                market,
                current_bid,
                current_price_opt,
                bid_depth,
                book_fresh,
                fair_value_opt,
                partner_hedge_ask,
            ) = self.build_sdare_market_state(pos, max_book_age_ms, now_ms);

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

            let holds_to_settlement = self
                .engine
                .as_ref()
                .is_some_and(|e| e.strategy_holds_to_settlement(&pos.strategy));
            let binary_ctx = BinaryProfitContext {
                holds_to_settlement,
                opened_shares: pos.flows.opened_shares.max(pos.shares),
                fair_prob: fair_value_opt.map(|(est, _)| est.fair_prob),
                strike_official: fair_value_opt.is_some_and(|(est, _)| est.strike_official),
                proactive_enabled: policy.proactive_tp != SdareProactiveTpMode::Off,
                proactive_min_tl_sec: policy.proactive_min_tl_sec,
                ratchet_enabled: policy.ratchet_enabled,
                ratchet_giveback_cap: policy.ratchet_giveback_cap,
                ratchet_max_fair_prob: policy.ratchet_max_fair_prob,
            };

            let (result, profit_exit_kind) = {
                let st = self.sdare_state_mut(&acct_str);
                st.engine.evaluate_position_binary(
                    &mut st.kernel,
                    &hard_snap,
                    &ctx,
                    pos.entry_thesis.as_ref(),
                    &market,
                    Some(&profit_in),
                    Some(&binary_ctx),
                )
            };

            // Enforce single in-flight exit lock & no double-sell.
            // Resting passive `exit-harvest-maker:` orders do NOT block urgent
            // exits — `submit_exit_jobs` cancels them cleanly before sweeping.
            let has_non_harvest_live_sell = self
                .ome
                .live_for(&pos.token_id, Side::Sell)
                .into_iter()
                .any(|o| {
                    o.status.is_live()
                        && o.account_id == pos.account_id
                        && !o.internal_key.starts_with("exit-harvest-maker:")
                });
            if has_job.contains(&pos.id)
                || self.is_already_paired_hedge_exit_position(pos)
                || has_non_harvest_live_sell
            {
                continue;
            }

            let partial_naked_cap = self.partial_naked_close_shares(pos);
            if partial_naked_cap.is_some_and(|n| n < Decimal::ONE) {
                continue;
            }

            let fv_brake_hit = if self.config.auto_exits_enabled
                && self.sdare_is_governing_routine_exits(&acct_str)
                && past_grace
                && book_fresh
            {
                self.evaluate_sdare_fair_value_brake(
                    pos,
                    fair_value_opt,
                    partner_hedge_ask,
                    partial_naked_cap,
                    policy.fv_brake,
                )
            } else {
                None
            };

            // Helper: determine whether a proactive profit tranche should rest
            // passively as a 0%-fee post-only Maker SELL vs escalate via
            // Maker-then-Taker (`use_maker: true`).
            let proactive_wants_fast = |px: Decimal, full_close: bool| -> bool {
                match policy.proactive_tp {
                    SdareProactiveTpMode::Off => false,
                    SdareProactiveTpMode::MakerOnly => false,
                    SdareProactiveTpMode::Fast => true,
                    SdareProactiveTpMode::Hybrid => {
                        if full_close || px >= Decimal::new(97, 2) {
                            return true;
                        }
                        let fee = crate::exit_policy::fee_schedule().fee_per_share(px);
                        fair_value_opt.is_some_and(|(est, _)| {
                            est.strike_official && (px - fee) >= est.fair_prob + Decimal::new(3, 2)
                        })
                    }
                }
            };

            // Check if a passive 0%-fee post-only Maker profit tranche should
            // be rested directly instead of crossing the spread.
            if self.config.auto_exits_enabled
                && fv_brake_hit.is_none()
                && let Some(ArbitratedRiskIntent::AdvisoryDecision(ref dec)) =
                    result.dispatch_intent
                && dec.origin == RiskDecisionOrigin::AdaptiveProfitProtection
                && let ProfitExitKind::ProactiveScaleOut { tier, full_close } = profit_exit_kind
                && let Some(bid) = current_bid.filter(|p| *p > Decimal::ZERO)
                && !proactive_wants_fast(bid, full_close)
            {
                let has_any_live_sell = self
                    .ome
                    .live_for(&pos.token_id, Side::Sell)
                    .into_iter()
                    .any(|o| o.status.is_live() && o.account_id == pos.account_id);
                let in_cooldown = self
                    .maker_harvest_cooldown_ms
                    .get(&pos.id)
                    .is_some_and(|&last| now_ms.saturating_sub(last) < 1_500);
                if !has_any_live_sell && !in_cooldown {
                    let min_lot = self
                        .config
                        .share_band_for(&acct_str)
                        .0
                        .max(Decimal::from(SDARE_MIN_EXECUTABLE_SHARES));
                    let held = partial_naked_cap
                        .map_or(pos.shares, |c| pos.shares.min(c))
                        .trunc();
                    let req_shares = match dec.recommended_action {
                        RecommendedAction::ReducePosition {
                            target_reduce_shares,
                            ..
                        } => target_reduce_shares.floor(),
                        RecommendedAction::ExitPosition { .. } => held,
                        _ => Decimal::ZERO,
                    };
                    let tranche_size = if req_shares >= held {
                        held
                    } else if req_shares >= min_lot && (held - req_shares) >= min_lot {
                        req_shares
                    } else {
                        Decimal::ZERO
                    };
                    let one_cent = Decimal::new(1, 2);
                    let max_px = Decimal::new(99, 2);
                    let ask = self
                        .books
                        .get(&pos.token_id)
                        .and_then(|b| b.best_ask())
                        .filter(|p| *p > Decimal::ZERO);
                    let post_only_px = match ask {
                        Some(a) if a > bid + one_cent => (bid + one_cent).min(a - one_cent),
                        Some(a) if a > bid => a,
                        _ => bid + one_cent,
                    }
                    .min(max_px);
                    if tranche_size >= min_lot
                        && post_only_px > pos.entry_price
                        && post_only_px > bid
                        && post_only_px <= max_px
                    {
                        let seq = self
                            .maker_harvest_tranches_done
                            .get(&pos.id)
                            .copied()
                            .unwrap_or(0)
                            .saturating_add(1);
                        let req = OrderRequest {
                            token_id: pos.token_id.clone(),
                            condition_id: pos.condition_id.clone(),
                            side: Side::Sell,
                            mode: FillPolicy::Maker,
                            price: post_only_px,
                            size: tranche_size,
                            internal_key: format!(
                                "exit-harvest-maker:sdare:{}:{}:t{tier}:{seq}",
                                pos.account_id.as_str(),
                                pos.id,
                            ),
                            strategy: pos.strategy.clone(),
                            asset: pos.asset.clone(),
                            direction: pos.direction.as_str().to_string(),
                            round_slot: pos.round_slot,
                            account_id: pos.account_id.clone(),
                        };
                        self.note_exit_reason(&pos.token_id, ExitReason::TakeProfit);
                        if self.place(req, -1, now_ms).is_ok() {
                            self.maker_harvest_tranches_done.insert(pos.id.clone(), seq);
                        }
                        self.maker_harvest_cooldown_ms
                            .insert(pos.id.clone(), now_ms);
                    }
                }
                continue;
            }

            let action_plan: Option<(ExitReason, &'static str, Option<Decimal>, Decimal, bool)> =
                match result.dispatch_intent {
                    Some(ArbitratedRiskIntent::HardCommand(cmd))
                        if cmd.action.is_exposure_reducing() =>
                    {
                        current_bid
                            .filter(|p| *p > Decimal::ZERO)
                            .or_else(|| {
                                partner_hedge_ask
                                    .map(|a| (Decimal::ONE - a).max(EV_EXIT_MIN_BID_FLOOR))
                            })
                            .map(|px| {
                                (
                                    ExitReason::StopLoss,
                                    "hard_floor",
                                    partial_naked_cap,
                                    px,
                                    false,
                                )
                            })
                    }
                    Some(ArbitratedRiskIntent::AdvisoryDecision(dec))
                        if self.config.auto_exits_enabled =>
                    {
                        let (base_reason, default_use_maker) = match dec.origin {
                            RiskDecisionOrigin::ThesisDeathDetector => {
                                (ExitReason::ThesisDeathExit, false)
                            }
                            RiskDecisionOrigin::AdaptiveProfitProtection => {
                                match profit_exit_kind {
                                    ProfitExitKind::ProactiveScaleOut { .. } => {
                                        (ExitReason::TakeProfit, true)
                                    }
                                    _ => (ExitReason::TrailingStop, false),
                                }
                            }
                            _ => (ExitReason::StopLoss, false),
                        };
                        match dec.recommended_action {
                            RecommendedAction::ExitPosition { .. } => {
                                let tag = match dec.origin {
                                    RiskDecisionOrigin::ThesisDeathDetector => "thesis_death",
                                    RiskDecisionOrigin::AdaptiveProfitProtection => {
                                        match profit_exit_kind {
                                            ProfitExitKind::ProactiveScaleOut { .. } => {
                                                "proactive_tp_full"
                                            }
                                            _ => "profit_exit",
                                        }
                                    }
                                    _ => "advisory_exit",
                                };
                                current_bid
                                    .filter(|p| *p > Decimal::ZERO)
                                    .or_else(|| {
                                        partner_hedge_ask
                                            .map(|a| (Decimal::ONE - a).max(EV_EXIT_MIN_BID_FLOOR))
                                    })
                                    .map(|px| {
                                        (base_reason, tag, partial_naked_cap, px, default_use_maker)
                                    })
                            }
                            RecommendedAction::ReducePosition {
                                target_reduce_shares,
                                ..
                            } => {
                                // If the analytical Fair-Value Reversal Brake triggers a
                                // salvage / de-risk exit, prioritize it over routine TP/weakening.
                                if let Some((reason, tag, brake_shares, brake_px, mk)) =
                                    fv_brake_hit
                                {
                                    Some((reason, tag, brake_shares, brake_px, mk))
                                } else {
                                    let min_lot = self
                                        .config
                                        .share_band_for(&acct_str)
                                        .0
                                        .max(Decimal::from(SDARE_MIN_EXECUTABLE_SHARES));
                                    let held = partial_naked_cap
                                        .map_or(pos.shares, |c| pos.shares.min(c))
                                        .trunc();
                                    let reduce = target_reduce_shares.floor();
                                    let exec_px =
                                        current_bid.filter(|p| *p > Decimal::ZERO).or_else(|| {
                                            partner_hedge_ask.map(|a| {
                                                (Decimal::ONE - a).max(EV_EXIT_MIN_BID_FLOOR)
                                            })
                                        });
                                    if held < min_lot {
                                        None
                                    } else if let Some(px) = exec_px {
                                        let remainder = held - reduce;
                                        let (full_tag, partial_tag) = match dec.origin {
                                            RiskDecisionOrigin::ThesisDeathDetector => {
                                                ("thesis_reduce_full", "thesis_reduce")
                                            }
                                            _ => match profit_exit_kind {
                                                ProfitExitKind::ProactiveScaleOut { .. } => {
                                                    ("proactive_tp_full", "proactive_tp")
                                                }
                                                _ => ("profit_reduce_full", "profit_reduce"),
                                            },
                                        };
                                        if reduce < min_lot || remainder < min_lot {
                                            Some((
                                                base_reason,
                                                full_tag,
                                                partial_naked_cap,
                                                px,
                                                default_use_maker,
                                            ))
                                        } else {
                                            Some((
                                                base_reason,
                                                partial_tag,
                                                Some(reduce),
                                                px,
                                                default_use_maker,
                                            ))
                                        }
                                    } else {
                                        None
                                    }
                                }
                            }
                            // Advisory `Hold` / non-exit: allow Layer 2 Fair-Value Reversal Brake
                            // to catch spot strike crossings, overpriced TP, and hollow-bid crashes.
                            _ => fv_brake_hit,
                        }
                    }
                    _ => fv_brake_hit,
                };

            let Some((reason, tag, close_shares, exec_price, use_maker)) = action_plan else {
                continue;
            };

            let (exit_origin, origin_reason_code) = match tag {
                "thesis_death" | "thesis_reduce_full" | "thesis_reduce" | "profit_exit"
                | "profit_reduce_full" | "profit_reduce" | "proactive_tp" | "proactive_tp_full"
                | "fv_overpriced_tp" => (
                    crate::engine_split::ExitOrigin::AlphaStrategyExit,
                    format!("alpha.exit.{tag}"),
                ),
                _ => (
                    crate::engine_split::ExitOrigin::RiskSystemicExit,
                    format!("risk.exit.{tag}"),
                ),
            };

            if fv_brake_hit.is_some_and(|(_, fv_tag, _, _, _)| fv_tag == tag)
                && let Some((est, tl_sec)) = fair_value_opt
            {
                tracing::info!(
                    target: "risk",
                    account = %acct_str,
                    position_id = %pos.id,
                    asset = %pos.asset,
                    entry = %pos.entry_price,
                    fair_prob = %est.fair_prob,
                    tl_sec,
                    brake_px = %exec_price,
                    close_shares = ?close_shares,
                    tag,
                    "sdare fair-value reversal brake triggered"
                );
            }

            has_job.insert(pos.id.clone());
            jobs.push(ExitJob {
                position_id: pos.id.clone(),
                token: pos.token_id.clone(),
                condition_id: pos.condition_id.clone(),
                price: exec_price,
                reason,
                use_maker,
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

    /// Layer 2 analytical Asian TWAP Fair-Value Reversal & Size-Scaled
    /// Progressive Loss-Cut Engine.
    ///
    /// Solves the dual pathology simultaneously:
    /// - Never stops out intact winners (`fair_prob >= 0.55` -> `None`).
    /// - Locks in mathematically `+EV` overpriced bids (`OverpricedTakeProfit`)
    ///   and `+EV` broken-thesis salvage (`net_recover >= fair_prob`).
    /// - Scales out heavy losing positions progressively (`50%` Stage-1 de-risk
    ///   when `fair_prob <= 0.44`, `100%` Stage-2 deep salvage when `fair_prob <= 0.30`)
    ///   using whichever yields higher net cash: direct bid sweep or opposite-leg
    ///   synthetic hedge.
    fn evaluate_sdare_fair_value_brake(
        &self,
        pos: &OpenPosition,
        fair_value_opt: Option<(FairValueEstimate, i64)>,
        partner_hedge_ask: Option<Decimal>,
        partial_naked_cap: Option<Decimal>,
        mode: SdareFvBrakeMode,
    ) -> Option<(ExitReason, &'static str, Option<Decimal>, Decimal, bool)> {
        if mode == SdareFvBrakeMode::Off {
            return None;
        }
        let (est, tl_sec) = fair_value_opt?;
        if tl_sec < EV_EXIT_MIN_TIME_LEFT_SEC {
            return None;
        }
        let eval_shares = partial_naked_cap
            .map_or(pos.shares, |c| pos.shares.min(c))
            .trunc();
        if eval_shares < Decimal::ONE {
            return None;
        }
        let fees = crate::exit_policy::fee_schedule();
        let liquid_bid = self
            .books
            .get(&pos.token_id)
            .and_then(|b| b.sell_sweep_vwap(eval_shares));

        // Mode V1 preserves the original SDARE 1.0 brake for direct A/B comparison.
        if mode == SdareFvBrakeMode::V1 {
            if let Some((bid_vwap, _)) = liquid_bid {
                let fee = fees.fee_per_share(bid_vwap);
                if let Some(sig) = evaluate_ev_exit_signal(
                    pos.entry_price,
                    est.fair_prob,
                    est.strike_official,
                    bid_vwap,
                    fee,
                    tl_sec,
                ) {
                    return match sig.kind {
                        EvExitKind::OverpricedTakeProfit => Some((
                            ExitReason::TakeProfit,
                            "fv_overpriced_tp",
                            partial_naked_cap,
                            bid_vwap,
                            true,
                        )),
                        EvExitKind::FairValueSalvage => Some((
                            ExitReason::ThesisDeathExit,
                            "fv_salvage",
                            partial_naked_cap,
                            bid_vwap,
                            false,
                        )),
                    };
                }
                if est.strike_official
                    && pos.entry_price >= SDARE_HIGH_ENTRY_BRAKE_MIN_ENTRY
                    && est.fair_prob <= SDARE_HIGH_ENTRY_BRAKE_MAX_FAIR_PROB
                    && bid_vwap >= EV_EXIT_MIN_BID_FLOOR
                    && (bid_vwap - fee) >= est.fair_prob - SDARE_HIGH_ENTRY_BRAKE_MAX_DISCOUNT
                {
                    return Some((
                        ExitReason::ThesisDeathExit,
                        "fv_high_entry_brake",
                        partial_naked_cap,
                        bid_vwap,
                        false,
                    ));
                }
                return None;
            } else if est.strike_official
                && let Some(opp_ask) = partner_hedge_ask
                && (est.fair_prob <= EV_EXIT_SALVAGE_MAX_FAIR_PROB
                    || (pos.entry_price >= SDARE_HIGH_ENTRY_BRAKE_MIN_ENTRY
                        && est.fair_prob <= SDARE_HIGH_ENTRY_BRAKE_MAX_FAIR_PROB))
            {
                let synthetic_px = (Decimal::ONE - opp_ask).max(EV_EXIT_MIN_BID_FLOOR);
                return Some((
                    ExitReason::ThesisDeathExit,
                    "fv_hollow_hedge",
                    partial_naked_cap,
                    synthetic_px,
                    false,
                ));
            }
            return None;
        }

        if !est.strike_official {
            return None;
        }

        let direct_net = liquid_bid.map(|(vwap, _)| {
            let fee = fees.fee_per_share(vwap);
            (vwap, (vwap - fee).max(Decimal::ZERO))
        });
        let hedge_net = partner_hedge_ask.map(|opp_ask| {
            let fee = fees.fee_per_share(opp_ask);
            let synth = (Decimal::ONE - opp_ask).max(EV_EXIT_MIN_BID_FLOOR);
            let net = (Decimal::ONE - opp_ask - fee).max(Decimal::ZERO);
            (synth, net)
        });

        // 1. Overpriced Take-Profit: bid strictly beats analytical Fair Value (+4c)
        //    while locking profit above entry (+2c). Routed Maker-first.
        if let Some((bid_vwap, _)) = liquid_bid {
            let fee = fees.fee_per_share(bid_vwap);
            if let Some(sig) = evaluate_ev_exit_signal(
                pos.entry_price,
                est.fair_prob,
                est.strike_official,
                bid_vwap,
                fee,
                tl_sec,
            ) && sig.kind == EvExitKind::OverpricedTakeProfit
            {
                return Some((
                    ExitReason::TakeProfit,
                    "fv_overpriced_tp",
                    partial_naked_cap,
                    bid_vwap,
                    true,
                ));
            }
        }

        // Anti-False-Stop Shield: never cut a losing position while analytical
        // Asian TWAP still favors settlement at `$1.00`.
        if est.fair_prob > SDARE_HIGH_ENTRY_BRAKE_MAX_FAIR_PROB {
            return None;
        }

        // Select best executable recovery price (direct bid vs synthetic hedge).
        let (exec_px, best_net, is_hollow) = match (direct_net, hedge_net) {
            (Some((d_px, d_net)), Some((_, h_net))) if h_net > d_net => (d_px, h_net, false),
            (Some((d_px, d_net)), _) => (d_px, d_net, false),
            (None, Some((h_px, h_net))) => (h_px, h_net, true),
            (None, None) => return None,
        };

        if best_net < EV_EXIT_MIN_BID_FLOOR {
            return None;
        }

        // 2. Mathematically +EV Salvage: thesis inverted (fp <= 0.48) AND market
        //    recovery >= fair_prob (guaranteed EV gain by exiting immediately).
        if best_net >= est.fair_prob {
            let tag = if is_hollow {
                "fv_hollow_hedge"
            } else {
                "fv_ev_salvage"
            };
            return Some((
                ExitReason::ThesisDeathExit,
                tag,
                partial_naked_cap,
                exec_px,
                false,
            ));
        }

        // 3. Stage-2 Deep Thesis Collapse (fp <= 0.30, discount <= 4c): cut dead
        //    losers at fair value instead of dead-holding to `$0.00`.
        if est.fair_prob <= Decimal::new(30, 2)
            && best_net >= est.fair_prob - Decimal::new(4, 2)
            && best_net >= Decimal::new(6, 2)
        {
            let tag = if is_hollow {
                "fv_hollow_hedge"
            } else {
                "fv_deep_salvage"
            };
            return Some((
                ExitReason::ThesisDeathExit,
                tag,
                partial_naked_cap,
                exec_px,
                false,
            ));
        }

        // 4. Hollow-bid synthetic hedge rescue for severe high-entry reversals.
        if is_hollow
            && pos.entry_price >= SDARE_HIGH_ENTRY_BRAKE_MIN_ENTRY
            && est.fair_prob <= SDARE_HIGH_ENTRY_BRAKE_MAX_FAIR_PROB
            && best_net >= est.fair_prob - SDARE_HIGH_ENTRY_BRAKE_MAX_DISCOUNT
        {
            return Some((
                ExitReason::ThesisDeathExit,
                "fv_hollow_hedge",
                partial_naked_cap,
                exec_px,
                false,
            ));
        }

        // 5. Progressive Mode: Size-Scaled Heavy Stage-1 De-Risk (50% trim) so
        //    large positions (>= 30 shares or >= $25 notional) shed half their
        //    exposure early when thesis breaks (fp <= 0.44, discount <= 3c)
        //    instead of dead-holding 100% into a wipeout.
        if mode == SdareFvBrakeMode::Progressive && tl_sec >= 35 {
            let opened = pos.flows.opened_shares.max(pos.shares);
            let opened_notional = opened * pos.entry_price;
            let is_heavy = opened >= Decimal::from(30) || opened_notional >= Decimal::from(25);
            let sold_frac = if opened > Decimal::ZERO {
                ((opened - pos.shares) / opened).max(Decimal::ZERO)
            } else {
                Decimal::ZERO
            };
            if is_heavy
                && sold_frac < Decimal::new(35, 2)
                && est.fair_prob <= Decimal::new(44, 2)
                && best_net >= est.fair_prob - Decimal::new(3, 2)
                && best_net >= Decimal::new(10, 2)
            {
                let min_lot = self
                    .config
                    .share_band_for(pos.account_id.as_str())
                    .0
                    .max(Decimal::from(SDARE_MIN_EXECUTABLE_SHARES));
                let half = (eval_shares * Decimal::new(50, 2)).floor();
                if half >= min_lot && (eval_shares - half) >= min_lot {
                    return Some((
                        ExitReason::ThesisDeathExit,
                        "fv_heavy_derisk",
                        Some(half),
                        exec_px,
                        false,
                    ));
                }
            }
        }

        None
    }

    /// Directional spot lead in basis points relative to the round-open strike
    /// (`+` favorable, `-` crossed against position direction). When
    /// `include_2s_fade` is true (live evaluation), also incorporates sharp
    /// 2-second adverse raw CEX spot shocks so `ThesisDeathDetector` reacts
    /// before slow binary orderbooks reprice.
    pub(crate) fn sdare_spot_lead_bps_for(
        &self,
        asset: &str,
        direction: SignalDirection,
        round_duration_sec: i64,
        round_slot: i64,
        now_ms: i64,
        include_2s_fade: bool,
    ) -> Option<Decimal> {
        let spot = self.fair_value_engine.latest_spot_price(asset)?;
        let is_up = direction == SignalDirection::Up;
        let strike_lead = self
            .fair_value_engine
            .strike_for_round(asset, round_duration_sec, round_slot, now_ms)
            .filter(|k| *k > Decimal::ZERO)
            .map(|k| {
                let raw = ((spot - k) / k) * Decimal::from(10_000);
                let signed = if is_up { raw } else { -raw };
                signed.round_dp(2)
            });
        if !include_2s_fade {
            return strike_lead;
        }
        let fade_adverse = self
            .fair_value_engine
            .quote_fade_adverse_bps_with_threshold(asset, is_up, 1.0, now_ms)
            .and_then(Decimal::from_f64)
            .map(|bps| (-bps).round_dp(2));
        match (strike_lead, fade_adverse) {
            (Some(s), Some(f)) => Some(s.min(f)),
            (Some(s), None) => Some(s),
            (None, Some(f)) => Some(f),
            (None, None) => None,
        }
    }

    /// Analytical Asian TWAP fair win probability and remaining seconds before
    /// binary round settlement for a position, failing closed when strike or
    /// expiry is unavailable.
    pub(crate) fn sdare_fair_value_for(
        &self,
        asset: &str,
        direction: SignalDirection,
        round_duration_sec: i64,
        round_slot: i64,
        expires_at_ms: i64,
        now_ms: i64,
    ) -> Option<(FairValueEstimate, i64)> {
        if expires_at_ms <= 0 {
            return None;
        }
        let tl_sec = expires_at_ms.saturating_sub(now_ms) / 1_000;
        if tl_sec <= 0 {
            return None;
        }
        let dur_sec = if round_duration_sec > 0 {
            round_duration_sec
        } else {
            DEFAULT_ROUND_SEC
        };
        let est = self.fair_value_engine.estimate_fair_prob_for_duration(
            asset,
            direction == SignalDirection::Up,
            round_slot,
            dur_sec,
            tl_sec,
            now_ms,
        )?;
        Some((est, tl_sec))
    }

    /// Fresh opposite-leg best ask available for synthetic hedge exit when the
    /// held leg's bid book is hollow.
    fn sdare_partner_hedge_ask(
        &self,
        pos: &OpenPosition,
        max_book_age_ms: i64,
        now_ms: i64,
    ) -> Option<Decimal> {
        if !self.exit_config_for(&pos.account_id).hedge_exit_enabled {
            return None;
        }
        if pos.expires_at_ms > 0
            && pos.expires_at_ms.saturating_sub(now_ms) < HEDGE_EXIT_MIN_TIME_LEFT_MS
        {
            return None;
        }
        let partner = self.resolve_partner_token_for_position(pos)?;
        let opp_book = self.books.get(&partner)?;
        if max_book_age_ms > 0
            && opp_book.received_ms > 0
            && now_ms.saturating_sub(opp_book.received_ms) > max_book_age_ms
        {
            return None;
        }
        opp_book
            .best_ask()
            .filter(|p| *p > Decimal::ZERO && *p < Decimal::ONE)
    }

    #[allow(clippy::type_complexity)]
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
        Option<(FairValueEstimate, i64)>,
        Option<Decimal>,
    ) {
        let regime = self.spot_panic_guard.level().as_str().to_string();
        let current_spot_price = self.fair_value_engine.latest_spot_price(&pos.asset);
        let current_spot_lead_bps = self.sdare_spot_lead_bps_for(
            &pos.asset,
            pos.direction,
            pos.round_duration_sec,
            pos.round_slot,
            now_ms,
            true,
        );
        let fair_value_opt = self.sdare_fair_value_for(
            &pos.asset,
            pos.direction,
            pos.round_duration_sec,
            pos.round_slot,
            pos.expires_at_ms,
            now_ms,
        );
        let current_conditional_expectancy =
            fair_value_opt.map(|(est, _)| (est.fair_prob - pos.entry_price).round_dp(4));
        let partner_hedge_ask = self.sdare_partner_hedge_ask(pos, max_book_age_ms, now_ms);

        let Some(book) = self.books.get(&pos.token_id) else {
            let state = MarketMicrostructureState {
                current_obi: None,
                current_spread: None,
                current_bid_depth: Decimal::ZERO,
                current_ask_depth: Decimal::ZERO,
                current_spot_price,
                current_spot_lead_bps,
                current_regime: regime,
                current_conditional_expectancy,
                current_price: pos.mark(),
                realized_price_impact_bps: None,
                expected_price_impact_bps: None,
                observed_at_ms: now_ms,
                book_ts_ms: 0,
                data_complete: false,
            };
            return (
                state,
                None,
                pos.mark(),
                Decimal::ZERO,
                false,
                fair_value_opt,
                partner_hedge_ask,
            );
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
        let current_price = best_bid
            .or_else(|| partner_hedge_ask.map(|a| (Decimal::ONE - a).max(EV_EXIT_MIN_BID_FLOOR)))
            .or(best_ask)
            .or_else(|| pos.mark());
        let data_complete = book_fresh
            && current_obi.is_some()
            && (best_bid.is_some() || partner_hedge_ask.is_some());

        let state = MarketMicrostructureState {
            current_obi,
            current_spread,
            current_bid_depth: bid_depth,
            current_ask_depth: ask_depth,
            current_spot_price,
            current_spot_lead_bps,
            current_regime: regime,
            current_conditional_expectancy,
            current_price,
            realized_price_impact_bps: None,
            expected_price_impact_bps: None,
            observed_at_ms: now_ms,
            book_ts_ms: book.received_ms,
            data_complete,
        };
        (
            state,
            best_bid,
            current_price,
            bid_depth,
            book_fresh,
            fair_value_opt,
            partner_hedge_ask,
        )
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
