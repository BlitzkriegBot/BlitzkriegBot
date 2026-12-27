//! Single `store/` seam for append-only, best-effort JSONL audit journals
//! (RFC-1300 Phase 1c-1).
//!
//! Routing these four audit writers through `store::audit_journal` removes
//! direct `crate::jsonl::append` calls from business modules while preserving
//! byte-identical journal output and `None`-store backtest silence until the
//! V5 tenant-scoped SQLite `audit_log` migration replaces the backing sink.

use serde::Serialize;
use std::path::{Path, PathBuf};

/// Append one serialized audit record to `path`. Best-effort: returns `false`
/// on serialization or I/O failure and never interrupts trading or IPC.
pub(crate) fn append_record<T: Serialize>(path: &Path, record: &T) -> bool {
    crate::jsonl::append(path, record)
}

/// Append one serialized audit record to `path` with bounded size-based
/// archival rotation (`.1.jsonl` .. `.{max_archives}.jsonl`).
///
/// Used by permanent audit journals (such as the exit decision & execution
/// audit trail) so critical risk/exit records are never silently truncated by
/// general application log rotation while keeping disk usage strictly bounded.
pub(crate) fn append_record_with_retention<T: Serialize>(
    path: &Path,
    record: &T,
    max_bytes: u64,
    max_archives: usize,
) -> bool {
    if max_bytes > 0
        && max_archives > 0
        && let Ok(meta) = std::fs::metadata(path)
        && meta.len() >= max_bytes
    {
        rotate_archives(path, max_archives);
    }
    crate::jsonl::append(path, record)
}

fn archive_path(base: &Path, idx: usize) -> PathBuf {
    let file_name = base
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("audit.jsonl");
    let rotated_name = if let Some(stem) = file_name.strip_suffix(".jsonl") {
        format!("{stem}.{idx}.jsonl")
    } else {
        format!("{file_name}.{idx}")
    };
    match base.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(rotated_name),
        _ => PathBuf::from(rotated_name),
    }
}

fn rotate_archives(base: &Path, max_archives: usize) {
    let oldest = archive_path(base, max_archives);
    let _ = std::fs::remove_file(&oldest);
    for idx in (1..max_archives).rev() {
        let src = archive_path(base, idx);
        if src.exists() {
            let dst = archive_path(base, idx + 1);
            let _ = std::fs::rename(&src, &dst);
        }
    }
    if base.exists() {
        let dst = archive_path(base, 1);
        let _ = std::fs::rename(base, &dst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn append_record_writes_single_jsonl_line() {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("bk-audit-journal-{}-{n}", std::process::id()));
        let path = dir.join("audit.jsonl");
        let rec = serde_json::json!({"actor": "test", "action": "ping"});
        assert!(append_record(&path, &rec));
        let text = std::fs::read_to_string(&path).expect("audit line written");
        let parsed: serde_json::Value = serde_json::from_str(text.trim()).expect("valid JSON line");
        assert_eq!(parsed, rec);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_record_with_retention_rotates_and_caps_archive_count() {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "bk-audit-journal-rotate-{}-{n}",
            std::process::id()
        ));
        let path = dir.join("exit-audit.jsonl");
        for i in 0..8 {
            let rec = serde_json::json!({
                "seq": i,
                "payload": "0123456789abcdef0123456789abcdef"
            });
            assert!(append_record_with_retention(&path, &rec, 64, 2));
        }
        assert!(path.exists(), "active exit audit file must exist");
        assert!(
            archive_path(&path, 1).exists(),
            "first rotated archive must exist"
        );
        assert!(
            archive_path(&path, 2).exists(),
            "second rotated archive must exist"
        );
        assert!(
            !archive_path(&path, 3).exists(),
            "archive count must be strictly capped at max_archives=2"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
