use super::dds::*;
use super::decode::{decode_dxt1, decode_dxt5, decode_top_level};
use super::encode::{encode_colour, encode_colour_fast, encode_dxt5_alpha};
use super::opaque::{dxt5_block_opaque, dxt5_to_dxt1_block};
use super::*;

fn mip_chain_sizes(w: u32, h: u32, fmt: u8, mips: bool) -> Vec<usize> {
    level_sizes(w, h, tex_block(fmt).unwrap(), if mips { full_chain(w, h) } else { 1 })
}

/// The TEX a DDS of [`tex_to_dds`] was made from, put together again from the DDS alone.
fn back_to_tex(dds: &[u8]) -> Vec<u8> {
    let i = plain_dds(dds).unwrap();
    let fmt = match i.fmt {
        PlainDdsFmt::Dxt1 => TEX_FMT_DXT1,
        PlainDdsFmt::Dxt5 => TEX_FMT_DXT5,
        PlainDdsFmt::Rgb32 { masks: [0xFF_0000, 0xFF00, 0xFF, 0xFF00_0000], alpha: true } => TEX_FMT_BGRA8,
        other => panic!("{other:?}"),
    };
    let mut t = tex(i.w as u16, i.h as u16, fmt, TEX_RES_2D, i.mip_raw > 1, 0);
    let mut end = dds.len();
    for s in i.sizes.iter().rev() {
        t.extend_from_slice(&dds[end - s..end]);
        end -= s;
    }
    assert_eq!(end, 128);
    t
}

#[test]
fn a_dds_holds_the_levels_of_the_tex_largest_first() {
    let mut tex = Vec::new();
    tex.extend_from_slice(b"TEX\0");
    tex.extend_from_slice(&8u16.to_le_bytes());
    tex.extend_from_slice(&8u16.to_le_bytes());
    tex.extend_from_slice(&[1, TEX_FMT_DXT5, 0, 1]);
    // Mips small->large: 1x1 (16B), 2x2 (16B), 4x4 (16B), 8x8 (64B) = 112B
    for i in 0..112u8 {
        tex.push(i);
    }
    let dds = tex_to_dds(&tex).unwrap();
    assert_eq!(&dds[..4], b"DDS ");
    assert_eq!(dds.len(), 128 + 112);
    // 8x8 mip (bytes 48..112 in TEX) must come FIRST in DDS
    assert_eq!(&dds[128..128 + 64], &tex[12 + 48..12 + 112]);
    assert_eq!(back_to_tex(&dds), tex);
}

fn tex(w: u16, h: u16, fmt: u8, res: u8, mips: bool, payload_len: usize) -> Vec<u8> {
    let mut t = b"TEX\0".to_vec();
    t.extend_from_slice(&w.to_le_bytes());
    t.extend_from_slice(&h.to_le_bytes());
    t.extend_from_slice(&[1, fmt, res, mips as u8]);
    t.extend((0..payload_len).map(|i| (i * 31 % 251) as u8));
    t
}

fn chain(w: u32, h: u32, fmt: u8, mips: bool) -> usize {
    mip_chain_sizes(w, h, fmt, mips).iter().sum()
}

/// A mipmapped DXT5 TEX.
pub(crate) fn tiny_tex(w: u16, h: u16) -> Vec<u8> {
    tex(w, h, TEX_FMT_DXT5, 0, true, chain(w as u32, h as u32, TEX_FMT_DXT5, true))
}

#[test]
fn every_convertible_tex_format_survives_the_way_to_dds_and_back() {
    for fmt in [TEX_FMT_DXT1, TEX_FMT_DXT5, TEX_FMT_BGRA8] {
        for (w, h, mips) in [(16u16, 8u16, true), (16, 8, false), (5, 3, true)] {
            let t = tex(w, h, fmt, 0, mips, chain(w as u32, h as u32, fmt, mips));
            let d = tex_to_dds(&t).unwrap_or_else(|e| panic!("fmt {fmt}: {e:#}"));
            assert_eq!(d.len(), 128 + t.len() - 12, "fmt {fmt}");
            let pf = u32::from_le_bytes(d[80..84].try_into().unwrap());
            match fmt {
                TEX_FMT_DXT1 => assert_eq!((pf, &d[84..88]), (4, &b"DXT1"[..])),
                TEX_FMT_DXT5 => assert_eq!((pf, &d[84..88]), (4, &b"DXT5"[..])),
                _ => assert_eq!((pf, u32::from_le_bytes(d[88..92].try_into().unwrap())), (0x41, 32)),
            }
            assert_eq!(back_to_tex(&d), t, "fmt {fmt} {w}x{h} mips={mips}");
        }
    }
}

/// No stock `.dds` has a BC7 or BC5 header: such TEX are refused with the reason, and only fit a slot of
/// exactly their size.
#[test]
fn bc7_and_bc5_tex_have_no_dds_form() {
    for fmt in [TEX_FMT_BC7, TEX_FMT_BC5] {
        let t = tex(16, 8, fmt, 0, true, chain(16, 8, fmt, true));
        let e = format!("{:#}", tex_to_dds(&t).unwrap_err());
        assert!(e.contains("no DDS form") && e.contains("exactly its size"), "{e}");
        assert!(crate::packing::fit::PayloadSize::measure(&t).padded.is_none());
        assert!(!crate::packing::slotprep::raw_format_ok(&t));
    }
}

#[test]
fn unsupported_tex_inputs_error_clearly() {
    // unknown format (23 exists in Map11 texture arrays)
    let e = format!("{:#}", tex_to_dds(&tex(64, 64, 23, 0, false, 4096)).unwrap_err());
    assert!(e.contains("23"), "{e}");
    // texture arrays (resource type 3) have no DDS equivalent
    let t = tex(8, 8, TEX_FMT_DXT5, 3, false, 64);
    assert!(format!("{:#}", tex_to_dds(&t).unwrap_err()).contains("texture array"));
    // truncated payload
    assert!(tex_to_dds(&tex(8, 8, TEX_FMT_DXT5, 0, true, 50)).is_err());
    assert!(tex_to_dds(b"TEX\0").is_err());
}

fn dds_rgb(w: u32, h: u32, bits: u32, masks: [u32; 4], flags: u32, px: &[u8]) -> Vec<u8> {
    let mut d = vec![0u8; 128];
    d[..4].copy_from_slice(b"DDS ");
    d[4..8].copy_from_slice(&124u32.to_le_bytes());
    d[12..16].copy_from_slice(&h.to_le_bytes());
    d[16..20].copy_from_slice(&w.to_le_bytes());
    d[28..32].copy_from_slice(&1u32.to_le_bytes());
    d[76..80].copy_from_slice(&32u32.to_le_bytes());
    d[80..84].copy_from_slice(&flags.to_le_bytes());
    d[88..92].copy_from_slice(&bits.to_le_bytes());
    for (i, m) in masks.iter().enumerate() {
        d[92 + 4 * i..96 + 4 * i].copy_from_slice(&m.to_le_bytes());
    }
    d.extend_from_slice(px);
    d
}

// ---- lossless_shrink_for_slot ----

fn pseudo(i: usize) -> u32 {
    (i as u32).wrapping_add(1).wrapping_mul(2_654_435_761).rotate_left(13) ^ 0x9E37_79B9
}

fn set_alpha_indices(b: &mut [u8; 16], idx: [u8; 16]) {
    let mut bits = 0u64;
    for (p, &v) in idx.iter().enumerate() {
        bits |= (v as u64 & 7) << (3 * p);
    }
    b[2..8].copy_from_slice(&bits.to_le_bytes()[..6]);
}

/// Opaque DXT5 block: 4 alpha encodings that all decode to 255, 3 color cases
/// (`i / 4 % 3`: 0 -> c0 > c1, 1 -> c0 < c1, 2 -> c0 == c1).
fn opaque_dxt5_block(i: usize) -> [u8; 16] {
    let r = pseudo(i);
    let mut b = [0u8; 16];
    match i % 4 {
        0 => {
            // a0 = 255, any a1, every index 0
            b[0] = 255;
            b[1] = (r >> 8) as u8;
            set_alpha_indices(&mut b, [0; 16]);
        }
        1 => {
            // a0 < 255 = a1 (6-value mode), every index 1
            b[0] = ((r >> 16) % 255) as u8;
            b[1] = 255;
            set_alpha_indices(&mut b, [1; 16]);
        }
        2 => {
            // 6-value mode, every index 7 (fixed 255)
            b[0] = 10;
            b[1] = 200;
            set_alpha_indices(&mut b, [7; 16]);
        }
        _ => {
            // a0 = a1 = 255: every index but 6 is 255
            b[0] = 255;
            b[1] = 255;
            let mut idx = [0u8; 16];
            for (p, v) in idx.iter_mut().enumerate() {
                *v = ((r >> (p % 10 * 3)) & 7) as u8;
                if *v == 6 {
                    *v = 7;
                }
            }
            set_alpha_indices(&mut b, idx);
        }
    }
    let hi = (r as u16) | 0x8000;
    let lo = hi & 0x7FFF;
    let (c0, c1) = match i / 4 % 3 {
        0 => (hi, lo),
        1 => (lo, hi),
        _ => (hi, hi),
    };
    b[8..10].copy_from_slice(&c0.to_le_bytes());
    b[10..12].copy_from_slice(&c1.to_le_bytes());
    b[12..16].copy_from_slice(&pseudo(i + 7777).to_le_bytes());
    b
}

fn opaque_dxt5_run(blocks: usize, salt: usize) -> Vec<u8> {
    (0..blocks).flat_map(|i| opaque_dxt5_block(i + salt)).collect()
}

/// DDS with `tex_to_dds`'s header for `fmt`/`mips` and the given level data (largest first).
fn dds_with(w: u16, h: u16, fmt: u8, mips: bool, levels: &[u8]) -> Vec<u8> {
    let t = tex(w, h, fmt, 0, mips, chain(w as u32, h as u32, fmt, mips));
    let mut d = tex_to_dds(&t).unwrap()[..128].to_vec();
    d.extend_from_slice(levels);
    d
}

/// Stock DDS with `dwMipMapCount` 0 (no mips).
fn stock_dds(w: u16, h: u16, fmt: u8) -> Vec<u8> {
    let mut s = tex_to_dds(&tex(w, h, fmt, 0, false, chain(w as u32, h as u32, fmt, false))).unwrap();
    s[28..32].copy_from_slice(&0u32.to_le_bytes());
    s
}

#[test]
fn shrink_opaque_dds_dxt5_mips_to_dxt1_no_mips_is_pixel_identical() {
    let sizes = mip_chain_sizes(64, 64, TEX_FMT_DXT5, true);
    assert_eq!(sizes.len(), 7);
    // mip 0 opaque, covering every alpha encoding and every color case; the smaller
    // (stripped) mips are deliberately not opaque: they must not matter.
    let mip0 = opaque_dxt5_run(sizes[0] / 16, 0);
    let mut levels = mip0.clone();
    levels.extend(sizes[1..].iter().flat_map(|&n| (0..n).map(|k| (k * 37 % 253) as u8)));
    let m = dds_with(64, 64, TEX_FMT_DXT5, true, &levels);
    assert_eq!(u32_at(&m, 28), 7);
    let s = stock_dds(64, 64, TEX_FMT_DXT1);
    assert_eq!(s.len(), 2176);

    let out = lossless_shrink_for_slot(&m, &s).expect("opaque DXT5 shrinks");
    assert_eq!(out.len(), 2176);
    assert_eq!(&out[84..88], b"DXT1");
    assert_eq!(u32_at(&out, 20), 2048);
    assert_eq!(u32_at(&out, 28), 0);
    assert_eq!(u32_at(&out, 8) & DDSD_MIPMAPCOUNT, 0);
    assert_eq!(u32_at(&out, 108) & (DDSCAPS_MIPMAP | DDSCAPS_COMPLEX), 0);
    assert_eq!(u32_at(&out, 108) & 0x1000, 0x1000);

    // every color case was exercised
    let cases: Vec<_> = mip0
        .chunks_exact(16)
        .map(|b| u16::from_le_bytes([b[8], b[9]]).cmp(&u16::from_le_bytes([b[10], b[11]])))
        .collect();
    for c in [std::cmp::Ordering::Greater, std::cmp::Ordering::Less, std::cmp::Ordering::Equal] {
        assert!(cases.contains(&c), "{c:?}");
    }

    let before = decode_dxt5(&mip0, 64, 64);
    let after = decode_dxt1(&out[128..], 64, 64);
    assert!(before.chunks_exact(4).all(|p| p[3] == 255));
    assert_eq!(before, after, "mip 0 must be pixel-identical");
    // and the result still reads / previews like any stock DXT1
    assert_eq!(plain_dds(&out).unwrap().fmt, PlainDdsFmt::Dxt1);
    assert_eq!(tex_or_dds_to_png(&out).unwrap(), tex_or_dds_to_png(&m).unwrap());
}

#[test]
fn shrink_refuses_any_non_opaque_dxt5_pixel() {
    let sizes = mip_chain_sizes(64, 64, TEX_FMT_DXT5, true);
    let s = stock_dds(64, 64, TEX_FMT_DXT1);
    let build = |patch: &dyn Fn(&mut [u8; 16])| {
        let mut mip0 = opaque_dxt5_run(sizes[0] / 16, 0);
        let mut b: [u8; 16] = mip0[16 * 37..16 * 38].try_into().unwrap();
        patch(&mut b);
        mip0[16 * 37..16 * 38].copy_from_slice(&b);
        let mut levels = mip0.clone();
        levels.extend(sizes[1..].iter().flat_map(|&n| std::iter::repeat_n(0xFFu8, n)));
        (dds_with(64, 64, TEX_FMT_DXT5, true, &levels), mip0)
    };
    // one pixel with alpha 254 (a1 = 254 at pixel 5)
    let (m, mip0) = build(&|b| {
        b[0] = 255;
        b[1] = 254;
        let mut idx = [0u8; 16];
        idx[5] = 1;
        set_alpha_indices(b, idx);
    });
    assert_eq!(decode_dxt5(&mip0, 64, 64).chunks_exact(4).filter(|p| p[3] != 255).count(), 1);
    assert!(lossless_shrink_for_slot(&m, &s).is_none());
    // interpolated value next to 255 (8-value mode) is not 255
    let (m, _) = build(&|b| {
        b[0] = 255;
        b[1] = 254;
        let mut idx = [0u8; 16];
        idx[9] = 2;
        set_alpha_indices(b, idx);
    });
    assert!(lossless_shrink_for_slot(&m, &s).is_none());
    // fixed 0 (code 6) of the 6-value mode, even with 255 endpoints
    let (m, _) = build(&|b| {
        b[0] = 255;
        b[1] = 255;
        let mut idx = [7u8; 16];
        idx[15] = 6;
        set_alpha_indices(b, idx);
    });
    assert!(lossless_shrink_for_slot(&m, &s).is_none());
    // sanity: the unpatched texture does shrink
    let (m, _) = build(&|_| {});
    assert!(lossless_shrink_for_slot(&m, &s).is_some());
}

#[test]
fn shrink_opaque_tex_dxt5_mips_to_dxt1_no_mips_is_pixel_identical() {
    let sizes = mip_chain_sizes(16, 16, TEX_FMT_DXT5, true); // largest -> smallest
    let mip0 = opaque_dxt5_run(sizes[0] / 16, 3);
    // TEX order: smallest -> largest, mip 0 last; smaller mips not opaque
    let mut m = tex(16, 16, TEX_FMT_DXT5, 0, true, 0);
    for &n in sizes[1..].iter().rev() {
        m.extend(std::iter::repeat_n(0x11u8, n));
    }
    m.extend_from_slice(&mip0);
    let s = tex(16, 16, TEX_FMT_DXT1, 0, false, chain(16, 16, TEX_FMT_DXT1, false));

    let out = lossless_shrink_for_slot(&m, &s).expect("opaque TEX DXT5 shrinks");
    assert_eq!(out.len(), 12 + 128);
    assert_eq!((out[9], out[10], out[11]), (TEX_FMT_DXT1, TEX_RES_2D, 0));
    assert_eq!(&out[..9], &m[..9]);
    assert_eq!(decode_dxt5(&mip0, 16, 16), decode_dxt1(&out[12..], 16, 16));
    assert_eq!(tex_or_dds_to_png(&out).unwrap(), tex_or_dds_to_png(&m).unwrap());

    // stock with mips: the whole chain is kept, so every level must be opaque
    let s_mips = tex(16, 16, TEX_FMT_DXT1, 0, true, chain(16, 16, TEX_FMT_DXT1, true));
    assert!(lossless_shrink_for_slot(&m, &s_mips).is_none());
    let mut m2 = tex(16, 16, TEX_FMT_DXT5, 0, true, 0);
    for (k, &n) in sizes.iter().rev().enumerate() {
        m2.extend(opaque_dxt5_run(n / 16, 100 * k));
    }
    let out2 = lossless_shrink_for_slot(&m2, &s_mips).unwrap();
    assert_eq!(out2.len(), 12 + chain(16, 16, TEX_FMT_DXT1, true));
    assert_eq!((out2[9], out2[11]), (TEX_FMT_DXT1, 1));
    let mut off = 12;
    for &n in sizes.iter().rev() {
        // decode each level's blocks as one row of 4x4 blocks
        let (src, dst) = (&m2[off * 2 - 12..off * 2 - 12 + n], &out2[off..off + n / 2]);
        let row = 4 * (n / 16);
        assert_eq!(decode_dxt5(src, row, 4), decode_dxt1(dst, row, 4));
        off += n / 2;
    }
}

#[test]
fn shrink_strips_mips_stock_lacks_for_same_format() {
    // DDS DXT1 with mips -> no mips, mip 0 byte-identical
    let full = chain(16, 16, TEX_FMT_DXT1, true);
    let levels: Vec<u8> = (0..full).map(|k| (k * 13 % 256) as u8).collect();
    let m = dds_with(16, 16, TEX_FMT_DXT1, true, &levels);
    let s = stock_dds(16, 16, TEX_FMT_DXT1);
    let out = lossless_shrink_for_slot(&m, &s).unwrap();
    assert_eq!(out.len(), 128 + 128);
    assert_eq!(&out[128..], &levels[..128]);
    assert_eq!(&out[84..88], b"DXT1");
    assert_eq!(u32_at(&out, 28), 0);
    assert_eq!(u32_at(&out, 8) & DDSD_MIPMAPCOUNT, 0);
    assert_eq!(u32_at(&out, 108) & (DDSCAPS_MIPMAP | DDSCAPS_COMPLEX), 0);
    // stock with dwMipMapCount 1 keeps 1
    let mut s1 = s.clone();
    s1[28..32].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(u32_at(&lossless_shrink_for_slot(&m, &s1).unwrap(), 28), 1);
    // uncompressed BGRA8 DDS
    let full = chain(4, 4, TEX_FMT_BGRA8, true);
    let levels: Vec<u8> = (0..full).map(|k| k as u8).collect();
    let m = dds_with(4, 4, TEX_FMT_BGRA8, true, &levels);
    let out = lossless_shrink_for_slot(&m, &stock_dds(4, 4, TEX_FMT_BGRA8)).unwrap();
    assert_eq!(&out[128..], &levels[..64]);
    // different format (non-DXT5 -> DXT1) or nothing to drop: untouched
    assert!(lossless_shrink_for_slot(&m, &stock_dds(4, 4, TEX_FMT_DXT1)).is_none());
    assert!(lossless_shrink_for_slot(&s, &s).is_none());

    // TEX DXT5 with mips -> no mips, keeps the last (largest) slice
    let full = chain(16, 16, TEX_FMT_DXT5, true);
    let m = tex(16, 16, TEX_FMT_DXT5, 0, true, full);
    let s = tex(16, 16, TEX_FMT_DXT5, 0, false, chain(16, 16, TEX_FMT_DXT5, false));
    let out = lossless_shrink_for_slot(&m, &s).unwrap();
    assert_eq!(out.len(), 12 + 256);
    assert_eq!(out[11], 0);
    assert_eq!(&out[12..], &m[m.len() - 256..]);
    assert_eq!(tex_or_dds_to_png(&out).unwrap(), tex_or_dds_to_png(&m).unwrap());
    // TEX BGRA8
    let m = tex(4, 4, TEX_FMT_BGRA8, 0, true, chain(4, 4, TEX_FMT_BGRA8, true));
    let s = tex(4, 4, TEX_FMT_BGRA8, 0, false, 64);
    assert_eq!(&lossless_shrink_for_slot(&m, &s).unwrap()[12..], &m[m.len() - 64..]);
    // dimension mismatch, mixed containers, arrays: never
    let s8 = tex(8, 8, TEX_FMT_BGRA8, 0, false, 256);
    assert!(lossless_shrink_for_slot(&m, &s8).is_none());
    assert!(lossless_shrink_for_slot(&m, &stock_dds(4, 4, TEX_FMT_BGRA8)).is_none());
    let mut arr = m.clone();
    arr[10] = 3;
    assert!(lossless_shrink_for_slot(&arr, &s).is_none());
}

#[test]
fn downscale_for_slot_resizes_oversized_tex_dxt5_to_stock_dimensions() {
    // Oversized 380x380 DXT5 TEX (a round HUD portrait) -> 128x128 DXT5 stock TEX.
    let big = tex(380, 380, TEX_FMT_DXT5, 0, false, chain(380, 380, TEX_FMT_DXT5, false));
    let stock = tex(128, 128, TEX_FMT_DXT5, 0, false, chain(128, 128, TEX_FMT_DXT5, false));
    assert_eq!(stock.len(), 16_396);
    let out = downscale_for_slot(&big, &stock, |cand| (cand.len() <= stock.len()).then_some(cand)).unwrap();
    assert_eq!(out.len(), 16_396);
    assert_eq!(&out[..4], TEX_MAGIC);
    assert_eq!(u16::from_le_bytes([out[4], out[5]]), 128);
    assert_eq!(u16::from_le_bytes([out[6], out[7]]), 128);
    assert_eq!(out[9], TEX_FMT_DXT5);
    assert_eq!(out[11], 0);
    // Decodes cleanly to PNG preview
    assert!(tex_or_dds_to_png(&out).is_ok());

    // Tight budget forces step-down to 64x64 (4,108 B)
    let small = downscale_for_slot(&big, &stock, |cand| (cand.len() <= 5_000).then_some(cand)).unwrap();
    assert_eq!(small.len(), 12 + 4096);
    assert_eq!(u16::from_le_bytes([small[4], small[5]]), 64);
    assert_eq!(u16::from_le_bytes([small[6], small[7]]), 64);
}

// ---- opaque_dxt5_to_dxt1 ----

/// Decode every mip level of a texture (largest first) with the preview decoders.
fn decode_levels(data: &[u8]) -> Vec<Vec<u8>> {
    let (w, h, dxt1, levels): (u32, u32, bool, Vec<&[u8]>) = if data.starts_with(TEX_MAGIC) {
        let i = tex_info(data).unwrap();
        let sizes = mip_chain_sizes(i.w, i.h, i.fmt, i.has_mips);
        let mut end = data.len();
        let mut lv = Vec::new();
        for s in sizes {
            lv.push(&data[end - s..end]);
            end -= s;
        }
        assert_eq!(end, 12);
        (i.w, i.h, i.fmt == TEX_FMT_DXT1, lv)
    } else {
        let i = plain_dds(data).unwrap();
        let mut at = 128;
        let mut lv = Vec::new();
        for s in &i.sizes {
            lv.push(&data[at..at + s]);
            at += s;
        }
        (i.w, i.h, i.fmt == PlainDdsFmt::Dxt1, lv)
    };
    levels
        .iter()
        .enumerate()
        .map(|(k, l)| {
            let (lw, lh) = ((w >> k).max(1) as usize, (h >> k).max(1) as usize);
            if dxt1 {
                decode_dxt1(l, lw, lh)
            } else {
                decode_dxt5(l, lw, lh)
            }
        })
        .collect()
}

/// An opaque DXT5 TEX of any size, every alpha encoding and colour order in it.
fn opaque_tex(w: u16, h: u16, mips: bool) -> Vec<u8> {
    let mut t = tex(w, h, TEX_FMT_DXT5, 0, mips, 0);
    for (k, n) in mip_chain_sizes(w as u32, h as u32, TEX_FMT_DXT5, mips).into_iter().rev().enumerate() {
        t.extend(opaque_dxt5_run(n / 16, 1000 * k));
    }
    t
}

#[test]
fn opaque_dxt5_becomes_dxt1_with_the_same_pixels_in_every_level() {
    // 1024x640 is converted in several parallel runs; 20x12 and 5x3 have partial blocks.
    for (w, h, mips) in [(64u16, 32u16, true), (20, 12, false), (5, 3, true), (1, 1, false), (1024, 640, true)] {
        let t = opaque_tex(w, h, mips);
        let out = opaque_dxt5_to_dxt1(&t).unwrap_or_else(|| panic!("{w}x{h}"));
        assert_eq!(out.len(), 12 + (t.len() - 12) / 2);
        assert_eq!((&out[..9], out[9], &out[10..12]), (&t[..9], TEX_FMT_DXT1, &t[10..12]));
        assert_eq!(decode_levels(&out), decode_levels(&t), "TEX {w}x{h} mips {mips}");
        assert!(opaque_dxt5_to_dxt1(&out).is_none(), "done once");
        // The same texture as a DDS, bytes after its last level included.
        let mut d = tex_to_dds(&t).unwrap();
        let plain = opaque_dxt5_to_dxt1(&d).unwrap();
        d.extend_from_slice(&[7u8; 50]);
        let out = opaque_dxt5_to_dxt1(&d).unwrap();
        assert_eq!(out, plain, "trailing bytes are not part of the picture");
        assert_eq!(decode_levels(&out), decode_levels(&d), "DDS {w}x{h} mips {mips}");
        // Exactly the header a stock DXT1 DDS of that size has.
        assert_eq!(out[..128], tex_to_dds(&opaque_dxt5_to_dxt1(&t).unwrap()).unwrap()[..128]);
    }
}

#[test]
fn textures_that_use_their_alpha_or_are_not_plain_dxt5_are_left_alone() {
    let t = opaque_tex(1024, 640, true);
    // One pixel of one block, anywhere (smallest level, a parallel run, the last block).
    for block in [0usize, 3, 777, 20_000, (t.len() - 12) / 16 - 1] {
        let mut m = t.clone();
        let b: &mut [u8; 16] = (&mut m[12 + 16 * block..12 + 16 * block + 16]).try_into().unwrap();
        b[0] = 255;
        b[1] = 254;
        let mut idx = [0u8; 16];
        idx[11] = 1;
        set_alpha_indices(b, idx);
        assert!(opaque_dxt5_to_dxt1(&m).is_none(), "block {block}");
        assert!(opaque_dxt5_to_dxt1(&tex_to_dds(&m).unwrap()).is_none(), "DDS, block {block}");
    }
    let small = opaque_tex(16, 16, true);
    // A TEX is its header and mip chain, nothing else.
    let mut long = small.clone();
    long.push(0);
    assert!(opaque_dxt5_to_dxt1(&long).is_none());
    // Texture arrays, other formats, cubemaps and DX10 headers.
    for (at, v) in [(10usize, 3u8), (9, TEX_FMT_BC7), (9, TEX_FMT_BC5), (9, TEX_FMT_DXT1), (9, 99)] {
        let mut m = small.clone();
        m[at] = v;
        assert!(opaque_dxt5_to_dxt1(&m).is_none(), "byte {at} = {v}");
    }
    let d = tex_to_dds(&small).unwrap();
    for (at, v) in [
        (112usize, 0xFE00u32),
        (84, u32::from_le_bytes(*b"DX10")),
        (84, u32::from_le_bytes(*b"DXT3")),
        (28, 40),
        (16, 0),
    ] {
        let mut m = d.clone();
        m[at..at + 4].copy_from_slice(&v.to_le_bytes());
        assert!(opaque_dxt5_to_dxt1(&m).is_none(), "field {at} = {v:#x}");
    }
    for n in 0..small.len() {
        assert!(opaque_dxt5_to_dxt1(&small[..n]).is_none());
    }
    for n in 0..d.len() {
        assert!(opaque_dxt5_to_dxt1(&d[..n]).is_none());
    }
}

/// Every pair of 8-bit alpha endpoints with every index: the opacity test agrees with a decoder.
#[test]
fn opacity_test_agrees_with_decoding() {
    for a0 in 0..=255u8 {
        for a1 in 0..=255u8 {
            for code in 0..8u8 {
                let mut b = [0u8; 16];
                (b[0], b[1]) = (a0, a1);
                set_alpha_indices(&mut b, [code; 16]);
                let opaque = decode_dxt5(&b, 4, 4)[3] == 255;
                assert_eq!(dxt5_block_opaque(&b), opaque, "a0 {a0} a1 {a1} code {code}");
            }
        }
    }
}

/// Every 5:6:5 endpoint order, with every colour index, through both decoders.
#[test]
fn colour_blocks_decode_the_same_in_both_modes() {
    let mut b = [0u8; 16];
    b[0] = 255;
    for (k, idx) in [0x0000_0000u32, 0x5555_5555, 0xAAAA_AAAA, 0xFFFF_FFFF, 0xE4E4_1B1B].into_iter().enumerate() {
        for i in 0..20_000usize {
            let r = pseudo(i * 5 + k);
            let (c0, c1) = if i % 7 == 0 { (r as u16, r as u16) } else { (r as u16, (r >> 16) as u16) };
            b[8..10].copy_from_slice(&c0.to_le_bytes());
            b[10..12].copy_from_slice(&c1.to_le_bytes());
            b[12..16].copy_from_slice(&idx.to_le_bytes());
            assert_eq!(
                decode_dxt5(&b, 4, 4),
                decode_dxt1(&dxt5_to_dxt1_block(&b), 4, 4),
                "{c0:04x} {c1:04x} {idx:08x}"
            );
        }
    }
}

/// An opaque DXT5 with mips over a stock DXT5 without: rewritten first, it still fits in place.
#[test]
fn rewritten_texture_still_loses_the_mips_its_stock_file_lacks() {
    let m = opaque_tex(16, 16, true);
    let small = opaque_dxt5_to_dxt1(&m).unwrap();
    let s = tex(16, 16, TEX_FMT_DXT5, 0, false, 256);
    let out = lossless_shrink_for_slot(&small, &s).unwrap();
    assert_eq!((out.len(), out[9], out[11]), (12 + 128, TEX_FMT_DXT1, 0));
    assert_eq!(decode_levels(&out)[0], decode_levels(&m)[0]);
    let (md, sd) = (tex_to_dds(&small).unwrap(), stock_dds(16, 16, TEX_FMT_DXT5));
    assert_eq!(decode_levels(&lossless_shrink_for_slot(&md, &sd).unwrap()), vec![decode_levels(&m)[0].clone()]);
}

fn bgra8(w: u16, h: u16, mips: bool, px: impl Fn(usize, usize) -> [u8; 4]) -> Vec<u8> {
    let mut t = tex(w, h, TEX_FMT_BGRA8, 0, mips, 0);
    let (mut lw, mut lh, mut levels) = (w as usize, h as usize, Vec::new());
    loop {
        levels
            .push((0..lh).flat_map(|y| (0..lw).map(move |x| (x, y))).flat_map(|(x, y)| px(x, y)).collect::<Vec<u8>>());
        if !mips || (lw, lh) == (1, 1) {
            break;
        }
        (lw, lh) = ((lw / 2).max(1), (lh / 2).max(1));
    }
    levels.iter().rev().for_each(|l| t.extend_from_slice(l));
    t
}

/// With mip levels, a reduced texture is exactly the levels the file already had, in every format.
#[test]
fn reducing_a_texture_with_mips_keeps_its_smaller_levels() {
    for fmt in [TEX_FMT_DXT1, TEX_FMT_DXT5, TEX_FMT_BC7, TEX_FMT_BC5, TEX_FMT_BGRA8] {
        let t: Vec<u8> = {
            let mut t = tex(64, 32, fmt, 0, true, 0);
            t.extend((0..chain(64, 32, fmt, true)).map(|i| pseudo(i) as u8));
            t
        };
        for n in 1..=2u32 {
            let r = reduce_texture(&t, n).unwrap();
            assert_eq!(texture_size(&r), Some((64 >> n, 32 >> n)));
            assert_eq!(r[12..], t[12..12 + chain(64 >> n, 32 >> n, fmt, true)], "format {fmt}");
            assert_eq!((r[9], r[11] & 1), (fmt, 1));
        }
        // 64x32 / 16 = 4x2: not whole blocks, so formats without an encoder stop here.
        assert_eq!(reduce_texture(&t, 4).is_some(), !matches!(fmt, TEX_FMT_BC7 | TEX_FMT_BC5));
        if let Ok(dds) = tex_to_dds(&t) {
            let r = reduce_texture(&dds, 1).unwrap();
            assert_eq!(r, tex_to_dds(&reduce_texture(&t, 1).unwrap()).unwrap(), "format {fmt}");
        }
    }
}

/// Without mip levels the picture is resampled: flat colours stay exact, edges stay whole blocks,
/// and every output is a valid file, smaller at each step, the same at each run.
#[test]
fn reducing_a_texture_without_mips_resamples_it() {
    let px = |x: usize, y: usize| if (x / 32 + y / 32) % 2 == 0 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
    let t = bgra8(256, 128, false, px);
    let half = reduce_texture(&t, 1).unwrap();
    assert_eq!(half, bgra8(128, 64, false, |x, y| px(x * 2, y * 2)));
    // 1218x716 and 77x33 have no whole-block half: the nearest one is used.
    for (w, h, to) in [(1218u16, 716u16, (608, 360)), (77, 33, (40, 16)), (4, 512, (4, 256))] {
        for fmt in [TEX_FMT_DXT1, TEX_FMT_DXT5, TEX_FMT_BGRA8] {
            for mips in [false, true] {
                let mut t = tex(w, h, fmt, 0, mips, 0);
                t.extend((0..chain(w as u32, h as u32, fmt, mips)).map(|i| pseudo(i) as u8));
                let r = reduce_texture(&t, 1).unwrap();
                assert_eq!(
                    (texture_size(&r), r == reduce_texture(&t, 1).unwrap()),
                    (Some(to), true),
                    "{w}x{h} format {fmt}"
                );
                assert_eq!(r.len(), 12 + chain(to.0, to.1, fmt, mips));
                let smaller = reduce_texture(&t, 2).unwrap();
                assert!(smaller.len() < r.len() && tex_or_dds_to_png(&smaller).is_ok());
            }
        }
    }
}

/// A block-compressed texture whose edges are no multiples of 4 gets the next smaller edges that are, with
/// all its mip levels and about the same picture. Nothing else changes.
#[test]
fn a_texture_that_is_not_made_of_whole_blocks_gets_whole_ones() {
    for (w, h, to) in [(305u16, 560u16, (304, 560)), (31, 18, (28, 16)), (7, 4, (4, 4))] {
        for mips in [false, true] {
            let tex = opaque_tex(w, h, mips);
            for t in [tex_to_dds(&tex).unwrap(), tex] {
                let r = whole_blocks(&t).unwrap_or_else(|| panic!("{w}x{h}"));
                assert_eq!(texture_size(&r), Some(to), "a valid file");
                assert!(decode_levels(&r)[0].chunks_exact(4).all(|p| p[3] == 255));
                assert!(whole_blocks(&r).is_none(), "done once");
            }
        }
    }
    let flat = [0x1f, 0, 0x1f, 0, 0, 0, 0, 0];
    let mut blue = tex(30, 30, TEX_FMT_DXT1, 0, false, 0);
    blue.extend(flat.repeat(64));
    let mut smaller = tex(28, 28, TEX_FMT_DXT1, 0, false, 0);
    smaller.extend(flat.repeat(49));
    assert_eq!(decode_levels(&whole_blocks(&blue).unwrap()), decode_levels(&smaller));
    let kept = [opaque_tex(64, 32, true), opaque_tex(3, 8, false), bgra8(30, 30, false, |_, _| [9; 4])];
    assert!(kept.iter().all(|t| whole_blocks(t).is_none()));
}

/// The blocks written for a resampled picture decode close to its average, transparency included.
#[test]
fn resampled_blocks_stay_close_to_the_picture() {
    let smooth = |x: usize, y: usize| {
        [(x * 2) as u8, (y * 2) as u8, 255 - (x + y) as u8, if x < 64 { 255 } else { (y * 2) as u8 }]
    };
    let picture = bgra8(128, 128, false, smooth);
    let mut dxt5 = tex(128, 128, TEX_FMT_DXT5, 0, false, 0);
    let blocks: Vec<[[u8; 4]; 16]> =
        (0..32 * 32).map(|b| std::array::from_fn(|i| smooth(b % 32 * 4 + i % 4, b / 32 * 4 + i / 4))).collect();
    dxt5.extend(blocks.iter().flat_map(|b| [encode_dxt5_alpha(b), encode_colour(b, false)].concat()));
    let want = &reduce_texture(&picture, 1).unwrap()[12..];
    let got = decode_levels(&reduce_texture(&dxt5, 1).unwrap()).remove(0);
    let off = got.iter().zip(want).map(|(a, b)| (*a as i32 - *b as i32).unsigned_abs()).max().unwrap();
    assert!(off <= 14, "{off}");

    // A DXT1 with transparent pixels keeps them transparent, and the opaque ones opaque.
    let mut punched = tex(64, 64, TEX_FMT_DXT1, 0, false, 0);
    let block = |hole: bool| if hole { [0, 0, 0, 0, 255, 255, 255, 255] } else { [0x1f, 0, 0x1f, 0, 0, 0, 0, 0] };
    punched.extend((0..16 * 16).flat_map(|b| block(b % 16 < 7)));
    let r = decode_levels(&reduce_texture(&punched, 1).unwrap()).remove(0);
    assert!(r.chunks_exact(4).enumerate().all(|(i, p)| if i % 32 < 14 { p[3] == 0 } else { p == [255, 0, 0, 255] }));

    // Colour under a fully transparent area (the alpha may be a mask) survives.
    let masked = bgra8(64, 64, false, |_, _| [10, 200, 30, 0]);
    assert!(reduce_texture(&masked, 1).unwrap()[12..].chunks_exact(4).all(|p| p == [10, 200, 30, 0]));
}

#[test]
fn malformed_textures_are_never_reduced() {
    for fmt in [TEX_FMT_DXT1, TEX_FMT_DXT5, TEX_FMT_BC7, TEX_FMT_BGRA8, 23, 0, 255] {
        for (w, h) in [(64u16, 64u16), (0, 64), (65535, 65535), (1, 1), (4, 4)] {
            for (res, mips, len) in [(0u8, true, 100), (3, false, 4096), (0, false, 0), (0, true, 5000)] {
                let t = tex(w, h, fmt, res, mips, len);
                assert!((0..=40).all(|n| reduce_texture(&t, n).is_none()), "{fmt} {w}x{h}");
            }
        }
    }
    let good = opaque_tex(64, 64, true);
    let dds = tex_to_dds(&good).unwrap();
    assert!(reduce_texture(&good, 1).is_some() && reduce_texture(&dds, 1).is_some());
    assert!((0..good.len()).all(|n| reduce_texture(&good[..n], 1).is_none()));
    assert!((0..dds.len()).all(|n| reduce_texture(&dds[..n], 1).is_none()));
    // Every header byte of a DDS set to anything: no panic, and whatever comes out is a texture.
    for at in 0..128 {
        for v in [0u8, 1, 0x7F, 0xFF] {
            let mut d = dds.clone();
            d[at] = v;
            for n in 1..5 {
                assert!(
                    reduce_texture(&d, n).is_none_or(|r| r.len() < d.len() && texture_size(&r).is_some()),
                    "byte {at} = {v}"
                );
            }
        }
    }
    let mut cube = dds.clone();
    cube[113] |= 0x02;
    assert!(reduce_texture(&cube, 1).is_none());
}

/// An uncompressed texture gets the format its alpha asks for, at the same size and with the same
/// levels, in TEX and in every channel order a DDS may have, and decodes close to the original.
#[test]
fn compressing_keeps_size_levels_and_picture() {
    // Smooth, and not symmetric in its channels: a swapped channel is far off.
    let picture = |opaque: bool| {
        move |x: usize, y: usize| {
            [(x * 2) as u8, (y * 2) as u8, 220 - x as u8, if opaque { 255 } else { (x + y) as u8 }]
        }
    };
    let close = |got: &[Vec<u8>], want: &[Vec<u8>], what: &str| {
        assert_eq!(got.len(), want.len(), "{what}");
        for (l, (a, b)) in got.iter().zip(want).enumerate() {
            assert_eq!(a.len(), b.len(), "{what} level {l}");
            // Levels of a few pixels hold the whole gradient in one block: only the large ones compare.
            let off = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(a.len() < 64 * 64 || off <= 12, "{what} level {l}: {off}");
        }
    };
    // Level k of `bgra8` is the picture's top left corner at full resolution.
    let raw = |opaque: bool, w: usize, h: usize, mips: bool| -> Vec<Vec<u8>> {
        let levels = if mips { (w.max(h) as f64).log2() as usize + 1 } else { 1 };
        (0..levels)
            .map(|k| {
                let (lw, lh) = ((w >> k).max(1), (h >> k).max(1));
                (0..lh).flat_map(|y| (0..lw).flat_map(move |x| picture(opaque)(x, y))).collect()
            })
            .collect()
    };
    for (w, h, mips) in [(64u16, 64u16, true), (64, 32, true), (60, 36, false)] {
        for opaque in [true, false] {
            let what = format!("{w}x{h} mips={mips} opaque={opaque}");
            let t = bgra8(w, h, mips, picture(opaque));
            let fmt = if opaque { TEX_FMT_DXT1 } else { TEX_FMT_DXT5 };
            assert!(is_uncompressed(&t));
            let c = compress_texture(&t).unwrap();
            assert_eq!((c[9], texture_size(&c)), (fmt, texture_size(&t)), "{what}");
            assert_eq!(c.len(), 12 + chain(w as u32, h as u32, fmt, mips), "{what}");
            let want = raw(opaque, w as usize, h as usize, mips);
            close(&decode_levels(&c), &want, &what);
            assert!(!is_uncompressed(&c) && compress_texture(&c).is_none(), "{what}: compressed twice");
            // The same file as DDS gives the same blocks.
            let d = compress_texture(&tex_to_dds(&t).unwrap()).unwrap();
            assert!(back_to_tex(&d) == c && d == tex_to_dds(&c).unwrap(), "{what}: DDS");
        }
    }
    // Red first, and a fourth byte that is no alpha.
    let px: Vec<[u8; 4]> = (0..32 * 32).map(|i| picture(false)(i % 32, i / 32)).collect();
    let rgba: Vec<u8> = px.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
    let d = dds_rgb(32, 32, 32, [0xFF, 0xFF00, 0xFF_0000, 0xFF00_0000], 0x41, &rgba);
    close(&decode_levels(&compress_texture(&d).unwrap()), &raw(false, 32, 32, false), "RGBA");
    let d = dds_rgb(32, 32, 32, [0xFF_0000, 0xFF00, 0xFF, 0], 0x40, &px.concat());
    let c = compress_texture(&d).unwrap();
    assert_eq!(&c[84..88], b"DXT1");
    close(&decode_levels(&c), &raw(true, 32, 32, false), "BGRX");
}

#[test]
fn only_whole_uncompressed_textures_are_compressed() {
    let good = bgra8(64, 64, true, |x, y| [x as u8, y as u8, 7, 255]);
    let dds = tex_to_dds(&good).unwrap();
    for t in [&good, &dds] {
        assert!(compress_texture(t).is_some());
        assert!((0..t.len()).all(|n| compress_texture(&t[..n]).is_none()));
    }
    // The game's block formats need edges that are multiples of 4.
    assert!(compress_texture(&bgra8(62, 64, false, |_, _| [1; 4])).is_none());
    // 24-bit pixels, block formats, other files.
    let rgb = dds_rgb(16, 16, 24, [0xFF_0000, 0xFF00, 0xFF, 0], 0x40, &[9; 16 * 16 * 3]);
    for other in [
        &rgb[..],
        &opaque_tex(64, 64, true),
        &tex_to_dds(&opaque_tex(64, 64, true)).unwrap(),
        b"",
        b"TEX\0",
        b"DDS ",
        &[7; 5000],
    ] {
        assert!(compress_texture(other).is_none());
    }
    for at in 0..128 {
        for v in [0u8, 1, 0x7F, 0xFF] {
            let mut d = dds.clone();
            d[at] = v;
            assert!(
                compress_texture(&d).is_none_or(|r| r.len() < d.len() && texture_size(&r).is_some()),
                "byte {at} = {v}"
            );
        }
    }
}

/// The masks of an uncompressed DDS say which byte is red.
#[test]
fn uncompressed_dds_channels_follow_the_masks() {
    let px = [10, 20, 30, 40, 50, 60, 70, 80];
    let bgra = dds_rgb(2, 1, 32, [0xFF_0000, 0xFF00, 0xFF, 0xFF00_0000], 0x41, &px);
    let rgba = dds_rgb(2, 1, 32, [0xFF, 0xFF00, 0xFF_0000, 0xFF00_0000], 0x41, &px);
    assert_eq!(decode_top_level(&bgra).unwrap().2, px);
    assert_eq!(decode_top_level(&rgba).unwrap().2, [30, 20, 10, 40, 70, 60, 50, 80]);
    let packed = dds_rgb(2, 1, 24, [0xFF_0000, 0xFF00, 0xFF, 0], 0x40, &px);
    assert!(decode_top_level(&packed).unwrap_err().to_string().contains("24 bits"));
}

/// What half the size cannot show: nothing of a flat picture or of one drawn in squares of two pixels, all
/// of one drawn in single pixels. The same whatever format it is in.
#[test]
fn the_detail_lost_by_halving_is_that_of_single_pixels() {
    let squares =
        |edge: usize| move |x: usize, y: usize| if (x / edge + y / edge) % 2 == 0 { [255; 4] } else { [0, 0, 0, 255] };
    let lost = |px: &dyn Fn(usize, usize) -> [u8; 4]| {
        let picture = bgra8(64, 32, false, px);
        let lost = detail_lost_by_halving(&picture).unwrap();
        assert_eq!(detail_lost_by_halving(&tex_to_dds(&picture).unwrap()), Some(lost));
        lost
    };
    assert_eq!((lost(&|_, _| [9, 9, 9, 9]), lost(&squares(2))), (0, 0));
    // 127.5 squared in three of the four channels.
    assert_eq!(lost(&squares(1)), 3 * 65025 * 16);
    let half = lost(&|x, y| if x < 32 { squares(1)(x, y) } else { [255; 4] });
    assert_eq!(half, lost(&squares(1)) / 2);
    let mut bc7 = tex(64, 64, TEX_FMT_BC7, 0, false, 0);
    bc7.resize(12 + chain(64, 64, TEX_FMT_BC7, false), 0);
    assert_eq!(detail_lost_by_halving(&bc7), None);
}

/// Before halving a DXT texture's resolution to meet a compressed slot budget, `downscale_for_slot`
/// tries gentle full-resolution block simplification so icons stay sharp at stock dimensions.
#[test]
fn downscale_for_slot_simplifies_full_res_dxt_before_halving() {
    // High-detail 64x64 opaque DXT5 (with mips) over a 64x64 DXT1 stock texture without mips.
    let mut rgba = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64usize {
        for x in 0..64usize {
            let n = pseudo(y * 64 + x);
            rgba.extend_from_slice(&[
                ((x * 4 + (n & 31) as usize) & 255) as u8,
                ((y * 4 + ((n >> 8) & 31) as usize) & 255) as u8,
                (((x ^ y) * 4 + ((n >> 16) & 31) as usize) & 255) as u8,
                255,
            ]);
        }
    }
    let mut blocks = Vec::with_capacity(256 * 16);
    for by in 0..16 {
        for bx in 0..16 {
            let mut blk = [[0u8; 4]; 16];
            for py in 0..4 {
                for px in 0..4 {
                    let i = ((by * 4 + py) * 64 + (bx * 4 + px)) * 4;
                    blk[py * 4 + px] = [rgba[i], rgba[i + 1], rgba[i + 2], 255];
                }
            }
            blocks.extend_from_slice(&encode_dxt5_alpha(&blk));
            blocks.extend_from_slice(&encode_colour(&blk, false));
        }
    }
    let mod_dds = dds_with(64, 64, TEX_FMT_DXT5, false, &blocks);
    let stock = stock_dds(64, 64, TEX_FMT_DXT1);

    // Measure the raw full-res DXT1 zstd size, then demand a tighter budget that only simplified
    // full-res blocks can meet.
    let raw_full = downscale_for_slot(&mod_dds, &stock, Some).unwrap();
    let raw_zstd = zstd::bulk::compress(&raw_full, 19).unwrap().len();
    let tight_budget = raw_zstd * 72 / 100;
    let out = downscale_for_slot(&mod_dds, &stock, |cand| {
        let c = zstd::bulk::compress(&cand, 19).ok()?;
        (c.len() <= tight_budget).then_some(cand)
    })
    .expect("fits via full-res simplification");
    assert_eq!(texture_size(&out), Some((64, 64)), "kept full 64x64 resolution instead of halving");
    assert!(zstd::bulk::compress(&out, 19).unwrap().len() <= tight_budget);
    assert!(tex_or_dds_to_png(&out).is_ok());
}

/// A DXT5 texture of 4 x 4 blocks, each `px`.
fn dxt5_of(px: [[u8; 4]; 16]) -> Vec<u8> {
    let mut t = tex(16, 16, TEX_FMT_DXT5, 0, false, 0);
    for _ in 0..16 {
        t.extend_from_slice(&encode_dxt5_alpha(&px));
        t.extend_from_slice(&encode_colour_fast(&px));
    }
    t
}

/// The first 4 x 4 pixels (BGRA) of what [`downscale_for_slot`] tries at the size of `data`, before it halves.
fn full_size_tries(data: &[u8]) -> Vec<[[u8; 4]; 16]> {
    let mut tries = Vec::new();
    downscale_for_slot(data, data, |cand| {
        if texture_size(&cand) == Some((16, 16)) {
            let (_, _, bgra) = decode_top_level(&cand).unwrap();
            tries.push(std::array::from_fn(|i| {
                let at = (i / 4 * 16 + i % 4) * 4;
                bgra[at..at + 4].try_into().unwrap()
            }));
        }
        None::<()>
    });
    tries
}

/// The edge of an icon stays an edge in the simplified forms: clear and opaque pixels never meet halfway.
#[test]
fn simplified_textures_keep_their_transparent_edges() {
    let block = |alpha: [u8; 16]| dxt5_of(alpha.map(|a| [90, 90, 90, a]));
    let alphas = |px: &[[u8; 4]; 16]| px.map(|p| p[3]);
    let edge = [0, 0, 0, 0, 0, 0, 0, 0, 128, 255, 255, 255, 255, 255, 255, 255];
    let tries = full_size_tries(&block(edge));
    assert_eq!(tries.len(), 5, "as it is, then four passes");
    for px in &tries {
        let a = alphas(px);
        assert!(a[..8].iter().all(|&a| a == 0) && a[9..].iter().all(|&a| a == 255), "{a:?}");
    }
    // Nearly clear, nearly opaque and in between: one value, which is clear or opaque when some pixel is.
    let two = |a: u8, b: u8| std::array::from_fn(|i| if i % 2 == 0 { a } else { b });
    for (a, b, want) in [(0, 20, 0..=0), (235, 255, 255..=255), (100, 116, 100..=116)] {
        let last = alphas(full_size_tries(&block(two(a, b))).last().unwrap());
        assert!(last.iter().all(|v| *v == last[0] && want.contains(v)), "{a} {b}: {last:?}");
    }
}

/// White, black and grey keep their shade in the simplified forms, and a smooth picture does not get darker.
#[test]
fn simplified_textures_keep_their_brightness() {
    for shade in [0u8, 255] {
        for px in full_size_tries(&dxt5_of([[shade, shade, shade, 255]; 16])) {
            assert_eq!(px, [[shade, shade, shade, 255]; 16]);
        }
    }
    let mean = |px: &[[u8; 4]; 16]| px.iter().flat_map(|p| &p[..3]).map(|&v| v as i32).sum::<i32>();
    let mut shift = [0i32; 5];
    let shades = 230u8;
    for s in 0..shades {
        let px = std::array::from_fn(|i| [s + i as u8, s + (i / 4 * 6) as u8, s + 12, 255]);
        let tries = full_size_tries(&dxt5_of(px));
        shift.iter_mut().zip(&tries).for_each(|(sum, t)| *sum += mean(t) - mean(&px));
    }
    let shift = shift.map(|s| s as f32 / (48.0 * shades as f32));
    assert!(shift.iter().all(|s| s.abs() < 1.5), "{shift:?}");
}
