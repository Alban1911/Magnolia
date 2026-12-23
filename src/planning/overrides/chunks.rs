//! Stock chunks several paths share (Riot stores identical files once).

use super::warnings::shared_data_warning;
use super::{unique, wad_file_name, FileKey};
use crate::files::norm_path;
use crate::formats::wad::TocEntry;
use crate::game::index::GameIndex;
use anyhow::Result;
use std::collections::{HashMap, HashSet};

/// One stock-slot write of an applier, for [`shared_chunks`].
#[derive(Debug, Clone, Copy)]
pub struct ChunkWrite<'a> {
    /// Game-relative WAD path.
    pub wad_rel: &'a str,
    /// The stock entry written.
    pub entry: TocEntry,
    /// What the slot will hold (before slot preparation).
    pub content: &'a [u8],
    /// True for mod content (a mod file or BIN, edited BINs, their stubs); false for a stock BIN
    /// rewritten only for relocated files (and its stub), which means the same for every path.
    pub from_mod: bool,
    /// Label for messages.
    pub label: &'a str,
}

/// What [`shared_chunks`] decided.
#[derive(Debug, Clone, Default)]
pub struct SharedChunks {
    /// Exact locks: every path stored in a written chunk, `(lowercase Game-relative WAD, path
    /// hash)`, sorted (`GameIndex::chunk_aliases`).
    pub keys: Vec<(String, u64)>,
    /// The chunks no mod content goes to (see [`ChunkWrite::from_mod`]): WAD and offset.
    pub follows: Vec<(String, u32)>,
    /// Indices of writes that repeat an earlier write of the same chunk with the same content:
    /// not written again.
    pub duplicates: Vec<usize>,
    /// The warning about paths that change with a mod write although the mod does not override
    /// them, if any.
    pub warning: Option<String>,
}

/// THE shared-chunk rule for in-place writes, used by every applier. Writing a chunk changes every
/// path stored in it, so: every such path is an exact lock; two writes of one chunk are one write
/// when their content is the same and a refusal (`Err` with the reason) when it differs; a write
/// over a chunk that also stores a path the mod gives other content than the game's (`mod_files`:
/// `(lowercase WAD, path hash) -> content` of every mod file overriding a stock entry, wherever it is
/// placed) is refused; the paths a mod write changes without the mod overriding them are listed in
/// one warning.
pub fn shared_chunks(
    index: &GameIndex,
    writes: &[ChunkWrite],
    mod_files: &HashMap<(String, u64), &[u8]>,
) -> Result<std::result::Result<SharedChunks, String>> {
    let mut out = SharedChunks::default();
    let mut first: HashMap<(String, u32), usize> = HashMap::new();
    let mut changed: Vec<String> = Vec::new();
    // Paths written by a write of their own (an alias written twice is the duplicate check's).
    let written: HashSet<FileKey> = writes.iter().map(|w| (norm_path(w.wad_rel), w.entry.path_hash)).collect();
    for (i, w) in writes.iter().enumerate() {
        let wad = norm_path(w.wad_rel);
        if let Some(&j) = first.get(&(wad.clone(), w.entry.off)) {
            if writes[j].content == w.content {
                out.duplicates.push(i);
                continue;
            }
            return Ok(Err(format!(
                "{} and {} are stored in one chunk of {} but get different content: one in-place write cannot hold both",
                writes[j].label,
                w.label,
                wad_file_name(w.wad_rel)
            )));
        }
        first.insert((wad.clone(), w.entry.off), i);
        let mut others = 0usize;
        for h in index.chunk_aliases(w.wad_rel, &w.entry)? {
            let key = (wad.clone(), h);
            if h != w.entry.path_hash && !written.contains(&key) {
                match mod_files.get(&key) {
                    Some(c) if *c == w.content => {}
                    // Shipped as it is in the game: like a path the mod does not have.
                    Some(c) if index.readers().holds(w.wad_rel, &w.entry, c) => others += 1,
                    Some(_) => {
                        return Ok(Err(format!(
                            "{}: {} stores {h:016x} in the same chunk, and the mod gives that path other content: writing this slot in place would replace it",
                            w.label,
                            wad_file_name(w.wad_rel)
                        )))
                    }
                    None => others += 1,
                }
            }
            out.keys.push(key);
        }
        if !w.from_mod {
            out.follows.push((wad, w.entry.off));
        } else if others > 0 {
            changed.push(format!("{} ({others} other path(s))", w.label));
        }
    }
    out.keys = unique(out.keys);
    out.warning = shared_data_warning(&changed);
    Ok(Ok(out))
}
