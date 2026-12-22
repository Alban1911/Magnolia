//! Looking for the spare slots of an install (the rules are in the module docs of [`super`]).

use super::{is_tft_path, names_mostly_tft};
use crate::formats::wad::{path_hash, TocEntry};
use crate::game::index::{GameIndex, StockBinRef};
use crate::game::livecheck::{fixed_mount_order, is_boot_wad, is_tft_wad, replaceable_mounts};
use crate::planning::asset::extract_bin_references;
use crate::planning::league_wads;
use anyhow::Result;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};

/// A slot no League game reads (see the module docs of [`super`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpareSlot {
    /// Game-relative path of the WAD.
    pub wad: String,
    /// Path of the entry, lowercase: what a reference to the hosted file must spell.
    pub path: String,
    pub entry: TocEntry,
}

/// Slots by path hash, with their WAD.
type Slots<'a> = HashMap<u64, (&'a str, TocEntry)>;

/// Kinds of file a mod may need to host. Everything else (scripts, string tables, shaders, preload
/// lists) is left alone.
const KINDS: [&str; 11] = ["tex", "dds", "bin", "bnk", "wpk", "skn", "skl", "anm", "scb", "sco", "mapgeo"];

fn is_hostable(path: &str) -> bool {
    !path.contains("shaders/") && path.rsplit_once('.').is_some_and(|(_, ext)| KINDS.contains(&ext))
}

/// Files of the core WADs that are TFT's though most of what they name does not say so: the list of
/// Little Legends, whose models are in folders named after the pet.
const TFT_FILES: [&str; 1] = ["loadouts/companions"];

/// The spare slots of `index` for a client in `locale`, sorted by WAD and path. Fails when a file a
/// League game loads cannot be read: nothing is known to be unused then.
pub fn spare_slots(index: &GameIndex, locale: &str) -> Result<Vec<SpareSlot>> {
    let mounts: HashSet<String> =
        replaceable_mounts(index, locale).into_iter().map(|m| m.rel.to_ascii_lowercase()).collect();
    let core: Vec<&str> = fixed_mount_order(locale).iter().filter_map(|w| index.rel(w)).collect();
    let hosts = core.iter().filter(|w| !is_boot_wad(w) && !mounts.contains(&w.to_ascii_lowercase()));

    let mut slots: Slots = HashMap::new();
    for w in hosts {
        let toc = index.toc(w)?;
        let mut sharing: HashMap<u32, u32> = HashMap::new();
        toc.iter().for_each(|e| *sharing.entry(e.off).or_default() += 1);
        for e in toc.iter().filter(|e| matches!(e.typ, 0 | 3) && !e.duplicate && e.csz > 0 && sharing[&e.off] == 1) {
            slots.insert(e.path_hash, (w, *e));
        }
    }

    let league = league_wads(index, locale);
    let league: Vec<&str> = league.iter().map(String::as_str).collect();
    let mounted: HashSet<&str> = league.iter().copied().collect();
    slots.retain(|h, (w, _)| index.owners_of(*h).iter().all(|o| o == w || !mounted.contains(o)));

    let names = tft_names(index, &core, &slots);
    slots.retain(|h, _| names.get(h).is_some_and(|n| is_hostable(n)));
    if slots.is_empty() {
        return Ok(Vec::new());
    }

    let targets: HashSet<u64> = slots.keys().copied().collect();
    let mut refs = index.bins_referencing(&league, &targets)?;
    refs.extend(index.files_naming(&league, &targets)?);
    let core: HashSet<&str> = core.into_iter().collect();
    // Derived names (2x_ textures, banks beside an events file) count as well as spelled ones.
    let used: HashSet<u64> = refs
        .par_iter()
        .filter(|r| !is_tft_referrer(index, r, &core, &names))
        .flat_map_iter(|r| r.matched.iter().copied())
        .collect();

    let mut out: Vec<SpareSlot> = slots
        .into_iter()
        .filter(|(h, _)| !used.contains(h))
        .map(|(h, (w, entry))| SpareSlot { wad: w.to_string(), path: names[&h].clone(), entry })
        .collect();
    out.sort_by(|a, b| (&a.wad, &a.path).cmp(&(&b.wad, &b.path)));
    Ok(out)
}

/// The TFT paths the install spells out, by hash, of `slots` and of the BINs in `core`: every path
/// in the BINs of the core WADs and of TFT's own WADs, and the texture sheets the UI keeps under the
/// folder of the screen they belong to. A WAD of TFT that cannot be read names nothing.
fn tft_names(index: &GameIndex, core: &[&str], slots: &Slots) -> HashMap<u64, String> {
    let tft = index.wads().iter().map(|w| w.rel.as_str()).filter(|w| is_tft_wad(w));
    let mut out: HashMap<u64, String> = HashMap::new();
    let mut folders: HashSet<String> = HashSet::new();
    let known: HashSet<u64> = core
        .iter()
        .filter_map(|w| index.bin_refs(w).ok())
        .flat_map(|b| b.iter().map(|b| b.bin_path_hash).collect::<Vec<_>>())
        .collect();
    for wad in core.iter().copied().chain(tft) {
        let (Ok(bins), Ok(toc)) = (index.bin_refs(wad), index.toc(wad)) else { continue };
        let read = |h: u64| index.read_entry(wad, toc.get(h)?).ok();
        let bins: Vec<u64> = bins.iter().map(|b| b.bin_path_hash).collect();
        let found: Vec<_> = bins
            .par_iter()
            .filter_map(|&b| read(b))
            .map(|data| {
                let mut paths: Vec<(u64, String)> = Vec::new();
                let mut dirs: Vec<String> = Vec::new();
                for (h, p) in extract_bin_references(&data) {
                    if !is_tft_path(&p) {
                        continue;
                    }
                    if slots.contains_key(&h) || known.contains(&h) {
                        paths.push((h, p));
                    } else {
                        dirs.extend(p.match_indices('/').map(|(i, _)| p[..i].to_string()).filter(|d| is_tft_path(d)));
                    }
                }
                dirs.sort_unstable();
                dirs.dedup();
                (paths, dirs)
            })
            .collect();
        for (paths, dirs) in found {
            out.extend(paths);
            folders.extend(dirs);
        }
    }
    let sheets: Vec<(u64, String)> = folders
        .par_iter()
        .flat_map_iter(|d| (0..16).map(move |n| format!("uiautoatlas/{d}/atlas_{n}.tex")))
        .filter_map(|p| Some(path_hash(&p)).filter(|h| slots.contains_key(h)).map(|h| (h, p)))
        .collect();
    out.extend(sheets);
    out.extend(TFT_FILES.iter().map(|p| (path_hash(p), p.to_string())));
    out
}

/// Whether a referrer is TFT's own, so that what it names is still unused by League: a file with a TFT
/// path, or one of a core WAD that names enough paths, nearly all of them TFT's. Files of maps and
/// champions, and files that could not be decoded whole, are League's.
fn is_tft_referrer(index: &GameIndex, r: &StockBinRef, core: &HashSet<&str>, names: &HashMap<u64, String>) -> bool {
    if !core.contains(r.wad_rel.as_str()) || !r.complete {
        return false;
    }
    if names.contains_key(&r.bin_path_hash) {
        return true;
    }
    index.read_entry(&r.wad_rel, &r.toc_entry).is_ok_and(|data| names_mostly_tft(&data))
}
