//! What the window shows and what a click in it does: a small HTTP server on 127.0.0.1 that serves the page
//! (`page/`) and answers its requests.
//!
//! - [`http`] reads requests and writes answers, [`routes`] says what each of them does;
//! - [`state`] is what the app knows while it runs, [`startup`] loads it, [`view`] is what the page gets of it;
//! - [`library`], [`preview`] and [`settings`]: the user's mods, their pictures, the user's choices;
//! - [`jobs`] run in the background: [`sync`] brings the game to the mods that are turned on, [`containers`]
//!   checks the container catalog; [`checks`] looks which mods can be installed;
//! - [`messages`] and [`notes`] put technical errors and warnings into plain words.

mod checks;
mod containers;
mod dialogs;
mod http;
mod jobs;
mod library;
mod messages;
mod notes;
mod preview;
mod routes;
mod settings;
mod startup;
mod state;
mod sync;
mod view;

#[cfg(test)]
mod tests;

use anyhow::{Context, Result};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::thread;

/// Start the server in the background and return the address of its page.
pub fn start(state_dir: &Path) -> Result<String> {
    let app = Arc::new(startup::open(state_dir)?);
    // In the background: check the container catalog again if the game changed, then look at the mods of
    // the library so that turning one on is quick.
    let checked = app.clone();
    thread::spawn(move || containers::check_catalog(checked));
    startup::adopt_applied_mods(&app);

    let listener = TcpListener::bind(("127.0.0.1", 0)).context("failed to open a local port")?;
    let url = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let app = app.clone();
            thread::spawn(move || http::serve(&stream, &app.token, |request| routes::answer(&app, request)));
        }
    });
    Ok(url)
}
