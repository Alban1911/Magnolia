//! Lossless shrinking of a mod texture so it fits the stock slot it replaces.

use super::dds::{at, plain_dds, put32, PlainDdsFmt, DDSCAPS_COMPLEX, DDSCAPS_MIPMAP, DDSD_MIPMAPCOUNT};
use super::opaque::{opaque_dxt5_run_to_dxt1, set_dds_dxt1};
use super::*;

fn shrink_dds_for_slot(m: &[u8], s: &[u8]) -> Option<Vec<u8>> {
    let md = plain_dds(m)?;
    let sd = plain_dds(s)?;
    if (md.w, md.h) != (sd.w, sd.h) {
        return None;
    }
    let stock_has_mips = sd.mip_raw > 1;
    let mut hdr = m[..at::DATA].to_vec();
    // Single-level output: mip count and mip flags as the stock file has them.
    let single_level = |hdr: &mut [u8]| {
        put32(hdr, at::MIP_COUNT, sd.mip_raw);
        let mut flags = u32_at(hdr, at::FLAGS) & !DDSD_MIPMAPCOUNT;
        if sd.mip_raw != 0 {
            flags |= u32_at(s, at::FLAGS) & DDSD_MIPMAPCOUNT;
        }
        put32(hdr, at::FLAGS, flags);
        let caps = u32_at(hdr, at::CAPS) & !(DDSCAPS_MIPMAP | DDSCAPS_COMPLEX);
        put32(hdr, at::CAPS, caps);
    };
    match (md.fmt, sd.fmt) {
        (PlainDdsFmt::Dxt5, PlainDdsFmt::Dxt1) => {
            let keep = if stock_has_mips { md.sizes.len() } else { 1 };
            let src_len: usize = md.sizes[..keep].iter().sum();
            let blocks = opaque_dxt5_run_to_dxt1(&m[at::DATA..at::DATA + src_len])?;
            set_dds_dxt1(&mut hdr, md.sizes[0] / 2);
            if keep == 1 && md.sizes.len() > 1 {
                single_level(&mut hdr);
            }
            hdr.extend_from_slice(&blocks);
            Some(hdr)
        }
        // A DXT1 over a DXT5 is an opaque DXT5 already rewritten (`opaque_dxt5_to_dxt1`).
        (a, b) if (a == b || (a, b) == (PlainDdsFmt::Dxt1, PlainDdsFmt::Dxt5)) && md.mip_raw > 1 && !stock_has_mips => {
            single_level(&mut hdr);
            hdr.extend_from_slice(&m[at::DATA..at::DATA + md.sizes[0]]);
            Some(hdr)
        }
        _ => None,
    }
}

fn shrink_tex_for_slot(m: &[u8], s: &[u8]) -> Option<Vec<u8>> {
    let mi = tex_info(m).ok()?;
    let si = tex_info(s).ok()?;
    if (mi.w, mi.h) != (si.w, si.h) || m[10] != TEX_RES_2D || s[10] != TEX_RES_2D {
        return None;
    }
    let sizes = mi.level_sizes();
    let total: usize = sizes.iter().sum();
    let pix = m.get(12..12 + total)?;
    // The largest level is the last one in the file.
    let top = &pix[total - sizes[0]..];
    let strip = mi.has_mips && !si.has_mips;
    let mut hdr = m[..12].to_vec();
    if strip {
        hdr[11] = s[11];
    }
    if mi.fmt == TEX_FMT_DXT5 && si.fmt == TEX_FMT_DXT1 {
        let blocks = opaque_dxt5_run_to_dxt1(if strip { top } else { pix })?;
        hdr[9] = TEX_FMT_DXT1;
        hdr.extend_from_slice(&blocks);
        Some(hdr)
    } else if (mi.fmt == si.fmt || (mi.fmt, si.fmt) == (TEX_FMT_DXT1, TEX_FMT_DXT5))
        && matches!(mi.fmt, TEX_FMT_DXT1 | TEX_FMT_DXT5 | TEX_FMT_BC7 | TEX_FMT_BGRA8)
        && strip
    {
        hdr.extend_from_slice(top);
        Some(hdr)
    } else {
        None
    }
}

/// Losslessly shrink a mod texture toward the stock texture it replaces, so it fits the stock
/// slot in place. Two exact rewrites, applied only when they change no pixel:
/// - a fully opaque DXT5 replacing a DXT1 becomes DXT1 (block-for-block, bit-exact colors);
/// - mip levels the stock file does not have are dropped (mip 0 is kept as is), for the same
///   format or a DXT1 replacing a DXT5 (an opaque DXT5 [`opaque_dxt5_to_dxt1`] already rewrote).
///
/// Handles `DDS ` (plain 128-byte header, 2D) against `DDS ` and `TEX\0` (2D) against `TEX\0`,
/// with matching dimensions. Returns `None` when neither applies, when any kept pixel is not
/// alpha 255 for a DXT5 -> DXT1 rewrite, or when the result would not be strictly smaller.
pub fn lossless_shrink_for_slot(mod_data: &[u8], stock_data: &[u8]) -> Option<Vec<u8>> {
    let out = if mod_data.starts_with(DDS_MAGIC) && stock_data.starts_with(DDS_MAGIC) {
        shrink_dds_for_slot(mod_data, stock_data)?
    } else if mod_data.starts_with(TEX_MAGIC) && stock_data.starts_with(TEX_MAGIC) {
        shrink_tex_for_slot(mod_data, stock_data)?
    } else {
        return None;
    };
    (out.len() < mod_data.len()).then_some(out)
}
