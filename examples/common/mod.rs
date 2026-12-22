//! What the examples open, the way the app does.

use anyhow::Result;
use magnolia::apply::state::stock_index;
use magnolia::catalog::Catalog;
use magnolia::game::index::GameIndex;
use magnolia::game::livecheck::{parse_mode_key, set_disabled_modes, ContainerStore};
use magnolia::packing::pathsynth;
use std::path::Path;

pub struct Install {
    pub catalog: Catalog,
    pub index: GameIndex,
    pub locale: String,
}

/// Open the install at `game_dir` with the state folder `state_dir`: its catalog, its downloaded
/// containers and the game modes its `ui_settings.json` says are not played (none without that file).
pub fn open(game_dir: &Path, state_dir: &Path) -> Result<Install> {
    let settings: serde_json::Value = std::fs::read_to_string(state_dir.join("ui_settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let not_played = settings["disabled_modes"].as_array().into_iter().flatten();
    set_disabled_modes(not_played.filter_map(|m| parse_mode_key(m.as_str()?)).collect());
    let catalog = Catalog::load(state_dir)?;
    println!("{} containers in the catalog", catalog.wads.len());
    ContainerStore::global().set_dir(&state_dir.join("cache"));
    pathsynth::set_cache_dir(&state_dir.join("cache"));
    let index = stock_index(game_dir, state_dir)?;
    let locale = index.detect_locale().unwrap_or_else(|| "en_US".to_string());
    Ok(Install { catalog, index, locale })
}
