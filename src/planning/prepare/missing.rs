//! The files a mod counts on that are not there.

use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::is_prop_like;
use crate::formats::wad::path_hash;
use crate::game::index::{texture_twin, GameIndex};
use crate::game::selfcheck::names;
use rayon::prelude::*;
use std::collections::HashSet;

/// How many files the BINs of `loaded` name that neither the mod nor the game has. BINs are not among them:
/// see [`super::links`].
pub(super) fn missing_files(loaded: &LoadedMod, index: &GameIndex) -> usize {
    let files: HashSet<u64> = loaded.entries.iter().map(|e| e.path_hash).collect();
    let exists = |h: u64| files.contains(&h) || !index.owner_wads(h).is_empty();
    let is_missing = |(hash, path): &(u64, Option<String>)| match path {
        None => *hash != 0 && !exists(*hash),
        Some(path) => {
            // Objects have paths too, without an extension.
            let is_file = path.rsplit('/').next().is_some_and(|name| name.contains('.')) && !path.ends_with(".bin");
            is_file && !exists(*hash) && !texture_twin(path).is_some_and(|twin| exists(path_hash(&twin)))
        }
    };
    let bins = loaded.entries.par_iter().filter(|e| is_prop_like(&e.data));
    let missing =
        bins.flat_map_iter(|e| names(&e.data).unwrap_or_default().into_iter().filter(is_missing).map(|n| n.0));
    missing.collect::<HashSet<u64>>().len()
}
