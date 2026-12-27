//! Block decoders (DXT1, DXT3, DXT5) and the largest level of a texture as BGRA pixels.

use super::dds::{at, DDPF_FOURCC};
use super::*;

/// Not in stock files, but the previews and the resizer read it.
const TEX_FMT_DXT3: u8 = 11;

/// Largest edge that is decoded whole.
pub(super) const MAX_DECODED_EDGE: usize = 8192;

/// RGB colour of a 5:6:5 value.
fn expand_565(v: u16) -> [u8; 3] {
    let v = v as u32;
    [((v >> 11) * 255 + 15) / 31, ((v >> 5 & 63) * 255 + 31) / 63, ((v & 31) * 255 + 15) / 31].map(|c| c as u8)
}

/// RGB colours of a block with these end points in the four-colour mode.
fn four_colours(c0: u16, c1: u16) -> [[u8; 3]; 4] {
    let (a, b) = (expand_565(c0), expand_565(c1));
    let mix = |x: u16, y: u16| std::array::from_fn(|c| ((x * a[c] as u16 + y * b[c] as u16) / 3) as u8);
    [a, b, mix(2, 1), mix(1, 2)]
}

/// RGB colours of a DXT1 block: four while `c0 > c1`, else three and a transparent entry (`None`).
pub(super) fn dxt1_colours(c0: u16, c1: u16) -> [Option<[u8; 3]>; 4] {
    if c0 > c1 {
        return four_colours(c0, c1).map(Some);
    }
    let (a, b) = (expand_565(c0), expand_565(c1));
    [Some(a), Some(b), Some(std::array::from_fn(|c| ((a[c] as u16 + b[c] as u16) / 2) as u8)), None]
}

/// The alpha values of a DXT5 block: eight steps while `a0 > a1`, else six steps, 0 and 255.
pub(super) fn dxt5_alphas(a0: u8, a1: u8) -> [u8; 8] {
    let steps = if a0 > a1 { 7 } else { 5 };
    let mut out = [a0, a1, 0, 0, 0, 0, 0, 255];
    for i in 1..steps {
        out[i as usize + 1] = (((steps - i) * a0 as u16 + i * a1 as u16) / steps) as u8;
    }
    out
}

/// End points and pixel indices of a colour block.
fn colour_block(b: &[u8]) -> (u16, u16, u32) {
    (u16_at(b, 0), u16_at(b, 2), u32_at(b, 4))
}

/// BGRA pixels of a `w` x `h` level made of 4x4 blocks of `bytes` each; `decode` gives the pixels of
/// one block. What a truncated level lacks stays transparent black.
fn decode_blocks(
    level: &[u8],
    bytes: usize,
    (w, h): (usize, usize),
    decode: impl Fn(&[u8]) -> [[u8; 4]; 16],
) -> Vec<u8> {
    let mut out = vec![0u8; w * h * 4];
    let per_row = w.div_ceil(4);
    for (i, block) in level.chunks_exact(bytes).take(per_row * h.div_ceil(4)).enumerate() {
        let (x, y) = (i % per_row * 4, i / per_row * 4);
        let pixels = decode(block);
        let shown = (w - x).min(4);
        for (row, px) in pixels.chunks_exact(4).take(h - y).enumerate() {
            let at = ((y + row) * w + x) * 4;
            out[at..at + shown * 4].copy_from_slice(px[..shown].as_flattened());
        }
    }
    out
}

pub(super) fn decode_dxt1(level: &[u8], w: usize, h: usize) -> Vec<u8> {
    decode_blocks(level, 8, (w, h), |b| {
        let (c0, c1, bits) = colour_block(b);
        let colours = dxt1_colours(c0, c1).map(|c| c.map_or([0; 4], |[r, g, b]| [b, g, r, 255]));
        std::array::from_fn(|i| colours[(bits >> (2 * i) & 3) as usize])
    })
}

/// A block with separate alpha: 8 bytes `alpha` reads, then a colour block always in the four-colour
/// mode.
fn decode_with_alpha(level: &[u8], w: usize, h: usize, alpha: impl Fn(&[u8]) -> [u8; 16]) -> Vec<u8> {
    decode_blocks(level, 16, (w, h), |b| {
        let alphas = alpha(&b[..8]);
        let (c0, c1, bits) = colour_block(&b[8..]);
        let colours = four_colours(c0, c1);
        std::array::from_fn(|i| {
            let [r, g, b] = colours[(bits >> (2 * i) & 3) as usize];
            [b, g, r, alphas[i]]
        })
    })
}

pub(super) fn decode_dxt3(level: &[u8], w: usize, h: usize) -> Vec<u8> {
    decode_with_alpha(level, w, h, |b| {
        std::array::from_fn(|i| {
            let a = b[i / 2] >> (i % 2 * 4) & 0xF;
            a << 4 | a
        })
    })
}

pub(super) fn decode_dxt5(level: &[u8], w: usize, h: usize) -> Vec<u8> {
    decode_with_alpha(level, w, h, |b| {
        let alphas = dxt5_alphas(b[0], b[1]);
        let bits = u64_at(b, 0) >> 16;
        std::array::from_fn(|i| alphas[(bits >> (3 * i) & 7) as usize])
    })
}

/// `(width, height, BGRA pixels)` of the largest level of a `TEX\0` or `DDS ` (DXT1, DXT3, DXT5 or
/// uncompressed 32-bit pixels: BGRA, or RGBA when the masks of a DDS say so).
pub(super) fn decode_top_level(data: &[u8]) -> Result<(usize, usize, Vec<u8>)> {
    let check = |w: usize, h: usize, what: &str| {
        if w == 0 || h == 0 || w > MAX_DECODED_EDGE || h > MAX_DECODED_EDGE {
            bail!("invalid {what} dimensions {w}x{h}");
        }
        Ok(())
    };
    if data.len() >= 12 && &data[..4] == TEX_MAGIC {
        let w = u16_at(data, 4);
        let h = u16_at(data, 6);
        let has_mips = (data[11] & 1) != 0;
        check(w.into(), h.into(), "TEX")?;
        let (block, decode): (Block, fn(&[u8], usize, usize) -> Vec<u8>) = match data[9] {
            TEX_FMT_DXT1 => (BLOCK_DXT1, decode_dxt1),
            TEX_FMT_DXT3 => (BLOCK_DXT5, decode_dxt3),
            TEX_FMT_DXT5 => (BLOCK_DXT5, decode_dxt5),
            TEX_FMT_BGRA8 => (BLOCK_RGBA8, |top, _, _| top.to_vec()),
            other => bail!("unsupported TEX format {other} for PNG preview"),
        };
        let levels = if has_mips { full_chain(w.into(), h.into()) } else { 1 };
        let sizes = level_sizes(w.into(), h.into(), block, levels);
        let pixels = &data[12..];
        if pixels.len() < sizes[0] {
            bail!("truncated {} TEX", if has_mips { "mipmapped" } else { "unmipmapped" });
        }
        // The largest level is the last one. A file that lacks small levels still ends with it.
        let end = pixels.len().min(sizes.iter().sum());
        Ok((w.into(), h.into(), decode(&pixels[end - sizes[0]..end], w.into(), h.into())))
    } else if data.len() >= at::DATA && &data[..4] == DDS_MAGIC {
        let (w, h) = (u32_at(data, at::WIDTH) as usize, u32_at(data, at::HEIGHT) as usize);
        check(w, h, "DDS")?;
        let pixels = &data[at::DATA..];
        let bgra = if u32_at(data, at::PF_FLAGS) & DDPF_FOURCC != 0 {
            let fourcc = &data[at::FOURCC..at::FOURCC + 4];
            match fourcc {
                b"DXT1" => decode_dxt1(pixels, w, h),
                b"DXT3" => decode_dxt3(pixels, w, h),
                b"DXT5" => decode_dxt5(pixels, w, h),
                _ => bail!("unsupported DDS FourCC {:?}", String::from_utf8_lossy(fourcc)),
            }
        } else {
            if u32_at(data, at::BIT_COUNT) != 32 {
                bail!("unsupported uncompressed DDS of {} bits per pixel", u32_at(data, at::BIT_COUNT));
            }
            let mut px = pixels.get(..w * h * 4).ok_or_else(|| anyhow!("truncated uncompressed DDS"))?.to_vec();
            if u32_at(data, at::MASKS) == 0xFF {
                px.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
            }
            px
        };
        Ok((w, h, bgra))
    } else {
        bail!("unsupported texture header (expected TEX\\0 or DDS )");
    }
}

/// Whether two textures show the same picture at full size, whatever file they come in.
pub fn same_picture(a: &[u8], b: &[u8]) -> bool {
    let picture = |data| decode_top_level(data).ok();
    a == b || picture(a).is_some_and(|a| picture(b) == Some(a))
}
