//! The edits of a `game_data.yaml` made part of the mod's files.
//!
//! The map part writes its target BINs as it edited them, while the file-override part rewrites every BIN
//! that names a file it moves. When that is the same BIN, only one of them can write it: the edited BIN then
//! becomes a file of the mod like any other, which the file-override part rewrites.

use super::claim::{locate_entry, unhandled_error};
use super::plan::{edit_targets, locate_targets};
use crate::files::norm_path;
use crate::formats::gamedata::GameDataModule;
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::formats::wad::path_hash;
use crate::game::index::GameIndex;
use anyhow::{bail, Result};
use std::collections::{HashMap, HashSet};

/// Whether a BIN that `modules` edit names one of the files `moved` (path hashes) in the game.
pub(crate) fn targets_name(
    modules: &[GameDataModule],
    moved: &HashSet<u64>,
    index: &GameIndex,
    excluded: &[&str],
) -> Result<bool> {
    let targets: HashSet<u64> = modules.iter().map(|m| m.target_hash).collect();
    let mut wads: Vec<&str> = targets.iter().flat_map(|&t| index.owners_of_excluding(t, excluded)).collect();
    wads.sort_unstable();
    wads.dedup();
    Ok(index.bins_referencing(&wads, moved)?.iter().any(|b| targets.contains(&b.bin_path_hash)))
}

/// Put the BINs `modules` edit among the files of `loaded`, edited, and take its `game_data.yaml` out.
/// Returns the notes about the edits.
pub(crate) fn bake(
    loaded: &mut LoadedMod,
    modules: &[GameDataModule],
    index: &GameIndex,
    excluded: &[&str],
) -> Result<Vec<String>> {
    let (targets, missing) = locate_targets(modules.to_vec(), index, excluded);
    if !missing.is_empty() {
        bail!(unhandled_error(&missing));
    }
    // The files of the mod that take the place of a target: the edits apply on top of them.
    let hashes: HashSet<u64> = targets.iter().map(|t| t.hash).collect();
    let mut bases: HashMap<(String, u64), &[u8]> = HashMap::new();
    for e in loaded.entries.iter().filter(|e| hashes.contains(&e.path_hash)) {
        for wad in locate_entry(index, &e.wad, e.path_hash, excluded) {
            bases.insert((norm_path(&wad), e.path_hash), &e.data);
        }
    }
    let mut warnings = Vec::new();
    let edited: Vec<ModEntry> = edit_targets(&targets, &bases, index, excluded, &mut warnings)?
        .into_iter()
        .map(|e| ModEntry {
            wad: file_name(&e.wad_rel),
            path_hash: e.target.hash,
            path_hint: Some(norm_path(&e.target.path)).filter(|p| path_hash(p) == e.target.hash),
            data: e.bytes,
        })
        .collect();
    // Those files are in the edited BINs now.
    loaded.entries.retain(|e| !hashes.contains(&e.path_hash));
    loaded.entries.extend(edited);
    loaded.game_data_yaml = None;
    Ok(warnings)
}

/// Name of a WAD as the files of a mod give it.
fn file_name(wad_rel: &str) -> String {
    let wad = norm_path(wad_rel);
    wad.rsplit('/').next().unwrap_or(&wad).to_string()
}
