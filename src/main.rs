#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod session_end;
mod single_instance;
mod win32;
mod window;

use magnolia::log;
use std::path::PathBuf;

fn main() {
    if let Some(code) = magnolia::ui::carousel::run_as_helper() {
        std::process::exit(code);
    }
    if !single_instance::claim_single_instance() {
        return;
    }
    let state_dir = magnolia::state_dir();
    log::open(&state_dir);
    log_crashes(log::path(&state_dir));
    let webview = wry::webview_version().unwrap_or_else(|e| format!("not found ({e})"));
    log::info(format!("Magnolia {} started, WebView2 {webview}", env!("CARGO_PKG_VERSION")));
    let app = magnolia::ui::start(&state_dir).expect("failed to start the local server");
    window::run(app)
}

/// Write every crash into the log. One that ends the app is said, too: its window would just be gone.
fn log_crashes(log_path: PathBuf) {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |crash| {
        log::error(crash);
        default(crash);
        if std::thread::current().name() == Some("main") {
            let path = log_path.to_string_lossy();
            win32::message_box(&format!("Magnolia has to close.\n\n{crash}\n\nThe log is in {path}"));
        }
    }));
}
