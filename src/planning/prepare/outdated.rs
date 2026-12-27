//! Mods made for an older version of the game.
//!
//! Every value of a BIN is stored with its type, and the game skips one that does not have the type it
//! expects there. Riot changes those types: a file that used to be named by its path is now named by the hash
//! of it. A skin from before such a change has lost its animations or textures for the game, and may end it
//! while it loads (`Missing data: 0x0`).
//!
//! The values with an old type get the one the installed game has, as its own BINs show it
//! ([`GameIndex::champion_types`], and the BINs the mod replaces). A property those do not have stays as it is,
//! and so does a value that cannot be converted: the game skips them, as it did before.
//!
//! A few properties named a file by a 4-byte hash of its path, which says nothing by itself: mostly the texture
//! an effect swaps for another one in the colour-blind mode (`VfxAssetRemap`). That texture is one of the same
//! effect, so its path is there. Tools that move the files of a mod into a folder of their own write the new
//! path there but cannot see the hash, so the path without one of its folders counts too.

use crate::files::norm_path;
use crate::formats::gamedata::{ClassSchema, Shape};
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::*;
use crate::formats::wad::path_hash;
use crate::game::index::{types_in, GameIndex};
use rayon::prelude::*;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use xxhash_rust::xxh3::xxh3_64;

/// The class of a swap of one asset of an effect for another.
const SWAP: &str = "VfxAssetRemap";

/// Give the values in the BINs of `loaded` the types the game has for them: how many got another one, and how
/// many should have. `former`: earlier names of files, by their path in the BINs.
pub(super) fn update_types(
    loaded: &mut LoadedMod,
    index: &GameIndex,
    former: &HashMap<String, Vec<String>>,
) -> (usize, usize) {
    let bins: Vec<usize> = (0..loaded.entries.len()).filter(|&i| is_prop_like(&loaded.entries[i].data)).collect();
    if bins.is_empty() {
        return (0, 0);
    }
    let files: HashSet<u64> = loaded.entries.iter().map(|e| e.path_hash).collect();
    let replaced: HashSet<u64> = bins.iter().map(|&i| loaded.entries[i].path_hash).collect();
    let game = Game {
        champions: index.champion_types(),
        replaced: types_in(
            replaced.into_par_iter().filter_map(|h| index.read_hash(index.owners_of(h).first()?, h).ok()?),
        ),
        has_file: &|h| files.contains(&h) || !index.owners_of(h).is_empty(),
        former,
        swap: fnv1a_32(SWAP),
    };
    let looked_at: Vec<(usize, Old, Option<Vec<u8>>)> = bins
        .into_par_iter()
        .filter_map(|i| game.updated(&loaded.entries[i].data).map(|(old, bin)| (i, old, bin)))
        .collect();
    let mut old = Old::default();
    for (i, of_bin, bin) in looked_at {
        old += of_bin;
        if let Some(bin) = bin {
            loaded.entries[i].data = bin;
        }
    }
    if old.updated + old.left > 0 {
        eprintln!("[MOD  ] made for an older game: {} value(s) updated, {} left", old.updated, old.left);
    }
    (old.updated, old.left)
}

/// Values with a type the game does not have for them.
#[derive(Default, Clone, Copy)]
struct Old {
    updated: usize,
    /// Without a present form.
    left: usize,
}

impl std::ops::AddAssign for Old {
    fn add_assign(&mut self, more: Old) {
        self.updated += more.updated;
        self.left += more.left;
    }
}

/// What the installed game expects.
struct Game<'a> {
    champions: &'a ClassSchema,
    /// Types in the BINs the mod replaces.
    replaced: ClassSchema,
    /// Whether a file is in the mod or in the game.
    has_file: &'a (dyn Fn(u64) -> bool + Sync),
    former: &'a HashMap<String, Vec<String>>,
    /// Class hash of [`SWAP`].
    swap: u32,
}

/// The paths an object names, for the values that name one of them by a 4-byte hash.
struct Paths<'a> {
    object: &'a [u8],
    by_hash: OnceCell<HashMap<u32, String>>,
}

impl Game<'_> {
    /// The old values of `bin`, and what it is with the types of the game when some of them could be updated.
    fn updated(&self, bin: &[u8]) -> Option<(Old, Option<Vec<u8>>)> {
        let mut bin = PropBin::parse(bin).ok()?;
        let mut old = Old::default();
        for (class, blob) in bin.classes.iter().zip(&mut bin.objects) {
            let Ok(mut object) = decode_object(*class, blob) else { continue };
            let paths = Paths { object: blob, by_hash: OnceCell::new() };
            let of_object = self.update_fields(*class, &mut object.fields, &paths);
            if of_object.updated > 0 {
                *blob = encode_object(&object).ok()?;
            }
            old += of_object;
        }
        Some((old, (old.updated > 0).then(|| bin.to_bytes())))
    }

    fn update_fields(&self, class: u32, fields: &mut [BinField], paths: &Paths) -> Old {
        let mut old = Old::default();
        for BinField { name, value } in fields {
            let shape = self.replaced.shape(class, *name).or_else(|| self.champions.shape(class, *name));
            if let Some(shape) = shape.filter(|s| !s.is_of(value)) {
                let is_dead_swap = class == self.swap && matches!(value, BinValue::Hash(_));
                match self.converted(value, shape).or_else(|| self.named_by_hash(value, shape, paths)) {
                    Some(new) => {
                        *value = new;
                        old.updated += 1;
                    }
                    // Its effect does not have what it swaps: it never did anything.
                    None if is_dead_swap => {}
                    None => old.left += 1,
                }
            }
            self.update_inside(value, &mut old, paths);
        }
        old
    }

    /// [`Game::update_fields`] for the structs `value` holds.
    fn update_inside(&self, value: &mut BinValue, old: &mut Old, paths: &Paths) {
        match value {
            BinValue::Struct(_, Some(s)) => *old += self.update_fields(s.class_hash, &mut s.fields, paths),
            BinValue::List(_, _, items) => items.iter_mut().for_each(|v| self.update_inside(v, old, paths)),
            BinValue::Option(_, Some(v)) => self.update_inside(v, old, paths),
            BinValue::Map(_, _, pairs) => pairs.iter_mut().for_each(|(_, v)| self.update_inside(v, old, paths)),
            _ => {}
        }
    }

    /// The file a 4-byte hash names, when it is one of `paths` and the game wants a file there.
    fn named_by_hash(&self, value: &BinValue, to: &Shape, paths: &Paths) -> Option<BinValue> {
        let hash = value.object_ref().filter(|_| to.kind == KIND_FILE && matches!(value, BinValue::Hash(_)))?;
        let by_hash = paths.by_hash.get_or_init(|| self.old_hashes(paths.object));
        let file = self.file(by_hash.get(&hash)?);
        Some(BinValue::Fixed(KIND_FILE, file.to_le_bytes().to_vec()))
    }

    /// The paths in `object` by the 4-byte hash of every name they may have had.
    fn old_hashes(&self, object: &[u8]) -> HashMap<u32, String> {
        let mut out: HashMap<u32, String> = HashMap::new();
        let mut in_folder: Vec<(u32, String)> = Vec::new();
        for path in path_strings(object) {
            let path = norm_path(path);
            let former = self.former.get(&path).into_iter().flatten();
            for name in former.chain([&path]).flat_map(|name| texture_path_variants(name)) {
                out.entry(fnv1a_32(&name)).or_insert_with(|| path.clone());
                let folders: Vec<&str> = name.split('/').collect();
                in_folder.extend((0..folders.len() - 1).map(|skipped| {
                    let left = [&folders[..skipped], &folders[skipped + 1..]].concat().join("/");
                    (fnv1a_32(&left), path.clone())
                }));
            }
        }
        for (hash, path) in in_folder {
            out.entry(hash).or_insert(path);
        }
        out
    }

    /// `value` as the type `to`, whole or not at all.
    fn converted(&self, value: &BinValue, to: &Shape) -> Option<BinValue> {
        let item = to.item.unwrap_or(KIND_NONE);
        Some(match (value, to.kind) {
            (BinValue::List(_, _, items), KIND_LIST | KIND_LIST2) => {
                let items = items.iter().map(|v| self.converted_item(v, item, to.width)).collect::<Option<_>>()?;
                BinValue::List(to.kind, item, items)
            }
            (BinValue::Option(_, None), KIND_OPTION) => BinValue::Option(item, None),
            (BinValue::Option(_, Some(v)), KIND_OPTION) => {
                BinValue::Option(item, Some(Box::new(self.converted_item(v, item, to.width)?)))
            }
            (BinValue::Map(_, _, pairs), KIND_MAP) => {
                let key = to.key.unwrap_or(KIND_NONE);
                let pair = |(k, v): &(BinValue, BinValue)| {
                    Some((self.converted_item(k, key, to.key_width)?, self.converted_item(v, item, to.width)?))
                };
                BinValue::Map(key, item, pairs.iter().map(pair).collect::<Option<_>>()?)
            }
            _ => self.converted_item(value, to.kind, to.width)?,
        })
    }

    /// A value that is no container as one of `kind`; a hash of `width` bytes.
    fn converted_item(&self, value: &BinValue, kind: u8, width: usize) -> Option<BinValue> {
        Some(match (value, kind) {
            (BinValue::Hash(b), KIND_HASH) if b.len() == width => value.clone(),
            (BinValue::Hash(_), KIND_HASH) => return None,
            (v, _) if v.kind() == kind => value.clone(),
            (BinValue::String(path), KIND_FILE) => {
                BinValue::Fixed(KIND_FILE, self.file(std::str::from_utf8(path).ok()?).to_le_bytes().to_vec())
            }
            // The names of materials (`StaticMaterialDef`), since patch 16.21.
            (BinValue::String(name), KIND_HASH) if width == 8 => {
                BinValue::Hash(xxh3_64(&name.to_ascii_lowercase()).to_le_bytes().to_vec())
            }
            (BinValue::Fixed(KIND_LINK, b), KIND_HASH) if width == 4 => BinValue::Hash(b.clone()),
            (BinValue::Hash(b), KIND_LINK) if b.len() == 4 => BinValue::Fixed(KIND_LINK, b.clone()),
            (BinValue::Fixed(KIND_BOOL, b), KIND_FLAG) | (BinValue::Fixed(KIND_FLAG, b), KIND_BOOL) => {
                BinValue::Fixed(kind, b.clone())
            }
            (BinValue::Struct(_, Some(s)), KIND_POINTER | KIND_EMBED) => BinValue::Struct(kind, Some(s.clone())),
            (BinValue::Fixed(from, b), _) => BinValue::Fixed(kind, integer(*from, b, kind)?),
            _ => return None,
        })
    }

    /// How the game names the file at `path`: by its hash, or 0 for no file. When there is no such file
    /// but one with the other extension of a texture, that one: the game used to look for both.
    fn file(&self, path: &str) -> u64 {
        if path.is_empty() {
            return 0;
        }
        let named = texture_path_variants(path).into_iter().map(|p| path_hash(&p));
        named.clone().find(|&h| (self.has_file)(h)).or_else(|| named.clone().next()).unwrap_or(0)
    }
}

/// The integer `bytes` of kind `from` as one of kind `to`, if both are integers and it fits.
fn integer(from: u8, bytes: &[u8], to: u8) -> Option<Vec<u8>> {
    /// Size, and whether it has a sign.
    fn layout(kind: u8) -> Option<(usize, bool)> {
        Some(match kind {
            KIND_I8 => (1, true),
            KIND_U8 => (1, false),
            KIND_I16 => (2, true),
            KIND_U16 => (2, false),
            KIND_I32 => (4, true),
            KIND_U32 => (4, false),
            KIND_I64 => (8, true),
            KIND_U64 => (8, false),
            _ => return None,
        })
    }
    let ((_, signed), (size, to_signed)) = (layout(from)?, layout(to)?);
    let filler = if signed && bytes.last()? & 0x80 != 0 { 0xFF } else { 0 };
    let mut wide = [filler; 16];
    wide[..bytes.len()].copy_from_slice(bytes);
    let n = i128::from_le_bytes(wide);
    let bits = 8 * size as u32 - to_signed as u32;
    let fits = n < 1 << bits && n >= if to_signed { -(1 << bits) } else { 0 };
    fits.then(|| n.to_le_bytes()[..size].to_vec())
}
