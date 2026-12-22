//! Slot dimensions and the fit rules for zstd (type 3) and raw (type 0) slots.

use super::*;
use crate::catalog::ContainerSlot;
use crate::formats::propbin::DUMMY_STRING_MAX;
use crate::formats::wad::{TocEntry, TYPE_RAW, TYPE_ZSTD};
use crate::packing::xxh3_align::prefix_budget;

/// Slot geometry as seen by [`fit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotDims {
    /// Storage type (0 raw, 3 zstd).
    pub typ: u8,
    /// Decoded size the payload must be padded to.
    pub usz: u64,
    /// Stored size the chunk must keep (type 3; equals `usz` for type 0).
    pub csz: u64,
}

impl From<&TocEntry> for SlotDims {
    fn from(e: &TocEntry) -> Self {
        SlotDims { typ: e.typ, usz: e.usz as u64, csz: e.csz as u64 }
    }
}

impl From<&ContainerSlot> for SlotDims {
    fn from(s: &ContainerSlot) -> Self {
        SlotDims { typ: s.t, usz: s.u, csz: s.c }
    }
}

/// A successful fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fit {
    /// Slot storage type.
    pub typ: u8,
    /// Bytes added by padding (`usz` - length of the form stored).
    pub pad_bytes: u64,
    /// Type 3: estimated zstd frame + skippable header. Type 0: payload length.
    pub need: u64,
    /// Type 3: `prefix_budget(csz)`. Type 0: the largest payload length the slot can take.
    pub limit: u64,
}

impl Fit {
    /// Spare bytes (`limit - need`): how much worse the real compression may be than estimated.
    pub fn slack(&self) -> u64 {
        self.limit - self.need
    }
}

/// Why a payload does not fit a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoFit {
    /// Slot storage type other than 0 or 3.
    UnsupportedSlotType(u8),
    /// The payload's format is not known to tolerate a raw (type 0) slot (see
    /// `slotprep::raw_format_ok`).
    NotRawSafe(PayloadKind),
    /// The payload (slot form) is larger than the slot's `usz`.
    TooLarge {
        /// Payload length in the form that would be stored.
        len: u64,
        /// Slot usz.
        usz: u64,
    },
    /// The slot is larger than the payload but the payload cannot be padded (see
    /// [`PayloadSize::padded`]).
    NotPaddable(PayloadKind),
    /// The padding gap is non-zero but below the kind's minimum.
    GapTooSmall {
        /// Gap in bytes.
        gap: u64,
        /// Minimum non-zero gap.
        min: u64,
    },
    /// The slot is too small for the XXH3 solver to work at all.
    SlotTooSmall {
        /// Slot csz (type 3) or usz (type 0).
        size: u64,
    },
    /// Type 3: estimated frame + skippable header exceeds `prefix_budget(csz)`.
    CompressedTooLarge {
        /// Estimated bytes needed.
        need: u64,
        /// Prefix budget.
        budget: u64,
    },
    /// Type 0: not enough trailing room after the payload for the XXH3 solve window.
    NoRawRoom {
        /// Payload length.
        len: u64,
        /// Longest payload this raw slot can take.
        max_len: u64,
    },
    /// Type 0 bank or PROP: the inserted padding (BKHD extension, dummy string) can't contain an
    /// aligned 1024-byte solve block.
    BankNoRoom {
        /// Padding gap.
        gap: u64,
        /// Gap needed for an aligned solve block.
        need_gap: u64,
    },
}

impl std::fmt::Display for NoFit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoFit::UnsupportedSlotType(t) => write!(f, "slot storage type {t} is not supported"),
            NoFit::NotRawSafe(k) => write!(
                f,
                "this {} cannot go into a raw (type 0) slot: only formats that ignore trailing bytes may (DDS, TEX as DDS, BIN, BNK, SKN, SKL, ANM, SCB, WPK, TTF/OTF, TGA)",
                match k {
                    PayloadKind::Generic => "file's format".to_string(),
                    k => format!("{k:?} payload"),
                }
            ),
            NoFit::TooLarge { len, usz } => write!(f, "payload {len} B > slot usz {usz} B"),
            NoFit::NotPaddable(k) => write!(f, "{k:?} payload cannot be padded, needs a slot of exactly its size"),
            NoFit::GapTooSmall { gap, min } => write!(f, "padding gap {gap} B is below the minimum {min} B"),
            NoFit::SlotTooSmall { size } => write!(f, "slot ({size} B) too small for XXH3 alignment"),
            NoFit::CompressedTooLarge { need, budget } => {
                write!(f, "compressed estimate {need} B > slot prefix budget {budget} B")
            }
            NoFit::NoRawRoom { len, max_len } => write!(f, "raw payload {len} B > {max_len} B (no room for XXH3 suffix)"),
            NoFit::BankNoRoom { gap, need_gap } => {
                write!(f, "padding gap {gap} B < {need_gap} B needed for an interior XXH3 block")
            }
        }
    }
}

impl std::error::Error for NoFit {}

/// Upper bound on how much preparing a payload of `kind` whose padded form is `form` for a
/// slot (retargeting a bank, then padding it by `pad_bytes`) grows its zstd frame beyond
/// `form.zstd_for_usz(usz)` (measured in the zstd parameter tier of the padded size, see
/// `measure::zstd_tiers_at`). See [`PAD_OVERHEAD_BASE`], [`PAD_OVERHEAD_PER_PAD_BLOCK`],
/// [`shift_overhead_permille`] and [`BANK_RETARGET_SLACK`] for why each term exists.
pub(super) fn zstd_padding_overhead(kind: PayloadKind, form: Form, pad_bytes: u64) -> u64 {
    let retarget = if kind == PayloadKind::Bank { BANK_RETARGET_SLACK } else { 0 };
    if pad_bytes == 0 {
        return retarget;
    }
    let pad_blocks = pad_bytes.div_ceil(ZSTD_BLOCK);
    let shift = (form.zstd_len * shift_overhead_permille(kind)).div_ceil(1000);
    retarget + PAD_OVERHEAD_BASE + PAD_OVERHEAD_PER_PAD_BLOCK * pad_blocks + shift
}

/// Longest zstd frame `align_zstd_slot` can place in a type-3 slot of `csz` bytes (0 if none).
pub fn t3_frame_budget(csz: u64) -> u64 {
    let b = prefix_budget(csz as usize) as u64;
    if b < MIN_ALIGN_BUDGET {
        0
    } else {
        b - SKIPPABLE_HEADER
    }
}

/// Longest payload `align_raw_slot` can align by suffix into a raw slot of `usz` bytes.
fn t0_max_len(usz: u64) -> u64 {
    if usz <= 240 {
        return 0;
    }
    // A payload of exactly usz bytes can't be aligned (no free bytes), prefix_budget < usz anyway.
    prefix_budget(usz as usize) as u64
}

/// Smallest BKHD padding gap that lets `align_raw_slot` place its interior solve block, for a
/// bank whose BKHD chunk ends at `bkhd_end`, in a raw slot of `usz` bytes. `None` if the slot
/// has no suitable block at all.
fn bank_t0_min_gap(bkhd_end: u64, usz: u64) -> Option<u64> {
    let first_block = bkhd_end.div_ceil(1024);
    if usz < 2 || first_block >= (usz - 1) / 1024 {
        return None;
    }
    Some(first_block * 1024 + 80 - bkhd_end)
}

/// Smallest padding gap that lets a PROP of `len` bytes go into a raw slot of `usz` bytes
/// (`pad_prop_exact` appends a dummy object whose string ends the file, and the XXH3 solve runs at
/// stripes 0-1 of an aligned 1024-byte block inside that string, which must not be the slot's last
/// block). Larger gaps than one dummy string holds always have room.
pub(super) fn prop_t0_min_gap(len: u64, usz: u64) -> u64 {
    let one_dummy = (DUMMY_OVERHEAD + DUMMY_STRING_MAX) as u64;
    if usz.saturating_sub(len) > one_dummy {
        return one_dummy;
    }
    let string_start = len + DUMMY_OVERHEAD as u64;
    let block = string_start.div_ceil(1024);
    // The solve block's 80 bytes lie in the string, and at least one byte follows the block.
    (block + 1) * 1024 + 1 - len
}

/// Does `p` fit `slot`? See the module docs for the exact rules.
pub fn fit(p: &PayloadSize, slot: SlotDims) -> Result<Fit, NoFit> {
    match slot.typ {
        TYPE_ZSTD => fit_t3(p, slot.usz, slot.csz),
        TYPE_RAW => fit_t0(p, slot.usz),
        t => Err(NoFit::UnsupportedSlotType(t)),
    }
}

/// The least a higher zstd level can leave of a frame of `p` made at its level, in percent. Lowest
/// ratios seen on about 11,000 stock files and 4,400 files of 8 mods, less a margin (from level 3;
/// from 9; 22 over 19):
/// - BINs 42 % (one of a few KB, else 56 %), 75 %, 98.7 %; textures 62 %, 69 %, 94.7 %;
/// - animations 31 %, 82 %, 99.7 %; skeletons 85 %, 90 %, 100 %; banks 77 %, 90 %, 100 %;
/// - meshes and the rest 55 %, 61 %, 92.8 %.
///
/// Small files get a looser bound: they are quick to compress, and the odd ones are among them.
fn best_percent(p: &PayloadSize) -> u64 {
    use PayloadKind::*;
    let small = p.exact.raw_len <= 64 * 1024;
    match p.level {
        ..=8 if small => 30,
        ..=8 => match p.kind {
            Prop | MapGeo => 40,
            Tex | Dds => 55,
            Anm => 30,
            Skl | Bank => 65,
            Generic => 48,
        },
        9..=18 if small => 40,
        9..=18 => match p.kind {
            Prop | MapGeo => 70,
            Tex | Dds => 64,
            Anm => 78,
            Skl | Bank => 85,
            Generic => 57,
        },
        _ if small => 92,
        _ => match p.kind {
            Prop | Skl | Anm | Bank => 98,
            Tex | Dds => 94,
            MapGeo | Generic => 92,
        },
    }
}

/// Could `p`, refused by `slot` on its compressed size only, fit it once measured at a higher zstd
/// level? True unless even the best gain seen for its kind ([`best_percent`]) would leave it too
/// large, so a costly measurement that cannot help is skipped. Never for a raw slot: nothing is
/// compressed there.
pub fn may_fit_tighter(p: &PayloadSize, slot: SlotDims) -> bool {
    if p.level >= MAX_LEVEL || slot.typ != TYPE_ZSTD {
        return false;
    }
    let percent = best_percent(p);
    let best = |f: Form| Form {
        raw_len: f.raw_len,
        zstd_len: f.zstd_len * percent / 100,
        zstd_by_tier: f.zstd_by_tier.map(|z| z * percent / 100),
    };
    fit(&PayloadSize { exact: best(p.exact), padded: p.padded.map(best), ..*p }, slot).is_ok()
}

/// Above this many bytes, measuring takes seconds at [`TIGHT_LEVEL`], and [`MAX_LEVEL`] only takes about
/// half as long again.
const LARGE: usize = 4 << 20;

/// The slow levels to measure `len` bytes at for one slot, in order. A large payload goes straight to
/// the last one instead of paying for both.
pub fn slow_levels(len: usize) -> &'static [i32] {
    if len > LARGE {
        &[MAX_LEVEL]
    } else {
        &[TIGHT_LEVEL, MAX_LEVEL]
    }
}

/// Whether `data` fits the one slot `dims`, with the first level it fits at (the `min_level` to write
/// it with): [`MEASURE_LEVEL`], 9, then the [`slow_levels`]. Tighter levels are tried only while the
/// compressed size is what refuses and could still shrink enough ([`may_fit_tighter`]), on the one form
/// this slot stores.
/// Memoized process-wide: the same mod is planned several times.
pub fn fit_slot(data: &[u8], dims: SlotDims) -> Result<(i32, Fit), NoFit> {
    type Key = (memo::ContentKey, u8, u64, u64);
    static KNOWN: memo::Memo<Key, Result<(i32, Fit), NoFit>> = memo::Memo::new();
    KNOWN.get_or((memo::content_key(data), dims.typ, dims.usz, dims.csz), || {
        let mut size = PayloadSize::measure(data);
        let mut r = fit(&size, dims);
        for &level in [9].iter().chain(slow_levels(data.len())) {
            if !matches!(r, Err(NoFit::CompressedTooLarge { .. })) || !may_fit_tighter(&size, dims) {
                break;
            }
            size = size.tighter_for(data, level, dims.usz);
            r = fit(&size, dims);
        }
        r.map(|f| (size.level, f))
    })
}

/// Type-3 rule (see module docs).
pub(super) fn fit_t3(p: &PayloadSize, usz: u64, csz: u64) -> Result<Fit, NoFit> {
    fit_t3_with_budget(p, usz, csz, prefix_budget(csz as usize) as u64)
}

/// [`fit_t3`] with `budget = xxh3_align::prefix_budget(csz)` already computed (packers test
/// many items against the same slots).
pub fn fit_t3_with_budget(p: &PayloadSize, usz: u64, csz: u64, budget: u64) -> Result<Fit, NoFit> {
    let (form, form_kind) = if usz == p.exact.raw_len && p.may_shrink == 0 {
        (p.exact, p.kind)
    } else {
        let Some(f) = p.padded else {
            return Err(if p.exact.raw_len > usz {
                NoFit::TooLarge { len: p.exact.raw_len, usz }
            } else {
                NoFit::NotPaddable(p.kind)
            });
        };
        let k = if p.kind == PayloadKind::Tex { PayloadKind::Dds } else { p.kind };
        (f, k)
    };
    if form.raw_len > usz {
        return Err(NoFit::TooLarge { len: form.raw_len, usz });
    }
    let gap = usz - form.raw_len;
    let min = form_kind.min_pad_gap();
    // Every real gap in [gap, gap + may_shrink] must be 0 or >= min.
    if (gap > 0 || p.may_shrink > 0) && gap < min {
        return Err(NoFit::GapTooSmall { gap, min });
    }
    if budget < MIN_ALIGN_BUDGET {
        return Err(NoFit::SlotTooSmall { size: csz });
    }
    let max_gap = gap + p.may_shrink;
    let need = form.zstd_for_usz(usz) + zstd_padding_overhead(form_kind, form, max_gap) + SKIPPABLE_HEADER;
    if need > budget {
        return Err(NoFit::CompressedTooLarge { need, budget });
    }
    Ok(Fit { typ: TYPE_ZSTD, pad_bytes: gap, need, limit: budget })
}

/// Type-0 rule (see module docs).
pub fn fit_t0(p: &PayloadSize, usz: u64) -> Result<Fit, NoFit> {
    // A raw slot is never filled exactly (the solver needs room), so the stored form is the padded
    // one: the DDS conversion of a TEX, an SKL/ANM with its size field patched.
    let len = match p.kind {
        PayloadKind::Tex | PayloadKind::Skl | PayloadKind::Anm => p.padded.ok_or(NoFit::NotPaddable(p.kind))?.raw_len,
        _ => p.exact.raw_len,
    };
    if !p.raw_ok {
        return Err(NoFit::NotRawSafe(p.kind));
    }
    if len >= usz {
        return Err(NoFit::TooLarge { len, usz });
    }
    if usz <= 240 {
        return Err(NoFit::SlotTooSmall { size: usz });
    }
    let gap = usz - len;
    let fits = |limit| Fit { typ: TYPE_RAW, pad_bytes: gap, need: len, limit };
    let need_gap = match p.kind {
        PayloadKind::Bank => {
            let end = p.bkhd_end.ok_or(NoFit::NotPaddable(p.kind))?;
            bank_t0_min_gap(end, usz).ok_or(NoFit::SlotTooSmall { size: usz })?
        }
        PayloadKind::Prop => prop_t0_min_gap(len, usz),
        _ => {
            let max_len = t0_max_len(usz);
            return if len > max_len { Err(NoFit::NoRawRoom { len, max_len }) } else { Ok(fits(max_len)) };
        }
    };
    if gap < need_gap {
        return Err(NoFit::BankNoRoom { gap, need_gap });
    }
    Ok(fits(usz - need_gap))
}
