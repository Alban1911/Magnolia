//! Which stock files must follow a file that moves into a container.
//!
//! The rule rests on when the game loads each WAD ([`load_condition`]) and on the mount order: of
//! several copies of a path the later-mounted one wins, maps mount after the core WADs and
//! champions after maps.

use super::{wad_file_name, PlanEnv};
use crate::formats::wad::WadName;
use crate::game::index::GameIndex;
use crate::game::livecheck::is_boot_wad;
use crate::packing::pack::is_mode_map_wad;
use std::collections::BTreeSet;

/// When the game loads a WAD, derived from its install location (the same classification as the
/// slot collision policy, `pack::SlotUse`): `Some("champion x")` for champion WADs (only when x
/// plays), `Some("map mapNN")` for game-mode map WADs (only in that mode), `None` for WADs loaded
/// in every match.
pub(super) fn load_condition(index: &GameIndex, rel: &str) -> Option<String> {
    if let Some(c) = index.champion_of(rel) {
        return Some(format!("champion {c}"));
    }
    if is_mode_map_wad(rel) {
        return WadName::parse(rel).map(|n| format!("map {}", n.stem));
    }
    None
}

/// The file's own WAD and, for a localized WAD, its non-localized twin (localized WADs hold no
/// BINs; e.g. VO in `Ahri.fr_FR.wad.client` is named by `Ahri.wad.client` BINs): searched for
/// referrers even when no played mode mounts them.
pub(super) fn own_wads(env: &PlanEnv, wad_rel: &str) -> Vec<String> {
    let mut v = vec![wad_rel.to_string()];
    if let Some(n) = WadName::parse(wad_rel).filter(|n| n.locale.is_some()) {
        v.extend(env.index.rel(&format!("{}.wad.client", n.stem)).map(str::to_string));
    }
    v.retain(|w| !env.is_excluded(w));
    v
}

/// The WADs whose stock banks may load a relocated bank of `wad_rel` by its ID: its own WADs
/// ([`own_wads`]) and every other WAD that ships the same path under the same load condition.
pub(super) fn bank_search_wads(env: &PlanEnv, wad_rel: &str, path_hash: u64) -> Vec<String> {
    let mut wads = own_wads(env, wad_rel);
    let cond = load_condition(env.index, wad_rel);
    let same = |o: &&str| load_condition(env.index, o) == cond && !env.is_excluded(o);
    wads.extend(env.owners(path_hash).into_iter().filter(same).map(str::to_string));
    wads
}

/// What a relocation does with a stock file of `referrer` that names (a key of) a file of `owner`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RefRole {
    /// It loads the owner's copy whenever it is loaded: it must be rewritten (a BIN) or the
    /// relocation is impossible.
    Rewrite,
    /// It never loads the owner's copy (its own load condition ships the path, whose copy wins,
    /// or it is never loaded together with the owner): left alone.
    Ignore,
    /// It loads the owner's copy in some games only, and another copy (or nothing) in others: no
    /// rewrite reproduces that, so it is NOT rewritten. The relocation leaves the stock file in
    /// place, so it keeps showing the original (the same outcome as a non-BIN referrer, a warning).
    /// The text names it and why (`<label> (a BIN ...: not rewritten)`).
    /// Refused only where it would have to be rewritten anyway (a BIN rewritten for another moved
    /// file, a stock bank loading it by ID).
    Keep(String),
}

/// Why a BIN of the startup WAD ([`is_boot_wad`]) does not follow a move.
pub(super) fn boot_keep(referrer_label: &str) -> String {
    format!("{referrer_label} (read at game startup, before any container is mounted: not rewritten)")
}

/// The copies of `keys` the WADs loaded exactly when `referrer_rel` is ship (a champion's or a
/// map's own ones; empty for a WAD of every game): the copy a BIN of `referrer_rel` loads.
pub(super) fn own_copies(env: &PlanEnv, keys: &[u64], referrer_rel: &str) -> Vec<(String, u64)> {
    let Some(d) = load_condition(env.index, referrer_rel) else { return Vec::new() };
    keys.iter()
        .flat_map(|&k| env.owners(k).into_iter().map(move |h| (h, k)))
        .filter(|(h, _)| load_condition(env.index, h).as_ref() == Some(&d))
        .map(|(h, k)| (h.to_string(), k))
        .collect()
}

/// [`referrer_role_in`] for a file whose other copies the mod leaves alone.
pub(super) fn referrer_role(
    env: &PlanEnv,
    owner_rel: &str,
    keys: &[u64],
    referrer_rel: &str,
    referrer_label: &str,
) -> RefRole {
    referrer_role_in(env, owner_rel, keys, referrer_rel, referrer_label, &|_, _| false)
}

/// THE referrer rule of relocations. With `C` the owner WAD's load condition ([`load_condition`])
/// and `D` the referrer's:
/// - the referrer is in the startup WAD ([`is_boot_wad`]): keep (it is read before any container is
///   mounted);
/// - `D == C` (the owner itself, its locale twin, any WAD loaded exactly when it is): rewrite;
/// - `D` is a champion or map whose own WADs ship one of `keys`: its copy wins, ignore;
/// - `C` is every game: the referrer always resolves the owner's copy, rewrite;
/// - `D` is every game, `C` a champion or map: rewrite when only `C`'s WADs ship the path, or every
///   other copy gets the same content from the mod (`same(WAD, path hash)`), so the referrer can
///   resolve nothing else; else keep (when `C` is not in the game the referrer resolves another
///   copy, a rewrite cannot keep that: it stays on the stock copy);
/// - two different maps are never loaded together: ignore;
/// - otherwise (another champion, or a map and a champion): loaded together in some games only,
///   keep.
pub(super) fn referrer_role_in(
    env: &PlanEnv,
    owner_rel: &str,
    keys: &[u64],
    referrer_rel: &str,
    referrer_label: &str,
    same: &dyn Fn(&str, u64) -> bool,
) -> RefRole {
    if is_boot_wad(referrer_rel) {
        return RefRole::Keep(boot_keep(referrer_label));
    }
    let c = load_condition(env.index, owner_rel);
    let d = load_condition(env.index, referrer_rel);
    if c == d {
        return RefRole::Rewrite;
    }
    if !own_copies(env, keys, referrer_rel).is_empty() {
        return RefRole::Ignore;
    }
    let Some(c) = c else { return RefRole::Rewrite };
    let Some(d) = d else {
        let others: BTreeSet<&str> = keys
            .iter()
            .flat_map(|&k| env.owners(k).into_iter().map(move |h| (h, k)))
            .filter(|(h, k)| load_condition(env.index, h).as_ref() != Some(&c) && !same(h, *k))
            .map(|(h, _)| h)
            .collect();
        if others.is_empty() {
            return RefRole::Rewrite;
        }
        return RefRole::Keep(format!(
            "{referrer_label} (a BIN loaded in every game, also in games without {c}, where it uses the copy {} ship(s): not rewritten)",
            others.iter().take(3).map(|w| wad_file_name(w)).collect::<Vec<_>>().join(", ")
        ));
    };
    if c.starts_with("map ") && d.starts_with("map ") {
        return RefRole::Ignore;
    }
    RefRole::Keep(format!("{referrer_label} (a BIN of {d}, loaded with {c} in some games only: not rewritten)"))
}
