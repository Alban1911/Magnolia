//! The quality-reduction steps, 1 to [`MAX_REDUCTION`]: large textures lose quality to fit.
//!
//! Large uncompressed textures get the compressed format the game's own textures have, at full size, and from
//! step 2 on textures above the size of the step are halved ([`STEPS`]). The last steps halve a growing part of
//! what is left once more ([`SHARES`]), first the textures that lose the least by it. On top of the files
//! `prepare_mod` leaves alone, a texture the game addresses in pixels of the file is never halved ([`pixels`]). A
//! step that changes nothing more than the one before gives the same notes and the same bytes.

use super::{fits_slot, free_to_change, pixels, stays_in_place, stock_slots};
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::formats::textures::{
    compress_texture, detail_lost_by_halving, is_uncompressed, lossless_shrink_for_slot, reduce_texture, reduced_size,
    texture_size,
};
use crate::game::index::{GameIndex, Readers};
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use xxhash_rust::xxh3::xxh3_128;

/// One quality-reduction step: a texture of more than `above` bytes is halved (both edges) until it
/// is not, at most `halvings` times.
pub(super) struct Step {
    above: usize,
    halvings: u32,
}

/// The steps, from what the containers of the catalog offer and what the textures of mods weigh. In
/// the largest containers (Map22) one slot takes more than 17 MB, 4 to 6 more than 11.2, 9 more than
/// 8.4, 10 to 12 more than 5.6 and 14 more than 2.8; slots of 1.4 to 2.8 MB come by the hundred, but with little
/// room for compressed data; slots of 0.7 MB by the thousand. A 2048x2048 texture with mip levels
/// weighs 5.6 MB (DXT5) or 2.8 MB (DXT1), one of 1024x1024 1.4 or 0.7 MB.
///
/// They leave everything of 0.7 MB or less as it is: icons, cursors and small effects keep their size, and a
/// square texture never gets smaller than 512x512.
pub(super) const STEPS: [Step; 6] = [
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

/// The steps after those of [`STEPS`]: how many percent of the textures that are still larger than
/// [`SHARE_ABOVE`] are halved once more. A stack that is short of a few slots of 0.7 MB finds them among
/// the thousands of smaller ones, at the price of the few textures where it shows the least.
const SHARES: [usize; 6] = [3, 6, 12, 25, 50, 100];

/// See [`SHARES`]: between a texture of 1024x1024 (0.7 MB in DXT1) and one of 512x512 (0.35 MB in DXT5).
const SHARE_ABOVE: usize = 400_000;

/// From step 1 on, an uncompressed texture of more bytes than this is block-compressed: a quarter or an
/// eighth of the bytes at the same size, which costs far less detail than losing half the pixels.
/// Mods ship 2048x2048 textures of 22 MB this way, larger than nearly every slot there is.
const COMPRESS_ABOVE: usize = 700_000;

/// Smallest a reduced texture may get: its long edge and its short edge (a long strip is not
/// flattened into nothing).
const MIN_EDGES: (u32, u32) = (512, 128);

/// Highest quality-reduction step [`prepare_mod`](super::prepare_mod) knows. Step 0 never loses quality; each further
/// step also reduces more textures. Steps above 0 are only used when the user allows it.
pub const MAX_REDUCTION: u8 = (STEPS.len() + SHARES.len()) as u8;

/// Whether a texture of `size` may be halved that often ([`MIN_EDGES`]).
fn may_halve(size: (u32, u32), halvings: u32) -> bool {
    let (w, h) = reduced_size(size, halvings);
    w.max(h) >= MIN_EDGES.0 && w.min(h) >= MIN_EDGES.1
}

/// How often `step` halves this file (0: not a texture, or small enough).
fn halvings_for(data: &[u8], step: &Step) -> u32 {
    if data.len() <= step.above {
        return 0;
    }
    let Some(size) = texture_size(data) else { return 0 };
    // Half the edges, a quarter of the bytes.
    let mut n = 0;
    while n < step.halvings && data.len() >> (2 * n) > step.above && may_halve(size, n + 1) {
        n += 1;
    }
    n
}

/// A texture on its way to be reduced.
struct Reduced<'a> {
    /// Index of its entry.
    i: usize,
    /// At its full size, compressed when it is not in the file.
    full: Cow<'a, [u8]>,
    /// How often it is halved.
    halvings: u32,
    /// `full` halved that often (`None`: as it is).
    small: Option<Vec<u8>>,
}

impl Reduced<'_> {
    fn now(&self) -> &[u8] {
        self.small.as_deref().unwrap_or(&self.full)
    }
}

/// One step (see the module docs), at least 1. Returns a note for every texture, from the largest file to the
/// smallest.
pub(super) fn reduce_textures(loaded: &mut LoadedMod, index: &GameIndex, step: usize) -> Vec<String> {
    let (step, share) = match step.checked_sub(STEPS.len() + 1) {
        None => (&STEPS[step - 1], 0),
        Some(further) => (&STEPS[STEPS.len() - 1], SHARES[further]),
    };
    let entries = &loaded.entries;
    let to_compress = |d: &[u8]| d.len() > COMPRESS_ABOVE && is_uncompressed(d);
    let one_more =
        |d: &[u8]| share > 0 && d.len() > SHARE_ABOVE && texture_size(d).is_some_and(|size| may_halve(size, 1));
    let wanted: Vec<usize> = (0..entries.len())
        .filter(|&i| {
            let d = &entries[i].data;
            halvings_for(d, step) > 0 || to_compress(d) || one_more(d)
        })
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
    let mut reduced: Vec<Reduced> = moving
        .par_iter()
        .map(|&i| {
            let e = &entries[i];
            let compressed = if to_compress(&e.data) { compress_texture(&e.data) } else { None };
            let full = compressed.map_or(Cow::Borrowed(e.data.as_slice()), Cow::Owned);
            // How often it is still halved depends on what is left of it.
            let halvings = if fixed.contains(&e.path_hash) { 0 } else { halvings_for(&full, step) };
            let small = reduce_texture(&full, halvings);
            Reduced { i, full, halvings: if small.is_some() { halvings } else { 0 }, small }
        })
        .collect();
    if share > 0 {
        let more = |r: &Reduced| one_more(r.now()) && !fixed.contains(&entries[r.i].path_hash);
        halve_share(&mut reduced, share, more);
    }
    let reduced: Vec<(usize, u32, Vec<u8>)> = reduced
        .into_iter()
        .filter_map(|r| match (r.small, r.full) {
            (Some(small), _) => Some((r.i, r.halvings, small)),
            (None, Cow::Owned(compressed)) => Some((r.i, 0, compressed)),
            (None, Cow::Borrowed(_)) => None,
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
            let how = ["half size", "a quarter of its size", "an eighth of its size", "a sixteenth of its size"]
                [(n as usize - 1).min(3)];
            format!("Texture reduced to {how} to fit: {file} ({}x{} -> {}x{})", from.0, from.1, to.0, to.1)
        };
        notes.entry(e.path_hash).or_insert((e.data.len(), note));
        e.data = bytes;
    }
    let mut notes: Vec<(usize, String)> = notes.into_values().collect();
    notes.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    notes.into_iter().map(|(_, n)| n).collect()
}

/// Halve `share` percent of the textures `may` allows once more: those that lose the least detail by it.
/// Copies of one file count once and stay equal.
fn halve_share(textures: &mut [Reduced], share: usize, may: impl Fn(&Reduced) -> bool + Sync) {
    // Those whose loss cannot be told come last.
    let ranked: Vec<Option<(u64, u128)>> = textures
        .par_iter()
        .map(|r| may(r).then(|| (detail_lost_by_halving(r.now()).unwrap_or(u64::MAX), xxh3_128(r.now()))))
        .collect();
    let all: BTreeSet<(u64, u128)> = ranked.iter().flatten().copied().collect();
    let chosen: HashSet<(u64, u128)> = all.iter().take((all.len() * share).div_ceil(100)).copied().collect();
    textures.par_iter_mut().zip(&ranked).for_each(|(r, rank)| {
        if rank.is_some_and(|k| chosen.contains(&k)) {
            if let Some(small) = reduce_texture(&r.full, r.halvings + 1) {
                (r.small, r.halvings) = (Some(small), r.halvings + 1);
            }
        }
    });
}

/// Whether the planners can write the texture over its stock entry without losing anything, once
/// they give it the format or the mip levels of the stock file.
fn fits_once_shrunk(e: &ModEntry, stock: &Readers, index: &GameIndex) -> bool {
    stock_slots(e, index).iter().any(|(wad, slot)| {
        let shrunk = stock.entry(wad, slot).ok().and_then(|old| lossless_shrink_for_slot(&e.data, &old));
        shrunk.is_some_and(|s| fits_slot(&s, slot))
    })
}
