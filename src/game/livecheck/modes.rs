//! Game modes: which WADs each mode mounts, the user's disabled modes and the verdict keys.

use super::mounts::{co_mountable, fixed_mount_order};
use super::RULES_VERSION;
use crate::files::norm_path;
use crate::formats::wad::WadName;
use crate::game::index::GameIndex;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

/// A game mode, i.e. a set of WADs mounted together (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum GameMode {
    /// Summoner's Rift (`Map11`).
    SummonersRift,
    /// ARAM (`Map12`).
    Aram,
    /// Arena (`Map30`).
    Arena,
    /// Another installed map WAD family (`Map<N>`, e.g. `Map453` Brawl/event maps): a League mode
    /// (core + its map WADs + champions).
    OtherMap(u32),
}

impl GameMode {
    /// Human label.
    pub fn label(self) -> String {
        match self {
            GameMode::SummonersRift => "Summoner's Rift".to_string(),
            GameMode::Aram => "ARAM".to_string(),
            GameMode::Arena => "Arena".to_string(),
            GameMode::OtherMap(453) => "Brawl/event maps (Map453)".to_string(),
            GameMode::OtherMap(n) => format!("the Map{n} mode"),
        }
    }

    /// The mode whose map WAD is `Map<n>`; `None` for the TFT map (`Map22`, see [`is_tft_wad`]).
    fn of_map(n: u32) -> Option<GameMode> {
        match n {
            11 => Some(GameMode::SummonersRift),
            12 => Some(GameMode::Aram),
            30 => Some(GameMode::Arena),
            TFT_MAP => None,
            n => Some(GameMode::OtherMap(n)),
        }
    }
}

/// Map number of Teamfight Tactics.
const TFT_MAP: u32 = 22;

/// A Teamfight Tactics WAD: the TFT map family (`Maps/Shipping/Map22*`) or a TFT set / companion
/// WAD at the top of `DATA/FINAL` (`TFT*`, `Companions*`). TFT does not run on this client's engine and
/// is no game mode here: these WADs are mounted in no mode, so they never constrain a container or a
/// slot and are never warned about. Old copies of them are usable as containers like any other old WAD.
pub fn is_tft_wad(rel: &str) -> bool {
    if map_number(rel) == Some(TFT_MAP) {
        return true;
    }
    let n = norm_path(rel);
    let top = n.strip_prefix("data/final/").unwrap_or(&n);
    let stem = WadName::parse(top).map(|w| w.stem).unwrap_or_default();
    !top.contains('/') && (stem.starts_with("tft") || stem.starts_with("companions"))
}

/// Deserialize a list of game modes, dropping the ones this version does not have (`"Tft"` in
/// catalogs and caches of older versions), so those files still load.
pub(crate) fn known_modes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<GameMode>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Item {
        Known(GameMode),
        Other(serde::de::IgnoredAny),
    }
    Ok(Vec::<Item>::deserialize(d)?
        .into_iter()
        .filter_map(|i| match i {
            Item::Known(m) => Some(m),
            Item::Other(_) => None,
        })
        .collect())
}

/// League modes every install is assumed to have, even when their map WAD is missing.
pub fn default_modes() -> Vec<GameMode> {
    vec![GameMode::SummonersRift, GameMode::Aram, GameMode::Arena]
}

/// Every game mode of the install, sorted: the [`default_modes`] and those of its map WADs.
pub fn mode_universe(index: &GameIndex) -> Vec<GameMode> {
    let mut v = default_modes();
    v.extend(index.wads().iter().filter_map(|w| map_number(&w.rel)).filter_map(GameMode::of_map));
    v.sort();
    v.dedup();
    v
}

static DISABLED_MODES: Mutex<Vec<GameMode>> = Mutex::new(Vec::new());

/// The game modes the user does not play (process-wide setting, none by default). Every other mode of
/// the install is enabled; every `LiveEnv` built afterwards uses this.
pub fn disabled_modes() -> Vec<GameMode> {
    DISABLED_MODES.lock().unwrap().clone()
}

/// Set the game modes the user does not play.
pub fn set_disabled_modes(modes: Vec<GameMode>) {
    *DISABLED_MODES.lock().unwrap() = modes;
}

/// Everything this module's verdicts depend on besides the install, the catalog and the mod: the
/// rules version and the disabled modes. Caches of planning results (e.g. mod conditions) must
/// include it in their key.
pub fn rules_key() -> String {
    let disabled: Vec<String> = disabled_modes().iter().map(|m| m.label()).collect();
    format!("lab {RULES_VERSION} disabled [{}]", disabled.join(","))
}

/// What the findings of a container depend on besides the container and the mount: the rules and
/// the disabled modes ([`rules_key`]), the install (`fingerprint`), the client `locale`, the mode
/// `universe` and the WADs whose content is not stock (`not_stock`). The catalog refresh records it
/// with the findings of every container it keeps (`ContainerWad::verdicts`); `LiveEnv::validity`
/// reuses those findings when its own key is the same, and reads the container otherwise.
pub(crate) fn verdict_key(fingerprint: &str, locale: &str, universe: &[GameMode], not_stock: &[String]) -> String {
    let mut ns: Vec<String> = not_stock.iter().map(|r| norm_path(r)).collect();
    ns.sort();
    ns.dedup();
    format!("{}|{fingerprint}|{}|{universe:?}|{}", rules_key(), locale.to_ascii_lowercase(), ns.join(","))
}

/// Short stable key of a mode for settings and command lines: `sr`, `aram`, `arena`, `map<N>`
/// for other maps.
pub fn mode_key(m: GameMode) -> String {
    match m {
        GameMode::SummonersRift => "sr".to_string(),
        GameMode::Aram => "aram".to_string(),
        GameMode::Arena => "arena".to_string(),
        GameMode::OtherMap(n) => format!("map{n}"),
    }
}

/// Inverse of [`mode_key`] (case-insensitive; `map11`/`map12`/`map30` name their modes). `None`
/// for anything else, `tft` and `map22` included (in settings of older versions).
pub fn parse_mode_key(s: &str) -> Option<GameMode> {
    let k = s.trim().to_ascii_lowercase();
    match k.as_str() {
        "sr" => Some(GameMode::SummonersRift),
        "aram" => Some(GameMode::Aram),
        "arena" => Some(GameMode::Arena),
        _ => k.strip_prefix("map").and_then(|n| n.parse().ok()).and_then(GameMode::of_map),
    }
}

/// The enabled modes of `universe` under [`disabled_modes`].
pub fn enabled_modes(universe: &[GameMode]) -> Vec<GameMode> {
    let disabled = disabled_modes();
    universe.iter().copied().filter(|m| !disabled.contains(m)).collect()
}

/// `N` of a game-mode map WAD `DATA/FINAL/Maps/Shipping/Map<N>[.<locale>].wad.client`.
pub(super) fn map_number(rel: &str) -> Option<u32> {
    let n = norm_path(rel);
    let file = n.strip_prefix("data/final/maps/shipping/")?;
    let stem = WadName::parse(file)?.stem;
    stem.strip_prefix("map")?.parse().ok()
}

/// Is the installed WAD `rel` mounted in `mode` (client `locale`)? WADs of another locale and TFT
/// WADs ([`is_tft_wad`]): never. Core WADs: every mode; map WADs: their mode; champion WADs: every
/// mode. Any other WAD (a new or renamed one, `ChampionSplashes`, `Online`, ...): which modes mount it
/// cannot be told from its name, so it is treated as mounted in every mode (a conflict with it is an
/// error rather than an unchecked risk).
fn in_mode(index: &GameIndex, rel: &str, locale: &str, mode: GameMode) -> bool {
    if !co_mountable(rel, locale) {
        return false;
    }
    let n = norm_path(rel);
    if fixed_mount_order(locale).iter().any(|f| norm_path(f) == n) {
        return true;
    }
    if is_tft_wad(rel) {
        return false;
    }
    if index.champion_of(rel).is_some() {
        return true;
    }
    if let Some(m) = map_number(rel) {
        return GameMode::of_map(m) == Some(mode);
    }
    true
}

/// The modes of `universe` that mount the installed WAD `rel`.
pub(crate) fn modes_of(index: &GameIndex, rel: &str, locale: &str, universe: &[GameMode]) -> Vec<GameMode> {
    universe.iter().copied().filter(|m| in_mode(index, rel, locale, *m)).collect()
}

/// Installed WADs mounted in at least one of `modes` (Game-relative, path order).
pub fn comounted_wads(index: &GameIndex, modes: &[GameMode], locale: &str) -> Vec<String> {
    index
        .wads()
        .iter()
        .filter(|w| modes.iter().any(|m| in_mode(index, &w.rel, locale, *m)))
        .map(|w| w.rel.clone())
        .collect()
}
