//! Sound packages a mod ships empty.
//!
//! An empty file is how some mods mute a voice: their skin BIN names a `.wpk` of 0 bytes. A slot has a
//! fixed size, so nothing can be written that the game would read as empty: it would get zeros, which are
//! no package. Such a file becomes a package without sounds instead.

use super::stock_slots;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::is_prop_like;
use crate::game::index::GameIndex;
use crate::planning::asset::BinRefsInfo;
use rayon::prelude::*;
use std::collections::HashSet;

/// What a package starts with: magic and version.
const PACKAGE: &[u8; 8] = b"r3d2\x01\0\0\0";

/// A package of 0 sounds.
pub(super) const NO_SOUNDS: &[u8; 12] = b"r3d2\x01\0\0\0\0\0\0\0";

/// Give every empty sound package of `loaded` its valid form. It is one when its path says so (in the
/// archive, or in a BIN of the mod), or when it overrides one.
pub(super) fn fill_empty_packages(loaded: &mut LoadedMod, index: &GameIndex) {
    if loaded.entries.iter().all(|e| !e.data.is_empty()) {
        return;
    }
    let is_wpk = |path: &str| path.to_ascii_lowercase().ends_with(".wpk");
    let named: HashSet<u64> = loaded
        .entries
        .par_iter()
        .filter(|e| is_prop_like(&e.data))
        .flat_map_iter(|e| {
            let refs = BinRefsInfo::of(&e.data);
            refs.strings.iter().filter(|(_, path)| is_wpk(path)).map(|(hash, _)| *hash).collect::<Vec<u64>>()
        })
        .collect();
    for e in loaded.entries.iter_mut().filter(|e| e.data.is_empty()) {
        let overrides_one = || {
            let slots = stock_slots(e, index);
            slots.iter().any(|(wad, slot)| index.read_entry(wad, slot).is_ok_and(|old| old.starts_with(PACKAGE)))
        };
        if e.path_hint.as_deref().is_some_and(is_wpk) || named.contains(&e.path_hash) || overrides_one() {
            e.data = NO_SOUNDS.to_vec();
        }
    }
}
