//! The file overrides of a mod as one part ([`GenericPart`]).
//!
//! Handles mods (or the parts of mods) that are plain file overrides — classic `.fantome` UI/HUD
//! texture replacements, fonts, VFX, sounds, map textures, texture-only recolors: every
//! `(wad, path_hash) -> bytes` entry goes through the override engine ([`crate::planning::overrides`]):
//! written in place into its own stock slot when it fits, otherwise relocated into a container
//! slot with every BIN that references it (stock or mod) rewritten, written in place or hosted
//! with a PROP stub. The slots may be in any of the mounted containers (`PoolView`).
//!
//! The part gets the entries no other part of the mod claims (`classify::split_mod`: the whole mod
//! when it has neither a champion skin BIN nor a `game_data.yaml`), and what the rest of the mod
//! names (`classify::ModSplit::external_refs`): such a file is never left out.
//!
//! Files that nothing the game loads names and that cannot stay in their own slot are not installed
//! (`overrides::OverridePlan`, one warning per kind); every other file is placed or the part fails.

use crate::apply::pool_key;
use crate::apply::state::{
    container_warnings, view_tocs, PartPlanner, PlannedPart, PreparedPart, SlotWrite, StockSlotPatch,
};
use crate::catalog::{Catalog, ContainerSlot, ContainerWad};
use crate::formats::mod_reader::LoadedMod;
use crate::game::index::GameIndex;
use crate::game::livecheck::LiveEnv;
use crate::game::selfcheck::FinalSet;
use crate::packing::fit::{PayloadKind, PayloadSize};
use crate::packing::pathsynth::{RefPaths, SHORT_LINK_LEN};
use crate::packing::slotprep::raw_slot_ok;
use crate::packing::stub::stub_for;
use crate::planning::overrides::{
    self, AssignFailure, AssignOptions, AssignedSlot, BinPlacement, Given, OverrideInput, OverridePlan, Placement,
    PlanEnv, SlotAssignment, Stored,
};
use crate::planning::stack_solver::pool::{PoolItem, SizeRefusal};
use crate::planning::stack_solver::view::PoolView;
use anyhow::{anyhow, bail, Result};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Label of this part in the applied-mods list.
const LABEL: &str = "overrides";
/// Prefix of this part's warnings: the part label `classify` gives it, so a multi-part mod's
/// merged warnings carry it once.
const WARN_LABEL: &str = "file overrides";

/// The part's entries as engine inputs (every entry of `loaded`: the dispatcher passes this part's).
fn inputs_of(loaded: &LoadedMod) -> Vec<OverrideInput<'_>> {
    loaded
        .entries
        .iter()
        .map(|e| OverrideInput { wad: &e.wad, path_hash: e.path_hash, path: e.path_hint.as_deref(), data: &e.data })
        .collect()
}

/// Plan a generic override part: strictly lossless first; oversized textures over stock ones are only
/// resized when their relocation cannot fit in any two containers of the catalog.
fn plan_generic<'a>(inputs: &[OverrideInput<'a>], env: &PlanEnv, catalog: &Catalog) -> Result<OverridePlan<'a>> {
    let (max_slots, max_bytes) = two_largest_containers(catalog);
    let (textures, bytes) = oversized_textures(inputs, env.index);
    // Packs of thousands of oversized textures: skip the futile search of the BINs that name them when
    // even two containers cannot hold them.
    if textures > 0 && ((max_slots > 0 && textures * 2 > max_slots) || (max_bytes > 0 && bytes > max_bytes)) {
        return overrides::plan(inputs, &env.with_resize());
    }
    let plan = overrides::plan(inputs, env)?;
    let resizable = plan.files.iter().any(|f| f.is_resizable());
    let too_big_for_catalog = plan.needs_container()
        && resizable
        && ((max_slots > 0 && plan.relocated_count() > max_slots) || catalog_union_failure(&plan, catalog).is_some());
    if too_big_for_catalog {
        return overrides::plan(inputs, &env.with_resize());
    }
    Ok(plan)
}

/// Upper bounds on the free slots and the total uncompressed bytes any two containers of the catalog
/// offer together.
fn two_largest_containers(catalog: &Catalog) -> (usize, u64) {
    let usable = |w: &ContainerWad| match w.usable_t3 + w.usable_t0 {
        0 => w.slots.len(),
        n => n,
    };
    let mut counts: Vec<usize> = catalog.wads.iter().map(usable).collect();
    let mut bytes: Vec<u64> = catalog.wads.iter().map(|w| w.slots.iter().map(|s| s.u).sum()).collect();
    counts.sort_unstable_by(|a, b| b.cmp(a));
    bytes.sort_unstable_by(|a, b| b.cmp(a));
    (counts.iter().take(2).sum(), bytes.iter().take(2).sum())
}

/// How many textures of `inputs` are larger than the stock file they replace, and their total size.
fn oversized_textures(inputs: &[OverrideInput], index: &GameIndex) -> (usize, u64) {
    let stock_size = |i: &OverrideInput| Some(index.toc(index.rel(i.wad)?).ok()?.get(i.path_hash)?.usz);
    let oversized = inputs
        .iter()
        .filter(|i| PayloadKind::detect(i.data).is_texture())
        .filter(|i| stock_size(i).is_some_and(|usz| i.data.len() as u32 > usz));
    oversized.fold((0, 0), |(n, bytes), i| (n + 1, bytes + i.data.len() as u64))
}

/// Assign `plan` to the slots of `cw` flagged in `free`: the fast in-place check first; when only
/// hosting BINs failed, the tight one gets a second chance (more BINs may stay in place).
fn try_assign(
    plan: &OverridePlan,
    cw: &ContainerWad,
    free: &[bool],
    paths: RefPaths,
    shaders: &BTreeMap<String, String>,
) -> Result<std::result::Result<SlotAssignment, AssignFailure>> {
    let usable = |i: usize, _: &ContainerSlot| free[i];
    let opts = |tight| AssignOptions { tight, paths, given: None };
    let mut res = overrides::assign_with_shaders(plan, cw, &usable, opts(false), shaders)?;
    if matches!(&res, Err(f) if f.hosting_stage) {
        res = overrides::assign_with_shaders(plan, cw, &usable, opts(true), shaders)?;
    }
    Ok(res)
}

/// Why no container can take `plan`, when that is certain: the plan is assigned over the slots of
/// every catalog container at once (validity, mounts and slot freedom ignored). `None` when it
/// fits or cannot be decided.
fn catalog_union_failure(plan: &OverridePlan, catalog: &Catalog) -> Option<String> {
    let slots: Vec<ContainerSlot> = catalog.wads.iter().flat_map(|w| w.slots.iter().cloned()).collect();
    let free = vec![true; slots.len()];
    let union = ContainerWad { id: "catalog-union".into(), slots, ..catalog.wads.first()?.clone() };
    let empty = BTreeMap::new();
    match try_assign(plan, &union, &free, RefPaths::StandIn, &empty) {
        Ok(Err(f)) => Some(f.reasons.into_iter().take(3).collect::<Vec<_>>().join("; ")),
        _ => None,
    }
}

/// See the module docs: everything that does not depend on the containers.
pub(crate) struct GenericPart<'e> {
    index: &'e GameIndex,
    live: &'e LiveEnv<'e>,
    plan: OverridePlan<'e>,
    /// Entries of the part.
    entries: usize,
    ignored: Option<String>,
    /// The BINs made for their stock slots so far.
    stored: Stored,
}

impl<'e> GenericPart<'e> {
    /// Plan every file of `loaded`. Refused (`UNHANDLED:`) when one can neither stay nor move.
    /// `external_refs`: the files the rest of the mod names. BINs that define a custom shader of
    /// `shader_keys` keep their stock slot (`Placement::AtStockSlot`), so that the assignment names the
    /// shader's new place in them. `lossless`: see `ModDescriptor::lossless`.
    pub(crate) fn new(
        loaded: &'e LoadedMod,
        external_refs: HashSet<u64>,
        shader_keys: HashSet<String>,
        lossless: bool,
        index: &'e GameIndex,
        live: &'e LiveEnv<'e>,
        catalog: &Catalog,
    ) -> Result<GenericPart<'e>> {
        let env = PlanEnv::new(index, &live.locale, live.not_stock.clone())
            .with_external_refs(external_refs)
            .with_shader_keys(shader_keys)
            .with_lossless(lossless);
        let plan = plan_generic(&inputs_of(loaded), &env, catalog)?;
        if let Some(e) = plan.unhandled_error() {
            bail!(SizeRefusal(e));
        }
        // No search for these: no slot there is can take them.
        if let Some(e) = overrides::too_big_for_catalog(&plan, catalog) {
            bail!(SizeRefusal(e));
        }
        let ignored = loaded.ignored_files_warning().map(|w| format!("{WARN_LABEL}: {w}"));
        Ok(GenericPart { index, live, plan, entries: loaded.entries.len(), ignored, stored: Stored::default() })
    }

    /// Pool key of plan file `i`.
    fn key(&self, i: usize) -> u64 {
        let f = &self.plan.files[i];
        pool_key(&f.wad_rel, f.path_hash)
    }

    /// What `view` tells about the plan's files, when it is for real.
    fn given(&self, view: &PoolView) -> Option<Given<'_>> {
        if view.union {
            return None;
        }
        let keys = || (0..self.plan.files.len()).map(|i| (i, self.key(i)));
        let slots: HashMap<usize, u64> =
            keys().filter_map(|(i, key)| Some((i, view.slot_hash(view.slot_for(key)?)))).collect();
        let level = |levels: &HashMap<u64, i32>| {
            keys().filter_map(|(i, key)| Some((i, *levels.get(&key)?))).collect::<HashMap<usize, i32>>()
        };
        let levels = view.levels.as_ref().map(level);
        (!slots.is_empty() || levels.is_some()).then_some(Given { slots, levels, stored: &self.stored })
    }

    /// Assign the plan to slots of `view`: each file to the one reserved for it; if that does not work any
    /// more, all of them to those reserved for the part, then to the others too.
    /// Files without a slot of their own are packed into the slots they may use, so the plan counts only
    /// once the slots it uses, taken alone, give it again: that is all the directives record.
    fn assign(&self, view: &PoolView) -> Result<SlotAssignment> {
        let n = view.slots.slots.len();
        let reserved = view.reserved();
        let given = self.given(view);
        let mut tries: Vec<(Option<&Given>, Vec<bool>)> = Vec::new();
        if given.is_some() {
            tries.push((given.as_ref(), vec![true; n]));
        }
        if !reserved.is_empty() {
            tries.push((None, (0..n).map(|i| reserved.contains(&i)).collect()));
        }
        if reserved.len() < n || tries.is_empty() {
            tries.push((None, vec![true; n]));
        }
        let own = |s: &AssignedSlot| view.slot_for(self.key(s.files[0])) == view.index_of(s.slot_hash);
        let mut why = Vec::new();
        for (given, mut free) in tries {
            // The quick check refuses most of what does not fit.
            if given.is_none() {
                if let Err(f) = try_assign(&self.plan, &view.slots, &free, view.paths(), &view.shaders)? {
                    why = f.reasons;
                    continue;
                }
            }
            loop {
                // The final assignment, with the tighter in-place check (may host fewer BINs).
                let usable = |i: usize, _: &ContainerSlot| free[i];
                match overrides::assign_with_shaders(
                    &self.plan,
                    &view.slots,
                    &usable,
                    AssignOptions { tight: true, paths: view.paths(), given },
                    &view.shaders,
                )? {
                    Ok(a) => {
                        let mut used = vec![false; n];
                        a.slots.iter().filter_map(|s| view.index_of(s.slot_hash)).for_each(|i| used[i] = true);
                        // Only what the part needs is asked of the union view: any plan does.
                        if view.union || used == free || (given.is_some() && a.slots.iter().all(own)) {
                            return Ok(a);
                        }
                        // Fewer slots each time round.
                        free = used;
                    }
                    Err(f) => {
                        why = f.reasons;
                        break;
                    }
                }
            }
        }
        let shown: Vec<String> = why.iter().take(6).cloned().collect();
        let more = if why.len() > 6 { format!("\n  ... and {} more", why.len() - 6) } else { String::new() };
        let what = if view.union {
            "not even every slot of every catalog container together can hold"
        } else {
            "the free container slots cannot hold"
        };
        bail!(SizeRefusal(format!(
            "UNHANDLED: {what} the relocated files of this mod:\n  - {}{more}",
            shown.join("\n  - ")
        )))
    }

    /// What the solver is told about the slots of `asg`.
    fn items(&self, asg: &SlotAssignment, shaders: &BTreeMap<String, String>) -> Vec<PoolItem> {
        let keys = self.plan.relocated_keys();
        let moved_bank_ids = self.plan.moved_bank_ids();
        asg.slots
            .iter()
            .map(|s| {
                let i = s.files[0];
                let f = &self.plan.files[i];
                let (size, raw_allowed) = match f.placement {
                    // A BIN may be rewritten with other slots.
                    Placement::Relocated { raw_allowed, .. } if f.is_bin() => {
                        (f.size().grown(self.plan.rewrite_growth(i, &keys, shaders)), raw_allowed)
                    }
                    Placement::Relocated { raw_allowed, .. } => {
                        let (g, shrink) = self.plan.bank_growth(i, &moved_bank_ids);
                        let sz = if g.occurrences > 0 { f.size().grown_with_shrink(g, shrink) } else { f.size() };
                        (sz, raw_allowed)
                    }
                    _ => {
                        let bytes = &asg.bin_bytes[&i].0;
                        (PayloadSize::measure(bytes), raw_slot_ok(bytes, Some(".bin")))
                    }
                };
                let short_link = s.hosted_bin && s.ref_path.len() == SHORT_LINK_LEN;
                PoolItem {
                    key: self.key(i),
                    label: f.label.clone(),
                    size: size.into(),
                    raw_allowed,
                    splittable: false,
                    short_link,
                }
            })
            .collect()
    }

    /// See [`PlannedPart::levels`].
    fn levels(&self, asg: &SlotAssignment) -> Vec<(u64, i32)> {
        let level = |(&i, b): (&usize, &BinPlacement)| match b {
            BinPlacement::InPlace { level, .. } => Some((self.key(i), *level)),
            BinPlacement::Hosted { .. } => None,
        };
        let mut levels: Vec<(u64, i32)> = asg.bins.iter().filter_map(level).collect();
        levels.sort_unstable();
        levels
    }
}

impl PartPlanner for GenericPart<'_> {
    fn quality_matters(&self) -> bool {
        self.plan.quality_matters
    }

    fn plan<'p>(&'p self, view: &PoolView<'p>) -> Result<PlannedPart<'p>> {
        let plan = &self.plan;
        let asg = if plan.needs_container() { Some(self.assign(view)?) } else { None };
        let items = asg.as_ref().map(|a| self.items(a, &view.shaders)).unwrap_or_default();
        let used: Vec<(u64, u64)> =
            asg.iter().flat_map(|a| a.slots.iter().map(|s| (s.slot_hash, self.key(s.files[0])))).collect();
        let shaders_used: Vec<(String, String)> = asg.as_ref().map(|a| a.shaders_used.clone()).unwrap_or_default();
        let directives = view.directives_with_shaders(&used, Vec::new(), shaders_used);
        let mut warnings = plan.warnings.clone();
        if !view.union {
            self_check(self.index, plan, asg.as_ref(), view)?;
            warnings.extend(container_warnings(self.live, view, &directives, WARN_LABEL));
        }
        warnings.extend(self.ignored.iter().cloned());
        let count = |f: fn(&Placement) -> bool| plan.files.iter().filter(|x| f(&x.placement)).count();
        let summary = format!(
            "{} file(s): {} in place, {} relocated, {} BIN(s) at stock slots, {} container slot(s)",
            self.entries,
            count(|p| matches!(p, Placement::InPlace { .. })),
            plan.relocated_count(),
            count(|p| matches!(p, Placement::AtStockSlot { .. })),
            used.len()
        );
        let (conts, dirs) = (view.clone(), directives.clone());
        Ok(PlannedPart {
            label: LABEL.to_string(),
            tag: "gen".to_string(),
            items,
            levels: asg.as_ref().map(|a| self.levels(a)),
            shader_needs: Vec::new(),
            directives,
            stock_writes: plan.stock_writes(),
            follows: plan.follows(),
            warnings,
            // Only the files whose skipping the player could notice (the game keeps the original)
            // count on the mod's card; inert files change nothing either way and are reported by a
            // warning only.
            skipped: plan
                .unreferenced
                .iter()
                .map(|(l, why)| {
                    format!("{l}: not referenced by any BIN and {why}, so the game would keep the original")
                })
                .chain(plan.kept_stock.iter().map(|(l, why)| format!("{l}: {why}")))
                .collect(),
            summary,
            prepare: Box::new(move || {
                let mut containers: Vec<Vec<SlotWrite>> = dirs.containers.iter().map(|_| Vec::new()).collect();
                if let Some(a) = &asg {
                    let tocs = view_tocs(self.index, &conts)?;
                    let lookup = |h: u64| conts.cont_of(h).and_then(|c| tocs[c].get(h).copied());
                    for w in overrides::finalize_container(plan, a, &lookup)? {
                        let h = a.slots[w.slot].slot_hash;
                        let k = dirs
                            .containers
                            .iter()
                            .position(|c| c.slots.binary_search_by_key(&h, |s| s.0).is_ok())
                            .ok_or_else(|| anyhow!("slot {h:016x} is not in the plan"))?;
                        containers[k].push(SlotWrite { off: w.entry.off, bytes: w.bytes });
                    }
                }
                let patches = overrides::finalize_stock(plan, asg.as_ref())?
                    .into_iter()
                    .map(|w| StockSlotPatch::new(&w.wad_rel, &w.entry, w.bytes, w.link))
                    .collect();
                Ok(PreparedPart { containers, patches })
            }),
        })
    }
}

/// The check of a generic plan before it is built (`selfcheck`): every BIN this part writes (rewritten
/// stock and mod BINs, in place or in a container, and stubs) names only paths that resolve once
/// applied, with the content their extension promises.
fn self_check(index: &GameIndex, plan: &OverridePlan, asg: Option<&SlotAssignment>, view: &PoolView) -> Result<()> {
    let tocs = view_tocs(index, view)?;
    let bin_of = |i: usize| -> &[u8] {
        asg.and_then(|a| a.bin_bytes.get(&i)).map(|b| b.0.as_slice()).unwrap_or(&plan.files[i].data)
    };
    let stubs: Vec<(usize, Vec<u8>)> = plan
        .files
        .iter()
        .enumerate()
        .filter_map(|(i, f)| match (asg?, asg?.bins.get(&i)?, &f.placement) {
            (a, BinPlacement::Hosted { slot }, Placement::AtStockSlot { entry }) => {
                Some((i, stub_for(&a.slots[*slot].ref_path, entry, &f.data)))
            }
            _ => None,
        })
        .collect();
    let mut written: HashMap<u64, &[u8]> = HashMap::new();
    let mut bins: Vec<(String, &[u8])> = Vec::new();
    if let Some(a) = asg {
        for s in &a.slots {
            let first = s.files[0];
            let data = if plan.files[first].is_bin() { bin_of(first) } else { &plan.files[first].data };
            written.insert(s.slot_hash, data);
            if plan.files[first].is_bin() {
                bins.push((format!("{} (container slot {})", plan.files[first].label, s.ref_path), data));
            }
        }
    }
    for (i, f) in plan.files.iter().enumerate() {
        let data: &[u8] = match (&f.placement, asg.and_then(|a| a.bins.get(&i))) {
            (Placement::InPlace { .. }, _) => &f.data,
            (Placement::AtStockSlot { .. }, Some(BinPlacement::InPlace { .. })) => bin_of(i),
            (Placement::AtStockSlot { .. }, _) => match stubs.iter().find(|s| s.0 == i) {
                Some((_, stub)) => stub,
                None => continue,
            },
            (Placement::Relocated { .. }, _) => continue,
        };
        for &h in if f.aliases.is_empty() { std::slice::from_ref(&f.path_hash) } else { f.aliases.as_slice() } {
            written.insert(h, data);
        }
        if f.is_bin() {
            bins.push((f.label.clone(), data));
        }
    }
    written.extend(plan.copies.iter().map(|f| (f.path_hash, &*f.data)));
    let set = FinalSet {
        index,
        replaced: view.replaced(),
        containers: tocs.iter().map(|t| t.as_ref()).collect(),
        written,
        moved: plan.relocated_keys(),
        synthesized: asg.map(|a| a.slots.iter().map(|s| s.slot_hash).collect()).unwrap_or_default(),
    };
    set.check(&bins)
}

#[cfg(test)]
mod tests;
