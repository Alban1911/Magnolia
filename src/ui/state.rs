//! What the app knows while it runs, and the files it keeps it in.

use super::checks::{Checked, Checking};
use super::containers::CatalogNote;
use super::jobs::JobStatus;
use super::library::LibraryMod;
use super::messages::{Outdated, Problem};
use super::notes::Notes;
use super::repair::Missing;
use super::settings::UiSettings;
use super::update::{Release, Setup};
use crate::apply::state::{applied_by_another_copy, is_league_running};
use crate::catalog::Catalog;
use crate::files::write_atomic;
use crate::game::livecheck::GameMode;
use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

pub(super) struct SharedApp {
    /// The container catalog in use; replaced after a refresh (`catalog::update`). Take a snapshot
    /// with [`SharedApp::catalog`] once per operation.
    pub(super) catalog: RwLock<Arc<Catalog>>,
    /// Status of the catalog for the settings dialog.
    pub(super) catalog_note: Mutex<CatalogNote>,
    pub(super) state_dir: PathBuf,
    /// The state folder of a copy of Magnolia that has none of its own beside it
    /// ([`crate::user_state_dir`]); it also lists the folders of the other copies.
    pub(super) home: Option<PathBuf>,
    pub(super) mods: Mutex<Vec<LibraryMod>>,
    pub(super) settings: Mutex<UiSettings>,
    pub(super) job: Mutex<JobStatus>,
    pub(super) patcher_active: Mutex<bool>,
    pub(super) sync_pending: Mutex<bool>,
    pub(super) league_cache: Mutex<(bool, std::time::Instant)>,
    pub(super) conditions_cache: Mutex<HashMap<String, Checked>>,
    /// Held while game files are changed, and while mods are checked against them.
    pub(super) files: Mutex<()>,
    pub(super) checking: Mutex<Checking>,
    /// Library id -> why the mod can't be installed, as far as it was looked at.
    pub(super) refused: Mutex<HashMap<String, Problem>>,
    /// Library id -> what its card says when it was made for an older version of the game.
    pub(super) outdated: Mutex<HashMap<String, Outdated>>,
    /// Set at startup when the game was patched since the active mods were applied.
    pub(super) patch_notice: Mutex<Option<String>>,
    /// Mods that are turned on are not in the game: [`super::repair`] puts them in when it can.
    pub(super) missing: Mutex<Option<Missing>>,
    /// Game modes of the install (for the "Game modes I play" setting).
    pub(super) modes: Mutex<Vec<GameMode>>,
    /// Per active mod (normalized mod path): what its containers break in game modes the user
    /// does not play (`livecheck::is_mode_warning`). Shown while the mod is applied; persisted in
    /// `mode_warnings.json` because a sync that leaves a mod in place does not re-apply it.
    pub(super) mode_warnings: Mutex<BTreeMap<String, Vec<String>>>,
    /// Per active mod (normalized mod path): its other apply notes, condensed for its card
    /// ([`summarize_mod_warnings`]). Persisted in `mod_notes.json` for the same reason.
    pub(super) mod_notes: Mutex<BTreeMap<String, Notes>>,
    /// The names of skins for the loading screen.
    pub(super) names: super::names::Names,
    /// A newer version of Magnolia, and its setup once the user asked for it.
    pub(super) update: Mutex<Option<Release>>,
    pub(super) setup: Mutex<Option<Setup>>,
    /// Random per launch: the served page carries it and sends it with every API request, so other
    /// web pages (which cannot read the page) cannot drive the local server.
    pub(super) token: String,
    /// The patcher is being stopped because the app closes.
    pub(super) closing: Mutex<bool>,
    /// The custom skin picked in champion select.
    pub(super) carousel_pick: Mutex<Option<super::carousel::CarouselPick>>,
    /// What is ready to be picked in champion select.
    pub(super) ahead: super::carousel::Ahead,
    /// Held while what champion select offers is written.
    pub(super) carousel_index: Mutex<()>,
    /// Pictures for champion select are being made.
    pub(super) carousel_warming: Mutex<bool>,
    /// Answers the League client while champion select offers custom skins.
    pub(super) carousel_pipe: Mutex<Option<super::carousel::Server>>,
    /// Keeps the DLL registered for the League client.
    pub(super) carousel_guard: Mutex<Option<super::carousel::Guard>>,
    /// Held while champion select is turned on or off.
    pub(super) carousel_hook_lock: Mutex<()>,
}

impl SharedApp {
    pub(super) fn catalog(&self) -> Arc<Catalog> {
        self.catalog.read().unwrap().clone()
    }

    /// The game's files for the current job alone: no mod is checked against them meanwhile. The mod being
    /// checked is finished first, and is what the job shows until then.
    pub(super) fn files_alone(&self) -> std::sync::MutexGuard<'_, ()> {
        if let Err(std::sync::TryLockError::WouldBlock) = self.files.try_lock() {
            let now = self.checking.lock().unwrap().now.clone();
            if !now.is_empty() {
                self.job.lock().unwrap().step = format!("Checking {now}…");
            }
        }
        self.files.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether League runs, looked up every 2.5 seconds at most: the page asks often.
    pub(super) fn league_running_cached(&self) -> bool {
        let guard = self.league_cache.lock().unwrap();
        if guard.1.elapsed() < std::time::Duration::from_millis(2500) {
            return guard.0;
        }
        drop(guard);
        let running = is_league_running();
        let mut guard = self.league_cache.lock().unwrap();
        *guard = (running, std::time::Instant::now());
        running
    }

    pub(super) fn lib_json_path(&self) -> PathBuf {
        self.state_dir.join("library.json")
    }

    fn settings_json_path(&self) -> PathBuf {
        self.state_dir.join("ui_settings.json")
    }

    pub(super) fn mods_dir(&self) -> PathBuf {
        self.state_dir.join("library").join("mods")
    }

    pub(super) fn thumbs_dir(&self) -> PathBuf {
        self.state_dir.join("library").join("thumbs")
    }

    pub(super) fn champs_dir(&self) -> PathBuf {
        self.state_dir.join("library").join("champs")
    }

    pub(super) fn ddragon_cache_path(&self) -> PathBuf {
        self.state_dir.join("library").join("ddragon_champs.json")
    }

    pub(super) fn ddragon_ids_cache_path(&self) -> PathBuf {
        self.state_dir.join("library").join("ddragon_champ_ids.json")
    }

    pub(super) fn champ_select_dir(&self) -> PathBuf {
        self.state_dir.join("champ_select")
    }

    pub(super) fn champ_select_art_dir(&self) -> PathBuf {
        self.state_dir.join("champ_select").join("art")
    }

    pub(super) fn save_library(&self, mods: &[LibraryMod]) -> Result<()> {
        fs::create_dir_all(&self.state_dir)?;
        write_atomic(&self.lib_json_path(), serde_json::to_string_pretty(mods)?.as_bytes())
    }

    pub(super) fn save_settings(&self, s: &UiSettings) -> Result<()> {
        fs::create_dir_all(&self.state_dir)?;
        write_atomic(&self.settings_json_path(), serde_json::to_string_pretty(s)?.as_bytes())
    }

    /// Why nothing may be applied to `game_dir`: another copy of Magnolia, with a state folder of its
    /// own, has mods there. Also makes this copy known to the others.
    pub(super) fn another_copy_applied(&self, game_dir: &Path) -> Option<String> {
        let home = self.home.as_ref()?;
        let list = home.join("other_copies.txt");
        let mut others: Vec<PathBuf> =
            fs::read_to_string(&list).unwrap_or_default().lines().map(PathBuf::from).filter(|p| p.is_dir()).collect();
        let problem =
            std::iter::once(home).chain(&others).find_map(|o| applied_by_another_copy(o, &self.state_dir, game_dir));
        let at_home = fs::canonicalize(home).is_ok_and(|h| h == self.state_dir);
        if problem.is_none() && !at_home && !others.contains(&self.state_dir) {
            others.push(self.state_dir.clone());
            let text: String = others.iter().map(|p| format!("{}\n", p.display())).collect();
            let _ = fs::create_dir_all(home).map(|_| write_atomic(&list, text.as_bytes()));
        }
        problem
    }

    /// Change a per-mod map (`f`) and persist it as `<state_dir>/<file>`.
    fn update_map<T: Serialize>(
        &self,
        map: &Mutex<BTreeMap<String, T>>,
        file: &str,
        f: impl FnOnce(&mut BTreeMap<String, T>),
    ) {
        let mut g = map.lock().unwrap();
        f(&mut g);
        let _ = fs::create_dir_all(&self.state_dir);
        if let Ok(json) = serde_json::to_string_pretty(&*g) {
            let _ = fs::write(self.state_dir.join(file), json);
        }
    }

    /// Change the recorded mode warnings (`f`) and persist them.
    pub(super) fn update_mode_warnings(&self, f: impl FnOnce(&mut BTreeMap<String, Vec<String>>)) {
        self.update_map(&self.mode_warnings, "mode_warnings.json", f);
    }

    /// Change the recorded per-mod card notes (`f`) and persist them.
    pub(super) fn update_mod_notes(&self, f: impl FnOnce(&mut BTreeMap<String, Notes>)) {
        self.update_map(&self.mod_notes, "mod_notes.json", f);
    }

    /// Forget every per-mod note (nothing is applied any more).
    pub(super) fn clear_mod_notes(&self) {
        self.update_mode_warnings(|m| m.clear());
        self.update_mod_notes(|m| m.clear());
        *self.missing.lock().unwrap() = None;
    }
}
