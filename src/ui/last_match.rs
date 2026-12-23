//! What League's own log says about the last match with mods: how it ended, and its errors.

use super::state::SharedApp;
use crate::apply::state::{is_league_running, load_state, read_mods_in_game};
use crate::log;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// Last line of the log of a match that was closed as usual.
const LAST_LINE: &str = "r3dRenderLayer::Close() exit";
/// An error that every match has, with mods or not.
const ALWAYS_THERE: &str = "BuffHashMap::HashToName";
/// Most errors written about a match.
const MAX_ERRORS: usize = 5;

/// Write how the last match with the mods that are in the game went into the log, once.
pub(super) fn note_last_match(app: &SharedApp) {
    let Ok(Some(state)) = load_state(&app.state_dir) else { return };
    let mods = read_mods_in_game(&app.state_dir).len();
    let league = PathBuf::from(&app.settings.lock().unwrap().game_dir);
    let Some(file) = league.parent().and_then(newest_game_log) else { return };
    let played = fs::metadata(&file).and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
    if mods == 0 || played < UNIX_EPOCH + Duration::from_secs(state.applied_at_unix) || is_league_running() {
        return;
    }
    // Its folder is named after the time it started.
    let when = file.parent().and_then(Path::file_name).unwrap_or_default().to_string_lossy();
    let start = format!("match of {when}");
    if fs::read_to_string(log::path(&app.state_dir)).is_ok_and(|said| said.contains(&start)) {
        return;
    }
    let Ok(text) = fs::read(&file) else { return };
    let (ended, errors) = read_game_log(&String::from_utf8_lossy(&text));
    let end = if ended { "ended normally" } else { "did not end normally: a crash, or League was closed by force" };
    let line = format!("{start}, {mods} mod(s) in the game: {end}");
    if ended {
        log::info(line);
    } else {
        log::error(line);
    }
    errors.iter().for_each(|e| log::warn(format!("League said: {e}")));
}

/// `Logs\GameLogs\<time>\<time>_r3dlog.txt` of the last match, in the folder of League.
fn newest_game_log(league: &Path) -> Option<PathBuf> {
    let folders = fs::read_dir(league.join("Logs").join("GameLogs")).ok()?.flatten();
    let newest = folders.filter(|f| f.path().is_dir()).max_by_key(|f| f.file_name())?;
    let mut files = fs::read_dir(newest.path()).ok()?.flatten().map(|f| f.path());
    files.find(|f| f.to_string_lossy().ends_with("_r3dlog.txt"))
}

/// Whether the match of the League log `text` was closed as usual, and its errors, each once.
///
/// A line is `<seconds>|<level>| <text>`; a long message goes on in lines without that start. The checks of
/// the game's files say *FATAL ERROR - Installation is corrupt*, with the file and its checksums.
pub(super) fn read_game_log(text: &str) -> (bool, Vec<String>) {
    let mut messages: Vec<(bool, String)> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut parts = line.splitn(3, '|');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(time), Some(level), Some(said)) if time.trim().parse::<f64>().is_ok() => {
                let bad = level.trim() == "ERROR" || said.contains("FATAL ERROR") || said.contains("is corrupt");
                messages.push((bad, said.trim().to_string()));
            }
            _ => {
                if let Some((bad, said)) = messages.last_mut() {
                    *bad |= line.contains("FATAL ERROR") || line.contains("is corrupt");
                    said.push('\n');
                    said.push_str(line);
                }
            }
        }
    }
    let ended = messages.last().is_some_and(|(_, said)| said.contains(LAST_LINE));
    let mut errors: Vec<String> = Vec::new();
    for (_, said) in messages.into_iter().filter(|(bad, said)| *bad && !said.contains(ALWAYS_THERE)) {
        if errors.len() < MAX_ERRORS && !errors.contains(&said) {
            errors.push(said);
        }
    }
    (ended, errors)
}
