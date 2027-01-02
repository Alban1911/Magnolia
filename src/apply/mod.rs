//! Applying mods: what each kind of part of a mod writes ([`skin`], [`map`], [`ui`], [`shaders`],
//! [`generic`]), the names skins have in the game ([`names`]), and how it gets on and off the game ([`state`]).

use crate::files::norm_path;
use crate::formats::gamedata::GameDataModule;
use std::collections::HashSet;
use xxhash_rust::xxh64::xxh64;

pub(crate) mod generic;
pub(crate) mod map;
pub(crate) mod names;
pub(crate) mod shaders;
pub(crate) mod skin;
pub mod state;
#[cfg(test)]
mod test_support;
pub(crate) mod ui;

/// The `game_data.yaml` edits of one target BIN.
struct TargetEdits {
    /// The target's path hash.
    hash: u64,
    target: String,
    edits: Vec<serde_yaml::Value>,
}

/// The edits of `modules` by target BIN, in the order the targets are first named.
fn group_edits_by_target(modules: Vec<GameDataModule>) -> Vec<TargetEdits> {
    let mut out: Vec<TargetEdits> = Vec::new();
    for m in modules {
        match out.iter_mut().find(|t| t.hash == m.target_hash) {
            Some(t) => t.edits.extend(m.edits),
            None => out.push(TargetEdits { hash: m.target_hash, target: m.target, edits: m.edits }),
        }
    }
    out
}

/// The key the solver knows a file by that takes the place of `path_hash` in the stock WAD `wad_rel`.
fn pool_key(wad_rel: &str, path_hash: u64) -> u64 {
    xxh64(norm_path(wad_rel).as_bytes(), path_hash)
}

/// `writes` without those at the positions `repeats`: they write a chunk several paths share again
/// (`overrides::shared_chunks`), which goes to the game once.
fn without_repeats<T>(writes: Vec<T>, repeats: &[usize]) -> Vec<T> {
    let repeats: HashSet<usize> = repeats.iter().copied().collect();
    writes.into_iter().enumerate().filter(|(k, _)| !repeats.contains(k)).map(|(_, w)| w).collect()
}
