//! A champion's skin as a [`PartPlanner`].

use super::checks::{skin_bank_ids, skin_chunks, skin_self_check};
use crate::apply::state::{
    container_warnings, container_writes, ContainerPayload, PartPlanner, PlannedPart, PreparedPart, StockSlotPatch,
};
use crate::apply::without_repeats;
use crate::formats::mod_reader::LoadedMod;
use crate::game::index::GameIndex;
use crate::game::livecheck::{client_locale, LiveEnv};
use crate::packing::fit::PayloadKind;
use crate::packing::slotprep::prepare_for_slot_at_level;
use crate::planning::asset::{analyze_skin, unhandled_message, SkinAnalysis};
use crate::planning::overrides::with_bank_refs;
use crate::planning::skin::{PlanInput, SkinItems, SkinPlan, WriteKind};
use crate::planning::stack_solver::view::PoolView;
use anyhow::{bail, Context, Result};
use rayon::prelude::*;

/// The skins of one champion, analyzed: everything that does not depend on the containers.
pub(crate) struct SkinPart<'e> {
    /// The part's entries.
    pub(super) loaded: &'e LoadedMod,
    index: &'e GameIndex,
    live: &'e LiveEnv<'e>,
    pub(super) an: SkinAnalysis,
    items: SkinItems,
    /// Notes that hold wherever the skin is placed.
    pub(super) notes: Vec<String>,
    /// See [`SkinAnalysis::who`].
    who: String,
}

impl<'e> SkinPart<'e> {
    /// Analyze the skins of `champion`. `loaded` must hold exactly the part's entries
    /// (`asset::skin_claim`). `lossless`: see `ModDescriptor::lossless`. Fails with an `UNHANDLED:` error when the part has files it must place but
    /// cannot.
    pub(crate) fn new(
        loaded: &'e LoadedMod,
        champion: &str,
        index: &'e GameIndex,
        live: &'e LiveEnv<'e>,
        lossless: bool,
    ) -> Result<SkinPart<'e>> {
        let champion = champion.to_ascii_lowercase();
        let locale = client_locale(index, &live.locale);
        let an = analyze_skin(loaded, &champion, &locale, index)?;
        if !an.leftover_entries.is_empty() {
            let items: Vec<String> = an.leftover_entries.iter().map(|&i| an.entry_label(loaded, i)).collect();
            bail!(unhandled_message(
                &format!("files that are not part of {champion}'s skin were handed to the skin part (internal partition error)"),
                &items
            ));
        }
        let items = SkinItems::new(&PlanInput { an: &an, loaded, index, live }, lossless)?;
        Ok(SkinPart { loaded, index, live, items, notes: an.notes(), who: an.who(), an })
    }
}

impl SkinPart<'_> {
    /// Place the skin in the slots of `view`.
    pub(super) fn place(&self, view: &PoolView) -> Result<SkinPlan> {
        let input = PlanInput { an: &self.an, loaded: self.loaded, index: self.index, live: self.live };
        self.items
            .plan_in(&input, view)
            .with_context(|| format!("'{}' ({}) cannot be installed at 100%", self.loaded.meta.name, self.who))
    }
}

impl PartPlanner for SkinPart<'_> {
    fn quality_matters(&self) -> bool {
        self.items.quality_matters
    }

    fn plan<'p>(&'p self, view: &PoolView<'p>) -> Result<PlannedPart<'p>> {
        let (an, loaded, who) = (&self.an, self.loaded, &self.who);
        let mut plan = self.place(view)?;
        let bank_ids = skin_bank_ids(&plan, an, loaded, self.live)?;
        let chunks = skin_chunks(&plan, an, loaded, self.index)?;
        plan.stock_writes = without_repeats(std::mem::take(&mut plan.stock_writes), &chunks.duplicates);
        if !view.union {
            skin_self_check(&plan, loaded, self.index, view)?;
        }
        let used: Vec<(u64, u64)> = plan.fills.iter().map(|f| (f.slot_hash, f.key)).collect();
        let directives = view.directives_with_shaders(
            &used,
            std::mem::take(&mut plan.splits),
            std::mem::take(&mut plan.shaders_used),
        );
        let mut warnings = self.notes.clone();
        warnings.append(&mut plan.warnings);
        warnings.extend(chunks.warning.iter().map(|w| format!("{who}: {w}")));
        if !view.union {
            warnings.extend(container_warnings(self.live, view, &directives, who));
        }
        let count = |k: WriteKind| plan.stock_writes.iter().filter(|w| w.kind == k).count();
        let summary = format!(
            "{who}: {} BIN(s), {} claimed file(s); {} relocated, {} unchanged; stock writes: {} in place, {} rewritten stock BIN(s), {} stub(s)",
            an.skins.len(),
            an.files.len(),
            plan.relocated,
            plan.unchanged,
            count(WriteKind::InPlace),
            count(WriteKind::RewrittenStock),
            count(WriteKind::Stub)
        );
        let (conts, dirs) = (view.conts.clone(), directives.clone());
        Ok(PlannedPart {
            label: an.champion.clone(),
            tag: an.champion.clone(),
            items: std::mem::take(&mut plan.items),
            levels: None,
            shader_needs: Vec::new(),
            directives,
            stock_writes: chunks.keys,
            follows: chunks.follows,
            warnings,
            skipped: Vec::new(),
            summary,
            prepare: Box::new(move || {
                let payloads: Vec<ContainerPayload> = plan
                    .fills
                    .iter()
                    .map(|f| ContainerPayload {
                        slot_hash: f.slot_hash,
                        ref_path: &f.ref_path,
                        data: with_bank_refs(f.payload.bytes(loaded), &bank_ids),
                        label: &f.label,
                        min_level: f.min_level,
                    })
                    .collect();
                let containers = container_writes(self.index, &conts, &dirs, &payloads)?;
                let patches = plan
                    .stock_writes
                    .par_iter()
                    .map(|w| {
                        let bytes = &*with_bank_refs(w.payload.bytes(loaded), &bank_ids);
                        // Starts at the level the planner found the payload fits at (skips doomed
                        // compressions).
                        let aligned = prepare_for_slot_at_level(
                            bytes,
                            PayloadKind::detect(bytes),
                            &w.entry,
                            &w.slot_path,
                            w.min_level,
                        )
                        .with_context(|| {
                            format!("{:?} {} -> {} slot {:016x}", w.kind, w.label, w.wad_rel, w.entry.path_hash)
                        })?;
                        Ok(StockSlotPatch::new(&w.wad_rel, &w.entry, aligned, w.link.clone()))
                    })
                    .collect::<Result<_>>()?;
                Ok(PreparedPart { containers, patches })
            }),
        })
    }
}
