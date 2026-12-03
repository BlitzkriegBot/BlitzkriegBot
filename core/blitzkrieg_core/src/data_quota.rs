//! Bounded disk-usage guard for the `data/` directory.
//!
//! Unbounded growth of `data/` (event archives, rotated logs, shadow/near-miss
//! recordings, on-chain pulls, episode telemetry) can exhaust disk space on
//! user machines. By default this guard caps `data/` at [`DEFAULT_DATA_MAX_MB`]
//! (5120 MB = 5 GB). Operators may override the cap or disable it entirely via
//! `.env` or process environment (`BK_DATA_MAX_MB` / `DATA_MAX_MB`, setting `0`
//! or `unlimited` / `off` / `none` / `false` to remove the limit).
//!
//! Accounting safety: durable ledgers, SQLite databases, cash journals, active
//! orders/positions/trades, runtime state, lock files, and evolution promotion
//! logs are strictly protected and never pruned.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Factory default cap for the `data/` directory (5120 MB = 5 GB).
pub const DEFAULT_DATA_MAX_MB: u64 = 5120;

/// Target fill ratio (90%) after a pruning pass to avoid thrashing on every tick.
const PRUNE_TARGET_PCT: u64 = 90;

/// Resolved `data/` directory quota configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataQuotaConfig {
    /// Cap in megabytes (`0` means unlimited).
    pub max_mb: u64,
    /// Human-readable origin for boot logs (`default`, `BK_DATA_MAX_MB`, `DATA_MAX_MB`).
    pub source: String,
}

impl DataQuotaConfig {
    pub fn max_bytes(&self) -> u64 {
        self.max_mb.saturating_mul(1024 * 1024)
    }

    pub fn is_unlimited(&self) -> bool {
        self.max_mb == 0
    }

    pub fn boot_line(&self) -> String {
        if self.is_unlimited() {
            format!(
                "data dir quota: UNLIMITED (source: {}; set BK_DATA_MAX_MB=<mb> in .env to cap)",
                self.source
            )
        } else {
            format!(
                "data dir quota: {} MB circular overwrite (source: {}; prunes oldest disposable files without stopping writes; set BK_DATA_MAX_MB=0 or unlimited in .env to disable)",
                self.max_mb, self.source
            )
        }
    }
}

/// Summary of one quota enforcement pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuotaSweepReport {
    pub scanned_bytes: u64,
    pub removed_files: usize,
    pub freed_bytes: u64,
    pub remaining_bytes: u64,
}

/// Resolve `BK_DATA_MAX_MB` (primary) or `DATA_MAX_MB` (alias) from process env
/// first, then `.env` file, falling back to [`DEFAULT_DATA_MAX_MB`] (5120 MB).
pub fn resolve_data_max_mb(env_file: Option<&Path>) -> DataQuotaConfig {
    let lookup = crate::account::config::env_lookup_from_sources(env_file);
    resolve_with_lookup(&lookup)
}

fn resolve_with_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> DataQuotaConfig {
    for key in ["BK_DATA_MAX_MB", "DATA_MAX_MB"] {
        if let Some(raw) = lookup(key) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            match parse_max_mb(trimmed) {
                Some(mb) => {
                    return DataQuotaConfig {
                        max_mb: mb,
                        source: format!("{key} env"),
                    };
                }
                None => {
                    tracing::warn!(
                        key,
                        value = trimmed,
                        default_mb = DEFAULT_DATA_MAX_MB,
                        "invalid data dir quota value; falling back to default"
                    );
                    return DataQuotaConfig {
                        max_mb: DEFAULT_DATA_MAX_MB,
                        source: format!("default (invalid {key})"),
                    };
                }
            }
        }
    }
    DataQuotaConfig {
        max_mb: DEFAULT_DATA_MAX_MB,
        source: "default".to_string(),
    }
}

fn parse_max_mb(raw: &str) -> Option<u64> {
    let lower = raw.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "0" | "off" | "none" | "unlimited" | "false") {
        return Some(0);
    }
    let digits = lower.strip_suffix("mb").unwrap_or(&lower).trim();
    digits.parse::<u64>().ok()
}

/// Enforce `max_bytes` on `root` (typically `data/`) by pruning oldest
/// non-protected files until usage drops to 90% of the cap.
pub fn enforce_data_dir_quota(root: &Path, max_bytes: u64) -> QuotaSweepReport {
    if max_bytes == 0 || !root.exists() {
        return QuotaSweepReport::default();
    }
    let mut all_files: Vec<(PathBuf, u64, SystemTime, bool)> = Vec::new();
    collect_files(root, root, &mut all_files);

    let total_bytes: u64 = all_files.iter().map(|(_, sz, _, _)| *sz).sum();
    if total_bytes <= max_bytes {
        return QuotaSweepReport {
            scanned_bytes: total_bytes,
            removed_files: 0,
            freed_bytes: 0,
            remaining_bytes: total_bytes,
        };
    }

    let target_bytes = max_bytes.saturating_mul(PRUNE_TARGET_PCT) / 100;
    let mut prunable: Vec<(PathBuf, u64, SystemTime)> = all_files
        .into_iter()
        .filter(|(_, _, _, protected)| !*protected)
        .map(|(p, sz, mt, _)| (p, sz, mt))
        .collect();
    // Oldest files first.
    prunable.sort_by_key(|(_, _, mt)| *mt);

    let mut remaining = total_bytes;
    let mut removed_files = 0usize;
    let mut freed_bytes = 0u64;

    for (path, size, _) in prunable {
        if remaining <= target_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            remaining = remaining.saturating_sub(size);
            freed_bytes = freed_bytes.saturating_add(size);
            removed_files += 1;
        }
    }

    QuotaSweepReport {
        scanned_bytes: total_bytes,
        removed_files,
        freed_bytes,
        remaining_bytes: remaining,
    }
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, u64, SystemTime, bool)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            collect_files(root, &path, out);
        } else if meta.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let protected = is_protected_path(rel);
            out.push((path, meta.len(), mtime, protected));
        }
    }
}

/// Strictly protect financial ledgers, SQLite databases, locks, runtime configs,
/// and evolution promotion/proposal histories from automated pruning.
fn is_protected_path(rel: &Path) -> bool {
    let name = rel
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name == ".core-lock"
        || name.ends_with(".db")
        || name.ends_with(".sqlite")
        || name.ends_with(".sqlite3")
        || name.ends_with("-wal")
        || name.ends_with("-shm")
        || name.starts_with("strategy-state")
        || name.starts_with("risk-state")
        || name.starts_with("daily-loss")
    {
        return true;
    }

    let first_dir = rel
        .components()
        .next()
        .and_then(|c| c.as_os_str().to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(
        first_dir.as_str(),
        "ledger" | "orders" | "positions" | "trades" | "runtime" | "audit"
    ) {
        return true;
    }
    if first_dir == "evolution"
        && matches!(
            name.as_str(),
            "promotions.jsonl" | "proposals.jsonl" | "state.json"
        )
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn env_resolution_defaults_to_5120mb_and_honors_overrides() {
        let empty = HashMap::<String, String>::new();
        let def = resolve_with_lookup(&|k| empty.get(k).cloned());
        assert_eq!(def.max_mb, 5120);
        assert!(!def.is_unlimited());

        let mut env = HashMap::new();
        env.insert("DATA_MAX_MB".to_string(), "2048".to_string());
        let alias = resolve_with_lookup(&|k| env.get(k).cloned());
        assert_eq!(alias.max_mb, 2048);

        env.insert("BK_DATA_MAX_MB".to_string(), "unlimited".to_string());
        let primary = resolve_with_lookup(&|k| env.get(k).cloned());
        assert_eq!(primary.max_mb, 0);
        assert!(primary.is_unlimited());

        env.insert("BK_DATA_MAX_MB".to_string(), "0".to_string());
        let zero = resolve_with_lookup(&|k| env.get(k).cloned());
        assert_eq!(zero.max_mb, 0);
    }

    #[test]
    fn pruning_removes_oldest_disposable_files_and_keeps_ledgers() {
        let dir = std::env::temp_dir().join(format!("bk-data-quota-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("events")).unwrap();
        std::fs::create_dir_all(dir.join("ledger")).unwrap();
        std::fs::create_dir_all(dir.join("evolution")).unwrap();

        // Protected files (must survive).
        std::fs::write(dir.join("blitzkrieg.db"), vec![1u8; 400]).unwrap();
        std::fs::write(
            dir.join("ledger/default.journal.live.jsonl"),
            vec![2u8; 400],
        )
        .unwrap();
        std::fs::write(dir.join("evolution/promotions.jsonl"), vec![3u8; 200]).unwrap();

        // Disposable files (total 2000 bytes).
        std::fs::write(dir.join("events/old.jsonl.1"), vec![4u8; 1000]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("events/new.jsonl"), vec![5u8; 1000]).unwrap();

        // Cap at 1500 bytes -> target 1350 bytes; should prune old.jsonl.1 and keep protected files.
        let rep = enforce_data_dir_quota(&dir, 1500);
        assert!(rep.removed_files >= 1);
        assert!(rep.remaining_bytes <= 1500);
        assert!(dir.join("blitzkrieg.db").exists());
        assert!(dir.join("ledger/default.journal.live.jsonl").exists());
        assert!(dir.join("evolution/promotions.jsonl").exists());
        assert!(!dir.join("events/old.jsonl.1").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
