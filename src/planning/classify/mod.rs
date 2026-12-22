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

use crate::formats::gamedata::{parse_game_data_yaml, GameDataModule};
use crate::formats::mod_reader::LoadedMod;
use crate::game::index::GameIndex;
use crate::packing::pack::is_mode_map_wad;
use crate::planning::asset::{detect_skin_bins_with, DetectedSkinBin};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

mod category;
mod split;

pub use category::{category, known_category, CATEGORIES};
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
    // One skin part per champion WAD: a sub-character's skin BIN (Annie's Tibbers, Zed's shadow)
    // belongs to the part of the champion WAD that ships it.
    let skin_bins = detect_skin_bins_with(loaded, index);
    let mut parts: Vec<PartKind> = Vec::new();
    for b in &skin_bins {
        let p = PartKind::Skin { champion: b.champion.clone() };
        if !parts.contains(&p) {
            parts.push(p);
        }
    }
    let mut modules = Vec::new();
    if let Some(yaml) = &loaded.game_data_yaml {
        modules = parse_game_data_yaml(yaml)?;
        if modules.is_empty() {
            bail!("game_data.yaml contains no target modules");
        }
        let Some(index) = index else {
            bail!("cannot route game_data.yaml: the League install could not be indexed");
        };
        parts.push(route_game_data(&modules, |h| {
            index.owners_of_excluding(h, excluded).into_iter().map(str::to_string).collect()
        }));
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

/// The skin id a skin mod should replace by default: 0 when any champion ships `skin0.bin`, else the
/// lowest skin id the mod ships. `None` for mods without skin BINs.
pub fn default_skin_id(bins: &[DetectedSkinBin]) -> Option<u32> {
    if bins.iter().any(|b| b.skin_id == 0) {
        return Some(0);
    }
    bins.iter().map(|b| b.skin_id).min()
}

#[cfg(test)]
mod tests;
