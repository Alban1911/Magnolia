//! Who uses a TFT shader: a file of League, or a mod itself.

use super::rewrite::{is_shader_def, shader_defs_in};
use super::SpareShader;
use crate::files::norm_path;
use crate::formats::gamedata::GameDataModule;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{decode_object, fnv1a_32, is_prop_like, PropBin};
use crate::formats::wad::{path_hash, TocEntry};
use crate::game::index::GameIndex;
use crate::game::livecheck::fixed_mount_order;
use crate::planning::spare_slots::{edit_strings, names_mostly_tft};
use crate::progress::Progress;
use anyhow::Result;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};

/// The compiled files (path hashes, sorted) of the shaders of `spares` that the mod uses itself: one
/// of its BINs holds the hash of the shader's definition (that is how a material names its shader) or
/// defines a shader by the same name, or an edit of its `game_data.yaml` names it. They stay as the
/// game has them while the mod is applied. A BIN that only lists shaders does not use them.
pub fn used_by(loaded: &LoadedMod, modules: &[GameDataModule], spares: &[SpareShader]) -> Vec<u64> {
    if spares.is_empty() {
        return Vec::new();
    }
    let by_hash: HashMap<u32, usize> =
        spares.iter().enumerate().flat_map(|(i, s)| link_hashes(s).map(move |h| (h, i))).collect();
    let by_name: HashMap<String, usize> =
        spares.iter().enumerate().map(|(i, s)| (norm_path(&s.object_path), i)).collect();
    let scan = HashScan::new(by_hash.keys().copied().collect());
    let mut used: HashSet<usize> = loaded
        .entries
        .par_iter()
        .filter(|e| is_prop_like(&e.data))
        .flat_map_iter(|e| {
            let hits = scan.hits(&e.data);
            let linked = if hits.is_empty() || is_shader_list(&e.data) { Vec::new() } else { hits };
            let named = shader_defs_in(&e.data).into_iter().filter(|d| fnv1a_32(&d.name()) != d.object);
            let named: Vec<usize> = named.filter_map(|d| by_name.get(&d.key()).copied()).collect();
            linked.into_iter().map(|h| by_hash[&h]).chain(named).collect::<Vec<_>>()
        })
        .collect();
    edit_strings(modules, &mut |s| {
        for word in std::iter::once(s).chain(s.split(':')).map(str::trim) {
            let hash =
                word.strip_prefix("0x").and_then(|h| u32::from_str_radix(h, 16).ok()).unwrap_or_else(|| fnv1a_32(word));
            used.extend(by_hash.get(&hash).or_else(|| by_name.get(&norm_path(word))));
        }
    });
    let mut out: Vec<u64> = used.into_iter().flat_map(|i| spares[i].files()).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The `def_hash` of every shader of `candidates` that a file of the WADs `league` uses: a link to its
/// definition, its name, or the path of one of its files. TFT's own files in the core WADs do not count.
pub(super) fn used_by_league(
    index: &GameIndex,
    locale: &str,
    league: &[String],
    candidates: &[SpareShader],
) -> Result<HashSet<u32>> {
    let core: HashSet<&str> = fixed_mount_order(locale).iter().filter_map(|w| index.rel(w)).collect();
    let league: Vec<&str> = league.iter().map(String::as_str).collect();

    // By name: the names of paths are indexed.
    let by_path: HashMap<u64, u32> = candidates
        .iter()
        .flat_map(|c| std::iter::once(path_hash(&c.object_path)).chain(c.files()).map(move |h| (h, c.def_hash)))
        .collect();
    let paths: HashSet<u64> = by_path.keys().copied().collect();
    let mut referrers = index.files_naming(&league, &paths)?;
    referrers.extend(index.bins_referencing(&league, &paths)?);
    let is_exempt = |wad: &str, entry: &TocEntry| {
        index.read_entry(wad, entry).is_ok_and(|d| names_mostly_tft(&d) || is_shader_list(&d))
    };
    let mut used: HashSet<u32> = HashSet::new();
    for r in referrers {
        if !(core.contains(r.wad_rel.as_str()) && r.complete && is_exempt(&r.wad_rel, &r.toc_entry)) {
            used.extend(r.matched.iter().filter_map(|h| by_path.get(h)));
        }
    }

    // By link: every BIN is searched for the 4-byte hashes.
    let by_link: HashMap<u32, u32> =
        candidates.iter().flat_map(|c| link_hashes(c).map(move |h| (h, c.def_hash))).collect();
    let scan = HashScan::new(by_link.keys().copied().filter(|h| !used.contains(h)).collect());
    if scan.wanted.is_empty() {
        return Ok(used);
    }
    let progress = Progress::start("Reading the game's shaders", league.len() as u64);
    let per_wad: Vec<Result<Vec<u32>>> = league
        .par_iter()
        .map(|&wad| {
            progress.add(1);
            let bins = index.bin_refs(wad)?;
            if bins.is_empty() {
                return Ok(Vec::new());
            }
            let toc = index.toc(wad)?;
            let is_core = core.contains(wad);
            // Entries sharing one chunk offset hold the same BIN bytes: scan each once.
            let mut seen_off: HashSet<u32> = HashSet::new();
            let mut entries: Vec<TocEntry> = Vec::new();
            let mut complete: HashSet<u64> = HashSet::new();
            for b in bins.iter() {
                let Some(e) = toc.get(b.bin_path_hash).filter(|e| seen_off.insert(e.off)) else { continue };
                entries.push(*e);
                complete.extend(b.complete.then_some(e.path_hash));
            }
            let used = index.read_all(wad, &entries, |e, data| -> Result<Vec<u32>> {
                let data = data?;
                let hits = scan.hits(&data);
                if hits.is_empty() || (is_core && complete.contains(&e.path_hash) && names_mostly_tft(&data)) {
                    return Ok(Vec::new());
                }
                // The same bytes may be something else than a link, which a BIN decoded whole tells.
                let links = bin_links(&data).map(|l| l.into_iter().filter(|h| scan.wanted.contains(h)).collect());
                Ok(links.unwrap_or(hits).iter().filter_map(|h| by_link.get(h)).copied().collect())
            })?;
            Ok(used.into_iter().collect::<Result<Vec<_>>>()?.concat())
        })
        .collect();
    for r in per_wad {
        used.extend(r?);
    }
    Ok(used)
}

/// The hashes a link to the shader's definition may hold.
fn link_hashes(s: &SpareShader) -> impl Iterator<Item = u32> {
    [s.def_hash, fnv1a_32(&s.object_path)].into_iter()
}

/// Every object a link of the BIN `data` names, or `None` if any part of it cannot be decoded.
fn bin_links(data: &[u8]) -> Option<HashSet<u32>> {
    let pb = PropBin::parse(data).ok()?;
    let mut links = HashSet::new();
    for (class, blob) in pb.classes.iter().zip(&pb.objects) {
        decode_object(*class, blob).ok()?.visit(&mut |v| links.extend(v.link_target()));
    }
    for p in &pb.patches {
        p.decode().ok()?.1.visit(&mut |v| links.extend(v.link_target()));
    }
    Some(links)
}

/// True for a BIN that only declares shaders, such as the copy of `data/shaders/shaders.bin` in
/// `Global.wad.client`: it has no materials that would use them.
fn is_shader_list(data: &[u8]) -> bool {
    is_prop_like(data)
        && PropBin::parse(data).is_ok_and(|pb| {
            pb.patches.is_empty() && !pb.classes.is_empty() && pb.classes.iter().all(|c| is_shader_def(*c))
        })
}

/// Searches bytes for 4-byte hashes at any offset.
struct HashScan {
    wanted: HashSet<u32>,
    /// One bit for the low 16 bits of each: rules out nearly every offset at once.
    low_bits: [u64; 1024],
}

impl HashScan {
    fn new(wanted: HashSet<u32>) -> HashScan {
        let mut low_bits = [0u64; 1024];
        for h in &wanted {
            let k = (h & 0xFFFF) as usize;
            low_bits[k >> 6] |= 1u64 << (k & 63);
        }
        HashScan { wanted, low_bits }
    }

    /// The wanted hashes in `data`, each once.
    fn hits(&self, data: &[u8]) -> Vec<u32> {
        let mut hits = Vec::new();
        for w in data.windows(4) {
            let low = u16::from_le_bytes([w[0], w[1]]) as usize;
            if self.low_bits[low >> 6] & (1u64 << (low & 63)) != 0 {
                let v = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
                if self.wanted.contains(&v) && !hits.contains(&v) {
                    hits.push(v);
                }
            }
        }
        hits
    }
}
