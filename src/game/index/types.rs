//! The types the installed game has for the properties of its BINs.

use super::GameIndex;
use crate::formats::gamedata::ClassSchema;
use crate::formats::wad::path_hash;
use rayon::prelude::*;

impl GameIndex {
    /// The types found in the first skin of every champion, its animations and the character record, read
    /// once. No property has two types in an install, so any BIN with a property tells its type for all others.
    pub fn champion_types(&self) -> &ClassSchema {
        if let Some(types) = self.types.get() {
            return types;
        }
        // Outside `get_or_init`, as in `GameIndex::owner_index`.
        let types = {
            let bins: Vec<(&str, String)> = (self.wads.iter())
                .filter(|w| w.name.locale.is_none())
                .filter_map(|w| Some((w.rel.as_str(), w.champion.as_deref()?)))
                .flat_map(|(wad, c)| ["skins/skin0", "animations/skin0", c].map(|bin| (wad, c, bin)))
                .map(|(wad, c, bin)| (wad, format!("data/characters/{c}/{bin}.bin")))
                .collect();
            types_in(bins.par_iter().filter_map(|(wad, path)| self.read_hash(wad, path_hash(path)).ok()?))
        };
        self.types.get_or_init(|| types)
    }
}

/// The types found in `bins`.
pub fn types_in(bins: impl ParallelIterator<Item = Vec<u8>>) -> ClassSchema {
    let read = |mut types: ClassSchema, bin: Vec<u8>| {
        types.harvest_bin(&bin);
        types
    };
    let merged = |mut a: ClassSchema, b: ClassSchema| {
        a.merge(&b);
        a
    };
    bins.fold(ClassSchema::new, read).reduce(ClassSchema::new, merged)
}
