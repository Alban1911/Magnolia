//! Which entries of a mod each of its parts applies.

use super::{classify_mod, ModParts, PartKind};
use crate::catalog::Catalog;
use crate::files::norm_path;
use crate::formats::gamedata::GameDataModule;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{is_prop_like, texture_path_variants};
use crate::game::index::{bin_reference_hashes, GameIndex};
use crate::planning::own_shader::{bin_defines_any_shader, extract_custom_shaders, CustomShader, OwnShaders};
use anyhow::{bail, Context, Result};
use std::collections::HashSet;
use xxhash_rust::xxh64::xxh64;

/// What the claims of a mod's parts depend on besides the mod (see [`split_mod`]).
pub struct ClaimEnv<'a> {
    pub index: &'a GameIndex,
    pub catalog: &'a Catalog,
    /// Client locale.
    pub locale: &'a str,
    /// The stock skin slot the skin parts replace.
    pub skin_id: u32,
    /// WADs whose on-disk content is not stock (mounted containers, mounts of active mods):
    /// never read as stock.
    pub not_stock: &'a [String],
}

/// A mod split into parts, each with exactly the entries it applies.
#[derive(Debug, Clone)]
pub struct ModSplit {
    /// Parts in dispatch order: skins, game_data, shaders (if any), then [`PartKind::Generic`] when
    /// entries remain.
    pub parts: ModParts,
    /// Per part (same order), the indices into `LoadedMod::entries` it applies (sorted).
    pub entries: Vec<Vec<usize>>,
    /// Entries a skin part takes without installing them (`asset::SkinAnalysis::not_applied`: the
    /// mod's other skins, files for other client languages, duplicates).
    pub not_applied: HashSet<usize>,
    /// Custom shaders detected in applied BINs and claimed by [`PartKind::Shaders`] (with entry
    /// indices into the original `LoadedMod::entries`).
    pub custom_shaders: Vec<CustomShader>,
    /// See `own_shader::OwnShaders::without_files`.
    pub missing_shaders: Vec<String>,
}

/// Split `loaded` into parts with disjoint entries: every special part (skin, game_data) gets
/// exactly the entries its path claims (`asset::skin_claim`, `apply::map::map_claim`,
/// `apply::ui::ui_claim`: the same read-only functions the parts plan with), and every remaining
/// entry goes to one file-override part ([`PartKind::Generic`], the per-file engine). An entry two
/// special parts claim is refused (one payload cannot be placed by two parts).
pub fn split_mod(loaded: &LoadedMod, env: &ClaimEnv) -> Result<ModSplit> {
    let excluded: Vec<&str> = env.not_stock.iter().map(String::as_str).collect();
    let mut parts = classify_mod(loaded, Some(env.index), &excluded)?;
    let mut claims = Claims::new(loaded);
    let mut not_applied: HashSet<usize> = HashSet::new();
    for kind in std::mem::take(&mut parts.parts) {
        let claim = match &kind {
            PartKind::Skin { champion } => {
                crate::planning::asset::skin_claim(loaded, champion, env.skin_id, env.locale, env.index).map(
                    |(claim, unused)| {
                        not_applied.extend(unused);
                        claim
                    },
                )
            }
            PartKind::MapGameData => crate::apply::map::map_claim(loaded, &parts.modules, env.index, &excluded),
            PartKind::UiGameData => {
                crate::apply::ui::ui_claim(loaded, &parts.modules, env.locale, env.catalog, env.index, env.not_stock)
            }
            // They get what the others leave.
            PartKind::Shaders | PartKind::Generic => continue,
        }
        .with_context(|| format!("the {} part", kind.label()))?;
        claims.add(kind, claim);
    }
    let OwnShaders { shaders: custom_shaders, without_files: missing_shaders } =
        extract_custom_shaders(loaded, &not_applied, env.index)?;
    if !custom_shaders.is_empty() {
        claims.release_shader_bins(&custom_shaders, &parts.modules)?;
        let mut claim: Vec<usize> = custom_shaders.iter().flat_map(|s| s.claimed_entries.iter().copied()).collect();
        claim.sort_unstable();
        claim.dedup();
        claims.add(PartKind::Shaders, claim);
    }
    if !claims.shared.is_empty() {
        bail!(
            "UNHANDLED: {} file(s) are used by two parts of this mod, which cannot both place them: {}",
            claims.shared.len(),
            claims.shared.iter().take(20).cloned().collect::<Vec<_>>().join(", ")
        );
    }
    let rest: Vec<usize> = (0..loaded.entries.len()).filter(|&i| claims.owner[i].is_none()).collect();
    if !rest.is_empty() || claims.parts.is_empty() {
        claims.add(PartKind::Generic, rest);
    }
    parts.parts = claims.parts;
    Ok(ModSplit { parts, entries: claims.entries, not_applied, custom_shaders, missing_shaders })
}

/// The entries given to parts so far.
struct Claims<'a> {
    loaded: &'a LoadedMod,
    /// Per entry: the part that has it (index into `parts`).
    owner: Vec<Option<usize>>,
    parts: Vec<PartKind>,
    /// Per part: its entries.
    entries: Vec<Vec<usize>>,
    /// Entries two parts claim, for the message.
    shared: Vec<String>,
}

impl<'a> Claims<'a> {
    fn new(loaded: &'a LoadedMod) -> Claims<'a> {
        let owner = vec![None; loaded.entries.len()];
        Claims { loaded, owner, parts: Vec::new(), entries: Vec::new(), shared: Vec::new() }
    }

    fn add(&mut self, kind: PartKind, claim: Vec<usize>) {
        for &i in &claim {
            match self.owner[i] {
                Some(o) => {
                    let name = entry_name(self.loaded, i);
                    self.shared.push(format!("{name} ({} and {})", self.parts[o].label(), kind.label()));
                }
                None => self.owner[i] = Some(self.parts.len()),
            }
        }
        self.parts.push(kind);
        self.entries.push(claim);
    }

    /// Take the BINs that define one of `shaders` back from the game_data parts. The shader gets
    /// another name in those BINs. The skin and file-override parts do that; the game_data parts write
    /// their BINs as they are, so such a BIN is a file override. Refused when `modules` edit it.
    fn release_shader_bins(&mut self, shaders: &[CustomShader], modules: &[GameDataModule]) -> Result<()> {
        let keys: HashSet<String> = shaders.iter().map(|s| s.key.clone()).collect();
        let entries = &self.loaded.entries;
        for (kind, claim) in self.parts.iter().zip(&mut self.entries) {
            if !matches!(kind, PartKind::MapGameData | PartKind::UiGameData) {
                continue;
            }
            let (defines, others): (Vec<usize>, Vec<usize>) =
                claim.iter().partition(|&&i| bin_defines_any_shader(&entries[i].data, &keys));
            let edited = |i: usize| modules.iter().any(|m| m.target_hash == entries[i].path_hash);
            if let Some(&i) = defines.iter().find(|&&i| *kind == PartKind::UiGameData || edited(i)) {
                bail!(
                    "UNHANDLED: custom shader '{}' is defined in {}, which the mod's game_data.yaml changes too",
                    shaders[0].object_path,
                    entry_name(self.loaded, i)
                );
            }
            defines.iter().for_each(|&i| self.owner[i] = None);
            *claim = others;
        }
        Ok(())
    }
}

impl ModSplit {
    /// Warnings about the mod as a whole that no part reports: shaders whose files are nowhere, and
    /// the archive members that are not mod content ([`LoadedMod::ignored_files_warning`]) when the mod
    /// has no file-override part (that part reports them itself). Skin-, UI- and map-only mods would
    /// otherwise drop them without a word.
    pub fn mod_warnings(&self, loaded: &LoadedMod) -> Vec<String> {
        let missing = self.missing_shaders.iter().map(|s| {
            let name = s.rsplit(['/', '\\']).next().unwrap_or(s);
            format!("this mod uses a shader it doesn't include ({name}), so parts of it may look wrong or be invisible")
        });
        let ignored = if self.parts.parts.contains(&PartKind::Generic) { None } else { loaded.ignored_files_warning() };
        missing.chain(ignored).collect()
    }

    /// Hashes the rest of the mod may name: references of the BINs of the other parts and
    /// path-like strings of `game_data.yaml` (guessed variants included, conservative). A file of
    /// `part` named there is never left out. BINs that are not installed
    /// ([`ModSplit::not_applied`]) load nothing and do not count.
    pub fn external_refs(&self, loaded: &LoadedMod, part: usize) -> HashSet<u64> {
        let mine: HashSet<usize> = self.entries[part].iter().copied().collect();
        let mut out: HashSet<u64> = loaded
            .entries
            .iter()
            .enumerate()
            .filter(|(i, e)| !mine.contains(i) && !self.not_applied.contains(i) && is_prop_like(&e.data))
            .flat_map(|(_, e)| bin_reference_hashes(&e.data).0)
            .collect();
        if let Some(yaml) = &loaded.game_data_yaml {
            for tok in yaml.split(|c: char| c.is_whitespace() || "\"',:[]{}".contains(c)) {
                if tok.contains('/') {
                    for v in texture_path_variants(tok) {
                        out.insert(xxh64(v.as_bytes(), 0));
                    }
                }
            }
        }
        out
    }
}

/// `wad:path` (or `wad:hash`) of a mod entry.
fn entry_name(loaded: &LoadedMod, i: usize) -> String {
    let e = &loaded.entries[i];
    match &e.path_hint {
        Some(p) => format!("{}:{}", e.wad, norm_path(p)),
        None => format!("{}:{:016x}", e.wad, e.path_hash),
    }
}
