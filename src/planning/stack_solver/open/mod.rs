//! A mod read for planning: prepared, split into parts, with the planner of every part.

use super::env::StackEnv;
use super::{join, LooseFile, ModConditions, ModDescriptor, PartConditions};
use crate::apply::generic::GenericPart;
use crate::apply::map::{bake, targets_name, MapPart};
use crate::apply::names::{keep_champion_name, record_hash};
use crate::apply::shaders::ShaderPart;
use crate::apply::skin::SkinPart;
use crate::apply::state::{PartPlanner, PartRequirements, PlannedPart, Shelf};
use crate::apply::ui::UiPart;
use crate::files::norm_path;
use crate::formats::gamedata::GameDataModule;
use crate::formats::mod_reader::LoadedMod;
use crate::planning::asset::DetectedSkinBin;
use crate::planning::classify::{split_mod, ClaimEnv, ModSplit, PartKind};
use crate::planning::own_shader::CustomShader;
use crate::planning::prepare::{
    leave_out_small_copies, prepare_mod, rebase_unknown_wads, repair_mod, Repairs, MAX_REDUCTION,
};
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

mod locks;

use locks::loose_files;

/// The context of an error about the mod archive itself.
pub(crate) const UNREADABLE: &str = "the mod file cannot be read";

/// What is recorded and said about a mod that is written.
#[derive(Debug, Clone)]
pub(crate) struct AboutOpen {
    pub(crate) desc: ModDescriptor,
    /// Name in the mod's own metadata.
    pub(crate) meta_name: String,
    /// [`ModDescriptor::content_id`] of what was read.
    pub(crate) content: String,
    /// What was done to its files before planning (`planning::prepare`), and notes about the mod as
    /// a whole.
    pub(crate) notes: Vec<String>,
    /// See [`ModConditions::spare_used`].
    pub(crate) spare_used: Vec<u64>,
}

/// A mod archive read once: the parts planned from it borrow its files.
pub(crate) struct OpenMod {
    pub(crate) about: AboutOpen,
    repairs: Repairs,
    modules: Vec<GameDataModule>,
    /// The BINs of `modules` (path hashes) that are edited as they are in the game: the mod brings no file
    /// of its own for them.
    edited: HashSet<u64>,
    parts: Vec<ModPart>,
    /// The skin BINs of the mod.
    skins: Vec<DetectedSkinBin>,
    /// Lowercase `objectPath` keys of this mod's custom shaders (for stand-in sizing in `union_view`).
    shader_keys: Vec<String>,
    /// Path hash -> path, for the names of the locks.
    names: HashMap<u64, String>,
    /// Stock path hash -> the file of the mod written there, when the mod works without it
    /// ([`StockLock::loose`]).
    loose: HashMap<u64, LooseFile>,
    /// See [`ModConditions::files`].
    files: (usize, u64),
}

struct ModPart {
    kind: PartKind,
    /// Exactly the entries the part applies.
    loaded: LoadedMod,
    /// See `ModSplit::external_refs` (file overrides only).
    external_refs: HashSet<u64>,
    /// Custom shaders owned by this part (`PartKind::Shaders` only), with entry indices remapped
    /// into `self.loaded.entries`.
    shaders: Vec<CustomShader>,
}

/// The planner of one part of an [`OpenMod`].
pub(crate) struct OpenPart<'m> {
    pub(crate) kind: PartKind,
    pub(crate) planner: Box<dyn PartPlanner + 'm>,
}

/// Whether the edits of the mod's `game_data.yaml` go among its files (`apply::map::bake`): its map part and
/// its file overrides would both write a BIN.
fn needs_baking(loaded: &LoadedMod, split: &ModSplit, env: &StackEnv, excluded: &[&str]) -> Result<bool> {
    let kinds = &split.parts.parts;
    let Some(generic) = kinds.iter().position(|k| *k == PartKind::Generic) else { return Ok(false) };
    if !kinds.contains(&PartKind::MapGameData) {
        return Ok(false);
    }
    let files: HashSet<u64> = split.entries[generic].iter().map(|&i| loaded.entries[i].path_hash).collect();
    Ok(!split.external_refs(loaded, generic).is_disjoint(&files)
        || targets_name(&split.parts.modules, &files, env.index, excluded)?)
}

/// A mod planned to its last byte, ready to be written (`apply::state::Applier::apply_mod`).
pub(crate) struct PlannedMod<'p> {
    pub(crate) about: AboutOpen,
    /// In dispatch order.
    pub(crate) parts: Vec<(PartKind, PlannedPart<'p>)>,
    /// Its containers, as far as they are built already.
    pub(crate) shelf: Shelf,
}

impl PlannedMod<'_> {
    /// The same mod with its bytes made, which needs neither its archive nor the plan any more, and how many
    /// they are.
    pub(crate) fn made(&self) -> Result<(PlannedMod<'static>, usize)> {
        let mut size = 0;
        let mut parts = Vec::with_capacity(self.parts.len());
        for (kind, part) in &self.parts {
            let (part, bytes) = part.made()?;
            size += bytes;
            parts.push((kind.clone(), part));
        }
        Ok((PlannedMod { about: self.about.clone(), parts, shelf: Shelf::default() }, size))
    }
}

impl OpenMod {
    pub(crate) fn open(desc: &ModDescriptor, env: &StackEnv) -> Result<OpenMod> {
        // Identity of the archive as it is read now (recorded so a replaced file is re-applied).
        let t0 = Instant::now();
        let content = desc.content_id();
        let (mut loaded, files) = join::read(desc)?;
        let excluded: Vec<&str> = env.live.not_stock.iter().map(String::as_str).collect();
        rebase_unknown_wads(&mut loaded, env.index, &excluded);
        let loose = loose_files(&loaded);
        let t1 = Instant::now();
        let small_copies = leave_out_small_copies(&mut loaded, env.index);
        let repairs = repair_mod(&mut loaded, env.index, &excluded);
        let mut notes = prepare_mod(&mut loaded, env.index, desc.reduction);
        if !notes.is_empty() {
            notes.insert(
                0,
                format!("Texture quality lowered to make it fit (step {} of {})", desc.reduction, MAX_REDUCTION),
            );
        }
        notes.extend(small_copies);
        if let Some(champion) = &desc.named {
            keep_champion_name(&mut loaded, env.index, champion)?;
        }
        let t2 = Instant::now();
        let claims =
            ClaimEnv { index: env.index, catalog: env.catalog, locale: env.locale(), not_stock: &env.live.not_stock };
        let parts_of = |loaded: &LoadedMod| {
            split_mod(loaded, &claims).with_context(|| format!("'{}' cannot be split into parts", desc.name))
        };
        let mut split = parts_of(&loaded)?;
        let modules = split.parts.modules.clone();
        if desc.named.as_ref().is_some_and(|c| modules.iter().any(|m| m.target_hash == record_hash(c))) {
            bail!("'{}' edits the record of its champion itself", desc.name);
        }
        let mut edited: HashSet<u64> = modules.iter().map(|m| m.target_hash).collect();
        loaded.entries.iter().for_each(|e| {
            edited.remove(&e.path_hash);
        });
        if needs_baking(&loaded, &split, env, &excluded)? {
            notes.extend(bake(&mut loaded, &modules, env.index, &excluded)?);
            split = parts_of(&loaded)?;
        }
        notes.extend(split.mod_warnings(&loaded));
        let mut names: HashMap<u64, String> = HashMap::new();
        for e in &loaded.entries {
            if let Some(h) = &e.path_hint {
                names.entry(e.path_hash).or_insert_with(|| h.replace('\\', "/").to_ascii_lowercase());
            }
        }
        for m in &modules {
            names.entry(m.target_hash).or_insert_with(|| m.target.to_ascii_lowercase());
        }
        let mut spare_used = crate::planning::spare_slots::used_by(&loaded, &modules, env.spares());
        spare_used.extend(crate::planning::own_shader::used_by(
            &loaded,
            &modules,
            env.spare_shaders().unwrap_or_default(),
        ));
        spare_used.sort_unstable();
        spare_used.dedup();
        let external: Vec<HashSet<u64>> = split
            .parts
            .parts
            .iter()
            .enumerate()
            .map(|(i, k)| if *k == PartKind::Generic { split.external_refs(&loaded, i) } else { HashSet::new() })
            .collect();
        let skins = std::mem::take(&mut split.parts.skin_bins);
        let shader_keys: Vec<String> = split.custom_shaders.iter().map(|s| s.key.clone()).collect();
        let custom_shaders = split.custom_shaders;
        // Every entry belongs to one part at most: its bytes move there.
        let parts = split
            .parts
            .parts
            .iter()
            .zip(&split.entries)
            .zip(external)
            .map(|((kind, entries), external_refs)| {
                let mut part = loaded.subset(&[]);
                part.entries = entries
                    .iter()
                    .map(|&i| {
                        let e = &mut loaded.entries[i];
                        crate::formats::mod_reader::ModEntry {
                            wad: e.wad.clone(),
                            path_hash: e.path_hash,
                            path_hint: e.path_hint.clone(),
                            data: std::mem::take(&mut e.data),
                        }
                    })
                    .collect();
                let shaders = if *kind == PartKind::Shaders {
                    let remap: HashMap<usize, usize> = entries.iter().enumerate().map(|(ni, &oi)| (oi, ni)).collect();
                    custom_shaders
                        .iter()
                        .map(|sh| CustomShader {
                            object_path: sh.object_path.clone(),
                            key: sh.key.clone(),
                            files: sh.files.iter().map(|(&fk, &oi)| (fk, remap[&oi])).collect(),
                            claimed_entries: sh.claimed_entries.iter().map(|&oi| remap[&oi]).collect(),
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                ModPart { kind: kind.clone(), loaded: part, external_refs, shaders }
            })
            .collect::<Vec<_>>();
        if parts.len() > 1 {
            eprintln!(
                "[PARTS] '{}' applies in {} parts: {}",
                loaded.meta.name,
                parts.len(),
                parts.iter().map(|p| p.kind.label()).collect::<Vec<_>>().join(", ")
            );
        }
        eprintln!(
            "[OPEN ] '{}': read in {:.2}s, prepared in {:.2}s, split into parts in {:.2}s",
            loaded.meta.name,
            (t1 - t0).as_secs_f64(),
            (t2 - t1).as_secs_f64(),
            t2.elapsed().as_secs_f64()
        );
        Ok(OpenMod {
            about: AboutOpen { desc: desc.clone(), meta_name: loaded.meta.name, content, notes, spare_used },
            repairs,
            modules,
            edited,
            parts,
            skins,
            shader_keys,
            names,
            loose,
            files,
        })
    }

    /// The parts of the mod, in dispatch order.
    pub(crate) fn kinds(&self) -> impl Iterator<Item = &PartKind> {
        self.parts.iter().map(|p| &p.kind)
    }

    /// Analyze every part.
    pub(crate) fn planners<'m>(&'m self, env: &'m StackEnv<'m>) -> Result<Vec<OpenPart<'m>>> {
        self.parts
            .par_iter()
            .map(|p| -> Result<OpenPart<'m>> {
                let t = Instant::now();
                let (index, live) = (env.index, &env.live);
                let planner: Result<Box<dyn PartPlanner + 'm>> = (|| {
                    Ok(match &p.kind {
                        PartKind::Skin { champion } => {
                            let lossless = self.about.desc.lossless;
                            Box::new(SkinPart::new(&p.loaded, champion, index, live, lossless)?)
                                as Box<dyn PartPlanner + 'm>
                        }
                        PartKind::MapGameData => Box::new(MapPart::new(&p.loaded, self.modules.clone(), index, live)?),
                        PartKind::UiGameData => {
                            Box::new(UiPart::new(&p.loaded, &self.modules, index, live, env.catalog)?)
                        }
                        PartKind::Shaders => Box::new(ShaderPart::new(
                            &p.loaded,
                            p.shaders.clone(),
                            env.spare_shaders(),
                            &self.about.spare_used,
                        )?),
                        PartKind::Generic => Box::new(GenericPart::new(
                            &p.loaded,
                            p.external_refs.clone(),
                            self.shader_keys.iter().cloned().collect(),
                            self.about.desc.lossless,
                            index,
                            live,
                            env.catalog,
                        )?),
                    })
                })();
                let planner = planner
                    .with_context(|| format!("'{}': cannot plan the {}", self.about.desc.name, p.kind.label()))?;
                eprintln!(
                    "[OPEN ] '{}': {} analyzed in {:.2}s",
                    self.about.meta_name,
                    p.kind.label(),
                    t.elapsed().as_secs_f64()
                );
                Ok(OpenPart { kind: p.kind.clone(), planner })
            })
            .collect()
    }

    /// What applying the mod needs: every part planned in all the slots there could ever be.
    pub(crate) fn conditions(&self, planners: &[OpenPart], env: &StackEnv) -> Result<ModConditions> {
        let desc = &self.about.desc;
        let mut parts = Vec::with_capacity(planners.len());
        let mut renamed: HashSet<String> = HashSet::new();
        let mut follows: HashSet<(String, u32)> = HashSet::new();
        for p in planners {
            let mounts = p.planner.mounts();
            let view = env.union_view_for_shaders(mounts.as_deref(), &self.shader_keys);
            let plan = p
                .planner
                .plan(&view)
                .with_context(|| format!("'{}': cannot plan the {}", desc.name, p.kind.label()))?;
            renamed.extend(plan.directives.shaders.iter().map(|s| s.0.clone()));
            follows.extend(plan.follows);
            parts.push(PartConditions {
                kind: p.kind.clone(),
                requirements: PartRequirements {
                    label: plan.label.clone(),
                    items: plan.items,
                    levels: plan.levels,
                    shader_needs: plan.shader_needs,
                    mounts,
                    stock_writes: plan.stock_writes,
                    warnings: plan.warnings,
                },
            });
        }
        // A shader is found by the name its definition gets: one that keeps the old name would be missing.
        if let Some(key) = self.shader_keys.iter().find(|k| !renamed.contains(*k)) {
            bail!("'{}': UNHANDLED: the file that defines custom shader '{key}' is not installed", desc.name);
        }
        // Two parts of one mod never write the same stock entry (checked again when applying).
        let mut writer: HashMap<(String, u64), String> = HashMap::new();
        for pc in &parts {
            for (w, h) in &pc.requirements.stock_writes {
                if let Some(other) = writer.insert((norm_path(w), *h), pc.kind.label()) {
                    if other != pc.kind.label() {
                        bail!(
                            "'{}': UNHANDLED: the {other} part and the {} part both write {w} {h:016x}",
                            desc.name,
                            pc.kind.label()
                        );
                    }
                }
            }
        }
        let locks = self.locks(&parts, &follows, env)?;
        let mut warnings: Vec<String> = Vec::new();
        for w in parts.iter().flat_map(|p| &p.requirements.warnings).chain(&self.about.notes) {
            if !warnings.contains(w) {
                warnings.push(w.clone());
            }
        }
        Ok(ModConditions {
            mod_id: desc.id.clone(),
            mod_name: desc.name.clone(),
            mod_path: desc.mod_path.clone(),
            reduction: desc.reduction,
            lossless: desc.lossless,
            quality_matters: planners.iter().any(|p| p.planner.quality_matters()),
            without: desc.without.clone(),
            under: desc.under.clone(),
            named: desc.named.clone(),
            files: self.files,
            parts,
            locks,
            spare_used: self.about.spare_used.clone(),
            repairs: self.repairs,
            warnings,
        })
    }
}
