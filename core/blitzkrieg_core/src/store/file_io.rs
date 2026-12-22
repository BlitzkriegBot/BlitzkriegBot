//! Centralized file I/O primitives for export/archive/infra writers (RFC-1300 Phase 1c-7).
//!
//! Keeps raw `std::fs::write`, `File::create`, and `OpenOptions::open` behind
//! `store/` so `store-layer-check` enforces a single storage boundary across
//! `blitzkrieg_core` and `blitzkrieg_launcher`.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

/// Create parent directories (when non-empty) and write `bytes` to `path`.
pub fn write_bytes(path: &Path, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, bytes)
}

/// Write `bytes` to `tmp` and atomically rename `tmp` onto `dest`, creating
/// `dest`'s parent directory if needed and removing `tmp` on rename failure.
pub fn write_atomic_temp(tmp: &Path, dest: &Path, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    if let Some(dir) = dest.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(tmp, bytes)?;
    match std::fs::rename(tmp, dest) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(tmp);
            Err(e)
        }
    }
}

/// Create or truncate a file at `path`.
pub fn create_file(path: &Path) -> io::Result<File> {
    File::create(path)
}

/// Open `path` in create+append mode.
pub fn open_append_create(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// Open `path` in create+read+append mode.
pub fn open_append_read_create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "bk-store-file-io-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    #[test]
    fn write_bytes_creates_parent_dirs_and_writes_payload() {
        let dir = scratch("write-bytes");
        let target = dir.join("nested").join("report.json");
        write_bytes(&target, b"{\"ok\":true}\n").expect("write_bytes");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"ok\":true}\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_atomic_temp_replaces_dest_and_leaves_no_tmp() {
        let dir = scratch("atomic");
        let dest = dir.join("sub").join("state.json");
        let tmp = dir.join("sub").join(".state.json.tmp");
        write_atomic_temp(&tmp, &dest, b"v1").expect("first write");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "v1");
        assert!(!tmp.exists());

        write_atomic_temp(&tmp, &dest, b"v2-longer").expect("second write");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "v2-longer");
        assert!(!tmp.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_append_and_create_helpers_round_trip() {
        let dir = scratch("open-helpers");
        let p = dir.join("log.jsonl");

        {
            let mut f = create_file(&p).expect("create_file");
            f.write_all(b"line1\n").unwrap();
        }
        {
            let mut f = open_append_create(&p).expect("open_append_create");
            f.write_all(b"line2\n").unwrap();
        }
        {
            let mut f = open_append_read_create(&p).expect("open_append_read_create");
            let mut buf = String::new();
            f.read_to_string(&mut buf).unwrap();
            assert_eq!(buf, "line1\nline2\n");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
