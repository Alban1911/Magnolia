//! Comparing paths and replacing files safely.

use anyhow::{Context, Result};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

/// A path as Riot hashes and compares it: lowercase, `/` separators.
pub(crate) fn norm_path(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

/// Path of a temporary sibling of `path` (same folder, so a rename replaces `path` atomically).
pub(crate) fn temp_sibling(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!("{name}.magnolia-tmp"))
}

/// Run `fill` on a fresh temporary sibling of `dst`, flush it, then rename it over `dst`. On any
/// error the temporary file is removed and `dst` is untouched.
pub(crate) fn replace_via_temp(dst: &Path, fill: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let tmp = temp_sibling(dst);
    let _ = fs::remove_file(&tmp);
    let res = fill(&tmp).and_then(|_| {
        OpenOptions::new().write(true).open(&tmp)?.sync_all()?;
        fs::rename(&tmp, dst)?;
        Ok(())
    });
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

/// Write `bytes` to `path` (its folder is made if needed) atomically and durably (temporary file,
/// flush, rename): a crash leaves either the old or the new content, never a truncated file.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let write = || {
        path.parent().map_or(Ok(()), fs::create_dir_all)?;
        replace_via_temp(path, |tmp| Ok(fs::write(tmp, bytes)?))
    };
    write().with_context(|| format!("cannot write {}", path.display()))
}
