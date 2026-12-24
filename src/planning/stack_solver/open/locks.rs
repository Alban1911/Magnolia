//! The stock entries a mod writes, and what it does to each ([`StockLock`]).

use super::OpenMod;
use crate::files::norm_path;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::wad::path_hash;
use crate::planning::asset::skin_bin_path;
use crate::planning::classify::PartKind;
use crate::planning::stack_solver::env::StackEnv;
use crate::planning::stack_solver::join::{is_picture, picture_hashes};
use crate::planning::stack_solver::{Change, LooseFile, PartConditions, StockLock};
use anyhow::Result;
use std::collections::{BTreeMap, HashMap, HashSet};

/// The pictures of a mod, by the stock path hashes they may be written to: their own, and the one of the
/// same picture in the game's other format.
pub(super) fn loose_files(loaded: &LoadedMod) -> HashMap<u64, LooseFile> {
    let mut out = HashMap::new();
    for e in loaded.entries.iter().filter(|e| is_picture(&e.data)) {
        let file = LooseFile { path_hash: e.path_hash, bytes: e.data.len() as u64 };
        let hashes = picture_hashes(e);
        out.insert(hashes[0], file);
        for &twin in &hashes[1..] {
            out.entry(twin).or_insert(file);
        }
    }
    out
}

impl OpenMod {
    /// Exact locks: every `stock_writes` entry of every part, plus (always) the stock slot of every
    /// skin the mod has for a champion and every installed WAD holding a `game_data.yaml` target.
    /// `follows`: see [`PlannedPart::follows`].
    pub(super) fn locks(
        &self,
        parts: &[PartConditions],
        follows: &HashSet<(String, u32)>,
        env: &StackEnv,
    ) -> Result<Vec<StockLock>> {
        let index = env.index;
        let excluded: Vec<&str> = env.live.not_stock.iter().map(String::as_str).collect();
        let mut names = self.names.clone();
        let mut raw: Vec<(String, u64, String)> = Vec::new();
        let mut skins: HashSet<(String, u64)> = HashSet::new();
        for pc in parts {
            let label = pc.kind.label();
            for (wad, h) in &pc.requirements.stock_writes {
                raw.push((norm_path(wad), *h, label.clone()));
            }
            if let PartKind::Skin { champion } = &pc.kind {
                let Some(rel) = index.rel(&format!("{champion}.wad.client")) else { continue };
                let toc = index.toc(rel)?;
                for path in
                    self.skins.iter().filter(|b| b.character == *champion).map(|b| skin_bin_path(champion, b.skin_id))
                {
                    let h = path_hash(&path);
                    if toc.contains(h) {
                        names.entry(h).or_insert(path);
                        skins.insert((norm_path(rel), h));
                        raw.push((norm_path(rel), h, label.clone()));
                    }
                }
            }
            if matches!(pc.kind, PartKind::MapGameData | PartKind::UiGameData) {
                for m in &self.modules {
                    for owner in index.owners_of_excluding(m.target_hash, &excluded) {
                        raw.push((norm_path(owner), m.target_hash, label.clone()));
                    }
                }
            }
        }
        // Where the edited BINs are stored: other paths may share the chunk.
        let mut edited: HashSet<(String, u32)> = HashSet::new();
        for &h in &self.edited {
            for owner in index.owners_of_excluding(h, &excluded) {
                edited.extend(index.toc(owner)?.get(h).map(|e| (norm_path(owner), e.off)));
            }
        }
        let mut by_key: BTreeMap<(String, u64), String> = BTreeMap::new();
        for (wad, h, part) in raw {
            let name = names.get(&h).cloned().unwrap_or_else(|| format!("{h:016x}"));
            by_key.entry((wad, h)).or_insert_with(|| format!("{name} ({part})"));
        }
        by_key
            .into_iter()
            .map(|((wad, path_hash), label)| {
                let at = index.toc(&wad)?.get(path_hash).map(|e| (wad.clone(), e.off));
                let is = |set: &HashSet<(String, u32)>| at.as_ref().is_some_and(|at| set.contains(at));
                let change = if skins.contains(&(wad.clone(), path_hash)) {
                    Change::Replaced
                } else if is(&edited) {
                    Change::Edited
                } else if is(follows) {
                    Change::Followed
                } else {
                    Change::Replaced
                };
                Ok(StockLock { wad, path_hash, label, loose: self.loose.get(&path_hash).copied(), change })
            })
            .collect()
    }
}
