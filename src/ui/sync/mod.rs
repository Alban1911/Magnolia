//! One sync: the game holds exactly the mods that are turned on.
//!
//! Everything is decided on the install as it is without any mod (`apply::state::pristine_index`),
//! before a single file changes:
//!
//! 1. each mod alone: one that can't be installed is left out;
//! 2. the mods together ([`together`]): two that change different things about the same files are
//!    installed as one mod; of two that change the same thing, the one turned on last stays;
//! 3. the mods that are in the game already stay where they are and the new ones go next to them; when
//!    that does not work, the whole stack is planned again and applied from the stock files. What has no
//!    room is left out, the newest first.
//!
//! A mod that was left out is turned off, with the reason; the others are in the game.

use super::checks::{check_alone, checking, max_reduction};
use super::library::LibraryMod;
use super::messages::{cannot_install, does_not_fit, Plain, Problem, LEAGUE_RUNS};
use super::repair::Missing;
use super::settings::{is_game_folder, UiSettings};
use super::state::SharedApp;
use crate::apply::state::{
    applied_to_other_game_dir, game_patch_notice, is_league_running, load_state, lost_files, pristine_index,
    read_active_mod_mounts, read_active_mods, read_applied_records, read_mods_in_game, remove_mod, restore_all,
    state_problem, stock_index, AppliedModEntry, Applier,
};
use crate::catalog::Catalog;
use crate::files::norm_path;
use crate::game::index::GameIndex;
use crate::game::livecheck;
use crate::log;
use crate::planning::stack_solver::env::StackEnv;
use crate::planning::stack_solver::open::PlannedMod;
use crate::planning::stack_solver::pool::is_size_refusal;
use crate::planning::stack_solver::reduce::{solve_least_reduced, Refusal, HARDLY_SEEN};
use crate::planning::stack_solver::{
    check_sizes, solve_and, solve_on_top, ModConditions, ModDescriptor, StackSolution,
};
use anyhow::{bail, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

mod together;
mod written;

use together::Want;
use written::{added, record_notes};

/// How many quality-reduction steps lower a mod must have room at to plan all the mods again when others
/// were turned off: that takes a while.
const WORTH_PLANNING: u8 = HARDLY_SEEN + 1;

/// What a sync has to tell the user.
#[derive(Debug, Default)]
pub(super) struct Report {
    pub(super) problems: Vec<Problem>,
    /// What it decided by itself.
    pub(super) notices: Vec<String>,
    /// System-wide notes (skipped restores, a catalog checked for another patch).
    pub(super) warnings: Vec<String>,
}

/// A mod that could not be written: `(library id, why)`.
type Failed = (String, anyhow::Error);

/// Why a stack is not in the game.
enum Stop {
    /// Some of its mods can't be. Nothing was changed but the mods that were to go anyway.
    Refused(Refusal),
    /// The game's files can't be changed.
    Failed(anyhow::Error),
}

struct Sync<'a> {
    app: &'a SharedApp,
    settings: &'a UiSettings,
    game_dir: &'a Path,
    catalog: &'a Catalog,
    /// The install without any mod.
    env: StackEnv<'a>,
    /// Mods (normalized paths) in the game when the sync started.
    before: HashSet<String>,
}

/// One pass: what is turned on goes into the game, the rest leaves it. Returns the success message;
/// mods that can't stay are turned off and `report` says why. `Err`: nothing could be decided, or the
/// files can't be changed.
pub(super) fn reconcile_once(app: &SharedApp, report: &mut Report) -> Result<String> {
    let _files = app.files_alone();
    if is_league_running() {
        keep_switches_honest(app);
        bail!(Plain(LEAGUE_RUNS.into()));
    }
    let settings = app.settings.lock().unwrap().clone();
    let game_dir = PathBuf::from(&settings.game_dir);
    if !is_game_folder(&game_dir) {
        bail!(Plain(format!(
            "{} is not a League of Legends Game folder. Choose the right one in Settings.",
            settings.game_dir
        )));
    }
    // A damaged record of the applied mods: never read it as "nothing applied".
    if let Some(problem) = state_problem(&app.state_dir).or_else(|| app.another_copy_applied(&game_dir)) {
        bail!(Plain(problem));
    }
    let step = |s: &str| app.job.lock().unwrap().step = s.to_string();
    let restore = |report: &mut Report| -> Result<()> {
        for w in restore_all(&app.state_dir)? {
            push_unique(&mut report.warnings, w);
        }
        *app.patch_notice.lock().unwrap() = None;
        app.clear_mod_notes();
        Ok(())
    };
    // The League folder setting changed while mods were applied: restore the folder they were
    // applied to first (two installs are never mixed), then apply everything to the new one.
    if let Some(note) = applied_to_other_game_dir(&app.state_dir, &game_dir) {
        step("League folder changed: restoring the previous folder…");
        log::warn(note);
        restore(report)?;
    }
    let mut index = pristine_index(&game_dir, &app.state_dir)?;
    // The game was patched or repaired since the active mods were applied: their records no longer
    // describe the files on disk. Restore (verified: files the update replaced are left alone), then
    // everything turned on is applied again below.
    let changed = game_patch_notice(&app.state_dir, index.fingerprint()).or_else(|| {
        let lost = lost_files(&app.state_dir);
        (lost > 0).then(|| format!("{lost} game file(s) no longer hold what the mods wrote: starting from stock files"))
    });
    if let Some(note) = changed {
        step("Game files changed: restoring stock files…");
        log::warn(note);
        // That some were replaced is no news, and the mods go in again: for the log only.
        let mut replaced = Report::default();
        restore(&mut replaced)?;
        replaced.warnings.iter().for_each(log::warn);
        // The index read stock content through the backups the restore just dropped.
        index = pristine_index(&game_dir, &app.state_dir)?;
    }

    let catalog = app.catalog();
    let on: Vec<LibraryMod> = app.mods.lock().unwrap().iter().filter(|m| m.enabled).cloned().collect();
    if !on.is_empty() {
        let names: Vec<&str> = on.iter().map(|m| m.name.as_str()).collect();
        log::info(format!("mods turned on: {}", names.join(", ")));
    }
    let before = active_paths(app);
    let env = StackEnv::new(&index, &catalog, &settings.locale).keeping_open();
    let sync = Sync { app, settings: &settings, game_dir: &game_dir, catalog: &catalog, env, before };

    let mut mods: Vec<Want> = Vec::new();
    for m in &on {
        match check_alone(app, m, &settings, &sync.env, true) {
            Ok(c) => mods.push(Want { m: m.clone(), under: Vec::new(), c }),
            Err(e) => push_problem(report, cannot_install(&m.name, &e, settings.allow_reduced_textures)),
        }
    }
    let result = loop {
        let (stack, off) = sync.settle(&mods);
        match sync.install(&stack, report) {
            Ok(failed) if !failed.is_empty() && is_league_running() => break Err(Plain(LEAGUE_RUNS.into()).into()),
            Ok(failed) => {
                for (id, e) in &failed {
                    let name = on.iter().find(|m| m.id == *id).map_or("A mod", |m| &m.name);
                    push_problem(
                        report,
                        Problem::new(format!("{name} was turned off: its files could not be written."), e),
                    );
                }
                mods.retain(|w| !failed.iter().any(|f| f.0 == w.m.id));
                // A mod that made way for one that is not there after all, or was to be installed with it.
                let had_others = |w: &Want| !w.under.is_empty() && failed.iter().any(|f| f.0 == w.m.id);
                if !failed.is_empty() && (!off.is_empty() || stack.iter().any(had_others)) {
                    continue;
                }
                report.notices.extend(off);
                break Ok(());
            }
            Err(Stop::Failed(e)) => break Err(e),
            Err(Stop::Refused(refusal)) => {
                let allowed = settings.allow_reduced_textures;
                let out = sync.without_room(&stack, &refusal);
                for &i in &out {
                    let name = &stack[i].m.name;
                    let alone = stack.len() == 1 || refusal.culprit.is_some() || !is_size_refusal(&refusal.error);
                    push_problem(
                        report,
                        if alone {
                            cannot_install(name, &refusal.error, allowed)
                        } else {
                            does_not_fit(name, &refusal.error, allowed)
                        },
                    );
                }
                mods.retain(|w| !out.iter().any(|&i| stack[i].m.id == w.m.id));
            }
        }
    };
    let active = active_paths(app);
    if result.is_err() && is_league_running() {
        // What is turned on stays so, and goes in after the match.
        *app.missing.lock().unwrap() = Some(Missing::MatchStarted);
        return Ok("A match started before all mods were in the game: they go in after it.".into());
    }
    *app.missing.lock().unwrap() = None;
    disable(app, |m| on.iter().any(|o| o.id == m.id) && !active.contains(&norm_path(&m.mod_path)));
    result?;

    if let Some(w) = catalog.game_patch_warning(index.fingerprint()) {
        push_unique(&mut report.warnings, w);
    }
    app.update_mode_warnings(|m| m.retain(|k, _| active.contains(k)));
    app.update_mod_notes(|m| m.retain(|k, _| active.contains(k)));
    Ok(match active.len() {
        0 => "Patcher on, no mod turned on.".to_string(),
        1 => "1 mod is in the game.".to_string(),
        n => format!("{n} mods are in the game."),
    })
}

/// Append `w` to `out` unless already present.
fn push_unique(out: &mut Vec<String>, w: String) {
    if !out.contains(&w) {
        out.push(w);
    }
}

fn push_problem(report: &mut Report, p: Problem) {
    if !report.problems.contains(&p) {
        report.problems.push(p);
    }
}

fn active_paths(app: &SharedApp) -> HashSet<String> {
    read_mods_in_game(&app.state_dir).iter().map(|a| norm_path(&a.mod_path)).collect()
}

/// League started meanwhile: the switches show what is really in the game.
fn keep_switches_honest(app: &SharedApp) {
    let active = active_paths(app);
    let mut mods = app.mods.lock().unwrap();
    let mut changed = false;
    for m in mods.iter_mut() {
        let there = active.contains(&norm_path(&m.mod_path));
        changed |= m.enabled != there;
        m.enabled = there;
    }
    if changed {
        let _ = app.save_library(&mods);
    }
}

/// Switch off the enabled mods `which` matches, so the page shows what is really applied.
fn disable(app: &SharedApp, which: impl Fn(&LibraryMod) -> bool) {
    let mut mods = app.mods.lock().unwrap();
    let mut changed = false;
    for lm in mods.iter_mut().filter(|m| m.enabled && which(m)) {
        lm.enabled = false;
        changed = true;
    }
    if changed {
        let _ = app.save_library(&mods);
    }
}

impl Sync<'_> {
    fn step(&self, s: String) {
        self.app.job.lock().unwrap().step = s;
    }

    /// Bring the game to exactly `stack`. The mods that could not be written are returned; everything
    /// else of the stack is in the game.
    fn install(&self, stack: &[Want], report: &mut Report) -> std::result::Result<Vec<Failed>, Stop> {
        let active = read_active_mods(&self.app.state_dir);
        let records = read_applied_records(&self.app.state_dir);
        let record = |w: &Want| {
            records.get(&norm_path(&w.m.mod_path)).filter(|r| {
                r.is_current(&self.settings.locale, &w.c.descriptor().content_id())
                    && r.without == w.c.without
                    && r.under == w.c.under
                    && (r.lossless == w.c.lossless || !w.c.quality_matters)
            })
        };
        let (stay, add): (Vec<&Want>, Vec<&Want>) = stack.iter().partition(|w| record(w).is_some());
        let stays = |a: &&AppliedModEntry| stay.iter().any(|w| norm_path(&w.m.mod_path) == norm_path(&a.mod_path));
        let gone: Vec<AppliedModEntry> = active.iter().filter(|a| !stays(a)).cloned().collect();
        // A mod of lowered quality is planned again with the setting off, or when mods are gone and it would
        // look much better.
        let step = |w: &Want| record(w).map_or(w.c.reduction, |r| r.reduction);
        let again = match self.settings.allow_reduced_textures {
            true => !gone.is_empty() && self.could_look_better(&stack.iter().map(|w| (w, step(w))).collect::<Vec<_>>()),
            false => stay.iter().any(|w| step(w) > 0),
        };
        if !again && (add.is_empty() || !stay.is_empty()) && self.remove(&gone, report).map_err(Stop::Failed)? {
            if add.is_empty() {
                return Ok(Vec::new());
            }
            match self.add(&add) {
                Ok(failed) => return Ok(failed),
                Err(e) => log::info(format!("not next to the mods in the game ({e:#}): planning all of them again")),
            }
        }
        self.apply_all(stack, report)
    }

    /// Whether one of the mods `stack`, given with the quality-reduction step of each, has room at a step so
    /// much lower ([`WORTH_PLANNING`]) that everything is worth planning again.
    fn could_look_better(&self, stack: &[(&Want, u8)]) -> bool {
        let fits_better = |i: usize| -> Result<()> {
            let at = |(k, (w, step)): (usize, &(&Want, u8))| {
                let reduction = if k == i { step - WORTH_PLANNING } else { *step };
                self.at(&ModDescriptor { reduction, ..w.c.descriptor() })
            };
            check_sizes(&stack.iter().enumerate().map(at).collect::<Result<Vec<_>>>()?, &self.env)
        };
        // None goes below the step it needs alone.
        (0..stack.len()).any(|i| stack[i].1 >= stack[i].0.c.reduction + WORTH_PLANNING && fits_better(i).is_ok())
    }

    /// Remove the mods `gone`, leaving the others where they are. `false`: that is not possible (a
    /// state of an older version, a record another mod depends on), or the containers that stay are
    /// not valid on the install as it is now, so the stack must be applied again.
    fn remove(&self, gone: &[AppliedModEntry], report: &mut Report) -> Result<bool> {
        for rem in gone {
            self.step(format!("Removing {}…", rem.mod_name));
            let (clean, ws) = remove_mod(&self.app.state_dir, &rem.mod_path, &rem.mod_name)?;
            for w in ws {
                push_unique(&mut report.warnings, w);
            }
            if !clean {
                return Ok(false);
            }
        }
        // The containers that stay were checked with the files that are gone now, and with the game
        // modes played then.
        let mut mounts: Vec<String> = read_active_mod_mounts(&self.app.state_dir).into_values().flatten().collect();
        mounts.sort();
        mounts.dedup();
        if mounts.is_empty() {
            return Ok(true);
        }
        let problems = livecheck::recheck_mounted(
            &stock_index(self.game_dir, &self.app.state_dir)?,
            &self.settings.locale,
            self.catalog,
            &mounts,
        );
        if !problems.is_empty() {
            log::info(format!("all mods are planned again: {}", problems.join("; ")));
        }
        Ok(problems.is_empty())
    }

    /// Put the mods `add` next to those in the game, which stay as they are. An error says nothing about
    /// the mods: they may still fit when the whole stack is planned again.
    fn add(&self, add: &[&Want]) -> Result<Vec<Failed>> {
        self.step("Planning…".into());
        self.env.forget_open();
        let state = load_state(&self.app.state_dir)?;
        let index = stock_index(self.game_dir, &self.app.state_dir)?;
        let env = StackEnv::with_active(
            &index,
            self.catalog,
            &self.settings.locale,
            state.as_ref(),
            &self.app.state_dir.join("cache"),
        )?;
        let conditions: Vec<ModConditions> = add.iter().map(|w| w.c.clone()).collect();
        // Their sizes tell at once when there is no room for them.
        check_sizes(&conditions, &env)?;
        solve_on_top(&conditions, &env, |solution, planned| self.write(&index, &solution, planned))
    }

    /// Plan the whole stack together, with as little quality reduction as the setting allows and it
    /// needs, then apply it from the stock files.
    fn apply_all(&self, stack: &[Want], report: &mut Report) -> std::result::Result<Vec<Failed>, Stop> {
        // Each at the lowest step it can be installed with alone.
        let mods: Vec<ModDescriptor> = stack.iter().map(|w| w.c.descriptor()).collect();
        let mut failed: Option<anyhow::Error> = None;
        let applied = solve_least_reduced(
            &mods,
            max_reduction(self.settings),
            |d| self.at(d),
            |conditions| check_sizes(conditions, &self.env),
            |conditions| {
                self.step("Planning…".into());
                solve_and(conditions, &self.env, |solution, planned| {
                    let mut change = || -> Result<Vec<Failed>> {
                        if !read_active_mods(&self.app.state_dir).is_empty() {
                            self.step("Restoring stock files…".into());
                            for w in restore_all(&self.app.state_dir)? {
                                push_unique(&mut report.warnings, w);
                            }
                            self.app.clear_mod_notes();
                        }
                        self.write(self.env.index, &solution, planned)
                    };
                    change().map_err(|e| {
                        let shown = anyhow::anyhow!("{e:#}");
                        failed = Some(e);
                        shown
                    })
                })
            },
        );
        match failed {
            Some(e) => Err(Stop::Failed(e)),
            None => applied.map_err(Stop::Refused),
        }
    }

    fn at(&self, d: &ModDescriptor) -> Result<ModConditions> {
        checking(self.app, d);
        self.app.get_or_extract_conditions(d, &self.settings.locale, &self.env)
    }

    /// Write the mods as they were planned. A mod that fails is rolled back; the others have their own
    /// slots and do not depend on it.
    fn write(&self, index: &GameIndex, solution: &StackSolution, planned: &[PlannedMod]) -> Result<Vec<Failed>> {
        let mut applier = Applier::new(self.catalog, self.game_dir, &self.app.state_dir, &self.settings.locale, false)?;
        let mut failed: Vec<Failed> = Vec::new();
        for (i, (plan, m)) in solution.plans.iter().zip(planned).enumerate() {
            self.step(match planned.len() {
                1 => format!("Adding {}…", plan.mod_name),
                n => format!("Adding {} ({}/{n})…", plan.mod_name, i + 1),
            });
            match applier.apply_mod(index, m) {
                Ok(outcome) => {
                    log::info(added(&plan.mod_name, &outcome, &m.open.desc));
                    record_notes(self.app, plan, &outcome, &m.open.desc);
                }
                Err(e) => failed.push((plan.mod_id.clone(), e)),
            }
        }
        Ok(failed)
    }
}
