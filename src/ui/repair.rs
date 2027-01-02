//! The Riot client puts stock files back over the mods. It compares the game with its list of files when the
//! user presses *Play* and after the League client was closed; the League client does it once more, some ten
//! seconds after it opened.
//!
//! While the patcher is on this is noticed, and the mods are put in again as soon as they can stay: the League
//! client is open and done with its look at the files ([`has_checked`]). Sooner, they would only be taken out
//! again, and *Play* would not start the League client. A match that runs is waited for. The same goes for a patcher
//! that starts by itself ([`start_when_ready`]).

use super::containers::check_catalog;
use super::jobs::trigger_reconcile;
use super::settings::is_game_folder;
use super::state::SharedApp;
use super::sync::{has_old_pick, something_goes_in};
use crate::apply::state::{changed_files, game_patch_notice, is_league_running, league_client, lost_files};
use crate::game::index::GameIndex;
use crate::log;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const LOOK_EVERY: Duration = Duration::from_secs(2);
/// A repair takes a few seconds: nothing is written before this many looks in a row found the files unchanged.
const QUIET_LOOKS: u32 = 2;
/// The League client is taken to be done with the files after this time when its log can't tell. The longest
/// seen, with a repair, was 42 seconds.
const CHECK_TAKES: Duration = Duration::from_secs(90);
/// When the mods could not be put in, they are tried again after this time.
const TRY_AGAIN_AFTER: Duration = Duration::from_secs(30);

/// Why mods that are turned on are not in the game, although the patcher is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Missing {
    /// The Riot client put stock files back.
    TakenOut,
    /// A match started before they were written.
    MatchStarted,
    /// The patcher started by itself, and the League client is not open yet, or a match runs.
    NotYet,
}

impl Missing {
    /// What the page says about it, during a match (`playing`) or not.
    pub(super) fn said(self, playing: bool) -> &'static str {
        match self {
            _ if playing => "This match runs without some or all of your mods: the original files were still in the game. They go in by themselves after it.",
            Missing::TakenOut => "The Riot client put the original files back, as it does before League opens. Your mods go in again by themselves once the League client is open.",
            Missing::NotYet => "Your mods go in by themselves once the League client is open.",
            Missing::MatchStarted => "Your mods go in by themselves in a moment: a match started before they were in the game.",
        }
    }
}

/// Size and time of the last change of a file, if it is there.
type Stamp = Option<(u64, SystemTime)>;

#[derive(Default)]
pub(super) struct Watcher {
    /// The files the mods changed, as they were when they were last read.
    seen: Vec<(PathBuf, Stamp)>,
    /// How many looks in a row found them unchanged.
    quiet: u32,
    /// The process of the League client that is open, and since when it is known.
    client: Option<(u32, Instant)>,
    /// When the mods were last put in.
    tried: Option<Instant>,
}

/// Start the patcher without being asked to: what is turned on goes in at once if it can stay, else as soon as it can.
/// `client`, `playing`: see [`Watcher::look`].
pub(super) fn start_when_ready(app: &Arc<SharedApp>, client: Option<u32>, playing: bool) {
    let game_dir = PathBuf::from(&app.settings.lock().unwrap().game_dir);
    if !is_game_folder(&game_dir) {
        return;
    }
    if std::mem::replace(&mut *app.patcher_active.lock().unwrap(), true) {
        // What was picked in the last session is not picked any more.
        if !playing && has_old_pick(app) {
            trigger_reconcile(app.clone());
        }
        return;
    }
    if !something_goes_in(app) {
        return;
    }
    if !playing && client.is_some_and(|id| game_dir.parent().is_some_and(|league| has_checked(league, id))) {
        trigger_reconcile(app.clone());
    } else {
        *app.missing.lock().unwrap() = Some(Missing::NotYet);
    }
}

/// Look after the mods for as long as the app runs.
pub(super) fn watch(app: &Arc<SharedApp>) {
    let mut watcher = Watcher::default();
    loop {
        thread::sleep(LOOK_EVERY);
        watcher.look(app, league_client(), is_league_running());
    }
}

impl Watcher {
    /// One look, with the process of the League client, if it is open, and whether a match runs.
    pub(super) fn look(&mut self, app: &Arc<SharedApp>, client: Option<u32>, playing: bool) {
        self.client = client.map(|id| match self.client {
            Some(known) if known.0 == id => known,
            _ => (id, Instant::now()),
        });
        // One after the other: a job takes them in the other order.
        let busy = || {
            let on = *app.patcher_active.lock().unwrap();
            !on || app.job.lock().unwrap().running
        };
        if busy() {
            return;
        }
        // Read only when something wrote to them.
        let files: Vec<(PathBuf, Stamp)> = changed_files(&app.state_dir).into_iter().map(with_stamp).collect();
        self.quiet = if files == self.seen { self.quiet + 1 } else { 0 };
        if self.quiet == 0 {
            let lost = lost_files(&app.state_dir);
            // A job that started meanwhile writes the files that were just read.
            if busy() {
                return;
            }
            self.seen = files;
            let mut missing = app.missing.lock().unwrap();
            if lost > 0 {
                if *missing != Some(Missing::TakenOut) {
                    log::warn(format!("the Riot client put original files back: {lost} without what the mods wrote"));
                }
                *missing = Some(Missing::TakenOut);
            } else if *missing == Some(Missing::TakenOut) {
                *missing = None;
            }
        }
        if app.missing.lock().unwrap().is_none() {
            return;
        }
        let league = PathBuf::from(&app.settings.lock().unwrap().game_dir);
        let ready = self.client.is_some_and(|(id, since)| {
            since.elapsed() >= CHECK_TAKES || league.parent().is_some_and(|l| has_checked(l, id))
        });
        let just_tried = self.tried.is_some_and(|t| t.elapsed() < TRY_AGAIN_AFTER);
        let quiet = self.quiet >= QUIET_LOOKS;
        if ready && quiet && !playing && !just_tried && self.seen.iter().all(|(file, _)| can_be_written(file)) {
            self.tried = Some(Instant::now());
            put_in(app, &league);
        }
    }
}

fn put_in(app: &Arc<SharedApp>, game_dir: &Path) {
    log::info("the League client is open and has looked at the files: putting the mods in");
    let updated =
        GameIndex::build(game_dir).is_ok_and(|index| game_patch_notice(&app.state_dir, index.fingerprint()).is_some());
    if updated {
        // The containers are checked against the new files first; the sync follows.
        *app.sync_pending.lock().unwrap() = true;
        let app = app.clone();
        thread::spawn(move || check_catalog(app));
    } else {
        trigger_reconcile(app.clone());
    }
}

/// Whether the League client with the process number `id`, of the League in the folder `league`, is done with
/// its look at the game's files, and with the repair that can follow. Its log says so, whose name ends with
/// the process number: `<time>_<process>_LeagueClient.log`.
pub(super) fn has_checked(league: &Path, id: u32) -> bool {
    const DONE: [&str; 3] =
        ["Patcher Install is up to date", "Patcher Game update successful", "Patcher Game update failed"];
    let end = format!("_{id}_LeagueClient.log");
    let Ok(logs) = fs::read_dir(league.join("Logs").join("LeagueClient Logs")) else { return false };
    let its_own = logs.flatten().filter(|f| f.file_name().to_string_lossy().ends_with(&end));
    // The numbers are used again: the newest one.
    let newest = its_own.max_by_key(|f| f.file_name());
    let Some(text) = newest.and_then(|f| fs::read(f.path()).ok()) else { return false };
    let text = String::from_utf8_lossy(&text);
    DONE.iter().any(|said| text.contains(said))
}

fn with_stamp(file: PathBuf) -> (PathBuf, Stamp) {
    let stamp = fs::metadata(&file).and_then(|m| Ok((m.len(), m.modified()?))).ok();
    (file, stamp)
}

/// Not while another program, such as the Riot client, is at work on it.
fn can_be_written(file: &Path) -> bool {
    OpenOptions::new().read(true).write(true).open(file).is_ok()
}
