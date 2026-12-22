//! Durable ledger, order log, and daily-loss file seam under `store/` (Phase 1c-5, RFC-1300).
//!
//! Centralizes JSONL appends and atomic rewrites for `ledger::Ledger`,
//! `order_db::OrderDb`, and `position::DailyLossStore` so callers outside
//! `store/` never call `crate::jsonl::{append,rewrite_atomic}` directly.
//! Zero behavior change.

use serde::Serialize;
use std::path::Path;

/// Append one serialized JSONL record to `path`.
/// Returns `true` if the write succeeded, `false` otherwise.
pub(crate) fn append_json<T: Serialize>(path: &Path, record: &T) -> bool {
    crate::jsonl::append(path, record)
}

/// Atomically replace `path` with `bytes` via sibling temp + fsync + rename.
/// Returns `true` if the write succeeded, `false` otherwise.
pub(crate) fn rewrite_atomic(path: &Path, bytes: &[u8]) -> bool {
    crate::jsonl::rewrite_atomic(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_and_rewrite_atomic_round_trip() {
        let dir = std::env::temp_dir().join(format!("bk-ledger-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("ledger.jsonl");

        assert!(append_json(
            &path,
            &serde_json::json!({"kind": "seed", "amount": 100})
        ));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"kind\":\"seed\""));

        let replaced = b"{\"kind\":\"reset\",\"amount\":50}\n";
        assert!(rewrite_atomic(&path, replaced));
        assert_eq!(std::fs::read(&path).unwrap(), replaced);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
