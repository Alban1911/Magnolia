//! Background jobs, one at a time: bringing the game to the mods that are turned on, and back to stock.

use super::last_match::note_last_match;
use super::messages::{Problem, LEAGUE_RUNS};
use super::state::SharedApp;
use super::sync::{reconcile_once, Report};
use crate::apply::state::{is_league_running, read_active_mods, restore_all};
use crate::log;
use anyhow::{bail, Result};
use serde::Serialize;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Default, Serialize)]
pub(super) struct JobStatus {
    pub(super) running: bool,
    pub(super) step: String,
    /// What went wrong in the last job.
    pub(super) problems: Vec<Problem>,
    /// What the last sync decided by itself (a mod turned off for a newer one).
    pub(super) notices: Vec<String>,
    pub(super) last_ok: Option<String>,
    /// Non-fatal notes from the last sync or restore (collision conditions, skipped restores, ...).
    pub(super) warnings: Vec<String>,
}

impl JobStatus {
    /// A new job starts: what the last one said is over.
    pub(super) fn begin(&mut self, step: &str) {
        *self = JobStatus { running: true, step: step.to_string(), ..JobStatus::default() };
    }

    /// The job is over, with what it has to say.
    pub(super) fn end(&mut self) {
        self.running = false;
        self.step.clear();
        self.last_ok.iter().chain(&self.notices).for_each(log::info);
        log_some(&self.warnings);
        self.problems.iter().for_each(log::error);
    }
}

/// Write the first of `warnings` into the log: there can be one for every container.
pub(super) fn log_some(warnings: &[String]) {
    const MOST: usize = 3;
    warnings.iter().take(MOST).for_each(log::warn);
    if warnings.len() > MOST {
        log::warn(format!("… and {} more", warnings.len() - MOST));
    }
}

/// Run `work` in the background as the job the caller marked as running; `work` ends it. A sync asked for
/// while it ran starts afterwards. Should `work` panic, the job ends with an error: nothing could be
/// started or stopped any more otherwise.
pub(super) fn run_job(app: Arc<SharedApp>, work: impl FnOnce(&Arc<SharedApp>) + Send + 'static) {
    thread::spawn(move || {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&app))).is_err() {
            let mut job = app.job.lock().unwrap_or_else(|p| p.into_inner());
            job.problems =
                vec![Problem::plain("Something went wrong inside Magnolia. Stop the patcher to get stock files back.")];
            job.end();
        }
        if *app.sync_pending.lock().unwrap() && *app.patcher_active.lock().unwrap() {
            trigger_reconcile(app.clone());
        }
    });
}

/// Trigger a fast, serialized reconciliation pass so live League files match enabled mods.
/// If a reconciliation is already running, marks `sync_pending = true` so rapid toggles
/// are coalesced and never dropped or raced!
pub(super) fn trigger_reconcile(app: Arc<SharedApp>) {
    // Mods turned on one after the other go in together.
    reconcile_after(app, Duration::from_millis(90));
}

/// [`trigger_reconcile`] for a single choice: at once.
pub(super) fn reconcile_now(app: Arc<SharedApp>) {
    reconcile_after(app, Duration::ZERO);
}

fn reconcile_after(app: Arc<SharedApp>, wait: Duration) {
    *app.sync_pending.lock().unwrap() = true;
    {
        let mut job = app.job.lock().unwrap();
        if job.running {
            return;
        }
        job.begin("Syncing…");
    }

    run_job(app, move |app| {
        note_last_match(app);
        // What earlier passes of this job had to say: still to be shown when a later one succeeds.
        let mut said = Report::default();
        loop {
            {
                let mut job = app.job.lock().unwrap();
                *app.sync_pending.lock().unwrap() = false;
                if !*app.patcher_active.lock().unwrap() {
                    // Patcher was stopped while queued — stop reconciling
                    job.end();
                    return;
                }
            }

            thread::sleep(wait);
            *app.sync_pending.lock().unwrap() = false;

            said.warnings.clear();
            let res = reconcile_once(app, &mut said);
            let nothing_there = res.is_err() && read_active_mods(&app.state_dir).is_empty();

            // Asked for again while it ran: another pass. Read while holding the job: a request made
            // later finds no job running and starts its own.
            let mut job = app.job.lock().unwrap();
            let again = *app.sync_pending.lock().unwrap();
            match res {
                Ok(_) if again => continue,
                Ok(msg) => job.last_ok = Some(msg),
                Err(e) => {
                    let p = Problem::stopped(&e);
                    if !said.problems.contains(&p) {
                        said.problems.push(p);
                    }
                }
            }
            if again {
                continue;
            }
            // Nothing could be started: the patcher is not on.
            if nothing_there {
                *app.patcher_active.lock().unwrap() = false;
            }
            job.problems = said.problems;
            job.notices = said.notices;
            job.warnings = said.warnings;
            job.end();
            return;
        }
    });
}

pub(super) fn spawn_apply_job(app: Arc<SharedApp>) -> Result<()> {
    if is_league_running() {
        bail!(LEAGUE_RUNS);
    }
    *app.patcher_active.lock().unwrap() = true;
    trigger_reconcile(app);
    Ok(())
}

pub(super) fn spawn_restore_job(app: Arc<SharedApp>) -> Result<()> {
    spawn_restore_job_saying(app, Vec::new())
}

/// [`spawn_restore_job`], with something to tell the user once the files are back.
pub(super) fn spawn_restore_job_saying(app: Arc<SharedApp>, notices: Vec<String>) -> Result<()> {
    if is_league_running() {
        bail!(LEAGUE_RUNS);
    }
    {
        let mut job = app.job.lock().unwrap();
        // Refused: the patcher stays on, as its mods stay in the game.
        if job.running {
            bail!("Magnolia is still busy. Try again in a moment.");
        }
        *app.patcher_active.lock().unwrap() = false;
        *app.sync_pending.lock().unwrap() = false;
        *app.missing.lock().unwrap() = None;
        job.begin("Restoring stock files…");
    }

    run_job(app, move |app| {
        note_last_match(app);
        let files = app.files_alone();
        let restored = restore_all(&app.state_dir);
        drop(files);
        match restored {
            Ok(warnings) => {
                *app.patch_notice.lock().unwrap() = None;
                if read_active_mods(&app.state_dir).is_empty() {
                    app.clear_mod_notes();
                }
                let mut job = app.job.lock().unwrap();
                job.last_ok = Some(if warnings.is_empty() {
                    "Patcher stopped — League restored to 100% stock.".to_string()
                } else {
                    "Patcher stopped — files Magnolia had changed are restored; files the game replaced since were left alone.".to_string()
                });
                job.warnings = warnings;
                job.notices = notices;
                job.end();
            }
            Err(e) => {
                let mut job = app.job.lock().unwrap();
                job.problems = vec![Problem::stopped(&e)];
                job.end();
            }
        }
    });
    Ok(())
}
