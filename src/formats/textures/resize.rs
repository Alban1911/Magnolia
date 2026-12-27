//! A texture resized to the stock texture it replaces, in the stock format: the last resort for one
//! that is too big for its slot and cannot go anywhere else.

use super::dds::{at, put32, DDPF_FOURCC, DDPF_RGB, DDSCAPS2_NOT_2D};
use super::decode::{decode_top_level, dxt5_alphas, MAX_DECODED_EDGE};
use super::encode::{encode_colour_fast, encode_dxt5_alpha};
use super::*;

/// Area average of `(sw, sh)` BGRA pixels at `(dw, dh)`. Colours count by their alpha: no dark fringe
/// around the transparent edges of an icon.
fn resize_bgra(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    // Halving, in integers.
    if sw == dw * 2 && sh == dh * 2 {
        let mut dst = vec![0u8; dw * dh * 4];
        let stride = sw * 4;
        for dy in 0..dh {
            let row0 = &src[(dy * 2) * stride..(dy * 2 + 1) * stride];
            let row1 = &src[(dy * 2 + 1) * stride..(dy * 2 + 2) * stride];
            let drow = &mut dst[dy * dw * 4..(dy + 1) * dw * 4];
            for dx in 0..dw {
                let o0 = dx * 8;
                let o1 = o0 + 4;
                let p = [&row0[o0..o0 + 4], &row0[o1..o1 + 4], &row1[o0..o0 + 4], &row1[o1..o1 + 4]];
                let (mut sb, mut sg, mut sr, mut sa) = (0u32, 0u32, 0u32, 0u32);
                for px in p {
                    let a = px[3] as u32;
                    sb += px[0] as u32 * a;
                    sg += px[1] as u32 * a;
                    sr += px[2] as u32 * a;
                    sa += a;
                }
                let out = dx * 4;
                drow[out + 3] = ((sa + 2) / 4) as u8;
                if sa > 0 {
                    let half = sa / 2;
                    drow[out] = ((sb + half) / sa) as u8;
                    drow[out + 1] = ((sg + half) / sa) as u8;
                    drow[out + 2] = ((sr + half) / sa) as u8;
                }
            }
        }
        return dst;
    }
    let mut dst = vec![0u8; dw * dh * 4];
    let sx_scale = sw as f32 / dw as f32;
    let sy_scale = sh as f32 / dh as f32;
    let sw_f = sw as f32;
    let sh_f = sh as f32;
    for dy in 0..dh {
        let fy0 = dy as f32 * sy_scale;
        let fy1 = ((dy + 1) as f32 * sy_scale).min(sh_f);
        let y0 = (fy0.floor() as usize).min(sh - 1);
        let y1 = ((fy1.ceil() as usize).max(y0 + 1)).min(sh);
        let drow = &mut dst[dy * dw * 4..(dy + 1) * dw * 4];
        for dx in 0..dw {
            let fx0 = dx as f32 * sx_scale;
            let fx1 = ((dx + 1) as f32 * sx_scale).min(sw_f);
            let x0 = (fx0.floor() as usize).min(sw - 1);
            let x1 = ((fx1.ceil() as usize).max(x0 + 1)).min(sw);

            let (mut sb, mut sg, mut sr, mut sa, mut wsum, mut asum) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
            for sy in y0..y1 {
                let wy = (fy1.min((sy + 1) as f32) - fy0.max(sy as f32)).max(0.0);
                let srow = &src[sy * sw * 4..(sy + 1) * sw * 4];
                for sx in x0..x1 {
                    let wx = (fx1.min((sx + 1) as f32) - fx0.max(sx as f32)).max(0.0);
                    let w = wx * wy;
                    let off = sx * 4;
                    let a = srow[off + 3] as f32;
                    let wa = w * a;
                    sb += srow[off] as f32 * wa;
                    sg += srow[off + 1] as f32 * wa;
                    sr += srow[off + 2] as f32 * wa;
                    sa += wa;
                    asum += wa;
                    wsum += w;
                }
            }
            let out = dx * 4;
            if wsum > 0.0 {
                drow[out + 3] = (sa / wsum).round().clamp(0.0, 255.0) as u8;
                if asum > 1e-3 {
                    let inv = 1.0 / asum;
                    drow[out] = (sb * inv).round().clamp(0.0, 255.0) as u8;
                    drow[out + 1] = (sg * inv).round().clamp(0.0, 255.0) as u8;
                    drow[out + 2] = (sr * inv).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    dst
}

/// Pixels of the 4x4 block at `(bx, by)`; past the edges the last pixel repeats.
fn sample_block(bgra: &[u8], w: usize, h: usize, bx: usize, by: usize) -> [[u8; 4]; 16] {
    let mut blk = [[0u8; 4]; 16];
    for py in 0..4 {
        let y = (by * 4 + py).min(h - 1);
        for px in 0..4 {
            let x = (bx * 4 + px).min(w - 1);
            let off = (y * w + x) * 4;
            blk[py * 4 + px].copy_from_slice(&bgra[off..off + 4]);
        }
    }
    blk
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetFmt {
    Dxt1,
    Dxt5,
    Bgra8,
}

/// What the resized texture copies from the stock one.
struct Target {
    w: usize,
    h: usize,
    fmt: TargetFmt,
    has_mips: bool,
}

/// `None` for a stock texture nothing can be encoded for.
fn target(stock: &[u8]) -> Option<Target> {
    if stock.starts_with(TEX_MAGIC) {
        let info = tex_info(stock).ok()?;
        let fmt = match info.fmt {
            TEX_FMT_DXT1 => TargetFmt::Dxt1,
            TEX_FMT_DXT5 => TargetFmt::Dxt5,
            TEX_FMT_BGRA8 => TargetFmt::Bgra8,
            _ => return None,
        };
        let plain = stock[10] == TEX_RES_2D;
        return plain.then_some(Target { w: info.w as usize, h: info.h as usize, fmt, has_mips: info.has_mips });
    }
    if stock.len() < at::DATA || !stock.starts_with(DDS_MAGIC) {
        return None;
    }
    let (w, h) = (u32_at(stock, at::WIDTH) as usize, u32_at(stock, at::HEIGHT) as usize);
    if w == 0 || h == 0 || w > MAX_DECODED_EDGE || h > MAX_DECODED_EDGE {
        return None;
    }
    if u32_at(stock, at::CAPS2) & DDSCAPS2_NOT_2D != 0 {
        return None;
    }
    let pf_flags = u32_at(stock, at::PF_FLAGS);
    let fmt = if pf_flags & DDPF_FOURCC != 0 {
        match &stock[at::FOURCC..at::FOURCC + 4] {
            b"DXT1" => TargetFmt::Dxt1,
            b"DXT5" => TargetFmt::Dxt5,
            _ => return None,
        }
    } else if pf_flags & DDPF_RGB != 0 && u32_at(stock, at::BIT_COUNT) == 32 {
        TargetFmt::Bgra8
    } else {
        return None;
    };
    Some(Target { w, h, fmt, has_mips: u32_at(stock, at::MIP_COUNT) > 1 })
}

/// Whether [`decode_top_level`] reads `data` as what it is: a plain 2D TEX, or a DDS with a FourCC or
/// 32-bit RGB pixels.
fn is_resizable(data: &[u8]) -> bool {
    if data.starts_with(TEX_MAGIC) {
        return data.get(10) == Some(&TEX_RES_2D);
    }
    data.len() >= at::DATA && {
        let pf_flags = u32_at(data, at::PF_FLAGS);
        pf_flags & DDPF_FOURCC != 0 || (pf_flags & DDPF_RGB != 0 && u32_at(data, at::BIT_COUNT) == 32)
    }
}

fn encode_level(bgra: &[u8], w: usize, h: usize, fmt: TargetFmt) -> Vec<u8> {
    if fmt == TargetFmt::Bgra8 {
        return bgra.to_vec();
    }
    let mut out = Vec::with_capacity(w.div_ceil(4) * h.div_ceil(4) * if fmt == TargetFmt::Dxt5 { 16 } else { 8 });
    for by in 0..h.div_ceil(4) {
        for bx in 0..w.div_ceil(4) {
            let blk = sample_block(bgra, w, h, bx, by);
            if fmt == TargetFmt::Dxt5 {
                out.extend_from_slice(&encode_dxt5_alpha(&blk));
            }
            out.extend_from_slice(&encode_colour_fast(&blk));
        }
    }
    out
}

/// The level `top` (`w` x `h` BGRA pixels) and, when asked, the ones below it down to 1x1, encoded,
/// largest first.
fn encode_levels(top: &[u8], w: usize, h: usize, fmt: TargetFmt, has_mips: bool) -> Vec<Vec<u8>> {
    let mut levels = vec![encode_level(top, w, h, fmt)];
    if !has_mips {
        return levels;
    }
    let mut cur = top.to_vec();
    let (mut cw, mut ch) = (w, h);
    while (cw, ch) != (1, 1) {
        let (nw, nh) = ((cw / 2).max(1), (ch / 2).max(1));
        cur = resize_bgra(&cur, cw, ch, nw, nh);
        (cw, ch) = (nw, nh);
        levels.push(encode_level(&cur, cw, ch, fmt));
    }
    levels
}

/// A texture with the header of `stock` at `w` x `h`, holding the picture `top` (BGRA).
fn build(stock: &[u8], w: usize, h: usize, target: &Target, top: &[u8]) -> Vec<u8> {
    let levels = encode_levels(top, w, h, target.fmt, target.has_mips);
    let mut out;
    if stock.starts_with(TEX_MAGIC) {
        out = stock[..12].to_vec();
        out[4..6].copy_from_slice(&(w as u16).to_le_bytes());
        out[6..8].copy_from_slice(&(h as u16).to_le_bytes());
        levels.iter().rev().for_each(|l| out.extend_from_slice(l));
    } else {
        out = stock[..at::DATA].to_vec();
        put32(&mut out, at::HEIGHT, h as u32);
        put32(&mut out, at::WIDTH, w as u32);
        let pitch = if target.fmt == TargetFmt::Bgra8 { w * 4 } else { levels[0].len() };
        put32(&mut out, at::PITCH, pitch as u32);
        put32(&mut out, at::MIP_COUNT, levels.len() as u32);
        levels.iter().for_each(|l| out.extend_from_slice(l));
    }
    out
}

/// How much detail one pass of [`simplify`] gives up so that a texture compresses better at the same size.
struct Pass {
    /// A block whose colours (or alphas) are at most this far apart, of 255, becomes a single one.
    flat: u8,
    /// How many low bits of the end points of a colour block go.
    dropped_bits: u32,
    /// A block whose colours are at most this far apart keeps only its two end points (0: none does).
    two_colours: u8,
}

/// The passes, from the least visible one.
const PASSES: [Pass; 4] = [
    Pass { flat: 0, dropped_bits: 1, two_colours: 0 },
    Pass { flat: 24, dropped_bits: 1, two_colours: 0 },
    Pass { flat: 36, dropped_bits: 1, two_colours: 48 },
    Pass { flat: 48, dropped_bits: 2, two_colours: 64 },
];

/// The channel `v` of `bits` bits at the nearest of the values `bits - dropped` bits have: black stays black and
/// white stays white.
fn coarser(v: u32, bits: u32, dropped: u32) -> u32 {
    let (all, kept) = ((1 << bits) - 1, (1 << (bits - dropped)) - 1);
    let level = (v * kept + all / 2) / all;
    (level * all + kept / 2) / kept
}

/// The colour block `blk` in four-colour mode (`c0 >= c1`, as [`encode_colour_fast`] writes it) with less detail.
fn simplify_colour(blk: &mut [u8], pass: &Pass) {
    let end = |at: usize| u16::from_le_bytes([blk[at], blk[at + 1]]) as u32;
    let channels = |c: u32| [c >> 11, (c >> 5) & 63, c & 31];
    const BITS: [u32; 3] = [5, 6, 5];
    let (c0, c1) = (channels(end(0)), channels(end(2)));
    let mut idx = u32::from_le_bytes([blk[4], blk[5], blk[6], blk[7]]);
    let full = |c: u32, k: usize| c * 255 / ((1 << BITS[k]) - 1);
    let apart = (0..3).map(|k| full(c0[k], k).abs_diff(full(c1[k], k))).max().unwrap_or(0);
    let pack = |c: [u32; 3]| {
        let c: [u32; 3] = std::array::from_fn(|k| coarser(c[k], BITS[k], pass.dropped_bits));
        (c[0] << 11 | c[1] << 5 | c[2]) as u16
    };
    let (mut e0, mut e1) = (pack(c0), pack(c1));
    if apart <= pass.flat as u32 || e0 == e1 {
        // The mean of the 16 pixels. In thirds of the way from `c1` to `c0`: 3, 0, 2 and 1.
        let share: u32 = (0..16).map(|p| [3, 0, 2, 1][(idx >> (2 * p) & 3) as usize]).sum();
        let mean = pack(std::array::from_fn(|k| (c0[k] * share + c1[k] * (48 - share) + 24) / 48));
        (e0, e1, idx) = (mean, mean, 0);
    } else {
        if e0 < e1 {
            // The order of the end points chooses the mode.
            (e0, e1) = (e1, e0);
            idx ^= 0x5555_5555;
        }
        if apart <= pass.two_colours as u32 {
            // The colours between the end points (2 and 3) become the one they are closer to (0 and 1).
            idx &= 0x5555_5555;
        }
    }
    blk[..2].copy_from_slice(&e0.to_le_bytes());
    blk[2..4].copy_from_slice(&e1.to_le_bytes());
    blk[4..8].copy_from_slice(&idx.to_le_bytes());
}

/// The alpha block `blk` with a single value when those its pixels have are at most `flat` apart. Pixels that
/// are fully transparent or opaque stay so.
fn flatten_alpha(blk: &mut [u8], flat: u8) {
    let alphas = dxt5_alphas(blk[0], blk[1]);
    let bits = blk[2..8].iter().rev().fold(0u64, |v, &b| v << 8 | b as u64);
    let used = || (0..16).map(|p| alphas[(bits >> (3 * p) & 7) as usize]);
    let (min, max) = (used().min().unwrap_or(0), used().max().unwrap_or(0));
    if max - min > flat || (min == 0 && max == 255) {
        return;
    }
    let one = match (min, max) {
        (0, _) => 0,
        (_, 255) => 255,
        _ => min + (max - min) / 2,
    };
    blk.copy_from_slice(&[one, one, 0, 0, 0, 0, 0, 0]);
}

/// The DXT1 or DXT5 texture `built` (what [`build`] made for `stock`) after a pass.
fn simplify(built: &[u8], stock: &[u8], fmt: TargetFmt, pass: &Pass) -> Vec<u8> {
    let mut out = built.to_vec();
    let start = if stock.starts_with(TEX_MAGIC) { 12 } else { at::DATA };
    if fmt == TargetFmt::Dxt5 {
        for blk in out[start..].as_chunks_mut::<16>().0 {
            let (alpha, colour) = blk.split_at_mut(8);
            flatten_alpha(alpha, pass.flat);
            simplify_colour(colour, pass);
        }
    } else {
        out[start..].as_chunks_mut::<8>().0.iter_mut().for_each(|blk| simplify_colour(blk, pass));
    }
    out
}

/// `mod_data` (`TEX\0` or `DDS `) resized and encoded like `stock_data`: container, format, mip levels
/// and dimensions. Returns what `accept` makes of the first candidate it takes: the stock size
/// (trying gentle DXT block simplification before halving when only the compressed budget is tight),
/// then half of it, then a quarter.
pub fn downscale_for_slot<T>(
    mod_data: &[u8],
    stock_data: &[u8],
    mut accept: impl FnMut(Vec<u8>) -> Option<T>,
) -> Option<T> {
    if !is_resizable(mod_data) {
        return None;
    }
    let target = target(stock_data)?;
    let (mut w, mut h, mut picture) = decode_top_level(mod_data).ok()?;
    let (mut tw, mut th) = (target.w, target.h);
    for step in 0..3 {
        picture = resize_bgra(&picture, w, h, tw, th);
        (w, h) = (tw, th);
        let built = build(stock_data, w, h, &target, &picture);
        if let Some(ok) = accept(built.clone()) {
            return Some(ok);
        }
        if step == 0 && matches!(target.fmt, TargetFmt::Dxt1 | TargetFmt::Dxt5) {
            for pass in &PASSES {
                if let Some(ok) = accept(simplify(&built, stock_data, target.fmt, pass)) {
                    return Some(ok);
                }
            }
        }
        if tw <= 8 && th <= 8 {
            break;
        }
        tw = (tw / 2).max(4);
        th = (th / 2).max(4);
    }
    None
}
