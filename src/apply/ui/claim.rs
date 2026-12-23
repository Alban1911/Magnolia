//! Which mod files the edited targets reference, directly or through other files of the mod.

use super::{entry_label, BinUnit};
use crate::formats::gamedata::list_lines;
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::formats::propbin::{extract_all_file_hashes, is_prop_like, texture_path_variants, PropBin};
use crate::formats::wad::path_hash;
use anyhow::{bail, Result};
use std::collections::{BTreeSet, HashMap, HashSet};

/// References of one BIN, split by how a rewrite can follow them.
#[derive(Debug, Default, Clone)]
pub(super) struct RefSets {
    /// Path strings and dependencies (with their `.dds`/`.tex` twin): `rewrite_paths` redirects them.
    pub(super) direct: HashSet<u64>,
    /// `KIND_FILE` hashes: rewritten in place (8 bytes).
    pub(super) file: HashSet<u64>,
    /// Paths the game derives from a referenced path (`2x_`/`4x_` resolution variants,
    /// `_events.bnk` -> `_audio.bnk`/`_audio.wpk`): cannot be redirected, only overridden in place.
    pub(super) implicit: HashSet<u64>,
}

impl RefSets {
    pub(super) fn of(bin: &[u8]) -> RefSets {
        let mut r = RefSets::default();
        // Same string pattern as `asset::extract_bin_references` (and the rewriter's pre-filter).
        for off in 0..bin.len().saturating_sub(2) {
            let len = u16::from_le_bytes([bin[off], bin[off + 1]]) as usize;
            if !(6..=260).contains(&len) {
                continue;
            }
            let Some(text) = bin.get(off + 2..off + 2 + len) else { continue };
            if text.contains(&b'/') && text.iter().all(|&b| (32..127).contains(&b)) {
                r.add_path(text);
            }
        }
        if let Ok(pb) = PropBin::parse(bin) {
            pb.dependencies.iter().for_each(|d| r.add_path(d));
        }
        r.file.extend(extract_all_file_hashes(bin));
        r
    }

    fn add_path(&mut self, path: &[u8]) {
        let Ok(path) = std::str::from_utf8(path) else { return };
        for v in texture_path_variants(path) {
            self.direct.insert(path_hash(&v));
            if let Some((dir, file)) = v.rsplit_once('/') {
                self.implicit.extend(["2x_", "4x_"].map(|pfx| path_hash(&format!("{dir}/{pfx}{file}"))));
            }
            if let Some(base) = v.strip_suffix("_events.bnk") {
                self.implicit.extend(["_audio.bnk", "_audio.wpk"].map(|suf| path_hash(&format!("{base}{suf}"))));
            }
        }
    }

    fn extend(&mut self, o: RefSets) {
        self.direct.extend(o.direct);
        self.file.extend(o.file);
        self.implicit.extend(o.implicit);
    }

    /// Whether a rewrite can make the reference to `h` follow the file.
    pub(super) fn can_follow(&self, h: u64) -> bool {
        self.direct.contains(&h) || self.file.contains(&h)
    }
}

/// The mod files a UI part places.
pub(super) struct Claim<'a> {
    pub(super) hashes: BTreeSet<u64>,
    /// One entry per hash, in hash order, without the mod's own versions of the edited targets.
    pub(super) files: Vec<&'a ModEntry>,
    /// References of the edited targets and of the claimed mod BINs.
    pub(super) refs: RefSets,
}

/// The files of `loaded` that the edited targets `targets` were made from or reference, directly or through
/// claimed mod BINs. A hash shipped in several mod WADs must carry the same bytes everywhere (the game sees one
/// file per path).
pub(super) fn claim<'a>(loaded: &'a LoadedMod, targets: &[BinUnit]) -> Result<Claim<'a>> {
    let mut by_hash: HashMap<u64, Vec<&ModEntry>> = HashMap::new();
    for e in &loaded.entries {
        by_hash.entry(e.path_hash).or_default().push(e);
    }
    let mut refs = RefSets::default();
    for b in targets {
        refs.extend(RefSets::of(&b.bytes));
    }
    let edited: HashSet<u64> = targets.iter().map(|b| b.hash).collect();
    let mut hashes: BTreeSet<u64> = edited.iter().copied().filter(|h| by_hash.contains_key(h)).collect();
    loop {
        let referenced = |h: &u64| refs.can_follow(*h) || refs.implicit.contains(h);
        let new: Vec<u64> = by_hash.keys().copied().filter(|h| !hashes.contains(h) && referenced(h)).collect();
        if new.is_empty() {
            break;
        }
        for h in new {
            hashes.insert(h);
            let first = by_hash[&h][0];
            if is_prop_like(&first.data) {
                refs.extend(RefSets::of(&first.data));
            }
        }
    }
    let mut files = Vec::new();
    let mut conflicts = Vec::new();
    for h in &hashes {
        let es = &by_hash[h];
        if es.iter().any(|e| e.data != es[0].data) {
            conflicts.push(format!(
                "{} ships different bytes in {}",
                entry_label(es[0]),
                es.iter().map(|e| e.wad.as_str()).collect::<Vec<_>>().join(", ")
            ));
        }
        if !edited.contains(h) {
            files.push(es[0]);
        }
    }
    if !conflicts.is_empty() {
        bail!("ambiguous mod files (same path, different content):\n{}", list_lines(&conflicts, 20));
    }
    Ok(Claim { hashes, files, refs })
}
