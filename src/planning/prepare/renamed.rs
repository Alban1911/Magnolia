//! Files a mod names that are not there, but whose content is.
//!
//! The names of many files of the game used to have a tag that said what they belong to
//! (`smoke.skins_ahri_hol.tex`). The game has dropped it everywhere: the same file is `smoke.tex` now, in the
//! same folder, and an effect that names the old one shows nothing or a white square. Such a path becomes the
//! present one, whatever kind of file it is.
//!
//! A texture that is not in that folder either may still be there under its name in another one: mods bring
//! copies of the game's textures in folders of their own, and authors forget some. One the mod uses elsewhere,
//! or among the textures all champions share, stands in for it, if every one of that name is the same picture.
//!
//! The game only loads some of its WADs in a match. What is in none that comes with the mod (a texture only TFT
//! uses) would still be missing: the mod gets a copy of it.
//!
//! What stays missing in a folder only the mod has cannot have been taken away by an update of the game.

use super::missing::{is_file, is_there};
use super::stock_file;
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::formats::propbin::{is_prop_like, texture_path_variants, PropBin};
use crate::formats::textures::same_picture;
use crate::formats::wad::{path_hash, WadName};
use crate::game::index::GameIndex;
use crate::game::livecheck::fixed_mount_order;
use crate::game::selfcheck::names;
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Where the game keeps the textures of effects that belong to no champion.
const SHARED_TEXTURES: &str = "assets/shared/particles";

/// The folders of the game below `assets/`.
const GAME_FOLDERS: [&str; 21] = [
    "augments",
    "challenges",
    "characters",
    "currencies",
    "events",
    "items",
    "loadouts",
    "loot",
    "maps",
    "missions",
    "particles",
    "perks",
    "playertitles",
    "recommendations",
    "seasons",
    "shared",
    "sounds",
    "spells",
    "store",
    "strawberry",
    "ux",
];

/// What [`update_paths`] found.
#[derive(Default)]
pub(super) struct Renamed {
    /// Files that are found again.
    pub(super) done: usize,
    /// What the mod called each of them, by the present path.
    pub(super) former: HashMap<String, Vec<String>>,
    /// Path hashes of missing files in folders the game does not have.
    pub(super) never_there: HashSet<u64>,
}

/// Where the files a mod names are.
struct Files<'a> {
    loaded: &'a LoadedMod,
    index: &'a GameIndex,
    /// Path hashes of the mod's files, and where they are in it.
    own: HashMap<u64, usize>,
    /// The WADs of the game that are loaded whenever the mod is.
    with_mod: HashSet<&'a str>,
}

impl<'a> Files<'a> {
    fn new(loaded: &'a LoadedMod, index: &'a GameIndex) -> Files<'a> {
        // A champion is loaded with its voices, which are in a WAD for each language.
        let of_mod: HashSet<String> =
            loaded.entries.iter().filter_map(|e| Some(WadName::parse(&e.wad)?.stem.to_string())).collect();
        let with_it = index.wads().iter().filter(|w| of_mod.contains(&*w.name.stem)).map(|w| w.rel.as_str());
        let always = fixed_mount_order("");
        Files {
            loaded,
            index,
            own: loaded.entries.iter().enumerate().map(|(i, e)| (e.path_hash, i)).collect(),
            with_mod: with_it.chain(always.iter().filter_map(|wad| index.rel(wad))).collect(),
        }
    }

    /// Whether the mod can count on the file at `path`: another champion's is only there when somebody plays it.
    fn is_loaded(&self, path: &str) -> bool {
        let hash = path_hash(path);
        self.own.contains_key(&hash) || self.index.owners_of(hash).iter().any(|wad| self.with_mod.contains(wad))
    }

    /// `path` as the file there is spelled, if there is one: a texture may have either extension.
    fn present(&self, path: &str) -> Option<String> {
        let is_there = |path: &String| {
            let hash = path_hash(path);
            self.own.contains_key(&hash) || is_there(hash, self.index)
        };
        let there: Vec<String> = texture_path_variants(path).into_iter().filter(is_there).collect();
        there.iter().find(|path| self.is_loaded(path)).or(there.first()).cloned()
    }

    fn read(&self, path: &str) -> Option<Cow<'a, [u8]>> {
        let hash = path_hash(path);
        match self.own.get(&hash) {
            Some(&i) => Some(Cow::Borrowed(&self.loaded.entries[i].data)),
            None => stock_file(self.index, hash).map(Cow::Owned),
        }
    }

    /// The path of the missing file `path` now. `used`: the textures the mod names, by [`stem`].
    fn find(&self, path: &str, used: &HashMap<String, Vec<String>>) -> Option<String> {
        let (folder, file) = path.rsplit_once('/')?;
        let bare = without_tag(file);
        if let Some(there) = bare.as_ref().and_then(|bare| self.present(&format!("{folder}/{bare}"))) {
            return Some(there);
        }
        let mut found: Vec<String> = Vec::new();
        for name in [Some(file), bare.as_deref()].into_iter().flatten().filter_map(stem) {
            found.extend(used.get(name).into_iter().flatten().cloned());
            found.extend(self.present(&format!("{SHARED_TEXTURES}/{name}.dds")));
        }
        // First those the mod needs no copy of: its own, then what is loaded with it.
        found
            .sort_by_cached_key(|path| (!self.own.contains_key(&path_hash(path)), !self.is_loaded(path), path.clone()));
        found.dedup();
        let first = self.read(found.first()?)?;
        let same = found[1..].iter().all(|path| self.read(path).is_some_and(|data| same_picture(&first, &data)));
        same.then(|| found.swap_remove(0))
    }
}

/// Replace the paths in the BINs of `loaded` that lead nowhere by those of the same files. One the game may not
/// have loaded becomes a file of the mod, under the name the mod has for it.
pub(super) fn update_paths(loaded: &mut LoadedMod, index: &GameIndex) -> Renamed {
    let files = Files::new(loaded, index);
    let of_bin = |e: &ModEntry| -> HashSet<String> {
        let paths = names(&e.data).unwrap_or_default().into_iter().filter_map(|(_, path)| path);
        paths.filter(|path| is_file(path)).collect()
    };
    let bins: Vec<&ModEntry> = loaded.entries.iter().filter(|e| is_prop_like(&e.data)).collect();
    let paths: Vec<HashSet<String>> = bins.par_iter().map(|e| of_bin(e)).collect();
    // Each path, with the WAD of the first BIN that names it.
    let mut named: BTreeMap<&str, &str> = BTreeMap::new();
    for (bin, paths) in bins.iter().zip(&paths) {
        paths.iter().for_each(|path| {
            named.entry(path).or_insert(&bin.wad);
        });
    }
    let mut missing: Vec<(&str, &str)> = Vec::new();
    let mut used: HashMap<String, Vec<String>> = HashMap::new();
    for (path, wad) in named {
        let Some(there) = files.present(path) else {
            missing.push((path, wad));
            continue;
        };
        if let Some(name) = there.rsplit('/').next().and_then(stem) {
            used.entry(name.to_string()).or_default().push(there);
        }
    }

    let found: Vec<Option<String>> = missing.par_iter().map(|(path, _)| files.find(path, &used)).collect();
    let mut out = Renamed::default();
    let mut redirects: HashMap<u64, String> = HashMap::new();
    let mut brought: Vec<ModEntry> = Vec::new();
    for ((old, wad), new) in missing.into_iter().zip(found) {
        let hash = path_hash(old);
        let Some(new) = new else {
            if !in_game_folder(old) {
                out.never_there.insert(hash);
            }
            continue;
        };
        eprintln!("[MOD  ] {old} is gone: {new} instead");
        if files.is_loaded(&new) {
            redirects.insert(hash, new.clone());
            out.former.entry(new).or_default().push(old.to_string());
        } else if let Some(data) = files.read(&new) {
            let (wad, data) = (wad.to_string(), data.into_owned());
            brought.push(ModEntry { wad, path_hash: hash, path_hint: Some(old.to_string()), data });
        }
    }
    out.done = redirects.len() + brought.len();
    if !redirects.is_empty() {
        loaded.entries.par_iter_mut().filter(|e| is_prop_like(&e.data)).for_each(|e| {
            let Ok(mut bin) = PropBin::parse(&e.data) else { return };
            if bin.rewrite_paths(&redirects).is_ok_and(|n| n > 0) {
                e.data = bin.to_bytes();
            }
        });
    }
    loaded.entries.extend(brought);
    out
}

/// A file name without the tag before its extension: `smoke.dds` for `smoke.tft_set12.dds`. A number is none:
/// it counts files of the same name.
fn without_tag(file: &str) -> Option<String> {
    let (rest, ext) = file.rsplit_once('.')?;
    let (name, tag) = rest.rsplit_once('.')?;
    let is_tag = tag.starts_with(|c: char| c.is_ascii_alphabetic());
    (is_tag && !name.is_empty()).then(|| format!("{name}.{ext}"))
}

/// The name of a texture without its extension, which may be either.
fn stem(file: &str) -> Option<&str> {
    file.strip_suffix(".dds").or_else(|| file.strip_suffix(".tex"))
}

/// Whether the game has the folder of `path`, as far as its top one tells.
fn in_game_folder(path: &str) -> bool {
    let folder = path.strip_prefix("assets/").and_then(|p| p.split('/').next());
    folder.is_none_or(|f| GAME_FOLDERS.contains(&f))
}
