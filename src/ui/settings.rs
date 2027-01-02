//! The user's choices: League folder, client language, game modes, texture quality and look of the page.

use super::state::SharedApp;
use crate::game::index::GameIndex;
use crate::game::livecheck::{self, GameMode};
use crate::log;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct UiSettings {
    pub(super) game_dir: String,
    pub(super) locale: String,
    /// Game modes the user does not play (`livecheck::mode_key`s); `None` = never chosen: none. Unknown
    /// keys (`tft` in settings of older versions) are ignored.
    #[serde(default)]
    pub(super) disabled_modes: Option<Vec<String>>,
    /// Lower the quality of large textures when a mod or the stack does not fit otherwise
    /// (`planning::prepare`). On by default; off, such a mod is refused.
    #[serde(default = "on")]
    pub(super) allow_reduced_textures: bool,
    /// Stop the patcher when the app closes ([`super::close`]). Off, the mods stay in the game.
    #[serde(default = "on")]
    pub(super) stop_on_close: bool,
    /// Show custom skins inside League's Champ Select carousel and apply whichever one is picked.
    #[serde(default)]
    pub(super) champ_select_carousel: bool,
    #[serde(default)]
    pub(super) look: Look,
}

/// How the page looks. Kept here because the page can't: its address, which its own storage belongs to,
/// changes at every start.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Look {
    pub(super) dark: bool,
    /// Champion Skin shows all its mods, with a filter for each champion, and not the champions first.
    pub(super) skin_list: bool,
}

/// A setting that is on when the user never chose.
fn on() -> bool {
    true
}

impl Default for UiSettings {
    fn default() -> Self {
        let game_dir = r"C:\Riot Games\League of Legends\Game".to_string();
        let locale = detect_locale(Path::new(&game_dir));
        Self {
            game_dir,
            locale,
            disabled_modes: None,
            allow_reduced_textures: on(),
            stop_on_close: on(),
            champ_select_carousel: false,
            look: Look::default(),
        }
    }
}

impl UiSettings {
    /// The disabled game modes this setting stands for (unknown keys are ignored).
    pub(super) fn disabled(&self) -> Vec<GameMode> {
        match &self.disabled_modes {
            None => Vec::new(),
            Some(keys) => {
                let mut v: Vec<GameMode> = keys.iter().filter_map(|k| livecheck::parse_mode_key(k)).collect();
                v.sort();
                v.dedup();
                v
            }
        }
    }
}

/// Make the validity checks use the game modes of `s` (process-wide, `livecheck`).
pub(super) fn apply_mode_setting(s: &UiSettings) {
    let disabled = s.disabled();
    if livecheck::disabled_modes() != disabled {
        let labels: Vec<String> = disabled.iter().map(|m| m.label()).collect();
        log::info(format!(
            "game modes not played: {}",
            if labels.is_empty() { "none".into() } else { labels.join(", ") }
        ));
        livecheck::set_disabled_modes(disabled);
    }
}

/// The modes not played after the user ticked `played` among the install's modes (`universe`):
/// the unticked ones, plus earlier choices (`previous`) for modes the install does not have.
pub(super) fn disabled_after_choice(
    universe: &[GameMode],
    played: &[GameMode],
    previous: &[GameMode],
) -> Vec<GameMode> {
    let mut disabled: Vec<GameMode> = universe.iter().copied().filter(|m| !played.contains(m)).collect();
    disabled.extend(previous.iter().copied().filter(|m| !universe.contains(m)));
    disabled.sort();
    disabled.dedup();
    disabled
}

/// Every game mode of the indexed install (installed map WADs + the League modes every install
/// has), sorted; the default League modes when the install cannot be read (`None`).
pub(super) fn mode_universe(index: Option<&GameIndex>) -> Vec<GameMode> {
    index.map_or_else(livecheck::default_modes, livecheck::mode_universe)
}

/// Fallback when the install's locale cannot be detected.
pub(super) const FALLBACK_LOCALE: &str = "en_US";

/// The client locale of the install at `game_dir` (from its WAD names), or [`FALLBACK_LOCALE`].
pub(super) fn detect_locale(game_dir: &Path) -> String {
    GameIndex::build(game_dir).ok().and_then(|ix| ix.detect_locale()).unwrap_or_else(|| FALLBACK_LOCALE.to_string())
}

/// Whether `dir` is the `Game` folder of a League install.
pub(super) fn is_game_folder(dir: &Path) -> bool {
    dir.join("DATA").join("FINAL").is_dir()
}

/// The `Game` folder of a League install the user pointed at: `dir` itself, or the one in it.
fn game_folder(dir: &str) -> Result<String> {
    let dir = dir.trim().trim_matches('"').trim_end_matches(['/', '\\']);
    let found = [PathBuf::from(dir), Path::new(dir).join("Game")].into_iter().find(|p| is_game_folder(p));
    found.map(|p| p.to_string_lossy().into_owned()).with_context(|| {
        format!("{dir} is not the League of Legends Game folder: there is no DATA\\FINAL folder in it. It is usually C:\\Riot Games\\League of Legends\\Game.")
    })
}

/// Save how the page looks (`body`; absent fields keep their value).
pub(super) fn change_look(app: &SharedApp, body: &serde_json::Value) {
    let mut s = app.settings.lock().unwrap();
    let chosen = |key: &str| body.get(key).and_then(|x| x.as_bool());
    s.look.dark = chosen("dark").unwrap_or(s.look.dark);
    s.look.skin_list = chosen("skin_list").unwrap_or(s.look.skin_list);
    let _ = app.save_settings(&s);
}

/// Save the settings dialog's choices (`body`; absent fields keep their value), all or none. A choice
/// the applied mods depend on (League folder, language, game modes, reduced textures) asks for a
/// re-sync while the patcher is on; the catalog check that follows every save runs it
/// ([`super::containers::check_catalog`]).
pub(super) fn change_settings(app: &SharedApp, body: &serde_json::Value) -> Result<()> {
    let mut s = app.settings.lock().unwrap();
    let (old_dir, old_locale) = (s.game_dir.clone(), s.locale.clone());
    if let Some(gd) = body.get("game_dir").and_then(|x| x.as_str()).map(str::trim) {
        if !gd.is_empty() && gd != s.game_dir {
            s.game_dir = game_folder(gd)?;
        }
    }
    if let Some(loc) = body.get("locale").and_then(|x| x.as_str()) {
        let t = loc.trim();
        // Blank = detect again from the (possibly new) install.
        s.locale = if t.is_empty() { detect_locale(Path::new(&s.game_dir)) } else { t.to_string() };
    }
    // "Game modes I play": every mode of the install not listed is not played.
    let mut modes_changed = false;
    let universe = app.modes.lock().unwrap().clone();
    if let Some(played) = body.get("played_modes").and_then(|x| x.as_array()).filter(|_| !universe.is_empty()) {
        let played: Vec<GameMode> =
            played.iter().filter_map(|k| k.as_str()).filter_map(livecheck::parse_mode_key).collect();
        let disabled = disabled_after_choice(&universe, &played, &s.disabled());
        if disabled != s.disabled() {
            s.disabled_modes = Some(disabled.iter().map(|m| livecheck::mode_key(*m)).collect());
            modes_changed = true;
        }
    }
    let mut reduce_changed = false;
    if let Some(allow) = body.get("allow_reduced_textures").and_then(|x| x.as_bool()) {
        reduce_changed = s.allow_reduced_textures != allow;
        s.allow_reduced_textures = allow;
    }
    if let Some(stop) = body.get("stop_on_close").and_then(|x| x.as_bool()) {
        s.stop_on_close = stop;
    }
    let _ = app.save_settings(&s);
    if modes_changed {
        apply_mode_setting(&s);
        // Conditions and the catalog's verdicts depend on the modes: recompute both, then
        // re-sync the applied mods (their plans may change).
        app.clear_conditions_cache();
    }
    let other_game = s.game_dir != old_dir || s.locale != old_locale;
    if other_game || reduce_changed {
        app.refused.lock().unwrap().clear();
    }
    if (modes_changed || reduce_changed || other_game) && *app.patcher_active.lock().unwrap() {
        *app.sync_pending.lock().unwrap() = true;
    }
    Ok(())
}
