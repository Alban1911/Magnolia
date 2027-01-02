//! The names the game shows for the skins in it: one slot, written for all mods together (`apply::names`).
//!
//! It is backed up and put back like any other slot, and goes with the last mod; what differs is that it is
//! written again when the names change, over what is there.

use super::backup::backup_patched_slots;
use super::container::{read_slot_chunk, sha256_bytes, wad_layout, write_stock_slot_patches, StateDirs};
use super::restore::restore_records;
use super::*;
use crate::files::norm_path;
use anyhow::{bail, Result};
use std::collections::BTreeMap;
use std::path::Path;

/// Owns the record of the slot, in place of a mod.
const OWNER: &str = "magnolia:names";

/// The names in the game, by key.
pub(crate) fn shown_names(state_dir: &Path) -> BTreeMap<String, String> {
    read_state_lenient(state_dir).map(|st| st.names).unwrap_or_default()
}

/// Write `patch`, the table with `names`, next to the applied mods. Nothing is done when there are none.
pub(crate) fn show_names(state_dir: &Path, names: BTreeMap<String, String>, mut patch: StockSlotPatch) -> Result<()> {
    let Some(mut state) = load_state(state_dir)? else { return Ok(()) };
    if is_league_running() {
        bail!("League of Legends.exe is currently running! Close the game before changing names.");
    }
    let game_dir = Path::new(&state.game_dir).to_path_buf();
    let place = (norm_path(&patch.target_rel), patch.slot.off as u64);
    let there = state.patched_slots.iter().position(|p| (norm_path(&p.target_rel), p.slot_offset) == place);
    let elsewhere = state.patched_slots.iter().any(|p| p.owner_mod == OWNER);
    match there.map(|at| &mut state.patched_slots[at]) {
        Some(there) if there.owner_mod == OWNER => there.written_sha256 = sha256_bytes(&patch.bytes),
        // A mod that brings the texts of the game itself has them as it wants.
        Some(_) => return Ok(()),
        None if elsewhere => bail!("the names are in another file"),
        None => {
            let dirs = StateDirs::create(state_dir)?;
            patch.orig_chunk = read_slot_chunk(&game_dir.join(&patch.target_rel), &patch.slot)?;
            let file = format!("s{}_names_slots.bak", state.next_stack_idx());
            let mut new = backup_patched_slots(&dirs.backups, &file, std::slice::from_ref(&patch), OWNER)?.remove(0);
            new.seq = state.last_seq() + 1;
            new.wad_layout = wad_layout(&game_dir.join(&patch.target_rel))?;
            state.patched_slots.push(new);
        }
    }
    state.names = names;
    // First the record: a write that does not finish is then put back like one that did.
    write_state(&state_file(state_dir), &state)?;
    write_stock_slot_patches(&game_dir, &[patch])
}

/// Whether one of the files `writes` (WAD, path hash) goes where the names are.
pub(super) fn are_in_the_way(state: &ActiveState, index: &GameIndex, writes: &[(String, u64)]) -> bool {
    state.patched_slots.iter().filter(|p| p.owner_mod == OWNER).any(|p| {
        let wad = norm_path(&p.target_rel);
        let is_it =
            |h: &u64| index.toc(&wad).is_ok_and(|toc| toc.get(*h).is_some_and(|e| e.off as u64 == p.slot_offset));
        writes.iter().any(|(w, h)| norm_path(w) == wad && is_it(h))
    })
}

/// Put the game's own names back.
pub(crate) fn hide_names(state_dir: &Path) -> Result<()> {
    let Some(mut state) = load_state(state_dir)? else { return Ok(()) };
    let Some(at) = state.patched_slots.iter().position(|p| p.owner_mod == OWNER) else { return Ok(()) };
    if is_league_running() {
        bail!("League of Legends.exe is currently running! Close the game before changing names.");
    }
    let run = restore_records(Path::new(&state.game_dir), &[], &state.patched_slots[at..=at]);
    if run.failures.is_empty() {
        state.patched_slots.remove(at);
        state.names.clear();
        write_state(&state_file(state_dir), &state)?;
    }
    run.drop_obsolete();
    run.result().map(|_| ())
}
