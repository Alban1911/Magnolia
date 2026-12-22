//! The install a stack is planned for, as the pool solver sees it.

use super::open::OpenMod;
use super::pool::{may_use, PoolMount, PoolRules};
use super::view::{PoolCont, PoolView};
use super::ModDescriptor;
use crate::apply::state::{mod_content_id, written_offsets, ActiveState};
use crate::catalog::{Catalog, ContainerSlot, ContainerWad};
use crate::files::norm_path;
use crate::game::index::GameIndex;
use crate::game::livecheck::{replaceable_mounts, ContainerStore, LiveEnv};
use crate::packing::pack::SlotUse;
use crate::planning::own_shader::{hides_shader_cache, spare_shaders, stand_in_shader_path, SpareShader};
use crate::planning::spare_slots::spare_wads;
use anyhow::{anyhow, Context, Result};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// Answers found once, by what was asked.
type Known<K, V> = Mutex<HashMap<K, V>>;

/// The install, the catalog and the rules of the mounts, shared by every part planned for a stack.
pub struct StackEnv<'a> {
    pub index: &'a GameIndex,
    pub catalog: &'a Catalog,
    /// Every container files can go in, by the index the solver knows it by: those of the catalog,
    /// then the WADs of the install with spare slots.
    pub(crate) conts: Vec<&'a ContainerWad>,
    /// The WADs of the install with spare slots (`planning::spare_slots`), which take no mount.
    spares: &'a [ContainerWad],
    /// Per entry of `spares`: the slots (path hashes) the applied mods hold or need as they are.
    spare_held: Vec<HashSet<u64>>,
    /// Unused TFT shaders in stock `ShaderCache.dx11.wad.client` that can host custom shaders (`None`:
    /// they could not be looked for).
    spare_shaders: Option<&'a [SpareShader]>,
    /// Files of [`StackEnv::spare_shaders`] (path hashes) the applied mods wrote or use, or that their
    /// containers hide.
    spare_shader_held: HashSet<u64>,
    pub live: LiveEnv<'a>,
    mounts: Vec<PoolMount>,
    /// Mounts no container may go over, with the reason.
    held: Vec<String>,
    /// `(container, mount)` -> per slot: may it be written there?
    writable: Known<(usize, usize), Arc<Vec<bool>>>,
    /// Paths of containers whose table of contents is at hand.
    paths: Known<usize, Arc<HashSet<u64>>>,
    /// `(container, mount)` -> why it is not valid there (empty: valid).
    validity: Known<(usize, usize), String>,
    /// The mods opened for their conditions, by id, when they are to be applied next
    /// ([`StackEnv::keeping_open`]).
    kept: Option<Known<String, OpenMod>>,
    _planning: Planning,
}

/// Frees what planning kept for the next plan on the same install. Not the sizes measured, which are
/// small and valid for good.
struct Planning;

impl Drop for Planning {
    fn drop(&mut self) {
        crate::apply::ui::forget_harvest();
        crate::planning::asset::forget_scanned();
        crate::packing::fit::release_buffers();
    }
}

impl<'a> StackEnv<'a> {
    /// An install without mods of ours (`apply::state::pristine_index` while some are applied): every
    /// replaceable mount is free, but those that hold a container (another tool's), which stays and is
    /// checked with ours.
    pub fn new(index: &'a GameIndex, catalog: &'a Catalog, locale: &str) -> Self {
        let live = LiveEnv::new(index, locale, catalog, &[]);
        let foreign = live.not_stock.clone();
        let (mut mounts, mut held) = (Vec::new(), Vec::new());
        for m in replaceable_mounts(index, &live.locale) {
            if foreign.contains(&norm_path(&m.rel)) {
                held.push(format!("{} already holds a container of another tool", m.rel));
            } else {
                mounts.push(PoolMount { rel: m.rel, fixed: None });
            }
        }
        Self::with(index, catalog, live, mounts, held, foreign.is_empty(), None)
    }

    /// The install with the mods of `state` applied: their containers stay, and the slots they
    /// hold in them are taken; a WAD they patched in place gets no container.
    pub(crate) fn with_active(
        index: &'a GameIndex,
        catalog: &'a Catalog,
        locale: &str,
        state: Option<&ActiveState>,
        cache: &std::path::Path,
    ) -> Result<Self> {
        let Some(state) = state else { return Ok(Self::new(index, catalog, locale)) };
        let held: Vec<String> = state.used_mounts_lower().into_iter().collect();
        let live = LiveEnv::new(index, locale, catalog, &held)
            .with_patched(crate::apply::state::wads_with_patched_slots(Some(state), std::iter::empty::<&str>()));
        let free: HashSet<String> = live.free_mounts().into_iter().map(|m| norm_path(&m.rel)).collect();
        let (mut mounts, mut held_by_others) = (Vec::new(), Vec::new());
        for m in replaceable_mounts(index, &live.locale) {
            let rel = norm_path(&m.rel);
            if let Some(rw) = state.replaced_wads.iter().find(|rw| norm_path(&rw.target_rel) == rel) {
                let c = catalog
                    .wads
                    .iter()
                    .position(|w| w.id == rw.container_id)
                    .ok_or_else(|| anyhow!("the container mounted at {} is not in the catalog", m.rel))?;
                let cw = &catalog.wads[c];
                let file = crate::apply::state::ensure_container_cached(cache, cw)?;
                let taken = written_offsets(rw, cw, &file, &index.abs(&m.rel))?;
                let toc = ContainerStore::global().toc(cw)?;
                let held = cw
                    .slots
                    .iter()
                    .filter_map(ContainerSlot::hash)
                    .filter(|h| toc.get(*h).is_none_or(|e| taken.contains(&e.off)))
                    .collect();
                mounts.push(PoolMount { rel: m.rel, fixed: Some((c, held)) });
            } else if free.contains(&rel) {
                mounts.push(PoolMount { rel: m.rel, fixed: None });
            } else if live.patched.contains(&rel) {
                held_by_others.push(format!("an applied mod patches {} in place", m.rel));
            } else {
                held_by_others.push(format!("{} already holds a container of another tool", m.rel));
            }
        }
        let stock = live.not_stock.is_empty();
        Ok(Self::with(index, catalog, live, mounts, held_by_others, stock, Some(state)))
    }

    /// `stock`: no WAD of the install is replaced by a container. `active`: the mods that stay.
    fn with(
        index: &'a GameIndex,
        catalog: &'a Catalog,
        live: LiveEnv<'a>,
        mounts: Vec<PoolMount>,
        held: Vec<String>,
        stock: bool,
        active: Option<&ActiveState>,
    ) -> Self {
        let known = spare_wads(index, &live.locale, stock);
        let spares = known.unwrap_or_default();
        let spare_held =
            spares.iter().map(|w| active.map(|st| st.held_spare_slots(index, w)).unwrap_or_default()).collect();
        let conts = catalog.wads.iter().chain(spares).collect();
        let spare_shaders = spare_shaders(index, &live.locale, stock, &live.not_stock);
        let mut spare_shader_held = HashSet::new();
        if let (Some(st), Some(shaders)) = (active, spare_shaders) {
            spare_shader_held = st.held_shader_hashes(index, shaders);
            let mut hidden: HashSet<u64> = HashSet::new();
            for rw in st.replaced_wads.iter().filter(|rw| hides_shader_cache(index, &rw.target_rel, &live.locale)) {
                match catalog.wads.iter().find(|w| w.id == rw.container_id).map(|cw| ContainerStore::global().toc(cw)) {
                    Some(Ok(toc)) => hidden.extend(toc.iter().map(|e| e.path_hash)),
                    // What it holds is not known: it may hide any of them.
                    _ => hidden.extend(shaders.iter().flat_map(SpareShader::files)),
                }
            }
            spare_shader_held.extend(shaders.iter().flat_map(SpareShader::files).filter(|h| hidden.contains(h)));
        }
        StackEnv {
            index,
            catalog,
            conts,
            spares,
            spare_held,
            spare_shaders,
            spare_shader_held,
            live,
            mounts,
            held,
            writable: Mutex::default(),
            paths: Mutex::default(),
            validity: Mutex::default(),
            kept: None,
            _planning: Planning,
        }
    }

    /// Keep the mods [`super::conditions_in`] opens (the last step of each) until the stack is solved,
    /// which then does not read them again. For an environment that applies what it checks.
    pub fn keeping_open(mut self) -> Self {
        self.kept = Some(Mutex::default());
        self
    }

    /// Forget those mods: they are not solved here after all.
    pub(crate) fn forget_open(&self) {
        if let Some(kept) = &self.kept {
            kept.lock().unwrap().clear();
        }
    }

    pub(super) fn keep(&self, open: OpenMod) {
        if let Some(kept) = &self.kept {
            kept.lock().unwrap().insert(open.desc.id.clone(), open);
        }
    }

    /// `desc` opened: the kept one when its file did not change, else read now.
    pub(super) fn open(&self, desc: &ModDescriptor) -> Result<OpenMod> {
        let kept = self.kept.as_ref().and_then(|k| k.lock().unwrap().remove(&desc.id));
        match kept {
            Some(o) if o.desc == *desc && o.content == mod_content_id(&desc.mod_path) => Ok(o),
            _ => OpenMod::open(desc, self),
        }
    }

    pub fn locale(&self) -> &str {
        &self.live.locale
    }

    /// The mount `rel` as the install spells it, when a container may go there or it has spare slots.
    pub(crate) fn mount_rel(&self, rel: &str) -> Option<String> {
        let mounts = self.mounts.iter().map(|m| &m.rel).chain(self.spares.iter().map(|w| &w.wad_path));
        mounts.into_iter().find(|m| norm_path(m) == norm_path(rel)).cloned()
    }

    /// The WADs with spare slots (none when they are not known).
    pub(crate) fn spares(&self) -> &'a [ContainerWad] {
        self.spares
    }

    /// Whether the applied mods hold one of the spare slots or shaders `used` (path hashes).
    pub(super) fn holds_spare(&self, used: &HashSet<u64>) -> bool {
        self.spare_held.iter().chain([&self.spare_shader_held]).any(|held| held.iter().any(|h| used.contains(h)))
    }

    /// See the field.
    pub(crate) fn spare_shaders(&self) -> Option<&'a [SpareShader]> {
        self.spare_shaders
    }

    /// See the field.
    pub(crate) fn spare_shader_held(&self) -> &HashSet<u64> {
        &self.spare_shader_held
    }

    /// No container over the WADs `patched` (normalized): the stack writes stock entries there.
    pub(crate) fn without_mounts(&self, patched: &HashSet<String>) -> StackRules<'_, 'a> {
        let idx: Vec<usize> =
            (0..self.mounts.len()).filter(|&m| !patched.contains(&norm_path(&self.mounts[m].rel))).collect();
        let mut unusable: Vec<String> = self
            .mounts
            .iter()
            .filter(|m| patched.contains(&norm_path(&m.rel)))
            .map(|m| format!("a mod of the stack patches {} in place", m.rel))
            .collect();
        unusable.extend(self.held.iter().cloned());
        let mut mounts: Vec<PoolMount> = idx.iter().map(|&m| self.mounts[m].clone()).collect();
        let first = self.catalog.wads.len();
        mounts.extend(
            self.spares
                .iter()
                .zip(&self.spare_held)
                .enumerate()
                .map(|(k, (w, held))| PoolMount { rel: w.wad_path.clone(), fixed: Some((first + k, held.clone())) }),
        );
        StackRules { env: self, mounts, idx, unusable }
    }

    /// Every slot of every catalog container, and every spare slot, a part could ever get, as one
    /// view: planning in it tells what the part needs. `only`: the mounts it may use (`None`: any).
    #[cfg(test)]
    pub(crate) fn union_view(&self, only: Option<&[String]>) -> PoolView<'a> {
        self.union_view_for_shaders(only, &[])
    }

    /// [`StackEnv::union_view`] with stand-in shader target paths for `shader_keys`, so BINs that
    /// define custom shaders are sized for the longest host shader name on the install.
    pub(crate) fn union_view_for_shaders(&self, only: Option<&[String]>, shader_keys: &[String]) -> PoolView<'a> {
        let allowed: Vec<usize> = (0..self.mounts.len()).filter(|&m| may_use(only, &self.mounts[m].rel)).collect();
        let mut slots: Vec<(usize, usize)> = (0..self.catalog.wads.len())
            .into_par_iter()
            .flat_map_iter(|c| {
                let mut ok = vec![false; self.catalog.wads[c].slots.len()];
                for &m in &allowed {
                    if self.known(c, m) != Some(false) {
                        ok.iter_mut().zip(self.free_slots(c, m).iter()).for_each(|(a, b)| *a |= b);
                    }
                }
                ok.into_iter().enumerate().filter(|(_, ok)| *ok).map(move |(s, _)| (c, s)).collect::<Vec<_>>()
            })
            .collect();
        for (c, w) in self.conts.iter().enumerate().filter(|(_, w)| w.is_spare() && may_use(only, &w.wad_path)) {
            slots.extend((0..w.slots.len()).map(|s| (c, s)));
        }
        // One path in several containers: the largest slot stands for it.
        slots.sort_by_key(|&(c, s)| {
            let x = &self.conts[c].slots[s];
            (std::cmp::Reverse((x.u, x.c)), c, s)
        });
        let conts = self.conts.iter().map(|&cw| PoolCont { mount: String::new(), cw }).collect();
        let mut v = PoolView::new(conts, slots.into_iter().map(|(c, s)| (c, s, None)));
        if !shader_keys.is_empty() {
            let stand_in = stand_in_shader_path(self.spare_shaders.unwrap_or_default());
            v.shaders = shader_keys.iter().map(|k| (k.clone(), stand_in.clone())).collect();
        }
        v.union = true;
        v
    }

    fn free_slots(&self, container: usize, mount: usize) -> Arc<Vec<bool>> {
        if let Some(v) = self.writable.lock().unwrap().get(&(container, mount)) {
            return v.clone();
        }
        // Build the install's hash-ownership index once, before the parallel lookups below.
        self.index.build_owner_index();
        let rel = &self.mounts[mount].rel;
        let v = Arc::new(
            self.catalog.wads[container]
                .slots
                .par_iter()
                .map(|s| self.live.slot_use(s, rel) == SlotUse::Free)
                .collect::<Vec<bool>>(),
        );
        self.writable.lock().unwrap().insert((container, mount), v.clone());
        v
    }

    fn known(&self, container: usize, mount: usize) -> Option<bool> {
        if let Some(v) = self.validity.lock().unwrap().get(&(container, mount)) {
            return Some(v.is_empty());
        }
        let v = self.live.known_validity(&self.catalog.wads[container], &self.mounts[mount].rel)?;
        let why = v.summary(3);
        let ok = why.is_empty();
        self.validity.lock().unwrap().insert((container, mount), why);
        Some(ok)
    }

    fn invalid(&self, container: usize, mount: usize) -> String {
        if let Some(v) = self.validity.lock().unwrap().get(&(container, mount)) {
            return v.clone();
        }
        let why = match self.live.validity(&self.catalog.wads[container], &self.mounts[mount].rel) {
            Ok(v) => v.summary(3),
            Err(e) => format!("cannot be checked: {e:#}"),
        };
        self.validity.lock().unwrap().insert((container, mount), why.clone());
        why
    }

    fn check(&self, set: &[(usize, usize)]) -> Result<(), String> {
        let name = |c: usize, m: usize| {
            format!("{} {} at {}", self.catalog.wads[c].patch, self.catalog.wads[c].wad_path, self.mounts[m].rel)
        };
        for &(c, m) in set {
            let why = self.invalid(c, m);
            if !why.is_empty() {
                return Err(format!("{}: {why}", name(c, m)));
            }
        }
        let store = ContainerStore::global();
        for (i, &(a, ma)) in set.iter().enumerate() {
            for &(b, mb) in &set[i + 1..] {
                let both = (|| -> Result<Vec<String>> {
                    let (ta, tb) = (store.toc(&self.catalog.wads[a])?, store.toc(&self.catalog.wads[b])?);
                    Ok(self.live.pair_errors(&ta, &self.mounts[ma].rel, &tb, &self.mounts[mb].rel))
                })()
                .context("cannot be checked")
                .unwrap_or_else(|e| vec![format!("{e:#}")]);
                if !both.is_empty() {
                    return Err(format!("{} with {}: {}", name(a, ma), name(b, mb), both.join("; ")));
                }
            }
        }
        Ok(())
    }

    fn container_paths(&self, container: usize) -> Arc<HashSet<u64>> {
        if let Some(p) = self.paths.lock().unwrap().get(&container) {
            return p.clone();
        }
        let cw = self.conts[container];
        if cw.is_spare() {
            // The rest of the WAD does not matter: its paths are never free in a container.
            let v: Arc<HashSet<u64>> = Arc::new(cw.slots.iter().filter_map(ContainerSlot::hash).collect());
            self.paths.lock().unwrap().insert(container, v.clone());
            return v;
        }
        match ContainerStore::global().cached_toc_only(cw) {
            Some(t) => {
                let v: Arc<HashSet<u64>> = Arc::new(t.iter().map(|e| e.path_hash).collect());
                self.paths.lock().unwrap().insert(container, v.clone());
                v
            }
            // Not at hand: the catalog's slots; `check` reads it before a layout is accepted.
            None => Arc::new(cw.slots.iter().filter_map(ContainerSlot::hash).collect()),
        }
    }
}

/// The rules of [`StackEnv`] with some mounts left out.
pub(crate) struct StackRules<'e, 'a> {
    env: &'e StackEnv<'a>,
    /// Index into the environment's mounts, per mount here (the spare WADs after them have none).
    idx: Vec<usize>,
    mounts: Vec<PoolMount>,
    /// Why the mounts left out take no container.
    unusable: Vec<String>,
}

impl StackRules<'_, '_> {
    /// The spare slots `used` (path hashes) stay as they are: a mod of the stack writes or names them.
    pub(crate) fn sparing(mut self, used: &HashSet<u64>) -> Self {
        let spares = self.env.spares.len();
        let first = self.mounts.len() - spares;
        for (m, w) in self.mounts[first..].iter_mut().zip(self.env.spares) {
            let held = &mut m.fixed.as_mut().expect("spare slots are always there").1;
            held.extend(w.slots.iter().filter_map(ContainerSlot::hash).filter(|h| used.contains(h)));
        }
        self
    }
}

impl PoolRules for StackRules<'_, '_> {
    fn mounts(&self) -> &[PoolMount] {
        &self.mounts
    }

    fn spares(&self) -> &[ContainerWad] {
        self.env.spares
    }

    fn writable(&self, container: usize, mount: usize) -> Vec<bool> {
        if self.env.conts[container].is_spare() {
            return vec![true; self.env.conts[container].slots.len()];
        }
        self.env.free_slots(container, self.idx[mount]).to_vec()
    }

    fn paths(&self, container: usize) -> Arc<HashSet<u64>> {
        self.env.container_paths(container)
    }

    fn known_valid(&self, container: usize, mount: usize) -> Option<bool> {
        if self.env.conts[container].is_spare() {
            return Some(false); // Asked for a mount only: they are none.
        }
        self.env.known(container, self.idx[mount])
    }

    fn unusable(&self) -> &[String] {
        &self.unusable
    }

    fn check(&self, set: &[(usize, usize)]) -> Result<(), String> {
        self.env.check(
            &set.iter()
                .filter(|&&(c, _)| !self.env.conts[c].is_spare())
                .map(|&(c, m)| (c, self.idx[m]))
                .collect::<Vec<_>>(),
        )
    }
}
