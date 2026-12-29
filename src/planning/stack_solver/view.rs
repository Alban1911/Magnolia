//! The slots one part of a mod plans in, whichever containers they belong to.
//!
//! The solver decides which containers are mounted and which slots a part may take; the part's own
//! planner sees them as ONE container ([`PoolView::slots`]) and never deals with mounts: a slot's
//! path hash says which container it is in ([`PoolView::cont_of`]). That is safe because a path
//! held by two mounted containers is never part of the pool (`stack_solver::pool`).

use crate::apply::state::ApplyDirectives;
use crate::catalog::{is_spare_id, ContainerSlot, ContainerWad};
use crate::files::norm_path;
use crate::packing::fit::{fit, SlotDims};
use crate::packing::pack::{pack, PackItem};
use crate::packing::pathsynth::RefPaths;
use anyhow::{anyhow, bail, Result};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// The slots one part uses in one mounted container, or the spare slots it uses in one WAD of the
/// install ([`PoolSlots::is_spare`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolSlots {
    /// Mount WAD the container replaces, or the WAD with the spare slots (Game-relative, lowercase, `/`).
    pub mount: String,
    /// Catalog container id.
    pub container: String,
    /// `(slot path hash, key of the payload in it)`, sorted.
    #[serde(with = "slot_list")]
    pub slots: Vec<(u64, u64)>,
}

impl PoolSlots {
    /// Slots of the install itself (`ContainerWad::spare`), written in place: nothing is mounted.
    pub fn is_spare(&self) -> bool {
        is_spare_id(&self.container)
    }
}

/// How a BIN no slot takes whole was split (`skin::split`): the same limit gives the same parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinSplit {
    /// Key of the BIN.
    pub key: u64,
    /// Largest part, decoded bytes.
    pub limit: u64,
    /// Slot the parts were sized for (type 3).
    pub usz: u64,
    pub csz: u64,
}

/// A slot list as one string (`slot:key,...` in hex): a skin has hundreds of them.
mod slot_list {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[(u64, u64)], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&v.iter().map(|(a, b)| format!("{a:x}:{b:x}")).collect::<Vec<_>>().join(","))
    }

    pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Vec<(u64, u64)>, D::Error> {
        let text = String::deserialize(d)?;
        text.split(',')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (a, b) = p.split_once(':')?;
                Some((u64::from_str_radix(a, 16).ok()?, u64::from_str_radix(b, 16).ok()?))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| D::Error::custom("bad slot list"))
    }
}

/// A container of the pool at its mount.
#[derive(Debug, Clone)]
pub struct PoolCont<'c> {
    /// Game-relative mount WAD, as the install spells it.
    pub mount: String,
    pub cw: &'c ContainerWad,
}

/// See the module docs.
#[derive(Debug, Clone)]
pub struct PoolView<'c> {
    pub conts: Vec<PoolCont<'c>>,
    /// Every slot the part may use, as one container (slot hashes are unique).
    pub slots: ContainerWad,
    /// Per slot of `slots`: its container (index into `conts`).
    from: Vec<usize>,
    index_of: HashMap<u64, usize>,
    /// Payload key -> the slot reserved for it (index into `slots`).
    assigned: HashMap<u64, usize>,
    /// BINs to split as recorded.
    pub splits: Vec<BinSplit>,
    /// Keys of the BINs the solver found no slot for whole.
    pub to_split: HashSet<u64>,
    /// See `PartRequirements::levels`, by payload key.
    pub levels: Option<HashMap<u64, i32>>,
    /// Custom shader host assignments for this mod (`orig objectPath lower -> host objectPath`).
    pub shaders: BTreeMap<String, String>,
    /// Every slot of every container a part could ever get: planning in it tells what the part
    /// needs. No container is mounted, so nothing about the mounted ones is checked.
    pub union: bool,
}

impl<'c> PoolView<'c> {
    /// `slots`: `(index into conts, index into that container's catalog slots, key it is reserved
    /// for)`. Of several slots with one path hash only the first is kept. The slots are listed by
    /// mount, then as in the catalog, whatever the order given: planners that pack into them (ties
    /// go to the first) do the same with the slots a solution recorded.
    pub fn new(conts: Vec<PoolCont<'c>>, slots: impl IntoIterator<Item = (usize, usize, Option<u64>)>) -> Self {
        let mut seen = HashSet::new();
        let mut kept: Vec<(usize, usize, u64, Option<u64>)> = slots
            .into_iter()
            .filter_map(|(c, s, key)| Some((c, s, conts[c].cw.slots[s].hash()?, key)))
            .filter(|(_, _, h, _)| seen.insert(*h))
            .collect();
        let mounts: Vec<String> = conts.iter().map(|c| norm_path(&c.mount)).collect();
        kept.sort_unstable_by_key(|&(c, s, _, _)| (&mounts[c], c, s));
        let index_of = kept.iter().enumerate().map(|(i, k)| (k.2, i)).collect();
        let assigned = kept.iter().enumerate().filter_map(|(i, k)| Some((k.3?, i))).collect();
        let list: Vec<ContainerSlot> = kept.iter().map(|&(c, s, _, _)| conts[c].cw.slots[s].clone()).collect();
        let from = kept.iter().map(|k| k.0).collect();
        let mut virt = ContainerWad {
            id: "pool".into(),
            patch: "pool".into(),
            wad_path: "of container slots".into(),
            slots: list,
            ..Default::default()
        };
        virt.recount_slots();
        PoolView {
            conts,
            slots: virt,
            from,
            index_of,
            assigned,
            splits: Vec::new(),
            to_split: HashSet::new(),
            levels: None,
            shaders: BTreeMap::new(),
            union: false,
        }
    }

    /// Return this view with custom shader host assignments set.
    pub fn with_shaders(mut self, shaders: BTreeMap<String, String>) -> Self {
        self.shaders = shaders;
        self
    }

    /// Return this view with what is known of the part from planning it before.
    pub fn with_levels(mut self, levels: Option<&Vec<(u64, i32)>>) -> Self {
        self.levels = levels.map(|l| l.iter().copied().collect());
        self
    }

    /// The slots recorded in `d`, each reserved for its payload, in the containers `wads`.
    /// `mount_rel` spells a normalized mount as the install does (`None`: no container may go there).
    pub fn from_directives(
        d: &ApplyDirectives,
        wads: &[&'c ContainerWad],
        mount_rel: impl Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        let mut conts = Vec::new();
        let mut slots = Vec::new();
        let mut mounts = HashSet::new();
        for (c, p) in d.containers.iter().enumerate() {
            let cw = *wads
                .iter()
                .find(|w| w.id == p.container)
                .ok_or_else(|| anyhow!("the planned container {} is not in the catalog", p.container))?;
            let mount =
                mount_rel(&p.mount).ok_or_else(|| anyhow!("no container may be mounted over {} now", p.mount))?;
            if !mounts.insert(norm_path(&mount)) {
                bail!("the plan gives {mount} two containers");
            }
            let index: HashMap<u64, usize> =
                cw.slots.iter().enumerate().filter_map(|(i, s)| Some((s.hash()?, i))).collect();
            for (h, key) in &p.slots {
                let i =
                    index.get(h).ok_or_else(|| anyhow!("slot {h:016x} is not in catalog container {}", p.container))?;
                slots.push((c, *i, Some(*key)));
            }
            conts.push(PoolCont { mount, cw });
        }
        let mut v = PoolView::new(conts, slots);
        v.splits = d.splits.clone();
        v.shaders = d.shaders.iter().cloned().collect();
        Ok(v)
    }

    /// The paths BINs planned in this view are given for their slots.
    pub fn paths(&self) -> RefPaths {
        if self.union {
            RefPaths::StandIn
        } else {
            RefPaths::Real
        }
    }

    /// The mounts the containers of the view replace.
    pub fn replaced(&self) -> Vec<String> {
        self.conts.iter().filter(|c| !c.cw.is_spare()).map(|c| c.mount.clone()).collect()
    }

    /// The slot reserved for `key`.
    pub fn slot_for(&self, key: u64) -> Option<usize> {
        self.assigned.get(&key).copied()
    }

    /// Slots reserved for some payload.
    pub fn reserved(&self) -> HashSet<usize> {
        self.assigned.values().copied().collect()
    }

    /// Index into `slots` of the slot with this path hash.
    pub fn index_of(&self, slot_hash: u64) -> Option<usize> {
        self.index_of.get(&slot_hash).copied()
    }

    /// The container (index into `conts`) holding the slot with this path hash.
    pub fn cont_of(&self, slot_hash: u64) -> Option<usize> {
        self.index_of(slot_hash).map(|i| self.from[i])
    }

    /// Path hash of slot `i`.
    pub fn slot_hash(&self, i: usize) -> u64 {
        self.slots.slots[i].hash().expect("view slots have valid hashes")
    }

    /// Dimensions of slot `i`.
    pub fn dims(&self, i: usize) -> SlotDims {
        SlotDims::from(&self.slots.slots[i])
    }

    /// Place `items` (`(pool key, item)`): each in the slot reserved for its key when it still fits
    /// there (`fits`: the exact check for an item whose size estimate alone refuses it), the others
    /// packed into the slots reserved for nothing. `used` (a flag per slot) is updated. Returns the
    /// slot of every item (`None`: not placed) and a reason per item left out.
    pub fn place(
        &self,
        items: &[(u64, PackItem)],
        used: &mut [bool],
        fits: &(dyn Fn(usize, SlotDims) -> bool + Sync),
    ) -> (Vec<Option<usize>>, Vec<(usize, String)>) {
        let mut placed: Vec<Option<usize>> = items
            .par_iter()
            .enumerate()
            .map(|(i, (key, it))| {
                let k = self.slot_for(*key).filter(|&k| !used[k])?;
                let dims = self.dims(k);
                (it.takes_name(self.slot_hash(k))
                    && (dims.typ == 3 || it.raw_allowed || it.prefer_raw)
                    && (fit(&it.size, dims).is_ok() || fits(i, dims)))
                .then_some(k)
            })
            .collect();
        for p in &mut placed {
            // Two items with one key: the first has the slot.
            if let Some(k) = *p {
                if std::mem::replace(&mut used[k], true) {
                    *p = None;
                }
            }
        }
        let pending: Vec<PackItem> = items
            .iter()
            .enumerate()
            .filter(|(i, _)| placed[*i].is_none())
            .map(|(i, (_, it))| PackItem { key: i as u64, ..it.clone() })
            .collect();
        if pending.is_empty() {
            return (placed, Vec::new());
        }
        let reserved = self.reserved();
        let res = pack(&pending, &self.slots.slots, |s: &ContainerSlot| {
            s.hash().and_then(|h| self.index_of(h)).is_some_and(|k| !used[k] && !reserved.contains(&k))
        });
        for a in &res.assignments {
            placed[a.key as usize] = Some(a.slot_index);
            used[a.slot_index] = true;
        }
        let mut left: Vec<(usize, String)> =
            res.unfitted.into_iter().map(|u| (u.key as usize, u.reason.to_string())).collect();
        left.sort_by_key(|u| u.0);
        (placed, left)
    }

    /// The directives that plan the same way again: the slots `used` (`(slot hash, key)`) grouped by
    /// container, in the order of `conts`; containers without one are left out.
    pub fn directives(&self, used: &[(u64, u64)], splits: Vec<BinSplit>) -> ApplyDirectives {
        self.directives_with_shaders(used, splits, Vec::new())
    }

    /// [`PoolView::directives`] also recording the custom shader host assignments this part used.
    pub fn directives_with_shaders(
        &self,
        used: &[(u64, u64)],
        splits: Vec<BinSplit>,
        mut shaders: Vec<(String, String)>,
    ) -> ApplyDirectives {
        let mut containers: Vec<PoolSlots> = self
            .conts
            .iter()
            .map(|c| PoolSlots { mount: norm_path(&c.mount), container: c.cw.id.clone(), slots: Vec::new() })
            .collect();
        for &(h, key) in used {
            if let Some(c) = self.cont_of(h) {
                containers[c].slots.push((h, key));
            }
        }
        containers.retain(|c| !c.slots.is_empty());
        containers.iter_mut().for_each(|c| c.slots.sort_unstable());
        shaders.sort();
        shaders.dedup();
        ApplyDirectives { containers, splits, shaders }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Catalog;

    fn cont(id: &str, slots: &[(u64, u64)]) -> ContainerWad {
        ContainerWad {
            id: id.into(),
            slots: slots
                .iter()
                .map(|(h, u)| ContainerSlot { p: String::new(), h: format!("{h:016x}"), t: 3, u: *u, c: *u })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn directives_give_the_same_view_back() {
        let catalog = Catalog {
            wads: vec![cont("a", &[(1, 10), (2, 20)]), cont("b", &[(3, 30), (4, 40)])],
            ..Default::default()
        };
        let wads: Vec<&ContainerWad> = catalog.wads.iter().collect();
        let conts = || {
            catalog
                .wads
                .iter()
                .zip(["DATA/M1", "DATA/M2"])
                .map(|(cw, m)| PoolCont { mount: m.into(), cw })
                .collect::<Vec<_>>()
        };
        let v = PoolView::new(conts(), [(0, 0, None), (0, 1, Some(70)), (1, 0, Some(71)), (1, 1, None)]);
        assert_eq!(v.slot_for(71).map(|i| v.dims(i).usz), Some(30));
        assert_eq!((v.cont_of(2), v.cont_of(4), v.cont_of(9)), (Some(0), Some(1), None));
        let split = BinSplit { key: 71, limit: 5, usz: 30, csz: 30 };
        let d = v.directives(&[(3, 71), (2, 70)], vec![split]);
        assert_eq!(
            d.containers.iter().map(|c| (c.mount.as_str(), c.container.as_str(), c.slots.clone())).collect::<Vec<_>>(),
            vec![("data/m1", "a", vec![(2, 70)]), ("data/m2", "b", vec![(3, 71)])]
        );
        let text = serde_json::to_string(&d).unwrap();
        assert_eq!(serde_json::from_str::<ApplyDirectives>(&text).unwrap(), d);
        let back = PoolView::from_directives(&d, &wads, |m| Some(m.to_uppercase())).unwrap();
        assert_eq!((back.slots.slots.len(), back.slot_for(70), back.slot_for(71)), (2, Some(0), Some(1)));
        assert_eq!(back.splits, vec![split]);
        assert_eq!(back.directives(&[(3, 71), (2, 70)], vec![split]), d);
        // The order the slots are given in does not matter.
        let w = PoolView::new(conts(), [(1, 1, None), (1, 0, Some(71)), (0, 1, Some(70)), (0, 0, None)]);
        assert_eq!(
            w.slots.slots.iter().map(|s| s.u).collect::<Vec<_>>(),
            v.slots.slots.iter().map(|s| s.u).collect::<Vec<_>>()
        );
        assert_eq!((w.slot_for(70), w.slot_for(71), w.cont_of(4)), (v.slot_for(70), v.slot_for(71), Some(1)));
        // Unknown container or slot: refused, never guessed.
        let mut bad = d.clone();
        bad.containers[0].container = "gone".into();
        assert!(PoolView::from_directives(&bad, &wads, |m| Some(m.into())).is_err());
        let mut bad = d;
        bad.containers[0].slots[0].0 = 99;
        assert!(PoolView::from_directives(&bad, &wads, |m| Some(m.into())).is_err());
    }

    #[test]
    fn a_path_held_twice_is_listed_once() {
        let catalog = Catalog { wads: vec![cont("a", &[(1, 10)]), cont("b", &[(1, 30)])], ..Default::default() };
        let conts = catalog.wads.iter().map(|cw| PoolCont { mount: String::new(), cw }).collect();
        assert_eq!(PoolView::new(conts, [(0, 0, None), (1, 0, None)]).slots.slots.len(), 1);
    }
}
