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
            live: self.policies.cash_authority.is_venue_synced(),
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
            let input = self.build_audit_input_for(&account_id, now_ms);
            let report = crate::reconcile::audit_accounting(&input, None);

            if is_active {
                self.audit.runs += 1;
            }
            if !report.ok {
                self.audit.failures += 1;
            }

            if !report.ok {
                if report.structural_failure {
                    let message = format!(
                        "accounting audit FAILED [{}] (alert-only, trading not frozen): {}",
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
                } else {
                    let message = format!("accounting audit drift [{}]: {}", acct_key, report.note);
                    tracing::warn!(account = %acct_key, drift = %report.drift_usd, "{}", message);
                    eprintln!("core: accounting audit drift — see the warn log line above");
                    self.emit(Event::RiskAlert {
                        code: CoreErrorCode::Internal,
                        message,
                    });
                }
            }

            if is_active {
                let heartbeat = self.audit.last_heartbeat_ms == 0
                    || now_ms - self.audit.last_heartbeat_ms >= AUDIT_HEARTBEAT_MS;
                if !report.ok || heartbeat {
                    self.audit.last_heartbeat_ms = now_ms;
                    self.persist_audit_report(&report);
                }
                active_report = Some(report);
            } else if !report.ok {
                self.persist_audit_report(&report);
            }
        }

        let report = active_report.expect("active account is always audited");
        self.audit.report = Some(report.clone());
        self.audit.last_at_ms = now_ms;
        report
    }

    /// The latest audit verdict, for the panel.
    pub fn accounting_audit(&self) -> Option<&AuditReport> {
        self.audit.report.as_ref()
    }

    /// Accounting audit is strictly alert-only and never blocks new entries.
    pub fn audit_blocks_entries(&self) -> bool {
        false
    }

    /// Always empty: accounting audit is alert-only and never halts entries.
    pub fn audit_halt_reason(&self) -> &str {
        ""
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
                crate::store::audit_journal::append_record(std::path::Path::new(path), &value);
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
