//! `StoreApi` trait implementation for [`SqliteStore`].

use super::*;

impl crate::store::StoreApi for SqliteStore {
    fn account_writes_enabled(&self) -> bool {
        // The DB is always live here (the open is the constructor); account
        // writes are accepted.
        true
    }

    fn save_account_venue(&self, account_id: &str, venue: &str) -> Result<(), CoreError> {
        self.ensure_account(account_id, None)?;
        self.risk
            .db()
            .with_connection(|conn| {
                conn.execute(
                    "UPDATE accounts SET venue = ?2, updated_at_ms = ?3 WHERE id = ?1",
                    rusqlite::params![account_id, venue, crate::db::now_ms()],
                )
            })
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("account venue write failed: {e}"),
                )
            })?;
        Ok(())
    }

    fn save_account_create(
        &self,
        account_id: &str,
        name: Option<&str>,
        venue: Option<&str>,
        credential_keys: &CredentialKeys,
    ) -> Result<(), CoreError> {
        self.ensure_account(account_id, name)?;
        let venue = venue.unwrap_or("");
        if !venue.is_empty() {
            self.save_account_venue(account_id, venue)?;
        }
        // The credential ENV VAR NAMES ride the account row's credential
        // table (values belong to the credentials domain, never here).
        self.risk
            .db()
            .with_connection(|conn| {
                conn.execute(
                    "INSERT INTO account_credentials
                            (account_id, api_key_env, secret_env, passphrase_env,
                             private_key_env, encryption_key_env, updated_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                         ON CONFLICT(account_id) DO UPDATE SET
                            api_key_env = excluded.api_key_env,
                            secret_env = excluded.secret_env,
                            passphrase_env = excluded.passphrase_env,
                            private_key_env = excluded.private_key_env,
                            encryption_key_env = excluded.encryption_key_env,
                            updated_at_ms = excluded.updated_at_ms",
                    rusqlite::params![
                        account_id,
                        credential_keys.api_key_env,
                        credential_keys.secret_env,
                        credential_keys.passphrase_env,
                        credential_keys.private_key_env,
                        Option::<&str>::None,
                        crate::db::now_ms(),
                    ],
                )
            })
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("account credentials names write failed: {e}"),
                )
            })?;
        Ok(())
    }

    fn remove_account(&self, account_id: &str) -> Result<(), CoreError> {
        // The FK cascades sweep every child row (risk / exit / settings /
        // strategies / credentials) in the same statement.
        let removed = self
            .risk
            .db()
            .with_connection(|conn| {
                conn.execute("DELETE FROM accounts WHERE id = ?1", [account_id])
            })
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("account remove failed: {e}"),
                )
            })?;
        if removed == 0 {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!("the store names no account `{account_id}`"),
            ));
        }
        // 写删除墓碑：boot 时 .env 补账不得把已删除的账户复活。
        // 墓碑与 accounts 表在同一 SQLite 文件，单写入口，不跨库。
        self.risk
            .save_kernel_meta(
                &format!("removed_account.{}", account_id),
                &crate::db::now_ms().to_string(),
            )
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("account remove tombstone write failed: {e}"),
                )
            })?;
        Ok(())
    }

    fn save_account_trading(&self, account_id: &str, enabled: bool) -> Result<(), CoreError> {
        self.ensure_account(account_id, None)?;
        self.risk
            .db()
            .with_connection(|conn| {
                conn.execute(
                    "UPDATE accounts SET trading_enabled = ?2, updated_at_ms = ?3 WHERE id = ?1",
                    rusqlite::params![account_id, enabled as i64, crate::db::now_ms()],
                )
            })
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("account trading write failed: {e}"),
                )
            })?;
        Ok(())
    }

    fn save_account_status(
        &self,
        account_id: &str,
        status: &AccountStatus,
    ) -> Result<(), CoreError> {
        self.ensure_account(account_id, None)?;
        self.risk
            .db()
            .with_connection(|conn| {
                conn.execute(
                    "UPDATE accounts SET status = ?2, updated_at_ms = ?3 WHERE id = ?1",
                    rusqlite::params![account_id, status.to_string(), crate::db::now_ms()],
                )
            })
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("account status write failed: {e}"),
                )
            })?;
        Ok(())
    }

    fn save_account_active(&self, account_id: &str) -> Result<(), CoreError> {
        // ONE write: Active status AND trading-on are both carried by the
        // same row (no half-state is expressible — the pre-seam two-removal
        // window cannot exist here at all).
        self.ensure_account(account_id, None)?;
        self.risk
            .db()
            .with_connection(|conn| {
                conn.execute(
                    "UPDATE accounts SET status = 'active', trading_enabled = 1,
                            updated_at_ms = ?2
                     WHERE id = ?1",
                    rusqlite::params![account_id, crate::db::now_ms()],
                )
            })
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("account unfreeze write failed: {e}"),
                )
            })?;
        Ok(())
    }

    fn save_display_account(&self, account_id: &str) -> Result<(), CoreError> {
        // The display pointer is pure presentation — a kernel_meta cell, not
        // an accounting axis (the same split the env grammar spells with
        // ACCOUNT_DISPLAY).
        self.risk
            .db()
            .with_connection(|conn| {
                crate::db::kernel_meta_set(conn, crate::db::META_DISPLAY_ACCOUNT, account_id)
            })
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("display account write failed: {e}"),
                )
            })?;
        Ok(())
    }

    fn save_account_strategies(
        &self,
        account_id: &str,
        strategies: &[String],
    ) -> Result<(), CoreError> {
        self.ensure_account(account_id, None)?;
        self.risk
            .db()
            .with_connection(|conn| {
                // Sweep-then-write: the enablement set is the row set; an
                // empty list clears every assignment (absence = no
                // restriction, the env grammar's spelling).
                conn.execute(
                    "DELETE FROM strategy_assignments WHERE account_id = ?1",
                    [account_id],
                )?;
                for strategy in strategies {
                    conn.execute(
                        "INSERT INTO strategy_assignments
                                (account_id, strategy, enabled, updated_at_ms)
                             VALUES (?1, ?2, 1, ?3)
                             ON CONFLICT(account_id, strategy) DO UPDATE SET
                                enabled = excluded.enabled,
                                updated_at_ms = excluded.updated_at_ms",
                        rusqlite::params![account_id, strategy, crate::db::now_ms()],
                    )?;
                }
                Ok::<(), rusqlite::Error>(())
            })
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("account strategies write failed: {e}"),
                )
            })?;
        Ok(())
    }

    fn save_account_rounds(&self, account_id: &str, rounds: &[i64]) -> Result<(), CoreError> {
        self.ensure_account(account_id, None)?;
        let rounds_json = serde_json::to_string(rounds).unwrap_or_else(|_| "[]".to_string());
        self.risk
            .db()
            .with_connection(|conn| {
                conn.execute(
                    "UPDATE accounts SET rounds_json = ?2, updated_at_ms = ?3 WHERE id = ?1",
                    rusqlite::params![account_id, rounds_json, crate::db::now_ms()],
                )
            })
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("account rounds write failed: {e}"),
                )
            })?;
        Ok(())
    }

    fn save_account_opening_equity(
        &self,
        account_id: &str,
        equity: Decimal,
        at_ms: i64,
    ) -> Result<(), CoreError> {
        if equity <= Decimal::ZERO {
            return Ok(());
        }
        self.ensure_account(account_id, None)?;
        // Write-once for positive principals; allow repairing an unanchored
        // NULL or non-positive ("0") opening_equity row so deposited principal
        // is never miscounted as phantom profit.
        self.risk
            .db()
            .with_connection(|conn| {
                conn.execute(
                    "UPDATE accounts SET opening_equity = ?2, updated_at_ms = ?3
                     WHERE id = ?1 AND (opening_equity IS NULL OR CAST(opening_equity AS REAL) <= 0)",
                    rusqlite::params![account_id, equity.to_string(), at_ms],
                )
            })
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("account opening equity write failed: {e}"),
                )
            })?;
        Ok(())
    }

    /// #77 / DRE-12: mirror the open-position book into SQLite — one
    /// `positions` row per open position, upserted on the official
    /// `(account_id, position_id)` key, all in one transaction. The table
    /// uses the official `db/schema.rs` columns (`account_id`, `position_id`,
    /// `payload_json`, `open`, `updated_at_ms`); this writer must never
    /// create a competing `id` / `payload` table. `CREATE TABLE IF NOT
    /// EXISTS` with those official columns is idempotent: v2 dropped the
    /// table, and a leftover official table (production) is left alone.
    /// Rows that were open but are no longer in the book are marked
    /// `open = 0`; history is never deleted. The byte-identical JSONL write
    /// in [`crate::service::persistence::persist_positions`] stays; this
    /// write is the additional StoreApi landing. A failure comes back as
    /// `Err` at the call site, which logs it and keeps the round running —
    /// the in-memory book stays the source of truth either way.
    fn save_positions(&self, positions: &[OpenPosition]) -> Result<bool, CoreError> {
        let payloads: Vec<(String, String, String)> = positions
            .iter()
            .map(|p| {
                serde_json::to_string(p)
                    .map(|payload| (p.account_id.as_str().to_owned(), p.id.clone(), payload))
            })
            .collect::<Result<Vec<_>, serde_json::Error>>()
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("save_positions: serialize failed ({e})"),
                )
            })?;
        let now_ms = crate::db::now_ms();
        let mut conn = self.risk.db().lock();
        // Official schema only. Never create a conflicting (id, payload) table.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS positions (
              account_id    TEXT NOT NULL,
              position_id   TEXT NOT NULL,
              payload_json  TEXT NOT NULL,
              open          INTEGER NOT NULL,
              updated_at_ms INTEGER NOT NULL,
              PRIMARY KEY (account_id, position_id)
            );
            CREATE INDEX IF NOT EXISTS idx_positions_account ON positions(account_id, open);",
        )
        .map_err(|e| {
            CoreError::new(
                CoreErrorCode::Internal,
                format!("save_positions: table ensure failed ({e})"),
            )
        })?;
        let tx = conn.transaction().map_err(|e| {
            CoreError::new(
                CoreErrorCode::Internal,
                format!("save_positions: transaction begin failed ({e})"),
            )
        })?;
        // Close vanished book rows first, then upsert the current open set,
        // so a still-open id is marked closed and reopened in the same
        // transaction. An empty book just closes every open row.
        tx.execute(
            "UPDATE positions SET open = 0, updated_at_ms = ?1 WHERE open != 0",
            rusqlite::params![now_ms],
        )
        .map_err(|e| {
            CoreError::new(
                CoreErrorCode::Internal,
                format!("save_positions: close-mark failed ({e})"),
            )
        })?;
        for (account_id, position_id, payload) in &payloads {
            tx.execute(
                "INSERT INTO positions
                        (account_id, position_id, payload_json, open, updated_at_ms)
                     VALUES (?1, ?2, ?3, 1, ?4)
                     ON CONFLICT(account_id, position_id) DO UPDATE SET
                        payload_json = excluded.payload_json,
                        open = 1,
                        updated_at_ms = excluded.updated_at_ms",
                rusqlite::params![account_id, position_id, payload, now_ms],
            )
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("save_positions: upsert failed ({e})"),
                )
            })?;
        }
        tx.commit().map_err(|e| {
            CoreError::new(
                CoreErrorCode::Internal,
                format!("save_positions: commit failed ({e})"),
            )
        })?;
        Ok(true)
    }

    fn save_risk_bounds(
        &self,
        account_id: Option<&str>,
        fields: &FieldChanges,
    ) -> Result<bool, CoreError> {
        let target = account_id
            .map(str::to_string)
            .unwrap_or_else(|| crate::model::default_account_id().as_str().to_string());
        let row = self.merge_risk_fields(&target, fields).map_err(|e| {
            CoreError::new(
                CoreErrorCode::Internal,
                format!("the account_risk store read failed ({e})"),
            )
        })?;
        self.risk.save_risk(&target, &row).map_err(|e| {
            CoreError::new(
                CoreErrorCode::Internal,
                format!("the account_risk store write failed ({e})"),
            )
        })?;
        Ok(true)
    }

    fn save_exit(
        &self,
        account_id: Option<&str>,
        fields: &FieldChanges,
    ) -> Result<bool, CoreError> {
        let target = account_id
            .map(str::to_string)
            .unwrap_or_else(|| crate::model::default_account_id().as_str().to_string());
        let exit = self.merge_exit_fields(&target, fields).map_err(|e| {
            CoreError::new(
                CoreErrorCode::Internal,
                format!("the account_exit_policy store read failed ({e})"),
            )
        })?;
        self.risk.save_exit(&target, &exit).map_err(|e| {
            CoreError::new(
                CoreErrorCode::Internal,
                format!("the account_exit_policy store write failed ({e})"),
            )
        })?;
        Ok(true)
    }

    fn save_arb_config(&self, cfg: &CrossVenueArbConfig) -> Result<(), CoreError> {
        let pairs_json = serde_json::to_string(&cfg.pairs).unwrap_or_else(|_| "[]".to_string());
        self.risk
            .db()
            .with_connection(|conn| {
                // Idempotent upgrade for existing DBs created before round_duration_sec existed.
                let _ = conn.execute(
                    "ALTER TABLE arb_pairs ADD COLUMN round_duration_sec INTEGER",
                    [],
                );
                conn.execute(
                    "INSERT INTO arb_pairs
                            (id, leg_a_venue, leg_a_account, leg_b_venue, leg_b_account,
                             pairs_json, round_duration_sec, updated_at_ms)
                     VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(id) DO UPDATE SET
                        leg_a_venue = excluded.leg_a_venue,
                        leg_a_account = excluded.leg_a_account,
                        leg_b_venue = excluded.leg_b_venue,
                        leg_b_account = excluded.leg_b_account,
                        pairs_json = excluded.pairs_json,
                        round_duration_sec = excluded.round_duration_sec,
                        updated_at_ms = excluded.updated_at_ms",
                    rusqlite::params![
                        cfg.leg_a_venue,
                        cfg.leg_a_account,
                        cfg.leg_b_venue,
                        cfg.leg_b_account,
                        pairs_json,
                        cfg.round_duration_sec,
                        crate::db::now_ms(),
                    ],
                )
            })
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("arb config write failed: {e}"),
                )
            })?;
        Ok(())
    }

    fn clear_arb_config(&self) -> Result<(), CoreError> {
        self.risk
            .db()
            .with_connection(|conn| conn.execute("DELETE FROM arb_pairs WHERE id = 1", []))
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("arb config clear failed: {e}"),
                )
            })?;
        Ok(())
    }

    fn load_arb_config(&self) -> Result<Option<crate::account::CrossVenueArbConfig>, CoreError> {
        self.risk
            .db()
            .with_connection(|conn| {
                let _ = conn.execute(
                    "ALTER TABLE arb_pairs ADD COLUMN round_duration_sec INTEGER",
                    [],
                );
                let mut stmt = conn
                    .prepare(
                        "SELECT leg_a_venue, leg_a_account, leg_b_venue, leg_b_account, \
                                pairs_json, round_duration_sec \
                         FROM arb_pairs WHERE id = 1",
                    )
                    .map_err(|e| CoreError::new(CoreErrorCode::Internal, format!("{e}")))?;
                let row = stmt.query_row([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ))
                });
                match row {
                    Ok((
                        leg_a_venue,
                        leg_a_account,
                        leg_b_venue,
                        leg_b_account,
                        pairs_json,
                        round_duration_sec,
                    )) => {
                        let pairs: Vec<String> = match pairs_json.as_deref() {
                            None => Vec::new(),
                            Some(raw) => match serde_json::from_str(raw) {
                                Ok(pairs) => pairs,
                                Err(e) => {
                                    tracing::warn!(
                                        "arb_pairs row id=1 holds malformed pairs_json — the \
                                         pairs list is ignored (row corruption, NOT the legal \
                                         unconfigured NULL): {e}"
                                    );
                                    Vec::new()
                                }
                            },
                        };
                        Ok(Some(crate::account::CrossVenueArbConfig {
                            leg_a_venue,
                            leg_a_account,
                            leg_b_venue,
                            leg_b_account,
                            pairs,
                            round_duration_sec: round_duration_sec.filter(|d| *d > 0),
                        }))
                    }
                    Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                    Err(e) => Err(CoreError::new(
                        CoreErrorCode::Internal,
                        format!("arb config read failed: {e}"),
                    )),
                }
            })
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("arb config read failed: {e}"),
                )
            })
    }

    fn save_policy_section(
        &self,
        account_id: &str,
        state: &BTreeMap<String, Option<String>>,
    ) -> Result<(), String> {
        // The section's whole footprint, spelled by the env grammar the
        // importer and the policy loader share (the key set is the contract;
        // a `None` value is the sweep — key gone = inherit the globals).
        // 操作者裁决 2026-11-14：reset（footprint 全 None）继承原 EnvStore 的
        // 段存在性探针——`account_settings` 里没有任何 POLICY_ 行 = 没有可
        // 撤销的段，按名如实拒绝（未知 id 不许静默 ok，也不许 ensure 出一行）。
        let is_reset = state.values().all(|v| v.is_none());
        if is_reset {
            let has_section = self
                .risk
                .load_settings()
                .map_err(|e| format!("policy section probe failed: {e}"))?
                .get(account_id)
                .map(|keys| keys.keys().any(|k| k.starts_with("POLICY_")))
                .unwrap_or(false);
            if !has_section {
                return Err(format!(
                    "execution policy reset: no policy section exists for `{account_id}`"
                ));
            }
        } else {
            self.ensure_account(account_id, None)
                .map_err(|e| e.message)?;
        }
        let rows: Vec<(&str, Option<&str>)> = state
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_deref()))
            .collect();
        self.write_settings(account_id, &rows)
            .map_err(|e| e.message)
    }

    fn save_account_round_duration(
        &self,
        account_id: &str,
        seconds: Option<i64>,
    ) -> Result<(), CoreError> {
        self.ensure_account(account_id, None)?;
        match seconds {
            Some(sec) => self.write_settings(
                account_id,
                &[(ROUND_DURATION_SETTING, Some(sec.to_string().as_str()))],
            ),
            None => self.write_settings(account_id, &[(ROUND_DURATION_SETTING, None)]),
        }
    }

    /// [`StoreApi::put_setting`]: `Some(value)` upserts into `account_settings`;
    /// `None` sweeps the key (key gone → inherit the globals). The account
    /// arrives typed via `AccountScope` — never written onto a guessed id
    /// (#1221/#1223 bug class). A backend failure is carried verbatim, never
    /// silently degraded.
    fn put_setting(
        &self,
        scope: AccountScope<'_>,
        key: &str,
        value: Option<&str>,
    ) -> Result<WriteOutcome, CoreError> {
        self.ensure_account(scope.account.as_str(), None)?;
        self.write_settings(scope.account.as_str(), &[(key, value)])?;
        Ok(WriteOutcome::Persisted)
    }

    fn save_credentials(
        &self,
        vars: &BTreeMap<String, String>,
        reset_keys: &[&str],
    ) -> Result<(), CoreError> {
        // 操作者裁决 2026-11-14（#1199 第六轮）：凭证的家是数据库——每个值
        // AES-256-GCM 封装后落 `kernel_meta.credential.<VAR>`（nonce ||
        // ciphertext || tag，base64）。`.env` 对内核只读；明文值除了加密
        // 行之外不落任何盘上位置。reset 分支按 plugin 声明表删行。
        if !vars.is_empty() {
            let manager = self.credentials.as_ref().ok_or_else(|| {
                CoreError::new(
                    CoreErrorCode::NotAuthenticated,
                    "market.credentials.set: no credential master key — set BLITZKRIEG_DB_KEY \
                     (base64 of 32 random bytes) and restart; nothing was written",
                )
            })?;
            for (name, value) in vars {
                let blob = manager.encrypt(value.as_bytes()).map_err(|e| {
                    CoreError::new(
                        CoreErrorCode::NotAuthenticated,
                        format!("market.credentials.set: encrypt failed ({})", e.message),
                    )
                })?;
                let b64 = crate::db::credentials::encode_blob(&blob);
                self.risk
                    .save_kernel_meta(
                        &format!(
                            "{}{name}",
                            crate::risk::account_store::CREDENTIAL_META_PREFIX
                        ),
                        &b64,
                    )
                    .map_err(|e| {
                        CoreError::new(
                            CoreErrorCode::Internal,
                            format!("market.credentials.set: SQLite write failed: {e}"),
                        )
                    })?;
            }
        }
        for name in reset_keys {
            self.risk
                .delete_kernel_meta(&format!(
                    "{}{name}",
                    crate::risk::account_store::CREDENTIAL_META_PREFIX
                ))
                .map_err(|e| {
                    CoreError::new(
                        CoreErrorCode::Internal,
                        format!("market.credentials.set: SQLite delete failed: {e}"),
                    )
                })?;
        }
        Ok(())
    }

    fn save_account_credentials(
        &self,
        account_id: &str,
        vars: &BTreeMap<String, String>,
        reset_keys: &[&str],
    ) -> Result<(), CoreError> {
        let prefix = format!(
            "{}{account_id}.",
            crate::risk::account_store::ACCOUNT_CREDENTIAL_META_PREFIX
        );
        if !vars.is_empty() {
            let manager = self.credentials.as_ref().ok_or_else(|| {
                CoreError::new(
                    CoreErrorCode::NotAuthenticated,
                    "market.credentials.set: no credential master key — set BLITZKRIEG_DB_KEY \
                     (base64 of 32 random bytes) and restart; nothing was written",
                )
            })?;
            for (name, value) in vars {
                let blob = manager.encrypt(value.as_bytes()).map_err(|e| {
                    CoreError::new(
                        CoreErrorCode::NotAuthenticated,
                        format!("market.credentials.set: encrypt failed ({})", e.message),
                    )
                })?;
                let b64 = crate::db::credentials::encode_blob(&blob);
                self.risk
                    .save_kernel_meta(&format!("{prefix}{name}"), &b64)
                    .map_err(|e| {
                        CoreError::new(
                            CoreErrorCode::Internal,
                            format!("market.credentials.set: SQLite write failed: {e}"),
                        )
                    })?;
            }
        }
        for name in reset_keys {
            self.risk
                .delete_kernel_meta(&format!("{prefix}{name}"))
                .map_err(|e| {
                    CoreError::new(
                        CoreErrorCode::Internal,
                        format!("market.credentials.set: SQLite delete failed: {e}"),
                    )
                })?;
        }
        Ok(())
    }

    fn delete_account_credentials(&self, account_id: &str) -> Result<(), CoreError> {
        let prefix = format!(
            "{}{account_id}.",
            crate::risk::account_store::ACCOUNT_CREDENTIAL_META_PREFIX
        );
        let rows = self.risk.load_kernel_meta_by_prefix(&prefix).map_err(|e| {
            CoreError::new(CoreErrorCode::Internal, format!("SQLite read failed: {e}"))
        })?;
        for (meta_key, _) in rows {
            self.risk.delete_kernel_meta(&meta_key).map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("SQLite delete failed for account credential: {e}"),
                )
            })?;
        }
        Ok(())
    }

    fn load_account_credentials(
        &self,
        account_id: &str,
    ) -> Result<BTreeMap<String, String>, CoreError> {
        use base64::Engine as _;
        let prefix = format!(
            "{}{account_id}.",
            crate::risk::account_store::ACCOUNT_CREDENTIAL_META_PREFIX
        );
        let rows = self.risk.load_kernel_meta_by_prefix(&prefix).map_err(|e| {
            CoreError::new(CoreErrorCode::Internal, format!("SQLite read failed: {e}"))
        })?;
        if rows.is_empty() {
            return Ok(BTreeMap::new());
        }
        let manager = self.credentials.as_ref().ok_or_else(|| {
            CoreError::new(
                CoreErrorCode::NotAuthenticated,
                "cannot decrypt per-account credentials: BLITZKRIEG_DB_KEY is not set",
            )
        })?;
        let mut out = BTreeMap::new();
        for (meta_key, b64) in rows {
            let Some(name) = meta_key.strip_prefix(&prefix) else {
                continue;
            };
            let blob = base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .map_err(|_| {
                    CoreError::new(
                        CoreErrorCode::Internal,
                        format!("corrupt base64 in per-account credential row {name}"),
                    )
                })?;
            let plain = manager.decrypt(&blob)?;
            let value = String::from_utf8(plain).map_err(|_| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("non-UTF-8 per-account credential row {name}"),
                )
            })?;
            if !value.trim().is_empty() {
                out.insert(name.to_string(), value);
            }
        }
        Ok(out)
    }

    fn list_account_credential_keys(&self, account_id: &str) -> Result<Vec<String>, CoreError> {
        let prefix = format!(
            "{}{account_id}.",
            crate::risk::account_store::ACCOUNT_CREDENTIAL_META_PREFIX
        );
        let rows = self.risk.load_kernel_meta_by_prefix(&prefix).map_err(|e| {
            CoreError::new(CoreErrorCode::Internal, format!("SQLite read failed: {e}"))
        })?;
        Ok(rows
            .into_iter()
            .filter_map(|(k, _)| k.strip_prefix(&prefix).map(str::to_string))
            .collect())
    }

    /// issue #47: config.json 直写替换为 SQLite persist 路径。market_plugin
    /// 单元以 JSON 字符串落 `kernel_meta.runtime_config_json`，与导入时
    /// `db_import.rs` 的 `runtime_config_json` 单元格同一格式；读者通过
    /// `load_market_plugin` 反序列化取回 `marketPlugin`。
    fn save_market_plugin(&self, plugin: Option<&str>) -> Result<(), CoreError> {
        let doc = serde_json::json!({
            "marketPlugin": plugin,
            "marketPluginActor": plugin.map(|_| "system"),
            "marketPluginAtMs": blitzkrieg_market_api::net::now_ms(),
        });
        let value = serde_json::to_string(&doc).map_err(|e| {
            CoreError::new(
                CoreErrorCode::Internal,
                format!("market.plugin.set: serialize failed: {e}"),
            )
        })?;
        self.risk
            .save_kernel_meta(META_RUNTIME_CONFIG_JSON, &value)
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("market.plugin.set: SQLite write failed: {e}"),
                )
            })?;
        Ok(())
    }

    fn load_market_plugin(&self) -> Result<Option<String>, CoreError> {
        let value = self
            .risk
            .load_kernel_meta(META_RUNTIME_CONFIG_JSON)
            .map_err(|e| {
                CoreError::new(
                    CoreErrorCode::Internal,
                    format!("market.plugin.get: SQLite read failed: {e}"),
                )
            })?;
        let Some(text) = value else {
            return Ok(None);
        };
        let doc: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
            CoreError::new(
                CoreErrorCode::Internal,
                format!("market.plugin.get: parse failed: {e}"),
            )
        })?;
        let plugin = doc
            .get("marketPlugin")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string());
        Ok(plugin)
    }
}
