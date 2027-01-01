//! Single-source-of-truth effective risk profile readout and atomic profile
//! writer (`risk.setProfile`).
//!
//! Reads the EXACT same runtime getters that the order admission pipeline,
//! sizing path, daily-loss breaker, and position book enforce, so operators,
//! the WebUI, and the kernel always see one truth.

use crate::model::{CoreError, CoreErrorCode, CoreResult};
use crate::risk::limits::LimitSource;
use crate::schema::{
    EffectiveBoundView, EffectiveBulkheadView, EffectiveRiskProfile, RiskProfileUpdate,
    SetExitParams, SetRiskProfileParams, SetRiskProfilePolicyParams, SetSystemicLimitsParams,
};
use rust_decimal::Decimal;

use super::Core;

fn bound_view(
    value: impl ToString,
    source: LimitSource,
    note: Option<String>,
) -> EffectiveBoundView {
    EffectiveBoundView {
        value: value.to_string(),
        source: source.as_str().to_string(),
        note,
    }
}

impl Core {
    /// Compute the single authoritative runtime risk profile for `account_id`.
    /// Every value comes directly from the same getter enforced on orders.
    pub fn effective_risk_profile(&self, account_id: &str) -> EffectiveRiskProfile {
        let acct = {
            let trimmed = account_id.trim();
            if trimmed.is_empty() {
                crate::model::default_account_id().to_string()
            } else {
                trimmed.to_string()
            }
        };
        let default_id = crate::model::default_account_id();
        let is_default = acct.as_str() == default_id.as_str();
        let risk = self.risk.config();
        let matrix = self.risk.account_limits(&acct);

        let mut cli_overrides = Vec::new();
        if risk.max_order_notional_explicit {
            if risk.max_order_notional <= Decimal::ZERO {
                cli_overrides.push("max_order_notional=0 (CLI ceiling cleared)".to_string());
            } else {
                cli_overrides.push(format!("max_order_notional={}", risk.max_order_notional));
            }
        }
        if risk.max_order_notional_pct > Decimal::ZERO {
            cli_overrides.push(format!(
                "max_order_notional_pct={}%",
                risk.max_order_notional_pct
            ));
        }
        if self.config.max_positions_per_asset.is_some() {
            cli_overrides.push(format!(
                "max_positions_per_asset={}",
                self.config.max_positions_per_asset.unwrap_or(1)
            ));
        }
        if self.config.positions.cli_exit_stop_loss_pct.is_some() {
            cli_overrides.push("exit.stop_loss_pct".to_string());
        }
        if self.config.positions.cli_exit_take_profit_pct.is_some() {
            cli_overrides.push("exit.take_profit_pct".to_string());
        }
        if self.config.positions.cli_exit_force_exit_sec.is_some() {
            cli_overrides.push("exit.force_exit_sec".to_string());
        }

        let (eff_cap, eff_cap_src) = self.risk.effective_per_order_cap(&acct);
        let eff_cap_note = if risk.max_order_notional_explicit
            && risk.max_order_notional > Decimal::ZERO
            && eff_cap == Some(risk.max_order_notional)
            && matrix.max_order_notional_usd.is_enabled()
            && matrix.max_order_notional_usd.value() > risk.max_order_notional
        {
            Some(format!(
                "CLI/Env ceiling ${} overrides account setting ${}",
                risk.max_order_notional,
                matrix.max_order_notional_usd.value()
            ))
        } else if risk.max_order_notional_explicit
            && risk.max_order_notional > Decimal::ZERO
            && eff_cap == Some(risk.max_order_notional)
            && matrix.max_order_notional_usd.source() != LimitSource::Default
            && !matrix.max_order_notional_usd.is_enabled()
        {
            Some(format!(
                "CLI/Env ceiling ${} overrides account setting 0 (unlimited)",
                risk.max_order_notional
            ))
        } else {
            None
        };

        let size_pct_val = self
            .config
            .account_size_pct
            .get(&acct)
            .copied()
            .unwrap_or(self.config.size_pct);
        let size_pct_src = if self.config.account_size_pct.contains_key(&acct) {
            if self.store.is_some() {
                LimitSource::Sqlite
            } else {
                LimitSource::Flag
            }
        } else if size_pct_val > Decimal::ZERO {
            LimitSource::Env
        } else {
            LimitSource::Default
        };

        let (min_shares, max_shares) = self.config.share_band_for(&acct);
        let shares_src = if self.config.account_min_shares.contains_key(&acct)
            || self.config.account_max_shares.contains_key(&acct)
        {
            if self.store.is_some() {
                LimitSource::Sqlite
            } else {
                LimitSource::Flag
            }
        } else {
            LimitSource::Default
        };

        let max_positions_val = self
            .config
            .account_max_positions
            .get(&acct)
            .copied()
            .unwrap_or(self.config.positions.max_positions);
        let max_positions_src = if self.config.account_max_positions.contains_key(&acct) {
            if self.store.is_some() {
                LimitSource::Sqlite
            } else {
                LimitSource::Flag
            }
        } else {
            LimitSource::Default
        };

        let max_per_asset = self.config.positions.max_positions_per_asset_for(&acct);
        let max_per_asset_src = if self.config.max_positions_per_asset.is_some() {
            LimitSource::Flag
        } else if self
            .config
            .positions
            .account_max_positions_per_asset
            .contains_key(&acct)
        {
            if self.store.is_some() {
                LimitSource::Sqlite
            } else {
                LimitSource::Flag
            }
        } else {
            LimitSource::Default
        };

        let dd_abs = self.config.positions.max_daily_loss_usd_for(&acct);
        let dd_src = if self
            .config
            .positions
            .account_max_daily_loss_usd
            .contains_key(&acct)
            || (is_default && matrix.max_daily_drawdown_usd.source() != LimitSource::Default)
        {
            matrix.max_daily_drawdown_usd.source()
        } else if dd_abs > Decimal::ZERO {
            LimitSource::Env
        } else {
            LimitSource::Default
        };

        let (min_budget_usd, min_equity_usd, policy_src) = self
            .execution_policy
            .as_ref()
            .map(|p| {
                let sec = p.section_for(&acct);
                let src = if p.accounts.contains_key(&acct) {
                    if self.store.is_some() {
                        LimitSource::Sqlite
                    } else {
                        LimitSource::Flag
                    }
                } else {
                    LimitSource::Default
                };
                (sec.min_budget_usd, sec.min_equity_usd, src)
            })
            .unwrap_or((Decimal::ZERO, Decimal::ZERO, LimitSource::Default));

        let bh = &risk.bulkhead;
        let same_dir = self.config.positions.max_same_direction_per_round;

        EffectiveRiskProfile {
            account_id: acct,
            per_order_cap_usd: bound_view(
                eff_cap.unwrap_or(Decimal::ZERO),
                eff_cap_src,
                eff_cap_note,
            ),
            size_pct: bound_view(size_pct_val, size_pct_src, None),
            min_budget_usd: bound_view(min_budget_usd, policy_src, None),
            min_equity_usd: bound_view(min_equity_usd, policy_src, None),
            min_shares: bound_view(min_shares, shares_src, None),
            max_shares: bound_view(max_shares, shares_src, None),
            max_positions: bound_view(max_positions_val, max_positions_src, None),
            max_positions_per_asset: bound_view(max_per_asset, max_per_asset_src, None),
            max_same_direction_per_round: bound_view(
                same_dir,
                LimitSource::Default,
                (same_dir > 0).then(|| "regime-tiered (calm/elevated/defensive)".to_string()),
            ),
            max_daily_loss_usd: bound_view(dd_abs, dd_src, None),
            max_daily_loss_equity_pct: bound_view(
                self.config.positions.max_daily_loss_equity_pct,
                LimitSource::Default,
                None,
            ),
            max_order_notional_pct: bound_view(
                risk.max_order_notional_pct,
                if risk.max_order_notional_pct > Decimal::ZERO {
                    LimitSource::Flag
                } else {
                    LimitSource::Default
                },
                None,
            ),
            max_open_notional_usd: bound_view(
                risk.max_open_notional_usd,
                if risk.max_open_notional_usd > Decimal::ZERO {
                    LimitSource::Flag
                } else {
                    LimitSource::Default
                },
                None,
            ),
            max_single_loss_usd: bound_view(
                matrix.max_single_loss_usd.value(),
                matrix.max_single_loss_usd.source(),
                None,
            ),
            max_position_size: bound_view(
                matrix.max_position_size.value(),
                matrix.max_position_size.source(),
                None,
            ),
            account_max_consecutive_losses: bound_view(
                matrix.max_consecutive_losses.value(),
                matrix.max_consecutive_losses.source(),
                None,
            ),
            account_cooldown_minutes: bound_view(
                matrix.cooldown_minutes.value(),
                matrix.cooldown_minutes.source(),
                None,
            ),
            strategy_max_consecutive_losses: bound_view(
                self.config.max_consecutive_losses,
                LimitSource::Default,
                Some(format!(
                    "cooldown {}s per strategy",
                    self.config.breaker_cooldown_sec
                )),
            ),
            bulkhead: EffectiveBulkheadView {
                enabled: bh.enabled,
                directional_pct: bh.directional_pct.to_string(),
                market_making_pct: bh.market_making_pct.to_string(),
                arbitrage_pct: bh.arbitrage_pct.to_string(),
                hedge_reserve_pct: bh.hedge_reserve_pct.to_string(),
            },
            cli_overrides,
        }
    }

    fn validate_systemic_patch(
        &self,
        target: &str,
        patch: &SetSystemicLimitsParams,
    ) -> CoreResult<()> {
        for (field, val) in [
            ("maxSingleLossUsd", patch.max_single_loss_usd),
            ("maxDailyDrawdownUsd", patch.max_daily_drawdown_usd),
            ("maxPositionSize", patch.max_position_size),
            ("maxConsecutiveLosses", patch.max_consecutive_losses),
            ("cooldownMinutes", patch.cooldown_minutes),
            ("maxOrderNotionalUsd", patch.max_order_notional_usd),
        ] {
            if let Some(v) = val
                && v < Decimal::ZERO
            {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!("{field} must be >= 0, got {v}; nothing was applied"),
                ));
            }
        }
        if let Some(v) = patch.size_pct
            && (v < Decimal::ZERO || v > Decimal::ONE_HUNDRED)
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("sizePct must be in [0, 100], got {v}; nothing was applied"),
            ));
        }
        if let Some(v) = patch.min_shares
            && v < Decimal::from(5)
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("minShares must be >= 5, got {v}; nothing was applied"),
            ));
        }
        if let Some(v) = patch.max_shares
            && v < Decimal::ZERO
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("maxShares must be >= 0 (0 = unlimited), got {v}; nothing was applied"),
            ));
        }
        let (cur_min, cur_max) = self.config.share_band_for(target);
        let new_min = patch.min_shares.unwrap_or(cur_min);
        let new_max = patch.max_shares.unwrap_or(cur_max);
        if (patch.min_shares.is_some() || patch.max_shares.is_some())
            && new_max > Decimal::ZERO
            && new_min > new_max
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("minShares {new_min} exceeds maxShares {new_max}; nothing was applied"),
            ));
        }
        if let Some(v) = patch.max_positions_per_asset
            && v < 1
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("maxPositionsPerAsset must be >= 1, got {v}; nothing was applied"),
            ));
        }
        if let Some(v) = patch.maker_entry_stale_ttl_sec
            && !(0..=600).contains(&v)
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!(
                    "makerEntryStaleTtlSec must be in [0, 600], got {v}; nothing was applied"
                ),
            ));
        }
        Ok(())
    }

    fn validate_exit_patch(&self, patch: &SetExitParams) -> CoreResult<()> {
        if patch.reset_defaults {
            return Ok(());
        }
        if let Some(v) = patch.stop_loss_pct
            && v <= Decimal::ZERO
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("stopLossPct must be > 0, got {v}; nothing was applied"),
            ));
        }
        if let Some(v) = patch.take_profit_pct
            && v <= Decimal::ZERO
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("takeProfitPct must be > 0, got {v}; nothing was applied"),
            ));
        }
        if let Some(v) = patch.force_exit_sec
            && v < 0
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("forceExitSec must be >= 0, got {v}; nothing was applied"),
            ));
        }
        Ok(())
    }

    fn validate_policy_patch(&self, patch: &SetRiskProfilePolicyParams) -> CoreResult<()> {
        if let Some(v) = patch.min_budget_usd
            && (v < Decimal::ZERO || v > crate::execution_policy::MAX_BUDGET_CEILING_USD)
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!(
                    "minBudgetUsd must be in [0, {}], got {v}; nothing was applied",
                    crate::execution_policy::MAX_BUDGET_CEILING_USD
                ),
            ));
        }
        if let Some(v) = patch.min_equity_usd
            && (v < Decimal::ZERO || v > crate::execution_policy::MAX_BUDGET_CEILING_USD)
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!(
                    "minEquityUsd must be in [0, {}], got {v}; nothing was applied",
                    crate::execution_policy::MAX_BUDGET_CEILING_USD
                ),
            ));
        }
        Ok(())
    }

    /// Atomic single-RPC risk profile update (`risk.setProfile`).
    ///
    /// Validates all supplied sections before applying any mutation so a bad
    /// field in `exit` or `policy` never leaves `systemic` half-applied. When
    /// updating `policy`, keeps `budget_ratio` neutral (`1.0`) and
    /// `max_budget_usd` at `MAX_BUDGET_CEILING_USD` so `execution_policy`
    /// never secretly shadows `per_order_cap_usd` with a ghost cap.
    pub fn apply_risk_profile(
        &mut self,
        params: &SetRiskProfileParams,
        actor: &str,
        now_ms: i64,
    ) -> CoreResult<RiskProfileUpdate> {
        let target = self.resolve_set_target(params.account_id.as_deref(), "risk.setProfile")?;

        let mut sys_patch = params.systemic.clone().unwrap_or_default();
        sys_patch.account_id = Some(target.clone());
        if sys_patch.reason.is_none() {
            sys_patch.reason = params.reason.clone();
        }
        let has_systemic = !sys_patch.is_empty();

        let mut exit_patch = params.exit.clone().unwrap_or_default();
        exit_patch.account_id = Some(target.clone());
        if exit_patch.reason.is_none() {
            exit_patch.reason = params.reason.clone();
        }
        let has_exit = !exit_patch.is_empty();

        let has_policy = params.policy.is_some();

        if !has_systemic && !has_exit && !has_policy {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                "risk.setProfile needs at least one of systemic, exit, or policy",
            ));
        }

        // Pre-validate every section before mutating any state or store row.
        if has_systemic {
            self.validate_systemic_patch(&target, &sys_patch)?;
        }
        if has_exit {
            self.validate_exit_patch(&exit_patch)?;
        }
        if let Some(pol) = &params.policy {
            self.validate_policy_patch(pol)?;
        }

        // Pre-build & validate policy section snapshot before applying anything.
        let policy_section_plan: Option<crate::execution_policy::SectionFields> = if let Some(pol) =
            &params.policy
        {
            let existing = self
                .execution_policy
                .as_ref()
                .map(|p| p.section_for(&target));
            let min_budget = pol
                .min_budget_usd
                .or_else(|| existing.map(|s| s.min_budget_usd))
                .unwrap_or(Decimal::ZERO);
            let min_equity = pol
                .min_equity_usd
                .or_else(|| existing.map(|s| s.min_equity_usd))
                .unwrap_or(Decimal::ZERO);
            let max_per_asset = sys_patch
                .max_positions_per_asset
                .unwrap_or_else(|| self.config.positions.max_positions_per_asset_for(&target));
            let rules = pol
                .rules
                .clone()
                .or_else(|| existing.map(|s| s.rules.clone()))
                .unwrap_or_default();
            let sec = crate::execution_policy::SectionFields {
                budget_ratio: Some(Decimal::ONE),
                min_budget_usd: Some(min_budget),
                max_budget_usd: Some(crate::execution_policy::MAX_BUDGET_CEILING_USD),
                min_equity_usd: Some(min_equity),
                max_positions_per_asset: Some(max_per_asset),
                rules: Some(rules),
            };
            // Validate using the exact policy parser.
            let mut probe = crate::execution_policy::PolicyFile::default();
            probe.accounts.insert("__probe__".to_string(), sec.clone());
            let rendered = toml::to_string_pretty(&probe).map_err(|e| {
                CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!("policy section does not render: {e}"),
                )
            })?;
            crate::execution_policy::Policy::load_with_env(&rendered, |_| None).map_err(|e| {
                CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!("policy section rejected: {e}"),
                )
            })?;
            Some(sec)
        } else {
            None
        };

        let mut applied_sections: Vec<&'static str> = Vec::new();
        let mut persisted = false;

        if has_systemic {
            match self.apply_systemic_limits(&sys_patch, actor, now_ms) {
                Ok(upd) => {
                    persisted |= upd.persisted;
                    applied_sections.push("systemic");
                }
                Err(e) if e.message.contains("no field carried a change") => {}
                Err(e) => return Err(e),
            }
        }

        if has_exit {
            let upd = self.apply_exit_set(&exit_patch, actor, now_ms)?;
            persisted |= upd.persisted;
            applied_sections.push("exit");
        }

        if let Some(sec) = policy_section_plan {
            let state = crate::execution_policy::section_env_state(&target, Some(&sec))
                .map_err(|e| CoreError::new(CoreErrorCode::InvalidParams, e))?;
            if let Some(store) = self.store.as_deref() {
                store
                    .save_policy_section(&target, &state)
                    .map_err(|e| CoreError::new(CoreErrorCode::Internal, e))?;
                persisted = true;
            }
            self.execution_policy_record_env_write(state);
            if self.config.execution_policy_path.is_some() && self.config.env_file_path.is_some() {
                if let Err(e) = self.reload_execution_policy() {
                    tracing::warn!(
                        target: "risk",
                        account = %target,
                        error = %e,
                        "risk.setProfile: execution policy reload failed after write"
                    );
                }
            } else {
                // Memory-only (tests without policy path): update in-memory Policy directly.
                let mut policy = self.execution_policy.take().unwrap_or_default();
                let mut resolved = policy.section_for(&target).clone();
                if let Some(v) = sec.budget_ratio {
                    resolved.budget_ratio = v;
                }
                if let Some(v) = sec.min_budget_usd {
                    resolved.min_budget_usd = v;
                }
                if let Some(v) = sec.max_budget_usd {
                    resolved.max_budget_usd = v;
                }
                if let Some(v) = sec.min_equity_usd {
                    resolved.min_equity_usd = v;
                }
                if let Some(v) = sec.max_positions_per_asset {
                    resolved.max_positions_per_asset = v;
                }
                if let Some(r) = sec.rules {
                    resolved.rules = r;
                }
                policy.accounts.insert(target.clone(), resolved);
                self.execution_policy = Some(policy);
            }
            applied_sections.push("policy");
        }

        let profile = self.effective_risk_profile(&target);
        Ok(RiskProfileUpdate {
            account_id: target,
            applied_sections,
            persisted,
            persistence: if persisted { "store" } else { "none" },
            profile,
        })
    }
}
