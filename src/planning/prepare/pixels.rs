//! Which textures the game addresses in pixels of the file itself: those keep their size.
//!
//! What the BINs of the install say:
//! - UI atlases (`AtlasData`, its 3- and 9-slice forms, `UiElementEffectAnimationData` sprite sheets)
//!   give their rectangles in pixels, always next to `mTextureSourceResolutionWidth/Height`. The
//!   rectangle is measured against that declared size, not against the file: some stock textures have
//!   another size than declared (a 1024x512 file declared 1334x750 with a rectangle of 1334x750). Such
//!   a texture can be stored at any size with its BIN unchanged.
//! - The slices of a loose UI texture (a name and corner sizes such as (30, 30)) declare no
//!   resolution: the sizes can only be pixels of the file. The install ships none of the textures it
//!   names that way, but a mod may.
//! - Particle structures divide a sheet in frames by counts, and hold world sizes; materials, meshes
//!   and icons name the whole texture.
//!
//! So a texture is left alone when a structure names it beside a position or size (a vector with a
//! component above 1, none beyond the edge of the file) without declaring a resolution.

use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{
    decode_object, fnv1a_32, is_prop_like, texture_path_variants, BinField, BinValue, PropBin, KIND_FILE, KIND_VEC2,
    KIND_VEC4,
};
use crate::game::index::GameIndex;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use xxhash_rust::xxh64::xxh64;

/// Pixel size of the textures asked about, by path hash.
pub(super) type Sizes = HashMap<u64, (u32, u32)>;

/// Slices of a loose UI texture (horizontal, vertical, 9-slice): their corner sizes may be left at a
/// default that is not written, so the class itself tells.
const LOOSE_SLICES: [u32; 3] = [0x0e38_2741, 0xf008_670d, 0xd208_37d3];

/// The textures of `sizes` that some BIN of the mod, or of the stock WADs `wads`, addresses in pixels
/// of the file.
pub(super) fn pixel_addressed(loaded: &LoadedMod, index: &GameIndex, wads: &[&str], sizes: &Sizes) -> HashSet<u64> {
    let targets: HashSet<u64> = sizes.keys().copied().collect();
    // What cannot be read may address any of them.
    let Ok(stock) = index.bins_referencing(wads, &targets) else { return targets };
    let mut out: HashSet<u64> = stock
        .par_iter()
        .map(|b| index.read_entry(&b.wad_rel, &b.toc_entry).map_or_else(|_| targets.clone(), |bin| in_bin(&bin, sizes)))
        .reduce(HashSet::new, union);
    let own = loaded.entries.par_iter().filter(|e| is_prop_like(&e.data)).map(|e| in_bin(&e.data, sizes));
    out.extend(own.reduce(HashSet::new, union));
    out
}

fn union(mut a: HashSet<u64>, b: HashSet<u64>) -> HashSet<u64> {
    a.extend(b);
    a
}

fn in_bin(bin: &[u8], sizes: &Sizes) -> HashSet<u64> {
    let mut out = HashSet::new();
    let Ok(pb) = PropBin::parse(bin) else { return out };
    // Particle systems and materials (most of a champion's BINs) are never a pixel layout.
    let skipped = ["VfxSystemDefinitionData", "StaticMaterialDef"].map(fnv1a_32);
    for (class, blob) in pb.classes.iter().zip(&pb.objects).filter(|(c, _)| !skipped.contains(c)) {
        if let Ok(o) = decode_object(*class, blob) {
            in_struct(o.class_hash, &o.fields, sizes, &mut out);
        }
    }
    for (_, v) in pb.patches.iter().filter_map(|p| p.decode().ok()) {
        in_value(&v, sizes, &mut out);
    }
    out
}

fn in_value(v: &BinValue, sizes: &Sizes, out: &mut HashSet<u64>) {
    match v {
        BinValue::Struct(_, Some(s)) => in_struct(s.class_hash, &s.fields, sizes, out),
        BinValue::List(_, _, items) => items.iter().for_each(|x| in_value(x, sizes, out)),
        BinValue::Option(_, Some(x)) => in_value(x, sizes, out),
        BinValue::Map(_, _, pairs) => pairs.iter().for_each(|(_, x)| in_value(x, sizes, out)),
        _ => {}
    }
}

fn in_struct(class: u32, fields: &[BinField], sizes: &Sizes, out: &mut HashSet<u64>) {
    fields.iter().for_each(|f| in_value(&f.value, sizes, out));
    let named: Vec<u64> =
        fields.iter().flat_map(|f| textures_named(&f.value)).filter(|h| sizes.contains_key(h)).collect();
    if named.is_empty() {
        return;
    }
    let declares = |name: &str| {
        let name = fnv1a_32(name);
        fields.iter().any(|f| f.name == name && matches!(&f.value, BinValue::Fixed(_, b) if b.iter().any(|x| *x != 0)))
    };
    let particle = ["VfxEmitterDefinitionData", "VfxTextureMultDefinitionData"].iter().any(|n| fnv1a_32(n) == class);
    if particle || (declares("mTextureSourceResolutionWidth") && declares("mTextureSourceResolutionHeight")) {
        return;
    }
    for h in named {
        let (w, h_px) = sizes[&h];
        let inside = |v: &BinValue| {
            vector(v).is_some_and(|v| v.iter().any(|x| *x > 1.0) && v.iter().all(|x| x.abs() <= w.max(h_px) as f32))
        };
        if LOOSE_SLICES.contains(&class) || fields.iter().any(|f| inside(&f.value)) {
            out.insert(h);
        }
    }
}

/// Path hashes a value names directly: a file link, or a texture path in either spelling.
fn textures_named(v: &BinValue) -> Vec<u64> {
    match v {
        BinValue::Fixed(KIND_FILE, b) => {
            b.get(..8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes).into_iter().collect()
        }
        BinValue::String(s) => match std::str::from_utf8(s) {
            Ok(s) if s.contains('.') => texture_path_variants(s).iter().map(|p| xxh64(p.as_bytes(), 0)).collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn vector(v: &BinValue) -> Option<Vec<f32>> {
    match v {
        BinValue::Fixed(KIND_VEC2 | KIND_VEC4, b) => {
            Some(b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
        }
        _ => None,
    }
}
