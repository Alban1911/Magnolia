//! What the champion select asks (`crates/client-hook/plugin/src/types.ts`), and what it is answered.

use super::ahead::get_ready;
use super::index::index_version;
use super::CarouselPick;
use crate::apply::state::{is_league_running, read_mods_in_game};
use crate::files::norm_path;
use crate::log;
use crate::ui::jobs::reconcile_now;
use crate::ui::state::SharedApp;
use crate::ui::sync::has_old_pick;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum Event {
    /// The player picked a custom skin.
    Select {
        mod_id: String,
        champion_id: i64,
        game_id: i64,
    },
    /// No custom skin.
    Clear,
    /// The champion the player has or looks at, 0 for none.
    Champion {
        champion_id: i64,
    },
    Status,
}

pub(super) fn answer(app: &Arc<SharedApp>, question: &[u8]) -> Vec<u8> {
    let answer = match serde_json::from_slice(question) {
        Ok(Event::Select { mod_id, champion_id, game_id }) => {
            done(select(app, CarouselPick { mod_id, champion_id, game_id }))
        }
        Ok(Event::Clear) => done(clear(app)),
        Ok(Event::Champion { champion_id }) => {
            get_ready(app, champion_id);
            done(Ok(()))
        }
        Ok(Event::Status) => status(app),
        Err(e) => {
            log::warn(format!("the champion select asked something unknown: {e}"));
            done(Err("This version of Magnolia does not know that."))
        }
    };
    answer.to_string().into_bytes()
}

fn done(result: Result<(), &str>) -> Value {
    match result {
        Ok(()) => json!({ "ok": true }),
        Err(why) => json!({ "ok": false, "error": why }),
    }
}

const PLAYING: &str = "A match is running: nothing can be changed now.";

fn select(app: &Arc<SharedApp>, pick: CarouselPick) -> Result<(), &'static str> {
    let offered = app.mods.lock().unwrap().iter().find(|m| m.id == pick.mod_id && m.category == "skin").cloned();
    let skin = offered.filter(|m| m.enabled).ok_or("This skin is turned off in Magnolia.")?;
    if app.refused.lock().unwrap().contains_key(&skin.id) {
        return Err("This skin can't be installed. Magnolia says why.");
    }
    if is_league_running() {
        return Err(PLAYING);
    }
    if *app.closing.lock().unwrap() {
        return Err("Magnolia is closing.");
    }
    let same_skin = {
        let mut picked = app.carousel_pick.lock().unwrap();
        let before = picked.replace(pick);
        before.is_some_and(|b| b.mod_id == skin.id)
    };
    let was_on = std::mem::replace(&mut *app.patcher_active.lock().unwrap(), true);
    if !same_skin || !was_on {
        log::info(format!("picked in champion select: {}", skin.name));
        reconcile_now(app.clone());
    }
    Ok(())
}

fn clear(app: &Arc<SharedApp>) -> Result<(), &'static str> {
    if app.carousel_pick.lock().unwrap().is_none() && !has_old_pick(app) {
        return Ok(());
    }
    // It stays in the game for as long: asked for again after the match.
    if is_league_running() {
        return Err(PLAYING);
    }
    *app.carousel_pick.lock().unwrap() = None;
    if *app.patcher_active.lock().unwrap() {
        log::info("no custom skin in champion select any more");
        reconcile_now(app.clone());
    }
    Ok(())
}

fn status(app: &SharedApp) -> Value {
    app.ahead.hear();
    let busy = app.job.lock().unwrap().running || *app.sync_pending.lock().unwrap();
    let pick = app.carousel_pick.lock().unwrap().clone();
    let pick = pick.filter(|p| busy || is_in_game(app, &p.mod_id));
    json!({
        "ok": true,
        "version": index_version(app),
        "busy": busy,
        "ready": app.ahead.skins(),
        "pick": pick.map(|p| json!({ "modId": p.mod_id, "gameId": p.game_id })),
    })
}

/// Whether the mod `id` is in the game, or goes in again by itself (`ui::repair`).
fn is_in_game(app: &SharedApp, id: &str) -> bool {
    let path = app.mods.lock().unwrap().iter().find(|m| m.id == id).map(|m| norm_path(&m.mod_path));
    app.missing.lock().unwrap().is_some()
        || path.is_some_and(|path| read_mods_in_game(&app.state_dir).iter().any(|m| norm_path(&m.mod_path) == path))
}
