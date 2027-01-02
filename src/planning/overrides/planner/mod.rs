//! The override plan ([`plan`]), one step after the other:
//! - `inputs`: the stock file each mod file goes over;
//! - `place`: what stays in its own stock slot, stock chunks shared by several files;
//! - `boot` (next to this module): the files the game reads at startup;
//! - `search`: what names the files that move, and which stock BINs are rewritten for it;
//! - `reach`: what the game could never load, or cannot follow;
//! - here: the names, sizes and banks of what moves.

use super::banks::{bank_id, referencing_banks};
use super::boot::place_boot_files;
use super::fits::{copy_in_place, in_place_fit, in_place_fit_grown};
use super::referrers::referenced_string;
use super::warnings::{copies_warning, kept_original_warning, shared_data_warning};
use super::{shown, unique, FileKey, OverrideInput, OverridePlan, Placement, PlanEnv, PlannedFile};
use crate::files::norm_path;
use crate::formats::propbin::is_prop_like;
use crate::game::index::{bin_reference_hashes, names_no_paths, scan_fixed};
use crate::packing::fit::{bank_ref_growth, PayloadKind, PayloadSize};
use crate::packing::pathsynth::{content_suffix, ref_suffix, MAX_BANK_STEM, MIN_BANK_STEM};
use crate::packing::slotprep::raw_slot_ok;
use crate::planning::own_shader::bin_defines_any_shader;
use anyhow::Result;
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use xxhash_rust::xxh3::xxh3_64;

mod inputs;
mod place;
mod reach;
mod search;

/// A plan in the making.
struct Planner<'a, 'e> {
    env: &'e PlanEnv<'e>,
    inputs: &'e [OverrideInput<'a>],
    /// `xxh3_64` of each input.
    content: Vec<u64>,
    /// Hashes each BIN of the mod may name (derived names included), by input.
    bin_names: HashMap<usize, Vec<u64>>,
    /// Exact path hashes named by non-BIN files of the mod (such as compiled Lua scripts), by input.
    fixed_names: HashMap<usize, Vec<u64>>,
    /// The mod's file (input) per stock WAD and path.
    mod_files: HashMap<FileKey, usize>,
    plan: OverridePlan<'a>,
}

/// Plan the placement of `inputs` (see the module docs). Pure: reads the installed game only.
///
/// Errors are reserved for I/O failures; files that cannot be placed end up in
/// [`OverridePlan::unplaceable`].
pub fn plan<'a>(inputs: &[OverrideInput<'a>], env: &PlanEnv) -> Result<OverridePlan<'a>> {
    let mut p = Planner {
        env,
        inputs,
        content: inputs.par_iter().map(|i| xxh3_64(i.data)).collect(),
        bin_names: inputs
            .par_iter()
            .enumerate()
            .filter(|(_, i)| is_prop_like(i.data))
            .map(|(n, i)| (n, bin_reference_hashes(i.data).0))
            .collect(),
        fixed_names: inputs
            .par_iter()
            .enumerate()
            .filter(|(_, i)| !is_prop_like(i.data) && !names_no_paths(&i.data[..i.data.len().min(8)]))
            .filter_map(|(n, i)| Some((n, scan_fixed(i.data)?.exact)))
            .collect(),
        mod_files: HashMap::new(),
        plan: OverridePlan::default(),
    };
    let resolved = p.resolve_inputs()?;
    let changed = p.place(resolved)?;
    if env.allow_resize {
        p.resize_textures();
    }
    let one_chunk = p.settle_shared_chunks();
    place_boot_files(&mut p.plan, env, inputs, &p.content)?;
    let named = p.find_referrers()?;
    let (mut kept_original, by_fixed) = p.leave_out_unreachable(named, &one_chunk);
    p.resolve_banks(&mut kept_original)?;
    p.describe_relocated();
    p.copy_for_fixed(by_fixed, &mut kept_original);
    p.warn_side_effects(&changed, &kept_original);
    p.fit_unchanged_bins();
    Ok(p.plan)
}

impl Planner<'_, '_> {
    /// Hashes BINs may use to name `f`.
    fn keys_of(&self, f: &PlannedFile) -> Vec<u64> {
        self.env.keys(f.path_hash, f.path.as_deref())
    }

    /// Does the copy of path `key` in the stock WAD `holder` hold the bytes of file `t` once the mod
    /// is installed (the mod's own file for it, else the stock one)?
    fn same_copy(&self, t: usize, holder: &str, key: u64) -> bool {
        let Some(i) = self.plan.files[t].input else { return false };
        let data = self.inputs[i].data;
        if let Some(&j) = self.mod_files.get(&(norm_path(holder), key)) {
            return self.inputs[j].data == data;
        }
        let index = self.env.index;
        let entry = index.toc(holder).ok().and_then(|t| t.get(key).copied());
        entry.is_some_and(|e| index.readers().holds(holder, &e, data))
    }

    /// Reference keys, suffix, raw permission and size of every relocated file.
    fn describe_relocated(&mut self) {
        let moved = self.plan.relocated();
        let sizes: Vec<PayloadSize> =
            moved.par_iter().map(|&t| PayloadSize::measure(&self.plan.files[t].data)).collect();
        for (t, size) in moved.into_iter().zip(sizes) {
            let files = &self.plan.files;
            let f = &files[t];
            // A file without a path goes by the string a BIN uses for it.
            let name = f.path.clone().or_else(|| {
                let mut by_string = f.referrers.iter().filter(|r| r.1 > 0);
                by_string.find_map(|r| referenced_string(&files[r.0].data, f.path_hash))
            });
            let mut keys = self.env.spellings(f.path_hash, f.path.as_deref());
            keys[0].1 = name.clone();
            let suffix = name.as_deref().map(ref_suffix).filter(|x| !x.is_empty());
            self.plan.files[t].placement = Placement::Relocated {
                raw_allowed: raw_slot_ok(&f.data, name.as_deref()),
                keys,
                suffix: suffix.unwrap_or_else(|| content_suffix(&f.data)),
                size: Some(size),
                why: f.why().to_string(),
            };
        }
        // One path in several WADs with the same content is one file in one slot: a slot kind every
        // copy may use (a raw slot depends on what is known of the name).
        let mut raw_of: HashMap<(u64, u64), bool> = HashMap::new();
        for f in &self.plan.files {
            if let Placement::Relocated { raw_allowed, keys, .. } = &f.placement {
                for (k, _) in keys {
                    *raw_of.entry((*k, f.content)).or_insert(true) &= *raw_allowed;
                }
            }
        }
        for f in &mut self.plan.files {
            if let Placement::Relocated { raw_allowed, keys, .. } = &mut f.placement {
                *raw_allowed = keys.iter().all(|(k, _)| raw_of[&(*k, f.content)]);
            }
        }
    }

    /// A relocated Wwise bank gets the ID of its new name: every bank that loads it by its old ID
    /// must follow (`SlotAssignment::bank_ids`). Pulls in stock banks (`RefRole::Rewrite`) and
    /// promotes in-place banks that outgrow their slot once remapped, repeating transitively if a
    /// pulled-in bank itself relocates (finding its BIN referrers too). Refuses any relocated bank
    /// whose referencing stock bank cannot safely be rewritten (`RefRole::Keep` or unrelocatable).
    fn resolve_banks(&mut self, kept_original: &mut HashMap<FileKey, Vec<String>>) -> Result<()> {
        // Pulled-in stock bank key -> relocated bank keys that required it.
        let mut causes: HashMap<FileKey, HashSet<FileKey>> = HashMap::new();
        loop {
            let moved: Vec<(usize, u32, Vec<u64>)> = self
                .plan
                .relocated()
                .into_iter()
                .filter_map(|t| bank_id(&self.plan.files[t].data).map(|id| (t, id, self.keys_of(&self.plan.files[t]))))
                .collect();
            if moved.is_empty() {
                return Ok(());
            }
            let moved_ids: HashSet<u32> = moved.iter().map(|m| m.1).collect();
            let mut newly_relocated: Vec<FileKey> = Vec::new();
            let mut pulled_any = false;

            // Existing in-place banks (mod or previously pulled stock banks) that reference a moved
            // bank may outgrow their stock slot once Play actions and STID are remapped.
            for f in &mut self.plan.files {
                let Placement::InPlace { entry, .. } = f.placement else { continue };
                if f.kind != PayloadKind::Bank {
                    continue;
                }
                let (g, shrink) = bank_ref_growth(&f.data, &moved_ids, MIN_BANK_STEM, MAX_BANK_STEM);
                if g.occurrences == 0 {
                    continue;
                }
                match in_place_fit_grown(&f.data, &entry, g, shrink) {
                    Ok(level) => f.placement = Placement::InPlace { entry, level },
                    Err(why) => {
                        f.placement = Placement::relocated(format!(
                            "Wwise bank referencing a relocated bank no longer fits its stock slot ({why})"
                        ));
                        newly_relocated.push(f.key());
                    }
                }
            }

            let overridden: HashSet<FileKey> = self.plan.files.iter().map(PlannedFile::key).collect();
            let written_chunks: HashSet<(String, u32)> = self
                .plan
                .files
                .iter()
                .filter(|f| !f.is_relocated())
                .filter_map(|f| Some((norm_path(&f.wad_rel), f.stock_entry?.off)))
                .collect();
            let query: Vec<(&str, &[u64], u32)> = moved
                .iter()
                .map(|(t, id, keys)| (self.plan.files[*t].wad_rel.as_str(), keys.as_slice(), *id))
                .collect();
            let refs = referencing_banks(self.env, &query, &overridden, &|i, h, k| self.same_copy(moved[i].0, h, k))?;

            let mut failures: Vec<(FileKey, String)> = Vec::new();
            for (i, reason) in refs.blocked {
                failures.push((self.plan.files[moved[i].0].key(), reason));
            }
            for (bank, deps) in refs.rewrite {
                let b_key: FileKey = (norm_path(&bank.wad_rel), bank.bin_path_hash);
                if written_chunks.contains(&(b_key.0.clone(), bank.toc_entry.off)) {
                    continue;
                }
                let dep_keys: Vec<FileKey> = deps.iter().map(|&i| self.plan.files[moved[i].0].key()).collect();
                causes.entry(b_key.clone()).or_default().extend(dep_keys);
                let bytes = self.env.index.read_entry(&bank.wad_rel, &bank.toc_entry)?;
                let aliases = self.env.index.chunk_aliases(&bank.wad_rel, &bank.toc_entry)?;
                let (g, shrink) = bank_ref_growth(&bytes, &moved_ids, MIN_BANK_STEM, MAX_BANK_STEM);
                let placement = match in_place_fit_grown(&bytes, &bank.toc_entry, g, shrink) {
                    Ok(level) => Placement::InPlace { entry: bank.toc_entry, level },
                    Err(why) => {
                        newly_relocated.push(b_key.clone());
                        Placement::relocated(format!(
                            "stock Wwise bank referencing a relocated bank does not fit its stock slot ({why})"
                        ))
                    }
                };
                self.plan.files.push(PlannedFile::stock_bank(&bank.wad_rel, bank.toc_entry, bytes, aliases, placement));
                pulled_any = true;
            }

            if !newly_relocated.is_empty() {
                let before_len = self.plan.files.len();
                let new_keys: HashSet<FileKey> = newly_relocated.iter().cloned().collect();
                let new_idx: Vec<usize> = self
                    .plan
                    .files
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| new_keys.contains(&f.key()))
                    .map(|(i, _)| i)
                    .collect();
                let named = self.find_referrers_for(new_idx)?;
                // Drop any stock BIN pulled in during this round that itself had to relocate and failed.
                let bad_bins: Vec<usize> = (before_len..self.plan.files.len())
                    .filter(|&i| {
                        self.plan.files[i].is_relocated()
                            && (named.refusals.contains_key(&i) || self.plan.files[i].referrers.is_empty())
                    })
                    .collect();
                let mut bin_refusals: HashMap<FileKey, Vec<String>> = HashMap::new();
                for (&i, reasons) in &named.refusals {
                    bin_refusals.insert(self.plan.files[i].key(), reasons.clone());
                }
                let mut bin_kept: HashMap<FileKey, Vec<String>> = HashMap::new();
                for (&i, k) in &named.kept_bins {
                    bin_kept.entry(self.plan.files[i].key()).or_default().extend(k.iter().cloned());
                }
                let mut bin_fixed: HashMap<FileKey, Vec<String>> = HashMap::new();
                for (&i, fx) in &named.fixed {
                    bin_fixed.entry(self.plan.files[i].key()).or_default().extend(fx.iter().cloned());
                }
                if !bad_bins.is_empty() {
                    self.plan.remove(&bad_bins);
                }
                for b_key in &newly_relocated {
                    let Some(f) = self.plan.files.iter().find(|f| &f.key() == b_key) else { continue };
                    if let Some(reasons) = bin_refusals.get(b_key) {
                        failures.push((b_key.clone(), shown(&unique(reasons.clone()), 3, "; ")));
                        continue;
                    }
                    if f.referrers.is_empty() {
                        let reason = match bin_kept.get(b_key) {
                            Some(kept) => format!(
                                "no BIN that can be rewritten names it ({})",
                                shown(&unique(kept.clone()), 3, "; ")
                            ),
                            None => "no BIN that can be rewritten names it".to_string(),
                        };
                        failures.push((b_key.clone(), reason));
                        continue;
                    }
                    let mut kept = bin_kept.remove(b_key).unwrap_or_default();
                    kept.extend(bin_fixed.remove(b_key).unwrap_or_default());
                    if !kept.is_empty() && self.env.installed(&self.keys_of(f)) {
                        kept_original.entry(b_key.clone()).or_default().extend(unique(kept));
                    }
                }
            }

            if !failures.is_empty() {
                self.fail_banks(failures, &causes);
                continue;
            }
            if newly_relocated.is_empty() && !pulled_any {
                return Ok(());
            }
        }
    }

    /// Refuse banks in `failures`: a failed pulled-in stock bank propagates back through `causes`
    /// to every mod bank that required it. Removes the failed banks and cleans up orphaned stock
    /// banks and BINs.
    fn fail_banks(&mut self, failures: Vec<(FileKey, String)>, causes: &HashMap<FileKey, HashSet<FileKey>>) {
        let mut to_remove: HashSet<FileKey> = HashSet::new();
        for (failed_key, reason) in failures {
            let Some(failed_file) = self.plan.files.iter().find(|f| f.key() == failed_key) else { continue };
            to_remove.insert(failed_key.clone());
            if failed_file.input.is_some() {
                self.plan.refuse(failed_file.label.clone(), reason);
                continue;
            }
            let failed_label = failed_file.label.clone();
            let mut visited: HashSet<FileKey> = [failed_key.clone()].into_iter().collect();
            let mut stack = vec![failed_key];
            while let Some(cur) = stack.pop() {
                for parent in causes.get(&cur).into_iter().flatten() {
                    if !visited.insert(parent.clone()) {
                        continue;
                    }
                    let Some(pf) = self.plan.files.iter().find(|f| &f.key() == parent) else { continue };
                    if pf.input.is_some() {
                        let old = bank_id(&pf.data).map(|id| format!(" ({id:08x})")).unwrap_or_default();
                        let msg = if reason.contains(&failed_label) {
                            reason.clone()
                        } else {
                            format!(
                                "relocating this Wwise bank changes its bank ID{old}, but stock bank {failed_label} plays events from it by that ID and cannot be rewritten: {reason}"
                            )
                        };
                        self.plan.refuse(pf.label.clone(), msg);
                        to_remove.insert(parent.clone());
                    } else {
                        to_remove.insert(parent.clone());
                        stack.push(parent.clone());
                    }
                }
            }
        }
        let drop_idx: Vec<usize> =
            self.plan.files.iter().enumerate().filter(|(_, f)| to_remove.contains(&f.key())).map(|(i, _)| i).collect();
        self.plan.remove(&drop_idx);
        self.drop_useless_stock_banks_and_bins();
    }

    /// Textures that move although files that are no BINs name them (`by_fixed`) go to their own stock slot as well,
    /// where those look: nothing keeps the stock copy of them then. Not when the user wants textures as they are.
    fn copy_for_fixed(&mut self, by_fixed: HashSet<FileKey>, kept_original: &mut HashMap<FileKey, Vec<String>>) {
        let index = self.env.index;
        let copies: Vec<PlannedFile> = self
            .plan
            .files
            .par_iter()
            .filter(|f| f.is_relocated() && by_fixed.contains(&f.key()) && kept_original.contains_key(&f.key()))
            .filter_map(|f| {
                let entry = f.stock_entry?;
                let (bytes, level) = copy_in_place(index, &f.wad_rel, &entry, &f.data)?;
                Some(PlannedFile {
                    kind: PayloadKind::detect(&bytes),
                    content: xxh3_64(&bytes),
                    data: Cow::Owned(bytes),
                    placement: Placement::InPlace { entry, level },
                    referrers: Vec::new(),
                    ..f.clone()
                })
            })
            .collect();
        self.plan.quality_matters |= !copies.is_empty();
        if self.env.lossless {
            return;
        }
        copies.iter().for_each(|f| drop(kept_original.remove(&f.key())));
        self.plan.warnings.extend(copies_warning(copies.len()));
        self.plan.copies = copies;
    }

    /// What the plan changes, or leaves as it is, beyond the mod's files: `changed` are the stock
    /// entries the mod gives other content, `kept_original` what keeps the stock copy of each
    /// relocated file.
    fn warn_side_effects(&mut self, changed: &HashSet<FileKey>, kept_original: &HashMap<FileKey, Vec<String>>) {
        let mut kept: Vec<(String, Vec<String>)> = Vec::new();
        let mut shared: Vec<String> = Vec::new();
        for f in &self.plan.files {
            let key = f.key();
            if f.is_relocated() {
                kept.extend(kept_original.get(&key).map(|by| (f.label.clone(), by.clone())));
            } else if f.input.is_some() {
                let other = |h: &&u64| **h != f.path_hash && !changed.contains(&(key.0.clone(), **h));
                let n = f.aliases.iter().filter(other).count();
                if n > 0 {
                    shared.push(format!("{} ({n} other path(s))", f.label));
                }
            }
        }
        self.plan.warnings.extend(kept_original_warning(&kept));
        self.plan.warnings.extend(shared_data_warning(&shared));
    }

    /// Without relocations, BINs at their stock slot keep their bytes (unless they define a custom
    /// shader whose `objectPath` the slot assignment rewrites): those that fit go in place now, the
    /// others are hosted in the container.
    fn fit_unchanged_bins(&mut self) {
        if self.plan.relocated_count() > 0 {
            return;
        }
        let shaders = &self.env.shader_keys;
        for f in &mut self.plan.files {
            let Placement::AtStockSlot { entry } = f.placement else { continue };
            if !shaders.is_empty() && bin_defines_any_shader(&f.data, shaders) {
                continue;
            }
            if let Ok(level) = in_place_fit(&f.data, &entry, true) {
                f.placement = Placement::InPlace { entry, level };
            }
        }
    }
}
