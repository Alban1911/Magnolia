//! The mods are only in the game while Magnolia is open ([`UiSettings::stop_on_close`]): the patcher is
//! stopped before the app closes, and at the next start when it could not be (a power cut, a crash).
//!
//! [`UiSettings::stop_on_close`]: super::settings::UiSettings::stop_on_close

use super::carousel;
use super::jobs::{spawn_restore_job, spawn_restore_job_saying};
use super::state::SharedApp;
use crate::apply::state::{is_league_running, read_active_mods};
use crate::log;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// How often the files are tried to be put back: League lets go of them a moment after a match.
const TRIES: usize = 3;

/// What became of the patcher that was to stop before the app closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// League has its own files, and nothing of Magnolia is in its client.
    Yes,
    /// Mods are still in the game: the page says why.
    Failed,
    /// Nobody waited for it any more. Nothing was changed.
    Cancelled,
}

/// Whether the patcher has to stop before the app closes.
pub(super) fn has_to_stop(app: &SharedApp) -> bool {
    app.settings.lock().unwrap().stop_on_close
        && (*app.patcher_active.lock().unwrap() || !read_active_mods(&app.state_dir).is_empty())
}

/// Stop the patcher, after the job under way and the match being played, for as long as `wait` says to go
/// on waiting for them.
pub(super) fn stop(app: &Arc<SharedApp>, wait: impl Fn() -> bool) -> Stopped {
    *app.closing.lock().unwrap() = true;
    let stopped = wait_and_stop(app, wait);
    if stopped != Stopped::Yes {
        stay_open(app);
    }
    stopped
}

/// The app does not close after all.
pub(super) fn stay_open(app: &SharedApp) {
    *app.closing.lock().unwrap() = false;
}

/// [`stop`], then leave the League client, which waits for the player, too.
pub(super) fn close(app: &Arc<SharedApp>, wait: impl Fn() -> bool) -> Stopped {
    let stopped = stop(app, &wait);
    if stopped == Stopped::Yes && !carousel::leave(app, wait) {
        stay_open(app);
        return Stopped::Cancelled;
    }
    stopped
}

fn wait_and_stop(app: &Arc<SharedApp>, wait: impl Fn() -> bool) -> Stopped {
    let mut tries = 0;
    loop {
        if tries == 0 && !wait() {
            return Stopped::Cancelled;
        }
        if app.job.lock().unwrap().running {
            thread::sleep(Duration::from_millis(20));
        } else if !has_to_stop(app) {
            return Stopped::Yes;
        } else if tries == TRIES {
            return Stopped::Failed;
        } else if is_league_running() {
            thread::sleep(Duration::from_millis(500));
        } else {
            if tries > 0 {
                thread::sleep(Duration::from_secs(1));
            }
            // Refused when a job or a match started just now: once more, then.
            if spawn_restore_job(app.clone()).is_ok() {
                tries += 1;
            }
        }
    }
}

/// At the start: put the files back that the last session left changed. Not during a match; the mods then
/// stay until the app closes. Whether it does.
pub(super) fn stop_what_was_left(app: &Arc<SharedApp>) -> bool {
    if !has_to_stop(app) || is_league_running() {
        return false;
    }
    log::warn("Magnolia was not closed as usual: the mods are still in the game");
    let mut said = "Your mods were still in the game from last time, so the original files were put back.".to_string();
    // With champion select on, the patcher starts again by itself.
    if !app.settings.lock().unwrap().champ_select_carousel {
        said += " Click Start Patcher to use them again.";
    }
    spawn_restore_job_saying(app.clone(), vec![said]).is_ok()
}
