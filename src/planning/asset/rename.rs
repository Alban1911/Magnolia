//! Renaming skin objects from one skin ID to another.

use crate::files::norm_path;
use crate::formats::propbin::{
    decode_object, encode_object, fnv1a_32, is_prop_like, object_hash, BinPatch, BinValue, PropBin, KIND_LINK,
};
use anyhow::{bail, Result};
use std::collections::{HashMap, HashSet};

/// `characters/<champion>/skins/skin<id>`: the object path a skin BIN names its skin data after
/// (lowercase; object paths are FNV-1a hashes of the lowercase path, `propbin::fnv1a_32`). Stock
/// skin BINs name their `SkinCharacterDataProperties` object exactly this, their resource resolver
/// `<that>/resources`, and the VFX systems they define `<that>/particles/<name>` (the name is also
/// stored as a string in the BIN). The game looks skin `id`'s data up under these names, so a mod's
/// `skinN.bin` applied to stock slot M must name them for M ([`rename_skin_objects`]).
pub fn skin_object_base(champion: &str, id: u32) -> String {
    format!("characters/{}/skins/skin{id}", champion.to_ascii_lowercase())
}

/// The object renames of one skin BIN moved from slot `from` to slot `to`.
#[derive(Debug, Clone, Default)]
pub struct SkinRename {
    /// Skin id the BIN was made for.
    pub from: u32,
    /// Skin id it is applied to.
    pub to: u32,
    /// Old object path hash -> new one.
    pub objects: HashMap<u32, u32>,
    /// Renamed object paths (lowercase), old -> new: strings naming them are renamed too.
    pub names: HashMap<String, String>,
}

impl SkinRename {
    /// True when nothing is renamed.
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }
}

/// Every string value of a PROP BIN (objects and PTCH patches).
fn bin_strings(pb: &PropBin) -> Vec<String> {
    let mut out = Vec::new();
    let mut note = |v: &BinValue| {
        if let BinValue::String(s) = v {
            out.push(String::from_utf8_lossy(s).into_owned());
        }
    };
    for (class, blob) in pb.classes.iter().zip(&pb.objects) {
        if let Ok(o) = decode_object(*class, blob) {
            o.visit(&mut note);
        }
    }
    for p in &pb.patches {
        if let Ok((_, v)) = p.decode() {
            v.visit(&mut note);
        }
    }
    out
}

/// The renames that move the skin objects of `bin` (a skin BIN of `champion` made for slot `from`)
/// to slot `to`: every object of `bin` named [`skin_object_base`]`(from)`, `<base>/resources`, or
/// a path below `<base>/` that the BIN stores as a string, gets the same path for `to`. Objects
/// whose name is unknown (a hash only) keep it, and so do the links to them (consistent within the
/// BIN). Fails when a new name is already an object of the BIN.
pub fn skin_renames(bin: &[u8], champion: &str, from: u32, to: u32) -> Result<SkinRename> {
    let mut r = SkinRename { from, to, ..Default::default() };
    if from == to {
        return Ok(r);
    }
    let pb = PropBin::parse(bin)?;
    let objects: HashSet<u32> = pb.objects.iter().filter_map(|b| object_hash(b)).collect();
    let (base_from, base_to) = (skin_object_base(champion, from), skin_object_base(champion, to));
    let mut names: Vec<String> = vec![base_from.clone(), format!("{base_from}/resources")];
    let below = format!("{base_from}/");
    for s in bin_strings(&pb) {
        let low = norm_path(&s);
        if low.starts_with(&below) && !names.contains(&low) {
            names.push(low);
        }
    }
    for old in names {
        let h_old = fnv1a_32(&old);
        if !objects.contains(&h_old) {
            continue;
        }
        let new = format!("{base_to}{}", &old[base_from.len()..]);
        let h_new = fnv1a_32(&new);
        if objects.contains(&h_new) {
            bail!(
                "the skin BIN already defines an object named {new}; it cannot be renamed from skin{from} to skin{to}"
            );
        }
        r.objects.insert(h_old, h_new);
        r.names.insert(old, new);
    }
    Ok(r)
}

/// Apply `renames` to a PROP BIN: object paths, PTCH patch targets, every object reference to a
/// renamed object and every string naming one (spelled as written, only the skin number
/// changes). Object references are the 32-bit path hashes stored in typed values: links and
/// hashes (`KIND_LINK`, 4-byte `KIND_HASH`), wherever they sit (fields, embedded and pointer
/// structs, lists, map keys and values, options, PTCH patch values). Stock skin BINs name their
/// own VFX systems through hash fields as well as links, so a hash left at the old name would point
/// at another skin's object. Values of other types are never touched, even when their bits match.
/// Returns the new bytes and the number of changes (`Ok((bin, 0))` when nothing changed).
pub fn rename_skin_objects(bin: &[u8], renames: &SkinRename) -> Result<(Vec<u8>, usize)> {
    if renames.is_empty() || !is_prop_like(bin) {
        return Ok((bin.to_vec(), 0));
    }
    let mut pb = PropBin::parse(bin)?;
    let mut changes = 0usize;
    for i in 0..pb.objects.len() {
        let mut obj = decode_object(pb.classes[i], &pb.objects[i])?;
        let mut n: usize = obj.fields.iter_mut().map(|f| rename_in_value(&mut f.value, renames)).sum();
        if let Some(new) = renames.objects.get(&obj.path_hash) {
            obj.path_hash = *new;
            n += 1;
        }
        if n > 0 {
            pb.objects[i] = encode_object(&obj)?;
            changes += n;
        }
    }
    for p in pb.patches.iter_mut() {
        let (path, mut value) = p.decode()?;
        let new_target = renames.objects.get(&p.object_hash).copied();
        let n = rename_in_value(&mut value, renames) + usize::from(new_target.is_some());
        if n > 0 {
            *p = BinPatch::encode(new_target.unwrap_or(p.object_hash), &path, &value)?;
            changes += n;
        }
    }
    if changes == 0 {
        return Ok((bin.to_vec(), 0));
    }
    Ok((pb.to_bytes(), changes))
}

/// Rename everything `v` holds (see [`rename_skin_objects`]); returns the number of changes.
fn rename_in_value(v: &mut BinValue, renames: &SkinRename) -> usize {
    let mut n = 0;
    v.visit_mut(&mut |v| {
        let object = v.object_ref();
        match v {
            BinValue::Fixed(KIND_LINK, b) | BinValue::Hash(b) => {
                if let Some(new) = object.and_then(|old| renames.objects.get(&old)) {
                    b.copy_from_slice(&new.to_le_bytes());
                    n += 1;
                }
            }
            BinValue::String(s) => {
                if let Some(new) = std::str::from_utf8(s).ok().and_then(|text| renamed_path(text, renames)) {
                    *s = new.into_bytes();
                    n += 1;
                }
            }
            _ => {}
        }
    });
    n
}

/// `text` for the new slot when it names a renamed object. Its spelling is kept: only the skin number
/// changes, right after the first `/skins/skin` (the champion's name has no `/`).
fn renamed_path(text: &str, renames: &SkinRename) -> Option<String> {
    let low = norm_path(text);
    if !renames.names.contains_key(&low) {
        return None;
    }
    let start = low.find("/skins/skin")? + "/skins/skin".len();
    let end = start + renames.from.to_string().len();
    Some(format!("{}{}{}", &text[..start], renames.to, &text[end..]))
}
