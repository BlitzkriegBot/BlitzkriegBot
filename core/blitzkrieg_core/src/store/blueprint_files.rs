//! Strategy blueprint package file persistence seam under `store/` (Phase 1c-6, RFC-1300).
//!
//! Centralizes direct file writes, temp-file staging, and atomic multi-file
//! publish/rollback for `ipc::server::handlers::blueprint` so IPC handlers never
//! perform raw `std::fs::write` / `File::create` calls outside `store/`.
//! Zero behavior change.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Write raw bytes to `path` (used by `blueprint.saveSource`).
pub(crate) fn write_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

/// Write `bytes` to a temp file sibling of `target` and fsync it. The temp
/// lives on the same filesystem as `target`, so a later `rename` is atomic;
/// the caller swaps it into place with [`publish_staged`] and removes it on
/// any failure.
pub(crate) fn stage_file(target: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let mut temp = target.to_path_buf();
    temp.set_extension("tmp");
    let mut file =
        std::fs::File::create(&temp).map_err(|e| format!("cannot stage {temp:?}: {e}"))?;
    file.write_all(bytes)
        .map_err(|e| format!("cannot stage {temp:?}: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("cannot fsync {temp:?}: {e}"))?;
    drop(file);
    Ok(temp)
}

/// Atomically swap every `temp → target` pair into place. If a later rename
/// fails, targets already displaced are rolled back (old bytes restored, or
/// the file removed when it did not exist before) and every stray temp is
/// removed — the package directory is left exactly as it was.
pub(crate) fn publish_staged(
    staged: &[(PathBuf, PathBuf)],
    old_contents: &[Option<Vec<u8>>],
) -> Result<(), String> {
    for (i, (temp, target)) in staged.iter().enumerate() {
        if let Err(e) = std::fs::rename(temp, target) {
            for j in (0..i).rev() {
                let (_, tgt) = &staged[j];
                match &old_contents[j] {
                    Some(old) => {
                        let _ = std::fs::write(tgt, old);
                    }
                    None => {
                        let _ = std::fs::remove_file(tgt);
                    }
                }
            }
            let _ = std::fs::remove_file(temp);
            for (stray, _) in staged.iter().skip(i + 1) {
                let _ = std::fs::remove_file(stray);
            }
            return Err(format!("cannot publish {target:?}: {e}"));
        }
    }
    // fsync the directory so the renames survive a crash; the rename
    // atomicity already keeps the package consistent at every instant.
    if let Some(dir) = staged.first().and_then(|(_, t)| t.parent()) {
        let _ = std::fs::File::open(dir).and_then(|f| f.sync_all());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_and_publish_commits_and_write_bytes_overwrites() {
        let dir = std::env::temp_dir().join(format!("bk-blueprint-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let lua = dir.join("strategy.lua");
        let manifest = dir.join("manifest.json");
        let staged = vec![
            (stage_file(&lua, b"return 1\n").unwrap(), lua.clone()),
            (
                stage_file(&manifest, b"{\"name\":\"t\"}\n").unwrap(),
                manifest.clone(),
            ),
        ];
        publish_staged(&staged, &[None, None]).unwrap();
        assert_eq!(std::fs::read_to_string(&lua).unwrap(), "return 1\n");
        assert_eq!(
            std::fs::read_to_string(&manifest).unwrap(),
            "{\"name\":\"t\"}\n"
        );

        write_bytes(&lua, b"return 2\n").unwrap();
        assert_eq!(std::fs::read_to_string(&lua).unwrap(), "return 2\n");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
