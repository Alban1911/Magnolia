//! Splits a loaded mod into the parts that are applied one after another (`apply::state`), and guesses
//! the category the library shows it under.
//!
//! Parts, in the order they are applied:
//! 1. one skin part per champion WAD that has a skin BIN of one of its characters
//!    (`asset::detect_skin_bins_with`: sub-characters such as `zedshadow` belong to their
//!    champion's WAD), champion order;
//! 2. one `game_data.yaml` part, routed by where its target BINs live in the install: to the map
//!    applier when every target found lives in a game-mode map WAD (`pack::is_mode_map_wad`), else to
//!    the UI applier;
//! 3. the shaders the mod brings itself, when it has any;
//! 4. a generic file-override part with every entry no other part claims ([`split_mod`]), or the
//!    whole mod when it has neither a skin BIN nor `game_data.yaml`.

use crate::files::norm_path;
use crate::formats::gamedata::{
    parse_game_data_document, resolve_game_data_modules, GameDataModule, ParsedGameDataModule,
};
use crate::formats::mod_reader::LoadedMod;
use crate::game::index::GameIndex;
use crate::packing::pack::is_mode_map_wad;
use crate::planning::asset::{detect_skin_bins, detect_skin_bins_with, DetectedSkinBin};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh64::xxh64;

mod category;
mod split;

pub use category::{category, known_category, CATEGORIES};
pub(crate) use split::paths_in_yaml;
pub use split::{split_mod, ClaimEnv, ModSplit};

/// One independently applied part of a mod.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PartKind {
    /// The skin of one champion (lowercase champion folder name, e.g. `kayn`, `monkeyking`).
    Skin { champion: String },
    /// `game_data.yaml` whose targets live in game-mode map WADs.
    MapGameData,
    /// Any other `game_data.yaml`.
    UiGameData,
    /// Custom compiled shaders placed into unused TFT slots in `ShaderCache.dx11.wad.client`.
    Shaders,
    /// Plain `(wad, path) -> bytes` overrides.
    Generic,
}

impl PartKind {
    /// Stable key used in solver directives and in the state (`skin:<champion>`, `game_data:map`,
    /// `game_data:ui`, `shaders`, `generic`).
    pub fn key(&self) -> String {
        match self {
            PartKind::Skin { champion } => format!("skin:{champion}"),
            PartKind::MapGameData => "game_data:map".to_string(),
            PartKind::UiGameData => "game_data:ui".to_string(),
            PartKind::Shaders => "shaders".to_string(),
            PartKind::Generic => "generic".to_string(),
        }
    }

    /// Human label for messages.
    pub fn label(&self) -> String {
        match self {
            PartKind::Skin { champion } => format!("{champion} skin"),
            PartKind::MapGameData => "map game_data".to_string(),
            PartKind::UiGameData => "UI game_data".to_string(),
            PartKind::Shaders => "custom shaders".to_string(),
            PartKind::Generic => "file overrides".to_string(),
        }
    }
}

/// A mod split into parts.
#[derive(Debug, Clone)]
pub struct ModParts {
    /// Parts in dispatch order (never empty).
    pub parts: Vec<PartKind>,
    /// Every skin BIN found (all champions), as returned by `detect_skin_bins`.
    pub skin_bins: Vec<DetectedSkinBin>,
    /// Parsed `game_data.yaml` modules (empty without `game_data.yaml`).
    pub modules: Vec<GameDataModule>,
}

impl ModParts {
    /// Lowercase champions with a skin part, in part order.
    pub fn champions(&self) -> Vec<&str> {
        self.parts
            .iter()
            .filter_map(|p| match p {
                PartKind::Skin { champion } => Some(champion.as_str()),
                _ => None,
            })
            .collect()
    }
}

/// Split `loaded` into parts. `index` is required only to route a `game_data.yaml` part; `excluded`
/// lists WADs whose on-disk TOC is not stock (mounted containers) and must not be used as owners.
pub fn classify_mod(loaded: &LoadedMod, index: Option<&GameIndex>, excluded: &[&str]) -> Result<ModParts> {
    classify_with(loaded, index, excluded, |parsed, index| {
        resolve_game_data_modules(parsed, |needed| index.bins_declaring(needed, excluded))
    })
}

/// The parts of a mod as they are shown: like [`classify_mod`], but the BINs of an `entries:` module are
/// guessed from the names of the entries, since looking for them reads the whole install. Never fails: what
/// cannot be routed is not listed.
pub fn parts_to_show(loaded: &LoadedMod, index: Option<&GameIndex>) -> ModParts {
    classify_with(loaded, index, &[], |parsed, _| Ok(guess_modules(parsed))).unwrap_or_else(|_| {
        let skin_bins = detect_skin_bins(loaded);
        let parts = skin_parts(&skin_bins);
        ModParts { parts, skin_bins, modules: Vec::new() }
    })
}

/// The modules of `parsed`, those that select entries with the BIN the game keeps such entries in: a
/// champion's (`Characters/Zed/...`) or a map's (`Maps/Shipping/Map11/...`). Others are left out.
fn guess_modules(parsed: Vec<ParsedGameDataModule>) -> Vec<GameDataModule> {
    let bin_of = |entry: &str| {
        let entry = norm_path(entry);
        let mut names = entry.split('/');
        let folder = match names.next()? {
            "characters" => "data/characters",
            "maps" if names.next()? == "shipping" => "data/maps/shipping",
            _ => return None,
        };
        let name = names.next().filter(|n| !n.is_empty())?;
        Some(format!("{folder}/{name}/{name}.bin"))
    };
    let mut out: Vec<GameDataModule> = Vec::new();
    for m in parsed {
        match m {
            ParsedGameDataModule::Target(t) => out.push(t),
            ParsedGameDataModule::Entries(entries) => {
                for target in entries.iter().filter_map(|(name, _)| bin_of(name)) {
                    if !out.iter().any(|m| m.target == target) {
                        let target_hash = xxh64(target.as_bytes(), 0);
                        out.push(GameDataModule { target, target_hash, edits: Vec::new() });
                    }
                }
            }
        }
    }
    out
}

/// One skin part per champion with a skin BIN.
fn skin_parts(skin_bins: &[DetectedSkinBin]) -> Vec<PartKind> {
    let mut parts: Vec<PartKind> = Vec::new();
    for b in skin_bins {
        let p = PartKind::Skin { champion: b.champion.clone() };
        if !parts.contains(&p) {
            parts.push(p);
        }
    }
    parts
}

/// See [`classify_mod`]. `resolve`: the BINs the modules edit.
fn classify_with(
    loaded: &LoadedMod,
    index: Option<&GameIndex>,
    excluded: &[&str],
    resolve: impl FnOnce(Vec<ParsedGameDataModule>, &GameIndex) -> Result<Vec<GameDataModule>>,
) -> Result<ModParts> {
    // One skin part per champion WAD: a sub-character's skin BIN (Annie's Tibbers, Zed's shadow)
    // belongs to the part of the champion WAD that ships it.
    let skin_bins = detect_skin_bins_with(loaded, index);
    let mut parts = skin_parts(&skin_bins);
    let mut modules = Vec::new();
    if let Some(yaml) = &loaded.game_data_yaml {
        let parsed = parse_game_data_document(yaml)?;
        if parsed.is_empty() {
            bail!("game_data.yaml contains no target modules");
        }
        let Some(index) = index else {
            bail!("cannot route game_data.yaml: the League install could not be indexed");
        };
        modules = resolve(parsed, index)?;
        if !modules.is_empty() {
            parts.push(route_game_data(&modules, |h| {
                index.owners_of_excluding(h, excluded).into_iter().map(str::to_string).collect()
            }));
        }
    }
    if parts.is_empty() {
        parts.push(PartKind::Generic);
    }
    Ok(ModParts { parts, skin_bins, modules })
}

/// Route a `game_data.yaml` part from where its target BINs live: [`PartKind::MapGameData`] when at
/// least one target is installed and every installed target lives only in game-mode map WADs, else
/// [`PartKind::UiGameData`]. `owners_of(hash)` returns the Game-relative WADs holding a path hash.
/// Targets found nowhere do not decide the route (the applier reports them).
fn route_game_data(modules: &[GameDataModule], owners_of: impl Fn(u64) -> Vec<String>) -> PartKind {
    let mut found = 0usize;
    for m in modules {
        let owners = owners_of(m.target_hash);
        if owners.is_empty() {
            continue;
        }
        found += 1;
        if !owners.iter().all(|o| is_mode_map_wad(o)) {
            return PartKind::UiGameData;
        }
    }
    if found > 0 {
        PartKind::MapGameData
    } else {
        PartKind::UiGameData
    }
}

#[cfg(test)]
mod tests;
