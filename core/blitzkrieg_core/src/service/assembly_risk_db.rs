//! Risk DB overlay: `open_account_risk_db`, `install_risk_db`,
//! `overlay_account_settings_from_db`, and the `account_risk_db_*` queries,
//! plus the cockpit re-derive gate and the budget-ratio conflict warn.
//! Extracted from `assembly.rs` — no logic edits.

use super::*;

impl Core {
    /// Open the per-account risk/exit store (issue #1189) and overlay its
    /// rows onto the working copies. The env-derived rows loaded at boot stay
    /// in place; the store is the stronger source, so its rows win. A missing
    /// file is an empty store (the env fallback stays). Idempotent: a second
    /// open replaces the first store and re-reads it.
    pub fn open_account_risk_db(
        &mut self,
        path: impl Into<std::path::PathBuf>,
    ) -> Result<(), String> {
        // 装配已经打开过库（生产路径，`config.db_path`）→ 不再二次打开：
        // 同一个句柄已经在位，重复 open 只会制造第二个连接。
        if self.account_risk_db.is_some() {
            return Ok(());
        }
        let path_buf = path.into();
        if self.store.is_none() {
            let sqlite = crate::store::SqliteStore::open(&path_buf)
                .map_err(|e| format!("account risk store open failed: {e}"))?;
            let db = sqlite.risk_db().clone();
            self.store = Some(std::sync::Arc::new(sqlite));
            self.install_risk_db(db)?;
            return Ok(());
        }
        let db = crate::risk::account_store::AccountRiskDb::open(path_buf)
            .map_err(|e| format!("account risk store open failed: {e}"))?;
        self.install_risk_db(db)
    }

    /// Seed the embedded canonical deployment baseline once per version on
    /// production server boot, then overlay the freshly seeded rows into memory.
    pub fn apply_canonical_baseline_on_boot(&mut self) {
        if self.replay_sched() {
            return;
        }
        let (Some(store), Some(db)) = (self.store.as_deref(), self.account_risk_db.clone()) else {
            return;
        };
        let default_id = crate::model::default_account_id();
        let existing = match db.load_settings() {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(
                    target: "risk",
                    account = %default_id,
                    error = %e,
                    "canonical deployment baseline skipped: failed to read account_settings"
                );
                return;
            }
        };
        match crate::canonical_baseline::seed_canonical_baseline_into_store(
            store,
            existing.get(default_id.as_str()),
            default_id.as_str(),
        ) {
            Ok(true) => {
                tracing::info!(
                    target: "risk",
                    account = %default_id,
                    "seeded canonical deployment baseline into account_settings"
                );
                if let Err(e) = self.overlay_account_settings_from_db(&db) {
                    tracing::warn!(
                        target: "risk",
                        account = %default_id,
                        error = %e,
                        "canonical deployment baseline reload failed"
                    );
                }
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(
                target: "risk",
                account = %default_id,
                error = %e,
                "canonical deployment baseline seed failed — continuing with existing db settings"
            ),
        }
    }

    #[cfg(test)]
    pub(crate) fn detach_store_for_test(&mut self) {
        self.store = None;
    }

    /// 把一个已打开的 `AccountRiskDb` 安装进核心：风控行、退出纪律、账户
    /// 设置（策略集合 / 轮次锚点）与进化开关句柄，全部来自同一连接。
    /// 生产装配（`with_account_book`）与测试入口（`open_account_risk_db`）
    /// 共用这一段——overlay 语义只有一份。
    pub(super) fn install_risk_db(
        &mut self,
        db: crate::risk::account_store::AccountRiskDb,
    ) -> Result<(), String> {
        // issue #1199 P1-1: a risk read failure is never silent-grown into an
        // empty map (the boot chain would read that as "use the env global"
        // and keep trading with widened limits). Fail-closed: refuse boot.
        let risks = db.load_risk()?;
        let exits = db.load_exits()?;
        let default_id = crate::model::default_account_id();
        if let Some(row) = risks.get(default_id.as_str()) {
            self.risk.config_mut().systemic.account = row.clone();
            self.config.positions.max_daily_loss_usd = row.max_daily_drawdown_usd.value();
        }
        for (acct_id, row) in &risks {
            self.config
                .positions
                .account_max_daily_loss_usd
                .insert(acct_id.clone(), row.max_daily_drawdown_usd.value());
        }
        if let Some(exit) = exits.get(default_id.as_str()) {
            self.config.positions.exit = exit.clone();
        }
        self.risk.config_mut().systemic.accounts.extend(risks);
        self.config.positions.account_exit.extend(exits);
        self.positions.set_config(self.config.positions.clone());
        // 操作者裁决 2026-11-14：轮次锚点的家是数据库，不是 `.env`。库里有行
        // 就以行为准（`.env` 的 `ACCOUNT_*_ROUND_DURATION_SEC` 只是旧部署的
        // 兼容回退）；写入面见 `round_duration.set`。这一层不读 env：env 已由
        // `with_account_book` 先铺好，行覆盖它。
        self.overlay_account_settings_from_db(&db)?;
        // 进化引擎的两个开关也是「库里的行才是真相」：把句柄交给引擎，
        // 运行时翻转直接落 `kernel_meta`，不再写 `.env`。
        self.shadow_evolution.attach_settings_db(db.clone());
        self.account_risk_db = Some(db);
        Ok(())
    }

    /// Overlay the `account_settings` rows onto the in-memory book:
    /// per-account round anchors (and, for the default account, the process
    /// default grid) plus the strategy enablement sets.
    ///
    /// Fail-closed on a value that would change the trading grid into
    /// something no plugin declared or the account did not subscribe to:
    /// the same refusal the env grammar applies, so a stale row can never
    /// arm a grid the operator did not choose. A merely unparseable row is a
    /// warn-and-skip (the env value stands) — one bad cell must not brick a
    /// boot, and it cannot widen anything.
    fn overlay_account_settings_from_db(
        &mut self,
        db: &crate::risk::account_store::AccountRiskDb,
    ) -> Result<(), String> {
        use crate::risk::account_store::{
            BULKHEAD_ENABLED_SETTING, MAKER_ENTRY_STALE_TTL_MS_SETTING,
            MAX_POSITIONS_PER_ASSET_SETTING, MAX_POSITIONS_SETTING, MAX_SHARES_SETTING,
            MIN_SHARES_SETTING, ROUND_DURATION_SETTING, RUNTIME_CLOSE_ONLY_SETTING,
            RUNTIME_ENTRY_MAKER_TIMEOUT_MS_SETTING, RUNTIME_MAX_ORDERBOOK_STALE_MS_SETTING,
            RUNTIME_MAX_SLIPPAGE_SETTING, RUNTIME_RECONCILE_DRIFT_PCT_SETTING,
            RUNTIME_RECONCILE_DRIFT_USD_SETTING, RUNTIME_RECONCILE_INTERVAL_SECS_SETTING,
            SDARE_CONFIG_SETTING, SIZE_PCT_SETTING, STRATEGIES_SETTING, TRADING_ASSETS_SETTING,
            TRADING_WINDOWS_SETTING,
        };
        let settings = db
            .load_settings()
            .map_err(|e| format!("account_settings read failed: {e}"))?;
        let default_id = crate::model::default_account_id();
        let peak_key = crate::service::peak_equity_setting_key(self.config.mode);
        let fv_key = crate::service::mode_scoped_setting_key(
            crate::fair_value::FAIR_VALUE_CALIBRATION_SETTING,
            self.config.mode,
        );
        let lifecycle_key = crate::service::mode_scoped_setting_key(
            crate::lifecycle_gate::LIFECYCLE_PERSISTENCE_SETTING,
            self.config.mode,
        );
        let slippage_key = crate::service::mode_scoped_setting_key(
            crate::sre::REALIZED_SLIPPAGE_SETTING,
            self.config.mode,
        );
        let markout_key = crate::service::mode_scoped_setting_key(
            crate::sre::MAKER_MARKOUT_SETTING,
            self.config.mode,
        );
        let live_baseline = if self.config.mode == crate::model::Mode::Live {
            crate::canonical_baseline::load_canonical_baseline().ok()
        } else {
            None
        };
        for (account_id, keys) in &settings {
            let account_id_owned = account_id.clone();
            let id = blitzkrieg_market_api::AccountId::from(account_id.as_str());
            if let Some(raw) = keys.get(peak_key)
                && let Ok(peak) = raw.trim().parse::<Decimal>()
                && peak > Decimal::ZERO
            {
                let entry = self
                    .account_peak_equity
                    .entry(account_id_owned.clone())
                    .or_insert(Decimal::ZERO);
                if peak > *entry {
                    *entry = peak;
                }
            }
            if account_id.as_str() == default_id.as_str() {
                if let Some(raw) = keys.get(&fv_key) {
                    match serde_json::from_str::<crate::fair_value::FairValueCalibrationState>(raw)
                    {
                        Ok(state) => self.fair_value_engine.import_calibration_state(state),
                        Err(e) => tracing::warn!(
                            error = %e,
                            "account_settings fair_value calibration JSON is invalid — starting empty"
                        ),
                    }
                } else if let Some(base) = &live_baseline {
                    // Clean LIVE boot: seed from shipped soul_baseline priors
                    // without inheriting DRY-mode runtime calibration drift.
                    self.fair_value_engine
                        .import_calibration_state(base.fair_value_calibration.clone());
                }
                if let Some(raw) = keys.get(&lifecycle_key) {
                    match serde_json::from_str::<crate::lifecycle_gate::LifecyclePersistenceState>(
                        raw,
                    ) {
                        Ok(state) => {
                            let raw_archived_len = state.archived.len();
                            let raw_degraded_len = state.degraded_since_ms.len();
                            self.lifecycle_registry.import_persistence_state(state);
                            let purged = self.lifecycle_registry.purge_canonical_auto_retirements();
                            let cleaned = self.lifecycle_registry.export_persistence_state();
                            let shrunk = cleaned.archived.len() < raw_archived_len
                                || cleaned.degraded_since_ms.len() < raw_degraded_len;
                            if purged > 0 || shrunk {
                                tracing::info!(
                                    target: "risk",
                                    purged,
                                    remaining_archived = cleaned.archived.len(),
                                    "lifecycle_graveyard: cleaned legacy canonical auto-retirements and duplicate records on boot"
                                );
                                self.persist_lifecycle_state();
                            }
                        }
                        Err(e) => tracing::warn!(
                            error = %e,
                            "account_settings lifecycle graveyard JSON is invalid — starting empty"
                        ),
                    }
                } else if let Some(base) = &live_baseline {
                    self.lifecycle_registry
                        .set_graveyard_enabled(base.graveyard_enabled);
                }
                if let Some(raw) = keys.get(&slippage_key) {
                    match serde_json::from_str::<crate::sre::ExecutionFrictionState>(raw) {
                        Ok(state) => self.realized_slippage.import_state(state),
                        Err(e) => tracing::warn!(
                            error = %e,
                            "account_settings realized slippage JSON is invalid — starting empty"
                        ),
                    }
                } else if let Some(base) = &live_baseline {
                    self.realized_slippage
                        .import_state(base.realized_slippage.clone());
                }
                if let Some(raw) = keys.get(&markout_key) {
                    match serde_json::from_str::<crate::sre::ExecutionFrictionState>(raw) {
                        Ok(state) => self.maker_markout.import_state(state),
                        Err(e) => tracing::warn!(
                            error = %e,
                            "account_settings maker markout JSON is invalid — starting empty"
                        ),
                    }
                } else if let Some(base) = &live_baseline {
                    self.maker_markout.import_state(base.maker_markout.clone());
                }
                if let Some(raw) = keys.get(crate::service::slow_mm_control::SLOW_MM_CONFIG_SETTING)
                {
                    match serde_json::from_str::<crate::slow_mm::SlowMmPersistedConfig>(raw) {
                        Ok(persisted) => {
                            let clean = persisted.sanitized();
                            self.slow_mm = crate::slow_mm::SlowMmShadowManager::from_persisted(
                                clean,
                                now_ms(),
                            );
                        }
                        Err(e) => tracing::warn!(
                            error = %e,
                            "account_settings slow_mm config JSON is invalid — keeping boot fallback"
                        ),
                    }
                }
                if let Some(raw) = keys.get(crate::service::hedge_config::HEDGE_CONFIG_SETTING) {
                    match serde_json::from_str::<crate::service::HedgeConfig>(raw) {
                        Ok(cfg) => {
                            self.hedge_regime_guard
                                .set_config(cfg.regime_gate_enabled, cfg.regime_cooldown_sec);
                            self.hedge_config = cfg;
                        }
                        Err(e) => tracing::warn!(
                            error = %e,
                            "account_settings hedge config JSON is invalid — keeping boot fallback"
                        ),
                    }
                }
                if let Some(raw) = keys.get(crate::service::extensions::ENABLED_EXTENSIONS_SETTING)
                {
                    match serde_json::from_str::<Vec<String>>(raw) {
                        Ok(list) => {
                            self.persisted_enabled_extensions = list;
                        }
                        Err(e) => tracing::warn!(
                            error = %e,
                            "account_settings enabled extensions JSON is invalid — starting empty"
                        ),
                    }
                }
                self.sync_all_shadow_execution_friction();
            }
            if let Some(raw) = keys.get(SDARE_CONFIG_SETTING) {
                match serde_json::from_str::<crate::risk::adaptive_engine::SdarePersistedConfig>(
                    raw,
                ) {
                    Ok(cfg) => match cfg.validate() {
                        Ok(()) => {
                            self.account_sdare.insert(
                                account_id_owned.clone(),
                                crate::risk::adaptive_engine::AccountSdareState::from_persisted(
                                    cfg,
                                ),
                            );
                            self.sync_default_sdare_mirrors(&account_id_owned);
                        }
                        Err(reason) => tracing::warn!(
                            account = %account_id_owned,
                            reason = %reason,
                            "db overlay: ignoring invalid SDARE config"
                        ),
                    },
                    Err(e) => tracing::warn!(
                        account = %account_id_owned,
                        error = %e,
                        "db overlay: ignoring malformed SDARE config json"
                    ),
                }
            }
            if let Some(raw) = keys.get(TRADING_WINDOWS_SETTING) {
                match serde_json::from_str::<crate::risk::trading_window::AccountTradingWindows>(
                    raw,
                ) {
                    Ok(tw) if tw.validate().is_ok() => {
                        self.config
                            .account_trading_windows
                            .insert(account_id_owned.clone(), tw.clone());
                        if let Some(engine) = self.engine.as_mut() {
                            engine.set_account_trading_windows(&account_id_owned, tw);
                        }
                    }
                    _ => tracing::warn!(
                        account = %account_id,
                        "account_settings risk.trading_windows is invalid JSON or out of bounds — ignored"
                    ),
                }
            }
            if let Some(raw) = keys.get(SIZE_PCT_SETTING) {
                match raw.trim().parse::<Decimal>() {
                    Ok(v) if v >= Decimal::ZERO && v <= Decimal::ONE_HUNDRED => {
                        self.config
                            .account_size_pct
                            .insert(account_id_owned.clone(), v);
                        if let Some(engine) = self.engine.as_mut() {
                            engine.set_account_size_pct(&account_id_owned, v);
                        }
                        if account_id.as_str() == default_id.as_str() {
                            self.config.size_pct = v;
                            if let Some(engine) = self.engine.as_mut() {
                                engine.set_size_pct(v);
                            }
                        }
                    }
                    _ => tracing::warn!(
                        account = %account_id,
                        value = %raw,
                        "account_settings BK_SIZE_PCT is out of [0, 100] or unparseable — boot value stands"
                    ),
                }
            }
            if let Some(raw) = keys.get(MAX_POSITIONS_SETTING) {
                match raw.trim().parse::<usize>() {
                    Ok(n) => {
                        self.config
                            .account_max_positions
                            .insert(account_id_owned.clone(), n);
                        self.config
                            .positions
                            .account_max_positions
                            .insert(account_id_owned.clone(), n);
                        if account_id.as_str() == default_id.as_str() {
                            self.config.positions.max_positions = n;
                        }
                        self.positions.set_config(self.config.positions.clone());
                    }
                    Err(_) => tracing::warn!(
                        account = %account_id,
                        value = %raw,
                        "account_settings positions.max_positions is unparseable — boot value stands"
                    ),
                }
            }
            {
                let mut band_changed = false;
                let mut acct_band_changed = false;
                if let Some(raw) = keys.get(MIN_SHARES_SETTING) {
                    match raw.trim().parse::<Decimal>() {
                        Ok(v) if v >= Decimal::ZERO => {
                            let clamped = v.max(Decimal::from(5));
                            if clamped != v {
                                tracing::warn!(
                                    account = %account_id,
                                    stored = %v,
                                    clamped = %clamped,
                                    "account_settings engine.min_shares < 5 — clamped to Polymarket 5-share floor"
                                );
                            }
                            self.config
                                .account_min_shares
                                .insert(account_id_owned.clone(), clamped);
                            acct_band_changed = true;
                            if account_id.as_str() == default_id.as_str() {
                                self.config.min_shares = clamped;
                                band_changed = true;
                            }
                        }
                        _ => tracing::warn!(
                            account = %account_id,
                            value = %raw,
                            "account_settings engine.min_shares is unparseable — boot value stands"
                        ),
                    }
                }
                if let Some(raw) = keys.get(MAX_SHARES_SETTING) {
                    match raw.trim().parse::<Decimal>() {
                        Ok(v) if v >= Decimal::ZERO => {
                            self.config
                                .account_max_shares
                                .insert(account_id_owned.clone(), v);
                            acct_band_changed = true;
                            if account_id.as_str() == default_id.as_str() {
                                self.config.max_shares = v;
                                band_changed = true;
                            }
                        }
                        _ => tracing::warn!(
                            account = %account_id,
                            value = %raw,
                            "account_settings engine.max_shares is unparseable — boot value stands"
                        ),
                    }
                }
                if acct_band_changed {
                    let (mut acct_min, acct_max) = self.config.share_band_for(&account_id_owned);
                    if acct_max > Decimal::ZERO && acct_min > acct_max {
                        acct_min = acct_max;
                        self.config
                            .account_min_shares
                            .insert(account_id_owned.clone(), acct_min);
                    }
                    if let Some(engine) = self.engine.as_mut() {
                        engine.set_account_share_band(&account_id_owned, acct_min, acct_max);
                    }
                }
                if band_changed {
                    if self.config.max_shares > Decimal::ZERO
                        && self.config.min_shares > self.config.max_shares
                    {
                        self.config.min_shares = self.config.max_shares;
                    }
                    if let Some(engine) = self.engine.as_mut() {
                        engine.set_share_band(self.config.min_shares, self.config.max_shares);
                    }
                }
            }
            if let Some(raw) = keys.get(MAX_POSITIONS_PER_ASSET_SETTING) {
                match raw.trim().parse::<u32>() {
                    Ok(n) if n >= 1 => {
                        self.config
                            .positions
                            .account_max_positions_per_asset
                            .insert(account_id_owned.clone(), n);
                        if account_id.as_str() == default_id.as_str()
                            && self.config.max_positions_per_asset.is_none()
                        {
                            self.config.positions.max_positions_per_asset = n;
                        }
                        self.positions.set_config(self.config.positions.clone());
                    }
                    _ => tracing::warn!(
                        account = %account_id,
                        value = %raw,
                        "account_settings positions.max_positions_per_asset is invalid (< 1 or unparseable) — boot value stands"
                    ),
                }
            }
            if account_id.as_str() == default_id.as_str()
                && let Some(raw) = keys.get(BULKHEAD_ENABLED_SETTING)
            {
                let v = raw.trim().to_ascii_lowercase();
                if matches!(v.as_str(), "true" | "false" | "1" | "0") {
                    self.risk.config_mut().bulkhead.enabled = matches!(v.as_str(), "true" | "1");
                }
            }
            if account_id.as_str() == default_id.as_str()
                && let Some(raw) = keys.get(MAKER_ENTRY_STALE_TTL_MS_SETTING)
            {
                match raw.trim().parse::<i64>() {
                    Ok(v) if (0..=600_000).contains(&v) => {
                        self.config.maker_entry_stale_ttl_ms = v;
                    }
                    _ => tracing::warn!(
                        account = %account_id,
                        value = %raw,
                        "account_settings engine.maker_entry_stale_ttl_ms is invalid — boot value stands"
                    ),
                }
            }
            // Note: BK_SIZE_PCT in SQLite account_settings is authoritative for
            // sizing; stale POLICY_BUDGET_RATIO rows no longer silently downgrade it.
            // Round anchor: only applied to accounts that exist in the book.
            if let Some(raw) = keys.get(ROUND_DURATION_SETTING) {
                let sec: i64 = match raw.trim().parse() {
                    Ok(sec) => sec,
                    Err(_) => {
                        tracing::warn!(
                            account = %account_id,
                            value = %raw,
                            "account_settings round anchor is not an integer — the boot-time                              env value stands for this account"
                        );
                        continue;
                    }
                };
                if !self.config.allowed_round_secs.contains(&sec) {
                    return Err(format!(
                        "refusing to boot: account `{account_id}`'s stored round anchor {sec}s is                          not declared by any market plugin (declared union: {:?}) — fix the                          account_settings row or add the duration to a plugin",
                        self.config.allowed_round_secs
                    ));
                }
                if let Some(acc) = self.accounts.account_mut(&id) {
                    let subscribed = acc.rounds.clone();
                    if !subscribed.is_empty() && !subscribed.contains(&sec) {
                        return Err(format!(
                            "refusing to boot: account `{account_id}`'s stored round anchor {sec}s is                              not in its subscribed round families ({subscribed:?}) — fix the                              account_settings row or the account's ROUNDS"
                        ));
                    }
                }
                // 操作者裁决：per-account 覆盖与进程默认网格分离。default 账户的
                // 覆盖只进 account_round_durations，不改 default_round_duration_sec
                // （gate 合同：effectiveSec 恒为出厂默认 900，perAccount.default=300）。
                self.config
                    .account_round_durations
                    .insert(account_id_owned.clone(), sec);
            }
            // 策略集合：行存在即为真相（显式空数组 = 本账户什么都不跑）。
            if let Some(raw) = keys.get(STRATEGIES_SETTING) {
                match serde_json::from_str::<Vec<String>>(raw) {
                    Ok(set) => {
                        if let Err(e) = self.accounts.set_strategies(&id, set, crate::db::now_ms())
                        {
                            tracing::warn!(
                                account = %account_id,
                                error = %e.message,
                                "account_settings strategies row could not be applied — \
                                 the boot-time env spelling stands for this account"
                            );
                        }
                    }
                    Err(e) => tracing::warn!(
                        account = %account_id,
                        error = %e,
                        "account_settings strategies row is not a JSON array — the boot-time \
                         env spelling stands for this account"
                    ),
                }
            }
            // 订阅币对集合：SQLite 唯一真相源；缺省由启动播种全部 7 个默认币对。
            if let Some(raw) = keys.get(TRADING_ASSETS_SETTING) {
                match serde_json::from_str::<Vec<String>>(raw) {
                    Ok(list) => {
                        let mut normalized: Vec<String> = Vec::with_capacity(list.len());
                        for s in list {
                            let upper = s.trim().to_ascii_uppercase();
                            if !upper.is_empty() && !normalized.contains(&upper) {
                                normalized.push(upper);
                            }
                        }
                        if !normalized.is_empty()
                            && let Err(e) =
                                self.accounts
                                    .set_assets(&id, normalized, crate::db::now_ms())
                        {
                            tracing::warn!(
                                account = %account_id,
                                error = %e.message,
                                "account_settings trading_assets row could not be applied"
                            );
                        }
                    }
                    Err(e) => tracing::warn!(
                        account = %account_id,
                        error = %e,
                        "account_settings trading_assets row is not a JSON array — ignored"
                    ),
                }
            }
            // Per-account runtime operational guardrails (`runtime.*`).
            {
                let mut rt = self
                    .config
                    .account_runtime_settings
                    .get(&account_id_owned)
                    .cloned()
                    .unwrap_or_default();
                let mut any_rt = false;
                if let Some(raw) = keys.get(RUNTIME_MAX_SLIPPAGE_SETTING) {
                    if let Ok(v) = raw.trim().parse::<Decimal>()
                        && v >= Decimal::ZERO
                    {
                        rt.max_slippage_tolerance = Some(v);
                        any_rt = true;
                        if account_id.as_str() == default_id.as_str() {
                            self.config.max_slippage_tolerance = v;
                        }
                    } else {
                        tracing::warn!(account = %account_id, value = %raw, "account_settings runtime.max_slippage_tolerance invalid — ignored");
                    }
                }
                if let Some(raw) = keys.get(RUNTIME_CLOSE_ONLY_SETTING) {
                    match raw.trim().to_ascii_lowercase().as_str() {
                        "1" | "true" | "on" | "yes" => {
                            rt.close_only = Some(true);
                            any_rt = true;
                        }
                        "0" | "false" | "off" | "no" => {
                            rt.close_only = Some(false);
                            any_rt = true;
                        }
                        _ => {
                            tracing::warn!(account = %account_id, value = %raw, "account_settings runtime.close_only invalid — ignored")
                        }
                    }
                }
                if let Some(raw) = keys.get(RUNTIME_ENTRY_MAKER_TIMEOUT_MS_SETTING) {
                    if let Ok(v) = raw.trim().parse::<i64>()
                        && (0..=600_000).contains(&v)
                    {
                        rt.entry_maker_timeout_ms = Some(v);
                        any_rt = true;
                        if account_id.as_str() == default_id.as_str() {
                            self.config.entry_maker_timeout_ms = v;
                        }
                    } else {
                        tracing::warn!(account = %account_id, value = %raw, "account_settings runtime.entry_maker_timeout_ms invalid — ignored");
                    }
                }
                if let Some(raw) = keys.get(RUNTIME_MAX_ORDERBOOK_STALE_MS_SETTING) {
                    if let Ok(v) = raw.trim().parse::<i64>()
                        && (0..=600_000).contains(&v)
                    {
                        rt.max_orderbook_stale_ms = Some(v);
                        any_rt = true;
                        if account_id.as_str() == default_id.as_str() {
                            self.config.max_orderbook_stale_ms = v;
                        }
                    } else {
                        tracing::warn!(account = %account_id, value = %raw, "account_settings runtime.max_orderbook_stale_ms invalid — ignored");
                    }
                }
                if let Some(raw) = keys.get(RUNTIME_RECONCILE_INTERVAL_SECS_SETTING) {
                    if let Ok(v) = raw.trim().parse::<u64>()
                        && v <= 86_400
                    {
                        rt.reconcile_interval_secs = Some(v);
                        any_rt = true;
                        if account_id.as_str() == default_id.as_str() {
                            self.config.reconcile_drift.interval_secs = v;
                        }
                    } else {
                        tracing::warn!(account = %account_id, value = %raw, "account_settings runtime.reconcile_interval_secs invalid — ignored");
                    }
                }
                if let Some(raw) = keys.get(RUNTIME_RECONCILE_DRIFT_PCT_SETTING) {
                    if let Ok(v) = raw.trim().parse::<Decimal>()
                        && v >= Decimal::ZERO
                        && v <= Decimal::ONE
                    {
                        rt.reconcile_drift_pct = Some(v);
                        any_rt = true;
                        if account_id.as_str() == default_id.as_str() {
                            self.config.reconcile_drift.max_drift_pct = v;
                        }
                    } else {
                        tracing::warn!(account = %account_id, value = %raw, "account_settings runtime.reconcile_drift_pct invalid — ignored");
                    }
                }
                if let Some(raw) = keys.get(RUNTIME_RECONCILE_DRIFT_USD_SETTING) {
                    if let Ok(v) = raw.trim().parse::<Decimal>()
                        && v >= Decimal::ZERO
                    {
                        rt.reconcile_drift_usd = Some(v);
                        any_rt = true;
                        if account_id.as_str() == default_id.as_str() {
                            self.config.reconcile_drift.max_drift_usd = v;
                        }
                    } else {
                        tracing::warn!(account = %account_id, value = %raw, "account_settings runtime.reconcile_drift_usd invalid — ignored");
                    }
                }
                if any_rt {
                    self.config
                        .account_runtime_settings
                        .insert(account_id_owned.clone(), rt);
                }
            }
        }
        // Seed the canonical 7-pair default (`BTC..HYPE`) into SQLite for any
        // account that has no persisted non-empty `trading_assets` row yet.
        // Never reads legacy CLI/env `config.assets`, and never overwrites an
        // existing operator selection.
        let accounts_needing_default_assets: Vec<blitzkrieg_market_api::AccountId> = self
            .accounts
            .account_list()
            .into_iter()
            .filter(|acc| acc.assets.is_empty())
            .map(|acc| acc.id.clone())
            .collect();
        if !accounts_needing_default_assets.is_empty() {
            let defaults = crate::risk::account_store::default_trading_assets();
            let rendered = serde_json::to_string(&defaults)
                .map_err(|e| format!("failed to serialize default trading_assets JSON: {e}"))?;
            let now = crate::db::now_ms();
            for acc_id in accounts_needing_default_assets {
                if let Some(store) = self.store.as_deref() {
                    store
                        .put_setting(
                            crate::store::AccountScope::new(&acc_id),
                            TRADING_ASSETS_SETTING,
                            Some(&rendered),
                        )
                        .map_err(|e| {
                            format!(
                                "account_settings default trading_assets seed failed for `{acc_id}`: {e}"
                            )
                        })?;
                }
                if let Err(e) = self.accounts.set_assets(&acc_id, defaults.clone(), now) {
                    tracing::warn!(
                        account = %acc_id,
                        error = %e.message,
                        "default trading_assets could not be applied in memory"
                    );
                } else {
                    tracing::info!(
                        target: "risk",
                        account = %acc_id,
                        assets = ?defaults,
                        "seeded default 7-pair trading_assets into SQLite"
                    );
                }
            }
        }
        // Align SpotPanicGuard's process-level auto-route flag with persisted
        // per-account `strategy.auto_route` rows so disabling auto-route
        // survives process restarts without stale `true` defaults.
        let any_auto_route_on = self.accounts.account_list().into_iter().any(|acc| {
            settings
                .get(acc.id.as_str())
                .and_then(|m| m.get(crate::risk::account_store::AUTO_ROUTE_SETTING))
                .map(|v| {
                    matches!(
                        v.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "on" | "yes"
                    )
                })
                .unwrap_or(true)
        });
        self.spot_panic_guard.set_auto_route(any_auto_route_on);
        Ok(())
    }

    /// Read one account's effective runtime operational guardrails
    /// (SQLite `account_settings` override > cold-boot `.env`/default).
    pub fn account_runtime_settings_view(
        &self,
        account_id: &str,
    ) -> crate::schema::AccountRuntimeSettingsView {
        let drift = self.config.effective_reconcile_drift(account_id);
        crate::schema::AccountRuntimeSettingsView {
            account_id: account_id.to_string(),
            max_slippage_tolerance: self.config.effective_max_slippage_tolerance(account_id),
            close_only: self.config.effective_close_only(account_id),
            entry_maker_timeout_ms: self.config.effective_entry_maker_timeout_ms(account_id),
            max_orderbook_stale_ms: self.config.effective_max_orderbook_stale_ms(account_id),
            reconcile_interval_secs: drift.interval_secs,
            reconcile_drift_pct: drift.max_drift_pct,
            reconcile_drift_usd: drift.max_drift_usd,
            persisted: self.store.is_some(),
        }
    }

    /// Validate, persist (`account_settings` `runtime.*` rows), and hot-apply
    /// per-account runtime operational guardrails without restart.
    pub fn set_account_runtime_settings_persisting(
        &mut self,
        account_id: &str,
        params: &crate::schema::AccountRuntimeSettingsSetParams,
        actor: &str,
        at_ms: i64,
    ) -> CoreResult<crate::schema::AccountRuntimeSettingsSetResult> {
        use crate::risk::account_store::{
            RUNTIME_CLOSE_ONLY_SETTING, RUNTIME_ENTRY_MAKER_TIMEOUT_MS_SETTING,
            RUNTIME_MAX_ORDERBOOK_STALE_MS_SETTING, RUNTIME_MAX_SLIPPAGE_SETTING,
            RUNTIME_RECONCILE_DRIFT_PCT_SETTING, RUNTIME_RECONCILE_DRIFT_USD_SETTING,
            RUNTIME_RECONCILE_INTERVAL_SECS_SETTING,
        };
        let id = blitzkrieg_market_api::AccountId::from(account_id);
        self.accounts.require(&id)?;

        if params.max_slippage_tolerance.is_none()
            && params.close_only.is_none()
            && params.entry_maker_timeout_ms.is_none()
            && params.max_orderbook_stale_ms.is_none()
            && params.reconcile_interval_secs.is_none()
            && params.reconcile_drift_pct.is_none()
            && params.reconcile_drift_usd.is_none()
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                "account.runtime_settings.set requires at least one setting field",
            ));
        }

        if let Some(v) = params.max_slippage_tolerance
            && (v < Decimal::ZERO || v > Decimal::ONE)
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("maxSlippageTolerance must be in [0, 1], got {v}"),
            ));
        }
        if let Some(v) = params.entry_maker_timeout_ms
            && !(0..=600_000).contains(&v)
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("entryMakerTimeoutMs must be in [0, 600000], got {v}"),
            ));
        }
        if let Some(v) = params.max_orderbook_stale_ms
            && !(0..=600_000).contains(&v)
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("maxOrderbookStaleMs must be in [0, 600000], got {v}"),
            ));
        }
        if let Some(v) = params.reconcile_interval_secs
            && v > 86_400
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("reconcileIntervalSecs must be in [0, 86400], got {v}"),
            ));
        }
        if let Some(v) = params.reconcile_drift_pct
            && (v < Decimal::ZERO || v > Decimal::ONE)
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("reconcileDriftPct must be in [0, 1], got {v}"),
            ));
        }
        if let Some(v) = params.reconcile_drift_usd
            && v < Decimal::ZERO
        {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("reconcileDriftUsd must be >= 0, got {v}"),
            ));
        }

        let mut persisted = false;
        if let Some(store) = self.store.as_deref() {
            let scope = crate::store::AccountScope::new(&id);
            let mut put = |key: &str, val: String| -> CoreResult<()> {
                let out = store.put_setting(scope, key, Some(&val)).map_err(|e| {
                    CoreError::new(
                        CoreErrorCode::Internal,
                        format!("account.runtime_settings.set: store write `{key}` failed ({e})"),
                    )
                })?;
                if matches!(out, crate::store::WriteOutcome::Persisted) {
                    persisted = true;
                }
                Ok(())
            };
            if let Some(v) = params.max_slippage_tolerance {
                put(RUNTIME_MAX_SLIPPAGE_SETTING, v.to_string())?;
            }
            if let Some(v) = params.close_only {
                put(
                    RUNTIME_CLOSE_ONLY_SETTING,
                    if v { "1" } else { "0" }.to_string(),
                )?;
            }
            if let Some(v) = params.entry_maker_timeout_ms {
                put(RUNTIME_ENTRY_MAKER_TIMEOUT_MS_SETTING, v.to_string())?;
            }
            if let Some(v) = params.max_orderbook_stale_ms {
                put(RUNTIME_MAX_ORDERBOOK_STALE_MS_SETTING, v.to_string())?;
            }
            if let Some(v) = params.reconcile_interval_secs {
                put(RUNTIME_RECONCILE_INTERVAL_SECS_SETTING, v.to_string())?;
            }
            if let Some(v) = params.reconcile_drift_pct {
                put(RUNTIME_RECONCILE_DRIFT_PCT_SETTING, v.to_string())?;
            }
            if let Some(v) = params.reconcile_drift_usd {
                put(RUNTIME_RECONCILE_DRIFT_USD_SETTING, v.to_string())?;
            }
        }

        let entry = self
            .config
            .account_runtime_settings
            .entry(account_id.to_string())
            .or_default();
        let default_id = crate::model::default_account_id();
        let is_default = account_id == default_id.as_str();
        if let Some(v) = params.max_slippage_tolerance {
            entry.max_slippage_tolerance = Some(v);
            if is_default {
                self.config.max_slippage_tolerance = v;
            }
        }
        if let Some(v) = params.close_only {
            entry.close_only = Some(v);
        }
        if let Some(v) = params.entry_maker_timeout_ms {
            entry.entry_maker_timeout_ms = Some(v);
            if is_default {
                self.config.entry_maker_timeout_ms = v;
            }
        }
        if let Some(v) = params.max_orderbook_stale_ms {
            entry.max_orderbook_stale_ms = Some(v);
            if is_default {
                self.config.max_orderbook_stale_ms = v;
            }
        }
        if let Some(v) = params.reconcile_interval_secs {
            entry.reconcile_interval_secs = Some(v);
            if is_default {
                self.config.reconcile_drift.interval_secs = v;
            }
        }
        if let Some(v) = params.reconcile_drift_pct {
            entry.reconcile_drift_pct = Some(v);
            if is_default {
                self.config.reconcile_drift.max_drift_pct = v;
            }
        }
        if let Some(v) = params.reconcile_drift_usd {
            entry.reconcile_drift_usd = Some(v);
            if is_default {
                self.config.reconcile_drift.max_drift_usd = v;
            }
        }

        tracing::info!(
            target: "risk",
            account = %account_id,
            actor = %actor,
            persisted,
            reason = params.reason.as_deref().unwrap_or(""),
            "account runtime settings updated"
        );

        Ok(crate::schema::AccountRuntimeSettingsSetResult {
            settings: self.account_runtime_settings_view(account_id),
            persisted,
            at_ms,
            actor: actor.to_string(),
            reason: params.reason.clone(),
            note: crate::schema::ACCOUNT_RUNTIME_SETTINGS_SET_NOTE,
        })
    }

    /// True when a durable per-account store is open. `false` = env fallback.
    pub fn account_risk_db_open(&self) -> bool {
        self.account_risk_db.is_some()
    }

    /// The open durable store handle (`None` = no store on this core). The
    /// session boot uses it for the credential-row injection.
    pub fn account_risk_db_handle(&self) -> Option<crate::risk::account_store::AccountRiskDb> {
        self.account_risk_db.clone()
    }

    /// issue #1199 R2: whether the OPEN database carries no data at all —
    /// zero `account_risk` rows AND no `import_v1` marker. Only meaningful
    /// with a store open (an env-fallback core answers `false`: there is no
    /// database to be empty). A read error answers `false` as well — the
    /// probe must never turn a diagnostic into a boot failure, and the WARN
    /// it feeds is a diagnostic.
    pub fn account_risk_db_is_empty(&self) -> bool {
        self.account_risk_db
            .as_ref()
            .and_then(|db| db.db().is_empty().ok())
            .unwrap_or(false)
    }

    /// issue #1199 (the env watcher asymmetry): whether the env-file watcher
    /// may re-derive the cockpit working copies from `.env`. The DB is the
    /// cockpit carrier when one is open — a file re-derive would clobber the
    /// DB-sourced working copies with the file's stale `BK_*` / `BK_EXIT_*`
    /// keys on ANY unrelated `.env` write (an account toggle, a credential
    /// save). The re-derive is the env-carrier backend's freshness mechanism
    /// only; with the DB open the panel write path (the store seam) is the
    /// way in, and env is read-only at runtime (issue #1199 ruling).
    pub(crate) fn cockpit_env_rederive_allowed(&self) -> bool {
        self.account_risk_db.is_none()
    }

    /// issue #1189: `budget_ratio = 1` lets the execution policy size an order
    /// at 100% of the account's available balance, while
    /// `BK_MAX_ORDER_NOTIONAL_PCT < 100` refuses any single order above that
    /// share of equity. The two are individually legal and jointly a guaranteed
    /// per-order refusal at the exact size the policy asked for, so the save
    /// path names the conflict instead of letting the operator discover it as
    /// a rejected order.
    pub(crate) fn warn_if_budget_ratio_conflicts(&self, account_id: &str) {
        let Some(policy) = self.execution_policy.as_ref() else {
            return;
        };
        let ratio = policy.section_for(account_id).budget_ratio;
        let pct = self.risk.config().max_order_notional_pct;
        if ratio == Decimal::ONE && pct < Decimal::from(100) {
            tracing::warn!(
                target: "risk",
                account = %account_id,
                budget_ratio = %ratio,
                max_order_notional_pct = %pct,
                "budget_ratio=1.0 conflicts with max_order_notional_pct<100: the policy will size an \
                 order at 100% of available balance, then the per-order equity cap will refuse it. \
                 Raise BK_MAX_ORDER_NOTIONAL_PCT to 100 or lower the account's budget_ratio."
            );
        }
    }
}
