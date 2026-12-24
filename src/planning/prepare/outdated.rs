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

use crate::formats::gamedata::{ClassSchema, Shape};
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::*;
use crate::formats::wad::path_hash;
use crate::game::index::{types_in, GameIndex};
use rayon::prelude::*;
use std::collections::HashSet;
use xxhash_rust::xxh3::xxh3_64;

/// Give the values in the BINs of `loaded` the types the game has for them: how many got another one, and how
/// many should have.
pub(super) fn update_types(loaded: &mut LoadedMod, index: &GameIndex) -> (usize, usize) {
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
}

impl Game<'_> {
    /// The old values of `bin`, and what it is with the types of the game when some of them could be updated.
    fn updated(&self, bin: &[u8]) -> Option<(Old, Option<Vec<u8>>)> {
        let mut bin = PropBin::parse(bin).ok()?;
        let mut old = Old::default();
        for (class, blob) in bin.classes.iter().zip(&mut bin.objects) {
            let Ok(mut object) = decode_object(*class, blob) else { continue };
            let of_object = self.update_fields(*class, &mut object.fields);
            if of_object.updated > 0 {
                *blob = encode_object(&object).ok()?;
            }
            old += of_object;
        }
        Some((old, (old.updated > 0).then(|| bin.to_bytes())))
    }

    fn update_fields(&self, class: u32, fields: &mut [BinField]) -> Old {
        let mut old = Old::default();
        for BinField { name, value } in fields {
            let shape = self.replaced.shape(class, *name).or_else(|| self.champions.shape(class, *name));
            if let Some(shape) = shape.filter(|s| !s.is_of(value)) {
                match self.converted(value, shape) {
                    Some(new) => {
                        *value = new;
                        old.updated += 1;
                    }
                    None => old.left += 1,
                }
            }
            self.update_inside(value, &mut old);
        }
        old
    }

    /// [`Game::update_fields`] for the structs `value` holds.
    fn update_inside(&self, value: &mut BinValue, old: &mut Old) {
        match value {
            BinValue::Struct(_, Some(s)) => *old += self.update_fields(s.class_hash, &mut s.fields),
            BinValue::List(_, _, items) => items.iter_mut().for_each(|v| self.update_inside(v, old)),
            BinValue::Option(_, Some(v)) => self.update_inside(v, old),
            BinValue::Map(_, _, pairs) => pairs.iter_mut().for_each(|(_, v)| self.update_inside(v, old)),
            _ => {}
        }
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
