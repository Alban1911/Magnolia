//! Taking mods off the game again: all of them, or one from the middle of the stack.

use super::restore::{restore_records, RecordKey, RestoreRun};
use super::schema::{state_file, write_state};
use super::*;
use crate::files::norm_path;
use anyhow::{bail, Result};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

/// Refuse to restore when the League folder the mods were applied to is gone (e.g. an unplugged
/// drive): every target would read as missing and every backup would be dropped.
fn ensure_game_reachable(state: &ActiveState, state_dir: &Path) -> Result<()> {
    if Path::new(&state.game_dir).join("DATA").join("FINAL").is_dir() {
        return Ok(());
    }
    bail!(
        "The League folder the mods were applied to ({}) cannot be found: nothing was restored and every backup in {} is kept. \
         Reconnect that folder, or repair the game in the Riot client and delete {}.",
        state.game_dir,
        state_dir.join("backups").display(),
        state_file(state_dir).display()
    )
}

/// Replace the mod list of `state` (and the legacy single-mod fields derived from it).
fn set_mods(state: &mut ActiveState, mods: Vec<AppliedModEntry>) {
    state.mod_name = joined_names(&mods);
    if let Some(first) = mods.first() {
        state.mod_path = first.mod_path.clone();
        state.champion = first.champion.clone();
        state.skin_id = first.skin_id;
    }
    state.applied_mods = mods;
}

/// The state after a full restore that failed for some records: only those records, and the mods
/// that own them (all mods when a record has no owner tag). Their apply records are dropped: they
/// are only partly on disk now, so the GUI never takes them for applied as planned.
fn keep_failed(mut state: ActiveState, run: &RestoreRun) -> ActiveState {
    let mut k = run.keep_wads.iter();
    state.replaced_wads.retain(|_| *k.next().unwrap_or(&false));
    let mut k = run.keep_slots.iter();
    state.patched_slots.retain(|_| *k.next().unwrap_or(&false));
    let owners: HashSet<String> = state
        .replaced_wads
        .iter()
        .map(|r| norm_path(&r.owner_mod))
        .chain(state.patched_slots.iter().map(|p| norm_path(&p.owner_mod)))
        .collect();
    let mods: Vec<AppliedModEntry> =
        state.mods_list().into_iter().filter(|m| owners.contains(&norm_path(&m.mod_path))).collect();
    if !owners.contains("") && !mods.is_empty() {
        set_mods(&mut state, mods);
    }
    state.applied_records.clear();
    let kept: HashSet<String> = state.mods_list().iter().map(|m| norm_path(&m.mod_path)).collect();
    state.skipped_files.retain(|k, _| kept.contains(k));
    state
}

/// Restore every applied mod and delete the state. Each backup is written back only if its target
/// still holds what Magnolia wrote (or an interrupted write of it); targets the game changed since
/// (patch, repair) are left alone and their stale backups dropped. Returns one warning per skipped
/// target. Records that cannot be restored (missing or damaged backup, I/O error) do not stop the
/// others: they stay in the state with their backups, and the call fails listing them.
pub fn restore_all(state_dir: &Path) -> Result<Vec<String>> {
    let Some(state) = load_state(state_dir)? else {
        println!("No active mod applied (game files are stock).");
        return Ok(Vec::new());
    };
    if is_league_running() {
        bail!("League of Legends.exe is currently running! Close the game before restoring.");
    }
    ensure_game_reachable(&state, state_dir)?;
    let st_path = state_file(state_dir);
    let run = restore_records(Path::new(&state.game_dir), &state.replaced_wads, &state.patched_slots);
    if run.failures.is_empty() {
        fs::remove_file(&st_path)?;
    } else {
        write_state(&st_path, &keep_failed(state, &run))?;
    }
    run.drop_obsolete();
    let res = run.result();
    match &res {
        Ok(w) if w.is_empty() => println!("All game files restored to 100% verified stock!"),
        Ok(w) => println!("Restore finished; {} target(s) skipped because the game changed them.", w.len()),
        Err(_) => println!("Restore incomplete: some files could not be restored (see the error)."),
    }
    res
}

/// Whether a record of the mod `owns` matches was followed, on the same WAD, by another mod's
/// record that depends on its bytes: a container mounted over a WAD it patched in place, a slot
/// patched in a WAD whose container it mounted, or the same slot patched again. Such a mod cannot
/// be unwound alone (the later record's backup holds its bytes).
fn entangled_with_later_mods(state: &ActiveState, owns: &dyn Fn(&str) -> bool) -> bool {
    struct Record {
        key: RecordKey,
        /// `None`: the whole WAD.
        slot: Option<u64>,
        mine: bool,
    }
    let mut by_wad: HashMap<String, Vec<Record>> = HashMap::new();
    for (i, rw) in state.replaced_wads.iter().enumerate() {
        let record = Record { key: RecordKey::of_wad(rw, i), slot: None, mine: owns(&rw.owner_mod) };
        by_wad.entry(norm_path(&rw.target_rel)).or_default().push(record);
    }
    for (i, ps) in state.patched_slots.iter().enumerate() {
        let record = Record { key: RecordKey::of_slot(ps, i), slot: Some(ps.slot_offset), mine: owns(&ps.owner_mod) };
        by_wad.entry(norm_path(&ps.target_rel)).or_default().push(record);
    }
    by_wad.values().any(|recs| {
        recs.iter().filter(|a| a.mine).any(|a| {
            recs.iter().any(|b| !b.mine && b.key > a.key && (a.slot.is_none() || b.slot.is_none() || a.slot == b.slot))
        })
    })
}

/// Whether the mod `owns` matches can be taken off without touching the other mods: `state` says whose
/// every file is, and nothing applied later builds on what the mod wrote.
fn can_leave_alone(state: &ActiveState, owns: &dyn Fn(&str) -> bool) -> bool {
    // Older states do not name the owners.
    if state.patched_slots.iter().any(|p| p.owner_mod.is_empty())
        || state.replaced_wads.iter().any(|r| r.owner_mod.is_empty())
    {
        return false;
    }
    // Slots without a tag are the owner's in states that tagged guests only, and anyone's in older
    // ones. The owner of a container leaves on its own when nobody else has files in it for certain.
    let shared =
        |rw: &ReplacedWadBackup| rw.built_sha256.is_empty() || rw.piggyback.iter().any(|p| !owns(&p.owner_mod));
    if state.replaced_wads.iter().any(|rw| !rw.all_slots_tagged() && owns(&rw.owner_mod) && shared(rw)) {
        return false;
    }
    !entangled_with_later_mods(state, owns)
}

/// Take one mod off without touching the others: only its patched slots and the containers no other mod
/// has files in are restored. Returns whether it was removed (`false`: another mod depends on bytes it
/// wrote, or an older state does not say whose they are, so the caller has to restore everything and
/// apply the others again), with one warning per target left alone because the game changed it. Records
/// that cannot be restored stay in the state (the mod stays listed) and the call fails listing them.
///
/// The mod is matched by path (by name only for legacy entries recorded without a path).
pub fn remove_mod(state_dir: &Path, mod_path: &str, mod_name: &str) -> Result<(bool, Vec<String>)> {
    let Some(mut state) = load_state(state_dir)? else {
        return Ok((true, Vec::new()));
    };
    if is_league_running() {
        bail!("League of Legends.exe is currently running! Close the game before modifying mods.");
    }
    let mods = state.mods_list();
    let path = norm_path(mod_path);
    let matches_mod = |m: &AppliedModEntry| -> bool {
        if m.mod_path.is_empty() {
            !mod_name.is_empty() && m.mod_name.eq_ignore_ascii_case(mod_name)
        } else {
            norm_path(&m.mod_path) == path
        }
    };
    let Some(target_entry) = mods.iter().find(|m| matches_mod(m)) else {
        return Ok((true, Vec::new()));
    };
    if mods.len() <= 1 {
        return Ok((true, restore_all(state_dir)?));
    }
    let target_owner_norm = norm_path(&target_entry.mod_path);
    let owns = |owner: &str| -> bool { !owner.is_empty() && norm_path(owner) == target_owner_norm };
    if !can_leave_alone(&state, &owns) {
        return Ok((false, Vec::new()));
    }
    ensure_game_reachable(&state, state_dir)?;

    // A container goes when no other mod has files in it (this mod's own slots are simply left:
    // nothing names them once its stock slots are restored).
    let goes = |rw: &ReplacedWadBackup| -> bool {
        // Slots without a tag: the owner's.
        if rw.piggyback.is_empty() || !rw.all_slots_tagged() {
            owns(&rw.owner_mod)
        } else {
            rw.piggyback.iter().all(|p| owns(&p.owner_mod))
        }
    };
    let leaving: Vec<bool> = state.replaced_wads.iter().map(goes).collect();
    let my_wads: Vec<ReplacedWadBackup> =
        state.replaced_wads.iter().zip(&leaving).filter(|(_, l)| **l).map(|(r, _)| r.clone()).collect();
    let my_slots: Vec<PatchedSlotBackup> = state.patched_slots.iter().filter(|p| owns(&p.owner_mod)).cloned().collect();
    let run = restore_records(Path::new(&state.game_dir), &my_wads, &my_slots);
    let failed = !run.failures.is_empty();

    let mut leaving = leaving.into_iter();
    let mut keep = run.keep_wads.iter();
    state.replaced_wads.retain_mut(|rw| {
        if leaving.next() == Some(true) {
            return keep.next() == Some(&true);
        }
        if !failed {
            // The removed mod's slots in the containers that stay are no longer referenced (its
            // stock slots were restored above): free exactly those offsets.
            rw.forget_piggyback_of(owns);
        }
        true
    });
    let mut keep = run.keep_slots.iter();
    state.patched_slots.retain(|ps| !owns(&ps.owner_mod) || keep.next() == Some(&true));

    // A mod that could not be fully removed stays listed, without its apply record (it is only
    // partly on disk now).
    state.applied_records.remove(&target_owner_norm);
    if !failed {
        state.skipped_files.remove(&target_owner_norm);
        let left = mods.iter().filter(|m| !matches_mod(m)).cloned().collect();
        set_mods(&mut state, left);
    }
    let st_path = state_file(state_dir);
    if state.applied_mods.is_empty() {
        fs::remove_file(&st_path)?;
    } else {
        write_state(&st_path, &state)?;
    }
    run.drop_obsolete();
    run.result().map(|w| (true, w))
}
