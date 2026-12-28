//! What happens to a mod's files between loading the archive and planning it.
//!
//! [`rebase_unknown_wads`], [`leave_out_small_copies`], [`repair_mod`] and [`prepare_mod`] run on the freshly loaded mod each time it is
//! opened (`stack_solver::open`), with the same `reduction`, so conditions and apply always see the same bytes.
//! They must be pure functions of the mod, the stock install and `reduction`.
//!
//! Smaller copies of textures that nothing can load are left out before anything else ([`copies`]).
//!
//! A mod made for an older version of the game is repaired first: files, objects and BINs the game has under
//! another name now are found again ([`renamed`], [`entries`], [`links`]), and values get the types of the
//! installed game ([`outdated`]). A sound
//! package the mod ships empty becomes one without sounds ([`empty`]), and a texture of a size no GPU takes gets
//! the next one that is ([`whole_blocks`]).
//!
//! Step 0 (always): files that cannot go into their stock slot as they are get their smaller
//! lossless form ([`smaller_form`]): the slots of the containers are scarce, and a file half the
//! size has many more to choose from. Two kinds of file are left alone, whatever they hold:
//! - a file equal to a stock entry it overrides: the planners write nothing for it, and that
//!   comparison is byte for byte;
//! - a file that fits its stock slot as shipped: it is written there and needs no other slot.
//!
//! The same path shipped for several WADs with the same bytes keeps the same bytes: planners treat
//! such copies as one file.
//!
//! What the skin BINs of a champion have in common goes into one BIN ([`share`]).
//!
//! Steps 1 to [`MAX_REDUCTION`] (only when the user allows it): large textures lose quality ([`reduce`]).

use crate::files::norm_path;
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::formats::textures::{opaque_dxt5_to_dxt1, whole_blocks};
use crate::formats::wad::{TocEntry, WadName};
use crate::formats::wpk::share_duplicate_clips;
use crate::game::index::{GameIndex, Readers};
use crate::packing::fit::{fit_slot, SlotDims};
use crate::planning::asset::with_path_locale;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use xxhash_rust::{xxh3::xxh3_128, xxh64::xxh64};

mod copies;
mod empty;
mod entries;
mod links;
mod missing;
mod outdated;
mod pixels;
mod rebase;
mod reduce;
mod renamed;
mod share;

pub use copies::leave_out_small_copies;
pub use rebase::rebase_unknown_wads;
pub use reduce::MAX_REDUCTION;

/// What [`repair_mod`] found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repairs {
    /// Values, links and names brought up to date.
    pub done: usize,
    /// Values of an old type that could not be: the game skips them. And edits of objects that are gone.
    pub left: usize,
    /// Files the mod's BINs name that neither it nor the game has, but for `never_there`.
    pub missing: usize,
    /// Those of them in a folder only the mod has: its author left them out, no update took them away.
    #[serde(default)]
    pub never_there: usize,
}

/// Bring the BINs and edits of a mod made for an older version of the game up to date, in place. `excluded`:
/// WADs that are not as the game installed them.
pub fn repair_mod(loaded: &mut LoadedMod, index: &GameIndex, excluded: &[&str]) -> Repairs {
    let (objects, lost) = entries::update_entries(loaded, index, excluded);
    // First: a value that gets a new type may name its file by hash from then on.
    let files = renamed::update_paths(loaded, index);
    let (values, left) = outdated::update_types(loaded, index, &files.former);
    let links = links::update_links(loaded, index);
    Repairs {
        done: objects + files.done + values + links,
        left: lost + left,
        missing: missing::missing_files(loaded, index, &files.never_there),
        never_there: files.never_there.len(),
    }
}

/// A file of the game.
fn stock_file(index: &GameIndex, path: u64) -> Option<Vec<u8>> {
    index.read_hash(index.owners_of(path).first()?, path).ok()?
}

/// Shrink the files of `loaded` in place. Returns one note per lossy change (empty at step 0).
pub fn prepare_mod(loaded: &mut LoadedMod, index: &GameIndex, reduction: u8) -> Vec<String> {
    empty::fill_empty_packages(loaded, index);
    loaded.entries.par_iter_mut().for_each(|e| {
        if let Some(whole) = whole_blocks(&e.data) {
            e.data = whole;
        }
    });
    shrink_lossless(loaded, index);
    share::share_objects(loaded, index);
    match reduction.min(MAX_REDUCTION) as usize {
        0 => Vec::new(),
        step => reduce::reduce_textures(loaded, index, step),
    }
}

/// A smaller file the game reads exactly like `data`: a fully opaque DXT5 texture as DXT1 (same
/// decoded pixels), a WPK whose identical clips are stored once (same clip for every ID).
fn smaller_form(data: &[u8]) -> Option<Vec<u8>> {
    opaque_dxt5_to_dxt1(data).or_else(|| share_duplicate_clips(data))
}

/// Step 0 (see the module docs).
fn shrink_lossless(loaded: &mut LoadedMod, index: &GameIndex) {
    let entries = &loaded.entries;
    let smaller: Vec<(usize, Vec<u8>)> =
        (0..entries.len()).into_par_iter().filter_map(|i| smaller_form(&entries[i].data).map(|s| (i, s))).collect();
    if smaller.is_empty() {
        return;
    }
    let stock = index.readers();
    let wanted: Vec<usize> = smaller.iter().map(|s| s.0).collect();
    let free = free_to_change(entries, &wanted, |e| !stays_in_place(e, &stock, index));
    for ((i, bytes), _) in smaller.into_iter().zip(free).filter(|(_, free)| *free) {
        loaded.entries[i].data = bytes;
    }
}

/// Per file of `wanted`: whether it may change. One copy of a path that may not (`may_change`) keeps
/// every identical copy of that path as it is.
fn free_to_change(entries: &[ModEntry], wanted: &[usize], may_change: impl Fn(&ModEntry) -> bool + Sync) -> Vec<bool> {
    let judged: Vec<((u64, u128), bool)> = wanted
        .par_iter()
        .map(|&i| ((entries[i].path_hash, xxh3_128(&entries[i].data)), may_change(&entries[i])))
        .collect();
    let kept: HashSet<(u64, u128)> = judged.iter().filter(|(_, free)| !free).map(|(k, _)| *k).collect();
    judged.iter().map(|(k, _)| !kept.contains(k)).collect()
}

/// Whether the file is written over its stock entry as shipped, or equals it (see the module docs).
fn stays_in_place(e: &ModEntry, stock: &Readers, index: &GameIndex) -> bool {
    let slots = stock_slots(e, index);
    slots.iter().any(|(wad, slot)| stock.holds(wad, slot, &e.data))
        || slots.iter().any(|(_, slot)| fits_slot(&e.data, slot))
}

/// The stock entries a mod file may override: its path in the WAD it names and, for a localized
/// WAD, in the same WAD of the installed locales, also under the path's spelling for those locales.
fn stock_slots(e: &ModEntry, index: &GameIndex) -> Vec<(String, TocEntry)> {
    let mut wads: Vec<&str> = index.rel(&e.wad).into_iter().collect();
    let mut hashes = vec![e.path_hash];
    if let Some(name) = WadName::parse(&e.wad).filter(|n| n.locale.is_some()) {
        let twins: Vec<_> =
            index.wads().iter().filter(|w| w.name.stem == name.stem && w.name.locale.is_some()).collect();
        let path = e.path_hint.as_deref().map(norm_path);
        let locales = twins.iter().filter_map(|w| w.name.locale_lower()).chain(["en_us".to_string()]);
        for v in locales.filter_map(|l| with_path_locale(path.as_deref()?, &l)) {
            hashes.push(xxh64(v.as_bytes(), 0));
        }
        wads.extend(twins.iter().map(|w| w.rel.as_str()));
    }
    let mut out: Vec<(String, TocEntry)> = Vec::new();
    for w in wads {
        let Ok(toc) = index.toc(w) else { continue };
        for &h in &hashes {
            if let Some(slot) = toc.get(h) {
                if !out.iter().any(|(rel, s)| rel == w && s.path_hash == h) {
                    out.push((w.to_string(), *slot));
                }
            }
        }
    }
    out
}

/// Whether the planners can write `data` over `slot` (level 3, then the tighter levels they try).
fn fits_slot(data: &[u8], slot: &TocEntry) -> bool {
    data.len() as u64 <= slot.usz as u64 && fit_slot(data, SlotDims::from(slot)).is_ok()
}

#[cfg(test)]
mod tests;
