//! Name-free container slots: build a lowercase path string whose WAD path hash
//! (`xxh64(path, seed 0)`) equals an existing slot's hash.
//!
//! The engine never sees a slot's original name, only the hash of whatever string a
//! BIN gives it. xxh64 is not cryptographic: every step after the 32-byte stripes is
//! invertible, so we fix a readable prefix and the wanted extension, run the hash
//! backwards from the target through the suffix, and solve two free 8-byte chunks in
//! the middle. The first chunk is enumerated from the charset; the second is solved
//! exactly and accepted when all of its bytes are in the charset (~5M tries, ~5 ms optimized).
//! Results are cached in memory and, after [`set_cache_dir`], in `synth_paths.tsv`.

use anyhow::{bail, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use xxhash_rust::xxh64::xxh64;

mod cache;
mod short;
mod solve;

pub use cache::*;
pub use short::*;
pub use solve::*;

/// Directory prefix of synthesized asset paths (never a locale segment such as `/vo/en_us/`: the
/// engine would substitute the client locale).
pub const ASSET_PREFIX: &str = "assets/magnolia/";
/// Directory prefix of synthesized BIN paths (dependency links, stubs).
pub const BIN_PREFIX: &str = "data/magnolia/";
/// Longest suffix [`synthesize_path`] accepts.
pub const MAX_SUFFIX: usize = 15;
/// Length of the path [`slot_ref_path`] returns for a suffix of `suffix` bytes: prefix padded to 32
/// bytes, 16 solved chars, suffix.
pub const fn synth_len(suffix: usize) -> usize {
    32 + 16 + suffix
}
/// Longest path [`slot_ref_path`] returns.
pub const MAX_SYNTH_LEN: usize = synth_len(MAX_SUFFIX);
/// Shortest file stem a synthesized `.bnk` path can have (the 16 solved characters, no role suffix).
pub const MIN_BANK_STEM: usize = 16;
/// Longest file stem a synthesized `.bnk` path can have (`16 + MAX_SUFFIX - ".bnk".len()`).
pub const MAX_BANK_STEM: usize = 16 + MAX_SUFFIX - ".bnk".len();

/// The suffix a synthesized reference keeps from the name it stands for: the Wwise
/// bank role (`_audio.bnk`, `_events.bnk`, `_audio.wpk`, `_events.wpk`) or the file extension
/// (`.tex`, `.dds`, `.skn`, `.bin`, ...), lowercase; empty when the name has no usable one.
pub fn ref_suffix(name: &str) -> String {
    let low = name.replace('\\', "/").to_ascii_lowercase();
    let file = low.rsplit('/').next().unwrap_or(&low);
    for role in ["_audio.bnk", "_events.bnk", "_audio.wpk", "_events.wpk"] {
        if file.ends_with(role) {
            return role.to_string();
        }
    }
    match file.rfind('.') {
        Some(i)
            if i > 0
                && file.len() - i <= MAX_SUFFIX
                && file[i + 1..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
        {
            file[i..].to_string()
        }
        _ => String::new(),
    }
}

/// Suffix for a payload whose name is unknown (it is referenced by `KIND_FILE` hash only, where
/// any spelling works): from its content.
pub fn content_suffix(data: &[u8]) -> String {
    use crate::packing::fit::PayloadKind;
    let s = match PayloadKind::detect(data) {
        PayloadKind::Prop => ".bin",
        PayloadKind::Tex => ".tex",
        PayloadKind::Dds => ".dds",
        PayloadKind::Bank => {
            if bank_has_media(data) {
                "_audio.bnk"
            } else {
                "_events.bnk"
            }
        }
        PayloadKind::MapGeo => ".mapgeo",
        PayloadKind::Skl => ".skl",
        PayloadKind::Anm => ".anm",
        PayloadKind::Generic => match crate::planning::asset::classify_asset(data, None) {
            crate::planning::asset::AssetKind::Skn => ".skn",
            crate::planning::asset::AssetKind::Mesh => ".scb",
            crate::planning::asset::AssetKind::AudioWpk => "_audio.wpk",
            _ => "",
        },
    };
    s.to_string()
}

/// True for Wwise banks carrying media (`DIDX`/`DATA` chunks: audio banks); events banks do not.
pub fn bank_has_media(data: &[u8]) -> bool {
    let mut q = 0usize;
    while q + 8 <= data.len() {
        let id = &data[q..q + 4];
        if id == b"DIDX" || id == b"DATA" {
            return true;
        }
        let sz = u32::from_le_bytes(data[q + 4..q + 8].try_into().unwrap()) as usize;
        q = match (q + 8).checked_add(sz) {
            Some(e) if e <= data.len() => e,
            _ => return false,
        };
    }
    false
}

/// One file moved into a container slot.
#[derive(Debug, Clone)]
pub struct RedirectJob {
    /// Hashes BINs may name it by, with the spelling when known (its path, locale variants, the
    /// string a BIN uses).
    pub keys: Vec<(u64, Option<String>)>,
    /// The container slot.
    pub slot_hash: u64,
    /// Suffix for keys whose spelling is unknown (see [`content_suffix`]).
    pub default_suffix: String,
}

/// Which paths BINs are given for container slots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RefPaths {
    /// The paths the game finds the slots by ([`slot_ref_path`]).
    #[default]
    Real,
    /// Paths of the same length and as hard to compress, that lead nowhere: for a plan that only
    /// tells what a part needs, and is never written.
    StandIn,
}

impl RefPaths {
    /// The path of `slot_hash` for a file named with `suffix`.
    pub fn get(self, slot_hash: u64, suffix: &str) -> Result<String> {
        match self {
            RefPaths::Real => slot_ref_path(slot_hash, suffix),
            RefPaths::StandIn => Ok(stand_in(slot_hash, suffix)),
        }
    }

    /// [`RefPaths::get`] for many `(slot hash, suffix)` pairs.
    pub fn get_all(self, jobs: &[(u64, String)]) -> Result<HashMap<(u64, String), String>> {
        match self {
            RefPaths::Real => slot_ref_paths(jobs),
            RefPaths::StandIn => Ok(jobs.iter().map(|k| (k.clone(), stand_in(k.0, &k.1))).collect()),
        }
    }
}

/// See [`RefPaths::StandIn`].
fn stand_in(slot_hash: u64, suffix: &str) -> String {
    let mut out = padded_prefix(slot_hash, slot_prefix(suffix));
    let mut x = xxh64(suffix.as_bytes(), slot_hash);
    for i in 0..16 {
        if i == 8 {
            x = xxh64(&x.to_le_bytes(), slot_hash);
        }
        out.push(CHARSET[(x % CHARSET.len() as u64) as usize] as char);
        x /= CHARSET.len() as u64;
    }
    out.push_str(suffix);
    out
}

/// The path of a slot under the other extension of a texture, made when a BIN first uses that
/// spelling (few do).
#[derive(Debug, Clone)]
struct Twin {
    slot_hash: u64,
    suffix: String,
    /// `None`: no such path was found.
    path: OnceLock<Option<String>>,
}

/// Redirect tables for files moved into container slots: `map` (hash a BIN may use -> path whose
/// hash is the slot, keeping the extension of the name it stands for) and the `.dds`/`.tex` twin
/// spelling of texture keys (-> the same slot spelled with that extension), for
/// `PropBin::rewrite_paths_keep_ext`.
#[derive(Debug, Clone, Default)]
pub struct SlotRedirects {
    /// Hash a BIN may use -> replacement path.
    pub map: HashMap<u64, String>,
    /// Key of `map` -> hash of what it leads to.
    leads_to: HashMap<u64, u64>,
    /// Exact hash of a texture twin spelling -> the slot under that spelling's extension.
    twins: HashMap<u64, Twin>,
    paths: RefPaths,
}

impl SlotRedirects {
    /// No redirect yet; `paths`: the ones the slots will be given.
    pub fn new(paths: RefPaths) -> SlotRedirects {
        SlotRedirects { paths, ..Default::default() }
    }

    /// Build the tables for `jobs` (paths are made in parallel and cached). A key claimed by
    /// two jobs with different slots is an error.
    pub fn build(jobs: &[RedirectJob], paths: RefPaths) -> Result<SlotRedirects> {
        let mut out = SlotRedirects::new(paths);
        out.extend(jobs)?;
        Ok(out)
    }

    /// Add `jobs` to the tables (see [`SlotRedirects::build`]).
    pub fn extend(&mut self, jobs: &[RedirectJob]) -> Result<()> {
        // (key, slot, suffix), without the keys that have a path already
        let mut plan: Vec<(u64, u64, String)> = Vec::new();
        for j in jobs {
            for (k, name) in &j.keys {
                match self.leads_to.insert(*k, j.slot_hash) {
                    Some(prev) if prev != j.slot_hash => {
                        bail!("UNHANDLED: two relocated files with different content share the path hash {k:016x}; BIN references cannot tell them apart")
                    }
                    Some(_) => continue,
                    None => {}
                }
                let suffix = name
                    .as_deref()
                    .map(ref_suffix)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| j.default_suffix.clone());
                plan.push((*k, j.slot_hash, suffix));
                if let Some(t) =
                    name.as_deref().and_then(|n| crate::formats::propbin::texture_path_variants(n).into_iter().nth(1))
                {
                    self.twins.entry(xxh64(t.as_bytes(), 0)).or_insert_with(|| Twin {
                        slot_hash: j.slot_hash,
                        suffix: ref_suffix(&t),
                        path: OnceLock::new(),
                    });
                }
            }
        }
        let need: Vec<(u64, String)> = plan.iter().map(|(_, slot, suffix)| (*slot, suffix.clone())).collect();
        let paths = self.paths.get_all(&need)?;
        self.map.extend(plan.into_iter().map(|(k, slot, suffix)| (k, paths[&(slot, suffix)].clone())));
        Ok(())
    }

    /// Redirect `hash` to a plain path (e.g. a stale dependency remapped to its current name).
    pub fn insert_path(&mut self, hash: u64, path: String) {
        self.leads_to.insert(hash, xxh64(path.to_ascii_lowercase().as_bytes(), 0));
        self.map.insert(hash, path);
    }

    /// True when nothing is redirected.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// The path of a texture whose twin spelling hashes to `hash`, under that spelling's extension.
    pub fn twin(&self, hash: u64) -> Option<&String> {
        let t = self.twins.get(&hash)?;
        t.path.get_or_init(|| self.paths.get(t.slot_hash, &t.suffix).ok()).as_ref()
    }

    /// Rewrite a BIN with these tables: `(bytes, references rewritten)`, the input unchanged when
    /// nothing matches.
    pub fn rewrite(&self, bin: &[u8]) -> Result<(Vec<u8>, usize)> {
        if self.map.is_empty() {
            return Ok((bin.to_vec(), 0));
        }
        let mut pb = crate::formats::propbin::PropBin::parse(bin)?;
        let n = pb.rewrite_paths_keep_ext(&self.map, &|h| self.twin(h))?;
        if let Some(t) = self.twins.values().find(|t| matches!(t.path.get(), Some(None))) {
            bail!("no '{}' path found for slot {:016x}", t.suffix, t.slot_hash);
        }
        if n == 0 {
            return Ok((bin.to_vec(), 0));
        }
        Ok((pb.to_bytes(), n))
    }
}

#[cfg(test)]
mod tests;
