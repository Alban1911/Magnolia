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
//!
//! All of it but the writing can be done before it is asked for ([`rehearsal`]).

use super::carousel::CarouselPick;
use super::checks::{check_alone, checking, max_reduction};
use super::library::LibraryMod;
use super::messages::{cannot_install, does_not_fit, Plain, Problem, LEAGUE_RUNS};
use super::names;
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

mod naming;
#[cfg(test)]
mod pick_times;
mod rehearsal;
mod together;
mod written;

pub(super) use rehearsal::{rehearse, Ready};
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

/// The install whose files are changed.
struct Game<'a> {
    app: &'a SharedApp,
    settings: &'a UiSettings,
    game_dir: &'a Path,
    catalog: &'a Catalog,
}

/// How a stack differs from what is in the game.
struct Difference<'w> {
    /// In the game as they are to be.
    stay: Vec<&'w Want>,
    add: Vec<&'w Want>,
    /// In the game, and not to be.
    gone: Vec<AppliedModEntry>,
    /// The whole stack, each with its quality-reduction step: of those that are there, the one they have.
    steps: Vec<(&'w Want, u8)>,
}

struct Sync<'a> {
    game: Game<'a>,
    /// The install without any mod.
    env: StackEnv<'a>,
    /// Mods (normalized paths) in the game when the sync started.
    before: HashSet<String>,
    /// It only rehearses: nothing is said about what it does.
    quiet: bool,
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
    let pick = app.carousel_pick.lock().unwrap().clone();
    let on = turned_on(app, settings.champ_select_carousel, pick.as_ref());
    if !on.is_empty() {
        let names: Vec<&str> = on.iter().map(|m| m.name.as_str()).collect();
        log::info(format!("mods turned on: {}", names.join(", ")));
    }
    let game = Game { app, settings: &settings, game_dir: &game_dir, catalog: &catalog };
    let result = match game.put_in_ready(&index, &on, report) {
        true => Ok(()),
        false => {
            let env = StackEnv::new(&index, &catalog, &settings.locale).keeping_open();
            let sync = Sync { game, env, before: active_paths(app), quiet: false };
            sync.bring_to(&on, report)
        }
    };
    if !is_league_running() {
        if let Err(e) = names::show(app, &index) {
            log::warn(format!("the names of the skins could not be changed: {e:#}"));
        }
    }
    let active = active_paths(app);
    if result.is_err() && is_league_running() {
        // What is turned on stays so, and goes in after the match.
        *app.missing.lock().unwrap() = Some(Missing::MatchStarted);
        return Ok("A match started before all mods were in the game: they go in after it.".into());
    }
    *app.missing.lock().unwrap() = None;
    let carousel_mode = settings.champ_select_carousel;
    reconcile_switches(app, carousel_mode, &on, &active);
    if let Some(pick) = pick {
        let there = |m: &&LibraryMod| m.id == pick.mod_id && active.contains(&norm_path(&m.mod_path));
        // Another one that was picked meanwhile is for the next pass.
        let mut now = app.carousel_pick.lock().unwrap();
        if now.as_ref().is_some_and(|n| n.mod_id == pick.mod_id) && !on.iter().any(|m| there(&m)) {
            *now = None;
        }
    }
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

/// The mods that go into the game. When champion select offers the skins (`carousel`), those are the picked one and
/// the ones that are always on, except for the champion of the picked one.
fn turned_on(app: &SharedApp, carousel: bool, pick: Option<&CarouselPick>) -> Vec<LibraryMod> {
    let mods = app.mods.lock().unwrap();
    let picked = pick.and_then(|p| mods.iter().find(|m| m.id == p.mod_id));
    let goes_in = |m: &&LibraryMod| {
        m.enabled
            && (!carousel
                || m.category != "skin"
                || picked.is_some_and(|p| p.id == m.id)
                || m.always_active && !makes_way(m, picked))
    };
    mods.iter().filter(goes_in).cloned().collect()
}

/// Whether there are mods that go into the game now: in champion select, those that do not wait for a pick.
pub(super) fn something_goes_in(app: &SharedApp) -> bool {
    let carousel = app.settings.lock().unwrap().champ_select_carousel;
    let pick = app.carousel_pick.lock().unwrap().clone();
    !turned_on(app, carousel, pick.as_ref()).is_empty()
}

/// Whether a skin is in the game that was only picked, and is not any more: Magnolia was closed during that match, and
/// the mods stay in the game then.
pub(super) fn has_old_pick(app: &SharedApp) -> bool {
    if !app.settings.lock().unwrap().champ_select_carousel {
        return false;
    }
    let pick = app.carousel_pick.lock().unwrap().clone();
    let on: HashSet<String> = turned_on(app, true, pick.as_ref()).iter().map(|m| norm_path(&m.mod_path)).collect();
    let there = active_paths(app);
    let mods = app.mods.lock().unwrap();
    mods.iter()
        .filter(|m| m.category == "skin")
        .map(|m| norm_path(&m.mod_path))
        .any(|m| there.contains(&m) && !on.contains(&m))
}

/// Whether the skin `m`, which is always on, is left out for the `picked` one of the same champion.
fn makes_way(m: &LibraryMod, picked: Option<&LibraryMod>) -> bool {
    picked.is_some_and(|p| p.id != m.id && p.champion == m.champion)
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
    let carousel = app.settings.lock().unwrap().champ_select_carousel;
    let active = active_paths(app);
    let pick = app.carousel_pick.lock().unwrap().clone();
    let mut mods = app.mods.lock().unwrap();
    let picked = pick.and_then(|p| mods.iter().find(|m| m.id == p.mod_id).cloned());
    let mut changed = false;
    for m in mods.iter_mut() {
        let there = active.contains(&norm_path(&m.mod_path));
        let switch = if carousel && m.category == "skin" {
            // The others are only offered.
            if !m.always_active || there || makes_way(m, picked.as_ref()) {
                continue;
            }
            &mut m.always_active
        } else {
            &mut m.enabled
        };
        changed |= *switch != there;
        *switch = there;
    }
    if changed {
        let _ = app.save_library(&mods);
    }
}

/// Turn off the mods that were `attempted` and are not in the game. A skin that was always on is still offered in
/// champion select (`carousel_mode`).
fn reconcile_switches(app: &SharedApp, carousel_mode: bool, attempted: &[LibraryMod], active: &HashSet<String>) {
    let mut mods = app.mods.lock().unwrap();
    let mut changed = false;
    for lm in mods.iter_mut().filter(|m| m.enabled) {
        let failed = attempted.iter().any(|o| o.id == lm.id) && !active.contains(&norm_path(&lm.mod_path));
        if !failed {
            continue;
        }
        if carousel_mode && lm.category == "skin" {
            if lm.always_active {
                lm.always_active = false;
                changed = true;
            }
            continue;
        }
        lm.enabled = false;
        lm.always_active = false;
        changed = true;
    }
    if changed {
        let _ = app.save_library(&mods);
    }
}

impl Game<'_> {
    fn step(&self, s: String) {
        self.app.job.lock().unwrap().step = s;
    }

    /// Take every mod out of the game.
    fn restore(&self, report: &mut Report) -> Result<()> {
        if read_active_mods(&self.app.state_dir).is_empty() {
            return Ok(());
        }
        self.step("Restoring stock files…".into());
        for w in restore_all(&self.app.state_dir)? {
            push_unique(&mut report.warnings, w);
        }
        self.app.clear_mod_notes();
        Ok(())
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
                    log::info(added(&plan.mod_name, &outcome, &m.about.desc));
                    record_notes(self.app, plan, &outcome, &m.about.desc);
                }
                Err(e) => failed.push((plan.mod_id.clone(), e)),
            }
        }
        Ok(failed)
    }
}

impl Sync<'_> {
    fn step(&self, s: String) {
        if !self.quiet {
            self.game.step(s);
        }
    }

    /// Bring the game to the mods `on`. Those that can't be in it are in `report`.
    fn bring_to(&self, on: &[LibraryMod], report: &mut Report) -> Result<()> {
        let settings = self.game.settings;
        let mut mods: Vec<Want> = Vec::new();
        for m in on {
            match check_alone(self.game.app, m, settings, &self.env, true) {
                Ok(c) => mods.push(Want { m: m.clone(), under: Vec::new(), c }),
                Err(e) => push_problem(report, cannot_install(&m.name, &e, settings.allow_reduced_textures)),
            }
        }
        loop {
            let (stack, off) = self.settle(&mods);
            let named = self.named(&stack);
            let installed = match self.install(&named, report) {
                // No skin stays out for a name.
                Err(Stop::Refused(_)) if named.iter().any(|w| w.c.named.is_some()) => self.install(&stack, report),
                done => done,
            };
            match installed {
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
                    let out = self.without_room(&stack, &refusal);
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
        }
    }

    /// How `stack` differs from what is in the game.
    fn compare<'w>(&self, stack: &'w [Want]) -> Difference<'w> {
        let records = read_applied_records(&self.game.app.state_dir);
        // A skin that is in without its name is not taken out for it when a match may start any moment.
        let about_to_play = self.game.app.carousel_pick.lock().unwrap().is_some();
        let record = |w: &Want| {
            records.get(&norm_path(&w.m.mod_path)).filter(|r| {
                r.is_current(&self.game.settings.locale, &w.c.descriptor().content_id())
                    && r.without == w.c.without
                    && r.under == w.c.under
                    && (r.named == w.c.named || r.named.is_none() && about_to_play)
                    && (r.lossless == w.c.lossless || !w.c.quality_matters)
            })
        };
        let (stay, add): (Vec<&Want>, Vec<&Want>) = stack.iter().partition(|w| record(w).is_some());
        let stays = |a: &AppliedModEntry| stay.iter().any(|w| norm_path(&w.m.mod_path) == norm_path(&a.mod_path));
        let gone = read_active_mods(&self.game.app.state_dir).into_iter().filter(|a| !stays(a)).collect();
        let steps = stack.iter().map(|w| (w, record(w).map_or(w.c.reduction, |r| r.reduction))).collect();
        Difference { stay, add, gone, steps }
    }

    /// Bring the game to exactly `stack`. The mods that could not be written are returned; everything
    /// else of the stack is in the game.
    fn install(&self, stack: &[Want], report: &mut Report) -> std::result::Result<Vec<Failed>, Stop> {
        let now = self.compare(stack);
        // A mod of lowered quality is planned again with the setting off, or when mods are gone and it would
        // look much better.
        let again = match self.game.settings.allow_reduced_textures {
            true => !now.gone.is_empty() && self.could_look_better(&now.steps),
            // Those to add need none then.
            false => now.steps.iter().any(|s| s.1 > 0),
        };
        let (stay, add) = (&now.stay, &now.add);
        if !again
            && (add.is_empty() || !stay.is_empty())
            && self.game.remove(&now.gone, report).map_err(Stop::Failed)?
        {
            if add.is_empty() {
                return Ok(Vec::new());
            }
            match self.add(add, |index, solution, planned| self.game.write(index, &solution, planned)) {
                Ok(failed) => return Ok(failed),
                Err(e) => log::info(format!("not next to the mods in the game ({e:#}): planning all of them again")),
            }
        }
        self.plan_all(stack, |solution, planned| {
            self.game.restore(report)?;
            self.game.write(self.env.index, &solution, planned)
        })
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

    /// Plan the mods `add` next to those in the game, which stay as they are, for `then`. An error says nothing
    /// about the mods: they may still fit when the whole stack is planned again.
    fn add<R>(
        &self,
        add: &[&Want],
        then: impl FnOnce(&GameIndex, StackSolution, &[PlannedMod]) -> Result<R>,
    ) -> Result<R> {
        self.step("Planning…".into());
        self.env.forget_open();
        let state = load_state(&self.game.app.state_dir)?;
        let index = stock_index(self.game.game_dir, &self.game.app.state_dir)?;
        let env = StackEnv::with_active(
            &index,
            self.game.catalog,
            &self.game.settings.locale,
            state.as_ref(),
            &self.game.app.state_dir.join("cache"),
        )?;
        let conditions: Vec<ModConditions> = add.iter().map(|w| w.c.clone()).collect();
        // Their sizes tell at once when there is no room for them.
        check_sizes(&conditions, &env)?;
        solve_on_top(&conditions, &env, |solution, planned| then(&index, solution, planned))
    }

    /// Plan the whole stack together on stock files, with as little quality reduction as the setting allows and it
    /// needs, for `then`.
    fn plan_all<R>(
        &self,
        stack: &[Want],
        mut then: impl FnMut(StackSolution, &[PlannedMod]) -> Result<R>,
    ) -> std::result::Result<R, Stop> {
        // Each at the lowest step it can be installed with alone.
        let mods: Vec<ModDescriptor> = stack.iter().map(|w| w.c.descriptor()).collect();
        let mut failed: Option<anyhow::Error> = None;
        let done = solve_least_reduced(
            &mods,
            max_reduction(self.game.settings),
            |d| self.at(d),
            |conditions| check_sizes(conditions, &self.env),
            |conditions| {
                self.step("Planning…".into());
                solve_and(conditions, &self.env, |solution, planned| {
                    then(solution, planned).map_err(|e| {
                        let shown = anyhow::anyhow!("{e:#}");
                        failed = Some(e);
                        shown
                    })
                })
            },
        );
        match failed {
            Some(e) => Err(Stop::Failed(e)),
            None => done.map_err(Stop::Refused),
        }
    }

    fn at(&self, d: &ModDescriptor) -> Result<ModConditions> {
        if !self.quiet {
            checking(self.game.app, d);
        }
        self.game.app.get_or_extract_conditions(d, &self.game.settings.locale, &self.env)
    }
}
