//! Lossy reduction: a texture at half, a quarter, ... of its size, in its own container and format.
//!
//! A texture that carries mip levels loses its largest ones: what is left is what the author's own
//! file already holds. Otherwise the picture is resampled, one output block at a time, so a sheet of
//! hundreds of megabytes never has to be decoded in memory.
//!
//! The largest level always keeps edges that are multiples of 4 (the size of a block): the GPU
//! takes no other size for a block-compressed texture.

use super::dds::{at, plain_dds, put32, PlainDdsFmt, DDPF_FOURCC, DDSD_LINEARSIZE, DDSD_PITCH};
use super::decode::{decode_dxt1, decode_dxt3, decode_dxt5};
use super::encode::{encode_colour, encode_dxt5_alpha};
use super::*;
use rayon::prelude::*;
use std::borrow::Cow;

/// Pixel layouts [`reduce_texture`] can resample. Any other one can only lose mip levels.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pixels {
    Dxt1,
    Dxt3,
    Dxt5,
    /// 4 bytes per pixel, alpha (or the unused byte) at this position.
    Rgba {
        alpha: usize,
    },
}

/// What a reduction needs to know about a plain 2D texture.
struct Shape {
    w: u32,
    h: u32,
    block: Block,
    pixels: Option<Pixels>,
    /// `(offset, length)` of every level in the file, largest first.
    levels: Vec<(usize, usize)>,
    /// Whether the file declares mip levels (a TEX flag, a DDS mip count above 1).
    mips: bool,
}

fn shape(d: &[u8]) -> Option<Shape> {
    if d.starts_with(TEX_MAGIC) {
        let i = tex_info(d).ok()?;
        let sizes = i.level_sizes();
        if d[10] != TEX_RES_2D || d.len() != 12 + sizes.iter().sum::<usize>() {
            return None;
        }
        // Smallest level first in the file.
        let mut end = d.len();
        let levels = sizes
            .iter()
            .map(|&s| {
                end -= s;
                (end, s)
            })
            .collect();
        let pixels = match i.fmt {
            TEX_FMT_DXT1 => Some(Pixels::Dxt1),
            TEX_FMT_DXT5 => Some(Pixels::Dxt5),
            TEX_FMT_BGRA8 => Some(Pixels::Rgba { alpha: 3 }),
            _ => None,
        };
        return Some(Shape { w: i.w, h: i.h, block: i.block, pixels, levels, mips: i.has_mips });
    }
    let i = plain_dds(d)?;
    let pixels = match i.fmt {
        PlainDdsFmt::Dxt1 => Some(Pixels::Dxt1),
        PlainDdsFmt::Dxt3 => Some(Pixels::Dxt3),
        PlainDdsFmt::Dxt5 => Some(Pixels::Dxt5),
        PlainDdsFmt::Rgb32 { masks: [r, g, b, a], .. } => {
            // Whole bytes only; the byte no colour uses is the alpha (or unused) one.
            let bytes = [0xFFu32, 0xFF00, 0xFF_0000, 0xFF00_0000];
            let at = |m: u32| bytes.iter().position(|&b| b == m);
            let (r, g, b, a_at) = (at(r)?, at(g)?, at(b)?, at(a));
            let free = (0..4).find(|k| ![r, g, b].contains(k))?;
            let sound = r != g && g != b && r != b && (a == 0 || a_at == Some(free));
            sound.then_some(Pixels::Rgba { alpha: free })
        }
    };
    let mut off = at::DATA;
    let levels = i
        .sizes
        .iter()
        .map(|&s| {
            off += s;
            (off - s, s)
        })
        .collect();
    Some(Shape { w: i.w, h: i.h, block: i.fmt.block(), pixels, levels, mips: i.mip_raw > 1 })
}

/// `(width, height)` of a texture [`reduce_texture`] understands.
pub fn texture_size(data: &[u8]) -> Option<(u32, u32)> {
    shape(data).map(|s| (s.w, s.h))
}

/// Edge length after `halvings`, rounded to whole blocks.
fn reduced_edge(edge: u32, halvings: u32) -> u32 {
    let exact = edge >> halvings;
    if exact % 4 == 0 && exact << halvings == edge && exact > 0 {
        exact
    } else {
        ((edge as f64 / (1u64 << halvings) as f64 / 4.0).round() as u32).max(1) * 4
    }
}

/// `(width, height)` after dividing both edges by 2 to the power `halvings`.
pub fn reduced_size((w, h): (u32, u32), halvings: u32) -> (u32, u32) {
    (reduced_edge(w, halvings), reduced_edge(h, halvings))
}

/// `data` (`TEX\0` or plain `DDS `, 2D) with both edges divided by 2 to the power `halvings`, same
/// container, format and kind of mip chain. `None` when the file is not a texture this module
/// understands (malformed, truncated, a cubemap, volume or array, a DX10 header), when its format
/// can only lose mip levels and it has none to lose, or when nothing would get smaller.
pub fn reduce_texture(data: &[u8], halvings: u32) -> Option<Vec<u8>> {
    if halvings == 0 || halvings > 15 {
        return None;
    }
    let s = shape(data)?;
    resized(data, &s, reduced_size((s.w, s.h), halvings), halvings)
}

/// A block-compressed texture (`TEX\0` or plain `DDS `, 2D) whose edges are no multiples of 4, which the
/// GPU does not take and the game may crash on, at the next smaller size that is. `None` for any other file.
pub fn whole_blocks(data: &[u8]) -> Option<Vec<u8>> {
    let s = shape(data)?;
    let (w, h) = (s.w & !3, s.h & !3);
    if s.block.0 != 4 || (w, h) == (s.w, s.h) || w == 0 || h == 0 {
        return None;
    }
    resized(data, &s, (w, h), 0)
}

/// `data`, of shape `s`, at the size `(w, h)`: about its own size after `halvings`.
fn resized(data: &[u8], s: &Shape, (w, h): (u32, u32), halvings: u32) -> Option<Vec<u8>> {
    if w > s.w || h > s.h {
        return None;
    }
    let n = halvings as usize;
    let levels: Vec<Vec<u8>> = if n < s.levels.len() && (s.w >> halvings, s.h >> halvings) == (w, h) {
        s.levels[n..].iter().map(|&(off, len)| data[off..off + len].to_vec()).collect()
    } else {
        let pixels = s.pixels?;
        let count = match (s.mips, data.starts_with(TEX_MAGIC)) {
            (false, _) => 1,
            (true, true) => full_chain(w, h),
            // A partial DDS chain stays as deep as it can.
            (true, false) => (s.levels.len() - 1).clamp(1, full_chain(w, h)),
        };
        (0..count)
            .map(|i| {
                let to = ((w >> i).max(1), (h >> i).max(1));
                // The smallest level of the file that still has the detail this one needs.
                let from =
                    (0..s.levels.len()).rev().find(|&l| (s.w >> l).max(1) >= to.0 && (s.h >> l).max(1) >= to.1)?;
                let (off, len) = s.levels[from];
                let size = ((s.w >> from).max(1) as usize, (s.h >> from).max(1) as usize);
                Some(resample(&data[off..off + len], size, (to.0 as usize, to.1 as usize), pixels))
            })
            .collect::<Option<_>>()?
    };
    let mut out;
    if data.starts_with(TEX_MAGIC) {
        out = data[..12].to_vec();
        out[4..6].copy_from_slice(&(w as u16).to_le_bytes());
        out[6..8].copy_from_slice(&(h as u16).to_le_bytes());
        levels.iter().rev().for_each(|l| out.extend_from_slice(l));
    } else {
        out = data[..at::DATA].to_vec();
        put32(&mut out, at::HEIGHT, h);
        put32(&mut out, at::WIDTH, w);
        let pitch = if s.block.0 == 4 { levels[0].len() } else { w as usize * s.block.1 };
        put32(&mut out, at::PITCH, pitch as u32);
        if s.mips {
            put32(&mut out, at::MIP_COUNT, levels.len() as u32);
        }
        levels.iter().for_each(|l| out.extend_from_slice(l));
    }
    (out.len() < data.len()).then_some(out)
}

/// Whether the texture stores its pixels uncompressed (4 bytes each).
pub fn is_uncompressed(data: &[u8]) -> bool {
    shape(data).is_some_and(|s| matches!(s.pixels, Some(Pixels::Rgba { .. })))
}

/// An uncompressed texture (`TEX\0` or plain `DDS `, 2D) in the block-compressed format the game's own
/// textures use, at the same size and with the same mip levels: DXT1 when every pixel is opaque (an
/// eighth of the bytes), else DXT5 (a quarter). `None` for anything else, or when an edge is no
/// multiple of 4: the GPU takes no other size for a block-compressed texture.
pub fn compress_texture(data: &[u8]) -> Option<Vec<u8>> {
    let s = shape(data)?;
    let Some(Pixels::Rgba { alpha }) = s.pixels else { return None };
    if s.w % 4 != 0 || s.h % 4 != 0 {
        return None;
    }
    let tex = data.starts_with(TEX_MAGIC);
    // Byte positions of blue, green and red, and whether the fourth byte is an alpha.
    let (order, has_alpha) = if tex {
        ([0, 1, 2], true)
    } else {
        let PlainDdsFmt::Rgb32 { masks: [r, g, b, a], .. } = plain_dds(data)?.fmt else { return None };
        ([b, g, r].map(|m| m.trailing_zeros() as usize / 8), a != 0)
    };
    let end = s.levels.iter().map(|&(off, len)| off + len).max()?;
    let start = s.levels.iter().map(|&(off, _)| off).min()?;
    let opaque =
        !has_alpha || data[start..end].par_chunks(1 << 20).all(|run| run.chunks_exact(4).all(|p| p[alpha] == 255));
    let size = if opaque { 8 } else { 16 };
    let encode = |(i, &(off, len)): (usize, &(usize, usize))| {
        let (w, h) = ((s.w as usize >> i).max(1), (s.h as usize >> i).max(1));
        let px = &data[off..off + len];
        let mut out = vec![0u8; w.div_ceil(4) * h.div_ceil(4) * size];
        out.par_chunks_mut(w.div_ceil(4) * size).enumerate().for_each(|(by, row)| {
            for (bx, d) in row.chunks_exact_mut(size).enumerate() {
                // Levels smaller than a block repeat their last pixel.
                let blk: [[u8; 4]; 16] = std::array::from_fn(|k| {
                    let at = ((by * 4 + k / 4).min(h - 1) * w + (bx * 4 + k % 4).min(w - 1)) * 4;
                    let p = &px[at..at + 4];
                    [p[order[0]], p[order[1]], p[order[2]], if has_alpha { p[alpha] } else { 255 }]
                });
                if !opaque {
                    d[..8].copy_from_slice(&encode_dxt5_alpha(&blk));
                }
                d[size - 8..].copy_from_slice(&encode_colour(&blk, false));
            }
        });
        out
    };
    let levels: Vec<Vec<u8>> = s.levels.iter().enumerate().map(encode).collect();
    let mut out;
    if tex {
        out = data[..12].to_vec();
        out[9] = if opaque { TEX_FMT_DXT1 } else { TEX_FMT_DXT5 };
        levels.iter().rev().for_each(|l| out.extend_from_slice(l));
    } else {
        out = data[..at::DATA].to_vec();
        put32(&mut out, at::FLAGS, u32_at(data, at::FLAGS) & !DDSD_PITCH | DDSD_LINEARSIZE);
        put32(&mut out, at::PITCH, levels[0].len() as u32);
        // The pixel format: a four-character code, no bit count and no masks.
        put32(&mut out, at::PF_FLAGS, DDPF_FOURCC);
        out[at::FOURCC..at::FOURCC + 4].copy_from_slice(if opaque { b"DXT1" } else { b"DXT5" });
        out[at::BIT_COUNT..at::CAPS].fill(0);
        levels.iter().for_each(|l| out.extend_from_slice(l));
    }
    Some(out)
}

/// `level` (`from` pixels) averaged down to `to` pixels, rows of output blocks in parallel.
fn resample(level: &[u8], from: (usize, usize), to: (usize, usize), px: Pixels) -> Vec<u8> {
    let (tw, th) = to;
    // `out_row`: bytes of four rows of pixels.
    let (out_row, bytes, edge) = match px {
        Pixels::Dxt1 => (tw.div_ceil(4) * 8, 8, 4),
        Pixels::Dxt3 | Pixels::Dxt5 => (tw.div_ceil(4) * 16, 16, 4),
        Pixels::Rgba { .. } => (tw * 4 * 4, 4, 1),
    };
    let src_row = from.0.div_ceil(edge) * bytes;
    let mut out = vec![0u8; if edge == 4 { out_row * th.div_ceil(4) } else { tw * th * 4 }];
    let cols: Vec<Span> = (0..tw).map(|x| span(x, from.0, tw)).collect();
    out.par_chunks_mut(out_row).enumerate().for_each(|(by, dst)| {
        let rows = by * 4..(by * 4 + 4).min(th);
        let spans: Vec<Span> = rows.map(|y| span(y, from.1, th)).collect();
        let (first, last) = (spans[0].start / edge, (spans[spans.len() - 1].end - 1) / edge);
        // Only the source rows these output rows cover.
        let strip = &level[first * src_row..(last + 1) * src_row];
        let y0 = first * edge;
        let height = ((last + 1) * edge).min(from.1) - y0;
        let (pixels, alpha): (Cow<[u8]>, usize) = match px {
            Pixels::Dxt1 => (decode_dxt1(strip, from.0, height).into(), 3),
            Pixels::Dxt3 => (decode_dxt3(strip, from.0, height).into(), 3),
            Pixels::Dxt5 => (decode_dxt5(strip, from.0, height).into(), 3),
            Pixels::Rgba { alpha } => (strip.into(), alpha),
        };
        let mut small = vec![[0u8; 4]; tw * spans.len()];
        for (r, sy) in spans.iter().enumerate() {
            for (x, sx) in cols.iter().enumerate() {
                small[r * tw + x] = average(&pixels, from.0, y0, sx, sy, alpha);
            }
        }
        if edge == 1 {
            dst.iter_mut().zip(small.iter().flatten()).for_each(|(d, s)| *d = *s);
            return;
        }
        for (bx, d) in dst.chunks_exact_mut(bytes).enumerate() {
            let blk: [[u8; 4]; 16] =
                std::array::from_fn(|i| small[(i / 4).min(spans.len() - 1) * tw + (bx * 4 + i % 4).min(tw - 1)]);
            match px {
                Pixels::Dxt1 => d.copy_from_slice(&encode_colour(&blk, true)),
                Pixels::Dxt3 => {
                    let a =
                        blk.iter().enumerate().fold(0u64, |v, (i, p)| v | ((p[3] as u64 * 15 + 127) / 255) << (4 * i));
                    d[..8].copy_from_slice(&a.to_le_bytes());
                    d[8..].copy_from_slice(&encode_colour(&blk, false));
                }
                _ => {
                    d[..8].copy_from_slice(&encode_dxt5_alpha(&blk));
                    d[8..].copy_from_slice(&encode_colour(&blk, false));
                }
            }
        }
    });
    out
}

/// Source pixels one output pixel covers along one axis, with the share of the first and last one
/// (in 1/256; the ones between count fully).
struct Span {
    start: usize,
    end: usize,
    first: u32,
    last: u32,
}

fn span(at: usize, from: usize, to: usize) -> Span {
    let (a, b) = ((at * from * 256 / to) as u64, ((at + 1) * from * 256 / to) as u64);
    let (start, end) = ((a / 256) as usize, (b.div_ceil(256) as usize).clamp((a / 256) as usize + 1, from));
    let first = (((start as u64 + 1) * 256).min(b.max(a + 1)) - a) as u32;
    let last = if end - start == 1 { first } else { (b - (end as u64 - 1) * 256) as u32 };
    Span { start, end, first, last }
}

impl Span {
    fn weight(&self, i: usize) -> u64 {
        if i == self.start {
            self.first as u64
        } else if i + 1 == self.end {
            self.last as u64
        } else {
            256
        }
    }
}

/// Area average. Colours count by their alpha, so the hidden colour of transparent pixels does not
/// bleed into the edge of an icon; the `+ 1` keeps the colour of an area whose alpha is all zero,
/// where the alpha may be a mask and the colour matter.
fn average(px: &[u8], width: usize, y0: usize, sx: &Span, sy: &Span, alpha: usize) -> [u8; 4] {
    let (mut sum, mut colour, mut area) = ([0u64; 4], 0u64, 0u64);
    for y in sy.start..sy.end {
        let row = &px[(y - y0) * width * 4..][..width * 4];
        let wy = sy.weight(y);
        for x in sx.start..sx.end {
            let p = &row[x * 4..x * 4 + 4];
            let w = wy * sx.weight(x);
            let wc = w * (p[alpha] as u64 + 1);
            for c in 0..4 {
                sum[c] += p[c] as u64 * if c == alpha { w } else { wc };
            }
            area += w;
            colour += wc;
        }
    }
    std::array::from_fn(|c| {
        let total = if c == alpha { area } else { colour };
        ((sum[c] + total / 2) / total) as u8
    })
}
