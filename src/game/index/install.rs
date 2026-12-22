//! What [`super::GameIndex::build`] reads of the game folder: the list of its WADs and the patch
//! fingerprint.

use super::WadInfo;
use crate::files::norm_path;
use anyhow::{Context, Result};
use std::path::Path;

/// An installed WAD as found on disk: Game-relative path, size, [`mtime_of`].
pub(super) type FoundWad = (String, u64, u64);

/// When a file was last written, in seconds (0 when not known).
pub(super) fn mtime_of(md: &std::fs::Metadata) -> u64 {
    md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

/// Add every `*.wad.client` under `dir` (Game-relative: `rel_prefix`) to `out`.
pub(super) fn walk_wads(dir: &Path, rel_prefix: &str, out: &mut Vec<FoundWad>) -> Result<()> {
    let rd = std::fs::read_dir(dir).with_context(|| format!("cannot list {}", dir.display()))?;
    for ent in rd {
        let ent = ent?;
        let Some(name) = ent.file_name().to_str().map(str::to_string) else { continue };
        let ft = ent.file_type()?;
        let rel = format!("{rel_prefix}/{name}");
        if ft.is_dir() {
            walk_wads(&ent.path(), &rel, out)?;
        } else if name.to_ascii_lowercase().ends_with(".wad.client") {
            let md = ent.metadata()?;
            out.push((rel, md.len(), mtime_of(&md)));
        }
    }
    Ok(())
}

const METADATA_FILES: [&str; 3] = ["content-metadata.json", "code-metadata.json", "compat-version-metadata.json"];

/// See [`super::GameIndex::fingerprint`].
pub(super) fn compute_fingerprint(game_dir: &Path, wads: &[WadInfo]) -> String {
    let mut buf: Vec<u8> = Vec::new();
    let mut label: Option<String> = None;
    for f in METADATA_FILES {
        if let Ok(bytes) = std::fs::read(game_dir.join(f)) {
            if label.is_none() {
                label = serde_json::from_slice::<serde_json::Value>(&bytes)
                    .ok()
                    .and_then(|v| v.get("version").and_then(|s| s.as_str()).map(str::to_string));
            }
            buf.extend_from_slice(f.as_bytes());
            buf.push(0);
            buf.extend_from_slice(&bytes);
            buf.push(0);
        }
    }
    let have_meta = !buf.is_empty();
    for w in wads {
        buf.extend_from_slice(norm_path(&w.rel).as_bytes());
        if !have_meta {
            buf.extend_from_slice(&w.size.to_le_bytes());
            buf.extend_from_slice(&w.mtime.to_le_bytes());
        }
        buf.push(0);
    }
    let h = xxhash_rust::xxh3::xxh3_64(&buf);
    match (have_meta, label) {
        (true, Some(l)) => format!("{l}#{h:016x}"),
        (true, None) => format!("metadata#{h:016x}"),
        (false, _) => format!("files#{h:016x}"),
    }
}
