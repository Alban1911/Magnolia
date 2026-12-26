//! The single answer to "does this payload fit this WAD slot?".
//!
//! Every rule here mirrors what `slotprep::prepare_for_slot` (and below it the pad functions and
//! `xxh3_align`) actually require, so a "yes" from [`fit`] means `prepare_for_slot` succeeds.
//! All size rules are exact. The one estimated quantity is the compressed size of the *padded*
//! payload in a type-3 slot: the payload's frame length measured in the zstd parameter tier of
//! the slot's `usz` (`measure::zstd_tiers_at`) plus a padding overhead bound calibrated on real game
//! files (`rules::zstd_padding_overhead`; 0 violations over ~3,600 pad cases at levels 3 and 19 and
//! ~1,850 real container slot alignments, worst observed use of the bound 51 %).
//!
//! # Type-3 (zstd) slots, `(usz, csz)`
//! The stored chunk is `zstd frame(padded payload) + 8-byte skippable-frame header + solver
//! bytes`, exactly `csz` long, and it must decode to exactly `usz` bytes.
//! 1. Size: the payload (in its slot form, see below) must be `<= usz`; the gap `usz - len` is
//!    filled by the kind's padder, which has a minimum non-zero gap:
//!    PROP: 0 or >= `propbin::DUMMY_OVERHEAD` (21 B, one dummy object); OEGM: 0 or >= 5 (one
//!    dummy vertex buffer header); BKHD, DDS, generic: any gap.
//! 2. TEX: stored as-is only when its length equals `usz`; otherwise its DDS conversion
//!    (+116 B header) is what gets padded, so the DDS length must be `<= usz`. A TEX that cannot be
//!    converted only fits exactly. (Why: see `slotprep`.)
//! 3. Compressed size: `xxh3_align::prefix_budget(csz)` is the exact longest prefix the XXH3
//!    suffix solver can keep (it is the max over the solver's three window modes, each monotone in
//!    the prefix length), and `align_zstd_slot` needs `frame + 8 <= budget` and `budget >= 16`.
//!    So the frame of the padded payload must be `<= prefix_budget(csz) - 8`.
//!    `align_zstd_slot` tries zstd levels 3, 9, 15, 19, 22 ([`ALIGN_LEVELS`]) and keeps the first
//!    frame that fits, so measuring the payload at any of those levels ([`MEASURE_LEVEL`] = 3 by
//!    default, [`TIGHT_LEVEL`] for bulk re-measures, [`MAX_LEVEL`] as a last resort for one slot;
//!    see [`PayloadSize::measure_at`]) gives an estimate the aligner can reproduce. zstd chooses its
//!    parameters from the source size (tables switch above 16, 128 and 256 KiB), so the padded
//!    payload is estimated in the tier of `usz`, not of the unpadded length.
//!
//! # Type-0 (raw) slots, `usz` (`csz == usz`)
//! The solver writes non-zero bytes at the end of the decoded payload, so only formats that state
//! their own sizes may go there (each seen to work in game): BKHD banks, DDS, TEX (as its DDS
//! conversion), SKL/ANM with their size field patched (see [`PayloadKind::Skl`]/[`PayloadKind::Anm`]),
//! PROP (interior solve inside a dummy string) and, among generic payloads, SKN, SCB, WPK,
//! TrueType/OpenType fonts and TGA images (`slotprep::raw_format_ok`, measured once into
//! [`PayloadSize::raw_ok`]). Any other payload (PNG, JPEG, WebM, unknown blobs, PTCH BINs, OEGM)
//! never goes raw, whether in place in a stock slot or relocated: it does not fit, and the
//! caller's skip-or-refuse rule applies.
//! - Suffix kinds (everything but BKHD): trailing room. The slot form is kept as prefix and the
//!   XXH3 suffix solver needs `len <= prefix_budget(usz)` (32 to ~1100 bytes of room depending on
//!   `usz`; `usz > 240`). A payload of exactly `usz` bytes cannot be aligned (it would have to
//!   hash to the checksum).
//! - BKHD: the gap is inserted right after the BKHD chunk (at `bkhd_end`) and one whole 1024-byte
//!   XXH3 block, starting at the first multiple of 1024 at or after `bkhd_end`, must lie inside
//!   the inserted zeros with its first 80 bytes, and must not be the final block:
//!   `ceil(bkhd_end/1024)*1024 + 80 <= bkhd_end + gap` and `ceil(bkhd_end/1024) < (usz-1)/1024`.

use crate::formats::propbin::DUMMY_OVERHEAD;
use crate::formats::textures::tex_to_dds;

mod growth;
mod kind;
mod measure;
pub(crate) mod memo;
mod rules;

pub use growth::{bank_ref_growth, bin_growth_upper_bound, BinGrowth};
pub use kind::{bank_chunk_end, is_counted_anm, size_field_rule, PayloadKind};
pub(crate) use measure::release_buffers;
pub use measure::{zstd_len, Form, PayloadSize};
pub use rules::{
    fit, fit_slot, fit_t0, fit_t3_with_budget, may_fit_tighter, slow_levels, t3_frame_budget, Fit, NoFit, SlotDims,
};

/// zstd level used by [`PayloadSize::measure`]. Must be one of [`ALIGN_LEVELS`] so the aligner
/// can reproduce at least this compression.
pub const MEASURE_LEVEL: i32 = 3;
/// The zstd levels `xxh3_align::align_zstd_slot` tries, in order, keeping the first frame that
/// fits. Measuring at any of them is valid; higher levels give tighter (and slower) estimates.
pub const ALIGN_LEVELS: [i32; 5] = [3, 9, 15, 19, 22];
/// Level of the "measure again tighter" retry over many files (planner passes, hosted BINs):
/// Riot's own level for BINs, ~10x cheaper than [`MAX_LEVEL`].
pub const TIGHT_LEVEL: i32 = 19;
/// The aligner's strongest level: the last resort for ONE slot (a rewritten BIN back into its own
/// stock slot, a final payload checked against the slot it was given). Riot stores BINs at level
/// 19, sometimes filling `csz` exactly, so a rewritten BIN often fits only at this level.
pub const MAX_LEVEL: i32 = 22;
/// Bytes `align_zstd_slot` puts between the zstd frame and the solver area (skippable frame
/// magic + length).
pub const SKIPPABLE_HEADER: u64 = 8;
/// `align_zstd_slot` refuses slots whose prefix budget is below this.
pub const MIN_ALIGN_BUDGET: u64 = 16;
/// zstd block size: padding cost grows per started block of padding.
const ZSTD_BLOCK: u64 = 128 * 1024;
/// Padding overhead, constant part (bytes): the frame header grows (content-size field, window
/// descriptor), one extra sequence starts the padding run, and the payload's last block is
/// re-encoded together with padding. Measured on real game files (`calibrate_padding_overhead`
/// test): at most ~140 B for one block of padding; doubled.
pub const PAD_OVERHEAD_BASE: u64 = 256;
/// Padding overhead per started 128 KiB block of padding: zeros become RLE/one-sequence blocks
/// (~5 B each), PROP dummy objects (two 13-byte headers + `a` runs per block) cost ~20 B per
/// block. Measured max ~20 B; doubled.
const PAD_OVERHEAD_PER_PAD_BLOCK: u64 = 40;

/// Extra overhead, in permille of the payload's compressed size, for padders that insert bytes
/// *inside* the payload: everything after the insertion point moves against zstd's 128 KiB
/// block grid and gets re-split into different blocks.
/// - BKHD banks: mostly WEM audio, near-incompressible; whether a block is stored raw or with
///   raw/Huffman literals flips with the split, measured up to 0.86 % -> 20 permille.
/// - PROP (only 4 B per dummy object move, in the class table) and OEGM (structured mesh data):
///   measured <= 0.01 % -> 1 permille.
fn shift_overhead_permille(kind: PayloadKind) -> u64 {
    match kind {
        PayloadKind::Bank => 20,
        PayloadKind::Prop | PayloadKind::MapGeo => 1,
        _ => 0,
    }
}

/// Banks are retargeted to the slot's file stem before storing (4-byte bank ID in BKHD, same ID in
/// HIRC play actions): same length, but the changed bytes can cost a few compressed bytes even
/// when no padding is needed.
const BANK_RETARGET_SLACK: u64 = 16;

#[cfg(test)]
mod tests;
