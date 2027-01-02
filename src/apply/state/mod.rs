//! What is applied to the game: writing it, recording it, and taking it off again.
//!
//! - `part`: one part of a mod, from the slots it is given to its exact bytes ([`PartPlanner`], implemented
//!   by `apply::{skin, map, ui, shaders, generic}`);
//! - `applier`: [`Applier`] writes planned mods, part by part (`write_part`), or in a dry run to copies, for
//!   the developer examples and the tests (`dry_run`);
//! - `backup`, `container`: the backups made first, and the files written (`built_ahead`: some of them before);
//! - `restore`, `remove`: writing the backups back, for all mods or one;
//! - `schema`: the persisted state (`active_state.json`), with the `directives` each mod was applied with;
//! - `names`: the names shown for the skins that are applied, one slot for all of them;
//! - `query`: what the app asks about it;
//! - `index`: the install read as if no mod was applied.

use crate::catalog::{Catalog, ContainerWad};
use crate::files::norm_path;
use crate::game::index::GameIndex;
use std::collections::HashSet;

mod applier;
mod backup;
mod built_ahead;
mod container;
mod directives;
mod dry_run;
mod index;
mod league;
mod names;
mod part;
mod query;
mod remove;
mod restore;
mod schema;
mod write_part;

pub use applier::ApplyOutcome;
pub(crate) use applier::{use_synth_cache, Applier};
use backup::{backup_patched_slots, backup_replaced_wad, commit_state, swap_in_built_wads, BuiltMount};
pub(crate) use built_ahead::{build_ahead, forget_built_ahead, not_built, Shelf};
use container::{
    copy_to_new, read_slot_chunk, sha256_file_patched, slot_bytes, write_slots_in_place, write_stock_slot_patches,
    StateDirs,
};
pub(crate) use container::{ensure_container_cached, written_offsets, SlotWrite, StockSlotPatch};
pub(crate) use directives::{mod_content_id, AppliedRecord};
pub use directives::{ApplyDirectives, ModDirectives, PartDirectives};
use index::other_game_dir;
pub use index::stock_index;
pub(crate) use index::{applied_to_other_game_dir, pristine_index};
pub(crate) use league::{find_processes, is_league_running, league_client, loaded_at};
pub(crate) use names::{hide_names, show_names, shown_names};
pub use part::PartRequirements;
pub(crate) use part::{
    container_warnings, container_writes, view_tocs, ContainerPayload, PartPlanner, PlannedPart, PreparedPart,
};
pub use query::read_active_mod_mounts;
pub(crate) use query::{
    applied_by_another_copy, changed_files, game_patch_notice, lost_files, read_active_mods, read_applied_records,
    read_mods_in_game, read_skipped_files, state_problem,
};
pub use remove::{remove_mod, restore_all};
use schema::{joined_names, read_state_lenient, remove_file_quiet, state_file, write_state};
pub(crate) use schema::{
    load_state, ActiveState, AppliedModEntry, PatchedSlotBackup, PiggybackSlot, ReplacedWadBackup,
};

/// The WADs a container must never be mounted over, because they hold stock slots patched in place, by
/// an active mod of `state` or by a `planned` in-place write (the WAD paths written by other parts of
/// the same mod, or by the other mods solved together). A container there would hide those slots, and
/// its "original" backup would capture patched bytes. Normalized Game-relative paths.
pub(crate) fn wads_with_patched_slots<S: AsRef<str>>(
    state: Option<&ActiveState>,
    planned: impl IntoIterator<Item = S>,
) -> HashSet<String> {
    let mut out: HashSet<String> = planned.into_iter().map(|w| norm_path(w.as_ref())).collect();
    if let Some(st) = state {
        out.extend(st.patched_slots.iter().map(|p| norm_path(&p.target_rel)));
    }
    out
}

#[cfg(test)]
pub(crate) mod tests;
