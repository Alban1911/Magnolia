//! One part of a mod from its plan to its exact bytes: the interface every kind of part (skin, map, UI,
//! shaders, file overrides) implements.
//!
//! A part plans itself in a [`PoolView`]: the container slots it may use, whatever containers they
//! are in ([`PartPlanner::plan`], pure). The result says which slots it used, which stock entries it
//! writes, and how to produce the exact bytes ([`PlannedPart::prepare`]), which `Applier` writes.

use super::{ApplyDirectives, SlotWrite, StockSlotPatch};
use crate::catalog::ContainerWad;
use crate::files::norm_path;
use crate::formats::wad::{self, TocEntry};
use crate::game::index::GameIndex;
use crate::game::livecheck::{replaceable_mount, ContainerStore, LiveEnv};
use crate::packing::fit::PayloadKind;
use crate::packing::slotprep::prepare_for_slot_at_level;
use crate::planning::own_shader::ShaderNeed;
use crate::planning::stack_solver::pool::PoolItem;
use crate::planning::stack_solver::view::{PoolCont, PoolSlots, PoolView};
use anyhow::{anyhow, bail, Context, Result};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// What applying one part of a mod (a champion skin, a game_data part, or generic overrides) needs,
/// whatever containers are mounted: the solver gives every item a slot (passed back through
/// [`ApplyDirectives`]) and builds exact conflict locks from the stock writes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartRequirements {
    /// Human label, e.g. `"kayn skin0"`, `"UI game_data"`, `"overrides"`.
    pub label: String,
    /// Every payload that needs a container slot (none when everything fits in place).
    pub items: Vec<PoolItem>,
    /// See `PlannedPart::levels`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub levels: Option<Vec<(u64, i32)>>,
    /// Custom shaders that need an unused TFT shader host in `ShaderCache.dx11.wad.client`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shader_needs: Vec<ShaderNeed>,
    /// Mount WADs (Game-relative) whose containers may hold them (`None`: any replaceable mount).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mounts: Option<Vec<String>>,
    /// Every stock entry the part writes (in place or as a stub): `(lowercase Game-relative WAD path, path_hash)`.
    pub stock_writes: Vec<(String, u64)>,
    /// Non-fatal notes for the user (e.g. slot-collision conditions).
    pub warnings: Vec<String>,
}

/// A part of a mod, ready to be planned in any set of slots.
pub(crate) trait PartPlanner: Send + Sync {
    /// Mount WADs (Game-relative) whose containers may hold the part's files. `None`: any.
    fn mounts(&self) -> Option<Vec<String>> {
        None
    }

    /// Whether some of its textures can only be installed at a lower quality (`ModDescriptor::lossless`).
    fn quality_matters(&self) -> bool {
        false
    }

    /// Plan the part in the slots of `view`. The same view always gives the same plan. Refused for
    /// size (`SizeRefusal`) when some file has no slot.
    fn plan<'p>(&'p self, view: &PoolView<'p>) -> Result<PlannedPart<'p>>;
}

/// Exact bytes of a part, aligned and verified.
#[derive(Clone)]
pub(crate) struct PreparedPart {
    /// Per container of [`PlannedPart::directives`], its WADs with spare slots included.
    pub(crate) containers: Vec<Vec<SlotWrite>>,
    pub(crate) patches: Vec<StockSlotPatch>,
}

impl PreparedPart {
    fn size(&self) -> usize {
        let writes = self.containers.iter().flatten().map(|w| w.bytes.len());
        writes.chain(self.patches.iter().map(|p| p.bytes.len())).sum()
    }
}

/// See [`PartPlanner::plan`].
pub(crate) struct PlannedPart<'p> {
    /// Display label for the list of applied mods.
    pub(crate) label: String,
    /// Short name used in backup and container file names.
    pub(crate) tag: String,
    /// Every payload that needs a container slot, for the solver.
    pub(crate) items: Vec<PoolItem>,
    /// The rewritten BINs that fit their stock slot, with the zstd level it takes (`None`: the part does not
    /// tell). Whatever slots the other files get, each then takes about as much room.
    pub(crate) levels: Option<Vec<(u64, i32)>>,
    /// Custom shaders that need an unused TFT shader host in `ShaderCache.dx11.wad.client`.
    pub(crate) shader_needs: Vec<ShaderNeed>,
    /// The slots used: planning with them again gives this very plan.
    pub(crate) directives: ApplyDirectives,
    /// Every stock entry written, with every other path stored in the same chunk.
    pub(crate) stock_writes: Vec<(String, u64)>,
    /// The stored chunks among them, `(lowercase Game-relative WAD path, offset)`, that keep what the game has
    /// there: stock BINs that only name the part's moved files by their new names.
    pub(crate) follows: Vec<(String, u32)>,
    pub(crate) warnings: Vec<String>,
    /// See `ApplyOutcome::skipped`.
    pub(crate) skipped: Vec<String>,
    /// One-line description of the plan.
    pub(crate) summary: String,
    pub(crate) prepare: Box<dyn Fn() -> Result<PreparedPart> + Send + Sync + 'p>,
}

impl PlannedPart<'_> {
    /// The same part with its bytes made, and how many they are.
    pub(crate) fn made(&self) -> Result<(PlannedPart<'static>, usize)> {
        let bytes = (self.prepare)()?;
        let size = bytes.size();
        let part = PlannedPart {
            label: self.label.clone(),
            tag: self.tag.clone(),
            items: self.items.clone(),
            levels: self.levels.clone(),
            shader_needs: self.shader_needs.clone(),
            directives: self.directives.clone(),
            stock_writes: self.stock_writes.clone(),
            follows: self.follows.clone(),
            warnings: self.warnings.clone(),
            skipped: self.skipped.clone(),
            summary: self.summary.clone(),
            prepare: Box::new(move || Ok(bytes.clone())),
        };
        Ok((part, size))
    }
}

/// One payload for a container slot.
pub(crate) struct ContainerPayload<'x> {
    pub(crate) slot_hash: u64,
    /// The synthesized path BINs use for the slot (a bank's ID comes from its stem; PROP padding is
    /// named after it).
    pub(crate) ref_path: &'x str,
    pub(crate) data: Cow<'x, [u8]>,
    pub(crate) label: &'x str,
    /// Lowest zstd level worth trying (`fit::MEASURE_LEVEL` when unknown).
    pub(crate) min_level: i32,
}

/// The aligned slot writes of `payloads`, per container of `directives`.
pub(crate) fn container_writes(
    index: &GameIndex,
    conts: &[PoolCont],
    directives: &ApplyDirectives,
    payloads: &[ContainerPayload],
) -> Result<Vec<Vec<SlotWrite>>> {
    directives
        .containers
        .iter()
        .map(|pc| {
            let cw = conts
                .iter()
                .find(|c| c.cw.id == pc.container)
                .ok_or_else(|| anyhow!("container {} is not in the plan", pc.container))?
                .cw;
            let toc = toc_of(index, cw)?;
            let mine: HashSet<u64> = pc.slots.iter().map(|s| s.0).collect();
            payloads
                .par_iter()
                .filter(|p| mine.contains(&p.slot_hash))
                .map(|p| {
                    if wad::path_hash(p.ref_path) != p.slot_hash {
                        bail!(
                            "internal error: {} was planned with the path {}, which does not lead to slot {:016x}",
                            p.label,
                            p.ref_path,
                            p.slot_hash
                        );
                    }
                    let e = toc
                        .get(p.slot_hash)
                        .ok_or_else(|| anyhow!("slot {:016x} is not in {} {}", p.slot_hash, cw.patch, cw.wad_path))?;
                    let bytes =
                        prepare_for_slot_at_level(&p.data, PayloadKind::detect(&p.data), e, p.ref_path, p.min_level)
                            .with_context(|| format!("{} -> {} ({} {})", p.label, p.ref_path, cw.patch, cw.wad_path))?;
                    Ok(SlotWrite { off: e.off, bytes })
                })
                .collect::<Result<Vec<_>>>()
        })
        .collect()
}

/// The table of contents of a container, or of the installed WAD whose spare slots `cw` stands for.
fn toc_of(index: &GameIndex, cw: &ContainerWad) -> Result<Arc<wad::Toc>> {
    if cw.is_spare() {
        index.toc(&cw.wad_path)
    } else {
        ContainerStore::global().toc(cw)
    }
}

/// The tables of contents of the containers of `view`.
pub(crate) fn view_tocs(index: &GameIndex, view: &PoolView) -> Result<Vec<Arc<wad::Toc>>> {
    view.conts.iter().map(|c| toc_of(index, c.cw)).collect()
}

/// `prepared` with what goes to spare slots of the install (planned by `directives`) as stock slot
/// patches: they are backed up, written and restored like any other file of the game.
pub(super) fn spare_as_patches(
    index: &GameIndex,
    directives: &ApplyDirectives,
    prepared: PreparedPart,
) -> Result<PreparedPart> {
    let PreparedPart { containers, mut patches } = prepared;
    if containers.len() != directives.containers.len() {
        bail!("internal error: {} container(s) planned, {} prepared", directives.containers.len(), containers.len());
    }
    let mut left = Vec::new();
    for (pc, writes) in directives.containers.iter().zip(containers) {
        if !pc.is_spare() {
            left.push(writes);
            continue;
        }
        let rel = index.rel(&pc.mount).ok_or_else(|| anyhow!("{} is not installed", pc.mount))?;
        let toc = index.toc(rel)?;
        let at: HashMap<u32, &TocEntry> = pc.slots.iter().filter_map(|s| toc.get(s.0)).map(|e| (e.off, e)).collect();
        for w in writes {
            let e = at.get(&w.off).ok_or_else(|| anyhow!("offset {} of {rel} is no planned slot", w.off))?;
            let link = format!("mod file in the unused slot {:016x}", e.path_hash);
            patches.push(StockSlotPatch::new(rel, e, w.bytes, link));
        }
    }
    Ok(PreparedPart { containers: left, patches })
}

/// What the containers holding a part's files take away from the player (`directives`: the slots
/// it uses): the stock content of their mounts, and what they break in disabled game modes.
pub(crate) fn container_warnings(
    live: &LiveEnv,
    view: &PoolView,
    directives: &ApplyDirectives,
    who: &str,
) -> Vec<String> {
    let used: Vec<(&PoolCont, &PoolSlots)> = directives
        .containers
        .iter()
        .filter(|pc| !pc.is_spare())
        .filter_map(|pc| Some((view.conts.iter().find(|c| norm_path(&c.mount) == pc.mount)?, pc)))
        .collect();
    let mut out: Vec<String> = used
        .iter()
        .filter_map(|(c, _)| replaceable_mount(live.index, &live.locale, &c.mount)?.warning)
        .map(|w| format!("{who}: {w}"))
        .collect();
    let conts: Vec<(&ContainerWad, &str)> = used.iter().map(|(c, _)| (c.cw, c.mount.as_str())).collect();
    let written: Vec<(u64, &str)> =
        used.iter().flat_map(|(c, pc)| pc.slots.iter().map(move |s| (s.0, c.mount.as_str()))).collect();
    out.extend(live.mode_warning(who, &conts, &written));
    out
}
