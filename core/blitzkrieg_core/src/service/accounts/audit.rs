//! The in-kernel local ledger & reservation audit and its journal (#780).

use crate::model::*;
use crate::reconcile::{AuditInput, AuditReport, CashIdentity};
use crate::schema::Event;
use rust_decimal::Decimal;

// Only the test seam below names the ledger type directly; keep the import
// on the same gate so the default build carries neither (#825).
#[cfg(any(test, feature = "test-support"))]
use crate::ledger::Ledger;

use crate::service::AUDIT_HEARTBEAT_MS;

use super::Core;

impl Core {
    /// Assemble the audit's input for the active account.
    #[allow(dead_code)]
    pub(crate) fn build_audit_input(&self, now_ms: i64) -> AuditInput {
        let active_id = self.accounts.active_id().clone();
        self.build_audit_input_for(&active_id, now_ms)
    }

    /// Assemble the local ledger/reservation audit input for a specific account.
    pub(crate) fn build_audit_input_for(&self, account_id: &AccountId, now_ms: i64) -> AuditInput {
        let mut open_buy_notional = Decimal::ZERO;
        let mut open_buys = 0usize;
        for o in self.ome.live_orders() {
            if o.side != Side::Buy || o.account_id != *account_id {
                continue;
            }
            open_buys += 1;
            open_buy_notional += o.price * (o.size - o.filled_size).max(Decimal::ZERO);
        }
        let ledger = self.accounts.ledger_of(account_id).ok();
        let stray_reservations: Vec<(OrderId, Decimal)> = ledger
            .map(|l| {
                l.reservations_snapshot()
                    .into_iter()
                    .filter(|(id, _)| {
                        !self
                            .ome
                            .get(id)
                            .map(|o| o.side == Side::Buy && o.status.is_live())
                            .unwrap_or(false)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let open_positions = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| p.account_id == *account_id)
            .count();
        AuditInput {
            now_ms,
            live: self.config.mode == Mode::Live,
            identity: CashIdentity {
                balance: ledger.map(|l| l.balance()).unwrap_or(Decimal::ZERO),
                receivable: self.settlement.receivable_usd_for(account_id.as_str())
                    + self
                        .settlement
                        .merge_receivable_usd_for(account_id.as_str()),
                realized: Decimal::ZERO,
                spent: Decimal::ZERO,
                received: Decimal::ZERO,
                model_fees: Decimal::ZERO,
            },
            reserved: ledger.map(|l| l.reserved()).unwrap_or(Decimal::ZERO),
            ledger_balanced: ledger.map(|l| l.is_balanced()).unwrap_or(false),
            unfunded_reserved: ledger
                .map(|l| l.unfunded_reserved())
                .unwrap_or(Decimal::ZERO),
            open_buy_notional,
            open_buys,
            stray_reservations,
            open_positions,
            seen_trades: 0,
        }
    }

    /// Run the local ledger/reservation audit across every active account.
    pub fn run_accounting_audit(&mut self, now_ms: i64) -> AuditReport {
        self.sync_persistence_fault_gates(now_ms);
        let active_id = self.accounts.active_id().clone();
        let mut target_ids: Vec<AccountId> = self
            .accounts
            .account_list()
            .iter()
            .filter(|a| a.status == crate::account::AccountStatus::Active)
            .map(|a| a.id.clone())
            .collect();
        if !target_ids.contains(&active_id) {
            target_ids.push(active_id.clone());
        }

        let mut active_report: Option<AuditReport> = None;

        for account_id in target_ids {
            let acct_key = account_id.as_str().to_string();
            let is_active = account_id == active_id;
            let account_venue = self
                .accounts
                .account(&account_id)
                .map(|a| a.venue.clone())
                .unwrap_or_default();
            let input = self.build_audit_input_for(&account_id, now_ms);
            let report = crate::reconcile::audit_accounting(&input, None);

            if is_active {
                self.audit.runs += 1;
            }
            if !report.ok {
                self.audit.failures += 1;
            }

            let should_halt =
                !report.ok && report.structural_failure && self.config.audit_halt_entries;
            let was_halted = self.audit.halted_accounts.contains_key(&acct_key);
            let mut resumed = false;

            if should_halt && !was_halted {
                self.audit
                    .halted_accounts
                    .insert(acct_key.clone(), report.note.clone());
                let _ = self.set_account_gate(
                    &acct_key,
                    format!("accounting audit halted: {}", report.note),
                    crate::service::GateReason::AuditHalt,
                    None,
                    "audit",
                    now_ms,
                    (!account_venue.is_empty()).then_some(account_venue.as_str()),
                );
                let message = format!(
                    "accounting audit FAILED [{}] — new entries blocked until it passes: {}",
                    acct_key, report.note
                );
                tracing::error!(account = %acct_key, drift = %report.drift_usd, "{}", message);
                eprintln!("core: accounting audit FAILED — see the error log line above");
                self.note_error(
                    &CoreError::new(CoreErrorCode::Internal, message.clone()),
                    now_ms,
                );
                self.emit(Event::RiskAlert {
                    code: CoreErrorCode::Internal,
                    message,
                });
            } else if should_halt {
                self.audit
                    .halted_accounts
                    .insert(acct_key.clone(), report.note.clone());
            } else if was_halted {
                self.audit.halted_accounts.remove(&acct_key);
                if self
                    .account_gate(&acct_key)
                    .is_some_and(|g| g.reason_kind == crate::service::GateReason::AuditHalt)
                {
                    self.clear_account_gate(&acct_key);
                }
                resumed = true;
                let message = format!(
                    "accounting audit recovered [{}] — new entries resumed ({})",
                    acct_key, report.note
                );
                tracing::info!(account = %acct_key, "{message}");
                eprintln!("core: accounting audit recovered — see the info log line above");
                self.emit(Event::RiskAlert {
                    code: CoreErrorCode::Internal,
                    message,
                });
            } else if !report.ok {
                let message = format!("accounting audit drift [{}]: {}", acct_key, report.note);
                tracing::warn!(account = %acct_key, drift = %report.drift_usd, "{}", message);
                eprintln!("core: accounting audit drift — see the warn log line above");
                self.emit(Event::RiskAlert {
                    code: CoreErrorCode::Internal,
                    message,
                });
            }

            if is_active {
                let heartbeat = self.audit.last_heartbeat_ms == 0
                    || now_ms - self.audit.last_heartbeat_ms >= AUDIT_HEARTBEAT_MS;
                if !report.ok || should_halt || was_halted || resumed || heartbeat {
                    self.audit.last_heartbeat_ms = now_ms;
                    self.persist_audit_report(&report);
                }
                active_report = Some(report);
            } else if !report.ok || should_halt || resumed {
                self.persist_audit_report(&report);
            }
        }

        self.sync_audit_halt_summary();

        let report = active_report.expect("active account is always audited");
        self.audit.report = Some(report.clone());
        self.audit.last_at_ms = now_ms;
        report
    }

    /// Sync process-level halt view with per-account halt map.
    pub(crate) fn sync_audit_halt_summary(&mut self) {
        let active_id = self.accounts.active_id().as_str().to_string();
        if let Some(reason) = self.audit.halted_accounts.get(&active_id).cloned() {
            self.audit.halted = true;
            self.audit.halt_reason = reason;
        } else if let Some((acct, reason)) = self.audit.halted_accounts.iter().next() {
            self.audit.halted = true;
            self.audit.halt_reason = format!("[{acct}] {reason}");
        } else {
            self.audit.halted = false;
            self.audit.halt_reason.clear();
        }
    }

    /// The latest audit verdict, for the panel.
    pub fn accounting_audit(&self) -> Option<&AuditReport> {
        self.audit.report.as_ref()
    }

    /// New entries are blocked by a failing local ledger/reservation audit.
    pub fn audit_blocks_entries(&self) -> bool {
        self.audit.halted || !self.audit.halted_accounts.is_empty()
    }

    /// Why new entries are blocked (empty when they are not).
    pub fn audit_halt_reason(&self) -> &str {
        &self.audit.halt_reason
    }

    /// Refuses a NEW entry for `account_id` while that account's local
    /// ledger/reservation audit is failing. Exits (SELL) never consult this.
    pub(crate) fn audit_entry_gate_for(&self, account_id: &AccountId) -> CoreResult<()> {
        if let Some(reason) = self.audit.halted_accounts.get(account_id.as_str()) {
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                format!("accounting audit halted new entries [{account_id}]: {reason}"),
            ));
        }
        if self.audit.halted && self.audit.halted_accounts.is_empty() {
            return Err(CoreError::new(
                CoreErrorCode::RiskRejected,
                format!(
                    "accounting audit halted new entries: {}",
                    self.audit.halt_reason
                ),
            ));
        }
        Ok(())
    }

    /// Active-account entry gate wrapper kept for existing callers/tests.
    #[allow(dead_code)]
    pub(crate) fn audit_entry_gate(&self) -> CoreResult<()> {
        self.audit_entry_gate_for(self.accounts.active_id())
    }

    /// Mutable ledger access, for tests that must put the books into the exact
    /// state a bug leaves behind (a stranded reservation) and assert the audit
    /// NOTICES it. Gated behind cfg(test) or the opt-in `test-support` feature.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ledger_mut(&mut self) -> &mut Ledger {
        self.accounts.active_ledger_mut()
    }

    /// Append one audit verdict (or a late-fill record) to the audit log.
    pub(crate) fn persist_audit_value(&self, value: serde_json::Value) {
        if let Some(path) = self.audit_log_path().map(str::to_owned) {
            let write = move || {
                let path = path.as_str();
                crate::jsonl::append(std::path::Path::new(path), &value);
            };
            if let Some(worker) = self.async_persist.as_ref() {
                worker.enqueue_io(write);
            } else {
                write();
            }
        }
    }

    pub(super) fn persist_audit_report(&self, report: &AuditReport) {
        match serde_json::to_value(report) {
            Ok(v) => self.persist_audit_value(v),
            Err(e) => tracing::warn!(error = %e, "cannot serialize audit report"),
        }
    }

    pub(crate) fn audit_log_path(&self) -> Option<&str> {
        self.audit.audit_log_path.as_deref()
    }
}
