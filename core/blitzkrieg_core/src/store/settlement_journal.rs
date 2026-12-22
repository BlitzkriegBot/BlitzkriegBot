//! Durable settlement & close-credential journal seam under `store/` (Phase 1c-4, RFC-1300).
//!
//! Centralizes JSONL appends for `settlement::SettlementJournal` and
//! `service::settlement_orders::{closing,orders}` close-credential journals so
//! callers outside `store/` never call `crate::jsonl::append` directly.
//! Zero behavior change.

use serde::Serialize;
use std::path::Path;

/// Append one settlement or close-credential journal record to `path`.
/// Returns `true` if the write succeeded, `false` otherwise.
pub(crate) fn append<T: Serialize>(path: &Path, record: &T) -> bool {
    crate::jsonl::append(path, record)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_writes_jsonl_record() {
        let dir =
            std::env::temp_dir().join(format!("bk-settlement-journal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settlement.jsonl");
        assert!(append(
            &path,
            &serde_json::json!({"kind": "closed", "key": "k1"})
        ));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"kind\":\"closed\""));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
