//! What went wrong, in words for the page.

use super::library::LibraryMod;
use crate::apply::shaders::{NOT_SEARCHED, NO_SLOT};
use crate::planning::asset::NO_SUCH_SKIN;
use crate::planning::prepare::Repairs;
use crate::planning::stack_solver::open::UNREADABLE;
use crate::planning::stack_solver::pool::is_size_refusal;
use serde::Serialize;

pub(super) const LEAGUE_RUNS: &str = "League of Legends is running. Close the game first.";

/// The setting that lets a mod fit with smaller textures, as the page names it.
pub(super) const REDUCE_SETTING: &str = "Lower texture quality when a mod doesn't fit";

/// Something that went wrong.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct Problem {
    /// A sentence or two anyone can read.
    pub(super) text: String,
    /// The technical message behind it; empty when there is none.
    pub(super) details: String,
}

impl Problem {
    pub(super) fn plain(text: impl Into<String>) -> Self {
        Problem { text: text.into(), details: String::new() }
    }

    pub(super) fn new(text: impl Into<String>, e: &anyhow::Error) -> Self {
        Problem { text: text.into(), details: format!("{e:#}") }
    }

    /// Why a sync or a restore stopped.
    pub(super) fn stopped(e: &anyhow::Error) -> Self {
        match e.downcast_ref::<Plain>() {
            Some(p) => Problem::plain(p.0.clone()),
            None => {
                Problem::new("The game's files could not be changed. Close anything that uses them, then try again.", e)
            }
        }
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.details.as_str() {
            "" => f.write_str(&self.text),
            details => write!(f, "{} [{details}]", self.text),
        }
    }
}

/// An error whose message is meant to be read as it is.
#[derive(Debug)]
pub(super) struct Plain(pub(super) String);

impl std::fmt::Display for Plain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Plain {}

/// The setting that may lift a refusal for size, when it is off.
fn reduce_hint(allowed: bool) -> String {
    if allowed {
        return String::new();
    }
    format!(" Turning on \"{REDUCE_SETTING}\" in Settings may help.")
}

/// Why the mod `name` can't be installed, alone or with any other. `allowed`: its textures may be
/// made smaller.
pub(super) fn cannot_install(name: &str, e: &anyhow::Error, allowed: bool) -> Problem {
    let technical = format!("{e:#}");
    let why = if is_size_refusal(e) {
        format!("some of its files are too big for the space the game has.{}", reduce_hint(allowed))
    } else if technical.contains(NO_SLOT) {
        "it comes with its own custom shader, which is too big for the space the game has.".to_string()
    } else if technical.contains(NOT_SEARCHED) {
        "Magnolia could not read all of the game's files. Close anything that uses them, then turn it on again."
            .to_string()
    } else if technical.contains("custom shader '") {
        "it comes with its own custom shader, which is incomplete or made in a way Magnolia can't install.".to_string()
    } else if technical.contains(UNREADABLE) {
        "its file is damaged or missing. Remove it and import it again.".to_string()
    } else if technical.contains(NO_SUCH_SKIN) {
        "the game doesn't have the skin it is for.".to_string()
    } else {
        "Magnolia can't place some of its files without breaking something, so it left them all out.".to_string()
    };
    Problem { text: format!("{name} can't be installed: {why}"), details: technical }
}

/// What the card of a mod made for an older version of the game says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct Outdated {
    /// Nothing of it was left.
    pub(super) repaired: bool,
    pub(super) text: String,
}

/// Whether a mod was made for an older version of the game, by what was found in it. `at_first`: how many
/// files it counted on were missing when it was first looked at. That alone says nothing: its author may have
/// left them out.
pub(super) fn outdated(found: &Repairs, at_first: usize) -> Option<Outdated> {
    if found.done + found.left == 0 && found.missing <= at_first {
        return None;
    }
    let left = found.left + found.missing;
    let mut text = match left {
        0 => "Made for an older patch. Magnolia repairs it each time it installs it: nothing to do.".to_string(),
        _ => format!(
            "Made for an older patch. Magnolia repairs what it can, but {left} part{} of it no longer work{}: an \
             effect or a texture may be missing. Look for a newer version of the mod.",
            if left == 1 { "" } else { "s" },
            if left == 1 { "s" } else { "" },
        ),
    };
    match found.never_there {
        0 => {}
        1 => text += " It also names a file that was never in it: an effect may look incomplete.",
        n => text += &format!(" It also names {n} files that were never in it: an effect may look incomplete."),
    }
    Some(Outdated { repaired: left == 0, text })
}

/// Why the mod `name` was left out of a stack the others fit in.
pub(super) fn does_not_fit(name: &str, e: &anyhow::Error, allowed: bool) -> Problem {
    Problem::new(format!("{name} was turned off: there isn't enough room for it next to your other mods. Turn one of them off first.{}", reduce_hint(allowed)), e)
}

/// What the user should know when `older` was turned off for `newer`. `file`: something both change, as
/// each of them calls it.
pub(super) fn replaced(older: &LibraryMod, newer: &LibraryMod, file: [&str; 2]) -> String {
    let name = |f: &str| f.split(" (").next()?.rsplit('/').next().filter(|f| f.contains('.')).map(str::to_string);
    let same = match (&older.champion, &newer.champion) {
        (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => "both change the same champion".to_string(),
        _ => match file.into_iter().find_map(name) {
            Some(f) => format!("both change the same game file, {f}"),
            None => "both change the same game file".to_string(),
        },
    };
    format!("{} was turned off, because {} was turned on after it and {same}.", older.name, newer.name)
}

/// The same when they could be installed together, but for the room.
pub(super) fn no_room_with(older: &LibraryMod, newer: &LibraryMod) -> String {
    format!(
        "{} was turned off: there isn't enough room for it together with {}, which was turned on after it.",
        older.name, newer.name
    )
}

/// The note on the card of a mod that is installed as one with `others`.
pub(super) fn combined_with(others: &[&str]) -> String {
    format!("Combined with {}: they change the same game files.", others.join(", "))
}
