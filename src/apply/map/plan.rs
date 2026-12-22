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
struct Target {
    path: String,
    hash: u64,
    edits: Vec<YVal>,
    wads: Vec<String>,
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
    let mut unhandled: Vec<(String, String)> = Vec::new();
    let mut targets: Vec<Target> = Vec::new();
    for TargetEdits { hash, target: path, edits } in group_edits_by_target(modules) {
        let wads: Vec<String> = index.owners_of_excluding(hash, excluded).into_iter().map(str::to_string).collect();
        if wads.is_empty() {
            unhandled.push((path, "game_data target BIN not found in any installed WAD".to_string()));
            continue;
        }
        targets.push(Target { path, hash, edits, wads });
    }
    let target_keys: HashSet<(String, u64)> =
        targets.iter().flat_map(|t| t.wads.iter().map(move |w| (norm_path(w), t.hash))).collect();

    let claims = claim_mod_files(loaded, index, excluded, &target_keys)?;
    unhandled.extend(claims.errors);
    unhandled.extend(
        (0..loaded.entries.len()).filter(|i| !claims.claimed_entries.contains(i)).map(|i| {
            (entry_label(&loaded.entries[i]), "not a file of this part (internal partition error)".to_string())
        }),
    );
    if !unhandled.is_empty() {
        bail!(unhandled_error(&unhandled));
    }

    let mut wads: Vec<String> = targets.iter().flat_map(|t| t.wads.iter().cloned()).collect();
    wads.sort_by_key(|w| norm_path(w));
    wads.dedup_by_key(|w| norm_path(w));
    let mut editor = Editor {
        index,
        excluded,
        targets: &targets,
        edit_bases: claims.edit_bases,
        in_place: claims.writes,
        splits: Vec::new(),
        warnings: claims.warnings,
        failed: Vec::new(),
        dep_bound: addon_link_len(),
    };
    for wad_rel in &wads {
        editor.edit_wad(wad_rel)?;
    }
    let Editor { in_place, splits, mut warnings, failed, dep_bound, .. } = editor;
    if !failed.is_empty() {
        bail!(unhandled_error(&failed));
    }

    // Two writes into one stored chunk would silently overwrite each other.
    let mut seen: HashMap<(String, u32), &str> = HashMap::new();
    let mut labels: Vec<String> = Vec::new();
    let of_files = in_place.iter().map(|w| (&w.target, w.label.as_str()));
    for (target, label) in of_files.chain(splits.iter().map(|s| (&s.target, s.label.as_str()))) {
        if let Some(prev) = seen.insert(target.key(), label) {
            bail!("{prev} and {label} share one stored chunk in {} but get different content", target.key().0);
        }
        labels.push(map_label_of(&target.wad_rel));
    }
    labels.sort();
    labels.dedup();
    warnings.sort();
    warnings.dedup();
    Ok(MapPlan {
        label: if labels.is_empty() { "map".to_string() } else { labels.join("+") },
        in_place,
        splits,
        warnings,
        dep_bound,
    })
}

/// The target BINs of a part being edited, one WAD after the other.
struct Editor<'a, 'e> {
    index: &'e GameIndex,
    excluded: &'e [&'e str],
    targets: &'e [Target],
    /// Mod files that take the place of a target BIN before it is edited (see `Claims::edit_bases`).
    edit_bases: HashMap<(String, u64), &'a [u8]>,
    in_place: Vec<InPlaceWrite<'a>>,
    splits: Vec<SplitBin>,
    warnings: Vec<String>,
    /// `(target, why)` of the edits that cannot be applied.
    failed: Vec<(String, String)>,
    /// See [`MapPlan::dep_bound`].
    dep_bound: usize,
}

impl Editor<'_, '_> {
    /// Edit the targets `wad_rel` holds. The class schema and the objects of other BINs the edits name come
    /// from that WAD's BINs.
    fn edit_wad(&mut self, wad_rel: &str) -> Result<()> {
        let t0 = Instant::now();
        let index = self.index;
        let toc = index.toc(wad_rel)?;
        let mine: Vec<&Target> = self.targets.iter().filter(|t| t.wads.iter().any(|w| w == wad_rel)).collect();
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
        let ectx = edit_context(index, wad_rel, &roots, &needed, self.excluded)?;
        eprintln!(
            "[MAP ] {wad_rel}: schema + {} cross-BIN ref object(s) from {} linked BIN(s) and {} other BIN(s) of the WAD in {:.2}s",
            ectx.refs.len(),
            ectx.linked_bins,
            ectx.wad_bins,
            t0.elapsed().as_secs_f64()
        );
        self.warnings.extend(ectx.warnings.iter().cloned());

        for (t, (entry, stock_bin)) in mine.iter().zip(&stock) {
            let base = self.edit_bases.get(&(norm_path(wad_rel), t.hash)).copied().unwrap_or(stock_bin.as_slice());
            if !is_prop_like(base) {
                bail!("mod file replacing game_data target {} is not a PROP/PTCH BIN", t.path);
            }
            let (patched, rep) = apply_module_edits_with_refs(base, &t.edits, &ectx.schema, Some(&ectx.refs))
                .with_context(|| format!("applying game_data edits to {} ({wad_rel})", t.path))?;
            eprintln!(
                "[GD  ] Patched {} in {} ({} props, {} objs, {} links, {} skipped | raw {} -> {} B, slot usz={} csz={})",
                t.path,
                map_label_of(wad_rel),
                rep.properties,
                rep.objects,
                rep.links,
                rep.skipped_details.len(),
                stock_bin.len(),
                patched.len(),
                entry.usz,
                entry.csz
            );
            if let Err(e) = rep.ensure_complete(&t.path) {
                self.failed.push((format!("{} ({})", t.path, map_label_of(wad_rel)), format!("{e:#}")));
            } else if patched.as_slice() == stock_bin.as_slice() {
                eprintln!("[MAP ] {} unchanged by the edits: nothing to write", t.path);
            } else {
                let aliases = index.chunk_aliases(wad_rel, entry)?;
                let target = StockTarget { wad_rel: wad_rel.to_string(), entry: *entry, aliases };
                self.place_bin(t, target, stock_bin, patched)?;
            }
        }
        Ok(())
    }

    /// Write the edited BIN `patched` of `t` over `target`, split when it does not fit there. `stock`: what
    /// `target` holds.
    fn place_bin(&mut self, t: &Target, target: StockTarget, stock: &[u8], patched: Vec<u8>) -> Result<()> {
        note_shared_chunk(&target, &[t.hash], &t.path, &mut self.warnings);
        let label = t.path.clone();
        match fits_in_place(&patched, &target, &label) {
            Ok(aligned) => {
                let how = if aligned.is_some() { "aligner" } else { "fit" };
                eprintln!("[MAP ] IN-PLACE BIN: {label} (fits its own slot, by {how})");
                self.in_place.push(InPlaceWrite { target, label, payload: Cow::Owned(patched), aligned });
            }
            Err(why) => {
                let t0 = Instant::now();
                let (base, addon, moved) = split_bin(stock, &patched, target.slot_dims(), self.dep_bound)
                    .with_context(|| format!("splitting {label} ({why})"))?;
                let addon = addon.to_bytes();
                eprintln!(
                    "[SPLIT] {label} ({why}) -> in-place base ({} objs) + addon ({moved} objs, {} B) in {:.2}s",
                    base.objects.len(),
                    addon.len(),
                    t0.elapsed().as_secs_f64()
                );
                self.splits.push(SplitBin { target, label, base, addon, moved });
            }
        }
        Ok(())
    }
}

/// Map label of a WAD: its file name up to the first dot, original case (`Map11`, `Map12`).
pub(super) fn map_label_of(wad_rel: &str) -> String {
    let file = wad_rel.rsplit(['/', '\\']).next().unwrap_or(wad_rel);
    file.split('.').next().unwrap_or(file).to_string()
}
