//! Durable state/config file I/O seam under `store/` (Phase 1c-2, RFC-1300).
//!
//! Centralizes the remaining JSON/JSONL file writes for runtime config,
//! strategy enablement mirror, applied-fill idempotency journal, and runtime
//! risk-state persistence so callers outside `store/` never touch `std::fs`
//! writers or `crate::jsonl::rewrite_atomic` directly.
//!
//! Zero behavior change: callers keep their exact error-handling, durability
//! latch, and atomic tmp+rename semantics.

use std::io::Write as _;
use std::path::Path;

/// Append raw bytes to a JSONL file, creating parent directories if needed.
/// Returns the raw `std::io::Result` so fail-closed callers can latch faults
/// or refuse unaudited destructive ops.
pub(crate) fn append_jsonl_checked(path: &Path, buf: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    f.write_all(buf)?;
    Ok(())
}

/// Atomically rewrite a file via `crate::jsonl::rewrite_atomic` (fsync + rename).
pub(crate) fn rewrite_atomic(path: &Path, bytes: &[u8]) -> bool {
    crate::jsonl::rewrite_atomic(path, bytes)
}

/// Atomically write a JSON document to `path` via `<stem>.json.tmp` + rename.
/// Preserves the step-specific error messages expected by callers/tests.
pub(crate) fn write_atomic_json(path: &Path, label: &str, content: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return Err(format!(
            "cannot create {label} dir {}: {e}",
            parent.display()
        ));
    }
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, content) {
        return Err(format!("cannot write {label} {}: {e}", tmp.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        return Err(format!("cannot finalize {label} {}: {e}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "bk-state-files-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn append_jsonl_checked_creates_parent_and_appends() {
        let dir = tmpdir("append");
        let path = dir.join("nested").join("ops.jsonl");
        append_jsonl_checked(&path, b"{\"a\":1}\n").unwrap();
        append_jsonl_checked(&path, b"{\"b\":2}\n").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "{\"a\":1}\n{\"b\":2}\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_atomic_json_round_trips_and_reports_step() {
        let dir = tmpdir("atomic-json");
        let path = dir.join("deep/state.json");
        write_atomic_json(&path, "strategy state", br#"{"version":1}"#).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"version":1}"#);

        let blocker = dir.join("file-not-dir");
        std::fs::write(&blocker, b"x").unwrap();
        let err = write_atomic_json(&blocker.join("state.json"), "strategy state", b"{}")
            .expect_err("blocker parent must fail");
        assert!(err.contains("cannot create strategy state dir"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rewrite_atomic_overwrites_target() {
        let dir = tmpdir("rewrite");
        let path = dir.join("risk.json");
        assert!(rewrite_atomic(&path, b"{\"v\":1}"));
        assert!(rewrite_atomic(&path, b"{\"v\":2}"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"v\":2}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
