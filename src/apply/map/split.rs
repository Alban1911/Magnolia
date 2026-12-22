//! Splitting an edited BIN into a base that fits its slot and an addon with the rest.

use crate::formats::propbin::{decode_object, fnv1a_32, BinValue, PropBin, KIND_LINK};
use crate::packing::fit::{fit, t3_frame_budget, zstd_len, BinGrowth, PayloadSize, SlotDims, PAD_OVERHEAD_BASE};
use crate::packing::pathsynth::synth_len;
use anyhow::{bail, Result};
use std::collections::HashSet;

/// The path hash of an encoded object of a BIN.
pub(super) fn object_hash(object: &[u8]) -> u32 {
    u32::from_le_bytes(object[0..4].try_into().expect("PROP objects are >= 6 bytes"))
}

/// Object path hashes `v` may refer to: link values, 4-byte hashes, and strings (hashed like
/// object names).
fn referenced_hashes(v: &BinValue, out: &mut HashSet<u32>) {
    match v {
        BinValue::Fixed(KIND_LINK, b) if b.len() == 4 => {
            out.insert(u32::from_le_bytes(b[..4].try_into().unwrap()));
        }
        BinValue::Hash(b) if b.len() == 4 => {
            out.insert(u32::from_le_bytes(b[..4].try_into().unwrap()));
        }
        BinValue::String(s) => {
            if let Ok(t) = std::str::from_utf8(s) {
                out.insert(fnv1a_32(t));
            }
        }
        BinValue::List(_, _, items) => items.iter().for_each(|x| referenced_hashes(x, out)),
        BinValue::Struct(_, Some(st)) => st.fields.iter().for_each(|f| referenced_hashes(&f.value, out)),
        BinValue::Option(_, Some(inner)) => referenced_hashes(inner, out),
        BinValue::Map(_, _, pairs) => pairs.iter().for_each(|(k, x)| {
            referenced_hashes(k, out);
            referenced_hashes(x, out);
        }),
        _ => {}
    }
}

/// Order in which objects of `patched` are moved out to the addon:
/// 0. `VfxSystemDefinitionData` (large particle definitions resolved by `KIND_LINK` from the global
///    BIN registry; 65-75% of every `.materials.bin`, safely offloadable without touching map roots);
/// 1. objects the stock BIN did not have and that no other object of the BIN refers to (excluding
///    structural map classes);
/// 2. other objects no other object refers to (excluding structural map classes);
/// 3. other referenced objects (excluding structural map classes);
/// 4. `StaticMaterialDef` (looked up by `.mapgeo`) and `MapPlaceableContainer` (map chunks);
/// 5. `MapContainer` and `MapSkin` (top-level root objects looked up directly in the primary BIN —
///    evicting `MapContainer` from `<map>.materials.bin` causes an immediate loading-screen crash).
///
/// Largest first within each group (fewest objects moved), where "large" is measured in what the slot
/// is short of: `deficit = (decoded bytes over usz, compressed bytes over the slot's budget)` and an
/// object's size is `raw/deficit.raw + zstd/deficit.zstd` (its share of each deficit that exists;
/// `zstd` = the object compressed on its own). Objects that cannot be decoded are scanned for raw
/// 4-byte references instead.
pub(super) fn move_order(stock: &[u8], patched: &PropBin, deficit: (u64, u64)) -> Vec<usize> {
    let stock_objs: HashSet<u32> =
        PropBin::parse(stock).map(|s| s.objects.iter().map(|o| object_hash(o)).collect()).unwrap_or_default();
    let own: Vec<u32> = patched.objects.iter().map(|o| object_hash(o)).collect();
    let own_set: HashSet<u32> = own.iter().copied().collect();
    let mut referenced: HashSet<u32> = HashSet::new();
    for (i, (c, blob)) in patched.classes.iter().zip(&patched.objects).enumerate() {
        let mut r = HashSet::new();
        match decode_object(*c, blob) {
            Ok(obj) => obj.fields.iter().for_each(|f| referenced_hashes(&f.value, &mut r)),
            Err(_) => {
                for w in blob[4..].windows(4) {
                    let h = u32::from_le_bytes(w.try_into().unwrap());
                    if own_set.contains(&h) {
                        r.insert(h);
                    }
                }
            }
        }
        r.remove(&own[i]);
        referenced.extend(r);
    }
    let cls_vfx = fnv1a_32("VfxSystemDefinitionData");
    let cls_material = fnv1a_32("StaticMaterialDef");
    let cls_chunk = fnv1a_32("MapPlaceableContainer");
    let cls_map_container = fnv1a_32("MapContainer");
    let cls_map_skin = fnv1a_32("MapSkin");
    let tier = |i: usize| -> u8 {
        let cls = patched.classes[i];
        if cls == cls_vfx {
            return 0;
        }
        if cls == cls_map_container || cls == cls_map_skin {
            return 5;
        }
        if cls == cls_material || cls == cls_chunk {
            return 4;
        }
        let unref = !referenced.contains(&own[i]);
        match (unref, !stock_objs.contains(&own[i])) {
            (true, true) => 1,
            (true, false) => 2,
            _ => 3,
        }
    };
    let (raw_def, z_def) = deficit;
    let size: Vec<f64> = patched
        .objects
        .iter()
        .map(|o| {
            let mut s = 0.0;
            if raw_def > 0 || z_def == 0 {
                s += o.len() as f64 / raw_def.max(1) as f64;
            }
            if z_def > 0 {
                s += zstd_len(o) as f64 / z_def as f64;
            }
            s
        })
        .collect();
    let mut order: Vec<usize> = (0..patched.objects.len()).collect();
    order.sort_by(|&a, &b| tier(a).cmp(&tier(b)).then(size[b].total_cmp(&size[a])).then(a.cmp(&b)));
    order
}

/// What `patched` (plus a dependency of up to `dep_bound` bytes) is short of in `slot`:
/// `(decoded bytes over usz, estimated compressed bytes over the frame budget)`. Only used to rank
/// objects; [`base_fits`] makes the real decision.
pub(super) fn slot_deficit(patched: &[u8], slot: SlotDims, dep_bound: usize) -> (u64, u64) {
    let p = PayloadSize::measure(patched);
    let g = dependency_growth(dep_bound);
    let raw = (p.exact.raw_len + g.raw).saturating_sub(slot.usz);
    let z = (p.exact.zstd_len + g.zstd + PAD_OVERHEAD_BASE).saturating_sub(t3_frame_budget(slot.csz));
    (raw, z)
}

/// Growth of a BIN when one dependency path of at most `dep_bound` bytes is appended: the path, its
/// u16 length, and (for PROP v1, which has no dependency list) the u32 count. Compressed: at worst
/// all literals plus a split sequence, the same bound `fit::bin_growth_upper_bound` uses.
fn dependency_growth(dep_bound: usize) -> BinGrowth {
    let raw = dep_bound as u64 + 2 + 4;
    BinGrowth { occurrences: 1, raw, zstd: raw + 12 + 32 }
}

/// Does `base` fit `slot` once a dependency path of up to `dep_bound` bytes is added?
pub(super) fn base_fits(base: &PropBin, slot: SlotDims, dep_bound: usize) -> bool {
    let size = PayloadSize::measure(&base.to_bytes()).grown(dependency_growth(dep_bound));
    fit(&size, slot).is_ok()
}

/// `patched` without the objects at `moved` (base) and with only them (addon), order preserved.
pub(super) fn partition(patched: &PropBin, moved: &HashSet<usize>) -> (PropBin, PropBin) {
    let mut base = PropBin { classes: Vec::new(), objects: Vec::new(), ..patched.clone() };
    let mut addon = PropBin::default();
    for (i, (c, o)) in patched.classes.iter().zip(&patched.objects).enumerate() {
        let dst = if moved.contains(&i) { &mut addon } else { &mut base };
        dst.classes.push(*c);
        dst.objects.push(o.clone());
    }
    (base, addon)
}

/// Split an edited BIN that does not fit `slot` into a base that does (with room for one dependency
/// link of up to `dep_bound` bytes) and an addon PROP with the moved objects (see [`move_order`]).
/// Returns `(base, addon, moved count)`. The smallest prefix of the move order that makes the base
/// fit is found by bisection (removing objects only shrinks the BIN).
///
/// Why the moved objects still resolve at runtime: the base lists the addon's path in its dependency
/// list, and the game loads a BIN's dependencies with it; every object of every loaded BIN goes into
/// one property registry keyed by the object's path hash, and links/hash references are looked up
/// there, not inside the BIN that holds them. So it does not matter which of the two BINs holds an
/// object, as long as both are loaded, which the dependency link guarantees.
pub(super) fn split_bin(
    stock: &[u8],
    patched: &[u8],
    slot: SlotDims,
    dep_bound: usize,
) -> Result<(PropBin, PropBin, usize)> {
    let pb = PropBin::parse(patched)?;
    let order = move_order(stock, &pb, slot_deficit(patched, slot, dep_bound));
    let try_k = |k: usize| -> (PropBin, PropBin, bool) {
        let moved: HashSet<usize> = order[..k].iter().copied().collect();
        let (base, addon) = partition(&pb, &moved);
        let ok = base_fits(&base, slot, dep_bound);
        (base, addon, ok)
    };
    let n = order.len();
    let (mut best_base, mut best_addon, ok) = try_k(n);
    if !ok {
        bail!(
            "even with all {n} objects moved out, the BIN does not fit its slot (usz {}, csz {})",
            slot.usz,
            slot.csz
        );
    }
    let (mut lo, mut hi) = (0usize, n); // hi fits; lo = 0 is the unsplit BIN, which does not
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        let (b, a, ok) = try_k(mid);
        if ok {
            hi = mid;
            best_base = b;
            best_addon = a;
        } else {
            lo = mid;
        }
    }
    Ok((best_base, best_addon, hi))
}

/// Length of the dependency link a split base gets: the addon's slot is referenced through a
/// synthesized `.bin` path (`pathsynth`), whose length does not depend on the slot.
pub(super) fn addon_link_len() -> usize {
    synth_len(".bin".len())
}
