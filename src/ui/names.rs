//! The names of the skins that are in the game, on its loading screen: which, and the table they go in, made in the
//! background.

use super::jobs::trigger_reconcile;
use super::library::LibraryMod;
use super::state::SharedApp;
use crate::apply::names::{shown_key, table_slot, NameTable};
use crate::apply::state::{
    hide_names, is_league_running, pristine_index, read_applied_records, read_mods_in_game, show_names, shown_names,
    StockSlotPatch,
};
use crate::files::norm_path;
use crate::game::index::GameIndex;
use crate::game::livecheck::client_locale;
use crate::log;
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

/// The table names are written in, once it is made.
#[derive(Default)]
pub(super) struct Names(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    table: Option<Arc<NameTable>>,
    /// The saved one was looked for.
    loaded: bool,
    /// A thread makes one.
    making: bool,
}

/// The champion and the skins `m` is for, when it is a skin. Its name says nothing about a skin when it changes more
/// champions.
fn skins_of(m: &LibraryMod) -> Option<(String, &[u32])> {
    let champion = m.champion.as_ref().filter(|_| m.category == "skin" && m.pack == Some(false))?;
    Some((champion.to_lowercase(), &m.skin_ids))
}

/// The champion whose base skin `m` changes.
pub(super) fn base_skin_of(m: &LibraryMod) -> Option<String> {
    skins_of(m).filter(|(_, skins)| skins.contains(&0)).map(|(champion, _)| champion)
}

fn saved_at(app: &SharedApp) -> PathBuf {
    app.state_dir.join("names.table")
}

/// The table as far as it is made: it may lack the skins that were added last. `None`: not yet, or it can't be.
pub(super) fn ready(app: &SharedApp, index: &GameIndex) -> Option<Arc<NameTable>> {
    let (_, slot) = table_slot(index, &locale(app, index)).ok()?;
    let mut inner = app.names.0.lock().unwrap();
    if !std::mem::replace(&mut inner.loaded, true) && inner.table.is_none() {
        inner.table = NameTable::load(&saved_at(app)).ok().map(Arc::new);
    }
    inner.table.clone().filter(|t| t.is_for(&slot, &BTreeSet::new()))
}

fn locale(app: &SharedApp, index: &GameIndex) -> String {
    client_locale(index, &app.settings.lock().unwrap().locale)
}

/// Make the table in the background, if there is none for the skins of the library.
pub(super) fn warm(app: &Arc<SharedApp>) {
    if std::mem::replace(&mut app.names.0.lock().unwrap().making, true) {
        return;
    }
    let app = app.clone();
    thread::spawn(move || {
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| make(&app)));
        app.names.0.lock().unwrap_or_else(|p| p.into_inner()).making = false;
        match made {
            // What is in the game gets its name.
            Ok(Ok(true)) if *app.patcher_active.lock().unwrap() && !is_league_running() => trigger_reconcile(app),
            Ok(Ok(_)) => {}
            Ok(Err(e)) => log::info(format!("the loading screen keeps the game's names: {e:#}")),
            Err(_) => log::error("making the names for the loading screen crashed"),
        }
    });
}

/// Make the table until it has room for every skin of the library. Whether there is a new one.
pub(super) fn make(app: &SharedApp) -> Result<bool> {
    let mut made = false;
    loop {
        let skins: BTreeSet<(String, u32)> = {
            let mods = app.mods.lock().unwrap();
            mods.iter().filter_map(skins_of).flat_map(|(c, skins)| skins.iter().map(move |n| (c.clone(), *n))).collect()
        };
        // It takes a whole processor core: not while someone plays.
        if skins.is_empty() || is_league_running() {
            return Ok(made);
        }
        let (slot, stock) = {
            // Only to read it: a sync does not wait for the rest.
            let _files = app.files.lock().unwrap_or_else(|p| p.into_inner());
            let game_dir = app.settings.lock().unwrap().game_dir.clone();
            let index = pristine_index(Path::new(&game_dir), &app.state_dir)?;
            let (rel, slot) = table_slot(&index, &locale(app, &index))?;
            if ready(app, &index).is_some_and(|t| t.is_for(&slot, &skins)) {
                return Ok(made);
            }
            (slot, index.read_entry(&rel, &slot)?)
        };
        let start = Instant::now();
        let table = NameTable::make(&slot, &stock, &skins)?;
        log::info(format!("the names for the loading screen are ready: {:.1} s", start.elapsed().as_secs_f64()));
        if let Err(e) = table.save(&saved_at(app)) {
            log::warn(format!("the names for the loading screen could not be saved: {e:#}"));
        }
        app.names.0.lock().unwrap().table = Some(Arc::new(table));
        made = true;
    }
}

/// The names of the skins that are in the game, by key: of two for one skin, that of the mod turned on last.
fn names_in_game(app: &SharedApp) -> BTreeMap<String, String> {
    let there: BTreeSet<String> = read_mods_in_game(&app.state_dir).iter().map(|m| norm_path(&m.mod_path)).collect();
    let mut mods = app.mods.lock().unwrap().clone();
    mods.retain(|m| there.contains(&norm_path(&m.mod_path)));
    mods.sort_by_key(|m| (m.enabled_at, m.added_at));
    let mut names = BTreeMap::new();
    for m in &mods {
        let Some((champion, skins)) = skins_of(m) else { continue };
        names.extend(skins.iter().filter(|n| **n != 0).map(|n| (shown_key(&champion, *n), m.name.clone())));
    }
    // The base skin has the name of the champion, which the chat shows too: only where that was taken care of.
    for (path, record) in read_applied_records(&app.state_dir) {
        let Some(champion) = record.named else { continue };
        let mut of_it = std::iter::once(path).chain(record.under.iter().map(|p| norm_path(&p.to_string_lossy())));
        let named = of_it.find_map(|path| {
            mods.iter().find(|m| norm_path(&m.mod_path) == path && base_skin_of(m).as_ref() == Some(&champion))
        });
        if let Some(m) = named {
            names.insert(shown_key(&champion, 0), m.name.clone());
        }
    }
    names
}

/// Show the names of the skins that are in the game now. `index`: the install without any mod.
pub(super) fn show(app: &SharedApp, index: &GameIndex) -> Result<()> {
    let mut names = names_in_game(app);
    if names == shown_names(&app.state_dir) {
        return Ok(());
    }
    if names.is_empty() {
        return hide_names(&app.state_dir);
    }
    // It comes back to this once the table is made.
    let Some(table) = ready(app, index) else { return Ok(()) };
    names.retain(|key, _| table.has(key));
    if names == shown_names(&app.state_dir) {
        return Ok(());
    }
    if names.is_empty() {
        return hide_names(&app.state_dir);
    }
    let (rel, slot) = table_slot(index, &locale(app, index))?;
    let bytes = table.with(&slot, &names)?;
    show_names(&app.state_dir, names, StockSlotPatch::new(&rel, &slot, bytes, "names of skins".into()))
}
