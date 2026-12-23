//! A champion's skin as a [`PartPlanner`].

use super::checks::{skin_bank_ids, skin_chunks, skin_self_check};
use super::deps::remap_missing_dependencies;
use super::rename::rename_for_slot;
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
use std::borrow::Cow;
use std::collections::HashMap;

/// The skin of one champion, analyzed: everything that does not depend on the containers.
pub(crate) struct SkinPart<'e> {
    /// The part's entries as planned (and written): when the mod's skin BIN is applied to another
    /// slot, its skin objects and the links to them renamed for that slot ([`rename_for_slot`]).
    pub(super) loaded: Cow<'e, LoadedMod>,
    index: &'e GameIndex,
    live: &'e LiveEnv<'e>,
    pub(super) an: SkinAnalysis,
    /// Remapped stale dependencies ([`remap_missing_dependencies`]).
    extra_redirects: HashMap<u64, String>,
    items: SkinItems,
    /// Notes that hold wherever the skin is placed.
    pub(super) notes: Vec<String>,
    /// `<champion> skin<N>`.
    who: String,
}

impl<'e> SkinPart<'e> {
    /// Analyze the skin of `champion` for the user's stock skin `skin_id`. `loaded` must hold exactly
    /// the part's entries (`asset::skin_claim`). Fails with an `UNHANDLED:` error when the part has files
    /// it must place but cannot.
    pub(crate) fn new(
        loaded: &'e LoadedMod,
        champion: &str,
        skin_id: u32,
        index: &'e GameIndex,
        live: &'e LiveEnv<'e>,
    ) -> Result<SkinPart<'e>> {
        let champion = champion.to_ascii_lowercase();
        let locale = client_locale(index, &live.locale);
        let (loaded, rename_note) = rename_for_slot(loaded, &champion, skin_id, index)?;
        let an = analyze_skin(&loaded, &champion, skin_id, &locale, index)?;
        if !an.leftover_entries.is_empty() {
            let items: Vec<String> = an.leftover_entries.iter().map(|&i| an.entry_label(&loaded, i)).collect();
            bail!(unhandled_message(
                &format!("files that are not part of {champion}'s skin were handed to the skin part (internal partition error)"),
                &items
            ));
        }
        let excluded: Vec<&str> = live.not_stock.iter().map(String::as_str).collect();
        let (extra_redirects, dep_warnings) = remap_missing_dependencies(&an, &loaded, index, &excluded);
        let items =
            SkinItems::new(&PlanInput { an: &an, loaded: &loaded, index, live, extra_redirects: &extra_redirects })?;
        let mut notes: Vec<String> = rename_note.into_iter().collect();
        notes.extend(an.notes());
        notes.extend(dep_warnings);
        Ok(SkinPart {
            loaded,
            index,
            live,
            extra_redirects,
            items,
            notes,
            who: format!("{champion} skin{skin_id}"),
            an,
        })
    }
}

impl SkinPart<'_> {
    /// Place the skin in the slots of `view`.
    pub(super) fn place(&self, view: &PoolView) -> Result<SkinPlan> {
        let input = PlanInput {
            an: &self.an,
            loaded: &self.loaded,
            index: self.index,
            live: self.live,
            extra_redirects: &self.extra_redirects,
        };
        self.items
            .plan_in(&input, view)
            .with_context(|| format!("'{}' ({}) cannot be installed at 100%", self.loaded.meta.name, self.who))
    }
}

impl PartPlanner for SkinPart<'_> {
    fn plan<'p>(&'p self, view: &PoolView<'p>) -> Result<PlannedPart<'p>> {
        let (an, loaded, who) = (&self.an, &*self.loaded, &self.who);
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
            "{who} <- mod skin{}.bin: {} claimed file(s); {} relocated, {} unchanged; stock writes: {} in place, {} rewritten stock BIN(s), {} stub(s)",
            an.mod_skin_id,
            an.files.len(),
            plan.relocated,
            plan.unchanged,
            count(WriteKind::InPlace),
            count(WriteKind::RewrittenStock),
            count(WriteKind::Stub)
        );
        let (conts, dirs) = (view.conts.clone(), directives.clone());
        Ok(PlannedPart {
            entry: (an.champion.clone(), an.skin_id),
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
