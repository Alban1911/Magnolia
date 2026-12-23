//! Slots of the live install that no League game reads: files of Teamfight Tactics in the WADs
//! every game mounts (`Global`, `UI`, ...). A mod file written over one of them is available in every
//! game without a container and without one of the three replaceable mounts.
//!
//! [`spare_slots`] finds them from the install alone, so a new patch needs no new data. A slot is
//! listed only when all of this holds:
//! - its WAD is mounted in every game, is not read at startup on its own (`livecheck::is_boot_wad`)
//!   and is not one a container may replace;
//! - it is a plain compressed or raw entry whose stored bytes no other path shares, and no other
//!   WAD a League game mounts holds the same path;
//! - its path is spelled out somewhere in the install and is a TFT path. A slot whose name is not
//!   known is never used, whatever else speaks for it;
//! - nothing a League game loads names it. Every BIN and every other file that names paths counts,
//!   of the core WADs, every map and every champion, unless it is TFT's own ([`Referrers`]).
//!
//! What this cannot see is a path the game program builds by itself. The slots are TFT's by name, so
//! that would have to be TFT's code, which is no longer part of this client: Teamfight Tactics runs on
//! another engine and reads none of these files.
//!
//! [`spare_wads`] gives them to the planners as containers that are mounted already (one per WAD of
//! the install, `ContainerWad::spare`), and [`used_by`] tells which of them a mod itself writes or
//! names: those are left alone while the mod is applied.

use crate::catalog::{ContainerSlot, ContainerWad};
use crate::formats::gamedata::GameDataModule;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::is_prop_like;
use crate::game::index::{names_no_paths, path_names, scan_bin, scan_fixed, GameIndex};
use crate::log;
use crate::planning::asset::extract_bin_references;
use rayon::prelude::*;
use std::collections::HashSet;

mod find;
mod remembered;

use find::{spare_slots, SpareSlot};
pub(crate) use remembered::Remembered;

/// Whether a path is Teamfight Tactics': one of its folders, or a word of a folder or file name,
/// starts with `tft` or is a TFT-only name.
pub fn is_tft_path(path: &str) -> bool {
    path.to_ascii_lowercase()
        .split(['/', '\\', '_', '.', '-'])
        .any(|w| w.starts_with("tft") || matches!(w, "companions" | "map22" | "teamfighttactics"))
}

/// Whether a BIN or list is TFT's by what it names: enough paths, nearly all of them TFT's.
pub(crate) fn names_mostly_tft(data: &[u8]) -> bool {
    const MIN_PATHS: usize = 8;
    const TFT_PERCENT: usize = 90;
    let paths = extract_bin_references(data);
    let tft = paths.values().filter(|p| is_tft_path(p)).count();
    paths.len() >= MIN_PATHS && tft * 100 >= paths.len() * TFT_PERCENT
}

/// Call `f` with every string of the edits of `modules`.
pub(crate) fn edit_strings(modules: &[GameDataModule], f: &mut impl FnMut(&str)) {
    fn visit(v: &serde_yaml::Value, f: &mut impl FnMut(&str)) {
        match v {
            serde_yaml::Value::String(s) => f(s),
            serde_yaml::Value::Sequence(v) => v.iter().for_each(|x| visit(x, f)),
            serde_yaml::Value::Mapping(m) => m.iter().for_each(|(k, x)| {
                visit(k, f);
                visit(x, f);
            }),
            serde_yaml::Value::Tagged(t) => visit(&t.value, f),
            _ => {}
        }
    }
    modules.iter().flat_map(|m| &m.edits).for_each(|e| visit(e, f));
}

/// Most WADs that offer spare slots at once, those with the most (`stack_solver::pool` takes 8 mounts
/// in all, 3 of them for containers).
const MAX_WADS: usize = 5;

static KNOWN: Remembered<ContainerWad> = Remembered::new(
    "spare_slots.txt",
    1, // The version of the rules of `find`.
    encode,
    decode,
    still_there,
);

/// The spare slots of `index` ([`spare_slots`]) for a client in `locale`, one [`ContainerWad::spare`]
/// per WAD, or `None` when they are not known: they are looked for on an install without containers
/// only (`stock`: a container hides what the WAD it replaces names), and remembered in the cache
/// folder until the game is patched. None are offered when some file cannot be read.
pub fn spare_wads<'i>(index: &'i GameIndex, locale: &str, stock: bool) -> Option<&'i [ContainerWad]> {
    if let Some(v) = index.spare.get() {
        return Some(v);
    }
    let wads = KNOWN.get(index, locale, stock, || {
        if !stock {
            return None;
        }
        let t = std::time::Instant::now();
        match spare_slots(index, locale) {
            Ok(slots) => {
                let v = by_wad(slots);
                eprintln!(
                    "[SPARE] {} unused TFT slot(s) in {} WAD(s), found in {:.2}s",
                    v.iter().map(|w| w.slots.len()).sum::<usize>(),
                    v.len(),
                    t.elapsed().as_secs_f64()
                );
                Some(v)
            }
            // Not known, and looked for again next time.
            Err(e) => {
                log::warn(format!("unused TFT files are not used: {e:#}"));
                None
            }
        }
    })?;
    Some(index.spare.get_or_init(|| wads))
}

/// `slots` by WAD, most slots first.
fn by_wad(slots: Vec<SpareSlot>) -> Vec<ContainerWad> {
    let mut wads: Vec<(String, Vec<ContainerSlot>)> = Vec::new();
    for s in slots {
        if wads.last().is_none_or(|w| w.0 != s.wad) {
            wads.push((s.wad.clone(), Vec::new()));
        }
        let e = s.entry;
        let slot = ContainerSlot {
            p: String::new(),
            h: format!("{:016x}", e.path_hash),
            t: e.typ,
            u: e.usz as u64,
            c: e.csz as u64,
        };
        wads.last_mut().expect("pushed").1.push(slot);
    }
    wads.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    wads.truncate(MAX_WADS);
    wads.into_iter().map(|(rel, slots)| ContainerWad::spare(&rel, slots)).collect()
}

/// Per WAD `>path` and a line `hash type usz csz` per slot.
fn encode(wads: &[ContainerWad]) -> String {
    let mut o = String::new();
    for w in wads {
        o.push_str(&format!(">{}\n", w.wad_path));
        for s in &w.slots {
            o.push_str(&format!("{} {} {} {}\n", s.h, s.t, s.u, s.c));
        }
    }
    o
}

fn decode(text: &str) -> Option<Vec<ContainerWad>> {
    let mut wads: Vec<(String, Vec<ContainerSlot>)> = Vec::new();
    for l in text.lines() {
        if let Some(rel) = l.strip_prefix('>') {
            wads.push((rel.to_string(), Vec::new()));
            continue;
        }
        let mut f = l.split(' ');
        let h = f.next().filter(|h| h.len() == 16 && u64::from_str_radix(h, 16).is_ok())?.to_string();
        let slot = ContainerSlot {
            p: String::new(),
            h,
            t: f.next()?.parse().ok()?,
            u: f.next()?.parse().ok()?,
            c: f.next()?.parse().ok()?,
        };
        wads.last_mut()?.1.push(slot);
    }
    Some(wads.into_iter().map(|(rel, slots)| ContainerWad::spare(&rel, slots)).collect())
}

/// Whether the install has every slot of `wads` as remembered.
fn still_there(index: &GameIndex, wads: &[ContainerWad]) -> bool {
    wads.iter().all(|w| {
        index.toc(&w.wad_path).is_ok_and(|toc| {
            w.slots.iter().all(|s| {
                s.hash()
                    .and_then(|h| toc.get(h))
                    .is_some_and(|e| (e.typ, e.usz as u64, e.csz as u64) == (s.t, s.u, s.c))
            })
        })
    })
}

/// The path hashes among the slots of `wads` that the mod uses itself: it has a file for that path, or
/// one of its files or `game_data.yaml` edits names it. Sorted.
pub fn used_by(loaded: &LoadedMod, modules: &[GameDataModule], wads: &[ContainerWad]) -> Vec<u64> {
    let slots: HashSet<u64> = wads.iter().flat_map(|w| &w.slots).filter_map(ContainerSlot::hash).collect();
    if slots.is_empty() {
        return Vec::new();
    }
    let mut out: HashSet<u64> = loaded.entries.iter().map(|e| e.path_hash).filter(|h| slots.contains(h)).collect();
    let named: Vec<u64> = loaded
        .entries
        .par_iter()
        .flat_map_iter(|e| {
            let refs = if is_prop_like(&e.data) {
                scan_bin(&e.data).refs
            } else if names_no_paths(&e.data[..e.data.len().min(8)]) {
                Vec::new()
            } else {
                scan_fixed(&e.data).map(|s| s.refs).unwrap_or_default()
            };
            refs.into_iter().filter(|h| slots.contains(h)).collect::<Vec<_>>()
        })
        .collect();
    out.extend(named);
    out.extend(modules.iter().map(|m| m.target_hash).filter(|h| slots.contains(h)));
    edit_strings(modules, &mut |s| out.extend(path_names(s).into_iter().filter(|h| slots.contains(h))));
    let mut out: Vec<u64> = out.into_iter().collect();
    out.sort_unstable();
    out
}

#[cfg(test)]
mod tests;
