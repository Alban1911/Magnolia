//! A map `game_data.yaml` part as a [`PartPlanner`]: its addons in container slots, their bases
//! linked to them, and the check of what it writes.

use super::plan::plan_map_part;
use super::{MapPlan, SplitBin, StockTarget};
use crate::apply::pool_key;
use crate::apply::state::{
    container_warnings, container_writes, view_tocs, ContainerPayload, PartPlanner, PlannedPart, PreparedPart,
    StockSlotPatch,
};
use crate::formats::gamedata::GameDataModule;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{is_prop_like, PropBin};
use crate::formats::wad;
use crate::game::index::GameIndex;
use crate::game::livecheck::LiveEnv;
use crate::game::selfcheck::FinalSet;
use crate::packing::fit::{PayloadKind, PayloadSize, MEASURE_LEVEL};
use crate::packing::pack::PackItem;
use crate::packing::slotprep::prepare_for_slot;
use crate::planning::stack_solver::pool::{PoolItem, SizeRefusal};
use crate::planning::stack_solver::view::PoolView;
use anyhow::{bail, Context, Result};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

/// The map part of a mod, planned: everything that does not depend on the containers.
pub(crate) struct MapPart<'e> {
    index: &'e GameIndex,
    live: &'e LiveEnv<'e>,
    plan: MapPlan<'e>,
    /// The addons (`(pool key, item)`, per split BIN). PROP addons need type-3 slots.
    addons: Vec<(u64, PackItem)>,
}

impl<'e> MapPart<'e> {
    /// `loaded` holds exactly this part's entries ([`super::map_claim`]). Fails (`UNHANDLED:`) when an edit
    /// or a file cannot be placed.
    pub(crate) fn new(
        loaded: &'e LoadedMod,
        modules: Vec<GameDataModule>,
        index: &'e GameIndex,
        live: &'e LiveEnv<'e>,
    ) -> Result<MapPart<'e>> {
        let ex: Vec<&str> = live.not_stock.iter().map(String::as_str).collect();
        let plan = plan_map_part(loaded, modules, index, &ex)?;
        let addons = addon_items(&plan.splits);
        Ok(MapPart { index, live, plan, addons })
    }
}

/// Addon BINs as pool items.
pub(super) fn addon_items(splits: &[SplitBin]) -> Vec<(u64, PackItem)> {
    splits
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let size = PayloadSize::measure(&s.addon);
            let item = PackItem { key: i as u64, size, prefer_raw: false, raw_allowed: false, short_link: false };
            (pool_key(&s.target.wad_rel, s.target.entry.path_hash), item)
        })
        .collect()
}

/// The base of `sp` linked to its addon at `link`, at most `bound` characters long.
fn linked_base(sp: &SplitBin, link: &str, bound: usize) -> Result<Vec<u8>> {
    if link.len() > bound {
        bail!("addon slot path {link} is longer than the {bound} B the base of {} was sized for", sp.label);
    }
    let mut linked = sp.base.clone();
    linked.dependencies.push(link.as_bytes().to_vec());
    Ok(linked.to_bytes())
}

impl PartPlanner for MapPart<'_> {
    fn plan<'p>(&'p self, view: &PoolView<'p>) -> Result<PlannedPart<'p>> {
        let plan = &self.plan;
        let who = format!("{} map game_data", plan.label);
        let mut used = vec![false; view.slots.slots.len()];
        let (at, left) = view.place(&self.addons, &mut used, &|_, _| false);
        if !left.is_empty() {
            let why: Vec<String> =
                left.iter().map(|(i, r)| format!("{} (addon): {r}", plan.splits[*i].label)).collect();
            bail!(SizeRefusal(format!("{who}: {} addon BIN(s) cannot be hosted: {}", left.len(), why.join("; "))));
        }
        // Per split: its addon's slot, the link to it and the linked base.
        let slots: Vec<u64> = at.iter().map(|k| view.slot_hash(k.expect("placed"))).collect();
        let want: Vec<(u64, String)> = slots.iter().map(|h| (*h, ".bin".to_string())).collect();
        let paths = view.paths().get_all(&want)?;
        let links: Vec<String> = want.iter().map(|k| paths[k].clone()).collect();
        let bases: Vec<Vec<u8>> =
            plan.splits.iter().zip(&links).map(|(sp, l)| linked_base(sp, l, plan.dep_bound)).collect::<Result<_>>()?;
        let used: Vec<(u64, u64)> = slots.iter().copied().zip(self.addons.iter().map(|a| a.0)).collect();
        let directives = view.directives(&used, Vec::new());
        let mut warnings = plan.warnings.clone();
        if !view.union {
            map_self_check(plan, &bases, &slots, view, self.index)?;
            warnings.extend(container_warnings(self.live, view, &directives, &who));
        }
        let summary =
            format!("{}: {} in-place write(s), {} split BIN(s)", plan.label, plan.in_place.len(), plan.splits.len());
        let (conts, dirs) = (view.conts.clone(), directives.clone());
        Ok(PlannedPart {
            label: plan.label.clone(),
            tag: "map".to_string(),
            items: self
                .addons
                .iter()
                .zip(&plan.splits)
                .map(|((key, a), sp)| PoolItem {
                    key: *key,
                    label: format!("{} (addon)", sp.label),
                    size: a.size.into(),
                    raw_allowed: false,
                    splittable: false,
                    short_link: false,
                })
                .collect(),
            levels: None,
            shader_needs: Vec::new(),
            directives,
            stock_writes: plan.stock_writes(),
            follows: Vec::new(),
            warnings,
            skipped: Vec::new(),
            summary,
            prepare: Box::new(move || {
                let payloads: Vec<ContainerPayload> = plan
                    .splits
                    .iter()
                    .zip(slots.iter().zip(&links))
                    .map(|(sp, (h, link))| ContainerPayload {
                        slot_hash: *h,
                        ref_path: link,
                        data: Cow::Borrowed(&sp.addon),
                        label: &sp.label,
                        min_level: MEASURE_LEVEL,
                    })
                    .collect();
                let containers = container_writes(self.index, &conts, &dirs, &payloads)?;
                let patch = |t: &StockTarget, bytes, link| StockSlotPatch::new(&t.wad_rel, &t.entry, bytes, link);
                let mut patches = Vec::with_capacity(plan.in_place.len() + plan.splits.len());
                for w in &plan.in_place {
                    patches.push(patch(&w.target, w.slot_bytes()?, format!("in-place: {}", w.label)));
                }
                for ((sp, base), link) in plan.splits.iter().zip(&bases).zip(&links) {
                    let bytes = prepare_for_slot(base, PayloadKind::Prop, &sp.target.entry, &sp.label)
                        .with_context(|| format!("aligning the base of {} in place", sp.label))?;
                    eprintln!("[LINK ] {} (in place, {} objs moved -> {link})", sp.label, sp.moved);
                    patches.push(patch(&sp.target, bytes, format!("in-place+addon: {link}")));
                }
                Ok(PreparedPart { containers, patches })
            }),
        })
    }
}

/// The check of a map part before it is built (`selfcheck`): every BIN it writes (edited BINs in
/// place, split bases linked to their addon, the addons in their container slots) names only paths
/// that resolve once applied, with the content their extension promises. `bases`, `addons`: the
/// linked base and the addon's slot of each split, in order.
pub(super) fn map_self_check(
    plan: &MapPlan,
    bases: &[Vec<u8>],
    addons: &[u64],
    view: &PoolView,
    index: &GameIndex,
) -> Result<()> {
    let mut written: HashMap<u64, &[u8]> = HashMap::new();
    let mut bins: Vec<(String, &[u8])> = Vec::new();
    for w in &plan.in_place {
        for &h in &w.target.aliases {
            written.insert(h, &w.payload);
        }
        if is_prop_like(&w.payload) {
            bins.push((w.label.clone(), &w.payload));
        }
    }
    for ((sp, base), h) in plan.splits.iter().zip(bases).zip(addons) {
        for &h in &sp.target.aliases {
            written.insert(h, base);
        }
        if !PropBin::parse(base)?.dependencies.iter().any(|d| wad::path_hash(&String::from_utf8_lossy(d)) == *h) {
            bail!(
                "UNHANDLED: internal self-check failed: the base of {} does not link the slot of its addon",
                sp.label
            );
        }
        bins.push((format!("{} (base)", sp.label), base));
        written.insert(*h, &sp.addon);
        bins.push((format!("{} (addon)", sp.label), &sp.addon));
    }
    let tocs = view_tocs(index, view)?;
    let set = FinalSet {
        index,
        replaced: view.replaced(),
        containers: tocs.iter().map(|t| t.as_ref()).collect(),
        written,
        moved: HashSet::new(),
        synthesized: addons.iter().copied().collect(),
    };
    set.check(&bins)
}
