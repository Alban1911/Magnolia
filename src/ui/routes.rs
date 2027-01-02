//! What each request of the page does.

use super::carousel::{self, ArtKind};
use super::checks::check_library;
use super::containers::{check_catalog, spawn_catalog_refresh};
use super::dialogs::{pick_game_folder, pick_image_file, pick_mod_files};
use super::http::{Request, Response};
use super::jobs::{spawn_apply_job, spawn_restore_job, trigger_reconcile};
use super::last_match::note_last_match;
use super::library::{
    delete_mod, earlier_version, edit_mod, enter_champ_select, import_mod, leave_champ_select, mod_files, replace_mod,
    set_mod_mode, Imported,
};
use super::messages::{Problem, LEAGUE_RUNS};
use super::names;
use super::preview::{portrait, thumbnail};
use super::repair::start_when_ready;
use super::settings::{change_look, change_settings};
use super::state::SharedApp;
use super::update::prepare;
use super::view::page_state;
use crate::apply::state::{is_league_running, league_client, read_mods_in_game};
use crate::files::norm_path;
use crate::log;
use serde_json::{json, Value};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread;

pub(super) const INDEX_HTML: &str = include_str!("page/index.html");
const STYLE_CSS: &str = include_str!("page/style.css");
pub(super) const APP_JS: &str = include_str!("page/app.js");
const LOGO_PNG: &[u8] = include_bytes!("../../assets/magnolia.png");
/// Placeholder in `index.html` for the token of this launch.
pub(super) const TOKEN_PLACEHOLDER: &str = "__MAGNOLIA_TOKEN__";
/// The class of the page: `dark` or nothing.
pub(super) const THEME_PLACEHOLDER: &str = "__MAGNOLIA_THEME__";
/// The Discord invite opened by the header button.
pub(super) const DISCORD_URL: &str = "https://discord.gg/p28UYChFns";

/// A request that was refused: HTTP status and why.
pub(super) struct Refused(&'static str, String);

/// It can't be done as asked.
fn invalid(e: impl std::fmt::Display) -> Refused {
    Refused("400 Bad Request", format!("{e:#}"))
}

/// It can't be done now.
fn not_now(e: impl std::fmt::Display) -> Refused {
    Refused("409 Conflict", format!("{e:#}"))
}

pub(super) fn answer(app: &Arc<SharedApp>, request: &Request) -> Response {
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/") => {
            let theme = if app.settings.lock().unwrap().look.dark { "dark" } else { "" };
            let page = INDEX_HTML.replace(TOKEN_PLACEHOLDER, &app.token).replace(THEME_PLACEHOLDER, theme);
            Response::ok("text/html; charset=utf-8", page)
        }
        ("GET", "/style.css") => Response::ok("text/css; charset=utf-8", STYLE_CSS),
        ("GET", "/app.js") => Response::ok("text/javascript; charset=utf-8", APP_JS),
        ("GET", "/logo.png") => Response::ok("image/png", LOGO_PNG),
        ("GET", "/api/state") => Response::json(&page_state(app)),
        ("GET", path) => {
            let picture = if let Some(champion) = path.strip_prefix("/champion/") {
                portrait(app, champion).map(|bytes| ("image/jpeg", bytes))
            } else if let Some(id) = path.strip_prefix("/api/thumb/") {
                thumbnail(app, id)
            } else if let Some(id) = path.strip_prefix("/api/carousel/bg/") {
                carousel::read_effective_art(app, ArtKind::Background, id).map(|b| ("image/png", b))
            } else if let Some(id) = path.strip_prefix("/api/carousel/tile/") {
                carousel::read_effective_art(app, ArtKind::Tile, id).map(|b| ("image/png", b))
            } else {
                None
            };
            picture.map_or_else(Response::not_found, |(content_type, bytes)| Response::ok(content_type, bytes))
        }
        ("POST", path) => match post(app, path, &request.body) {
            Some(Ok(value)) => Response::json(&value),
            Some(Err(Refused(status, why))) => {
                log::warn(format!("{path}: {why}"));
                Response::error(status, why)
            }
            None => Response::not_found(),
        },
        _ => Response::not_found(),
    }
}

/// Do what the page asks for; most answers are its new state. `None`: there is no such request.
fn post(app: &Arc<SharedApp>, path: &str, body: &[u8]) -> Option<Result<Value, Refused>> {
    let with_body = |act: fn(&Arc<SharedApp>, &Value) -> Result<Value, Refused>| {
        serde_json::from_slice(body).map_err(|_| invalid("invalid json")).and_then(|v| act(app, &v))
    };
    Some(match path {
        "/api/toggle" => with_body(toggle),
        "/api/disable-all" => disable_all(app),
        "/api/mod" => with_body(edit),
        "/api/replace" => with_body(replace),
        "/api/delete" => with_body(delete),
        "/api/pick-mods" => {
            let paths: Vec<String> = pick_mod_files().iter().map(|p| p.to_string_lossy().into_owned()).collect();
            Ok(json!({ "paths": paths }))
        }
        "/api/import-paths" => with_body(import),
        "/api/patcher/start" => start_patcher(app),
        "/api/patcher/stop" => spawn_restore_job(app.clone()).map(|()| page_state(app)).map_err(not_now),
        "/api/catalog/refresh" => with_body(refresh_catalog),
        "/api/carousel/toggle" => with_body(toggle_carousel),
        "/api/carousel/pick-art" => {
            let path = pick_image_file().map(|p| p.to_string_lossy().into_owned());
            Ok(json!({ "path": path }))
        }
        "/api/carousel/art" => with_body(update_carousel_art),
        "/api/settings" => with_body(settings),
        "/api/look" => with_body(|app, body| {
            change_look(app, body);
            Ok(page_state(app))
        }),
        // Saved with the other settings, not before.
        "/api/browse-game-dir" => pick_game_folder()
            .map(|dir| json!({ "dir": dir }))
            .map_err(|e| Refused("500 Internal Server Error", format!("{e:#}"))),
        "/api/open-folder" => {
            let dir = app.mods_dir();
            let _ = std::fs::create_dir_all(&dir);
            explore("", &dir);
            Ok(json!({ "ok": true }))
        }
        "/api/open-log" => {
            note_last_match(app);
            explore("/select,", &log::path(&app.state_dir));
            Ok(json!({ "ok": true }))
        }
        "/api/update" => update(app),
        "/api/open-release" => {
            if let Some(release) = &*app.update.lock().unwrap() {
                explore("", Path::new(&release.page()));
            }
            Ok(json!({ "ok": true }))
        }
        "/api/open-discord" => {
            explore("", Path::new(DISCORD_URL));
            Ok(json!({ "ok": true }))
        }
        // An error of the page itself.
        "/api/page-error" => with_body(|_, body| {
            log::error(format!("page: {}", text(body, "text")));
            Ok(json!({ "ok": true }))
        }),
        _ => return None,
    })
}

/// Show `path` in the Explorer (`how` is `/select,` to mark a file in its folder), which can't open a path
/// that starts with `\\?\`.
fn explore(how: &str, path: &Path) {
    let path = path.to_string_lossy();
    let _ = Command::new("explorer").raw_arg(format!("{how}\"{}\"", path.trim_start_matches(r"\\?\"))).spawn();
}

fn text<'v>(body: &'v Value, key: &str) -> &'v str {
    body.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Refuse to change the mods in the game while League runs, before the library changes.
fn unless_league_runs(app: &SharedApp) -> Result<(), Refused> {
    let running = is_league_running();
    *app.league_cache.lock().unwrap() = (running, std::time::Instant::now());
    if running {
        return Err(not_now(LEAGUE_RUNS));
    }
    Ok(())
}

fn disable_all(app: &Arc<SharedApp>) -> Result<Value, Refused> {
    let active = *app.patcher_active.lock().unwrap();
    let carousel_mode = app.settings.lock().unwrap().champ_select_carousel;
    let has_applied_or_non_skin = {
        let pick = app.carousel_pick.lock().unwrap().is_some();
        let mods = app.mods.lock().unwrap();
        pick || mods.iter().any(|m| m.enabled && (!carousel_mode || m.category != "skin" || m.always_active))
    };
    if active && has_applied_or_non_skin {
        unless_league_runs(app)?;
    }
    *app.carousel_pick.lock().unwrap() = None;
    {
        let mut mods = app.mods.lock().unwrap();
        for m in mods.iter_mut() {
            m.enabled = false;
            m.always_active = false;
        }
        let _ = app.save_library(&mods);
    }
    if carousel_mode {
        carousel::refresh_index(app);
    }
    if active && has_applied_or_non_skin {
        trigger_reconcile(app.clone());
    }
    Ok(page_state(app))
}

fn toggle(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    let id = text(body, "id");
    let active = *app.patcher_active.lock().unwrap();
    let carousel_mode = app.settings.lock().unwrap().champ_select_carousel;
    let (is_skin, was_always) = app
        .mods
        .lock()
        .unwrap()
        .iter()
        .find(|m| m.id == id)
        .map(|m| (m.category == "skin", m.enabled && m.always_active))
        .unwrap_or((false, false));

    let (enabled, always_active) = match body.get("mode").and_then(Value::as_str) {
        Some("off") => (false, false),
        Some("carousel") => (true, false),
        Some("always") => (true, is_skin),
        _ => (body.get("enabled").and_then(Value::as_bool).unwrap_or(false), false),
    };
    let was_picked = app.carousel_pick.lock().unwrap().as_ref().is_some_and(|p| p.mod_id == id);

    // In Champ Select mode, switching a skin between `off` and `carousel` only updates the
    // in-client carousel (no WAD write). Promoting/demoting `always` or turning off the currently
    // picked skin DOES change what's in the game, so it reconciles normally.
    let needs_reconcile =
        if carousel_mode && is_skin { was_always != always_active || (!enabled && was_picked) } else { true };
    if active && needs_reconcile {
        unless_league_runs(app)?;
    }
    if carousel_mode && is_skin && !enabled && was_picked {
        *app.carousel_pick.lock().unwrap() = None;
    }
    let turned_on = {
        let mut mods = app.mods.lock().unwrap();
        set_mod_mode(&mut mods, id, enabled, always_active);
        let _ = app.save_library(&mods);
        mods.iter().find(|m| m.id == id && enabled).cloned()
    };
    // Asked for again: looked at again.
    if let Some(m) = turned_on {
        app.forget_refusal(&m);
    }
    if carousel_mode && is_skin {
        carousel::refresh_index(app);
        if enabled {
            carousel::warm_async(app.clone());
        }
    }
    if active && needs_reconcile {
        trigger_reconcile(app.clone());
    }
    Ok(page_state(app))
}

fn edit(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    edit_mod(app, body).map_err(invalid)?;
    names::warm(app);
    // The game shows the name of a skin that is in it.
    let path = app.mods.lock().unwrap().iter().find(|m| m.id == text(body, "id")).map(|m| norm_path(&m.mod_path));
    let in_game = || read_mods_in_game(&app.state_dir).iter().any(|m| Some(norm_path(&m.mod_path)) == path);
    if *app.patcher_active.lock().unwrap() && in_game() && !is_league_running() {
        trigger_reconcile(app.clone());
    }
    if app.settings.lock().unwrap().champ_select_carousel {
        carousel::refresh_index(app);
        carousel::warm_async(app.clone());
    }
    Ok(page_state(app))
}

fn replace(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    let old_id = text(body, "old");
    let new_id = text(body, "new");
    let mut picked_replaced = false;
    {
        let mut pick = app.carousel_pick.lock().unwrap();
        if let Some(p) = pick.as_mut() {
            if p.mod_id == old_id {
                p.mod_id = new_id.to_string();
                picked_replaced = true;
            }
        }
    }
    if replace_mod(app, old_id, new_id).map_err(invalid)? || (picked_replaced && *app.patcher_active.lock().unwrap()) {
        trigger_reconcile(app.clone());
    }
    if app.settings.lock().unwrap().champ_select_carousel {
        carousel::refresh_index(app);
        carousel::warm_async(app.clone());
    }
    Ok(page_state(app))
}

fn delete(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    let id = text(body, "id");
    let was_picked = app.carousel_pick.lock().unwrap().as_ref().is_some_and(|p| p.mod_id == id);
    let resync = *app.patcher_active.lock().unwrap()
        && (was_picked || app.mods.lock().unwrap().iter().any(|m| m.id == id && m.enabled));
    if resync {
        unless_league_runs(app)?;
    }
    if was_picked {
        *app.carousel_pick.lock().unwrap() = None;
    }
    {
        let mut mods = app.mods.lock().unwrap();
        if delete_mod(app, &mut mods, id) {
            let _ = app.save_library(&mods);
        }
    }
    if app.settings.lock().unwrap().champ_select_carousel {
        carousel::refresh_index(app);
    }
    if resync {
        trigger_reconcile(app.clone());
    }
    Ok(page_state(app))
}

/// The files among `paths`, and the mods in the folders among them. What is wrong with a folder goes to
/// `problems`.
fn chosen_files(paths: impl Iterator<Item = PathBuf>, problems: &mut Vec<Problem>) -> Vec<PathBuf> {
    let name = |dir: &Path| dir.file_name().unwrap_or(dir.as_os_str()).to_string_lossy().into_owned();
    let mut files = Vec::new();
    for path in paths {
        if !path.is_dir() {
            files.push(path);
            continue;
        }
        let (found, unread) = mod_files(&path);
        if found.is_empty() && unread.is_empty() {
            problems
                .push(Problem::plain(format!("The folder {} has no .fantome or .modpkg files in it.", name(&path))));
        }
        files.extend(found);
        for (dir, e) in unread {
            let text = format!("The folder {} could not be opened. The mods in it were not imported.", name(&dir));
            let problem = Problem::new(text, &e.into());
            log::warn(&problem);
            problems.push(problem);
        }
    }
    files
}

/// Import the mod files and folders the user chose; the answer also says what became of each.
pub(super) fn import(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    let paths = body.get("paths").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
    let (mut new, mut already, mut problems) = (Vec::new(), Vec::new(), Vec::new());
    for path in chosen_files(paths.map(PathBuf::from), &mut problems) {
        match import_mod(app, &path) {
            Ok(Imported::New(m)) => {
                log::info(format!(
                    "imported {} {} ({})",
                    m.name,
                    m.version,
                    m.champion.as_deref().unwrap_or(&m.category)
                ));
                let earlier = earlier_version(&app.mods.lock().unwrap(), &m).map(|o| o.id.clone());
                new.push(json!({ "id": m.id, "earlier": earlier }));
            }
            Ok(Imported::Already(m)) => already.push(m.name),
            Err(e) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let text = format!("{name} could not be imported. It isn't a mod file Magnolia can read.");
                let problem = Problem::new(text, &e);
                log::warn(&problem);
                problems.push(problem);
            }
        }
    }
    if !new.is_empty() {
        check_library(app);
        if app.settings.lock().unwrap().champ_select_carousel {
            carousel::refresh_index(app);
            carousel::warm_async(app.clone());
        }
    }
    let mut state = page_state(app);
    state["imported"] = json!({ "new": new, "already": already, "problems": problems });
    Ok(state)
}

fn refresh_catalog(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    let deep = body.get("deep").and_then(Value::as_bool).unwrap_or(false);
    spawn_catalog_refresh(app.clone(), deep, "asked for in the settings").map_err(not_now)?;
    Ok(page_state(app))
}

/// The page closes the window next, which runs the setup.
fn update(app: &Arc<SharedApp>) -> Result<Value, Refused> {
    unless_league_runs(app)?;
    prepare(app).map_err(not_now)?;
    Ok(page_state(app))
}

fn settings(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    change_settings(app, body).map_err(invalid)?;
    // Another install or locale may need another container check.
    let checked = app.clone();
    thread::spawn(move || check_catalog(checked));
    Ok(page_state(app))
}

fn start_patcher(app: &Arc<SharedApp>) -> Result<Value, Refused> {
    if app.settings.lock().unwrap().champ_select_carousel && !carousel::is_registered(app) {
        // The other mods do not need it, and the button for it says that it is not on.
        if let Err(e) = carousel::activate(app) {
            log::warn(format!("no custom skins in champion select: {e:#}"));
        }
    }
    spawn_apply_job(app.clone()).map(|()| page_state(app)).map_err(not_now)
}

/// Offer the skins in champion select, or no longer.
fn toggle_carousel(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    let on = body.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    // What is in the game changes with it.
    if *app.patcher_active.lock().unwrap() {
        unless_league_runs(app)?;
    }
    if on {
        carousel::activate(app).map_err(not_now)?;
    } else {
        carousel::deactivate(app, true).map_err(not_now)?;
        carousel::hook::take_out(app.clone());
    }
    set_champ_select(app, on).map_err(invalid)?;
    carousel::refresh_index(app);
    let patcher_on = *app.patcher_active.lock().unwrap();
    if patcher_on {
        trigger_reconcile(app.clone());
    } else if on {
        // What is always on does not wait for a pick.
        start_when_ready(app, league_client(), is_league_running());
    }
    Ok(page_state(app))
}

/// Note that champion select offers the skins, or no longer, with what that means for their switches.
pub(super) fn set_champ_select(app: &SharedApp, on: bool) -> anyhow::Result<()> {
    {
        let mut settings = app.settings.lock().unwrap();
        if settings.champ_select_carousel == on {
            return Ok(());
        }
        settings.champ_select_carousel = on;
        app.save_settings(&settings)?;
    }
    let mut mods = app.mods.lock().unwrap();
    if on {
        enter_champ_select(&mut mods);
    } else {
        leave_champ_select(&mut mods);
    }
    app.save_library(&mods)
}

fn update_carousel_art(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    let id = text(body, "id");
    let kind = match text(body, "kind") {
        "bg" => ArtKind::Background,
        "tile" => ArtKind::Tile,
        _ => return Err(invalid("art kind must be 'bg' or 'tile'")),
    };
    if !app.mods.lock().unwrap().iter().any(|m| m.id == id) {
        return Err(invalid("unknown mod id"));
    }
    if body.get("reset").and_then(Value::as_bool).unwrap_or(false) {
        carousel::reset_custom_art(app, id, kind);
        carousel::warm_async(app.clone());
    } else {
        let path = text(body, "path");
        if path.is_empty() {
            return Err(invalid("no image path provided"));
        }
        let bytes = std::fs::read(path).map_err(|e| invalid(format!("could not read image: {e}")))?;
        carousel::save_custom_art(app, id, kind, &bytes).map_err(invalid)?;
    }
    Ok(page_state(app))
}
