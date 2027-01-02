//! Magnolia: a mod manager for League of Legends that puts mods into the game's own signed archives.
//!
//! - [`formats`]: the file formats of the game and of mods;
//! - [`game`]: the installed game: an index of its files, and which archives it loads together;
//! - [`catalog`]: older signed archives that can lend their room to mods;
//! - [`packing`]: making data fit a slot of an archive exactly;
//! - [`planning`]: deciding where every file of the mods goes;
//! - [`apply`]: writing it, and restoring the stock files;
//! - [`ui`]: the page the user sees, and what it does;
//! - [`log`]: a short record of all that, for reports.

pub mod apply;
pub mod art;
pub mod catalog;
mod files;
pub mod formats;
pub mod game;
pub mod log;
pub mod packing;
pub mod planning;
mod progress;
pub mod ui;

use std::path::PathBuf;

/// The folder with the library, the settings and the backups: `.state` beside the exe if there is one (a
/// portable copy), else [`user_state_dir`].
pub fn state_dir() -> PathBuf {
    let beside = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join(".state")));
    beside.filter(|dir| dir.is_dir()).or_else(user_state_dir).unwrap_or_else(|| PathBuf::from(".state"))
}

/// `%LOCALAPPDATA%\Magnolia`.
pub fn user_state_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|local| PathBuf::from(local).join("Magnolia"))
}
