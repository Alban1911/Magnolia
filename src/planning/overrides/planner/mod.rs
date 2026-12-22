//! The override plan ([`plan`]), one step after the other:
//! - `inputs`: the stock file each mod file goes over;
//! - `place`: what stays in its own stock slot, stock chunks shared by several files;
//! - `boot` (next to this module): the files the game reads at startup;
//! - `search`: what names the files that move, and which stock BINs are rewritten for it;
//! - `reach`: what the game could never load, or cannot follow;
//! - here: the names, sizes and banks of what moves.

use super::banks::{bank_id, bank_id_blockers};
use super::boot::place_boot_files;
use super::fits::in_place_fit;
use super::referrers::referenced_string;
use super::warnings::{kept_original_warning, shared_data_warning};
use super::{FileKey, OverrideInput, OverridePlan, Placement, PlanEnv, PlannedFile};
use crate::files::norm_path;
use crate::formats::propbin::is_prop_like;
use crate::game::index::bin_reference_hashes;
use crate::packing::fit::PayloadSize;
use crate::packing::pathsynth::{content_suffix, ref_suffix};
use crate::packing::slotprep::raw_slot_ok;
use crate::planning::own_shader::bin_defines_any_shader;
use anyhow::Result;
use rayon::prelude::*;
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
    let kept_original = p.leave_out_unreachable(named, &one_chunk);
    p.describe_relocated();
    p.refuse_banks()?;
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

    /// A relocated Wwise bank gets the ID of its new name: banks of the mod that load it by ID are
    /// remapped when written (`SlotAssignment::bank_ids`), a stock bank cannot be.
    fn refuse_banks(&mut self) -> Result<()> {
        let files = &self.plan.files;
        let moved: Vec<(usize, u32, Vec<u64>)> = self
            .plan
            .relocated()
            .into_iter()
            .filter_map(|t| bank_id(&files[t].data).map(|id| (t, id, self.keys_of(&files[t]))))
            .collect();
        if moved.is_empty() {
            return Ok(());
        }
        let overridden: HashSet<FileKey> = files.iter().map(PlannedFile::key).collect();
        let query: Vec<(&str, &[u64], u32)> =
            moved.iter().map(|(t, id, keys)| (files[*t].wad_rel.as_str(), keys.as_slice(), *id)).collect();
        let mut blocked: Vec<usize> = Vec::new();
        for (i, reason) in bank_id_blockers(self.env, &query, &overridden)? {
            let t = moved[i].0;
            self.plan.refuse(self.plan.files[t].label.clone(), reason);
            blocked.push(t);
        }
        self.plan.remove(&blocked);
        Ok(())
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
