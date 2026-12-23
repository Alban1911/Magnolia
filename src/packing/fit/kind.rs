//! Payload kinds and where each format keeps its own size.

use crate::formats::propbin::DUMMY_OVERHEAD;
use crate::formats::{u16_at, u32_at};
use crate::packing::slotprep::MAPGEO_MIN_GAP;

/// What kind of payload this is, as far as slot preparation is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PayloadKind {
    /// `PROP`/`PTCH` property bin: padded with dummy objects (gap 0 or >= 21 B).
    Prop,
    /// Riot `TEX\0`: fits exactly, or is converted to DDS (+116 B) and zero padded.
    Tex,
    /// `DDS `: zero padding is harmless (explicit header).
    Dds,
    /// Wwise sound bank (`BKHD`): padded inside the BKHD chunk; retargeted to the slot's stem.
    Bank,
    /// `OEGM` map geometry: padded with dummy vertex buffers (gap 0 or >= 5 B).
    MapGeo,
    /// SKL skeleton (magic `0x22FD4FC3` at offset 4, or the legacy `r3d2sklt`). The engine checks
    /// the `u32` file size at offset 0: a padded SKL carries the padded size (see
    /// [`size_field_rule`]; other layouts are only stored exactly).
    Skl,
    /// ANM animation (`r3d2anmd`, `r3d2canm`). The engine checks the `u32` size at offset 12: a
    /// padded ANM carries the padded size, counted as the file counts it (see
    /// [`size_field_rule`]; other layouts are only stored exactly).
    Anm,
    /// Anything else: trailing zero padding (SKN, WPK, meshes, fonts, ...).
    Generic,
}

impl PayloadKind {
    /// Classify bytes by magic.
    pub fn detect(data: &[u8]) -> PayloadKind {
        match data.get(..4) {
            Some(b"PROP") | Some(b"PTCH") => PayloadKind::Prop,
            Some(b"TEX\0") => PayloadKind::Tex,
            Some(b"DDS ") => PayloadKind::Dds,
            Some(b"BKHD") => PayloadKind::Bank,
            Some(b"OEGM") => PayloadKind::MapGeo,
            _ if data.len() >= 8 && data[4..8] == SKL_MAGIC => PayloadKind::Skl,
            _ => match data.get(..8) {
                Some(b"r3d2sklt") => PayloadKind::Skl,
                Some(b"r3d2anmd") | Some(b"r3d2canm") => PayloadKind::Anm,
                _ => PayloadKind::Generic,
            },
        }
    }

    /// True for TEX and DDS.
    pub fn is_texture(self) -> bool {
        matches!(self, PayloadKind::Tex | PayloadKind::Dds)
    }

    /// Smallest non-zero padding gap the kind's padder can fill (1 = any gap).
    pub fn min_pad_gap(self) -> u64 {
        match self {
            PayloadKind::Prop => DUMMY_OVERHEAD as u64,
            PayloadKind::MapGeo => MAPGEO_MIN_GAP as u64,
            _ => 1,
        }
    }
}

/// SKL magic (`0x22FD4FC3`, little endian) at offset 4.
const SKL_MAGIC: [u8; 4] = [0xC3, 0x4F, 0xFD, 0x22];

/// The `u32` at `at`, when the data is that long.
fn number_at(data: &[u8], at: usize) -> Option<u64> {
    data.get(at..at + 4).map(|b| u32_at(b, 0) as u64)
}

/// Where a payload of this kind keeps its own size and how that field relates to the file's length:
/// `(offset of the u32 field, bytes of the file it does not count)`. The engine checks the field, so a
/// payload padded to `usz` bytes stores `usz - uncounted` there.
///
/// Only the relations seen to work in game, and only when the payload's own field holds them:
/// - SKL (`0x22FD4FC3` at 4) version 0: file size at 0 (0 uncounted);
/// - ANM `r3d2anmd` v4/v5 and `r3d2canm` v1: size after the first 12 bytes at 12 (12 uncounted), as in the
///   stock files. Modding tools also export v4 and v5 files whose field counts the whole file:
///   accepted too, and given the stock relation (`usz - 12`) once padded (stored at their own size
///   they are left as they are);
/// - an SKL v0 followed by zeros only its field does not count (padded by a tool);
/// - an SKL v0 that is complete whatever its field says ([`is_whole_skl`]): some tools leave the bone
///   names out of the count. Padded, it gets the stock relation.
///
/// Anything else (legacy `r3d2sklt`, a field holding another relation, e.g. a size 3 or 7 bytes
/// short) gets `None`: the payload is only ever stored at its exact size, never padded. An
/// `r3d2anmd` v3 has no size field at all: see [`is_counted_anm`].
pub fn size_field_rule(data: &[u8]) -> Option<(usize, u64)> {
    let version = number_at(data, 8)?;
    let (off, uncounted) = match PayloadKind::detect(data) {
        PayloadKind::Skl if data[4..8] == SKL_MAGIC && version == 0 => (0, 0),
        PayloadKind::Anm => match (&data[..8], version) {
            (b"r3d2anmd", 4 | 5) | (b"r3d2canm", 1) => (12, 12),
            _ => return None,
        },
        _ => return None,
    };
    let field = number_at(data, off)?;
    let len = data.len() as u64;
    // An SKL some tool already padded: its field counts the file without the zeros at its end (its
    // bone names end the real data). Padding it further, with the field set to the whole length,
    // is the same file.
    let padded_skl = uncounted == 0 && field >= 64 && field < len && data[field as usize..].iter().all(|&b| b == 0);
    // Tool-exported v4 or v5: the field counts the whole file. Padded, it gets the stock relation.
    let whole_anm = data.starts_with(b"r3d2anmd") && field == len;
    let whole_skl = || uncounted == 0 && is_whole_skl(data);
    (padded_skl || whole_anm || field + uncounted == len || whole_skl()).then_some((off, uncounted))
}

/// Whether an SKL v0 holds all that its header names, and nothing after it: 100 bytes per bone (the count
/// at 14, the offset at 20), its lists of bones (8 bytes each, at 24) and of the bones the mesh uses (2 bytes
/// each, count at 16, at 28), and the bone names, the last of which ends the file (or the zeros that round
/// its length up to a multiple of 4). A bone's name is as far from the last field of the bone (at 96) as this
/// field says.
fn is_whole_skl(data: &[u8]) -> bool {
    let at = |o: u64| number_at(data, usize::try_from(o).ok()?);
    let len = data.len() as u64;
    let bones = data.get(14..16).map_or(0, |b| u16_at(b, 0) as u64);
    let (Some(first), Some(list), Some(used), Some(used_at)) = (at(20), at(24), at(16), at(28)) else { return false };
    let name_end = |bone: u64| {
        let field = first + bone * 100 + 96;
        let name = field + at(field)?;
        let bytes = data.get(usize::try_from(name).ok()?..)?;
        Some(name + bytes.iter().position(|&b| b == 0)? as u64 + 1)
    };
    let last = (0..bones).map(name_end).try_fold(0, |last, end| Some(end?.max(last)));
    let ends = |last: u64| len - last < 4 && data[last as usize..].iter().all(|&b| b == 0);
    bones > 0 && list + bones * 8 <= len && used_at + used * 2 <= len && last.is_some_and(ends)
}

/// Whether `data` is an `r3d2anmd` v3 as long as its header says: 28 bytes, then per track a name (32),
/// a flag (4) and one pose (28) per frame. It holds the numbers of tracks (at 16) and frames (at 20) and
/// no size, so what follows the last track is padded with zeros like any format that says where it ends.
/// Type-3 slots only: whether the game takes one from a raw slot is not known.
pub fn is_counted_anm(data: &[u8]) -> bool {
    let at = |o| number_at(data, o);
    let (Some(3), Some(tracks), Some(frames)) = (at(8), at(16), at(20)) else { return false };
    let len = frames.checked_mul(28).and_then(|f| tracks.checked_mul(f + 36)).and_then(|t| t.checked_add(28));
    data.starts_with(b"r3d2anmd") && tracks > 0 && frames > 0 && len == Some(data.len() as u64)
}

/// End offset of the BKHD chunk of a Wwise bank, if the header is sane.
pub fn bank_chunk_end(data: &[u8]) -> Option<u64> {
    if data.len() < 8 || !data.starts_with(b"BKHD") {
        return None;
    }
    let end = 8 + u32_at(data, 4) as u64;
    (end <= data.len() as u64).then_some(end)
}
