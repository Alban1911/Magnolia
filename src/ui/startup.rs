//! Loading what the app kept from last time.

use super::checks::load_conditions;
use super::containers::catalog_note;
use super::http::launch_token;
use super::jobs::JobStatus;
use super::library::{add_mod, Imported, LibraryMod};
use super::messages::Problem;
use super::settings::{apply_mode_setting, mode_universe, UiSettings, FALLBACK_LOCALE};
use super::state::SharedApp;
use crate::apply::state::{forget_built_ahead, game_patch_notice, read_active_mods, read_mods_in_game};
use crate::catalog::Catalog;
use crate::game::index::GameIndex;
use crate::game::livecheck::ContainerStore;
use crate::log;
use crate::planning::classify::known_category;
use anyhow::Result;
use serde::de::DeserializeOwned;
use std::fs;
use std::path::Path;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

/// The JSON file at `path`, or the default when it is missing or can't be read.
fn read_or_default<T: DeserializeOwned + Default>(path: &Path) -> T {
    fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// The JSON file at `path`, or the default when there is none. A damaged file is kept under another name,
/// never overwritten, and noted in `damaged` with what it means (`consequence`).
pub(super) fn read_or_set_aside<T: DeserializeOwned + Default>(
    path: &Path,
    consequence: &str,
    damaged: &mut Vec<String>,
) -> T {
    let why = match fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return T::default(),
        Err(e) => e.to_string(),
        Ok(text) => match serde_json::from_str(&text) {
            Ok(v) => return v,
            Err(e) => e.to_string(),
        },
    };
    let aside = path.with_extension("damaged.json");
    let kept = if fs::rename(path, &aside).is_ok() { &aside } else { path };
    damaged.push(format!(
        "{} could not be read ({why}). {consequence} The damaged file is {}.",
        path.file_name().unwrap_or_default().to_string_lossy(),
        kept.display()
    ));
    T::default()
}

/// The app as it was left in `state_dir`. `catalog` is the built-in one: a catalog refreshed for this
/// install wins over it.
pub(super) fn open(state_dir: &Path) -> Result<SharedApp> {
    fs::create_dir_all(state_dir)?;
    let state_dir = fs::canonicalize(state_dir).unwrap_or_else(|_| state_dir.to_path_buf());
    forget_built_ahead(&state_dir);
    // Downloaded containers, and the paths made up for their slots.
    ContainerStore::global().set_dir(&state_dir.join("cache"));
    crate::apply::state::use_synth_cache(&state_dir.join("cache"));

    let mut damaged: Vec<String> = Vec::new();
    let mut settings: UiSettings = read_or_set_aside(
        &state_dir.join("ui_settings.json"),
        "The settings are back to their defaults.",
        &mut damaged,
    );
    let index = GameIndex::build(Path::new(&settings.game_dir))
        .map_err(|e| log::error(format!("League can't be read in {}: {e:#}", settings.game_dir)))
        .ok();
    if settings.locale.trim().is_empty() {
        settings.locale =
            index.as_ref().and_then(|ix| ix.detect_locale()).unwrap_or_else(|| FALLBACK_LOCALE.to_string());
    }
    if let Some(ix) = &index {
        let version = ix.fingerprint().split(['+', '#']).next().unwrap_or_default();
        log::info(format!("League {version} ({}) in {}", settings.locale, settings.game_dir));
    }
    apply_mode_setting(&settings);

    let imported = state_dir.join("library").join("mods");
    let lost = format!("Your mod files are still in {}: import them again.", imported.display());
    let mut mods: Vec<LibraryMod> = read_or_set_aside(&state_dir.join("library.json"), &lost, &mut damaged);
    for m in &mut mods {
        m.category = known_category(&m.category).to_string();
    }

    let catalog = Catalog::load(&state_dir)?;
    let in_game: Vec<String> = read_mods_in_game(&state_dir).into_iter().map(|m| m.mod_name).collect();
    log::info(format!(
        "{} mods in the library, {} containers; in the game: {}",
        mods.len(),
        catalog.wads.len(),
        if in_game.is_empty() { "none".into() } else { in_game.join(", ") }
    ));
    damaged.iter().for_each(log::error);
    // The game was patched while mods were applied: the next sync restores safely.
    let patch_notice = index.as_ref().and_then(|ix| {
        game_patch_notice(&state_dir, ix.fingerprint()).or_else(|| catalog.game_patch_warning(ix.fingerprint()))
    });
    patch_notice.iter().for_each(log::warn);
    let long_ago = Instant::now() - Duration::from_secs(10);
    Ok(SharedApp {
        catalog_note: Mutex::new(catalog_note(&catalog, &state_dir)),
        catalog: RwLock::new(catalog.into()),
        home: crate::user_state_dir(),
        mods: Mutex::new(mods),
        settings: Mutex::new(settings),
        job: Mutex::new(JobStatus {
            problems: damaged.into_iter().map(Problem::plain).collect(),
            ..JobStatus::default()
        }),
        patcher_active: Mutex::new(!read_active_mods(&state_dir).is_empty()),
        sync_pending: Mutex::new(false),
        league_cache: Mutex::new((false, long_ago)),
        conditions_cache: Mutex::new(load_conditions(&state_dir)),
        files: Mutex::default(),
        checking: Mutex::default(),
        refused: Mutex::default(),
        outdated: Mutex::default(),
        patch_notice: Mutex::new(patch_notice),
        missing: Mutex::default(),
        modes: Mutex::new(mode_universe(index.as_ref())),
        mode_warnings: Mutex::new(read_or_default(&state_dir.join("mode_warnings.json"))),
        mod_notes: Mutex::new(read_or_default(&state_dir.join("mod_notes.json"))),
        names: Default::default(),
        update: Mutex::default(),
        setup: Mutex::default(),
        token: launch_token(),
        closing: Mutex::default(),
        carousel_pick: Mutex::default(),
        ahead: Default::default(),
        carousel_index: Mutex::default(),
        carousel_warming: Mutex::new(false),
        carousel_pipe: Mutex::default(),
        carousel_guard: Mutex::default(),
        carousel_hook_lock: Mutex::default(),
        state_dir,
    })
}

/// Without a library (a first start, or a damaged one), the mods that are in the game make up a new one.
pub(super) fn adopt_applied_mods(app: &SharedApp) {
    if app.lib_json_path().is_file() {
        return;
    }
    for applied in read_mods_in_game(&app.state_dir) {
        let path = Path::new(&applied.mod_path);
        if !path.is_file() {
            continue;
        }
        let Ok(Imported::New(m) | Imported::Already(m)) = add_mod(app, path, false, true) else { continue };
        log::info(format!("added the applied mod {} to the library", m.name));
    }
}
