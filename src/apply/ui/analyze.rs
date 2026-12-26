//! What the part places and how, before any container is chosen: in place, in a container slot or in a
//! font slot nothing uses.

use super::claim::Claim;
use super::fonts::{is_font, unused_font_slots, FontSlot};
use super::rehost::rehost_stock_bins;
use super::targets::{edit_targets, Edited};
use super::{entry_label, stock_owners, BinUnit, FileUnit, UiEnv};
use crate::files::norm_path;
use crate::formats::gamedata::{list_lines, GameDataModule};
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::is_prop_like;
use crate::game::index::GameIndex;
use crate::packing::fit::{bank_ref_growth, fit, fit_slot, PayloadKind, PayloadSize, SlotDims};
use crate::packing::pathsynth::{MAX_BANK_STEM, MIN_BANK_STEM};
use crate::planning::overrides::{bank_id, in_place_fit_grown, referencing_banks, PlanEnv};
use anyhow::{bail, Result};
use rayon::prelude::*;
use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// The part of the plan that does not depend on the containers.
pub(super) struct Analysis {
    /// BINs at stock paths (edited targets, mod overrides, stock BINs that follow a moved file).
    pub(super) bins: Vec<BinUnit>,
    /// BINs that go to a container slot and are named by their references there: the mod's at new paths,
    /// and data overrides too large for their slot.
    pub(super) new_bins: Vec<FileUnit>,
    /// Other files written over their stock slots.
    pub(super) in_place: Vec<FileUnit>,
    /// Other files that go to a container slot.
    pub(super) relocs: Vec<FileUnit>,
    /// Fonts hosted in unused stock font slots.
    pub(super) fonts: Vec<FileUnit>,
    /// Unused stock font slots (only looked for when `fonts` is not empty).
    pub(super) font_slots: Vec<FontSlot>,
    pub(super) warnings: Vec<String>,
    pub(super) summary: Vec<String>,
    /// Sizes of BINs by content hash, shared by every plan (see [`super::place::measure_bin`]).
    pub(super) measured: Mutex<HashMap<u64, PayloadSize>>,
}

/// `loaded`: exactly the entries [`super::ui_claim`] returned. Fails when an edit cannot be applied or a
/// file cannot be placed.
pub(super) fn analyze(loaded: &LoadedMod, modules: &[GameDataModule], env: &UiEnv) -> Result<Analysis> {
    let index = env.index;
    let Edited { mounted, not_stock, bins, target_wads, claim, mut warnings, mut summary } =
        edit_targets(loaded, modules, env)?;
    let unclaimed: Vec<String> = loaded
        .entries
        .iter()
        .filter(|e| !claim.hashes.contains(&e.path_hash))
        .map(|e| format!("{}/{}", e.wad, entry_label(e)))
        .collect();
    if !unclaimed.is_empty() {
        bail!(
            "UNHANDLED: {} mod file(s) not referenced by a patched target BIN were handed to the UI game_data part (internal partition error):\n{}",
            unclaimed.len(),
            list_lines(&unclaimed, 20)
        );
    }

    let excluded: Vec<&str> = not_stock.iter().map(String::as_str).collect();
    let Sorted { mut bins, new_bins, mut in_place, mut relocs, fonts } = sort_files(&claim, bins, index, &excluded)?;
    let refs_env = LazyCell::new(|| PlanEnv::new(index, env.locale, not_stock.clone()));
    if relocs.iter().any(|u| bank_id(&u.data).is_some()) {
        pull_referencing_banks(&mut relocs, &mut in_place, &claim, &target_wads, &refs_env)?;
    }

    let moved: Vec<&FileUnit> =
        relocs.iter().chain(&fonts).chain(&new_bins).filter(|u| !u.stock_owners.is_empty()).collect();
    if !moved.is_empty() {
        let before = bins.len();
        warnings.extend(rehost_stock_bins(&refs_env, &moved, &target_wads, !fonts.is_empty(), &mut bins)?);
        summary.extend(bins[before..].iter().map(|b| format!("rehost {}", b.label)));
    }

    let font_slots = if fonts.is_empty() {
        Vec::new()
    } else {
        let taken: HashSet<u64> = in_place.iter().map(|u| u.hash).chain(bins.iter().map(|b| b.hash)).collect();
        unused_font_slots(index, env.locale, &not_stock, &mounted, &taken)?
    };
    Ok(Analysis {
        bins,
        new_bins,
        in_place,
        relocs,
        fonts,
        font_slots,
        warnings,
        summary,
        measured: Mutex::new(HashMap::new()),
    })
}

/// The files of a part by what is done with them (see the fields of [`Analysis`]).
struct Sorted {
    bins: Vec<BinUnit>,
    new_bins: Vec<FileUnit>,
    in_place: Vec<FileUnit>,
    relocs: Vec<FileUnit>,
    fonts: Vec<FileUnit>,
}

/// Decide where every claimed file goes. `targets`: the edited target BINs.
fn sort_files(claim: &Claim, targets: Vec<BinUnit>, index: &GameIndex, not_stock: &[&str]) -> Result<Sorted> {
    let units: Vec<FileUnit> = claim
        .files
        .par_iter()
        .map(|e| FileUnit {
            label: entry_label(e),
            hash: e.path_hash,
            kind: PayloadKind::detect(&e.data),
            size: PayloadSize::measure(&e.data),
            data: e.data.clone(),
            stock_owners: stock_owners(index, e.path_hash, not_stock),
        })
        .collect();
    let mut out =
        Sorted { bins: Vec::new(), new_bins: Vec::new(), in_place: Vec::new(), relocs: Vec::new(), fonts: Vec::new() };
    let mut bins = targets;
    let mut refusals: Vec<String> = Vec::new();
    for u in units {
        if is_prop_like(&u.data) {
            if u.stock_owners.is_empty() {
                out.new_bins.push(u);
            } else {
                bins.push(BinUnit {
                    label: u.label,
                    hash: u.hash,
                    owners: u.stock_owners,
                    bytes: u.data,
                    stock: false,
                });
            }
            continue;
        }
        // A bank is retargeted to its slot's file stem when stored, so in place needs its real path.
        let bank_without_path = u.kind == PayloadKind::Bank && !u.label.to_ascii_lowercase().ends_with(".bnk");
        let fits_in_place = !u.stock_owners.is_empty()
            && !bank_without_path
            && u.stock_owners.iter().all(|(_, e)| fit(&u.size, SlotDims::from(e)).is_ok());
        if fits_in_place {
            out.in_place.push(u);
        } else if !claim.refs.can_follow(u.hash) {
            let why = if u.stock_owners.is_empty() { "it is a new path" } else { "it does not fit its stock slot" };
            refusals.push(format!(
                "{}: only referenced implicitly (resolution variant or bank sibling of a referenced path), so it must be written in place, but {why}",
                u.label
            ));
        } else if is_font(&u.data) {
            out.fonts.push(u);
        } else {
            out.relocs.push(u);
        }
    }
    if !refusals.is_empty() {
        bail!("mod file(s) cannot be placed:\n{}", list_lines(&refusals, 20));
    }
    // A data override (`PTCH`) cannot be hosted behind a stub: the game rejects a `PROP` in its place, and
    // hangs on a `PTCH` with dependencies. The BINs that name it do so by hash (`KIND_FILE`), so one that
    // is too large for its slot moves like any other file, and they are rewritten to name the new place.
    for b in bins {
        let fits = || b.owners.iter().all(|(_, e)| fit_slot(&b.bytes, SlotDims::from(e)).is_ok());
        if b.bytes.starts_with(b"PTCH") && !fits() {
            out.new_bins.push(FileUnit {
                label: b.label,
                hash: b.hash,
                kind: PayloadKind::Prop,
                size: PayloadSize::measure(&b.bytes),
                data: b.bytes,
                stock_owners: b.owners,
            });
        } else {
            out.bins.push(b);
        }
    }
    Ok(out)
}

/// A relocated Wwise bank takes the ID of its new name, so every bank loading it by its old ID
/// must follow: pulls in stock banks (`RefRole::Rewrite`) and promotes in-place banks that outgrow
/// their stock slots once remapped, transitively. Refuses when a referencing stock bank cannot
/// safely be rewritten (`RefRole::Keep`).
fn pull_referencing_banks(
    relocs: &mut Vec<FileUnit>,
    in_place: &mut Vec<FileUnit>,
    claim: &Claim,
    target_wads: &[String],
    env: &PlanEnv,
) -> Result<()> {
    let not_stock: Vec<&str> = env.excluded_wads.iter().map(String::as_str).collect();
    loop {
        let moved: Vec<(String, u64, u32, String)> = relocs
            .iter()
            .filter_map(|u| {
                let id = bank_id(&u.data)?;
                let owners: Vec<String> = if u.stock_owners.is_empty() {
                    target_wads.to_vec()
                } else {
                    u.stock_owners.iter().map(|o| o.0.clone()).collect()
                };
                Some(owners.into_iter().map(move |o| (o, u.hash, id, u.label.clone())))
            })
            .flatten()
            .collect();
        if moved.is_empty() {
            break;
        }
        let moved_ids: HashSet<u32> = moved.iter().map(|m| m.2).collect();
        let mut changed = false;

        // Re-check in-place banks referencing any moved bank ID.
        let mut idx = 0usize;
        while idx < in_place.len() {
            if in_place[idx].kind == PayloadKind::Bank {
                let (g, shrink) = bank_ref_growth(&in_place[idx].data, &moved_ids, MIN_BANK_STEM, MAX_BANK_STEM);
                if g.occurrences > 0 {
                    let fits = in_place[idx]
                        .stock_owners
                        .iter()
                        .all(|(_, e)| in_place_fit_grown(&in_place[idx].data, e, g, shrink).is_ok());
                    if !fits {
                        let u = in_place.remove(idx);
                        relocs.push(u);
                        changed = true;
                        continue;
                    }
                }
            }
            idx += 1;
        }

        let mut overridden: HashSet<(String, u64)> = claim
            .hashes
            .iter()
            .flat_map(|&h| env.index.owners_of_excluding(h, &not_stock).into_iter().map(move |rel| (norm_path(rel), h)))
            .collect();
        for u in relocs.iter().chain(in_place.iter()) {
            for (rel, _) in &u.stock_owners {
                overridden.insert((norm_path(rel), u.hash));
            }
        }
        let query: Vec<(&str, &[u64], u32)> =
            moved.iter().map(|(o, h, id, _)| (o.as_str(), std::slice::from_ref(h), *id)).collect();
        let refs = referencing_banks(env, &query, &overridden, &|_, _, _| false)?;
        if !refs.blocked.is_empty() {
            let blocked: Vec<String> =
                refs.blocked.into_iter().map(|(q, why)| format!("{}: {why}", moved[q].3)).collect();
            bail!("mod file(s) cannot be placed:\n{}", list_lines(&blocked, 20));
        }
        let mut seen: HashSet<u64> = relocs.iter().chain(in_place.iter()).map(|u| u.hash).collect();
        for (bank, _) in refs.rewrite {
            if !seen.insert(bank.bin_path_hash) {
                continue;
            }
            let data = env.index.read_entry(&bank.wad_rel, &bank.toc_entry)?;
            let owners = stock_owners(env.index, bank.bin_path_hash, &not_stock);
            relocs.push(FileUnit {
                label: format!("stock bank {:016x}", bank.bin_path_hash),
                hash: bank.bin_path_hash,
                size: PayloadSize::measure(&data),
                data,
                kind: PayloadKind::Bank,
                stock_owners: owners,
            });
            changed = true;
        }
        if !changed {
            break;
        }
    }

    let final_ids: HashSet<u32> = relocs.iter().filter_map(|u| bank_id(&u.data)).collect();
    if !final_ids.is_empty() {
        for u in relocs.iter_mut() {
            if u.kind != PayloadKind::Bank {
                continue;
            }
            let (g, shrink) = bank_ref_growth(&u.data, &final_ids, MIN_BANK_STEM, MAX_BANK_STEM);
            if g.occurrences > 0 {
                u.size = PayloadSize::measure(&u.data).grown_with_shrink(g, shrink);
            }
        }
    }
    Ok(())
}
