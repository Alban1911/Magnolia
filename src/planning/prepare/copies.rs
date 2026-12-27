//! Smaller copies of textures the game does not look for.
//!
//! For a texture `a/b.dds` the game may ask for `a/2x_b.dds` or `a/4x_b.dds` at lower texture quality. No BIN
//! spells these names: the game derives them. A mod made for an older patch often brings such copies of paths
//! the installed game no longer has. A new path can only be loaded through a BIN that names it, so nothing
//! could ever load them, and the texture at full size is used instead.

use super::stock_slots;
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::formats::propbin::{is_prop_like, texture_path_variants};
use crate::game::index::{path_names, scan_bin, GameIndex};
use crate::packing::fit::PayloadKind;
use crate::planning::classify::paths_in_yaml;
use rayon::prelude::*;
use std::collections::HashSet;
use xxhash_rust::xxh64::xxh64;

/// Take the `2x_`/`4x_` copies the game cannot load out of `loaded`: textures at a path the install does not
/// have, whose name the mod's BINs and `game_data.yaml` only imply. Returns the note about them. Done before
/// anything else, so that no time goes into preparing them and no other note counts them.
pub fn leave_out_small_copies(loaded: &mut LoadedMod, index: &GameIndex) -> Option<String> {
    let is_new = |e: &ModEntry| match index.rel(&e.wad) {
        Some(_) => stock_slots(e, index).is_empty(),
        None => index.owners_of(e.path_hash).is_empty(),
    };
    let new: HashSet<u64> = loaded
        .entries
        .par_iter()
        .filter(|e| PayloadKind::detect(&e.data).is_texture() && is_new(e))
        .map(|e| e.path_hash)
        .collect();
    if new.is_empty() {
        return None;
    }
    let (mut spelled, mut named): (HashSet<u64>, HashSet<u64>) = (HashSet::new(), HashSet::new());
    let scans: Vec<_> =
        loaded.entries.par_iter().filter(|e| is_prop_like(&e.data)).map(|e| scan_bin(&e.data)).collect();
    for s in scans {
        spelled.extend(s.exact.iter().filter(|h| new.contains(h)));
        named.extend(s.refs.iter().filter(|h| new.contains(h)));
    }
    for path in loaded.game_data_yaml.iter().flat_map(|y| paths_in_yaml(y)) {
        spelled.extend(texture_path_variants(path).iter().map(|v| xxh64(v.as_bytes(), 0)));
        named.extend(path_names(path));
    }
    let before = loaded.entries.len();
    loaded.entries.retain(|e| {
        let implied = named.contains(&e.path_hash) && !spelled.contains(&e.path_hash);
        !(implied && new.contains(&e.path_hash) && PayloadKind::detect(&e.data).is_texture() && is_new(e))
    });
    let left_out = before - loaded.entries.len();
    (left_out > 0).then(|| {
        format!("{left_out} smaller texture copies (2x_, 4x_) left out: the game has no such files and uses the full-size texture")
    })
}
