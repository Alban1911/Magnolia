//! Keeping the container catalog right for the install.

use super::checks::check_library;
use super::jobs::{run_job, trigger_reconcile};
use super::messages::Problem;
use super::settings::mode_universe;
use super::state::SharedApp;
use crate::apply::state::{game_repair_notice, read_active_mod_mounts};
use crate::catalog::update::{self as catalog_update, RefreshOptions};
use crate::catalog::Catalog;
use crate::game::index::GameIndex;
use crate::game::livecheck::client_locale;
use anyhow::{bail, Result};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::thread;

/// Status of the container catalog: one short line, and the numbers behind it.
#[derive(Debug, Clone, Default)]
pub(super) struct CatalogNote {
    pub(super) text: String,
    pub(super) details: String,
}

/// Status line of a catalog for the settings dialog: the summary of the refresh that produced it
/// when known.
pub(super) fn catalog_note(cat: &Catalog, state_dir: &Path) -> CatalogNote {
    let checked = &cat.verified_fingerprint;
    if checked.is_empty() {
        return CatalogNote {
            text: format!("{} containers, not checked yet.", cat.wads.len()),
            details: String::new(),
        };
    }
    let patch = checked.split('.').take(2).collect::<Vec<_>>().join(".");
    let mut text = format!("{} containers ready for League {patch}", cat.wads.len());
    let mut details = String::new();
    if let Some(r) = catalog_update::last_report(state_dir).filter(|r| r.game_fingerprint == *checked) {
        if r.unchecked > 0 {
            text.push_str(&format!(", {} not checked (no network)", r.unchecked));
        }
        let path = catalog_update::report_path(state_dir).display().to_string();
        details = format!("{}\nFull report: {}", r.summary(), path.trim_start_matches(r"\\?\"));
    }
    text.push('.');
    CatalogNote { text, details }
}

/// Re-verify the container catalog against the install and swap it in (runs on the caller's
/// thread; progress goes to the job status). Network: Riot's CDN for container tables of contents
/// (cached), plus the GitHub manifest index and release manifests when `deep`.
fn run_catalog_refresh(app: &SharedApp, deep: bool) -> Result<catalog_update::RefreshReport> {
    let settings = app.settings.lock().unwrap().clone();
    let prev = app.catalog();
    // WADs Magnolia's own active mods replaced hold containers, not stock content.
    let extra: Vec<(String, String)> = read_active_mod_mounts(&app.state_dir)
        .into_iter()
        .flat_map(|(m, mounts)| mounts.into_iter().map(move |r| (r, format!("container mounted by Magnolia for {m}"))))
        .collect();
    let opts = RefreshOptions {
        game_dir: Path::new(&settings.game_dir),
        state_dir: &app.state_dir,
        locale: &settings.locale,
        previous: &prev,
        extra_excluded: extra,
        deep,
    };
    let (cat, report) = catalog_update::refresh(&opts, &|s: String| {
        app.job.lock().unwrap().step = s;
    })?;
    *app.catalog_note.lock().unwrap() = catalog_note(&cat, &app.state_dir);
    *app.catalog.write().unwrap() = Arc::new(cat);
    Ok(report)
}

/// Run a catalog refresh as the current job (in a background thread). Fails when another job runs.
pub(super) fn spawn_catalog_refresh(app: Arc<SharedApp>, deep: bool, why: &str) -> Result<()> {
    {
        let mut job = app.job.lock().unwrap();
        if job.running {
            bail!("Magnolia is still busy. Try again in a moment.");
        }
        job.begin("Checking containers…");
    }
    eprintln!("[UI  ] container refresh ({}): {why}", if deep { "deep" } else { "seeds" });
    run_job(app, move |app| {
        let prev_catalog = app.catalog();
        let prev_ids: HashSet<String> = prev_catalog.wads.iter().map(|w| w.id.clone()).collect();
        let res = run_catalog_refresh(app, deep);
        {
            let mut job = app.job.lock().unwrap();
            job.running = false;
            job.step.clear();
            match res {
                Ok(report) => {
                    eprintln!("[UI  ] {}", report.summary());
                    // The "catalog verified for another patch" notice is obsolete now.
                    let obsolete = prev_catalog.game_patch_warning(&report.game_fingerprint);
                    let mut pn = app.patch_notice.lock().unwrap();
                    if obsolete.is_some() && *pn == obsolete {
                        *pn = None;
                    }
                    drop(pn);
                    job.last_ok = Some(report.summary());
                    // Containers the previous catalog offered that can't be used any more, and the
                    // ones that could not be checked: those are the actionable notes.
                    for c in &report.candidates {
                        let lost = c.status == "dropped" && prev_ids.contains(&c.id);
                        if lost || c.status == "unchecked" {
                            job.warnings.push(format!("Container {} not usable: {}", c.id, c.reason));
                        }
                    }
                    if !report.retired.is_empty() {
                        job.warnings.push(format!(
                            "{} champion container(s) of the previous catalog are no longer used: an old champion WAD breaks the game whenever that champion is in the match.",
                            report.retired.len()
                        ));
                    }
                    if !job.warnings.is_empty() {
                        job.warnings.push(format!(
                            "Container check details: {}",
                            catalog_update::report_path(&app.state_dir).display()
                        ));
                    }
                }
                Err(e) => {
                    job.problems =
                        vec![Problem::new("The containers could not be checked. The previous list stays in use.", &e)];
                }
            }
        }
    });
    Ok(())
}

/// At startup and after the settings changed: refresh the catalog when it was not verified against this install (first run, game
/// patched, or the last check was incomplete), then look at the mods of the library with the result.
pub(super) fn check_catalog(app: Arc<SharedApp>) {
    let settings = app.settings.lock().unwrap().clone();
    let Ok(index) = GameIndex::build(Path::new(&settings.game_dir)) else {
        return;
    };
    *app.modes.lock().unwrap() = mode_universe(Some(&index));
    // Mods the Riot client repaired away since: said before the player starts a game without them.
    if !app.job.lock().unwrap().running && app.patch_notice.lock().unwrap().is_none() {
        let note = game_repair_notice(&app.state_dir);
        let job = app.job.lock().unwrap();
        // Not when a sync started meanwhile: it writes the files that were just read.
        if note.is_some() && !job.running && job.last_ok.is_none() {
            *app.patch_notice.lock().unwrap() = note;
        }
    }
    let locale = client_locale(&index, &settings.locale);
    if let Some(why) = catalog_update::refresh_reason(&app.catalog(), index.fingerprint(), &locale, &app.state_dir) {
        // Wait for a job started meanwhile (the user may already have toggled something).
        for _ in 0..600 {
            if !app.job.lock().unwrap().running {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(100));
        }
        if spawn_catalog_refresh(app.clone(), false, &why).is_ok() {
            while app.job.lock().unwrap().running {
                thread::sleep(std::time::Duration::from_millis(200));
            }
        }
    }
    // A sync requested meanwhile (e.g. the game-mode setting changed while the patcher is on) that
    // the refresh did not run.
    if *app.sync_pending.lock().unwrap() && *app.patcher_active.lock().unwrap() && !app.job.lock().unwrap().running {
        trigger_reconcile(app.clone());
    }
    check_library(&app);
}
