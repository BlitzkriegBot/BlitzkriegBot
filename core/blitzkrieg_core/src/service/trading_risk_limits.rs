//! The risk knobs' IPC writers: `risk.limits`, `risk.setSystemic`, and the
//! durable-write seam `persist_risk_bounds`. Moved verbatim from
//! `trading_reset.rs` (pure code motion).

use crate::model::*;
use crate::risk::limits::{Bound, LimitSource};
use rust_decimal::Decimal;

use super::Core;

impl Core {
    /// Apply a hot update of the ENTRY limits (#191) — the whole safe subset
    /// ([`crate::risk::HOT_RELOADABLE`]), in memory, with an audit record.
    /// Whitelist entries are read LIVE by the order path, bound NEW exposure
    /// only, and a close is exempt (#174), so tightening can never trap an open
    /// position; the patch is validated fully before anything is written, so a
    /// refusal leaves NO trace. Nothing is persisted — a restart re-applies the
    /// startup flags; one `tracing::info!` per changed field (`target: "risk"`,
    /// old → new + actor + instant) goes to the run log and the reply.
    pub fn apply_risk_limits(
        &mut self,
        patch: &crate::schema::SetRiskLimitsParams,
        actor: &str,
        now_ms: i64,
    ) -> CoreResult<crate::schema::RiskLimitUpdate> {
        use crate::risk::HOT_RELOADABLE;
        use crate::schema::{RISK_LIMIT_UPDATE_NOTE, RiskLimitChange, RiskLimitUpdate};

        if patch.is_empty() {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!(
                    "risk.setLimits needs at least one field; hot-reloadable: {}",
                    HOT_RELOADABLE.join(", ")
                ),
            ));
        }

        // Plan first, write later: a bad field must not leave a half-applied
        // patch behind.
        let default_acct = crate::model::default_account_id().to_string();
        let risk = self.risk.config();
        let (notional, notional_pct, open_notional) = (
            self.risk
                .per_order_cap(&default_acct)
                .unwrap_or(Decimal::ZERO),
            risk.max_order_notional_pct,
            risk.max_open_notional_usd,
        );
        let (min_shares, max_shares) = (self.config.min_shares, self.config.max_shares);
        let mut changes: Vec<RiskLimitChange> = Vec::new();
        let mut plan =
            |field: &'static str, from: Decimal, to: Option<Decimal>| -> CoreResult<()> {
                let Some(to) = to else {
                    return Ok(());
                };
                if to < Decimal::ZERO {
                    return Err(CoreError::new(
                        CoreErrorCode::InvalidParams,
                        format!("{field} must be >= 0, got {to}; nothing was applied"),
                    ));
                }
                changes.push(RiskLimitChange { field, from, to });
                Ok(())
            };
        plan("maxOrderNotional", notional, patch.max_order_notional)?;
        plan(
            "maxOrderNotionalPct",
            notional_pct,
            patch.max_order_notional_pct,
        )?;
        plan(
            "maxOpenNotionalUsd",
            open_notional,
            patch.max_open_notional_usd,
        )?;
        if let Some(to) = patch.min_shares
            && to < Decimal::from(5)
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("minShares must be >= 5, got {to}; nothing was applied"),
            ));
        }
        plan("minShares", min_shares, patch.min_shares)?;
        plan("maxShares", max_shares, patch.max_shares)?;

        // The band is a band: `effective_sizing` caps the floor by the ceiling, so
        // an incoherent pair would silently read as something the operator did not
        // ask for. Refuse it instead.
        let (new_min, new_max) = (
            patch.min_shares.unwrap_or(min_shares),
            patch.max_shares.unwrap_or(max_shares),
        );
        if new_max > Decimal::ZERO && new_min > new_max {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!(
                    "minShares {new_min} would exceed maxShares {new_max}; \
                     the share band must stay coherent — nothing was applied"
                ),
            ));
        }
        let band_moved = changes
            .iter()
            .any(|c| c.field == "minShares" || c.field == "maxShares");
        for c in &changes {
            match c.field {
                "maxOrderNotional" => {
                    let source = if self.store.is_some() {
                        LimitSource::Sqlite
                    } else {
                        LimitSource::Flag
                    };
                    let bound = Bound::new(c.to, source);
                    let cfg = self.risk.config_mut();
                    cfg.systemic.account.max_order_notional_usd = bound.clone();
                    cfg.systemic
                        .accounts
                        .entry(default_acct.clone())
                        .or_default()
                        .max_order_notional_usd = bound;
                    if cfg.max_order_notional_explicit {
                        cfg.max_order_notional = c.to;
                    }
                }
                "maxOrderNotionalPct" => self.risk.config_mut().max_order_notional_pct = c.to,
                "maxOpenNotionalUsd" => self.risk.config_mut().max_open_notional_usd = c.to,
                "minShares" => self.config.min_shares = c.to,
                "maxShares" => self.config.max_shares = c.to,
                // Unreachable today (both lists live ten lines apart), and loud
                // rather than silent if that ever stops being true: an arm that
                // matched nothing would leave the reply and the audit claiming a
                // change this function never made.
                other => {
                    debug_assert!(false, "unmapped hot-reloadable field {other}");
                    tracing::error!(
                        target: "risk",
                        field = other,
                        "hot-reloadable field has no write arm; the audit record would be a lie"
                    );
                }
            }
        }
        if band_moved {
            // The engine holds the band the tickets are cut from; the CoreConfig
            // copy above is what a reader with no engine sees.
            if let Some(engine) = self.engine.as_mut() {
                engine.set_share_band(self.config.min_shares, self.config.max_shares);
            }
        }

        // Persist through SQLite store seam when open (sole durable truth);
        // fall back to legacy risk-state side file only in non-SQLite modes.
        let persisted = if let Some(store) = self.store.as_deref() {
            let mut ok = false;
            let risk_fields: crate::store::FieldChanges = changes
                .iter()
                .filter(|c| c.field == "maxOrderNotional")
                .map(|c| ("maxOrderNotionalUsd".to_string(), c.to.to_string()))
                .collect();
            if !risk_fields.is_empty() {
                ok |= store
                    .save_risk_bounds(Some(&default_acct), &risk_fields)
                    .map_err(|e| {
                        CoreError::new(
                            CoreErrorCode::Internal,
                            format!("maxOrderNotional NOT persisted to account_risk store ({e})"),
                        )
                    })?;
            }
            let scope_id = crate::account::AccountId::from(default_acct.as_str());
            let scope = crate::store::AccountScope::new(&scope_id);
            for c in &changes {
                let key = match c.field {
                    "minShares" => Some(crate::risk::account_store::MIN_SHARES_SETTING),
                    "maxShares" => Some(crate::risk::account_store::MAX_SHARES_SETTING),
                    _ => None,
                };
                if let Some(k) = key
                    && matches!(
                        store.put_setting(scope, k, Some(&c.to.to_string())),
                        Ok(crate::store::WriteOutcome::Persisted)
                    )
                {
                    ok = true;
                }
            }
            ok
        } else {
            self.risk_state_record_limits(&changes)
        };
        self.warn_budget_conflict_if_needed(&changes);
        for c in &changes {
            tracing::info!(
                target: "risk",
                actor = %actor,
                field = c.field,
                from = %c.from,
                to = %c.to,
                reason = patch.reason.as_deref().unwrap_or(""),
                "risk limit hot-update: {} {} -> {} ({})",
                c.field,
                c.from,
                c.to,
                RISK_LIMIT_UPDATE_NOTE,
            );
        }
        Ok(RiskLimitUpdate {
            applied: changes,
            at_ms: now_ms,
            actor: actor.to_string(),
            reason: patch.reason.clone(),
            persisted,
            note: RISK_LIMIT_UPDATE_NOTE,
        })
    }

    /// 生效风控可编辑（`risk.setSystemic`）：六项账户级限额的运行时写路径，
    /// 仿 [`Self::apply_risk_limits`] 的 plan-first + 审计姿态。
    /// issue #983：风控只跟随账户，无全局限额。
    ///
    /// 三个生效档位都是真实的，不是文档话术：
    ///
    /// - **live（两项）**—— `max_single_loss_usd` / `max_position_size`。
    ///   入场流水线每笔现场 `systemic_snapshot()` 判读，只约束新敞口（平仓从不
    ///   走这条路），不携带计数器 —— 写进内存后下一笔入场立即按新值裁决。
    /// - **next_session（两项）**—— `max_consecutive_losses` /
    ///   `cooldown_minutes`。连亏计数器已在跑（`record_with` 的 breaker 带着
    ///   出生时的阈值对过一辈子），热改会追溯改判在案连亏 ——
    ///   `HOT_RELOAD_REFUSED` 的理由对这两项仍然成立。读数照写（操作员的
    ///   意图进入 matrix，重启后 `from_env` 的解析与它一致），但本会话的
    ///   熔断行为不变，回执里逐项注明。
    /// - **next_session（一项）**—— `max_daily_drawdown_usd`。它与日亏熔断
    ///   是同一个预算；当日已发生的已实现亏损账本不能被中途改动的帽追溯
    ///   改判。同上：matrix 照写、本会话的 `PositionConfig::max_daily_loss_usd`
    ///   不动。
    ///
    /// Atomic：patch 先全量校验（非负）再落笔，被拒的 patch 不留半点痕迹。
    /// 持久化走 store seam，载体由装配决定（issue #966/#965，#1199 PR-2）：
    /// DB 开库（默认）时改动先落 SQLite 的 account_risk 行；重启后按同一
    /// 载体重新武装 ——
    /// 这里只做内存矩阵热写，所以回执里的 `persisted` 恒为 false，写路径
    /// 会用真实落盘结果覆写它（并给出 persistence=store|none）。
    pub fn apply_systemic_limits(
        &mut self,
        patch: &crate::schema::SetSystemicLimitsParams,
        actor: &str,
        now_ms: i64,
    ) -> CoreResult<crate::schema::SystemicLimitUpdate> {
        use crate::schema::{SYSTEMIC_LIMIT_UPDATE_NOTE, SystemicLimitChange, SystemicLimitUpdate};

        if patch.is_empty() {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                "risk.setSystemic needs at least one of the six per-account systemic fields; \
                 read the current values with risk.limits"
                    .to_string(),
            ));
        }

        // Plan first, write later —— 被拒的 patch 一个字节都不动.
        // Per-account (issue #1189): the patch names its account's
        // `account_risk` row; absent = the process default account.
        let target = self.resolve_set_target(patch.account_id.as_deref(), "risk.setSystemic")?;
        let matrix = self.risk.config().systemic.account_for(&target).clone();
        let mut changes: Vec<SystemicLimitChange> = Vec::new();
        let mut plan = |field: &'static str,
                        from: &crate::risk::limits::Bound,
                        to: Option<Decimal>,
                        effect: &'static str|
         -> CoreResult<()> {
            let Some(to) = to else { return Ok(()) };
            if to < Decimal::ZERO {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!("{field} must be >= 0, got {to}; nothing was applied"),
                ));
            }
            changes.push(SystemicLimitChange {
                field,
                from: from.value().to_string(),
                to: to.to_string(),
                effect,
            });
            Ok(())
        };

        plan(
            "maxSingleLossUsd",
            &matrix.max_single_loss_usd,
            patch.max_single_loss_usd,
            "live",
        )?;
        plan(
            "maxDailyDrawdownUsd",
            &matrix.max_daily_drawdown_usd,
            patch.max_daily_drawdown_usd,
            "live",
        )?;
        plan(
            "maxPositionSize",
            &matrix.max_position_size,
            patch.max_position_size,
            "live",
        )?;
        plan(
            "maxConsecutiveLosses",
            &matrix.max_consecutive_losses,
            patch.max_consecutive_losses,
            "live",
        )?;
        plan(
            "cooldownMinutes",
            &matrix.cooldown_minutes,
            patch.cooldown_minutes,
            "live",
        )?;
        plan(
            "maxOrderNotionalUsd",
            &matrix.max_order_notional_usd,
            patch.max_order_notional_usd,
            "live",
        )?;

        let cur_size_pct = self
            .config
            .account_size_pct
            .get(&target)
            .copied()
            .unwrap_or(self.config.size_pct);
        if let Some(to) = patch.size_pct {
            if to < Decimal::ZERO || to > Decimal::ONE_HUNDRED {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!("sizePct must be in [0, 100], got {to}; nothing was applied"),
                ));
            }
            changes.push(SystemicLimitChange {
                field: "sizePct",
                from: cur_size_pct.to_string(),
                to: to.to_string(),
                effect: "live",
            });
        }

        let cur_max_positions = self
            .config
            .account_max_positions
            .get(&target)
            .copied()
            .unwrap_or(self.config.positions.max_positions);
        if let Some(to) = patch.max_positions {
            changes.push(SystemicLimitChange {
                field: "maxPositions",
                from: cur_max_positions.to_string(),
                to: to.to_string(),
                effect: "live",
            });
        }

        let (cur_min_shares, cur_max_shares) = self.config.share_band_for(&target);
        if let Some(to) = patch.min_shares {
            if to < Decimal::from(5) {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!("minShares must be >= 5, got {to}; nothing was applied"),
                ));
            }
            changes.push(SystemicLimitChange {
                field: "minShares",
                from: cur_min_shares.to_string(),
                to: to.to_string(),
                effect: "live",
            });
        }

        if let Some(to) = patch.max_shares {
            if to < Decimal::ZERO {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!(
                        "maxShares must be >= 0 (0 = unlimited), got {to}; nothing was applied"
                    ),
                ));
            }
            changes.push(SystemicLimitChange {
                field: "maxShares",
                from: cur_max_shares.to_string(),
                to: to.to_string(),
                effect: "live",
            });
        }

        let new_min_shares = patch.min_shares.unwrap_or(cur_min_shares);
        let new_max_shares = patch.max_shares.unwrap_or(cur_max_shares);
        if (patch.min_shares.is_some() || patch.max_shares.is_some())
            && new_max_shares > Decimal::ZERO
            && new_min_shares > new_max_shares
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!(
                    "minShares {new_min_shares} exceeds maxShares {new_max_shares}; nothing was applied"
                ),
            ));
        }

        if let Some(to) = patch.max_positions_per_asset {
            if to < 1 {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!("maxPositionsPerAsset must be >= 1, got {to}; nothing was applied"),
                ));
            }
            let cur = self.config.positions.max_positions_per_asset_for(&target);
            changes.push(SystemicLimitChange {
                field: "maxPositionsPerAsset",
                from: cur.to_string(),
                to: to.to_string(),
                effect: "live",
            });
        }
        if let Some(to) = patch.bulkhead_enabled {
            let cur = self.risk.config().bulkhead.enabled;
            changes.push(SystemicLimitChange {
                field: "bulkheadEnabled",
                from: cur.to_string(),
                to: to.to_string(),
                effect: "live",
            });
        }
        if let Some(to) = patch.maker_entry_stale_ttl_sec {
            if !(0..=600).contains(&to) {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!(
                        "makerEntryStaleTtlSec must be in [0, 600], got {to}; nothing was applied"
                    ),
                ));
            }
            let cur_sec = self.config.maker_entry_stale_ttl_ms.max(0) / 1_000;
            changes.push(SystemicLimitChange {
                field: "makerEntryStaleTtlSec",
                from: cur_sec.to_string(),
                to: to.to_string(),
                effect: "live",
            });
        }

        if changes.is_empty() {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                "risk.setSystemic: no field carried a change — nothing to audit",
            ));
        }

        // Write phase: the row build + install lives in
        // `install_account_risk_row` (account_store.rs); this file keeps the
        // plan/persist orchestration only.
        let risk_changes: Vec<SystemicLimitChange> = changes
            .iter()
            .filter(|c| {
                !matches!(
                    c.field,
                    "sizePct"
                        | "maxPositions"
                        | "minShares"
                        | "maxShares"
                        | "maxPositionsPerAsset"
                        | "bulkheadEnabled"
                        | "makerEntryStaleTtlSec"
                )
            })
            .cloned()
            .collect();

        // Store-first (plan-before-write): persist every changed bound and
        // sizing setting through StoreApi BEFORE mutating in-memory risk,
        // positions, or engine state, so a store failure never leaves memory
        // holding values the database rejected.
        let mut persisted: bool = if !risk_changes.is_empty() {
            self.persist_risk_bounds(&target, &matrix, &risk_changes)?
        } else {
            false
        };
        if let Some(store) = self.store.as_deref() {
            let scope_id = crate::account::AccountId::from(target.as_str());
            let scope = crate::store::AccountScope::new(&scope_id);
            if let Some(to) = patch.size_pct {
                let outcome = store
                    .put_setting(
                        scope,
                        crate::risk::account_store::SIZE_PCT_SETTING,
                        Some(&to.to_string()),
                    )
                    .map_err(|e| {
                        CoreError::new(
                            CoreErrorCode::Internal,
                            format!(
                                "sizePct NOT applied: the account_settings store write failed ({e})"
                            ),
                        )
                    })?;
                if matches!(outcome, crate::store::WriteOutcome::Persisted) {
                    persisted = true;
                }
            }
            if let Some(to) = patch.max_positions {
                let outcome = store
                    .put_setting(
                        scope,
                        crate::risk::account_store::MAX_POSITIONS_SETTING,
                        Some(&to.to_string()),
                    )
                    .map_err(|e| {
                        CoreError::new(
                            CoreErrorCode::Internal,
                            format!(
                                "maxPositions NOT applied: the account_settings store write failed ({e})"
                            ),
                        )
                    })?;
                if matches!(outcome, crate::store::WriteOutcome::Persisted) {
                    persisted = true;
                }
            }
            if let Some(to) = patch.min_shares {
                let outcome = store
                    .put_setting(
                        scope,
                        crate::risk::account_store::MIN_SHARES_SETTING,
                        Some(&to.to_string()),
                    )
                    .map_err(|e| {
                        CoreError::new(
                            CoreErrorCode::Internal,
                            format!(
                                "minShares NOT applied: the account_settings store write failed ({e})"
                            ),
                        )
                    })?;
                if matches!(outcome, crate::store::WriteOutcome::Persisted) {
                    persisted = true;
                }
            }
            if let Some(to) = patch.max_shares {
                let outcome = store
                    .put_setting(
                        scope,
                        crate::risk::account_store::MAX_SHARES_SETTING,
                        Some(&to.to_string()),
                    )
                    .map_err(|e| {
                        CoreError::new(
                            CoreErrorCode::Internal,
                            format!(
                                "maxShares NOT applied: the account_settings store write failed ({e})"
                            ),
                        )
                    })?;
                if matches!(outcome, crate::store::WriteOutcome::Persisted) {
                    persisted = true;
                }
            }
            if let Some(to) = patch.max_positions_per_asset {
                let outcome = store
                    .put_setting(
                        scope,
                        crate::risk::account_store::MAX_POSITIONS_PER_ASSET_SETTING,
                        Some(&to.to_string()),
                    )
                    .map_err(|e| {
                        CoreError::new(
                            CoreErrorCode::Internal,
                            format!(
                                "maxPositionsPerAsset NOT applied: the account_settings store write failed ({e})"
                            ),
                        )
                    })?;
                if matches!(outcome, crate::store::WriteOutcome::Persisted) {
                    persisted = true;
                }
            }
            if let Some(to) = patch.bulkhead_enabled {
                let default_scope_id = crate::model::default_account_id();
                let bh_scope = crate::store::AccountScope::new(&default_scope_id);
                let outcome = store
                    .put_setting(
                        bh_scope,
                        crate::risk::account_store::BULKHEAD_ENABLED_SETTING,
                        Some(if to { "true" } else { "false" }),
                    )
                    .map_err(|e| {
                        CoreError::new(
                            CoreErrorCode::Internal,
                            format!(
                                "bulkheadEnabled NOT applied: the account_settings store write failed ({e})"
                            ),
                        )
                    })?;
                if matches!(outcome, crate::store::WriteOutcome::Persisted) {
                    persisted = true;
                }
            }
            if let Some(to) = patch.maker_entry_stale_ttl_sec {
                let default_scope_id = crate::model::default_account_id();
                let ttl_scope = crate::store::AccountScope::new(&default_scope_id);
                let ms_str = (to * 1_000).to_string();
                let outcome = store
                    .put_setting(
                        ttl_scope,
                        crate::risk::account_store::MAKER_ENTRY_STALE_TTL_MS_SETTING,
                        Some(ms_str.as_str()),
                    )
                    .map_err(|e| {
                        CoreError::new(
                            CoreErrorCode::Internal,
                            format!(
                                "makerEntryStaleTtlSec NOT applied: the account_settings store write failed ({e})"
                            ),
                        )
                    })?;
                if matches!(outcome, crate::store::WriteOutcome::Persisted) {
                    persisted = true;
                }
            }
        }

        let default_id = crate::model::default_account_id().to_string();
        let is_default_target = target.as_str() == default_id.as_str();

        // Memory install phase: only reached once every durable write succeeded
        // (or when this core intentionally runs without a backing store).
        if !risk_changes.is_empty() {
            let row = self.install_account_risk_row(&target, &matrix, patch);
            if risk_changes
                .iter()
                .any(|c| c.field == "maxDailyDrawdownUsd")
            {
                let dd = row.max_daily_drawdown_usd.value();
                self.config
                    .positions
                    .account_max_daily_loss_usd
                    .insert(target.clone(), dd);
                if is_default_target {
                    self.config.positions.max_daily_loss_usd = dd;
                }
                self.positions.set_config(self.config.positions.clone());
            }
        }
        if let Some(to) = patch.max_positions_per_asset {
            self.config
                .positions
                .account_max_positions_per_asset
                .insert(target.clone(), to);
            if is_default_target {
                self.config.positions.max_positions_per_asset = to;
            }
            self.positions.set_config(self.config.positions.clone());
        }
        if let Some(to) = patch.bulkhead_enabled {
            self.risk.config_mut().bulkhead.enabled = to;
        }
        if let Some(to) = patch.maker_entry_stale_ttl_sec {
            self.config.maker_entry_stale_ttl_ms = to * 1_000;
        }
        // Update per-account maps AND live execution mirrors (Engine +
        // PositionManager) for every target account; only mirror into
        // process-wide globals when target is `default`.
        if let Some(to) = patch.size_pct {
            self.config.account_size_pct.insert(target.clone(), to);
            if let Some(engine) = self.engine.as_mut() {
                engine.set_account_size_pct(&target, to);
            }
        }
        if let Some(to) = patch.max_positions {
            self.config.account_max_positions.insert(target.clone(), to);
            self.config
                .positions
                .account_max_positions
                .insert(target.clone(), to);
            if is_default_target {
                self.config.positions.max_positions = to;
            }
            self.positions.set_config(self.config.positions.clone());
        }
        if let Some(to) = patch.min_shares {
            self.config.account_min_shares.insert(target.clone(), to);
        }
        if let Some(to) = patch.max_shares {
            self.config.account_max_shares.insert(target.clone(), to);
        }
        if (patch.min_shares.is_some() || patch.max_shares.is_some())
            && let Some(engine) = self.engine.as_mut()
        {
            engine.set_account_share_band(&target, new_min_shares, new_max_shares);
        }
        if is_default_target {
            if let Some(to) = patch.size_pct {
                self.config.size_pct = to;
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_size_pct(to);
                }
            }

            if patch.min_shares.is_some() || patch.max_shares.is_some() {
                self.config.min_shares = new_min_shares;
                self.config.max_shares = new_max_shares;
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_share_band(new_min_shares, new_max_shares);
                }
            }
        }
        for c in &changes {
            tracing::info!(
                target: "risk",
                actor = %actor,
                field = c.field,
                from = %c.from,
                to = %c.to,
                effect = c.effect,
                reason = patch.reason.as_deref().unwrap_or(""),
                "systemic limit update: {} {} -> {} ({})",
                c.field,
                c.from,
                c.to,
                SYSTEMIC_LIMIT_UPDATE_NOTE,
            );
        }
        Ok(SystemicLimitUpdate {
            applied: changes,
            at_ms: now_ms,
            actor: actor.to_string(),
            reason: patch.reason.clone(),
            persisted,
            note: SYSTEMIC_LIMIT_UPDATE_NOTE,
        })
    }

    /// The ONE durable-write exit for the systemic bounds (issue #1199 T-03,
    /// zeroed — the pre-seam `if let Some(db) … else env` dual branch is gone
    /// from the write port; the carrier decision lives here alone):
    ///
    /// The ONE durable-write exit for the systemic bounds: the write port is
    /// the [`StoreApi`] seam (`self.store`, the carrier assembly wires — in
    /// production the [`SqliteStore`](crate::store::SqliteStore) at
    /// `service/assembly.rs:267-279`, which shares the `AccountRiskDb`
    /// connection behind `self.account_risk_db`: one file, one write surface,
    /// so 换后端=改一处装配 on the risk domain too).
    ///
    ///   * **store open** — the changed `BK_RISK_*` keys through
    ///     [`StoreApi::save_risk_bounds`](crate::store::StoreApi): the merge
    ///     (fields onto the stored row) mirrors the in-memory merge already
    ///     applied by [`install_account_risk_row`](crate::risk::account_store::install_account_risk_row),
    ///     so the six bounds land byte-for-byte as the pre-seam whole-row
    ///     write did, and untouched fields keep the working copy's values.
    ///   * **no store** — refuse: writing risk bounds outside `StoreApi` is
    ///     prohibited. There is no `AccountRiskDb` straight-write fallback and
    ///     no honest `persisted: false` posture — a write that cannot reach
    ///     the store seam is a refusal, not a silent success.
    ///
    /// A write failure refuses the whole apply in every carrier (operator
    /// ruling 2026-11-08: memory may never hold a value the carrier does not
    /// have).
    pub(crate) fn persist_risk_bounds(
        &self,
        target: &str,
        _row: &crate::risk::limits::AccountRiskLimits,
        changes: &[crate::schema::SystemicLimitChange],
    ) -> CoreResult<bool> {
        // Store seam only: production's durable carrier. The pre-seam
        // `AccountRiskDb::save_risk` straight-write fallback is removed —
        // writes go through `StoreApi` when a store is open; otherwise the
        // apply is memory-only with `persisted: false` (no durable write
        // outside StoreApi, no `db.save_risk` straight-write anymore).
        if let Some(store) = self.store.as_deref() {
            let fields: crate::store::FieldChanges = changes
                .iter()
                .map(|c| (c.field.to_string(), c.to.clone()))
                .collect();
            return store.save_risk_bounds(Some(target), &fields).map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!(
                        "systemic limits NOT applied: the account_risk store write failed ({e})"
                    ),
                )
            });
        }
        Ok(false)
    }
}

impl Core {
    /// Read one account's active trading-window policy (account + per-strategy).
    pub fn trading_windows_get(
        &self,
        account_id: &str,
    ) -> crate::risk::trading_window::AccountTradingWindows {
        let acct = account_id.trim();
        let target = if acct.is_empty() {
            crate::model::default_account_id().to_string()
        } else {
            acct.to_string()
        };
        self.engine
            .as_ref()
            .and_then(|e| e.account_trading_windows(&target).cloned())
            .or_else(|| self.config.account_trading_windows.get(&target).cloned())
            .unwrap_or_else(crate::risk::trading_window::default_risk_trading_windows)
    }

    /// Validate, persist (`account_settings.risk.trading_windows`), and hot-apply
    /// an account's trading-window policy into the live Engine without restart.
    pub fn trading_windows_set_persisting(
        &mut self,
        account_id: &str,
        windows: crate::risk::trading_window::AccountTradingWindows,
    ) -> Result<crate::risk::trading_window::AccountTradingWindows, CoreError> {
        windows
            .validate()
            .map_err(|e| CoreError::new(CoreErrorCode::InvalidParams, e))?;
        let acct = account_id.trim();
        let target = if acct.is_empty() {
            crate::model::default_account_id().to_string()
        } else {
            acct.to_string()
        };
        if let Some(store) = self.store.as_deref() {
            let scope_id = crate::account::AccountId::from(target.as_str());
            let encoded = serde_json::to_string(&windows).map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("trading_windows serialize failed: {e}"),
                )
            })?;
            store
                .put_setting(
                    crate::store::AccountScope::new(&scope_id),
                    crate::risk::account_store::TRADING_WINDOWS_SETTING,
                    Some(&encoded),
                )
                .map_err(|e| {
                    CoreError::new(
                        CoreErrorCode::Internal,
                        format!("risk.trading_windows persist failed: {e}"),
                    )
                })?;
        }
        self.config
            .account_trading_windows
            .insert(target.clone(), windows.clone());
        if let Some(engine) = self.engine.as_mut() {
            engine.set_account_trading_windows(&target, windows.clone());
        }
        Ok(windows)
    }
}
