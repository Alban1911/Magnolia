//! Rebase custom-named mod WADs to the installed stock WADs they overlap with.
//!
//! Some `.fantome` archives created for CSLOL name their WAD folders after the mod rather than the
//! game's own WAD (for example `LeeSin_2018_By_Muhfack.wad.client` or `VO.wad.client`). CSLOL
//! resolves such folders by counting path-hash overlaps against the installed WADs. Doing the same
//! in memory on open lets every downstream pass (skin claiming, stock-slot matching, overrides,
//! category guessing) see the real target WAD without modifying the mod archive on disk.

use crate::files::norm_path;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::wad::WadName;
use crate::game::index::GameIndex;
use crate::game::livecheck::is_tft_wad;
use crate::planning::asset::with_path_locale;
use std::collections::{HashMap, HashSet};
use xxhash_rust::xxh64::xxh64;

/// Minimum share of matched entries (`best_votes / matched_entries`, in percent) that one stock
/// WAD must cover to claim an unknown WAD as a whole. Prevents collapsing a multi-WAD folder (e.g.
/// a combined `_RAW.wad.client` holding files from many champions) into a single WAD.
const MIN_DOMINANCE_PCT: u64 = 50;

/// Rebase entries of `loaded` whose WAD name is not installed in `index` (and is neither a
/// localized variant of an installed WAD nor a numbered map WAD) onto the stock WAD with the most
/// overlapping path hashes. `excluded` lists WADs whose on-disk TOC is not stock.
pub fn rebase_unknown_wads(loaded: &mut LoadedMod, index: &GameIndex, excluded: &[&str]) {
    if loaded.entries.is_empty() || index.wads().is_empty() {
        return;
    }

    let client_locale = index.detect_locale().map(|l| l.to_ascii_lowercase());
    let mut known_cache: HashMap<String, bool> = HashMap::new();
    let mut unknown_groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, e) in loaded.entries.iter().enumerate() {
        let known =
            *known_cache.entry(e.wad.clone()).or_insert_with(|| is_known_wad(&e.wad, client_locale.as_deref(), index));
        if !known {
            unknown_groups.entry(e.wad.clone()).or_default().push(i);
        }
    }
    if unknown_groups.is_empty() {
        return;
    }

    let excluded_ids: HashSet<u16> = excluded.iter().filter_map(|w| index.id_of(w)).collect();
    let wads = index.wads();
    let mut votes: Vec<u32> = vec![0; wads.len()];
    let mut unique_votes: Vec<u32> = vec![0; wads.len()];
    let mut touched: Vec<u16> = Vec::new();
    let mut plan: Vec<(String, String, Vec<usize>)> = Vec::new();

    for (wad_name, idxs) in unknown_groups {
        touched.clear();
        let mut matched: u64 = 0;

        for &i in &idxs {
            let e = &loaded.entries[i];
            let owners = entry_owners(e.path_hash, e.path_hint.as_deref(), client_locale.as_deref(), index);
            let valid_count = owners.iter().filter(|w| !excluded_ids.contains(w)).count();
            if valid_count == 0 {
                continue;
            }
            matched += 1;
            let is_unique = valid_count == 1;
            for &w in owners {
                if excluded_ids.contains(&w) {
                    continue;
                }
                let wi = w as usize;
                if votes[wi] == 0 {
                    touched.push(w);
                }
                votes[wi] += 1;
                if is_unique {
                    unique_votes[wi] += 1;
                }
            }
        }

        if touched.is_empty() {
            continue;
        }

        let best = touched
            .iter()
            .copied()
            .max_by(|&a, &b| {
                let (ai, bi) = (a as usize, b as usize);
                votes[ai]
                    .cmp(&votes[bi])
                    .then_with(|| (!is_tft_wad(&wads[ai].rel)).cmp(&(!is_tft_wad(&wads[bi].rel))))
                    .then_with(|| unique_votes[ai].cmp(&unique_votes[bi]))
                    .then_with(|| b.cmp(&a))
            })
            .expect("touched is non-empty");

        let best_votes = votes[best as usize] as u64;
        for &w in &touched {
            votes[w as usize] = 0;
            unique_votes[w as usize] = 0;
        }

        if best_votes * 100 >= matched * MIN_DOMINANCE_PCT {
            let target = wads[best as usize].name.file_lower.clone();
            plan.push((wad_name, target, idxs));
        }
    }

    if plan.is_empty() {
        return;
    }

    // Track entries already in known WADs so rebasing never creates duplicate `(wad, path_hash)`
    // keys or silently overwrites an explicit WAD's file.
    let mut existing: HashMap<(String, u64), usize> = HashMap::new();
    for (i, e) in loaded.entries.iter().enumerate() {
        if known_cache.get(&e.wad).copied().unwrap_or(false) {
            existing.entry((e.wad.clone(), e.path_hash)).or_insert(i);
        }
    }

    plan.sort_by(|a, b| a.0.cmp(&b.0));
    let mut drop_idx: HashSet<usize> = HashSet::new();
    for (_from, target, idxs) in plan {
        for i in idxs {
            let key = (target.clone(), loaded.entries[i].path_hash);
            if let Some(&prev) = existing.get(&key) {
                if loaded.entries[prev].data == loaded.entries[i].data {
                    if loaded.entries[prev].path_hint.is_none() && loaded.entries[i].path_hint.is_some() {
                        loaded.entries[prev].path_hint = loaded.entries[i].path_hint.clone();
                    }
                    drop_idx.insert(i);
                }
            } else {
                existing.insert(key, i);
                loaded.entries[i].wad = target.clone();
            }
        }
    }

    if !drop_idx.is_empty() {
        let mut idx = 0usize;
        loaded.entries.retain(|_| {
            let keep = !drop_idx.contains(&idx);
            idx += 1;
            keep
        });
    }
}

/// Stock WAD IDs holding `path_hash`, falling back to locale-substituted spellings of `path_hint`
/// (e.g. `vo/ko_kr/...` -> `vo/en_us/...`) when the direct hash is not installed.
fn entry_owners<'a>(
    path_hash: u64,
    path_hint: Option<&str>,
    client_locale: Option<&str>,
    index: &'a GameIndex,
) -> &'a [u16] {
    let direct = index.owner_wads(path_hash);
    if !direct.is_empty() {
        return direct;
    }
    let Some(hint) = path_hint else { return direct };
    let norm = norm_path(hint);
    if let Some(en) = with_path_locale(&norm, "en_us") {
        let owners = index.owner_wads(xxh64(en.as_bytes(), 0));
        if !owners.is_empty() {
            return owners;
        }
    }
    if let Some(loc) = client_locale.filter(|l| *l != "en_us") {
        if let Some(local) = with_path_locale(&norm, loc) {
            let owners = index.owner_wads(xxh64(local.as_bytes(), 0));
            if !owners.is_empty() {
                return owners;
            }
        }
    }
    direct
}

/// True for WAD names that should NOT be rebased: already installed, a localized variant of an
/// installed WAD (handled by Magnolia's locale mapping), or a numbered map WAD (`map21levels`,
/// handled per-map by `overrides::resolve::now_in`).
fn is_known_wad(wad: &str, client_locale: Option<&str>, index: &GameIndex) -> bool {
    if index.rel(wad).is_some() {
        return true;
    }
    let Some(name) = WadName::parse(wad) else { return true };
    if name.locale.is_some() {
        if index.rel(&format!("{}.wad.client", name.stem)).is_some() {
            return true;
        }
        if let Some(loc) = client_locale {
            if index.rel(&format!("{}.{loc}.wad.client", name.stem)).is_some() {
                return true;
            }
        }
    }
    is_numbered_map_stem(&name.stem)
}

/// True for numbered map stems (`map11`, `map21levels`, ...).
fn is_numbered_map_stem(stem: &str) -> bool {
    stem.strip_prefix("map").is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
}
