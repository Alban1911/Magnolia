//! Custom compiled shaders of a mod as one [`PartPlanner`] (`PartKind::Shaders`).
//!
//! Each custom shader gets an unused TFT shader host in stock `DATA/FINAL/ShaderCache.dx11.wad.client`
//! (assigned across the whole stack by `stack_solver`, recorded in `ApplyDirectives::shaders`).
//! The compiled files (`.{vs,ps,cs}-dx11[_N]`) are aligned directly into the host shader's stock
//! slots (`StockSlotPatch`), requiring zero container mounts, while the BIN-owning parts rewrite
//! `CustomShaderDef::objectPath` to the host shader's name.

use crate::apply::state::{ApplyDirectives, PartPlanner, PlannedPart, PreparedPart, StockSlotPatch};
use crate::files::norm_path;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::wad::TocEntry;
use crate::packing::fit::{PayloadKind, PayloadSize, MEASURE_LEVEL};
use crate::packing::slotprep::prepare_for_slot_at_level;
use crate::planning::own_shader::{
    fit_shader_slot_bytes, spare_fits_need, spare_fits_shader_bytes, CustomShader, ShaderNeed, SpareShader,
};
use crate::planning::stack_solver::view::PoolView;
use anyhow::{anyhow, bail, Context, Result};
use rayon::prelude::*;

/// Why a shader cannot be installed, whatever else is applied.
pub(crate) const NO_SLOT: &str = "no unused shader slot of the game is large enough for its custom shader";
/// The unused shaders of the install are not known.
pub(crate) const NOT_SEARCHED: &str = "the game files could not be searched for unused shader slots";

/// The compiled custom shaders of one mod, ready to plan against the host shaders assigned in `view`.
pub(crate) struct ShaderPart<'e> {
    loaded: &'e LoadedMod,
    shaders: Vec<CustomShader>,
    spares: &'e [SpareShader],
    needs: Vec<ShaderNeed>,
}

impl<'e> ShaderPart<'e> {
    /// Build a shader part from `loaded` (whose entries are exactly the claimed shader entries,
    /// with `shaders` indexed into `loaded.entries`). `spares`: the unused shaders of the install,
    /// `None` when they could not be looked for. `used`: the slots the mod needs as they are
    /// (`own_shader::used_by`).
    pub(crate) fn new(
        loaded: &'e LoadedMod,
        shaders: Vec<CustomShader>,
        spares: Option<&'e [SpareShader]>,
        used: &[u64],
    ) -> Result<ShaderPart<'e>> {
        // An I/O error: it says nothing about the mod, and may be gone the next time.
        let spares = spares.ok_or_else(|| std::io::Error::other(NOT_SEARCHED))?;
        let mut needs: Vec<ShaderNeed> = Vec::with_capacity(shaders.len());
        for sh in &shaders {
            let files = sh
                .files
                .iter()
                .map(|(&fk, &idx)| (fk, PayloadSize::measure_at(&loaded.entries[idx].data, MEASURE_LEVEL).into()))
                .collect();
            let mut verified: Vec<u32> = spares
                .par_iter()
                .filter(|s| {
                    s.slots.values().all(|e| used.binary_search(&e.path_hash).is_err())
                        && spare_fits_shader_bytes(s, sh, loaded)
                })
                .map(|s| s.def_hash)
                .collect();
            verified.sort_unstable();
            verified.dedup();
            needs.push(ShaderNeed {
                object_path: sh.object_path.clone(),
                key: sh.key.clone(),
                files,
                verified_hosts: Some(verified),
            });
        }
        Ok(ShaderPart { loaded, shaders, spares, needs })
    }
}

/// One compiled file of a custom shader and the stock slot of its host it goes to.
struct WriteJob {
    wad_rel: String,
    slot: TocEntry,
    /// Index into the part's entries.
    entry_idx: usize,
    slot_path: String,
    label: String,
    min_level: i32,
}

impl PartPlanner for ShaderPart<'_> {
    fn plan<'p>(&'p self, view: &PoolView<'p>) -> Result<PlannedPart<'p>> {
        if view.union {
            // Only asked what the mod needs: every custom shader must fit at least one unused shader of
            // this install. `stack_solver` chooses the hosts for the whole stack.
            if let Some((sh, _)) =
                self.shaders.iter().zip(&self.needs).find(|(_, n)| !self.spares.iter().any(|s| spare_fits_need(s, n)))
            {
                bail!(
                    "UNHANDLED: {NO_SLOT} '{}' ({} files; the game has {} unused shaders)",
                    sh.object_path,
                    sh.files.len(),
                    self.spares.len()
                );
            }
            let names: Vec<&str> = self.shaders.iter().map(|s| s.object_path.as_str()).collect();
            return Ok(PlannedPart {
                entry: ("shaders".to_string(), 0),
                tag: "shdr".to_string(),
                items: Vec::new(),
                levels: None,
                shader_needs: self.needs.clone(),
                directives: ApplyDirectives::default(),
                stock_writes: Vec::new(),
                follows: Vec::new(),
                warnings: Vec::new(),
                skipped: Vec::new(),
                summary: format!("{} custom shader(s): {}", self.shaders.len(), names.join(", ")),
                prepare: Box::new(|| Ok(PreparedPart { containers: Vec::new(), patches: Vec::new() })),
            });
        }

        let mut jobs: Vec<WriteJob> = Vec::new();
        let mut stock_writes: Vec<(String, u64)> = Vec::new();
        let mut used_shaders: Vec<(String, String)> = Vec::new();
        let mut summary_parts: Vec<String> = Vec::new();

        for sh in &self.shaders {
            let host_path = view.shaders.get(&sh.key).ok_or_else(|| {
                anyhow!("internal error: no host shader assigned for custom shader '{}'", sh.object_path)
            })?;
            let spare =
                self.spares.iter().find(|s| s.object_path.eq_ignore_ascii_case(host_path)).ok_or_else(|| {
                    anyhow!("assigned host shader '{host_path}' is no longer available in ShaderCache.dx11.wad.client")
                })?;
            let host_low = norm_path(&spare.object_path);
            for (&fk, &entry_idx) in &sh.files {
                let slot = *spare.slots.get(&fk).ok_or_else(|| {
                    anyhow!("host shader '{}' lacks compiled slot {}", spare.object_path, fk.suffix(&spare.separator))
                })?;
                let bytes = &self.loaded.entries[entry_idx].data;
                let min_level = fit_shader_slot_bytes(bytes, &slot).map_err(|e| {
                    anyhow!(
                        "custom shader '{}' ({}) does not fit host shader '{}' slot ({e})",
                        sh.object_path,
                        fk.suffix(&spare.separator),
                        spare.object_path
                    )
                })?;
                let slot_path = fk.asset_path(&host_low, &spare.separator);
                let label = format!("{}{}", sh.object_path, fk.suffix(&spare.separator));
                stock_writes.push((norm_path(&spare.wad_rel), slot.path_hash));
                jobs.push(WriteJob { wad_rel: spare.wad_rel.clone(), slot, entry_idx, slot_path, label, min_level });
            }
            used_shaders.push((sh.key.clone(), spare.object_path.clone()));
            summary_parts.push(format!("{} -> {} ({} file(s))", sh.object_path, spare.object_path, sh.files.len()));
        }
        stock_writes.sort();
        stock_writes.dedup();
        used_shaders.sort();
        used_shaders.dedup();

        let directives = ApplyDirectives { containers: Vec::new(), splits: Vec::new(), shaders: used_shaders };
        let summary = format!("{} custom shader(s): {}", self.shaders.len(), summary_parts.join("; "));
        Ok(PlannedPart {
            entry: ("shaders".to_string(), 0),
            tag: "shdr".to_string(),
            items: Vec::new(),
            levels: None,
            shader_needs: self.needs.clone(),
            directives,
            stock_writes,
            follows: Vec::new(),
            warnings: Vec::new(),
            skipped: Vec::new(),
            summary,
            prepare: Box::new(move || {
                let patches = jobs
                    .par_iter()
                    .map(|j| {
                        let data = &self.loaded.entries[j.entry_idx].data;
                        let aligned = prepare_for_slot_at_level(
                            data,
                            PayloadKind::detect(data),
                            &j.slot,
                            &j.slot_path,
                            j.min_level,
                        )
                        .with_context(|| {
                            format!(
                                "aligning custom shader {} into {} slot {:016x}",
                                j.label, j.wad_rel, j.slot.path_hash
                            )
                        })?;
                        let link = format!("shader:{} -> {}", j.label, j.slot_path);
                        Ok(StockSlotPatch::new(&j.wad_rel, &j.slot, aligned, link))
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(PreparedPart { containers: Vec::new(), patches })
            }),
        })
    }
}
