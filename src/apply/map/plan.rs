//! What a map part writes, before its addons get slots.

use super::claim::{claim_mod_files, entry_label, fits_in_place, note_shared_chunk, unhandled_error};
use super::edit_context::{collect_ref_entries, edit_context};
use super::split::{addon_link_len, split_bin};
use super::{InPlaceWrite, MapPlan, SplitBin, StockTarget};
use crate::apply::{group_edits_by_target, TargetEdits};
use crate::files::norm_path;
use crate::formats::gamedata::{apply_module_edits_with_refs, GameDataModule};
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::is_prop_like;
use crate::formats::wad::TocEntry;
use crate::game::index::GameIndex;
use anyhow::{bail, Context, Result};
use serde_yaml::Value as YVal;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

/// A target BIN, with the WADs that hold it.
pub(super) struct Target {
    pub(super) path: String,
    pub(super) hash: u64,
    edits: Vec<YVal>,
    pub(super) wads: Vec<String>,
}

/// Build the map part's plan: locate every target BIN and mod file, apply the edits, decide in
/// place vs split. Read-only. Fails with `UNHANDLED:` when anything cannot be placed. `loaded` holds
/// exactly the entries `map_claim` returned.
pub(super) fn plan_map_part<'a>(
    loaded: &'a LoadedMod,
    modules: Vec<GameDataModule>,
    index: &GameIndex,
    excluded: &[&str],
) -> Result<MapPlan<'a>> {
    let (targets, mut unhandled) = locate_targets(modules, index, excluded);
    let claims = claim_mod_files(loaded, index, excluded, &target_keys(&targets))?;
    unhandled.extend(claims.errors);
    unhandled.extend(
        (0..loaded.entries.len()).filter(|i| !claims.claimed_entries.contains(i)).map(|i| {
            (entry_label(&loaded.entries[i]), "not a file of this part (internal partition error)".to_string())
        }),
    );
    if !unhandled.is_empty() {
        bail!(unhandled_error(&unhandled));
    }

    let mut plan = MapPlan {
        label: String::new(),
        in_place: claims.writes,
        splits: Vec::new(),
        warnings: claims.warnings,
        dep_bound: addon_link_len(),
    };
    for e in edit_targets(&targets, &claims.edit_bases, index, excluded, &mut plan.warnings)? {
        place_bin(e, index, &mut plan)?;
    }

    // Two writes into one stored chunk would silently overwrite each other.
    let mut seen: HashMap<(String, u32), &str> = HashMap::new();
    let mut labels: Vec<String> = Vec::new();
    let of_files = plan.in_place.iter().map(|w| (&w.target, w.label.as_str()));
    for (target, label) in of_files.chain(plan.splits.iter().map(|s| (&s.target, s.label.as_str()))) {
        if let Some(prev) = seen.insert(target.key(), label) {
            bail!("{prev} and {label} share one stored chunk in {} but get different content", target.key().0);
        }
        labels.push(map_label_of(&target.wad_rel));
    }
    labels.sort();
    labels.dedup();
    plan.label = if labels.is_empty() { "map".to_string() } else { labels.join("+") };
    plan.warnings.sort();
    plan.warnings.dedup();
    Ok(plan)
}

/// The target BINs of `modules`, with `(target, why)` of those no WAD holds.
pub(super) fn locate_targets(
    modules: Vec<GameDataModule>,
    index: &GameIndex,
    excluded: &[&str],
) -> (Vec<Target>, Vec<(String, String)>) {
    let mut targets: Vec<Target> = Vec::new();
    let mut missing: Vec<(String, String)> = Vec::new();
    for TargetEdits { hash, target: path, edits } in group_edits_by_target(modules) {
        let wads: Vec<String> = index.owners_of_excluding(hash, excluded).into_iter().map(str::to_string).collect();
        if wads.is_empty() {
            missing.push((path, "game_data target BIN not found in any installed WAD".to_string()));
        } else {
            targets.push(Target { path, hash, edits, wads });
        }
    }
    (targets, missing)
}

/// The stock entries of `targets`: lowercase WAD and path hash.
fn target_keys(targets: &[Target]) -> HashSet<(String, u64)> {
    targets.iter().flat_map(|t| t.wads.iter().map(move |w| (norm_path(w), t.hash))).collect()
}

/// A target BIN after its edits, in one of the WADs that hold it.
pub(super) struct Edited<'t> {
    pub(super) target: &'t Target,
    pub(super) wad_rel: String,
    entry: TocEntry,
    stock: Vec<u8>,
    pub(super) bytes: Vec<u8>,
}

/// Apply the edits of `targets` in every WAD that holds them; the BINs they leave as they are in the game
/// are left out. `bases`: the mod files that take the place of a target before it is edited (see
/// `Claims::edit_bases`). The class schema and the objects of other BINs the edits name come from the BINs of
/// the same WAD. Fails when an edit cannot be applied.
pub(super) fn edit_targets<'t>(
    targets: &'t [Target],
    bases: &HashMap<(String, u64), &[u8]>,
    index: &GameIndex,
    excluded: &[&str],
    warnings: &mut Vec<String>,
) -> Result<Vec<Edited<'t>>> {
    let mut wads: Vec<&String> = targets.iter().flat_map(|t| &t.wads).collect();
    wads.sort_by_key(|w| norm_path(w));
    wads.dedup_by_key(|w| norm_path(w));
    let mut out: Vec<Edited<'t>> = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    for wad_rel in wads {
        let t0 = Instant::now();
        let toc = index.toc(wad_rel)?;
        let mine: Vec<&Target> = targets.iter().filter(|t| t.wads.contains(wad_rel)).collect();
        let mut stock: Vec<(TocEntry, Vec<u8>)> = Vec::with_capacity(mine.len());
        let mut needed: HashSet<u32> = HashSet::new();
        for t in &mine {
            let e = *toc.get(t.hash).expect("owner holds the hash");
            let bytes = index.read_entry(wad_rel, &e)?;
            if !is_prop_like(&bytes) {
                bail!("game_data target {} in {wad_rel} is not a PROP/PTCH BIN", t.path);
            }
            stock.push((e, bytes));
            t.edits.iter().for_each(|e| collect_ref_entries(e, &mut needed));
        }
        let roots: Vec<(u64, &[u8])> = mine.iter().zip(&stock).map(|(t, (_, b))| (t.hash, b.as_slice())).collect();
        let ectx = edit_context(index, wad_rel, &roots, &needed, excluded)?;
        eprintln!(
            "[MAP ] {wad_rel}: schema + {} cross-BIN ref object(s) from {} linked BIN(s) and {} other BIN(s) of the WAD in {:.2}s",
            ectx.refs.len(),
            ectx.linked_bins,
            ectx.wad_bins,
            t0.elapsed().as_secs_f64()
        );
        warnings.extend(ectx.warnings);

        for (target, (entry, stock)) in mine.into_iter().zip(stock) {
            let base = bases.get(&(norm_path(wad_rel), target.hash)).copied().unwrap_or(stock.as_slice());
            if !is_prop_like(base) {
                bail!("mod file replacing game_data target {} is not a PROP/PTCH BIN", target.path);
            }
            let (bytes, rep) = apply_module_edits_with_refs(base, &target.edits, &ectx.schema, Some(&ectx.refs))
                .with_context(|| format!("applying game_data edits to {} ({wad_rel})", target.path))?;
            eprintln!(
                "[GD  ] Patched {} in {} ({} props, {} objs, {} links, {} skipped | raw {} -> {} B, slot usz={} csz={})",
                target.path,
                map_label_of(wad_rel),
                rep.properties,
                rep.objects,
                rep.links,
                rep.skipped_details.len(),
                stock.len(),
                bytes.len(),
                entry.usz,
                entry.csz
            );
            if let Err(e) = rep.ensure_complete(&target.path) {
                failed.push((format!("{} ({})", target.path, map_label_of(wad_rel)), format!("{e:#}")));
            } else if bytes == stock {
                eprintln!("[MAP ] {} unchanged by the edits: nothing to write", target.path);
            } else {
                out.push(Edited { target, wad_rel: wad_rel.clone(), entry, stock, bytes });
            }
        }
    }
    if !failed.is_empty() {
        bail!(unhandled_error(&failed));
    }
    Ok(out)
}

/// Write the edited BIN over its stock entry, split when it does not fit there.
fn place_bin(e: Edited, index: &GameIndex, plan: &mut MapPlan) -> Result<()> {
    let aliases = index.chunk_aliases(&e.wad_rel, &e.entry)?;
    let target = StockTarget { wad_rel: e.wad_rel, entry: e.entry, aliases };
    let label = e.target.path.clone();
    note_shared_chunk(&target, &[e.target.hash], &label, &mut plan.warnings);
    match fits_in_place(&e.bytes, &target, &label) {
        Ok(aligned) => {
            let how = if aligned.is_some() { "aligner" } else { "fit" };
            eprintln!("[MAP ] IN-PLACE BIN: {label} (fits its own slot, by {how})");
            plan.in_place.push(InPlaceWrite { target, label, payload: Cow::Owned(e.bytes), aligned });
        }
        Err(why) => {
            let t0 = Instant::now();
            let (base, addon, moved) = split_bin(&e.stock, &e.bytes, target.slot_dims(), plan.dep_bound)
                .with_context(|| format!("splitting {label} ({why})"))?;
            let addon = addon.to_bytes();
            eprintln!(
                "[SPLIT] {label} ({why}) -> in-place base ({} objs) + addon ({moved} objs, {} B) in {:.2}s",
                base.objects.len(),
                addon.len(),
                t0.elapsed().as_secs_f64()
            );
            plan.splits.push(SplitBin { target, label, base, addon, moved });
        }
    }
    Ok(())
}

/// Map label of a WAD: its file name up to the first dot, original case (`Map11`, `Map12`).
pub(super) fn map_label_of(wad_rel: &str) -> String {
    let file = wad_rel.rsplit(['/', '\\']).next().unwrap_or(wad_rel);
    file.split('.').next().unwrap_or(file).to_string()
}
