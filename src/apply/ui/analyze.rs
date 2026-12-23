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
use crate::packing::fit::{fit, fit_slot, PayloadKind, PayloadSize, SlotDims};
use crate::planning::overrides::{bank_id, bank_id_blockers, PlanEnv};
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
    let Sorted { mut bins, new_bins, in_place, relocs, fonts } = sort_files(&claim, bins, index, &excluded)?;
    let refs_env = LazyCell::new(|| PlanEnv::new(index, env.locale, not_stock.clone()));
    let banks: Vec<(&FileUnit, u32)> = relocs.iter().filter_map(|u| Some((u, bank_id(&u.data)?))).collect();
    if !banks.is_empty() {
        check_bank_ids(&banks, &claim, &target_wads, &refs_env)?;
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

/// A relocated Wwise bank (`banks`: each with its ID) takes the ID of its new name, and the mod's banks
/// are changed to load it by that. Refused when a stock bank loads it by its old ID: it cannot follow
/// (`overrides::bank_id_blockers`, in every WAD of the played game modes).
fn check_bank_ids(banks: &[(&FileUnit, u32)], claim: &Claim, target_wads: &[String], env: &PlanEnv) -> Result<()> {
    let mut query: Vec<(&str, &[u64], u32)> = Vec::new();
    let mut asked_for: Vec<&FileUnit> = Vec::new();
    for (u, id) in banks {
        let owners: Vec<&str> = if u.stock_owners.is_empty() {
            target_wads.iter().map(String::as_str).collect()
        } else {
            u.stock_owners.iter().map(|o| o.0.as_str()).collect()
        };
        for owner in owners {
            query.push((owner, std::slice::from_ref(&u.hash), *id));
            asked_for.push(u);
        }
    }
    let not_stock: Vec<&str> = env.excluded_wads.iter().map(String::as_str).collect();
    let overridden: HashSet<(String, u64)> = claim
        .hashes
        .iter()
        .flat_map(|&h| env.index.owners_of_excluding(h, &not_stock).into_iter().map(move |rel| (norm_path(rel), h)))
        .collect();
    let blocked: Vec<String> = bank_id_blockers(env, &query, &overridden)?
        .into_iter()
        .map(|(q, why)| format!("{}: {why}", asked_for[q].label))
        .collect();
    if !blocked.is_empty() {
        bail!("mod file(s) cannot be placed:\n{}", list_lines(&blocked, 20));
    }
    Ok(())
}
