//! Windows shuts down, restarts or signs the user out while Magnolia is open.
//!
//! It asks each window whether it may (`WM_QUERYENDSESSION`), then says that it does (`WM_ENDSESSION`) and
//! waits for the answer. The patcher is stopped before the second one. After 5 seconds Windows shows what it
//! waits for, and the user can go on without; the next start of Magnolia then puts the files back.

use crate::win32::{is_shown, show, wide, SW_SHOWMINNOACTIVE};
use magnolia::log;
use magnolia::ui::{App, Stopped};
use std::time::{Duration, Instant};

/// How long a match may take to end: Windows closes it first ([`LAST_TO_CLOSE`]).
const MATCH_ENDS_IN: Duration = Duration::from_secs(20);
/// Programs are closed from 0x3FF down to 0x100; most, League too, are at 0x280.
const LAST_TO_CLOSE: u32 = 0x100;

type WindowProc = unsafe extern "system" fn(isize, u32, usize, isize, usize, usize) -> isize;

#[link(name = "comctl32")]
extern "system" {
    fn SetWindowSubclass(window: isize, proc: WindowProc, id: usize, data: usize) -> i32;
    fn DefSubclassProc(window: isize, message: u32, wparam: usize, lparam: isize) -> isize;
}
#[link(name = "user32")]
extern "system" {
    fn ShutdownBlockReasonCreate(window: isize, reason: *const u16) -> i32;
    fn ShutdownBlockReasonDestroy(window: isize) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn SetProcessShutdownParameters(level: u32, flags: u32) -> i32;
}

/// Stop the patcher of `app` before Windows ends the session of `window`, a window of this thread.
pub fn watch(window: isize, app: App) {
    let app: &'static App = Box::leak(Box::new(app));
    // SAFETY: the window belongs to this thread and `on_message` has the expected signature. Its data, the
    // app, is never freed.
    unsafe {
        SetProcessShutdownParameters(LAST_TO_CLOSE, 0);
        SetWindowSubclass(window, on_message, 1, app as *const App as usize);
    }
}

unsafe extern "system" fn on_message(
    window: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    app: usize,
) -> isize {
    const WM_QUERYENDSESSION: u32 = 0x11;
    const WM_ENDSESSION: u32 = 0x16;
    // SAFETY: `watch` passed a reference that lives as long as the process.
    let app = unsafe { &*(app as *const App) };
    match message {
        WM_QUERYENDSESSION => {
            if app.has_to_stop() {
                let reason = wide("Putting League's original files back…");
                // SAFETY: a window of this thread and a zero-terminated string that outlives the call.
                unsafe { ShutdownBlockReasonCreate(window, reason.as_ptr()) };
            }
            1
        }
        WM_ENDSESSION => {
            if wparam != 0 {
                app.leave_champ_select();
                if app.has_to_stop() {
                    log::info("Windows closes: stopping the patcher first");
                    // Windows does not wait for a program without a visible window.
                    if !is_shown(window) {
                        show(window, SW_SHOWMINNOACTIVE);
                    }
                    let since = Instant::now();
                    if app.stop(|| since.elapsed() < MATCH_ENDS_IN) != Stopped::Yes {
                        log::error("the patcher could not be stopped: the next start does it");
                    }
                }
                log::info("closed by Windows");
            }
            // SAFETY: a window of this thread.
            unsafe { ShutdownBlockReasonDestroy(window) };
            0
        }
        // SAFETY: what Windows called this with.
        _ => unsafe { DefSubclassProc(window, message, wparam, lparam) },
    }
}
