//! What the app asks about the applied mods: their lists, and the notices it shows.

use super::container::{read_at, sha256_bytes, wad_layout};
use super::directives::AppliedRecord;
use super::index::same_dir;
use super::schema::{load_state, read_state_lenient, state_file, ActiveState, AppliedModEntry, PatchedSlotBackup};
use crate::files::norm_path;
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};

/// `Some(message)` when the state file exists but cannot be read (see [`load_state`]): the GUI
/// shows it instead of reading "no mods applied".
pub(crate) fn state_problem(state_dir: &Path) -> Option<String> {
    load_state(state_dir).err().map(|e| format!("{e:#}"))
}

/// The applied mods, oldest first. Mods installed as one are one, under the newest one's file.
pub(crate) fn read_active_mods(state_dir: &Path) -> Vec<AppliedModEntry> {
    read_state_lenient(state_dir).map(|s| s.mods_list()).unwrap_or_default()
}

/// Every mod that is in the game: the applied mods, each with those it was installed on top of
/// ([`AppliedRecord::under`]).
pub(crate) fn read_mods_in_game(state_dir: &Path) -> Vec<AppliedModEntry> {
    let Some(state) = read_state_lenient(state_dir) else { return Vec::new() };
    let mut out = Vec::new();
    for m in state.mods_list() {
        let under = state.applied_records.get(&norm_path(&m.mod_path)).map_or(&[][..], |r| &r.under);
        let below: Vec<AppliedModEntry> = under
            .iter()
            .map(|p| AppliedModEntry {
                mod_name: p.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                mod_path: p.to_string_lossy().into_owned(),
                ..m.clone()
            })
            .collect();
        out.push(m);
        out.extend(below);
    }
    out
}

/// The mounts whose containers hold files of each active mod (lowercased, sorted), by mod path
/// (lowercased).
pub fn read_active_mod_mounts(state_dir: &Path) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let Some(state) = read_state_lenient(state_dir) else {
        return out;
    };
    for m in state.mods_list() {
        out.entry(norm_path(&m.mod_path)).or_default();
    }
    for rw in &state.replaced_wads {
        let users: HashSet<String> = std::iter::once(&rw.owner_mod)
            .chain(rw.piggyback.iter().map(|p| &p.owner_mod))
            .filter(|o| !o.is_empty())
            .map(|o| norm_path(o))
            .collect();
        for u in users {
            out.entry(u).or_default().push(norm_path(&rw.target_rel));
        }
    }
    for v in out.values_mut() {
        v.sort();
    }
    out
}

/// How each active mod was applied (keyed by normalized mod path). Mods applied by older versions
/// have no record.
pub(crate) fn read_applied_records(state_dir: &Path) -> HashMap<String, AppliedRecord> {
    read_state_lenient(state_dir).map(|s| s.applied_records.into_iter().collect()).unwrap_or_default()
}

/// Files each active mod applied without (`ApplyOutcome::skipped`), keyed by normalized mod path.
pub(crate) fn read_skipped_files(state_dir: &Path) -> HashMap<String, Vec<String>> {
    read_state_lenient(state_dir).map(|s| s.skipped_files.into_iter().collect()).unwrap_or_default()
}

/// `Some(message)` when mods are applied and the install's patch fingerprint differs from the one
/// recorded when they were applied (the game was updated or repaired since). `None` when nothing is
/// applied, the fingerprints match, or the state predates fingerprint recording.
pub(crate) fn game_patch_notice(state_dir: &Path, current_fingerprint: &str) -> Option<String> {
    let st = read_state_lenient(state_dir)?;
    if st.game_fingerprint.is_empty() || st.game_fingerprint == current_fingerprint {
        return None;
    }
    Some(format!(
        "League was updated since your mods were applied ({} -> {}). Restoring skips every file the update replaced; mods are re-applied on the next sync.",
        fingerprint_label(&st.game_fingerprint),
        fingerprint_label(current_fingerprint)
    ))
}

/// The game files the applied mods changed, with the record of these mods: when none of them was written to,
/// the mods are where they were.
pub(crate) fn changed_files(state_dir: &Path) -> Vec<PathBuf> {
    let Some(st) = read_state_lenient(state_dir) else { return Vec::new() };
    let wads = st.replaced_wads.iter().map(|rw| &rw.target_rel).chain(st.patched_slots.iter().map(|ps| &ps.target_rel));
    let wads: BTreeSet<PathBuf> = wads.map(|rel| Path::new(&st.game_dir).join(rel)).collect();
    std::iter::once(state_file(state_dir)).chain(wads).collect()
}

/// How many game files do not hold any more what the applied mods wrote, because the Riot client put the
/// stock ones back. Reads every slot the mods wrote in stock WADs and the table of contents of every mounted
/// container.
pub(crate) fn lost_files(state_dir: &Path) -> usize {
    let Some(st) = read_state_lenient(state_dir) else { return 0 };
    let game = Path::new(&st.game_dir);
    if !game.join("DATA").join("FINAL").is_dir() {
        return 0; // restoring says so
    }
    let mut lost: HashSet<String> = st
        .replaced_wads
        .par_iter()
        .filter(|rw| {
            !rw.built_layout.is_empty()
                && wad_layout(&game.join(&rw.target_rel)).ok().as_deref() != Some(rw.built_layout.as_str())
        })
        .map(|rw| norm_path(&rw.target_rel))
        .collect();
    let mut by_wad: BTreeMap<String, Vec<&PatchedSlotBackup>> = BTreeMap::new();
    for ps in st.patched_slots.iter().filter(|ps| !ps.written_sha256.is_empty()) {
        by_wad.entry(norm_path(&ps.target_rel)).or_default().push(ps);
    }
    let gone: Vec<String> = by_wad
        .into_par_iter()
        .filter(|(_, slots)| {
            let Ok(mut f) = File::open(game.join(&slots[0].target_rel)) else { return true };
            slots.iter().any(|ps| {
                !read_at(&mut f, ps.slot_offset, ps.slot_csz).is_ok_and(|b| sha256_bytes(&b) == ps.written_sha256)
            })
        })
        .map(|(w, _)| w)
        .collect();
    lost.extend(gone);
    lost.len()
}

/// The mods another copy of Magnolia, with its state in `other`, has applied to the League folder
/// `game_dir`. Two copies must never write to one install: each would keep the other's mods as "stock".
pub(crate) fn applied_by_another_copy(other: &Path, state_dir: &Path, game_dir: &Path) -> Option<String> {
    if same_dir(other, state_dir) {
        return None;
    }
    let mine = |st: &ActiveState| {
        same_dir(Path::new(&st.game_dir), game_dir) && !(st.replaced_wads.is_empty() && st.patched_slots.is_empty())
    };
    let st = read_state_lenient(other).filter(mine)?;
    Some(format!(
        "Another copy of Magnolia has mods applied to this League folder ({}; its data is in {}). Open that copy and stop its patcher first.",
        st.mod_name,
        other.display().to_string().trim_start_matches(r"\\?\")
    ))
}

/// The human part of a `GameIndex::fingerprint()` (`<version>#<hash>` -> `<version>`).
fn fingerprint_label(fp: &str) -> &str {
    fp.split('#').next().unwrap_or(fp)
}
