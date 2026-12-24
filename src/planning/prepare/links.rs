//! The BINs several skins share, which get other names.
//!
//! The game keeps what some skins of a champion have in common in a BIN named after all of them
//! (`ekko_multi_skins_skin0_skins_skin2.bin`), so another skin gives it another name. A mod made before that
//! links a BIN that is gone, and what it held is missing in the game: mostly effects.
//!
//! Such links are taken out, and a skin BIN that asks for an object it does not load gets a link to the BIN
//! of its champion that has the object now.

use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{decode_object, is_prop_like, object_hash, PropBin};
use crate::formats::wad::path_hash;
use crate::game::index::GameIndex;
use crate::planning::asset::{detect_skin_bins_with, skin_bin_path, DetectedSkinBin};
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

/// Take the links that lead nowhere out of the BINs of `loaded`, and link what its skins lack: how many links
/// changed.
pub(super) fn update_links(loaded: &mut LoadedMod, index: &GameIndex) -> usize {
    let removed = remove_dead_links(loaded, index);
    let skins = detect_skin_bins_with(loaded, Some(index));
    let bins = loaded.entries.par_iter().filter(|e| is_prop_like(&e.data));
    let own: HashMap<u64, Arc<Bin>> =
        bins.filter_map(|e| Some((e.path_hash, Arc::new(Bin::of_mod(&e.data)?)))).collect();
    let mut added = 0;
    for of_champion in skins.chunk_by(|a, b| a.champion == b.champion) {
        let champion = Champion::new(&of_champion[0].champion, &own, index);
        let missing = |skin: &DetectedSkinBin| {
            let path_of = |character: &str| path_hash(&skin_bin_path(character, skin.skin_id));
            let mut loaded = Loaded::default();
            // A companion (Zed's shadow) counts on what the same skin of its champion loads.
            if skin.character != skin.champion {
                champion.missing_links(path_of(&skin.champion), &mut loaded, index);
            }
            champion.missing_links(path_of(&skin.character), &mut loaded, index)
        };
        let links: Vec<Vec<String>> = of_champion.par_iter().map(missing).collect();
        for (skin, links) in of_champion.iter().zip(links).filter(|(_, links)| !links.is_empty()) {
            let data = &mut loaded.entries[skin.entry_index].data;
            let Some(mut bin) = with_links(data) else { continue };
            added += links.len();
            bin.dependencies.extend(links.into_iter().map(String::into_bytes));
            *data = bin.to_bytes();
        }
    }
    if removed + added > 0 {
        eprintln!("[MOD  ] shared BINs: {removed} link(s) to gone ones removed, {added} to present ones added");
    }
    removed + added
}

/// `data` as a BIN that can link others.
fn with_links(data: &[u8]) -> Option<PropBin> {
    PropBin::parse(data).ok().filter(|bin| !bin.is_ptch() && bin.version >= 2)
}

fn links_of(bin: &PropBin) -> Vec<String> {
    bin.dependencies.iter().map(|d| String::from_utf8_lossy(d).into_owned()).collect()
}

/// Take out the links to BINs neither the mod nor the game has, and count them. One the game's own BIN at
/// that path has as well stays.
fn remove_dead_links(loaded: &mut LoadedMod, index: &GameIndex) -> usize {
    let files: HashSet<u64> = loaded.entries.iter().map(|e| e.path_hash).collect();
    let is_dead = |link: u64| !files.contains(&link) && index.owner_wads(link).is_empty();
    let clean = |path: u64, data: &mut Vec<u8>| {
        let mut bin = with_links(data)?;
        let mut dead: HashSet<u64> = links_of(&bin).iter().map(|l| path_hash(l)).filter(|h| is_dead(*h)).collect();
        if dead.is_empty() {
            return None;
        }
        if let Some(stock) = read(index, path).and_then(|data| PropBin::parse(&data).ok()) {
            links_of(&stock).iter().for_each(|l| {
                dead.remove(&path_hash(l));
            });
        }
        let before = bin.dependencies.len();
        bin.dependencies.retain(|d| !dead.contains(&path_hash(&String::from_utf8_lossy(d))));
        let removed = before - bin.dependencies.len();
        if removed > 0 {
            *data = bin.to_bytes();
        }
        Some(removed)
    };
    let bins = loaded.entries.par_iter_mut().filter(|e| is_prop_like(&e.data));
    bins.filter_map(|e| clean(e.path_hash, &mut e.data)).sum()
}

/// A file of the game.
fn read(index: &GameIndex, path: u64) -> Option<Vec<u8>> {
    index.read_hash(index.owners_of(path).first()?, path).ok()?
}

/// A BIN as far as links go.
struct Bin {
    of_mod: bool,
    links: Vec<String>,
    /// Path hashes of its objects.
    objects: Vec<u32>,
    /// Objects those ask for (of a BIN of the game: read when needed).
    asks: OnceLock<Vec<u32>>,
}

impl Bin {
    fn of_game(data: &[u8]) -> Option<Bin> {
        let bin = PropBin::parse(data).ok()?;
        let objects = bin.objects.iter().filter_map(|blob| object_hash(blob)).collect();
        Some(Bin { of_mod: false, links: links_of(&bin), objects, asks: OnceLock::new() })
    }

    fn of_mod(data: &[u8]) -> Option<Bin> {
        Some(Bin { of_mod: true, asks: asks_of(data).into(), ..Bin::of_game(data)? })
    }
}

/// The objects a BIN links.
fn asks_of(data: &[u8]) -> Vec<u32> {
    let mut asks = HashSet::new();
    let Ok(bin) = PropBin::parse(data) else { return Vec::new() };
    for (class, blob) in bin.classes.iter().zip(&bin.objects) {
        if let Ok(object) = decode_object(*class, blob) {
            object.visit(&mut |v| asks.extend(v.link_target()));
        }
    }
    asks.into_iter().collect()
}

/// The BINs of a champion, the mod's in place of the game's.
struct Champion {
    bins: HashMap<u64, Arc<Bin>>,
    /// The BINs of its WAD that others of the game link: their paths.
    shared: HashMap<u64, String>,
    /// Object -> the one of those that has it.
    holders: HashMap<u32, u64>,
}

impl Champion {
    fn new(name: &str, own: &HashMap<u64, Arc<Bin>>, index: &GameIndex) -> Champion {
        let refs = index.bin_refs(&format!("{name}.wad.client"));
        let of_wad: HashSet<u64> = refs.map_or(HashSet::new(), |r| r.iter().map(|b| b.bin_path_hash).collect());
        let links = |bin: &Arc<Bin>| bin.links.iter().map(|l| path_hash(l)).collect::<Vec<_>>();
        let mut stock: HashMap<u64, Arc<Bin>> = HashMap::new();
        let mut next: HashSet<u64> = of_wad.iter().copied().chain(own.values().flat_map(links)).collect();
        while !next.is_empty() {
            let bins = next.par_iter().filter_map(|&h| Some((h, Arc::new(Bin::of_game(&read(index, h)?)?))));
            let more: Vec<(u64, Arc<Bin>)> = bins.collect();
            next = more.iter().flat_map(|(_, bin)| links(bin)).collect();
            stock.extend(more);
            next.retain(|h| !stock.contains_key(h) && !index.owner_wads(*h).is_empty());
        }
        let linked = stock.values().flat_map(|bin| &bin.links).map(|l| (path_hash(l), l));
        let mut shared: HashMap<u64, String> = HashMap::new();
        for (h, link) in linked.filter(|(h, _)| of_wad.contains(h)) {
            // Of two spellings the same one each time.
            let path = shared.entry(h).or_insert_with(|| link.clone());
            if link < path {
                *path = link.clone();
            }
        }
        let mut bins = stock;
        bins.extend(own.iter().map(|(h, bin)| (*h, bin.clone())));
        // Of two with the same object the one with fewer others, for every skin alike.
        let mut by_size: Vec<u64> = shared.keys().filter(|h| bins.contains_key(h)).copied().collect();
        by_size.sort_unstable_by_key(|h| Reverse((bins[h].objects.len(), *h)));
        let holders = by_size.iter().flat_map(|h| bins[h].objects.iter().map(|o| (*o, *h))).collect();
        Champion { bins, shared, holders }
    }

    /// `start` and the BINs it links, and those in turn, but for the ones in `known`.
    fn loaded_with(&self, start: u64, known: &HashSet<u64>) -> HashMap<u64, &Bin> {
        let (mut found, mut next) = (HashMap::new(), vec![start]);
        while let Some(h) = next.pop() {
            let Some(bin) = self.bins.get(&h).filter(|_| !known.contains(&h) && !found.contains_key(&h)) else {
                continue;
            };
            next.extend(bin.links.iter().map(|l| path_hash(l)));
            found.insert(h, &**bin);
        }
        found
    }

    /// The links the mod's BIN `skin` needs to load the objects it asks for, when `loaded` is there already
    /// (what it loads is added). A BIN that would bring an object a second time is left out: which of the two
    /// the game takes is not known.
    fn missing_links(&self, skin: u64, loaded: &mut Loaded, index: &GameIndex) -> Vec<String> {
        loaded.add(self.loaded_with(skin, &loaded.bins));
        let (mut links, mut refused) = (Vec::new(), HashSet::new());
        loop {
            let lacking = loaded.asks.iter().filter(|o| !loaded.objects.contains(o));
            let holders = lacking.filter_map(|o| self.holders.get(o)).filter(|h| !refused.contains(*h));
            let Some(&holder) = holders.min() else { return links };
            let more = self.loaded_with(holder, &loaded.bins);
            if more.values().any(|bin| bin.objects.iter().any(|o| loaded.objects.contains(o))) {
                refused.insert(holder);
                continue;
            }
            loaded.add(more);
            let asked = || read(index, holder).map_or(Vec::new(), |data| asks_of(&data));
            loaded.asks.extend(self.bins[&holder].asks.get_or_init(asked));
            links.push(self.shared[&holder].clone());
        }
    }
}

/// What the game has loaded, as far as links go.
#[derive(Default)]
struct Loaded {
    bins: HashSet<u64>,
    objects: HashSet<u32>,
    /// What the BINs of the mod among them ask for.
    asks: HashSet<u32>,
}

impl Loaded {
    fn add(&mut self, bins: HashMap<u64, &Bin>) {
        for (h, bin) in bins {
            self.bins.insert(h);
            self.objects.extend(&bin.objects);
            self.asks.extend(bin.asks.get().filter(|_| bin.of_mod).into_iter().flatten());
        }
    }
}
