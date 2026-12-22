//! What happens to a mod's files between loading the archive and planning it.
//!
//! [`prepare_mod`] runs on the freshly loaded mod each time it is opened (`stack_solver::open`), with the
//! same `reduction`, so conditions and apply always see the same bytes. It must be a pure function of
//! the mod, the stock install and `reduction`.
//!
//! Step 0 (always): files that cannot go into their stock slot as they are get their smaller
//! lossless form ([`smaller_form`]): the slots of the containers are scarce, and a file half the
//! size has many more to choose from. Two kinds of file are left alone, whatever they hold:
//! - a file equal to a stock entry it overrides: the planners write nothing for it, and that
//!   comparison is byte for byte;
//! - a file that fits its stock slot as shipped: it is written there and needs no other slot.
//!
//! The same path shipped for several WADs with the same bytes keeps the same bytes: planners treat
//! such copies as one file.
//!
//! Steps 1 to [`MAX_REDUCTION`] (only when the user allows it): large uncompressed textures get the
//! compressed format the game's own textures have, at full size, and from step 2 on textures above the
//! size of the step are halved ([`STEPS`]), the largest files first. On top of the files left alone
//! above, a texture the game addresses in pixels of the file is never halved ([`pixels`]). A step that
//! changes nothing more than the one before gives the same notes and the same bytes.

use crate::files::norm_path;
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::formats::textures::{
    compress_texture, is_uncompressed, lossless_shrink_for_slot, opaque_dxt5_to_dxt1, reduce_texture, reduced_size,
    texture_size,
};
use crate::formats::wad::{TocEntry, WadName};
use crate::formats::wpk::share_duplicate_clips;
use crate::game::index::{GameIndex, Readers};
use crate::packing::fit::{fit_slot, SlotDims};
use crate::planning::asset::with_path_locale;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use xxhash_rust::{xxh3::xxh3_128, xxh64::xxh64};

mod pixels;

/// One quality-reduction step: a texture of more than `above` bytes is halved (both edges) until it
/// is not, at most `halvings` times.
struct Step {
    above: usize,
    halvings: u32,
}

/// The steps, from what the containers of the catalog offer and what the textures of mods weigh. In
/// the largest containers (Map22) one slot takes more than 17 MB, 4 to 6 more than 11.2, 9 more than
/// 8.4, 10 to 12 more than 5.6 and 14 more than 2.8; slots of 1.4 to 2.8 MB come by the hundred, but with little
/// room for compressed data; slots of 0.7 MB by the thousand. A 2048x2048 texture with mip levels
/// weighs 5.6 MB (DXT5) or 2.8 MB (DXT1), one of 1024x1024 1.4 or 0.7 MB.
///
/// Nothing of 0.7 MB or less is ever reduced: icons, cursors and small effects keep their size, and a
/// square texture never gets smaller than 512x512.
const STEPS: [Step; 6] = [
    // Nothing is halved: only `COMPRESS_ABOVE` applies.
    Step { above: usize::MAX, halvings: 0 },
    // Sprite sheets and textures of 4096x4096.
    Step { above: 12_000_000, halvings: 1 },
    // Everything larger than 2048x2048.
    Step { above: 5_600_000, halvings: 2 },
    // DXT5 of 2048x2048 to 1024x1024.
    Step { above: 2_800_000, halvings: 2 },
    // DXT1 of 2048x2048 to 1024x1024: nothing above 1024x1024 is left.
    Step { above: 1_400_000, halvings: 3 },
    // DXT5 of 1024x1024 to 512x512.
    Step { above: 700_000, halvings: 3 },
];

/// From step 1 on, an uncompressed texture of more bytes than this is block-compressed: a quarter or an
/// eighth of the bytes at the same size, which costs far less detail than losing half the pixels.
/// Mods ship 2048x2048 textures of 22 MB this way, larger than nearly every slot there is.
const COMPRESS_ABOVE: usize = 700_000;

/// Smallest a reduced texture may get: its long edge and its short edge (a long strip is not
/// flattened into nothing).
const MIN_EDGES: (u32, u32) = (512, 128);

/// Highest quality-reduction step [`prepare_mod`] knows. Step 0 never loses quality; each further
/// step also reduces more textures. Steps above 0 are only used when the user allows it.
pub const MAX_REDUCTION: u8 = STEPS.len() as u8;

/// Shrink the files of `loaded` in place. Returns one note per lossy change (empty at step 0).
pub fn prepare_mod(loaded: &mut LoadedMod, index: &GameIndex, reduction: u8) -> Vec<String> {
    shrink_lossless(loaded, index);
    match (reduction as usize).min(STEPS.len()) {
        0 => Vec::new(),
        step => reduce_textures(loaded, index, &STEPS[step - 1]),
    }
}

/// A smaller file the game reads exactly like `data`: a fully opaque DXT5 texture as DXT1 (same
/// decoded pixels), a WPK whose identical clips are stored once (same clip for every ID).
fn smaller_form(data: &[u8]) -> Option<Vec<u8>> {
    opaque_dxt5_to_dxt1(data).or_else(|| share_duplicate_clips(data))
}

/// Step 0 (see the module docs).
fn shrink_lossless(loaded: &mut LoadedMod, index: &GameIndex) {
    let entries = &loaded.entries;
    let smaller: Vec<(usize, Vec<u8>)> =
        (0..entries.len()).into_par_iter().filter_map(|i| smaller_form(&entries[i].data).map(|s| (i, s))).collect();
    if smaller.is_empty() {
        return;
    }
    let stock = index.readers();
    let wanted: Vec<usize> = smaller.iter().map(|s| s.0).collect();
    let free = free_to_change(entries, &wanted, |e| !stays_in_place(e, &stock, index));
    for ((i, bytes), _) in smaller.into_iter().zip(free).filter(|(_, free)| *free) {
        loaded.entries[i].data = bytes;
    }
}

/// Per file of `wanted`: whether it may change. One copy of a path that may not (`may_change`) keeps
/// every identical copy of that path as it is.
fn free_to_change(entries: &[ModEntry], wanted: &[usize], may_change: impl Fn(&ModEntry) -> bool + Sync) -> Vec<bool> {
    let judged: Vec<((u64, u128), bool)> = wanted
        .par_iter()
        .map(|&i| ((entries[i].path_hash, xxh3_128(&entries[i].data)), may_change(&entries[i])))
        .collect();
    let kept: HashSet<(u64, u128)> = judged.iter().filter(|(_, free)| !free).map(|(k, _)| *k).collect();
    judged.iter().map(|(k, _)| !kept.contains(k)).collect()
}

/// How often `step` halves this file (0: not a texture, or small enough).
fn halvings_for(data: &[u8], step: &Step) -> u32 {
    if data.len() <= step.above {
        return 0;
    }
    let Some(size) = texture_size(data) else { return 0 };
    // Half the edges, a quarter of the bytes.
    let mut n = 0;
    while n < step.halvings && data.len() >> (2 * n) > step.above {
        let (w, h) = reduced_size(size, n + 1);
        if w.max(h) < MIN_EDGES.0 || w.min(h) < MIN_EDGES.1 {
            break;
        }
        n += 1;
    }
    n
}

/// One lossy step (see the module docs). Notes go from the largest file to the smallest.
fn reduce_textures(loaded: &mut LoadedMod, index: &GameIndex, step: &Step) -> Vec<String> {
    let entries = &loaded.entries;
    let to_compress = |d: &[u8]| d.len() > COMPRESS_ABOVE && is_uncompressed(d);
    let wanted: Vec<usize> = (0..entries.len())
        .filter(|&i| halvings_for(&entries[i].data, step) > 0 || to_compress(&entries[i].data))
        .collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let stock = index.readers();
    let free =
        free_to_change(entries, &wanted, |e| !stays_in_place(e, &stock, index) && !fits_once_shrunk(e, &stock, index));
    let moving: Vec<usize> = wanted.into_iter().zip(free).filter(|(_, free)| *free).map(|(i, _)| i).collect();
    let sizes: pixels::Sizes =
        moving.iter().filter_map(|&i| Some((entries[i].path_hash, texture_size(&entries[i].data)?))).collect();
    let mut wads: Vec<&str> = moving.iter().filter_map(|&i| index.rel(&entries[i].wad)).collect();
    wads.sort_unstable();
    wads.dedup();
    let fixed = pixels::pixel_addressed(loaded, index, &wads, &sizes);
    let reduced: Vec<(usize, u32, Vec<u8>)> = moving
        .par_iter()
        .filter_map(|&i| {
            let e = &entries[i];
            let compressed = if to_compress(&e.data) { compress_texture(&e.data) } else { None };
            // How often it is still halved depends on what is left of it.
            let now = compressed.as_deref().unwrap_or(&e.data);
            let n = if fixed.contains(&e.path_hash) { 0 } else { halvings_for(now, step) };
            match reduce_texture(now, n) {
                Some(small) => Some((i, n, small)),
                None => compressed.map(|c| (i, 0, c)),
            }
        })
        .collect();

    let mut notes: HashMap<u64, (usize, String)> = HashMap::new();
    for (i, n, bytes) in reduced {
        let e = &mut loaded.entries[i];
        let (Some(from), Some(to)) = (texture_size(&e.data), texture_size(&bytes)) else { continue };
        let file = e.path_hint.clone().unwrap_or_else(|| format!("{:016x}", e.path_hash));
        let note = if n == 0 {
            let mb = |b: &[u8]| b.len() as f64 / 1e6;
            format!("Texture compressed at full size to fit: {file} ({:.1} MB -> {:.1} MB)", mb(&e.data), mb(&bytes))
        } else {
            let how = ["half size", "a quarter of its size", "an eighth of its size"][(n as usize - 1).min(2)];
            format!("Texture reduced to {how} to fit: {file} ({}x{} -> {}x{})", from.0, from.1, to.0, to.1)
        };
        notes.entry(e.path_hash).or_insert((e.data.len(), note));
        e.data = bytes;
    }
    let mut notes: Vec<(usize, String)> = notes.into_values().collect();
    notes.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    notes.into_iter().map(|(_, n)| n).collect()
}

/// Whether the planners can write the texture over its stock entry without losing anything, once
/// they give it the format or the mip levels of the stock file.
fn fits_once_shrunk(e: &ModEntry, stock: &Readers, index: &GameIndex) -> bool {
    stock_slots(e, index).iter().any(|(wad, slot)| {
        let shrunk = stock.entry(wad, slot).ok().and_then(|old| lossless_shrink_for_slot(&e.data, &old));
        shrunk.is_some_and(|s| fits_slot(&s, slot))
    })
}

/// Whether the file is written over its stock entry as shipped, or equals it (see the module docs).
fn stays_in_place(e: &ModEntry, stock: &Readers, index: &GameIndex) -> bool {
    let slots = stock_slots(e, index);
    slots.iter().any(|(wad, slot)| stock.holds(wad, slot, &e.data))
        || slots.iter().any(|(_, slot)| fits_slot(&e.data, slot))
}

/// The stock entries a mod file may override: its path in the WAD it names and, for a localized
/// WAD, in the same WAD of the installed locales, also under the path's spelling for those locales.
fn stock_slots(e: &ModEntry, index: &GameIndex) -> Vec<(String, TocEntry)> {
    let mut wads: Vec<&str> = index.rel(&e.wad).into_iter().collect();
    let mut hashes = vec![e.path_hash];
    if let Some(name) = WadName::parse(&e.wad).filter(|n| n.locale.is_some()) {
        let twins: Vec<_> =
            index.wads().iter().filter(|w| w.name.stem == name.stem && w.name.locale.is_some()).collect();
        let path = e.path_hint.as_deref().map(norm_path);
        let locales = twins.iter().filter_map(|w| w.name.locale_lower()).chain(["en_us".to_string()]);
        for v in locales.filter_map(|l| with_path_locale(path.as_deref()?, &l)) {
            hashes.push(xxh64(v.as_bytes(), 0));
        }
        wads.extend(twins.iter().map(|w| w.rel.as_str()));
    }
    let mut out: Vec<(String, TocEntry)> = Vec::new();
    for w in wads {
        let Ok(toc) = index.toc(w) else { continue };
        for &h in &hashes {
            if let Some(slot) = toc.get(h) {
                if !out.iter().any(|(rel, s)| rel == w && s.path_hash == h) {
                    out.push((w.to_string(), *slot));
                }
            }
        }
    }
    out
}

/// Whether the planners can write `data` over `slot` (level 3, then the tighter levels they try).
fn fits_slot(data: &[u8], slot: &TocEntry) -> bool {
    data.len() as u64 <= slot.usz as u64 && fit_slot(data, SlotDims::from(slot)).is_ok()
}

#[cfg(test)]
mod tests;
