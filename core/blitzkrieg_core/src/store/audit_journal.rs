//! Single `store/` seam for append-only, best-effort JSONL audit journals
//! (RFC-1300 Phase 1c-1).
//!
//! Routing these four audit writers through `store::audit_journal` removes
//! direct `crate::jsonl::append` calls from business modules while preserving
//! byte-identical journal output and `None`-store backtest silence until the
//! V5 tenant-scoped SQLite `audit_log` migration replaces the backing sink.

use serde::Serialize;
use std::path::Path;

/// Append one serialized audit record to `path`. Best-effort: returns `false`
/// on serialization or I/O failure and never interrupts trading or IPC.
pub(crate) fn append_record<T: Serialize + ?Sized>(path: &Path, record: &T) -> bool {
    crate::jsonl::append(path, record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn append_record_writes_single_jsonl_line() {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "bk-audit-journal-{}-{n}",
            std::process::id()
        ));
        let path = dir.join("audit.jsonl");
        let rec = serde_json::json!({"actor": "test", "action": "ping"});
        assert!(append_record(&path, &rec));
        let text = std::fs::read_to_string(&path).expect("audit line written");
        let parsed: serde_json::Value =
            serde_json::from_str(text.trim()).expect("valid JSON line");
        assert_eq!(parsed, rec);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
