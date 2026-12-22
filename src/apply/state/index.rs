//! The index of the install while mods are applied: what planning reads as stock.

use super::{load_state, read_state_lenient, ActiveState, ReplacedWadBackup};
use crate::files::norm_path;
use crate::game::index::GameIndex;
use anyhow::{bail, Result};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// The index of the install at `game_dir` reading STOCK content: every slot an active mod of
/// `state` overwrote (stub, rewritten BIN, in-place file) is read from its original bytes, so
/// references, "identical to stock" checks and BIN rewrites never start from another mod's output.
pub(crate) fn stock_index_with(game_dir: &Path, state: Option<&ActiveState>) -> Result<GameIndex> {
    let index = GameIndex::build(game_dir)?;
    Ok(match state {
        Some(st) => {
            let mounted: Vec<&str> = st.replaced_wads.iter().map(|rw| rw.target_rel.as_str()).collect();
            index.with_original_chunks(st.original_chunks()?).known_stock(&mounted)
        }
        None => index.known_stock::<&str>(&[]),
    })
}

/// [`stock_index_with`] for the state in `state_dir` (none applied: the plain index). For callers
/// that plan while mods are active (the solver's conditions). Fails on a damaged state, a missing
/// or damaged slot backup, or a state recorded for another League folder.
pub fn stock_index(game_dir: &Path, state_dir: &Path) -> Result<GameIndex> {
    stock_index_with(game_dir, state_for(game_dir, state_dir)?.as_ref())
}

/// [`stock_index`] of the install as it is without any mod of ours: the WADs our containers are mounted
/// over are read from their backups too. It stays true once the mods are gone, so a whole stack can be
/// planned before a single file changes.
pub(crate) fn pristine_index(game_dir: &Path, state_dir: &Path) -> Result<GameIndex> {
    let state = state_for(game_dir, state_dir)?;
    let index = stock_index_with(game_dir, state.as_ref())?;
    // The first container over a WAD has the stock file.
    let mut stock: BTreeMap<String, &ReplacedWadBackup> = BTreeMap::new();
    for rw in state.iter().flat_map(|st| &st.replaced_wads) {
        let first = stock.entry(norm_path(&rw.target_rel)).or_insert(rw);
        if rw.seq < first.seq {
            *first = rw;
        }
    }
    let files =
        stock.into_values().map(|rw| (rw.target_rel.replace('\\', "/"), PathBuf::from(&rw.backup_path))).collect();
    Ok(index.with_original_wads(files)?.known_stock::<&str>(&[]))
}

/// The state in `state_dir`, refused when it was recorded for another League folder than `game_dir`.
fn state_for(game_dir: &Path, state_dir: &Path) -> Result<Option<ActiveState>> {
    let state = load_state(state_dir)?;
    if let Some(msg) = state.as_ref().and_then(|st| other_game_dir(st, game_dir)) {
        bail!(msg);
    }
    Ok(state)
}

/// Whether `a` and `b` name the same folder (canonical paths when both resolve, else a
/// case-insensitive comparison with `/` separators and no trailing separator).
pub(super) fn same_dir(a: &Path, b: &Path) -> bool {
    if let (Ok(x), Ok(y)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return x == y;
    }
    let n = |p: &Path| norm_path(&p.to_string_lossy()).trim_end_matches('/').to_string();
    n(a) == n(b)
}

/// The refusal when `state` was applied to another League folder than `game_dir`: two installs
/// must never be mixed (backups of one restored into the other).
pub(super) fn other_game_dir(state: &ActiveState, game_dir: &Path) -> Option<String> {
    (!state.game_dir.is_empty() && !same_dir(Path::new(&state.game_dir), game_dir)).then(|| {
        format!(
            "Mods are applied to another League folder ({}), not {}: restore them first (Stop patcher), or set the League folder back.",
            state.game_dir,
            game_dir.display()
        )
    })
}

/// `Some(message)` when the mods recorded in `state_dir` were applied to another League folder
/// than `game_dir` (the setting changed while mods were applied). The GUI restores the recorded
/// folder before applying anything to the new one.
pub(crate) fn applied_to_other_game_dir(state_dir: &Path, game_dir: &Path) -> Option<String> {
    read_state_lenient(state_dir).and_then(|st| other_game_dir(&st, game_dir))
}
