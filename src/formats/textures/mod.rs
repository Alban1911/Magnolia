//! Riot `TEX\0` and Microsoft `DDS ` textures: converting them, making them smaller, previewing them.
//!
//! Both hold the same GPU blocks. TEX has a 12-byte header and stores its mip levels smallest first;
//! DDS has a 128-byte header (148 with the DX10 extension) and stores them largest first.
//!
//! TEX header: `"TEX\0", u16 width, u16 height, u8 (always 1 in stock files), u8 format,
//! u8 resource type, u8 flags (bit 0 = full mip chain)`.
//!
//! Format codes of stock files:
//! | TEX code | format | DDS written by `tex_to_dds` |
//! |---|---|---|
//! | 10 | BC1 / DXT1 | FourCC `DXT1` |
//! | 12 | BC3 / DXT5 | FourCC `DXT5` |
//! | 13 | BC7 (UI atlases) | none: refused |
//! | 14 | BC5 (`*_nm.tex` normal maps) | none: refused |
//! | 20 | BGRA8 | uncompressed 32-bit, BGRA masks (flags `0x41`) |
//! | 23 | unknown 1 byte/pixel, only in Map11 texture arrays | unsupported |
//!
//! `tex_to_dds` only writes headers the game's own `.dds` files have: FourCC `DXT1`, `DXT3` or `DXT5`,
//! or uncompressed 32-bit RGB. No stock file has a `DX10`, `ATI2` or `BC5U` header, so nothing shows
//! that the engine reads one: BC7 and BC5 TEX are not converted, and only fit a slot of exactly their
//! size.
//!
//! Codes 13 and 14 are not documented anywhere; they were identified from the stock data itself (block
//! size from the payload length; BC7 mode-prefix first bytes such as 0x40 in code 13; two BC4 halves in
//! code 14, used by `_nm` normal maps). Resource type 0 is a plain 2D texture; type 3 marks texture
//! arrays (Map11 `terrainpaint/..._array_1_of_1.tex`), which DDS conversion refuses.

use super::{u16_at, u32_at, u64_at};
use anyhow::{anyhow, bail, Result};

mod dds;
mod decode;
mod detail;
mod encode;
mod opaque;
mod preview;
mod reduce;
mod resize;
mod shrink;

pub use dds::tex_to_dds;
pub use decode::{decode_top_level, same_picture};
pub use detail::detail_lost_by_halving;
pub use opaque::opaque_dxt5_to_dxt1;
pub use preview::tex_or_dds_to_png;
pub use reduce::{compress_texture, is_uncompressed, reduce_texture, reduced_size, texture_size, whole_blocks};
pub use resize::downscale_for_slot;
pub use shrink::lossless_shrink_for_slot;

const TEX_MAGIC: &[u8; 4] = b"TEX\0";
const DDS_MAGIC: &[u8; 4] = b"DDS ";

const TEX_FMT_DXT1: u8 = 10;
const TEX_FMT_DXT5: u8 = 12;
const TEX_FMT_BC7: u8 = 13;
const TEX_FMT_BC5: u8 = 14;
const TEX_FMT_BGRA8: u8 = 20;

/// TEX resource type of a plain 2D texture.
const TEX_RES_2D: u8 = 0;

/// `(block edge in pixels, bytes per block)` of a pixel format.
type Block = (u32, usize);
const BLOCK_DXT1: Block = (4, 8);
/// DXT3, DXT5, BC5 and BC7.
const BLOCK_DXT5: Block = (4, 16);
/// Uncompressed, 4 bytes per pixel.
const BLOCK_RGBA8: Block = (1, 4);

/// Block of every TEX format this module knows.
fn tex_block(fmt: u8) -> Option<Block> {
    match fmt {
        TEX_FMT_DXT1 => Some(BLOCK_DXT1),
        TEX_FMT_DXT5 | TEX_FMT_BC7 | TEX_FMT_BC5 => Some(BLOCK_DXT5),
        TEX_FMT_BGRA8 => Some(BLOCK_RGBA8),
        _ => None,
    }
}

fn tex_format_name(fmt: u8) -> &'static str {
    match fmt {
        TEX_FMT_DXT1 => "BC1/DXT1",
        TEX_FMT_DXT5 => "BC3/DXT5",
        TEX_FMT_BC7 => "BC7",
        TEX_FMT_BC5 => "BC5",
        TEX_FMT_BGRA8 => "BGRA8",
        _ => "unknown",
    }
}

fn unsupported_tex_format(fmt: u8) -> anyhow::Error {
    anyhow!(
        "unsupported TEX format code {fmt} ({}) for lossless DDS conversion \
         (supported: 10 BC1/DXT1, 12 BC3/DXT5, 20 BGRA8)",
        tex_format_name(fmt)
    )
}

/// Bytes of one `w` x `h` level.
fn level_size(w: u32, h: u32, (edge, bytes): Block) -> usize {
    w.div_ceil(edge) as usize * h.div_ceil(edge) as usize * bytes
}

/// Number of mip levels from `w` x `h` (both at least 1) down to 1x1.
fn full_chain(w: u32, h: u32) -> usize {
    w.max(h).ilog2() as usize + 1
}

/// Byte sizes of the first `levels` mip levels, largest first.
fn level_sizes(w: u32, h: u32, block: Block, levels: usize) -> Vec<usize> {
    (0..levels).map(|i| level_size((w >> i).max(1), (h >> i).max(1), block)).collect()
}

/// Validated view of a TEX header.
struct TexInfo {
    w: u32,
    h: u32,
    fmt: u8,
    block: Block,
    has_mips: bool,
}

impl TexInfo {
    /// Byte size of every level the header declares, largest first (the file stores them in the
    /// opposite order).
    fn level_sizes(&self) -> Vec<usize> {
        level_sizes(self.w, self.h, self.block, if self.has_mips { full_chain(self.w, self.h) } else { 1 })
    }
}

fn tex_info(tex: &[u8]) -> Result<TexInfo> {
    if tex.len() < 12 || &tex[..4] != TEX_MAGIC {
        bail!("not a Riot TEX file");
    }
    let w = u16_at(tex, 4) as u32;
    let h = u16_at(tex, 6) as u32;
    let fmt = tex[9];
    let block = tex_block(fmt).ok_or_else(|| unsupported_tex_format(fmt))?;
    if w == 0 || h == 0 {
        bail!("invalid TEX dimensions {w}x{h}");
    }
    Ok(TexInfo { w, h, fmt, block, has_mips: (tex[11] & 1) != 0 })
}

#[cfg(test)]
pub(crate) mod tests;
