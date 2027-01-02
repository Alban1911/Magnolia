//! The custom skins of the champion the player is about to play are made ready while they choose one: a pick then only
//! has to be written. Only while champion select offers them: nothing else in Magnolia prepares anything.

use super::index::{index_version, offered};
use crate::log;
use crate::ui::state::SharedApp;
use crate::ui::sync::{rehearse, Ready};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Most memory the files of the skins that are ready may take.
const MOST_BYTES: usize = 768 << 20;
/// And most room their containers may take on disk.
const MOST_ON_DISK: u64 = 1 << 30;
/// The champion select asks every second while it is open. Silent for this long: the client was closed.
const SILENT: Duration = Duration::from_secs(30);
const LOOK_EVERY: Duration = Duration::from_millis(50);

/// What is ready, and for whom.
#[derive(Default)]
pub(in crate::ui) struct Ahead(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    /// Riot's number of the champion. 0: none.
    champion: i64,
    /// Counts the changes of `champion`: what was made for one is gone when it comes back.
    changes: u64,
    heard: Option<Instant>,
    /// A thread makes skins ready.
    working: bool,
    ready: Vec<Arc<Ready>>,
}

impl Ahead {
    pub(in crate::ui) fn find(&self, is_it: impl Fn(&Ready) -> bool) -> Option<Arc<Ready>> {
        self.0.lock().unwrap().ready.iter().find(|r| is_it(r)).cloned()
    }

    /// Keep `ready`, if there is room for it.
    pub(in crate::ui) fn keep(&self, ready: Ready) {
        let mut inner = self.0.lock().unwrap();
        let taken: usize = inner.ready.iter().map(|r| r.size).sum();
        if taken + ready.size <= MOST_BYTES {
            inner.ready.push(Arc::new(ready));
        }
    }

    /// The skins that only have to be written.
    pub(super) fn skins(&self) -> Vec<String> {
        self.0.lock().unwrap().ready.iter().map(|r| r.id.clone()).collect()
    }

    /// The champion select is still there.
    pub(super) fn hear(&self) {
        self.0.lock().unwrap().heard = Some(Instant::now());
    }

    /// Forget everything.
    pub(in crate::ui) fn stop(&self) {
        let mut inner = self.0.lock().unwrap();
        inner.champion = 0;
        inner.changes += 1;
        inner.ready.clear();
    }

    /// One whose containers are to be built, if there is room for them.
    fn bare(&self) -> Option<Arc<Ready>> {
        let inner = self.0.lock().unwrap();
        let on_disk: u64 = inner.ready.iter().map(|r| r.on_disk()).sum();
        inner.ready.iter().find(|r| r.is_bare()).filter(|_| on_disk < MOST_ON_DISK).cloned()
    }

    fn changes(&self) -> u64 {
        self.0.lock().unwrap().changes
    }
}

fn is_on(app: &SharedApp) -> bool {
    app.settings.lock().unwrap().champ_select_carousel
}

/// The player has `champion` now, or looks at it. 0: none.
pub(super) fn get_ready(app: &Arc<SharedApp>, champion: i64) {
    let champion = if is_on(app) { champion } else { 0 };
    let mut inner = app.ahead.0.lock().unwrap();
    inner.heard = Some(Instant::now());
    if inner.champion == champion {
        return;
    }
    inner.champion = champion;
    inner.changes += 1;
    inner.ready.clear();
    if champion != 0 && !std::mem::replace(&mut inner.working, true) {
        let app = app.clone();
        thread::spawn(move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&app))).is_err() {
                log::error("making skins ready for champion select crashed");
                let mut inner = app.ahead.0.lock().unwrap_or_else(|p| p.into_inner());
                *inner = Inner::default();
            }
        });
    }
}

/// Make the skins of the champion ready, one after the other, until there is none.
fn work(app: &SharedApp) {
    // For which champion and which skins `tried` counts.
    let mut of = (0, 0, String::new());
    let mut tried: HashSet<String> = HashSet::new();
    let mut can_build = true;
    loop {
        let on = is_on(app);
        {
            let mut inner = app.ahead.0.lock().unwrap();
            if !on || inner.champion == 0 || inner.heard.is_none_or(|h| h.elapsed() > SILENT) {
                *inner = Inner::default();
                return;
            }
            let now = (inner.champion, inner.changes, index_version(app));
            if now != of {
                inner.ready.clear();
                tried.clear();
                can_build = true;
                of = now;
            }
        }
        if app.job.lock().unwrap().running {
            thread::sleep(LOOK_EVERY);
            continue;
        }
        // First the containers of what is ready: after a pick they are gone.
        if let Some(bare) = app.ahead.bare().filter(|_| can_build) {
            if let Err(e) = bare.build(app) {
                log::info(format!("no containers can be built for champion select: {e:#}"));
                can_build = false;
            }
            continue;
        }
        let Some(id) = offered(app, of.0).into_iter().find(|id| !tried.contains(id)) else {
            thread::sleep(LOOK_EVERY);
            continue;
        };
        // A pick goes first, unless it is this very skin: then the sync waits for it.
        let other_work = || {
            let other = app.carousel_pick.lock().unwrap().as_ref().is_none_or(|p| p.mod_id != id);
            other && app.job.lock().unwrap().running
        };
        let start = Instant::now();
        let made = rehearse(app, &id, &|| app.ahead.changes() != of.1 || other_work());
        if app.ahead.changes() != of.1 || other_work() {
            continue;
        }
        tried.insert(id.clone());
        match made {
            Ok(Some(ready)) => {
                log::info(format!(
                    "ready for champion select: {id}, {} MB, in {:.1} s",
                    ready.size >> 20,
                    start.elapsed().as_secs_f64()
                ));
                app.ahead.keep(ready);
            }
            Ok(None) => {}
            Err(e) => log::info(format!("{id} can't be made ready for champion select: {e:#}")),
        }
    }
}
