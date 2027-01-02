//! Getting `magnolia_client.dll` into the League client while Magnolia is open.
//!
//! Windows starts the DLL in place of the client as long as it is registered ([`registry`]), which takes an
//! administrator. A second Magnolia with those rights ([`guard`]) registers it, and takes it out again when this
//! one ends, however it ends. To get the DLL into a client that is open already, and out of it again, the window of the
//! client starts again ([`client`]).

mod client;
mod guard;
mod registry;

pub use guard::run_as_helper;
pub(in crate::ui) use guard::Guard;
pub(in crate::ui) use registry::Registered;

use crate::ui::state::SharedApp;
use anyhow::Result;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// In lower case.
const DLL_NAME: &str = "magnolia_client.dll";

/// Our DLL, if it is where it belongs: beside the exe.
pub(in crate::ui) fn dll() -> Option<PathBuf> {
    let dll = std::env::current_exe().ok()?.with_file_name(DLL_NAME);
    dll.is_file().then_some(dll)
}

/// What is registered for the League client.
pub(in crate::ui) fn registered() -> Registered {
    registry::LEAGUE_CLIENT.registered(&dll().unwrap_or_default())
}

/// Register the DLL for as long as the result lives. Asks for an administrator.
pub(super) fn register() -> Result<Guard> {
    guard::start()
}

/// Take out what a crash of the whole PC left. Asks for an administrator.
pub(super) fn clean_up() -> Result<()> {
    guard::clean_up()
}

/// How often the League client is asked what the player is at.
const LOOK_EVERY: Duration = Duration::from_secs(3);

fn game_dir(app: &SharedApp) -> PathBuf {
    PathBuf::from(&app.settings.lock().unwrap().game_dir)
}

/// Get the DLL into a client that was open before, in the background: its window starts again, once, and only when the
/// player is not in the middle of something. Given up when the DLL is no longer registered.
pub(super) fn bring_in(app: Arc<SharedApp>) {
    thread::spawn(move || {
        let Some(dll) = dll() else { return };
        while super::is_registered(&app) {
            match client::window(&game_dir(&app), client::Goal::With(&dll)) {
                client::Window::Fine => return,
                client::Window::Idle(windows) => return client::start_again(&windows, "for champion select"),
                client::Window::Busy | client::Window::Silent => thread::sleep(LOOK_EVERY),
            }
        }
    });
}

/// Get the DLL out of the client in the same way, after it was taken out of the registry. Given up when it is registered
/// again.
pub(in crate::ui) fn take_out(app: Arc<SharedApp>) {
    thread::spawn(move || {
        while !super::is_registered(&app) {
            match client::window(&game_dir(&app), client::Goal::Without) {
                client::Window::Fine => return,
                client::Window::Idle(windows) => return client::start_again(&windows, "without Magnolia"),
                client::Window::Busy | client::Window::Silent => thread::sleep(LOOK_EVERY),
            }
        }
    });
}

/// Whether the DLL is in a client that is open.
pub(super) fn is_in_client() -> bool {
    client::has_dll()
}

/// Wait until the window of the client can start again, for as long as `wait` says to go on. `false`: it does not any
/// more. A client that gives no answer is not waited for.
pub(super) fn wait_for_idle(app: &SharedApp, wait: impl Fn() -> bool) -> bool {
    const PART: Duration = Duration::from_millis(250);
    let mut unanswered = 0;
    while wait() {
        match client::window(&game_dir(app), client::Goal::Without) {
            client::Window::Fine | client::Window::Idle(_) => return true,
            client::Window::Silent if unanswered == 3 => return true,
            client::Window::Silent => unanswered += 1,
            client::Window::Busy => unanswered = 0,
        }
        let mut waited = Duration::ZERO;
        while waited < LOOK_EVERY && wait() {
            thread::sleep(PART);
            waited += PART;
        }
    }
    false
}

/// Start the window of the client again without the DLL, if that can be done right now.
pub(super) fn take_out_now(app: &SharedApp) {
    if let client::Window::Idle(windows) = client::window(&game_dir(app), client::Goal::Without) {
        client::start_again(&windows, "without Magnolia");
    }
}
