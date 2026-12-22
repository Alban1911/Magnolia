//! Lossless DXT5 -> DXT1 rewrite of fully opaque textures, whatever slot they go to.

use super::dds::{at, plain_dds, put32, PlainDdsFmt, DDPF_ALPHAPIXELS};
use super::*;
use rayon::prelude::*;

/// Blocks converted per parallel task.
const RUN_BLOCKS: usize = 16 * 1024;

/// Whether all 16 alpha values of a BC3/DXT5 block are exactly 255. Only palette entries that
/// are 255 by definition count (an endpoint equal to 255, code 7 in the 6-value mode, or an
/// interpolation between two 255 endpoints), so no decoder rounding can make the check wrong.
pub(super) fn dxt5_block_opaque(blk: &[u8]) -> bool {
    let word = u64_at(blk, 0);
    let (a0, a1) = (blk[0], blk[1]);
    let bits = word >> 16;
    // The usual encoder output: every pixel takes the first endpoint.
    if bits == 0 {
        return a0 == 255;
    }
    let six_value_mode = a0 <= a1;
    (0..16).all(|i| match (bits >> (3 * i)) & 7 {
        0 => a0 == 255,
        1 => a1 == 255,
        6 if six_value_mode => false, // fixed 0
        7 if six_value_mode => true,  // fixed 255
        _ => six_value_mode && a0 == 255 && a1 == 255,
    })
}

/// Bit-exact BC1/DXT1 equivalent of an opaque BC3/DXT5 block's colour half. BC3 colours always
/// use the four-colour palette; BC1 does only while `c0 > c1` (else three and transparent), so:
/// `c0 < c1` swaps the endpoints and the indices (0<->1, 2<->3), and `c0 == c1` (all four
/// palette entries equal `c0`) uses index 0 everywhere.
pub(super) fn dxt5_to_dxt1_block(blk: &[u8]) -> [u8; 8] {
    let c0 = u16_at(blk, 8);
    let c1 = u16_at(blk, 10);
    let idx = u32_at(blk, 12);
    let (c0, c1, idx) = if c0 > c1 {
        (c0, c1, idx)
    } else if c0 < c1 {
        (c1, c0, idx ^ 0x5555_5555)
    } else {
        (c0, c1, 0)
    };
    let mut out = [0u8; 8];
    out[0..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    out[4..8].copy_from_slice(&idx.to_le_bytes());
    out
}

/// Convert a run of DXT5 blocks to DXT1, or `None` if any pixel is not fully opaque.
pub(super) fn opaque_dxt5_run_to_dxt1(src: &[u8]) -> Option<Vec<u8>> {
    if src.len() % 16 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(src.len() / 2);
    for blk in src.chunks_exact(16) {
        if !dxt5_block_opaque(blk) {
            return None;
        }
        out.extend_from_slice(&dxt5_to_dxt1_block(blk));
    }
    Some(out)
}

/// Turn the header `hdr` of a plain DXT5 DDS into its DXT1 form (`top_len`: bytes of level 0).
pub(super) fn set_dds_dxt1(hdr: &mut [u8], top_len: usize) {
    hdr[at::FOURCC..at::FOURCC + 4].copy_from_slice(b"DXT1");
    put32(hdr, at::PITCH, top_len as u32);
    let pf_flags = u32_at(hdr, at::PF_FLAGS) & !DDPF_ALPHAPIXELS;
    put32(hdr, at::PF_FLAGS, pf_flags);
}

/// [`opaque_dxt5_run_to_dxt1`] over parallel runs: `None` as soon as one pixel is not opaque.
fn convert_blocks(src: &[u8]) -> Option<Vec<u8>> {
    // Most textures that use their alpha show it in the first or the middle blocks.
    let mid = src.len() / 32 * 16;
    if src.len() % 16 != 0
        || src.is_empty()
        || !dxt5_block_opaque(&src[..16])
        || !dxt5_block_opaque(&src[mid.min(src.len() - 16)..][..16])
    {
        return None;
    }
    if src.len() <= RUN_BLOCKS * 16 {
        return opaque_dxt5_run_to_dxt1(src);
    }
    // Check everything first: nothing is allocated for a texture that uses its alpha.
    if !src.par_chunks(RUN_BLOCKS * 16).all(|run| run.chunks_exact(16).all(dxt5_block_opaque)) {
        return None;
    }
    let mut out = vec![0u8; src.len() / 2];
    out.par_chunks_mut(RUN_BLOCKS * 8).zip(src.par_chunks(RUN_BLOCKS * 16)).for_each(|(dst, run)| {
        for (d, s) in dst.chunks_exact_mut(8).zip(run.chunks_exact(16)) {
            d.copy_from_slice(&dxt5_to_dxt1_block(s));
        }
    });
    Some(out)
}

/// The DXT1 form of a DXT5 texture (`TEX\0` or plain `DDS `, 2D) whose every pixel, in every mip
/// level, has alpha 255: block for block, the same decoded pixels at half the size. `None` for
/// anything else: another format or container, a DX10 header, a cubemap, volume or array, a
/// truncated file, a TEX that is not exactly its header and mip chain, or any pixel whose alpha
/// is not 255.
///
/// Bytes after the declared mip levels of a DDS are dropped (padding: slots store DDS files with
/// trailing bytes all the time).
pub fn opaque_dxt5_to_dxt1(data: &[u8]) -> Option<Vec<u8>> {
    if data.starts_with(TEX_MAGIC) {
        let info = tex_info(data).ok()?;
        if info.fmt != TEX_FMT_DXT5 || data[10] != TEX_RES_2D {
            return None;
        }
        if data.len() != 12 + info.level_sizes().iter().sum::<usize>() {
            return None;
        }
        let blocks = convert_blocks(&data[12..])?;
        let mut out = Vec::with_capacity(12 + blocks.len());
        out.extend_from_slice(&data[..12]);
        out[9] = TEX_FMT_DXT1;
        out.extend_from_slice(&blocks);
        return Some(out);
    }
    let info = plain_dds(data)?;
    if info.fmt != PlainDdsFmt::Dxt5 {
        return None;
    }
    let total: usize = info.sizes.iter().sum();
    let blocks = convert_blocks(&data[at::DATA..at::DATA + total])?;
    let mut out = Vec::with_capacity(at::DATA + blocks.len());
    out.extend_from_slice(&data[..at::DATA]);
    set_dds_dxt1(&mut out, info.sizes[0] / 2);
    out.extend_from_slice(&blocks);
    Some(out)
}
