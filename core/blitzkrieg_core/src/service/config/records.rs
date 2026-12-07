//! Durable replay records: the OME's applied-fill idempotency journal and
//! the in-kernel accounting audit state. Moved verbatim from `config.rs`
//! (pure code motion, no logic edits).

use crate::ome::AppliedFillRecord;
use crate::reconcile::AuditReport;
use std::collections::HashMap;
use std::path::PathBuf;

/// Append-only journal of the OME's applied-fill idempotency table (issue #178).
///
/// The table used to be memory-only, so a restart forgot which venue trade ids
/// had already been booked and the venue's own re-delivery (a WS replay or the
/// REST sweep's recent-trade window) booked the same fill a second time — the
/// position doubled and the cash moved twice. Rebuilding it from `trades.jsonl`
/// is not possible: that log stores ONE AGGREGATED record per CLOSED position and
/// carries no venue trade ids at all, so there is nothing to fold a fill key from.
///
/// Same shape as the order log: one line per MUTATION (a key's applied size, or
/// a tombstone when it is evicted), folded latest-wins on load. The file lives
/// beside the order log because it is the OME's state, and it is compacted to the
/// live table on restore so it cannot grow across restarts.
pub struct AppliedFillLog {
    pub path: PathBuf,
    write_failed: std::sync::atomic::AtomicBool,
}

impl AppliedFillLog {
    pub fn new(path: impl AsRef<std::path::Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            write_failed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Append the mutations to disk. Fail-closed (#277): returns `false` and
    /// latches `write_failed` if the file cannot be opened or written, so the
    /// caller refuses booking the fill and blocks further entries.
    pub fn append(&self, records: &[AppliedFillRecord]) -> bool {
        if records.is_empty() {
            return true;
        }
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut buf = String::new();
        for r in records {
            match serde_json::to_string(r) {
                Ok(line) => {
                    buf.push_str(&line);
                    buf.push('\n');
                }
                Err(e) => {
                    self.write_failed
                        .store(true, std::sync::atomic::Ordering::Release);
                    tracing::error!(error = %e, "cannot serialize applied-fill record — durability fault latched");
                    return false;
                }
            }
        }
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            if let Err(e) = f.write_all(buf.as_bytes()) {
                self.write_failed
                    .store(true, std::sync::atomic::Ordering::Release);
                tracing::error!(error = %e, path = %self.path.display(), "applied-fill log append failed — durability fault latched");
                return false;
            }
            true
        } else {
            self.write_failed
                .store(true, std::sync::atomic::Ordering::Release);
            tracing::error!(path = %self.path.display(), "cannot open applied-fill log — durability fault latched");
            false
        }
    }

    pub fn write_failed(&self) -> bool {
        self.write_failed.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Load the mutations in file order (the OME folds them). Unparseable lines
    /// are skipped, never fatal: a corrupt tail must not stop the core from
    /// starting, and every record kept is a duplicate the table will refuse.
    pub fn load(&self) -> Vec<AppliedFillRecord> {
        crate::jsonl::load::<AppliedFillRecord>(
            &self.path,
            "applied-fill log: skipped unparseable lines",
        )
    }

    /// Rewrite the log as the current table (one line per live key). Called after
    /// a restore, so the file is the table rather than every mutation ever made.
    pub fn compact(&self, snapshot: &[AppliedFillRecord]) {
        let mut buf = String::new();
        for r in snapshot {
            match serde_json::to_string(r) {
                Ok(line) => {
                    buf.push_str(&line);
                    buf.push('\n');
                }
                Err(e) => tracing::warn!(error = %e, "cannot serialize applied-fill record"),
            }
        }
        // #463 / #277: atomic rewrite — latch durability fault if rewrite fails.
        if !crate::jsonl::rewrite_atomic(&self.path, buf.as_bytes()) {
            self.write_failed
                .store(true, std::sync::atomic::Ordering::Release);
            tracing::error!(path = %self.path.display(), "applied-fill log compact failed — durability fault latched");
        }
    }
}

/// In-kernel local ledger & reservation audit state.
#[derive(Debug, Clone, Default)]
pub struct AuditRuntime {
    /// Last audit instant (0 = never).
    pub last_at_ms: i64,
    /// Last audit that was written to the log even though it passed (heartbeat).
    pub last_heartbeat_ms: i64,
    pub report: Option<AuditReport>,
    /// New entries are currently blocked by a failing local audit (any account).
    pub halted: bool,
    pub halt_reason: String,
    /// Per-account audit halts (`account_id -> halt_reason`).
    pub halted_accounts: HashMap<String, String>,
    pub runs: u64,
    pub failures: u64,
    /// Where each audit appends its verdict (None = no persistence).
    pub audit_log_path: Option<String>,
}
