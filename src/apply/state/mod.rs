//! What is applied to the game: writing it, recording it, and taking it off again.
//!
//! - `part`: one part of a mod, from the slots it is given to its exact bytes ([`PartPlanner`], implemented
//!   by `apply::{skin, map, ui, shaders, generic}`);
//! - `applier`: [`Applier`] writes planned mods, part by part (`write_part`), or in a dry run to copies, for
//!   the developer examples and the tests (`dry_run`);
//! - `backup`, `container`: the backups made first, and the files written;
//! - `restore`, `remove`: writing the backups back, for all mods or one;
//! - `schema`: the persisted state (`active_state.json`), with the `directives` each mod was applied with;
//! - `query`: what the app asks about it;
//! - `index`: the install read as if no mod was applied.

use crate::catalog::{Catalog, ContainerWad};
use crate::files::norm_path;
use crate::game::index::GameIndex;
use std::collections::HashSet;
use std::process::Command;

mod applier;
mod backup;
mod container;
mod directives;
mod dry_run;
mod index;
mod part;
mod query;
mod remove;
mod restore;
mod schema;
mod write_part;

pub use applier::ApplyOutcome;
pub(crate) use applier::{use_synth_cache, Applier};
use backup::{backup_patched_slots, backup_replaced_wad, commit_state, swap_in_built_wads, BuiltMount};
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
pub use part::PartRequirements;
pub(crate) use part::{
    container_warnings, container_writes, view_tocs, ContainerPayload, PartPlanner, PlannedPart, PreparedPart,
};
pub use query::read_active_mod_mounts;
pub(crate) use query::{
    applied_by_another_copy, game_patch_notice, game_repair_notice, read_active_mods, read_applied_records,
    read_skipped_files, state_problem,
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

/// Whether a game is running: no game file may change then. Never in unit tests: their installs are
/// made up, and must not depend on what runs on the machine.
pub(crate) fn is_league_running() -> bool {
    !cfg!(test) && find_league_process()
}

fn find_league_process() -> bool {
    let mut cmd = Command::new("tasklist");
    cmd.args(["/FI", "IMAGENAME eq League of Legends.exe", "/NH"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let Ok(out) = cmd.output() else {
        return false;
    };
    let s = String::from_utf8_lossy(&out.stdout);
    s.to_ascii_lowercase().contains("league of legends.exe")
}

#[cfg(test)]
pub(crate) mod tests;
