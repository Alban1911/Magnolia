//! Which mod files the map part places, and over what.

use super::{InPlaceWrite, StockTarget};
use crate::files::norm_path;
use crate::formats::gamedata::GameDataModule;
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::game::index::GameIndex;
use crate::packing::fit::{fit, NoFit, PayloadKind, PayloadSize};
use crate::packing::pack::is_mode_map_wad;
use crate::packing::slotprep::prepare_for_slot;
use anyhow::{bail, Result};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

/// The mod files the map part places.
pub(super) struct Claims<'a> {
    /// In-place overrides of existing map WAD entries (one per stored chunk).
    pub(super) writes: Vec<InPlaceWrite<'a>>,
    /// Mod files that replace a game_data target BIN (key: lowercase WAD, hash): the edits apply
    /// on top of them instead of the stock BIN.
    pub(super) edit_bases: HashMap<(String, u64), &'a [u8]>,
    /// Indices of the mod entries this part places (sorted).
    pub(super) claimed_entries: Vec<usize>,
    /// `(file label, reason)` for map files that cannot be placed by any part (two different
    /// payloads for one stored chunk).
    pub(super) errors: Vec<(String, String)>,
    pub(super) warnings: Vec<String>,
}

/// The files of a mod its map `game_data.yaml` part takes (indices into `loaded.entries`, sorted): files
/// replacing a game_data target (the edits apply on top of them) and files overriding an existing entry of
/// a game-mode map WAD that fit their own slot (written in place). Every other entry is left to the
/// file-override part, which relocates what does not fit. Read-only; `classify::split_mod` hands the part
/// exactly these entries.
pub(crate) fn map_claim(
    loaded: &LoadedMod,
    modules: &[GameDataModule],
    index: &GameIndex,
    excluded: &[&str],
) -> Result<Vec<usize>> {
    let target_keys: HashSet<(String, u64)> = modules
        .iter()
        .flat_map(|m| {
            index.owners_of_excluding(m.target_hash, excluded).into_iter().map(move |w| (norm_path(w), m.target_hash))
        })
        .collect();
    let claims = claim_mod_files(loaded, index, excluded, &target_keys)?;
    if !claims.errors.is_empty() {
        bail!(unhandled_error(&claims.errors));
    }
    Ok(claims.claimed_entries)
}

/// Decide, for every mod file, whether the map part places it: files overriding an existing entry
/// of a game-mode map WAD that fits its own slot (written in place), and files replacing a
/// game_data target (edited, then written with it). Everything else is left to other parts.
pub(super) fn claim_mod_files<'a>(
    loaded: &'a LoadedMod,
    index: &GameIndex,
    excluded: &[&str],
    targets: &HashSet<(String, u64)>,
) -> Result<Claims<'a>> {
    let mut c = Claims {
        writes: Vec::new(),
        edit_bases: HashMap::new(),
        claimed_entries: Vec::new(),
        errors: Vec::new(),
        warnings: Vec::new(),
    };
    // Stored chunk (lowercase WAD, offset) -> (target, mod entry indices).
    let mut groups: BTreeMap<(String, u32), (StockTarget, Vec<usize>)> = BTreeMap::new();
    // Per entry: (locations, locations this part places).
    let mut placed: HashMap<usize, (usize, usize)> = HashMap::new();
    for (i, e) in loaded.entries.iter().enumerate() {
        let locs = locate_entry(index, &e.wad, e.path_hash, excluded);
        // New paths and files of non-map WADs belong to the file-override part.
        if locs.is_empty() || locs.iter().any(|w| !is_mode_map_wad(w)) {
            continue;
        }
        placed.insert(i, (locs.len(), 0));
        for w in locs {
            let key = (norm_path(&w), e.path_hash);
            if targets.contains(&key) {
                c.edit_bases.insert(key, e.data.as_slice());
                placed.get_mut(&i).expect("entry located").1 += 1;
                continue;
            }
            let toc = index.toc(&w)?;
            let entry = *toc.get(e.path_hash).expect("located WAD holds the hash");
            let al = index.chunk_aliases(&w, &entry)?;
            groups
                .entry((norm_path(&w), entry.off))
                .or_insert_with(|| (StockTarget { wad_rel: w.clone(), entry, aliases: al }, Vec::new()))
                .1
                .push(i);
        }
    }
    for (target, mut idxs) in groups.into_values() {
        if idxs.iter().any(|&i| loaded.entries[i].data != loaded.entries[idxs[0]].data) {
            // Files shipped as they are in the game ask for nothing: only the others are written.
            let stock = index.readers();
            idxs.retain(|&i| {
                let e = &loaded.entries[i];
                let same = stock.holds(&target.wad_rel, &target.entry, &e.data);
                if same {
                    placed.get_mut(&i).expect("entry located").1 += 1;
                }
                !same
            });
        }
        let first = &loaded.entries[idxs[0]];
        let labels: Vec<String> = idxs.iter().map(|&i| entry_label(&loaded.entries[i])).collect();
        let joined = labels.join(" + ");
        if idxs.iter().any(|&i| loaded.entries[i].data != first.data) {
            c.errors.push((
                joined,
                format!("these files share one stored chunk in {} but have different content", target.wad_rel),
            ));
            continue;
        }
        let hashes: Vec<u64> = idxs.iter().map(|&i| loaded.entries[i].path_hash).collect();
        // What does not fit its own slot is left to the file-override part (relocation).
        if let Ok(aligned) = fits_in_place(&first.data, &target, &joined) {
            note_shared_chunk(&target, &hashes, &joined, &mut c.warnings);
            for i in &idxs {
                placed.get_mut(i).expect("entry located").1 += 1;
            }
            c.writes.push(InPlaceWrite {
                target,
                label: joined,
                payload: Cow::Borrowed(first.data.as_slice()),
                aligned,
            });
        }
    }
    // An entry is this part's when every location of it is placed here; one placed in some map
    // WADs but not in others cannot be split between two parts.
    for (i, (locs, done)) in placed {
        if done == locs {
            c.claimed_entries.push(i);
        } else if done > 0 {
            c.errors.push((
                entry_label(&loaded.entries[i]),
                format!("fits its own slot in {done} of the {locs} map WADs holding it, not in the others"),
            ));
        }
    }
    c.claimed_entries.sort_unstable();
    Ok(c)
}

/// Installed WAD(s) holding `hash` for a mod file filed under `wad_name`: the named WAD when it is
/// installed (and not a mounted container) and holds the hash, else every WAD that holds it.
pub(super) fn locate_entry(index: &GameIndex, wad_name: &str, hash: u64, excluded: &[&str]) -> Vec<String> {
    if let Some(rel) = index.rel(wad_name) {
        let is_excluded = excluded.iter().any(|x| norm_path(x) == norm_path(rel));
        if !is_excluded && index.toc(rel).is_ok_and(|t| t.contains(hash)) {
            return vec![rel.to_string()];
        }
    }
    index.owners_of_excluding(hash, excluded).into_iter().map(str::to_string).collect()
}

/// Warn when writing a chunk in place also changes paths the mod does not override.
pub(super) fn note_shared_chunk(t: &StockTarget, written: &[u64], label: &str, warnings: &mut Vec<String>) {
    let others: Vec<String> = t.aliases.iter().filter(|h| !written.contains(h)).map(|h| format!("{h:016x}")).collect();
    if !others.is_empty() {
        warnings.push(format!(
            "{label}: {} stores the same data under {} other path(s) ({}); writing it in place changes them too",
            t.wad_rel,
            others.len(),
            others.join(", ")
        ));
    }
}

pub(super) fn entry_label(e: &ModEntry) -> String {
    match &e.path_hint {
        Some(p) => format!("{}:{p}", e.wad),
        None => format!("{}:{:016x}", e.wad, e.path_hash),
    }
}

/// `UNHANDLED:` error listing up to 20 items, then a count.
pub(super) fn unhandled_error(items: &[(String, String)]) -> String {
    let mut s = format!("UNHANDLED: the map path cannot place {} item(s): ", items.len());
    let shown: Vec<String> = items.iter().take(20).map(|(l, why)| format!("{l} ({why})")).collect();
    s.push_str(&shown.join("; "));
    if items.len() > 20 {
        s.push_str(&format!("; … and {} more", items.len() - 20));
    }
    s
}

/// Does `payload` fit `target`'s own slot? [`fit`] decides every size rule. When only the compressed
/// size is in the way, the real aligner decides: `fit`'s padding bound is deliberately pessimistic
/// (it rejects placements the aligner can do), and for an in-place write there is exactly one slot
/// to try, while a wrong "no" would force a split or a relocation. Returns the aligned bytes when the
/// aligner had to prove the fit (`None` when `fit` alone said yes).
pub(super) fn fits_in_place(payload: &[u8], target: &StockTarget, label: &str) -> Result<Option<Vec<u8>>, NoFit> {
    match fit(&PayloadSize::measure(payload), target.slot_dims()) {
        Ok(_) => Ok(None),
        Err(e @ NoFit::CompressedTooLarge { .. }) => {
            prepare_for_slot(payload, PayloadKind::detect(payload), &target.entry, label).map(Some).map_err(|_| e)
        }
        Err(e) => Err(e),
    }
}
