//! Turn a payload into the exact bytes of a WAD slot (one implementation for every applier).
//!
//! A slot is a TOC entry `(typ, csz, usz, checksum)` we must not change. The payload is
//! transformed and padded to exactly `usz` decoded bytes, then stored so that the chunk is exactly
//! `csz` bytes with the slot's XXH3-64 checksum (`xxh3_align`).
//!
//! Per kind (see [`PayloadKind`]):
//! - `Prop`: padded with dummy PROP objects ([`pad_prop_exact`]); the gap must be 0 or at least
//!   `propbin::DUMMY_OVERHEAD`. Path rewriting is NOT done here: callers rewrite before. In a raw
//!   (type 0) slot the XXH3 solve runs inside a dummy string (`align_prop_raw`).
//! - `Bank` (`BKHD`): bank ID retargeted to the slot's file stem, then padded inside the BKHD chunk
//!   for type 3, or aligned with an interior solve block for type 0.
//! - `MapGeo` (`OEGM` v13+): padded with unreferenced dummy vertex buffers ([`pad_mapgeo_exact`]);
//!   the gap must be 0 or at least [`MAPGEO_MIN_GAP`].
//! - `Skl` / `Anm`: the engine checks a size field: SKL `u32` at offset 0, ANM (`r3d2anmd`,
//!   `r3d2canm`) `u32` at offset 12. The padded payload states the padded length with the stock
//!   relation of its format ([`fit::size_field_rule`](crate::packing::fit::size_field_rule)), then
//!   trailing zeros. An exact fit is stored untouched. A payload whose field is not a size (unknown
//!   layout) is never padded (exact fit only). Applies to type-3 and type-0 slots.
//! - `Dds` and `Generic`: trailing zero padding.
//! - `Tex`: **one rule for every caller**: a TEX that fills the slot exactly is stored as-is;
//!   a TEX that needs padding is first converted losslessly to DDS (`textures::tex_to_dds`, +116 B)
//!   and the DDS is zero-padded. League locates TEX mip data from the end of the file, so a TEX
//!   followed by padding is misread, while a DDS header states its own sizes and trailing bytes
//!   are ignored. If the conversion is impossible (format other than DXT1/DXT5/BGRA8, truncated
//!   data) the TEX only fits a slot whose `usz` equals its length exactly; we never emit a
//!   padded TEX.
//!
//! Type-0 (raw) slots: the XXH3 solve writes non-zero bytes at the end of the decoded payload (BKHD:
//! inside the padded BKHD chunk; PROP: inside a dummy string), which only the formats of
//! [`raw_format_ok`] tolerate. Everything else is refused, in place in a stock slot as well as in a
//! container slot.
//!
//! PROP padding objects get path hashes derived from the slot's path hash ([`prop_pad_key`]): two
//! BINs loaded together live at different paths, so their dummy objects never share a name,
//! whichever mod or part wrote them.

use crate::formats::propbin::{pad_prop_exact, PropBin};
use crate::formats::wad::{TocEntry, TYPE_RAW, TYPE_ZSTD};
use crate::packing::fit::{memo, NoFit, PayloadKind, SlotDims};
use crate::packing::xxh3_align::{align_raw_slot, align_zstd_slot_from, solve_xxh3_64_at_block};
use anyhow::{bail, Context, Result};
use std::borrow::Cow;

mod mapgeo;
mod pad;
mod raw;

pub use mapgeo::{pad_mapgeo_exact, MAPGEO_MIN_GAP};
pub use pad::{pad_to_size, prop_pad_key, slot_form};
pub use raw::{raw_format_ok, raw_slot_ok};

/// Produce the exact stored bytes for writing `data` into `slot` (whose path is `slot_path`).
///
/// `kind` must be `PayloadKind::detect(data)` (checked, so a PROP can never be zero-padded by
/// mistake). PROP padding objects are named after the slot's path hash
/// ([`prop_pad_key`]). Type-3 slots: slot form -> pad to `usz` -> zstd + skippable frame + XXH3 suffix
/// solved to `(csz, checksum)`. Type-0 slots: raw-safe payloads only ([`raw_format_ok`]), aligned in
/// place to `(usz, checksum)`. The result is always `slot.csz` bytes and has the slot's checksum.
/// PROP path rewriting must already have been applied by the caller.
pub fn prepare_for_slot(data: &[u8], kind: PayloadKind, slot: &TocEntry, slot_path: &str) -> Result<Vec<u8>> {
    prepare_for_slot_at_level(data, kind, slot, slot_path, 3)
}

/// [`prepare_for_slot`], with the type-3 aligner starting at zstd level `min_level`
/// ([`align_zstd_slot_from`]: tries 3, 9, 15, 19, 22 from the first one `>= min_level`). Pass the
/// level the payload was measured at when a cheaper one is known not to fit (e.g.
/// `PayloadSize::level` of a tight measure), to skip the doomed compressions; `min_level <= 3` is
/// exactly [`prepare_for_slot`]. Type-0 slots ignore it.
pub fn prepare_for_slot_at_level(
    data: &[u8],
    kind: PayloadKind,
    slot: &TocEntry,
    slot_path: &str,
    min_level: i32,
) -> Result<Vec<u8>> {
    let detected = PayloadKind::detect(data);
    if detected != kind {
        bail!("payload declared {kind:?} but its bytes look like {detected:?}");
    }
    let usz = slot.usz as usize;
    let pad_key = prop_pad_key(slot.path_hash);
    let out = match slot.typ {
        TYPE_ZSTD => {
            let (form, form_kind) = slot_form(data, kind, usz, slot_path)?;
            let padded = pad_to_size(&form, form_kind, usz, pad_key)
                .with_context(|| format!("padding {kind:?} payload ({} B) to {slot_path} (usz {usz})", form.len()))?;
            align_zstd_slot_from(&padded, slot.csz as usize, slot.checksum, min_level)
                .with_context(|| format!("aligning into {slot_path} (csz {})", slot.csz))?
        }
        TYPE_RAW => {
            if !raw_format_ok(data) {
                bail!("{} ({slot_path})", NoFit::NotRawSafe(kind));
            }
            let (form, form_kind) = slot_form(data, kind, usz, slot_path)?;
            // SKL/ANM: the size field covers the whole slot, solver bytes included.
            let form = match form_kind {
                PayloadKind::Skl | PayloadKind::Anm => Cow::Owned(pad::with_size_field(&form, form_kind, usz)?),
                _ => form,
            };
            if form_kind == PayloadKind::Prop {
                align_prop_raw(&form, usz, slot.checksum, pad_key)
                    .with_context(|| format!("aligning raw PROP into {slot_path} (usz {usz})"))?
            } else {
                align_raw_slot(&form, usz, slot.checksum)
                    .with_context(|| format!("aligning raw payload into {slot_path} (usz {usz})"))?
            }
        }
        t => bail!("unsupported slot storage type {t} for {slot_path}"),
    };
    if out.len() != slot.csz as usize {
        bail!("prepared {} B for {slot_path} but its slot stores exactly {} B", out.len(), slot.csz);
    }
    Ok(out)
}

/// A PROP padded to exactly `usz` bytes for a raw (type 0) slot with checksum `ck`:
/// `pad_prop_exact` appends dummy objects (their strings end the file), then the XXH3 solve runs at
/// stripes 0-1 of an aligned 1024-byte block lying inside one dummy string (its first 80 bytes) that
/// is not the slot's last block. The solved bytes stay inside a string of an object nothing
/// references.
fn align_prop_raw(data: &[u8], usz: usize, ck: u64, pad_key: u64) -> Result<Vec<u8>> {
    let before = PropBin::parse(data)?;
    if before.is_ptch() {
        bail!("PTCH BINs cannot be padded for a raw slot (their patches follow the objects)");
    }
    if !before.trailing.is_empty() {
        bail!("this BIN has {} B after its last object and cannot be padded for a raw slot", before.trailing.len());
    }
    let padded = pad_prop_exact(data, usz, pad_key)?;
    let after = PropBin::parse(&padded)?;
    let last_block = (usz - 1) / 1024;
    // Dummy objects are the last ones; each is `u32 len` + 13 B header + its string, the string last.
    let mut end = usz;
    for blob in after.objects.iter().skip(before.objects.len()).rev() {
        let start = end - (blob.len() - 13);
        let block = start.div_ceil(1024);
        if block < last_block && block * 1024 + 80 <= end {
            return solve_xxh3_64_at_block(&padded, ck, block);
        }
        end -= blob.len() + 4;
    }
    bail!(
        "PROP padding ({} B) too narrow for an aligned 1024-byte XXH3 solve block inside a dummy string",
        usz - data.len()
    )
}

/// Ground truth for one slot of `dims` whose path hash is `path_hash`, written as `slot_path`
/// (the name the real write passes to [`prepare_for_slot`]; it decides a bank's ID): runs the real
/// slot form + pad + compress + XXH3 solve with the same padding objects as the real write (the
/// checksum cannot change whether the solve succeeds). `fit::fit` is a pessimistic estimate; when
/// it refuses on the compressed size only and there is exactly one slot to try (a stub, a BIN
/// back in its own slot), this decides.
///
/// Memoized process-wide: a stub refused by one container's slot name is probed again for every
/// container and mount pair, each time up to zstd level 22 over the whole slot size.
pub fn aligns(data: &[u8], dims: SlotDims, path_hash: u64, slot_path: &str) -> bool {
    type Key = (memo::ContentKey, (u8, u64, u64), u64, memo::ContentKey);
    static VERDICTS: memo::Memo<Key, bool> = memo::Memo::new();
    let path_key = memo::content_key(slot_path.as_bytes());
    let key = (memo::content_key(data), (dims.typ, dims.usz, dims.csz), path_hash, path_key);
    VERDICTS.get_or(key, || {
        let slot = TocEntry {
            path_hash,
            off: 0,
            csz: dims.csz as u32,
            usz: dims.usz as u32,
            typ: dims.typ,
            subchunk_count: 0,
            duplicate: false,
            first_subchunk: 0,
            checksum: 0x5EED_5EED_5EED_5EED,
        };
        prepare_for_slot(data, PayloadKind::detect(data), &slot, slot_path).is_ok()
    })
}

#[cfg(test)]
mod tests;
