//! Durable shadow & shadow-evolution file I/O seam under `store/` (Phase 1c-3, RFC-1300).
//!
//! Centralizes JSONL/JSON persistence for `shadow::near_miss`,
//! `shadow_evolution::audit`, and `shadow_evolution::proposal` so callers
//! outside `store/` never touch `std::fs` writers or `crate::jsonl::append`
//! directly. Zero behavior change.

use serde::Serialize;
use std::io::Write as _;
use std::path::Path;

/// Append raw bytes to a JSONL file, creating parent directories if needed.
/// Returns `std::io::Result<()>` for callers that propagate I/O errors.
pub(crate) fn append_bytes_checked(path: &Path, buf: &[u8]) -> std::io::Result<()> {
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

/// Best-effort append of one JSONL record (delegates to `crate::jsonl::append`).
pub(crate) fn append_json<T: Serialize>(path: &Path, value: &T) -> bool {
    crate::jsonl::append(path, value)
}

/// Best-effort atomic rewrite via `<stem>.<tmp_ext>` + rename.
pub(crate) fn write_atomic_best_effort(path: &Path, tmp_ext: &str, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(tmp_ext);
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "bk-shadow-files-{tag}-{}-{}",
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
    fn append_bytes_and_json_round_trip() {
        let dir = tmpdir("append");
        let p1 = dir.join("nested/nm.jsonl");
        append_bytes_checked(&p1, b"{\"k\":1}\n").unwrap();
        assert_eq!(std::fs::read_to_string(&p1).unwrap(), "{\"k\":1}\n");

        let p2 = dir.join("evo/audit.jsonl");
        assert!(append_json(&p2, &serde_json::json!({"ok": true})));
        assert!(
            std::fs::read_to_string(&p2)
                .unwrap()
                .contains("\"ok\":true")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_atomic_best_effort_replaces_target() {
        let dir = tmpdir("atomic");
        let p = dir.join("state.json");
        write_atomic_best_effort(&p, "json.tmp", b"{\"v\":1}\n");
        write_atomic_best_effort(&p, "json.tmp", b"{\"v\":2}\n");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{\"v\":2}\n");
        assert!(!p.with_extension("json.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
