//! A UI `game_data.yaml` part as a [`PartPlanner`], and the check of its plan before anything is built.

use super::analyze::{analyze, Analysis};
use super::place::{place, UiPlan, WriteKind};
use super::UiEnv;
use crate::apply::state::{
    container_warnings, container_writes, view_tocs, ContainerPayload, PartPlanner, PlannedPart, PreparedPart,
    StockSlotPatch,
};
use crate::apply::without_repeats;
use crate::catalog::Catalog;
use crate::files::norm_path;
use crate::formats::gamedata::GameDataModule;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::is_prop_like;
use crate::game::index::GameIndex;
use crate::game::livecheck::{fixed_mount_order, replaceable_mounts, LiveEnv};
use crate::game::selfcheck::FinalSet;
use crate::packing::fit::MEASURE_LEVEL;
use crate::packing::slotprep::prepare_for_slot;
use crate::planning::overrides::{shared_chunks, ChunkWrite, SharedChunks};
use crate::planning::stack_solver::view::PoolView;
use anyhow::{anyhow, bail, Context, Result};
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use xxhash_rust::xxh3::xxh3_64;

/// Position of the last WAD the client mounts before the map stage (`fixed_mount_order`).
const EARLY: u32 = 10;

/// The UI part of a mod, edited and classified: everything that does not depend on the containers.
pub(crate) struct UiPart<'e> {
    loaded: &'e LoadedMod,
    index: &'e GameIndex,
    live: &'e LiveEnv<'e>,
    analysis: Analysis,
    /// The replaceable mounts of the install (normalized).
    mounts: HashSet<String>,
    /// Those of `mounts` the client mounts too late for this part.
    late: HashSet<String>,
}

impl<'e> UiPart<'e> {
    /// `loaded` holds exactly this part's entries ([`super::ui_claim`]). Fails when an edit cannot be
    /// applied or a file cannot be placed.
    pub(crate) fn new(
        loaded: &'e LoadedMod,
        modules: &[GameDataModule],
        index: &'e GameIndex,
        live: &'e LiveEnv<'e>,
        catalog: &Catalog,
    ) -> Result<UiPart<'e>> {
        let env = UiEnv { locale: &live.locale, catalog, index, other_mounts: &live.not_stock };
        let analysis = analyze(loaded, modules, &env)?;
        let startup_only = needs_startup_mounts(&analysis);
        let all = replaceable_mounts(index, &live.locale);
        let late = all.iter().filter(|m| startup_only && m.pos > EARLY).map(|m| norm_path(&m.rel)).collect();
        let mounts = all.iter().map(|m| norm_path(&m.rel)).collect();
        Ok(UiPart { loaded, index, live, analysis, mounts, late })
    }

    /// See [`PlannedPart::follows`].
    fn follows(&self) -> Vec<(String, u32)> {
        let stock = self.analysis.bins.iter().filter(|b| b.stock);
        stock.flat_map(|b| b.owners.iter().map(|(rel, e)| (norm_path(rel), e.off))).collect()
    }
}

impl PartPlanner for UiPart<'_> {
    /// The spare slots of the install (`planning::spare_slots`) are bound by the same rule as the mounts.
    fn mounts(&self) -> Option<Vec<String>> {
        (!self.late.is_empty()).then(|| fixed_mount_order(&self.live.locale).into_iter().take(EARLY as usize).collect())
    }

    fn plan<'p>(&'p self, view: &PoolView<'p>) -> Result<PlannedPart<'p>> {
        let mut plan = place(&self.analysis, &self.mounts, view)?;
        let chunks = ui_chunks(&plan, self.loaded, self.index)?;
        plan.stock = without_repeats(std::mem::take(&mut plan.stock), &chunks.duplicates);
        let used: Vec<(u64, u64)> = plan.slots.iter().map(|w| (w.slot_hash, w.key)).collect();
        let directives = view.directives(&used, Vec::new());
        let mut warnings = self.analysis.warnings.clone();
        warnings.extend(chunks.warning.iter().map(|w| format!("UI game_data: {w}")));
        if !view.union {
            if let Some(c) = directives.containers.iter().find(|c| self.late.contains(&c.mount)) {
                bail!("internal error: this UI mod edits files the client reads before {} is mounted, but was given container slots there", c.mount);
            }
            ui_self_check(&plan, self.loaded, self.index, view)?;
            warnings.extend(container_warnings(self.live, view, &directives, "UI mod"));
        }
        let mut summary = std::mem::take(&mut plan.summary);
        summary.push(format!(
            "{} container slot(s), stock writes: {}, {} mod file(s) placed",
            plan.slots.len(),
            write_counts(&plan),
            self.loaded.entries.len()
        ));
        let (conts, dirs) = (view.conts.clone(), directives.clone());
        Ok(PlannedPart {
            entry: ("UI/HUD".to_string(), 0),
            tag: "ui".to_string(),
            items: std::mem::take(&mut plan.items),
            levels: None,
            shader_needs: Vec::new(),
            directives,
            stock_writes: chunks.keys,
            follows: self.follows(),
            warnings,
            skipped: Vec::new(),
            summary: summary.join("\n"),
            prepare: Box::new(move || {
                let payloads: Vec<ContainerPayload> = plan
                    .slots
                    .iter()
                    .map(|w| ContainerPayload {
                        slot_hash: w.slot_hash,
                        ref_path: &w.slot_path,
                        data: Cow::Borrowed(&w.data),
                        label: &w.label,
                        min_level: MEASURE_LEVEL,
                    })
                    .collect();
                let containers = container_writes(self.index, &conts, &dirs, &payloads)?;
                let patches = plan
                    .stock
                    .par_iter()
                    .map(|w| {
                        // PROP padding is named after the slot (`slotprep::prop_pad_key`).
                        let bytes = prepare_for_slot(&w.data, w.kind, &w.entry, &w.link)
                            .with_context(|| format!("preparing {:?} write {} in {}", w.what, w.link, w.wad_rel))?;
                        Ok(StockSlotPatch::new(&w.wad_rel, &w.entry, bytes, w.link.clone()))
                    })
                    .collect::<Result<_>>()?;
                Ok(PreparedPart { containers, patches })
            }),
        })
    }
}

/// Whether the client reads a BIN the part writes before `Pushing Gameplay` (during `Bootstrap`,
/// `LoLCommon` or `GameSession`). `Maps/Shipping/Common.<locale>.wad.client` (mount #12) is only mounted
/// then: a BIN hosted there would not be found, and the game crashes at `GameSession`.
fn needs_startup_mounts(analysis: &Analysis) -> bool {
    analysis.bins.iter().any(|b| {
        let low = b.label.to_ascii_lowercase();
        b.owners.iter().any(|(r, _)| r.to_ascii_lowercase().contains("bootstrap"))
            || low.starts_with("clientstates/common/")
            || low.starts_with("clientstates/lolcommon/")
            || low.starts_with("ux/hud/globals")
    })
}

/// The check of a UI plan before it is built (`selfcheck`): every BIN it writes (container slots,
/// in-place BINs, stubs) names only paths that resolve once applied, with the content their
/// extension promises; none still names a mod file the plan stored elsewhere (container slot or
/// hosted font slot).
fn ui_self_check(plan: &UiPlan, loaded: &LoadedMod, index: &GameIndex, view: &PoolView) -> Result<()> {
    let mut written: HashMap<u64, &[u8]> = HashMap::new();
    let mut bins: Vec<(String, &[u8])> = Vec::new();
    let mut elsewhere: HashSet<u64> = HashSet::new();
    let tocs = view_tocs(index, view)?;
    for w in &plan.slots {
        written.insert(w.slot_hash, &w.data);
        elsewhere.insert(xxh3_64(&w.data));
        if is_prop_like(&w.data) {
            bins.push((format!("{} (container slot {})", w.label, w.slot_path), &w.data));
        }
    }
    let mut in_place: HashSet<u64> = HashSet::new();
    for w in &plan.stock {
        for h in index.chunk_aliases(&w.wad_rel, &w.entry)? {
            written.insert(h, &w.data);
            in_place.insert(h);
        }
        if w.what == WriteKind::HostedFont {
            elsewhere.insert(xxh3_64(&w.data));
        }
        if is_prop_like(&w.data) {
            bins.push((w.link.clone(), &w.data));
        }
    }
    let moved: HashSet<u64> = loaded
        .entries
        .iter()
        .filter(|e| !in_place.contains(&e.path_hash) && elsewhere.contains(&xxh3_64(&e.data)))
        .map(|e| e.path_hash)
        .collect();
    let set = FinalSet {
        index,
        replaced: view.replaced(),
        containers: tocs.iter().map(|t| t.as_ref()).collect(),
        written,
        moved,
        synthesized: plan.slots.iter().map(|w| w.slot_hash).collect(),
    };
    set.check(&bins)
}

/// The rule for chunks several paths share (`overrides::shared_chunks`) on the stock writes of `plan`:
/// the mod's files are the part's entries overriding installed WADs; every write counts as mod content
/// (patched targets, the mod's files and BINs, hosted fonts and their stubs).
fn ui_chunks(plan: &UiPlan, loaded: &LoadedMod, index: &GameIndex) -> Result<SharedChunks> {
    let mod_files: HashMap<(String, u64), &[u8]> = loaded
        .entries
        .iter()
        .filter_map(|e| Some(((norm_path(index.rel(&e.wad)?), e.path_hash), e.data.as_slice())))
        .collect();
    let writes: Vec<ChunkWrite> = plan
        .stock
        .iter()
        .map(|w| ChunkWrite { wad_rel: &w.wad_rel, entry: w.entry, content: &w.data, from_mod: true, label: &w.link })
        .collect();
    shared_chunks(index, &writes, &mod_files)?.map_err(|e| anyhow!("UNHANDLED: {e}"))
}

fn write_counts(plan: &UiPlan) -> String {
    let mut c: BTreeMap<&'static str, usize> = BTreeMap::new();
    for w in &plan.stock {
        let k = match w.what {
            WriteKind::Stub => "stubs",
            WriteKind::InPlaceBin => "in-place BINs",
            WriteKind::InPlaceFile => "in-place files",
            WriteKind::HostedFont => "hosted fonts",
        };
        *c.entry(k).or_default() += 1;
    }
    if c.is_empty() {
        return "none".to_string();
    }
    c.iter().map(|(k, n)| format!("{n} {k}")).collect::<Vec<_>>().join(", ")
}
