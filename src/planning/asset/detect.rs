//! Detecting the skin BINs a mod ships and the skins they belong to.

use crate::files::norm_path;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{is_prop_like, path_strings};
use crate::formats::wad::{self, WadName};
use crate::game::index::GameIndex;
use rayon::prelude::*;
use std::collections::{BTreeSet, HashMap};

/// A character skin BIN (`data/characters/<character>/skins/skin<N>.bin`) found in a mod.
///
/// A champion WAD holds the skin BINs of its main character and of its sub-characters (Annie's
/// `annietibbers`, Zed's `zedshadow`, Gnar's `gnarbig`, ...): all of them belong to the skin part
/// of the WAD that ships them ([`DetectedSkinBin::champion`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedSkinBin {
    /// Lowercase name of the champion WAD that owns the BIN (the skin part's key), e.g. `zed`.
    pub champion: String,
    /// Lowercase character folder name of the BIN's path, e.g. `zed` or `zedshadow`.
    pub character: String,
    /// Skin number `N` of `skinN.bin`.
    pub skin_id: u32,
    /// Index into `LoadedMod::entries`.
    pub entry_index: usize,
}

/// Highest skin id probed when a skin BIN only has a path hash (no plaintext name).
/// Riot skin numbers are the low three digits of `champion_id * 1000 + n`, so they stay below 1000.
pub const MAX_PROBED_SKIN_ID: u32 = 999;

/// `data/characters/<character>/skins/skin<id>.bin`.
pub fn skin_bin_path(character: &str, id: u32) -> String {
    format!("data/characters/{}/skins/skin{id}.bin", character.to_ascii_lowercase())
}

/// Find every character skin BIN in a mod, for any number of champions, without an install
/// (see [`detect_skin_bins_with`]).
pub fn detect_skin_bins(loaded: &LoadedMod) -> Vec<DetectedSkinBin> {
    detect_skin_bins_with(loaded, None)
}

/// Find every character skin BIN in a mod and the champion WAD each belongs to.
///
/// A BIN counts when it is a PROP/PTCH file whose path is `data/characters/<c>/skins/skin<N>.bin`:
/// its plaintext hint says so, or its path hash equals that path for some `N <=`
/// [`MAX_PROBED_SKIN_ID`] and a character `<c>` the mod names: the stem of the (non-localized) WAD
/// it lives in, or a character folder that appears in the mod's paths or BIN strings
/// (`characters/<c>/...`).
///
/// The owner (the part the BIN belongs to) comes from the data: with an install, the installed
/// champion WAD that ships the character's skin BINs (the mod's own WAD first, then the one named
/// after the character, then any); without one, or for a character no champion WAD ships, the
/// mod's WAD when it names a WAD, else the character itself. Never from a list of names.
/// Sorted by (champion, character, skin_id, entry_index).
pub fn detect_skin_bins_with(loaded: &LoadedMod, index: Option<&GameIndex>) -> Vec<DetectedSkinBin> {
    let ids_of = |character: &str| -> HashMap<u64, u32> {
        (0..=MAX_PROBED_SKIN_ID).map(|id| (wad::path_hash(&skin_bin_path(character, id)), id)).collect()
    };
    // (entry, character, id) found by hint or among the paths of the WAD's own character.
    let mut found: Vec<(usize, String, u32)> = Vec::new();
    let mut hash_only: Vec<usize> = Vec::new();
    let mut own_ids: HashMap<String, HashMap<u64, u32>> = HashMap::new();
    for (idx, e) in loaded.entries.iter().enumerate() {
        if !is_prop_like(&e.data) {
            continue;
        }
        if let Some((character, skin_id)) = e.path_hint.as_deref().and_then(parse_skin_bin_path) {
            found.push((idx, character, skin_id));
            continue;
        }
        let Some(name) = WadName::parse(&e.wad).filter(|n| n.locale.is_none()) else {
            continue;
        };
        let ids = own_ids.entry(name.stem.clone()).or_insert_with(|| ids_of(&name.stem));
        match ids.get(&e.path_hash) {
            Some(&skin_id) => found.push((idx, name.stem.clone(), skin_id)),
            None if e.path_hint.is_none() => hash_only.push(idx),
            None => {}
        }
    }
    // Hash-only BINs of sub-characters: probe the character folders the mod itself names.
    if !hash_only.is_empty() {
        let probes: Vec<(String, HashMap<u64, u32>)> = named_characters(loaded)
            .into_iter()
            .filter(|c| !own_ids.contains_key(c))
            .map(|c| (c.clone(), ids_of(&c)))
            .collect();
        for idx in hash_only {
            let h = loaded.entries[idx].path_hash;
            if let Some((c, &id)) = probes.iter().find_map(|(c, ids)| ids.get(&h).map(|id| (c, id))) {
                found.push((idx, c.clone(), id));
            }
        }
    }

    let mut owners: HashMap<(String, String), Option<String>> = HashMap::new();
    let mut out: Vec<DetectedSkinBin> = found
        .into_iter()
        .filter_map(|(idx, character, skin_id)| {
            let wad = &loaded.entries[idx].wad;
            let champion = owners
                .entry((character.clone(), wad.clone()))
                .or_insert_with(|| skin_owner(&character, skin_id, wad, index))
                .clone()?;
            Some(DetectedSkinBin { champion, character, skin_id, entry_index: idx })
        })
        .collect();
    out.sort_by(|a, b| {
        (&a.champion, &a.character, a.skin_id, a.entry_index).cmp(&(
            &b.champion,
            &b.character,
            b.skin_id,
            b.entry_index,
        ))
    });
    out
}

/// `(character, N)` of a path `data/characters/<character>/skins/skin<N>.bin`.
fn parse_skin_bin_path(path: &str) -> Option<(String, u32)> {
    let path = norm_path(path);
    let (character, file) = path.strip_prefix("data/characters/")?.split_once('/')?;
    let id = file.strip_prefix("skins/skin")?.strip_suffix(".bin")?;
    if character.is_empty() || id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((character.to_string(), id.parse().ok()?))
}

/// Adds the character folders (`characters/<c>/`) `path` names to `out`.
pub fn characters_in(path: &str, out: &mut BTreeSet<String>) {
    let path = norm_path(path);
    let mut rest = path.as_str();
    while let Some((_, after)) = rest.split_once("characters/") {
        rest = after;
        let Some((c, _)) = rest.split_once('/') else { break };
        if !c.is_empty() && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && !out.contains(c) {
            out.insert(c.to_string());
        }
    }
}

/// The character folders the mod's paths and BIN strings name.
fn named_characters(loaded: &LoadedMod) -> BTreeSet<String> {
    let named: Vec<BTreeSet<String>> = loaded
        .entries
        .par_iter()
        .map(|e| {
            let mut out = BTreeSet::new();
            e.path_hint.iter().for_each(|p| characters_in(p, &mut out));
            if is_prop_like(&e.data) {
                path_strings(&e.data).for_each(|s| characters_in(s, &mut out));
            }
            out
        })
        .collect();
    named.into_iter().flatten().collect()
}

/// The champion WAD (lowercase stem) whose skin part a skin BIN of `character` shipped in the mod
/// WAD `mod_wad` belongs to (see [`detect_skin_bins_with`]). `None` when an install is given, no
/// champion WAD of it ships skin BINs of `character` and `character` is not the mod WAD's own
/// (a sub-character the game never loads: not a skin BIN, the file rules apply to it).
fn skin_owner(character: &str, skin_id: u32, mod_wad: &str, index: Option<&GameIndex>) -> Option<String> {
    let mod_stem = WadName::parse(mod_wad).filter(|n| n.locale.is_none()).map(|n| n.stem);
    if let Some(ix) = index {
        let ships = |wad_file: &str| -> bool {
            let Some(rel) = ix.rel(wad_file).filter(|r| ix.is_champion_wad(r)) else { return false };
            let Ok(toc) = ix.toc(rel) else { return false };
            toc.contains(wad::path_hash(&skin_bin_path(character, skin_id)))
                || (0..=MAX_PROBED_SKIN_ID).any(|i| toc.contains(wad::path_hash(&skin_bin_path(character, i))))
        };
        if let Some(stem) = &mod_stem {
            if ships(&format!("{stem}.wad.client")) {
                return Some(stem.clone());
            }
        }
        if ships(&format!("{character}.wad.client")) {
            return Some(character.to_string());
        }
        let mut owners: Vec<String> = ix
            .owners_of(wad::path_hash(&skin_bin_path(character, skin_id)))
            .into_iter()
            .filter(|r| ix.is_champion_wad(r))
            .filter_map(|r| WadName::parse(r).map(|n| n.stem))
            .collect();
        owners.sort();
        if let Some(o) = owners.into_iter().next() {
            return Some(o);
        }
        // Not shipped anywhere: the mod WAD's own character (e.g. a champion this install
        // lacks: its part reports it) stays a skin BIN; another character does not.
        return (mod_stem.as_deref() == Some(character) || mod_stem.is_none()).then(|| character.to_string());
    }
    Some(mod_stem.unwrap_or_else(|| character.to_string()))
}

/// One mod skin BIN per character of `champion`'s part, for the user's stock skin `skin_id`: the
/// character's `skin{skin_id}.bin` if the mod has it, else its lowest skin id. The main
/// character first, then the sub-characters by name.
pub fn chosen_skin_bins<'a>(bins: &'a [DetectedSkinBin], champion: &str, skin_id: u32) -> Vec<&'a DetectedSkinBin> {
    let mut chars: Vec<&str> = bins.iter().filter(|b| b.champion == champion).map(|b| b.character.as_str()).collect();
    chars.sort_by_key(|c| (*c != champion, *c));
    chars.dedup();
    chars
        .into_iter()
        .filter_map(|c| {
            let mut mine = bins.iter().filter(|b| b.champion == champion && b.character == c);
            let lowest = mine.clone().next()?;
            Some(mine.find(|b| b.skin_id == skin_id).unwrap_or(lowest))
        })
        .collect()
}
