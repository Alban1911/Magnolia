//! A mod read for planning: prepared, split into parts, with the planner of every part.

use super::env::StackEnv;
use super::{LooseFile, ModConditions, ModDescriptor, PartConditions, StockLock};
use crate::apply::generic::GenericPart;
use crate::apply::map::MapPart;
use crate::apply::shaders::ShaderPart;
use crate::apply::skin::SkinPart;
use crate::apply::state::{mod_content_id, PartPlanner, PartRequirements, PlannedPart};
use crate::apply::ui::UiPart;
use crate::files::norm_path;
use crate::formats::gamedata::GameDataModule;
use crate::formats::mod_reader::{load_mod, LoadedMod};
use crate::formats::wad::path_hash;
use crate::game::index::GameIndex;
use crate::planning::classify::{split_mod, ClaimEnv, PartKind};
use crate::planning::own_shader::CustomShader;
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

/// The context of an error about the mod archive itself.
pub(crate) const UNREADABLE: &str = "the mod file cannot be read";

/// A mod archive read once: the parts planned from it borrow its files.
pub(crate) struct OpenMod {
    pub(crate) desc: ModDescriptor,
    /// Name in the mod's own metadata.
    pub(crate) meta_name: String,
    /// `mod_content_id` of the archive as it was read.
    pub(crate) content: String,
    /// What was done to its files before planning (`planning::prepare`), and notes about the mod as
    /// a whole.
    pub(crate) notes: Vec<String>,
    /// See [`ModConditions::spare_used`].
    pub(crate) spare_used: Vec<u64>,
    modules: Vec<GameDataModule>,
    parts: Vec<ModPart>,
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

/// The pictures of a mod, by the stock path hashes they may be written to: their own, and the one of the
/// same picture in the game's other format.
fn loose_files(loaded: &LoadedMod) -> HashMap<u64, LooseFile> {
    let mut out = HashMap::new();
    for e in loaded.entries.iter().filter(|e| e.data.starts_with(b"TEX\0") || e.data.starts_with(b"DDS ")) {
        let file = LooseFile { path_hash: e.path_hash, bytes: e.data.len() as u64 };
        out.insert(e.path_hash, file);
        let hint = e.path_hint.as_deref().unwrap_or_default().replace('\\', "/").to_ascii_lowercase();
        let twin = match hint.rsplit_once('.') {
            Some((stem, "dds")) => format!("{stem}.tex"),
            Some((stem, "tex")) => format!("{stem}.dds"),
            _ => continue,
        };
        out.entry(path_hash(&twin)).or_insert(file);
    }
    out
}

/// A mod planned to its last byte, ready to be written (`apply::state::Applier::apply_mod`).
pub(crate) struct PlannedMod<'p> {
    pub(crate) open: &'p OpenMod,
    /// In dispatch order.
    pub(crate) parts: Vec<(PartKind, PlannedPart<'p>)>,
}

impl OpenMod {
    pub(crate) fn open(desc: &ModDescriptor, env: &StackEnv) -> Result<OpenMod> {
        // Identity of the archive as it is read now (recorded so a replaced file is re-applied).
        let t0 = Instant::now();
        let content = mod_content_id(&desc.mod_path);
        let mut loaded = load_mod(&desc.mod_path).context(UNREADABLE)?;
        let files = (loaded.entries.len(), loaded.entries.iter().map(|e| e.data.len() as u64).sum());
        if !desc.without.is_empty() {
            loaded.entries.retain(|e| desc.without.binary_search(&e.path_hash).is_err());
        }
        let loose = loose_files(&loaded);
        let t1 = Instant::now();
        let mut notes = crate::planning::prepare::prepare_mod(&mut loaded, env.index, desc.reduction);
        if !notes.is_empty() {
            notes.insert(
                0,
                format!(
                    "Texture quality lowered to make it fit (step {} of {})",
                    desc.reduction,
                    crate::planning::prepare::MAX_REDUCTION
                ),
            );
        }
        let t2 = Instant::now();
        let claims = ClaimEnv {
            index: env.index,
            catalog: env.catalog,
            locale: env.locale(),
            skin_id: desc.skin_id,
            not_stock: &env.live.not_stock,
        };
        let split =
            split_mod(&loaded, &claims).with_context(|| format!("'{}' cannot be split into parts", desc.name))?;
        notes.extend(split.mod_warnings(&loaded));
        let mut names: HashMap<u64, String> = HashMap::new();
        for e in &loaded.entries {
            if let Some(h) = &e.path_hint {
                names.entry(e.path_hash).or_insert_with(|| h.replace('\\', "/").to_ascii_lowercase());
            }
        }
        for m in &split.parts.modules {
            names.entry(m.target_hash).or_insert_with(|| m.target.to_ascii_lowercase());
        }
        let mut spare_used = crate::planning::spare_slots::used_by(&loaded, &split.parts.modules, env.spares());
        spare_used.extend(crate::planning::own_shader::used_by(
            &loaded,
            &split.parts.modules,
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
            desc: desc.clone(),
            meta_name: loaded.meta.name,
            content,
            notes,
            spare_used,
            modules: split.parts.modules,
            parts,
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
                            Box::new(SkinPart::new(&p.loaded, champion, self.desc.skin_id, index, live)?)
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
                            &self.spare_used,
                        )?),
                        PartKind::Generic => Box::new(GenericPart::new(
                            &p.loaded,
                            p.external_refs.clone(),
                            self.shader_keys.iter().cloned().collect(),
                            index,
                            live,
                            env.catalog,
                        )?),
                    })
                })();
                let planner =
                    planner.with_context(|| format!("'{}': cannot plan the {}", self.desc.name, p.kind.label()))?;
                eprintln!(
                    "[OPEN ] '{}': {} analyzed in {:.2}s",
                    self.meta_name,
                    p.kind.label(),
                    t.elapsed().as_secs_f64()
                );
                Ok(OpenPart { kind: p.kind.clone(), planner })
            })
            .collect()
    }

    /// What applying the mod needs: every part planned in all the slots there could ever be.
    pub(crate) fn conditions(&self, planners: &[OpenPart], env: &StackEnv) -> Result<ModConditions> {
        let desc = &self.desc;
        let mut parts = Vec::with_capacity(planners.len());
        let mut renamed: HashSet<String> = HashSet::new();
        for p in planners {
            let mounts = p.planner.mounts();
            let view = env.union_view_for_shaders(mounts.as_deref(), &self.shader_keys);
            let plan = p
                .planner
                .plan(&view)
                .with_context(|| format!("'{}': cannot plan the {}", desc.name, p.kind.label()))?;
            renamed.extend(plan.directives.shaders.iter().map(|s| s.0.clone()));
            parts.push(PartConditions {
                kind: p.kind.clone(),
                requirements: PartRequirements {
                    label: plan.entry.0.clone(),
                    items: plan.items,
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
        let excluded: Vec<&str> = env.live.not_stock.iter().map(String::as_str).collect();
        let locks = collect_locks(&self.names, &self.loose, &self.modules, &parts, desc.skin_id, env.index, &excluded);
        let mut warnings: Vec<String> = Vec::new();
        for w in parts.iter().flat_map(|p| &p.requirements.warnings).chain(&self.notes) {
            if !warnings.contains(w) {
                warnings.push(w.clone());
            }
        }
        Ok(ModConditions {
            mod_id: desc.id.clone(),
            mod_name: desc.name.clone(),
            mod_path: desc.mod_path.clone(),
            skin_id: desc.skin_id,
            reduction: desc.reduction,
            without: desc.without.clone(),
            files: self.files,
            parts,
            locks,
            spare_used: self.spare_used.clone(),
            warnings,
        })
    }
}

/// Exact locks: every `stock_writes` entry of every part, plus (always) the stock skin BIN slot of
/// each skin part and every installed WAD holding a `game_data.yaml` target.
fn collect_locks(
    names: &HashMap<u64, String>,
    loose: &HashMap<u64, LooseFile>,
    modules: &[GameDataModule],
    conds: &[PartConditions],
    skin_id: u32,
    index: &GameIndex,
    excluded: &[&str],
) -> Vec<StockLock> {
    let mut names = names.clone();
    let mut raw: Vec<(String, u64, String)> = Vec::new();
    for pc in conds {
        let label = pc.kind.label();
        for (wad, h) in &pc.requirements.stock_writes {
            raw.push((norm_path(wad), *h, label.clone()));
        }
        if let PartKind::Skin { champion } = &pc.kind {
            let path = format!("data/characters/{champion}/skins/skin{skin_id}.bin");
            let h = path_hash(&path);
            names.entry(h).or_insert(path);
            if let Some(rel) = index.rel(&format!("{champion}.wad.client")) {
                raw.push((norm_path(rel), h, label.clone()));
            }
        }
        if matches!(pc.kind, PartKind::MapGameData | PartKind::UiGameData) {
            for m in modules {
                for owner in index.owners_of_excluding(m.target_hash, excluded) {
                    raw.push((norm_path(owner), m.target_hash, label.clone()));
                }
            }
        }
    }
    let mut by_key: BTreeMap<(String, u64), String> = BTreeMap::new();
    for (wad, h, part) in raw {
        let name = names.get(&h).cloned().unwrap_or_else(|| format!("{h:016x}"));
        by_key.entry((wad, h)).or_insert_with(|| format!("{name} ({part})"));
    }
    by_key
        .into_iter()
        .map(|((wad, path_hash), label)| StockLock { wad, path_hash, label, loose: loose.get(&path_hash).copied() })
        .collect()
}
