//! Custom skins in the champion select of the League client: the player picks one there, and only that one goes into
//! the game.
//!
//! - [`hook`] gets `magnolia_client.dll` into the client while Magnolia is open;
//! - [`index`] is what it offers there, with the pictures of [`assets`];
//! - [`pipe`] is how it asks, [`events`] what it is answered;
//! - [`ahead`] makes the skins ready before one is picked.

mod ahead;
mod assets;
mod events;
pub(super) mod hook;
mod index;
mod pipe;

pub(super) use ahead::Ahead;
pub(super) use assets::{
    art_status, migrate_custom_art, read_effective_art, remove_mod_art, reset_custom_art, save_custom_art, warm_async,
    ArtKind,
};
pub use hook::run_as_helper;
pub(super) use hook::Guard;
pub(super) use index::refresh_index;
pub(super) use pipe::Server;

use super::state::SharedApp;
use crate::log;
use anyhow::{bail, Result};
use hook::Registered;
use std::path::Path;
use std::sync::{Arc, TryLockError};

/// The custom skin that is picked in champion select.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct CarouselPick {
    pub(super) mod_id: String,
    pub(super) champion_id: i64,
    /// Riot's number of the game it was picked for. 0: it has none, like a practice game.
    pub(super) game_id: i64,
}

/// Whether the DLL is registered for the League client by this Magnolia.
pub(super) fn is_registered(app: &SharedApp) -> bool {
    app.carousel_guard.lock().unwrap().as_ref().is_some_and(Guard::is_alive)
}

/// Offer the custom skins in the League client, until [`deactivate`]. Asks for an administrator.
pub(super) fn activate(app: &Arc<SharedApp>) -> Result<()> {
    // One after the other: two would ask twice.
    let _alone = app.carousel_hook_lock.lock().unwrap_or_else(|p| p.into_inner());
    if let Registered::Foreign(other) = hook::registered() {
        bail!("Another tool is registered for the League client ({other}). Turn it off first.");
    }
    if hook::dll().is_none() {
        bail!("magnolia_client.dll is missing. Install Magnolia again.");
    }
    // Before the client starts: without an answer, the DLL leaves it alone.
    listen(app)?;
    if !is_registered(app) {
        match hook::register() {
            Ok(guard) => *app.carousel_guard.lock().unwrap() = Some(guard),
            Err(e) => {
                *app.carousel_pipe.lock().unwrap() = None;
                return Err(e);
            }
        }
        log::info("registered for the League client until Magnolia closes");
    }
    warm_async(app.clone());
    hook::bring_in(app.clone());
    Ok(())
}

/// Answer the DLL from now on.
pub(super) fn listen(app: &Arc<SharedApp>) -> Result<()> {
    let mut pipe = app.carousel_pipe.lock().unwrap();
    if pipe.is_none() {
        let answering = app.clone();
        *pipe = Some(Server::start(&pipe_name(&app.state_dir), move |question| events::answer(&answering, question))?);
    }
    Ok(())
}

/// Stop answering the DLL, which shows the client as it is then, and take it out of the registry. In a client that is
/// open it stays, asleep: see [`hook::take_out`] and [`leave`]. `clean_up`: also what a crash of the PC left, which asks for an
/// administrator.
pub(super) fn deactivate(app: &SharedApp, clean_up: bool) -> Result<()> {
    let _alone = match app.carousel_hook_lock.try_lock() {
        Ok(alone) => alone,
        Err(TryLockError::Poisoned(p)) => p.into_inner(),
        // It waits for the user to give their permission. Closing does not wait for that: the helper ends by itself.
        Err(TryLockError::WouldBlock) => bail!("Champion select is being turned on or off already."),
    };
    // Not while holding the lock: an answer may be under way.
    let pipe = app.carousel_pipe.lock().unwrap().take();
    drop(pipe);
    *app.carousel_pick.lock().unwrap() = None;
    app.ahead.stop();
    index::clear_index(app);
    let guard = app.carousel_guard.lock().unwrap().take();
    if let Some(guard) = guard.filter(Guard::is_alive) {
        guard.stop().inspect_err(|e| log::warn(format!("still registered for the League client: {e:#}")))?;
        log::info("no longer registered for the League client");
    } else if clean_up && matches!(hook::registered(), Registered::Ours | Registered::Stale) {
        hook::clean_up()?;
        log::info("took out what was left registered for the League client");
    }
    Ok(())
}

/// Whether the DLL has to leave the League client before the app closes.
pub(super) fn has_to_leave() -> bool {
    hook::is_in_client()
}

/// Before the app closes: [`deactivate`], and get the DLL out of the client. A player in a queue, champion select or match
/// is waited for, for as long as `wait` says to go on. `false`: it does not any more, and nothing was changed.
pub(super) fn leave(app: &SharedApp, wait: impl Fn() -> bool) -> bool {
    if !hook::wait_for_idle(app, wait) {
        return false;
    }
    let _ = deactivate(app, false);
    hook::take_out_now(app);
    true
}

/// One for each library: a portable copy has its own. The DLL makes up the same name
/// (`crates/client-hook/src/pipe.rs`).
pub(super) fn pipe_name(state_dir: &Path) -> String {
    let dir = state_dir.to_string_lossy();
    let dir = dir.trim_start_matches(r"\\?\").trim_end_matches(['\\', '/']).to_ascii_lowercase();
    format!(r"\\.\pipe\MagnoliaCarousel_{:016x}", xxhash_rust::xxh64::xxh64(dir.as_bytes(), 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same as in the test of the DLL.
    #[test]
    fn the_dll_finds_the_pipe() {
        let name = pipe_name(Path::new(r"\\?\C:\Users\Test\AppData\Local\Magnolia\"));
        assert_eq!(name, pipe_name(Path::new(r"c:\users\test\appdata\local\magnolia")));
        assert_eq!(name, r"\\.\pipe\MagnoliaCarousel_5d9819cc085712ee");
    }
}
