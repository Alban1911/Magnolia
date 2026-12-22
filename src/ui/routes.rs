//! What each request of the page does.

use super::checks::check_library;
use super::containers::{check_catalog, spawn_catalog_refresh};
use super::dialogs::{pick_game_folder, pick_mod_files};
use super::http::{Request, Response};
use super::jobs::{spawn_apply_job, spawn_restore_job, trigger_reconcile};
use super::library::{delete_mod, earlier_version, edit_mod, import_mod, replace_mod, turn_on, Imported};
use super::messages::{Problem, LEAGUE_RUNS};
use super::preview::thumbnail;
use super::settings::change_settings;
use super::state::SharedApp;
use super::view::page_state;
use crate::apply::state::is_league_running;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::thread;

pub(super) const INDEX_HTML: &str = include_str!("page/index.html");
const STYLE_CSS: &str = include_str!("page/style.css");
pub(super) const APP_JS: &str = include_str!("page/app.js");
const LOGO_PNG: &[u8] = include_bytes!("../../assets/magnolia.png");
/// Placeholder in `index.html` for the token of this launch.
pub(super) const TOKEN_PLACEHOLDER: &str = "__MAGNOLIA_TOKEN__";

/// A request that was refused: HTTP status and why.
struct Refused(&'static str, String);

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
        ("GET", "/") => Response::ok("text/html; charset=utf-8", INDEX_HTML.replace(TOKEN_PLACEHOLDER, &app.token)),
        ("GET", "/style.css") => Response::ok("text/css; charset=utf-8", STYLE_CSS),
        ("GET", "/app.js") => Response::ok("text/javascript; charset=utf-8", APP_JS),
        ("GET", "/logo.png") => Response::ok("image/png", LOGO_PNG),
        ("GET", "/api/state") => Response::json(&page_state(app)),
        ("GET", path) => match path.strip_prefix("/api/thumb/").and_then(|id| thumbnail(app, id)) {
            Some((content_type, bytes)) => Response::ok(content_type, bytes),
            None => Response::not_found(),
        },
        ("POST", path) => match post(app, path, &request.body) {
            Some(Ok(value)) => Response::json(&value),
            Some(Err(Refused(status, why))) => Response::error(status, why),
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
        "/api/patcher/start" => spawn_apply_job(app.clone()).map(|()| page_state(app)).map_err(not_now),
        "/api/patcher/stop" => spawn_restore_job(app.clone()).map(|()| page_state(app)).map_err(not_now),
        "/api/catalog/refresh" => with_body(refresh_catalog),
        "/api/settings" => with_body(settings),
        // Saved with the other settings, not before.
        "/api/browse-game-dir" => pick_game_folder()
            .map(|dir| json!({ "dir": dir }))
            .map_err(|e| Refused("500 Internal Server Error", format!("{e:#}"))),
        "/api/open-folder" => {
            let dir = app.mods_dir();
            let _ = std::fs::create_dir_all(&dir);
            let _ = Command::new("explorer").arg(&dir).spawn();
            Ok(json!({ "ok": true }))
        }
        _ => return None,
    })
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
    if active {
        unless_league_runs(app)?;
    }
    {
        let mut mods = app.mods.lock().unwrap();
        for m in mods.iter_mut() {
            m.enabled = false;
        }
        let _ = app.save_library(&mods);
    }
    if active {
        trigger_reconcile(app.clone());
    }
    Ok(page_state(app))
}

fn toggle(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    let id = text(body, "id");
    let enabled = body.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let active = *app.patcher_active.lock().unwrap();
    if active {
        unless_league_runs(app)?;
    }
    let turned_on = {
        let mut mods = app.mods.lock().unwrap();
        turn_on(&mut mods, id, enabled);
        let _ = app.save_library(&mods);
        mods.iter().find(|m| m.id == id && enabled).cloned()
    };
    // Asked for again: looked at again.
    if let Some(m) = turned_on {
        app.forget_refusal(&m);
    }
    if active {
        trigger_reconcile(app.clone());
    }
    Ok(page_state(app))
}

fn edit(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    if edit_mod(app, body).map_err(invalid)? {
        trigger_reconcile(app.clone());
    } else if body.get("skin_id").is_some() {
        check_library(app);
    }
    Ok(page_state(app))
}

fn replace(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    if replace_mod(app, text(body, "old"), text(body, "new")).map_err(invalid)? {
        trigger_reconcile(app.clone());
    }
    Ok(page_state(app))
}

fn delete(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    let id = text(body, "id");
    let resync =
        *app.patcher_active.lock().unwrap() && app.mods.lock().unwrap().iter().any(|m| m.id == id && m.enabled);
    if resync {
        unless_league_runs(app)?;
    }
    {
        let mut mods = app.mods.lock().unwrap();
        if delete_mod(app, &mut mods, id) {
            let _ = app.save_library(&mods);
        }
    }
    if resync {
        trigger_reconcile(app.clone());
    }
    Ok(page_state(app))
}

/// Import mod files the user chose; the answer also says what became of each.
fn import(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    let paths = body.get("paths").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
    let (mut new, mut already, mut problems) = (Vec::new(), Vec::new(), Vec::new());
    for path in paths.map(PathBuf::from) {
        match import_mod(app, &path) {
            Ok(Imported::New(m)) => {
                let earlier = earlier_version(&app.mods.lock().unwrap(), &m).map(|o| o.id.clone());
                new.push(json!({ "id": m.id, "earlier": earlier }));
            }
            Ok(Imported::Already(m)) => already.push(m.name),
            Err(e) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                problems.push(Problem::new(
                    format!("{name} could not be imported. It isn't a mod file Magnolia can read."),
                    &e,
                ));
            }
        }
    }
    if !new.is_empty() {
        check_library(app);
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

fn settings(app: &Arc<SharedApp>, body: &Value) -> Result<Value, Refused> {
    change_settings(app, body).map_err(invalid)?;
    // Another install or locale may need another container check.
    let checked = app.clone();
    thread::spawn(move || check_catalog(checked));
    Ok(page_state(app))
}
