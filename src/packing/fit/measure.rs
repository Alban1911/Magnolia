//! Payload measurement: compressed forms and zstd tier lengths.

use super::*;
use crate::formats::propbin::pad_prop_exact;
use crate::packing::slotprep::{pad_mapgeo_exact, raw_format_ok, MAPGEO_MIN_GAP};
use crate::packing::xxh3_align::release_thread_buffers;
use std::cell::RefCell;

/// Decoded and compressed length of one form of a payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Form {
    /// Decoded length in bytes.
    pub raw_len: u64,
    /// zstd frame length at the measuring level. For a padded form this is the maximum over
    /// every zstd parameter tier the form can be padded into (a bound valid for any slot).
    pub zstd_len: u64,
    /// Padded forms measured from bytes: frame length per zstd parameter tier (index
    /// [`zstd_tier`] of the slot's `usz`), 0 for tiers smaller than the form. All zero when
    /// unknown (then [`Form::zstd_len`] is used).
    pub zstd_by_tier: [u64; 4],
}

impl Form {
    /// A form with a single compressed size (no per-tier data).
    pub fn new(raw_len: u64, zstd_len: u64) -> Form {
        Form { raw_len, zstd_len, zstd_by_tier: [0; 4] }
    }

    /// Frame length to assume when this form is padded to `usz` bytes (zstd picks its
    /// parameters from the padded size, see [`ZSTD_TIER_STARTS`]).
    pub(super) fn zstd_for_usz(&self, usz: u64) -> u64 {
        match self.zstd_by_tier[zstd_tier(usz)] {
            0 => self.zstd_len,
            z => z,
        }
    }
}

/// Everything [`fit`] needs to know about a payload, measured once from its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayloadSize {
    /// Payload kind (from the bytes' magic).
    pub kind: PayloadKind,
    /// zstd level the `zstd_len` fields were measured at (one of [`ALIGN_LEVELS`]).
    pub level: i32,
    /// The payload as-is; used when a slot's `usz` equals `exact.raw_len` (no padding).
    pub exact: Form,
    /// The form that gets padded when the slot is larger: the DDS conversion for a TEX, the
    /// payload itself otherwise. `None` if the payload cannot be padded at all (unconvertible
    /// TEX, PROP the padder can't parse, OEGM the padder doesn't support, broken BKHD header).
    pub padded: Option<Form>,
    /// For banks: offset where the BKHD chunk ends (needed by the type-0 interior solve).
    pub bkhd_end: Option<u64>,
    /// The bytes are a format known to tolerate a raw (type 0) slot's padding and solver bytes
    /// (`slotprep::raw_format_ok`). [`fit_t0`] refuses everything else.
    pub raw_ok: bool,
    /// The real payload may end up to this many bytes shorter than `raw_len` (set by
    /// [`PayloadSize::grown`] for BINs whose paths are rewritten after packing). Then no slot is
    /// "exact" and the padding gap must be valid for every possible real length.
    pub may_shrink: u64,
}

impl PayloadSize {
    /// Measure `data` (kind detected from its magic): compresses it at [`MEASURE_LEVEL`] as-is
    /// (exact form) and for every zstd parameter tier padding can reach (padded form, see
    /// [`zstd_tiers_at`]), converts a TEX to DDS to measure its padded form, and test-runs the
    /// kind's padder once to learn whether padding is possible. Cost: one compression per
    /// reachable tier (4 for payloads up to 16 KiB, 1 above 256 KiB; the extra ones compress
    /// mostly zeros); a TEX costs one compression as-is plus one per tier of its DDS conversion
    /// (its own padded tiers are never used).
    pub fn measure(data: &[u8]) -> PayloadSize {
        Self::measure_at(data, MEASURE_LEVEL)
    }

    /// [`PayloadSize::measure`] at another zstd level of [`ALIGN_LEVELS`] (anything else is
    /// treated as [`MEASURE_LEVEL`]). Higher levels give tighter estimates at a much higher CPU
    /// cost: on real container slots picked around the fit boundary, level 3 accepted 593 and
    /// level 19 accepted 1,038 of the 1,344 placements the aligner could really do (0 false
    /// accepts either way). The padding overhead model was verified at levels 3 and 19.
    ///
    /// Memoized process-wide by content and level ([`memo`]): the result depends on nothing else.
    pub fn measure_at(data: &[u8], level: i32) -> PayloadSize {
        static SIZES: memo::Memo<(memo::ContentKey, i32), PayloadSize> = memo::Memo::new();
        let level = if ALIGN_LEVELS.contains(&level) { level } else { MEASURE_LEVEL };
        SIZES.get_or((memo::content_key(data), level), || Self::measure_uncached(data, level))
    }

    /// The computation of [`PayloadSize::measure_at`] (`level` is one of [`ALIGN_LEVELS`]).
    pub(super) fn measure_uncached(data: &[u8], level: i32) -> PayloadSize {
        let kind = PayloadKind::detect(data);
        // A TEX is padded as its DDS conversion, never as itself: its exact form needs only its
        // own frame length (`zstd_tiers_at` puts exactly that in the TEX's own tier).
        let (exact, as_padded) = if kind == PayloadKind::Tex {
            (Form::new(data.len() as u64, zstd_len_at(data, level)), None)
        } else {
            let tiers = zstd_tiers_at(data, level);
            let exact = Form::new(data.len() as u64, tiers[zstd_tier(data.len() as u64)]);
            (exact, Some(padded_form(data.len() as u64, tiers)))
        };
        let mut bkhd_end = None;
        let padded = match kind {
            PayloadKind::Tex => {
                tex_to_dds(data).ok().map(|dds| padded_form(dds.len() as u64, zstd_tiers_at(&dds, level)))
            }
            // `as_padded` is always `Some` for the kinds below.
            PayloadKind::Prop => pad_prop_exact(data, data.len() + DUMMY_OVERHEAD, 0).ok().and(as_padded),
            PayloadKind::MapGeo => pad_mapgeo_exact(data, data.len() + MAPGEO_MIN_GAP).ok().and(as_padded),
            PayloadKind::Bank => {
                bkhd_end = bank_chunk_end(data);
                bkhd_end.and(as_padded)
            }
            // Patching the size field changes 4 bytes of the header: same length, a few literal
            // bytes at most (covered by the padding overhead base).
            PayloadKind::Anm if is_counted_anm(data) => as_padded,
            PayloadKind::Skl | PayloadKind::Anm => size_field_rule(data).and(as_padded),
            PayloadKind::Dds | PayloadKind::Generic => as_padded,
        };
        // Same verdict as `slotprep::raw_format_ok`, from what was just computed (a TEX's DDS
        // conversion, a PROP's test padding, a bank's chunk end, an SKL/ANM size rule).
        let raw_ok = match kind {
            PayloadKind::Tex | PayloadKind::Skl | PayloadKind::Anm => padded.is_some() && !is_counted_anm(data),
            PayloadKind::Prop => padded.is_some() && !data.starts_with(b"PTCH"),
            PayloadKind::Bank => bkhd_end.is_some(),
            PayloadKind::Dds => true,
            PayloadKind::MapGeo => false,
            PayloadKind::Generic => raw_format_ok(data),
        };
        PayloadSize { kind, level, exact, padded, bkhd_end, raw_ok, may_shrink: 0 }
    }

    /// This measurement of `data` with the form a type-3 slot of `usz` bytes stores compressed at
    /// `level` instead. For that slot only: the other form and tiers stay as they are or unknown.
    pub(super) fn tighter_for(&self, data: &[u8], level: i32, usz: u64) -> PayloadSize {
        let mut s = PayloadSize { level, ..*self };
        if usz == s.exact.raw_len && s.may_shrink == 0 {
            s.exact = Form::new(usz, zstd_len_at(data, level));
        } else if let Some(f) = &mut s.padded {
            let dds = if s.kind == PayloadKind::Tex { tex_to_dds(data).ok() } else { None };
            let tier = zstd_tier(usz);
            let n = zstd_len_in_tier(dds.as_deref().unwrap_or(data), level, tier);
            *f = Form::new(f.raw_len, n);
            f.zstd_by_tier[tier] = n;
        }
        s
    }

    /// Grow both forms by a BIN rewrite bound (see [`bin_growth_upper_bound`]). The real
    /// rewritten BIN may be smaller than the bound, which [`fit`] accounts for via
    /// [`PayloadSize::may_shrink`].
    pub fn grown(self, g: BinGrowth) -> PayloadSize {
        self.grown_with_shrink(g, 0)
    }

    /// [`PayloadSize::grown`], plus `extra_shrink` bytes by which the rewritten payload may be
    /// shorter than the original bytes (for Wwise `STID` strings replaced with a shorter stem).
    pub fn grown_with_shrink(mut self, g: BinGrowth, extra_shrink: u64) -> PayloadSize {
        self.may_shrink += g.raw + extra_shrink;
        for f in std::iter::once(&mut self.exact).chain(self.padded.as_mut()) {
            f.raw_len += g.raw;
            f.zstd_len += g.zstd;
            // Growth can move the form into a larger tier: keep only tiers still reachable.
            let own = zstd_tier(f.raw_len);
            for (t, z) in f.zstd_by_tier.iter_mut().enumerate() {
                if t < own || *z == 0 {
                    *z = 0;
                } else {
                    *z += g.zstd;
                }
            }
        }
        self
    }
}

/// zstd frame length of `data` at [`MEASURE_LEVEL`].
pub fn zstd_len(data: &[u8]) -> u64 {
    zstd_len_at(data, MEASURE_LEVEL)
}

/// zstd frame length of `data` at `level` (as `zstd::bulk::compress`, like the aligner). Runs on
/// this thread's cached compressor and output buffer (`xxh3_align::zstd_frame_len`). Memoized by
/// content and level ([`memo`]).
pub(super) fn zstd_len_at(data: &[u8], level: i32) -> u64 {
    memo::frame_len(data, level).unwrap_or(data.len() as u64 + 64)
}

/// zstd picks its default compression parameters from the source size, with table switches
/// above 16 KiB, 128 KiB and 256 KiB (`ZSTD_getCParams`). Padding a payload into a larger slot
/// can move it to another table: at level 3 the minimum match length goes from 4 to 5 above
/// 256 KiB, which costs DXT textures up to ~7 % (measured on real files). These are the
/// smallest source sizes of the tables above the first one.
pub(super) const ZSTD_TIER_STARTS: [u64; 3] = [16 * 1024 + 1, 128 * 1024 + 1, 256 * 1024 + 1];

/// zstd parameter tier of a source of `size` bytes: 0 (<= 16 KiB), 1 (<= 128 KiB),
/// 2 (<= 256 KiB) or 3 (larger), as `ZSTD_getCParams` picks its table.
pub(super) fn zstd_tier(size: u64) -> usize {
    ZSTD_TIER_STARTS.iter().filter(|&&s| size >= s).count()
}

/// Frame length of `data` at `level` for every zstd parameter tier it can be padded into:
/// its own tier as-is, every larger tier zero-padded to the tier's smallest size; 0 for tiers
/// smaller than `data`. Within one tier the parameters are fixed, so further padding only adds
/// the cost of the padding itself (bounded by `rules::zstd_padding_overhead`).
///
/// From [`TIGHT_LEVEL`] on, where compressing is slow, the tiers that give nearly the same length are
/// bounded instead of measured. Seen on 5,500 stock and mod files at level 19:
/// - tier 3 over tier 2, for a smaller file: always 4 bytes (one block of zeros more);
/// - tier 3 over tier 2, for a file of tier 2: at most 0.7 %;
/// - any tier over tier 1, for a BIN: at most 1.8 % (other kinds: up to 37 %, so tier 2 is measured).
pub(super) fn zstd_tiers_at(data: &[u8], level: i32) -> [u64; 4] {
    let own = zstd_tier(data.len() as u64);
    let measured_to = match own {
        _ if level < TIGHT_LEVEL => 3,
        1 if PayloadKind::detect(data) == PayloadKind::Prop => 1,
        _ => own.max(2),
    };
    let mut out = [0u64; 4];
    for t in own..4 {
        out[t] = if t <= measured_to {
            zstd_len_in_tier(data, level, t)
        } else if t == own + 1 {
            out[own] + out[own] / 50 + 64
        } else {
            out[t - 1] + 8
        };
    }
    out
}

/// Frame length of `data` at `level` with the zstd parameters of `tier`: as-is when that is its own
/// tier (or a smaller one), else zero-padded to the smallest size of `tier`.
fn zstd_len_in_tier(data: &[u8], level: i32, tier: usize) -> u64 {
    if tier <= zstd_tier(data.len() as u64) {
        return zstd_len_at(data, level);
    }
    // In a per-thread scratch buffer (at most 256 KiB + 1, kept between calls).
    let padded = |buf: &mut Vec<u8>| {
        buf.clear();
        buf.extend_from_slice(data);
        buf.resize(ZSTD_TIER_STARTS[tier - 1] as usize, 0);
        zstd_len_at(buf, level)
    };
    match TIER_PAD_SCRATCH.try_with(|cell| cell.try_borrow_mut().ok().map(|mut b| padded(&mut b))) {
        Ok(Some(n)) => n,
        _ => padded(&mut Vec::new()),
    }
}

thread_local! {
    /// Zero-padded copies built by [`zstd_len_in_tier`] (reused instead of a fresh buffer per tier).
    static TIER_PAD_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Free the compressors and buffers every thread keeps for measuring, once the threads are idle.
pub(crate) fn release_buffers() {
    let release = || {
        release_thread_buffers();
        let _ = TIER_PAD_SCRATCH.try_with(|c| c.try_borrow_mut().map(|mut b| *b = Vec::new()));
    };
    release();
    rayon::spawn_broadcast(move |_| release());
}

pub(super) fn padded_form(raw_len: u64, tiers: [u64; 4]) -> Form {
    Form { raw_len, zstd_len: tiers.into_iter().fold(0, u64::max), zstd_by_tier: tiers }
}
