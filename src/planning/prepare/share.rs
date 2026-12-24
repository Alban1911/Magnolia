//! What the skins of a mod have in common, once.
//!
//! A mod that looks the same on every skin of a champion has its skin BIN again for each of them: the few
//! objects named after the skin, and all the others as they are in the BIN next to it. Those others go into
//! one BIN that the skin BINs link, the way the game's own skins share objects. What is left of a skin BIN
//! mostly fits its stock slot.
//!
//! An object stays in its skin BINs when it names one that does, or when a BIN they link defines it as well:
//! which of the two the game uses may depend on where the object is.

use crate::files::norm_path;
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::formats::propbin::{decode_object, is_prop_like, object_hash, PropBin};
use crate::formats::wad::{path_hash, TocEntry};
use crate::game::index::GameIndex;
use crate::packing::fit::{fit_slot, SlotDims};
use crate::planning::asset::{detect_skin_bins_with, skin_bin_path, DetectedSkinBin};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Common objects smaller than this together are not worth a slot of their own.
const MIN_SHARED: usize = 4096;

/// A skin BIN of the mod.
struct Skin {
    /// Index into `LoadedMod::entries`.
    entry: usize,
    bin: PropBin,
}

/// Move what the skin BINs of each champion have in common into one more BIN of the mod, unless each fits
/// its stock slot as it is.
pub(super) fn share_objects(loaded: &mut LoadedMod, index: &GameIndex) {
    let bins = detect_skin_bins_with(loaded, Some(index));
    for of_champion in bins.chunk_by(|a, b| a.champion == b.champion) {
        for (n, skins) in alike(loaded, index, of_champion).into_iter().enumerate() {
            let path = format!("data/characters/{}/skins/magnolia_shared_{n}.bin", of_champion[0].champion);
            share(loaded, index, skins, path);
        }
    }
}

/// The skin BINs among `bins` (of one champion) that link the same BINs, by those. Empty when nothing is
/// gained: a single skin, or slots that take every BIN whole.
fn alike(loaded: &LoadedMod, index: &GameIndex, bins: &[DetectedSkinBin]) -> Vec<Vec<Skin>> {
    let toc = index.rel(&format!("{}.wad.client", bins[0].champion)).and_then(|rel| index.toc(rel).ok());
    let Some(toc) = toc.filter(|_| bins.len() > 1) else { return Vec::new() };
    // Of a skin BIN the mod has in two WADs, the first is used (`planning::asset`).
    let each = bins.chunk_by(|a, b| (&a.character, a.skin_id) == (&b.character, b.skin_id)).map(|same| &same[0]);
    let in_game: Vec<(usize, TocEntry)> = each
        .filter_map(|b| Some((b.entry_index, *toc.get(path_hash(&skin_bin_path(&b.character, b.skin_id)))?)))
        .collect();
    let fits = |(i, slot): &(usize, TocEntry)| fit_slot(&loaded.entries[*i].data, SlotDims::from(slot)).is_ok();
    if in_game.len() < 2 || in_game.par_iter().all(fits) {
        return Vec::new();
    }
    let read = |&(entry, _): &(usize, TocEntry)| {
        let bin = PropBin::parse(&loaded.entries[entry].data).ok()?;
        (!bin.is_ptch()).then_some(Skin { entry, bin })
    };
    let mut groups: BTreeMap<Vec<String>, Vec<Skin>> = BTreeMap::new();
    for skin in in_game.par_iter().filter_map(read).collect::<Vec<_>>() {
        groups.entry(links_of(&skin.bin)).or_default().push(skin);
    }
    groups.into_values().filter(|g| g.len() > 1).collect()
}

fn links_of(bin: &PropBin) -> Vec<String> {
    bin.dependencies.iter().map(|d| norm_path(&String::from_utf8_lossy(d))).collect()
}

/// Move the objects all of `skins` have, the same in each, into a new BIN of the mod at `path`.
fn share(loaded: &mut LoadedMod, index: &GameIndex, mut skins: Vec<Skin>, path: String) {
    let shared = common(&skins, &linked_objects(loaded, index, links_of(&skins[0].bin)));
    let is_shared = |blob: &[u8]| object_hash(blob).is_some_and(|h| shared.contains(&h));
    let first = &skins[0].bin;
    let mut bin = PropBin { dependencies: first.dependencies.clone(), version: first.version, ..Default::default() };
    for (class, blob) in first.classes.iter().zip(&first.objects).filter(|(_, blob)| is_shared(blob)) {
        bin.classes.push(*class);
        bin.objects.push(blob.clone());
    }
    if bin.objects.iter().map(Vec::len).sum::<usize>() < MIN_SHARED {
        return;
    }
    eprintln!("[SKIN ] {} skin BINs share {} object(s)", skins.len(), bin.objects.len());
    for skin in &mut skins {
        let own = std::mem::take(&mut skin.bin.classes).into_iter().zip(std::mem::take(&mut skin.bin.objects));
        (skin.bin.classes, skin.bin.objects) = own.filter(|(_, blob)| !is_shared(blob)).unzip();
        skin.bin.dependencies.push(path.clone().into_bytes());
        loaded.entries[skin.entry].data = skin.bin.to_bytes();
    }
    let wad = loaded.entries[skins[0].entry].wad.clone();
    loaded.entries.push(ModEntry { wad, path_hash: path_hash(&path), path_hint: Some(path), data: bin.to_bytes() });
}

/// The objects (path hashes) that can be shared: each of `skins` has the same one, no BIN they link defines
/// it (`linked`), and it names nothing that stays behind.
fn common(skins: &[Skin], linked: &HashSet<u32>) -> HashSet<u32> {
    let objects_of = |bin: &'_ PropBin| -> HashMap<u32, usize> {
        bin.objects.iter().enumerate().filter_map(|(i, blob)| Some((object_hash(blob)?, i))).collect()
    };
    let first = &skins[0].bin;
    let mut shared = objects_of(first);
    let mut all: HashSet<u32> = shared.keys().copied().collect();
    shared.retain(|h, _| !linked.contains(h));
    for Skin { bin, .. } in &skins[1..] {
        let theirs = objects_of(bin);
        shared.retain(|h, i| {
            theirs.get(h).is_some_and(|&t| bin.classes[t] == first.classes[*i] && bin.objects[t] == first.objects[*i])
        });
        all.extend(theirs.into_keys());
    }
    let named: HashMap<u32, Vec<u32>> =
        shared.iter().map(|(&h, &i)| (h, objects_named(first.classes[i], &first.objects[i]))).collect();
    loop {
        let stays = |h: &u32| all.contains(h) && !shared.contains_key(h);
        let more: Vec<u32> = shared.keys().filter(|h| named[h].iter().any(stays)).copied().collect();
        if more.is_empty() {
            return shared.into_keys().collect();
        }
        more.iter().for_each(|h| {
            shared.remove(h);
        });
    }
}

/// The objects an object names: every 4 bytes that could be one's, when it cannot be decoded.
fn objects_named(class: u32, blob: &[u8]) -> Vec<u32> {
    let mut out = Vec::new();
    match decode_object(class, blob) {
        Ok(o) => o.visit(&mut |v| out.extend(v.object_ref())),
        Err(_) => out.extend(blob.windows(4).skip(4).map(|w| u32::from_le_bytes(w.try_into().expect("4 bytes")))),
    }
    out
}

/// The objects the BINs `links` define, and those they link in turn: the mod's, or else the game's.
fn linked_objects(loaded: &LoadedMod, index: &GameIndex, links: Vec<String>) -> HashSet<u32> {
    let bins = loaded.entries.iter().filter(|e| is_prop_like(&e.data));
    let of_mod: HashMap<u64, &ModEntry> = bins.map(|e| (e.path_hash, e)).collect();
    let mut seen: HashSet<u64> = HashSet::new();
    let mut objects: HashSet<u32> = HashSet::new();
    let mut next: Vec<u64> = links.iter().map(|l| path_hash(l)).collect();
    while !next.is_empty() {
        next.retain(|h| seen.insert(*h));
        let read = |h: &u64| match of_mod.get(h) {
            Some(e) => PropBin::parse(&e.data).ok(),
            None => PropBin::parse(&index.read_hash(index.owners_of(*h).first()?, *h).ok()??).ok(),
        };
        let bins: Vec<PropBin> = next.par_iter().filter_map(read).collect();
        next = bins.iter().flat_map(links_of).map(|l| path_hash(&l)).collect();
        objects.extend(bins.iter().flat_map(|b| &b.objects).filter_map(|blob| object_hash(blob)));
    }
    objects
}
