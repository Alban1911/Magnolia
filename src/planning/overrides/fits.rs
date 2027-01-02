//! Whether a file fits the stock slot it goes over, as it is or made smaller for it.

use crate::formats::textures::{downscale_for_slot, lossless_shrink_for_slot, tex_to_dds};
use crate::formats::wad::{self, TocEntry};
use crate::game::index::GameIndex;
use crate::game::livecheck::is_boot_wad;
use crate::packing::fit::memo::frame_len;
use crate::packing::fit::{
    fit, fit_slot, may_fit_tighter, slow_levels, BinGrowth, NoFit, PayloadKind, PayloadSize, SlotDims, MEASURE_LEVEL,
    MIN_ALIGN_BUDGET, SKIPPABLE_HEADER, TIGHT_LEVEL,
};
use crate::packing::slotprep::{pad_to_size, prop_pad_key};
use crate::packing::xxh3_align::prefix_budget;
use std::borrow::Cow;

/// The zstd level `data` fits `entry` at: measured at level 3, and at the tighter levels
/// ([`fit_slot`]) when `tight`. A BIN that misses the slot by no more than what the estimate adds for
/// padding is padded for this very slot and measured again ([`padded_bin_fit`]).
pub(super) fn in_place_fit(data: &[u8], entry: &TocEntry, tight: bool) -> Result<i32, NoFit> {
    let dims = SlotDims::from(entry);
    if dims.typ != wad::TYPE_RAW && dims.typ != wad::TYPE_ZSTD {
        return Err(NoFit::UnsupportedSlotType(dims.typ));
    }
    if (data.len() as u64) > dims.usz {
        return Err(NoFit::TooLarge { len: data.len() as u64, usz: dims.usz });
    }
    if !tight {
        return fit(&PayloadSize::measure(data), dims).map(|_| MEASURE_LEVEL);
    }
    match fit_slot(data, dims) {
        Err(NoFit::CompressedTooLarge { need, budget }) if need - budget <= PADDING_MARGIN => {
            padded_bin_fit(data, entry, budget).ok_or(NoFit::CompressedTooLarge { need, budget })
        }
        r => r.map(|(level, _)| level),
    }
}

/// Like [`in_place_fit`] (tight), but reserving `growth` and `extra_shrink` for a bank whose
/// references to relocated banks will be remapped before writing (`bank_ref_growth`).
pub fn in_place_fit_grown(data: &[u8], entry: &TocEntry, growth: BinGrowth, extra_shrink: u64) -> Result<i32, NoFit> {
    let dims = SlotDims::from(entry);
    if dims.typ != wad::TYPE_RAW && dims.typ != wad::TYPE_ZSTD {
        return Err(NoFit::UnsupportedSlotType(dims.typ));
    }
    let mut size = PayloadSize::measure(data).grown_with_shrink(growth, extra_shrink);
    let mut r = fit(&size, dims);
    for &level in [9].iter().chain(slow_levels(data.len())) {
        if !matches!(r, Err(NoFit::CompressedTooLarge { .. })) || !may_fit_tighter(&size, dims) {
            break;
        }
        size = PayloadSize::measure_at(data, level).grown_with_shrink(growth, extra_shrink);
        r = fit(&size, dims);
    }
    r.map(|_| size.level)
}

/// About what `fit::zstd_padding_overhead` adds to the frame of a BIN of a few hundred KB.
const PADDING_MARGIN: u64 = 512;

/// The level a BIN padded as it is written to `entry` (`prepare_for_slot`) fits `budget` at, from the
/// size of that very frame rather than an upper bound.
fn padded_bin_fit(data: &[u8], entry: &TocEntry, budget: u64) -> Option<i32> {
    if entry.typ != wad::TYPE_ZSTD || PayloadKind::detect(data) != PayloadKind::Prop {
        return None;
    }
    let padded = pad_to_size(data, PayloadKind::Prop, entry.usz as usize, prop_pad_key(entry.path_hash)).ok()?;
    first_level(&padded, slow_levels(padded.len()), budget)
}

/// The first of `levels` whose zstd frame of `padded` fits `budget`.
fn first_level(padded: &[u8], levels: &[i32], budget: u64) -> Option<i32> {
    levels.iter().copied().find(|&level| frame_len(padded, level).is_some_and(|len| len + SKIPPABLE_HEADER <= budget))
}

/// A texture (TEX/DDS) override that does not fit its stock slot as shipped: its lossless shrink
/// for that slot (`textures::lossless_shrink_for_slot`: opaque DXT5 -> DXT1, mips the stock entry
/// lacks dropped; same pixels), with the level it fits at ([`in_place_fit`]), when it fits.
pub(super) fn shrink_in_place(
    index: &GameIndex,
    wad_rel: &str,
    entry: &TocEntry,
    data: &[u8],
) -> Option<(Vec<u8>, i32)> {
    if !PayloadKind::detect(data).is_texture() {
        return None;
    }
    // Lossless shrink (DXT5->DXT1 at most 2x, mip-strip at most 4/3x -> combined <= 2.67x)
    // cannot possibly fit a texture more than 3x larger than the stock slot.
    if data.len() > (entry.usz as usize).saturating_mul(3).saturating_add(256) {
        return None;
    }
    let stock = index.read_entry(wad_rel, entry).ok()?;
    let shrunk = lossless_shrink_for_slot(data, &stock)?;
    let level = in_place_fit(&shrunk, entry, true).ok()?;
    Some((shrunk, level))
}

/// Last-resort fallback for an oversized stock-slot texture (TEX/DDS): resize & re-encode it to
/// match the stock texture's dimensions and format so it fits its stock slot in place.
pub(super) fn resize_in_place(
    index: &GameIndex,
    wad_rel: &str,
    entry: &TocEntry,
    data: &[u8],
) -> Option<(Vec<u8>, i32)> {
    resize_in_place_levels(index, wad_rel, entry, data, &[MEASURE_LEVEL, TIGHT_LEVEL])
}

/// Same as [`resize_in_place`], also trying maximum zstd compression (level 22): used for the few
/// textures referenced only by non-BIN files (e.g. compiled Lua scripts), so they keep full stock
/// dimensions whenever level 22 bridges a tight slot budget.
pub(super) fn resize_in_place_deep(
    index: &GameIndex,
    wad_rel: &str,
    entry: &TocEntry,
    data: &[u8],
) -> Option<(Vec<u8>, i32)> {
    resize_in_place_levels(index, wad_rel, entry, data, &[MEASURE_LEVEL, TIGHT_LEVEL, 22])
}

/// A texture that moves, as it can still be written to its own stock slot `entry` for the files that do not follow
/// it there (compiled Lua scripts): encoded again, as little smaller as that takes. `None`: no texture, it does not
/// fit even so, or the slot holds other files too.
pub fn copy_in_place(index: &GameIndex, wad_rel: &str, entry: &TocEntry, data: &[u8]) -> Option<(Vec<u8>, i32)> {
    let writable = matches!(entry.typ, wad::TYPE_RAW | wad::TYPE_ZSTD) && !is_boot_wad(wad_rel);
    if !writable || !PayloadKind::detect(data).is_texture() || index.chunk_aliases(wad_rel, entry).ok()?.len() > 1 {
        return None;
    }
    resize_in_place_deep(index, wad_rel, entry, data)
}

fn resize_in_place_levels(
    index: &GameIndex,
    wad_rel: &str,
    entry: &TocEntry,
    data: &[u8],
    levels: &[i32],
) -> Option<(Vec<u8>, i32)> {
    let stock = index.read_entry(wad_rel, entry).ok()?;
    let dims = SlotDims::from(entry);
    downscale_for_slot(data, &stock, |cand| {
        let level = if dims.typ == wad::TYPE_ZSTD {
            resized_fit(&cand, entry, levels)?
        } else {
            fit(&PayloadSize::measure_at(&cand, MEASURE_LEVEL), dims).ok()?;
            MEASURE_LEVEL
        };
        Some((cand, level))
    })
}

/// The least the slow zstd levels leave of a texture's frame at [`MEASURE_LEVEL`], in percent: true of 99 in 100
/// of 1,785 candidates made from stock textures (half of them keep more than 91 %). A resized texture that
/// needs more than that has simpler candidates after it, each of which would cost the slow levels too.
const SLOW_LEVELS_LEAVE: u64 = 70;

/// The level a resized texture fits the type-3 slot `entry` at. Exact for this one slot: it is
/// padded to the slot's size (as `prepare_for_slot_at_level` does) and ONE zstd frame is measured
/// instead of 4 padded tiers up to 256 KiB.
fn resized_fit(cand: &[u8], entry: &TocEntry, levels: &[i32]) -> Option<i32> {
    let usz = entry.usz as usize;
    let budget = prefix_budget(entry.csz as usize) as u64;
    if budget < MIN_ALIGN_BUDGET || cand.len() > usz {
        return None;
    }
    let padded = if cand.len() == usz {
        Cow::Borrowed(cand)
    } else {
        // A TEX cannot be padded: it is stored as its DDS conversion.
        let mut dds =
            if PayloadKind::detect(cand) == PayloadKind::Tex { tex_to_dds(cand).ok()? } else { cand.to_vec() };
        if dds.len() > usz {
            return None;
        }
        dds.resize(usz, 0);
        Cow::Owned(dds)
    };
    let (&quick, slow) = levels.split_first()?;
    let len = frame_len(&padded, quick)? + SKIPPABLE_HEADER;
    if len <= budget {
        return Some(quick);
    }
    if len * SLOW_LEVELS_LEAVE / 100 > budget {
        return None;
    }
    first_level(&padded, slow, budget)
}
