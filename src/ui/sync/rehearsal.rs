//! The slow part of a sync, done before it is asked for: what is written when a skin is picked in champion select
//! is made while the player still looks at the skins, and kept in memory. No game file changes.

use super::{game_patch_notice, turned_on, Game, Report, Stop, Sync, Want};
use crate::apply::state::{
    build_ahead, is_league_running, load_state, lost_files, not_built, pristine_index, read_active_mods,
    read_applied_records, state_problem, stock_index, AppliedRecord,
};
use crate::files::norm_path;
use crate::game::index::GameIndex;
use crate::log;
use crate::planning::stack_solver::env::StackEnv;
use crate::planning::stack_solver::open::PlannedMod;
use crate::planning::stack_solver::{ModDescriptor, StackSolution};
use crate::ui::carousel::CarouselPick;
use crate::ui::checks::check_alone;
use crate::ui::library::LibraryMod;
use crate::ui::settings::{is_game_folder, UiSettings};
use crate::ui::state::SharedApp;
use anyhow::{bail, Result};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

/// A stack that only has to be written.
pub(in crate::ui) struct Ready {
    /// The skin that is picked with it.
    pub(in crate::ui) id: String,
    /// What it was made for ([`made_for`]).
    of: String,
    /// The mods it goes next to (normalized paths), and how they are in the game. None: to stock files.
    beside: HashMap<String, AppliedRecord>,
    solution: StackSolution,
    planned: Vec<PlannedMod<'static>>,
    /// See `Report::notices`.
    notices: Vec<String>,
    /// How much memory its files take.
    pub(in crate::ui) size: usize,
    /// The mounts that hold a container of the mods in `beside`.
    shared: HashSet<String>,
    /// How often it was written.
    #[cfg(test)]
    pub(in crate::ui) written: std::sync::atomic::AtomicUsize,
}

impl Ready {
    /// Whether containers of it are not built: writing it takes them away.
    pub(in crate::ui) fn is_bare(&self) -> bool {
        self.planned.iter().any(|m| !not_built(m, &self.shared).is_empty())
    }

    /// Build them.
    pub(in crate::ui) fn build(&self, app: &SharedApp) -> Result<()> {
        let catalog = app.catalog();
        self.planned.iter().try_for_each(|m| build_ahead(m, &catalog, &app.state_dir, &self.shared))
    }

    /// How much room its containers take on disk.
    pub(in crate::ui) fn on_disk(&self) -> u64 {
        self.planned.iter().map(|m| m.shelf.size()).sum()
    }
}

/// Everything that decides what the mods `on` come to, but the mods in the game.
fn made_for(app: &SharedApp, index: &GameIndex, settings: &UiSettings, on: &[LibraryMod]) -> String {
    let mut of = format!(
        "{}|{}|{}|{}",
        app.conditions_env_key(index),
        settings.game_dir,
        settings.locale,
        settings.allow_reduced_textures
    );
    for m in on {
        let d = ModDescriptor { mod_path: PathBuf::from(&m.mod_path), ..ModDescriptor::default() };
        of.push_str(&format!("|{}|{}|{}|{}|{}", m.id, m.mod_path, d.content_id(), m.enabled_at, m.added_at));
    }
    of
}

/// Make ready what goes into the game when the skin `id` is picked now. `None`: nothing can be done ahead, or `stop`
/// says so.
pub(in crate::ui) fn rehearse(app: &SharedApp, id: &str, stop: &dyn Fn() -> bool) -> Result<Option<Ready>> {
    let _files = app.files.lock().unwrap_or_else(|p| p.into_inner());
    let settings = app.settings.lock().unwrap().clone();
    let game_dir = PathBuf::from(&settings.game_dir);
    if stop() || is_league_running() || !is_game_folder(&game_dir) || state_problem(&app.state_dir).is_some() {
        return Ok(None);
    }
    let index = pristine_index(&game_dir, &app.state_dir)?;
    // The mods that are there have to be put in again first.
    if game_patch_notice(&app.state_dir, index.fingerprint()).is_some() || lost_files(&app.state_dir) > 0 {
        return Ok(None);
    }
    let catalog = app.catalog();
    let pick = CarouselPick { mod_id: id.to_string(), ..CarouselPick::default() };
    let on = turned_on(app, settings.champ_select_carousel, Some(&pick));
    let Some(skin) = on.iter().find(|m| m.id == id) else { return Ok(None) };
    app.checking.lock().unwrap().now = skin.name.clone();
    let env = StackEnv::new(&index, &catalog, &settings.locale).keeping_open();
    let game = Game { app, settings: &settings, game_dir: &game_dir, catalog: &catalog };
    let sync = Sync { game, env, before: HashSet::new(), quiet: true };
    let mut mods: Vec<Want> = Vec::new();
    for m in &on {
        mods.push(Want { m: m.clone(), under: Vec::new(), c: check_alone(app, m, &settings, &sync.env, false)? });
        if stop() {
            return Ok(None);
        }
    }
    let (stack, notices) = sync.settle(&mods);
    let stack = sync.named(&stack);
    let now = sync.compare(&stack);
    // Next to mods that stay, what is in the game now is what counts: not while others are still to go, or when
    // those that stay are to be planned again for a better quality.
    let in_between = !now.gone.is_empty() || !settings.allow_reduced_textures && now.steps.iter().any(|s| s.1 > 0);
    if now.add.is_empty() || !now.stay.is_empty() && in_between {
        return Ok(None);
    }
    let make = |solution: StackSolution, planned: &[PlannedMod]| {
        if stop() {
            bail!("not needed any more");
        }
        let made = planned.iter().map(PlannedMod::made).collect::<Result<Vec<_>>>()?;
        let size = made.iter().map(|m| m.1).sum();
        Ok((solution, made.into_iter().map(|m| m.0).collect(), size))
    };
    let mut beside = read_applied_records(&app.state_dir);
    beside.retain(|path, _| now.stay.iter().any(|w| norm_path(&w.m.mod_path) == *path));
    let (solution, planned, size) = match now.stay.is_empty() {
        false => sync.add(&now.add, |_, solution, planned| make(solution, planned))?,
        true => sync.plan_all(&stack, make).map_err(|stop| match stop {
            Stop::Failed(e) => e,
            Stop::Refused(refusal) => refusal.error,
        })?,
    };
    let shared = match beside.is_empty() {
        true => HashSet::new(),
        false => load_state(&app.state_dir)?.map(|st| st.used_mounts_lower()).unwrap_or_default(),
    };
    let of = made_for(app, &index, &settings, &on);
    Ok(Some(Ready {
        id: id.to_string(),
        of,
        beside,
        solution,
        planned,
        notices,
        size,
        shared,
        #[cfg(test)]
        written: Default::default(),
    }))
}

impl Game<'_> {
    /// Put the mods `on` into the game as they were made ready, if they were. `false`: they have to be planned.
    /// `index`: the install without any mod.
    pub(super) fn put_in_ready(&self, index: &GameIndex, on: &[LibraryMod], report: &mut Report) -> bool {
        let of = made_for(self.app, index, self.settings, on);
        let Some(ready) = self.app.ahead.find(|r| r.of == of) else { return false };
        let start = Instant::now();
        match self.put_in(&ready, index, report) {
            Ok(done) => {
                if done {
                    log::info(format!("it was ready: written in {:.2} s", start.elapsed().as_secs_f64()));
                }
                done
            }
            Err(e) => {
                log::info(format!("what was made ready can't be used ({e:#}): planning again"));
                false
            }
        }
    }

    fn put_in(&self, ready: &Ready, index: &GameIndex, report: &mut Report) -> Result<bool> {
        let state_dir = &self.app.state_dir;
        let records = read_applied_records(state_dir);
        if ready.beside.iter().any(|(path, was)| records.get(path) != Some(was)) {
            return Ok(false);
        }
        let mut gone = read_active_mods(state_dir);
        gone.retain(|a| !ready.beside.contains_key(&norm_path(&a.mod_path)));
        // One of them is there already: it may stay.
        let goes_in = |path: &str| ready.solution.plans.iter().any(|p| norm_path(&p.mod_path) == norm_path(path));
        if gone.iter().any(|a| goes_in(&a.mod_path)) {
            return Ok(false);
        }
        let failed = if ready.beside.is_empty() {
            self.restore(report)?;
            self.write(index, &ready.solution, &ready.planned)?
        } else {
            if !self.remove(&gone, report)? {
                return Ok(false);
            }
            self.write(&stock_index(self.game_dir, state_dir)?, &ready.solution, &ready.planned)?
        };
        if failed.is_empty() {
            #[cfg(test)]
            ready.written.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            report.notices.extend(ready.notices.iter().cloned());
        }
        Ok(failed.is_empty())
    }
}
