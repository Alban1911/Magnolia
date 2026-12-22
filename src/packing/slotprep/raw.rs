//! Which payloads tolerate the trailing bytes a type-0 (raw) slot adds.

use crate::formats::propbin::PropBin;
use crate::formats::textures::tex_to_dds;
use crate::formats::u16_at;
use crate::packing::fit::{bank_chunk_end, size_field_rule, PayloadKind};

/// May `data` go into a type-0 (raw) slot, judged from its bytes? Only formats that state their own
/// sizes and were seen to work there in game: banks (`BKHD`), DDS, TEX (stored as its DDS conversion,
/// so only convertible ones), SKL/ANM with a known size field ([`size_field_rule`]), PROP (not
/// PTCH), and among the generic payloads SKN (`0x00112233`), SCB (`r3d2Mesh`), WPK (`r3d2` +
/// version), TrueType/OpenType fonts and TGA images ([`is_raw_tga`]). Anything else (PNG, JPEG, WebM,
/// unknown blobs, OEGM) is refused: nothing shows it ignores the trailing bytes a raw slot adds.
pub fn raw_format_ok(data: &[u8]) -> bool {
    match PayloadKind::detect(data) {
        PayloadKind::Bank => bank_chunk_end(data).is_some(),
        PayloadKind::Dds => true,
        PayloadKind::Tex => tex_to_dds(data).is_ok(),
        PayloadKind::Skl | PayloadKind::Anm => size_field_rule(data).is_some(),
        // Solved inside a dummy string (`align_prop_raw`); PTCH patches (or a tool's trailing notes)
        // follow the objects, so the padding would not end the file.
        PayloadKind::Prop => PropBin::parse(data).is_ok_and(|pb| !pb.is_ptch() && pb.trailing.is_empty()),
        PayloadKind::MapGeo => false,
        PayloadKind::Generic => has_raw_magic(data) || is_raw_tga(data),
    }
}

/// [`raw_format_ok`], and a payload recognized as TGA only by its structure must not be named as
/// something else (`path`, when known, ends with `.tga`).
pub fn raw_slot_ok(data: &[u8], path: Option<&str>) -> bool {
    raw_format_ok(data)
        && (PayloadKind::detect(data) != PayloadKind::Generic
            || has_raw_magic(data)
            || path.is_none_or(|p| p.to_ascii_lowercase().ends_with(".tga")))
}

/// Whether a generic payload starts like an SKN, SCB, WPK or font file.
fn has_raw_magic(data: &[u8]) -> bool {
    let wpk = |d: &[u8]| d.starts_with(b"r3d2") && d.len() >= 8 && !d[4..8].iter().all(|b| b.is_ascii_alphabetic());
    data.starts_with(b"r3d2Mesh")
        || wpk(data)
        || matches!(data.get(..4), Some([0x33, 0x22, 0x11, 0x00] | [0, 1, 0, 0] | b"OTTO" | b"ttcf" | b"true"))
}

/// A TGA image of the kinds seen to work in raw slots: true-color, uncompressed (image type 2) or RLE
/// (type 10), no color map, 24 or 32 bits per pixel, whose pixel data the file really holds (RLE
/// packets walked to the last pixel). TGA has no magic, so the whole header must agree.
pub(super) fn is_raw_tga(d: &[u8]) -> bool {
    if d.len() < 18 {
        return false;
    }
    let (id_len, cmap_type, img_type) = (d[0] as usize, d[1], d[2]);
    let (w, h) = (u16_at(d, 12) as usize, u16_at(d, 14) as usize);
    let (depth, desc) = (d[16], d[17]);
    if !matches!(img_type, 2 | 10) || cmap_type != 0 || d[3..8].iter().any(|&b| b != 0) {
        return false;
    }
    if w == 0 || h == 0 || !matches!(depth, 24 | 32) || desc & 0xC0 != 0 {
        return false;
    }
    let bpp = depth as usize / 8;
    let (pixels, start) = (w * h, 18 + id_len);
    if img_type == 2 {
        return start + pixels * bpp <= d.len();
    }
    let (mut p, mut done) = (start, 0usize);
    while done < pixels {
        let Some(&hdr) = d.get(p) else { return false };
        let n = (hdr & 0x7F) as usize + 1;
        p += 1 + if hdr & 0x80 != 0 { bpp } else { n * bpp };
        done += n;
    }
    done == pixels && p <= d.len()
}
