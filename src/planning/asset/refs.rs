//! What a BIN names: its path strings, file hashes and dependencies.

use crate::files::norm_path;
use crate::formats::propbin::{extract_all_file_hashes, path_strings, texture_path_variants, PropBin};
use crate::formats::wad;
use crate::packing::fit::memo;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use xxhash_rust::xxh64::xxh64;

/// Every path a BIN names, by hash, with the names the game derives from them: `2x_`/`4x_` versions,
/// the `.tex` of a `.dds`, and the audio files beside an events bank.
pub fn extract_bin_references(bin_data: &[u8]) -> HashMap<u64, String> {
    let mut found: HashMap<u64, String> = HashMap::new();
    if bin_data.len() < 12 {
        return found;
    }
    let add = |path: String, found: &mut HashMap<u64, String>| {
        found.entry(xxh64(path.as_bytes(), 0)).or_insert(path);
    };
    let add_sizes = |path: String, found: &mut HashMap<u64, String>| {
        if let Some((dir, name)) = path.rsplit_once('/') {
            for size in ["2x_", "4x_"] {
                add(format!("{dir}/{size}{name}"), found);
            }
        }
        add(path, found);
    };
    for s in path_strings(bin_data) {
        let path = norm_path(s);
        if let Some(stem) = path.strip_suffix(".dds") {
            add_sizes(format!("{stem}.tex"), &mut found);
        }
        if let Some(stem) = path.strip_suffix("_events.bnk") {
            for sibling in ["_audio.bnk", "_audio.wpk"] {
                add(format!("{stem}{sibling}"), &mut found);
            }
        }
        add_sizes(path, &mut found);
    }
    found
}

/// Path-like strings stored in a BIN exactly as written (u16 length prefix, 6..=260 printable
/// ASCII bytes containing `/`), lowercase with `/` separators, by hash. Unlike
/// [`extract_bin_references`] no variants are added: these are what `PropBin::rewrite_paths` can
/// rewrite (it also matches each string's `.tex`/`.dds` twin).
pub fn bin_path_strings(bin_data: &[u8]) -> HashMap<u64, String> {
    path_strings(bin_data).map(norm_path).map(|p| (xxh64(p.as_bytes(), 0), p)).collect()
}

/// What one PROP/PTCH BIN references.
#[derive(Debug, Clone, Default)]
pub struct BinRefsInfo {
    /// Path strings stored in the BIN (see [`bin_path_strings`]: exactly what the rewriter can
    /// rewrite, no guessed variants) by hash.
    pub strings: HashMap<u64, String>,
    /// `KIND_FILE` hashes.
    pub file_hashes: Vec<u64>,
    /// Dependency (link) paths as written in the BIN.
    pub deps: Vec<String>,
    hashes: HashSet<u64>,
}

/// The BINs scanned lately, by content: a mod is planned several times, with the same stock BINs.
static SCANNED: memo::Memo<memo::ContentKey, Arc<BinRefsInfo>> = memo::Memo::with_generation(1024);

/// Drop what [`BinRefsInfo::of`] remembers.
pub(crate) fn forget_scanned() {
    SCANNED.clear();
}

impl BinRefsInfo {
    /// Scan a BIN (unparseable BINs only yield their strings).
    pub fn of(bin: &[u8]) -> Arc<Self> {
        SCANNED.get_or(memo::content_key(bin), || Arc::new(Self::scan(bin)))
    }

    fn scan(bin: &[u8]) -> Self {
        let deps: Vec<String> = PropBin::parse(bin)
            .map(|pb| pb.dependencies.iter().filter_map(|d| std::str::from_utf8(d).ok().map(str::to_string)).collect())
            .unwrap_or_default();
        let strings = bin_path_strings(bin);
        let file_hashes = extract_all_file_hashes(bin);
        let mut hashes: HashSet<u64> = strings.keys().copied().collect();
        for s in strings.values() {
            hashes.extend(texture_path_variants(s).into_iter().skip(1).map(|v| xxh64(v.as_bytes(), 0)));
        }
        hashes.extend(file_hashes.iter().copied());
        hashes.extend(deps.iter().map(|d| wad::path_hash(d)));
        BinRefsInfo { strings, file_hashes, deps, hashes }
    }

    /// Every hash the BIN may reference: its strings and their `.tex`/`.dds` twins (the rewriter
    /// matches both), `KIND_FILE` hashes and dependencies.
    pub fn hashes(&self) -> &HashSet<u64> {
        &self.hashes
    }
}
