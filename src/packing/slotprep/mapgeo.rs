//! Exact-size padding of `OEGM` map geometry.

use crate::formats::u32_at;
use anyhow::{anyhow, bail, Result};

/// Smallest gap [`pad_mapgeo_exact`] can fill: the header of one dummy vertex buffer (visibility
/// byte, `u32` size).
pub const MAPGEO_MIN_GAP: usize = 5;

/// Dummy buffers of at most 1 MiB keep every buffer well under the stock maximum.
const MAX_DUMMY_VB: usize = 1_048_576;

/// Pad a Riot `OEGM` (MapGeometry) file to exactly `usz` bytes without trailing bytes, by
/// appending unreferenced dummy vertex buffers (visibility layer 128, <= 1 MiB each) to the
/// vertex buffer table. Existing vertex/index buffer IDs and mesh sections stay intact.
/// The gap must be 0 or >= [`MAPGEO_MIN_GAP`].
pub fn pad_mapgeo_exact(data: &[u8], usz: usize) -> Result<Vec<u8>> {
    if data.len() == usz {
        return Ok(data.to_vec());
    }
    if data.len() > usz {
        bail!("mapgeo ({} B) exceeds target usz ({usz} B)", data.len());
    }
    let need = usz - data.len();
    if data.len() < 16 || &data[..4] != b"OEGM" {
        bail!("not an OEGM mapgeo file");
    }
    let ver = u32_at(data, 4);
    if !matches!(ver, 13 | 14 | 15 | 17 | 18) {
        bail!("cannot pad OEGM version {ver}: only versions 13-15, 17 and 18 have a verified layout");
    }
    if need < MAPGEO_MIN_GAP {
        bail!("mapgeo padding gap {need} B is below one dummy vertex buffer (5 B)");
    }
    let (count_at, count, table_end) = vertex_buffer_table(data, ver)?;

    let mut dummy_sizes: Vec<usize> = Vec::new();
    let mut rem = need;
    while rem > MAX_DUMMY_VB + MAPGEO_MIN_GAP {
        // Never leave a rest too small for another dummy.
        let rest = rem - (MAX_DUMMY_VB + MAPGEO_MIN_GAP);
        let size = if rest < MAPGEO_MIN_GAP { rem - 2 * MAPGEO_MIN_GAP } else { MAX_DUMMY_VB };
        dummy_sizes.push(size);
        rem -= size + MAPGEO_MIN_GAP;
    }
    dummy_sizes.push(rem - MAPGEO_MIN_GAP);
    let new_count = u32::try_from(dummy_sizes.len()).ok().and_then(|n| count.checked_add(n));
    let Some(new_count) = new_count else { bail!("OEGM vertex buffer count overflows") };

    let mut out = Vec::with_capacity(usz);
    out.extend_from_slice(&data[..table_end]);
    out[count_at..count_at + 4].copy_from_slice(&new_count.to_le_bytes());
    for size in dummy_sizes {
        out.push(128);
        out.extend_from_slice(&(size as u32).to_le_bytes());
        out.resize(out.len() + size, 0);
    }
    out.extend_from_slice(&data[table_end..]);
    if out.len() != usz {
        bail!("mapgeo padding produced {} B instead of {usz} B", out.len());
    }
    Ok(out)
}

/// Where the vertex buffer table of an `OEGM` file is: the offset of its `u32` count, the count, and
/// the offset behind its last buffer.
///
/// The header up to there, as LeagueToolkit's readers (C# `EnvironmentAsset`, Rust `ltk_mapgeo`) read
/// it: `OEGM`, u32 version; v13-15: two sampler names (u32 length + bytes each; the
/// separate-point-lights byte exists only before v7); v17-18: u32 count of `(u32 index, u32 length +
/// bytes)` sampler definitions; then the vertex declarations (u32 count, 128 bytes each) and the
/// vertex buffers (u32 count, then per buffer a visibility byte (v13+), u32 size and the data).
fn vertex_buffer_table(data: &[u8], ver: u32) -> Result<(usize, u32, usize)> {
    let mut pos = 8usize;
    let number = |pos: &mut usize| -> Result<u32> {
        if *pos + 4 > data.len() {
            bail!("truncated OEGM mapgeo at offset {}", *pos);
        }
        *pos += 4;
        Ok(u32_at(data, *pos - 4))
    };

    if ver >= 17 {
        for _ in 0..number(&mut pos)? {
            number(&mut pos)?;
            let len = number(&mut pos)? as usize;
            if pos + len > data.len() {
                bail!("truncated OEGM sampler def");
            }
            pos += len;
        }
    } else {
        for _ in 0..2 {
            let len = number(&mut pos)? as usize;
            if pos + len > data.len() {
                bail!("truncated OEGM v{ver} sampler name");
            }
            pos += len;
        }
    }

    let declarations = number(&mut pos)? as usize;
    let len = declarations.checked_mul(128).ok_or_else(|| anyhow!("veg overflow"))?;
    if pos + len > data.len() {
        bail!("truncated OEGM vertex element groups");
    }
    pos += len;

    let count_at = pos;
    let count = number(&mut pos)?;
    for _ in 0..count {
        if pos + 5 > data.len() {
            bail!("truncated OEGM vertex buffer header");
        }
        let len = u32_at(data, pos + 1) as usize;
        pos += 5;
        if pos + len > data.len() {
            bail!("truncated OEGM vertex buffer payload");
        }
        pos += len;
    }
    Ok((count_at, count, pos))
}
