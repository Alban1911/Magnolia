//! WAD archives packed inside a `.fantome`: every entry becomes a file of the mod.

use super::limits::{read_capped, size_found, zstd_at_once, SizeBudget};
use super::{Entries, ModEntry};
use crate::formats::wad::{TYPE_GZIP, TYPE_LINK, TYPE_RAW, TYPE_ZSTD, TYPE_ZSTD_MULTI, V3_HEADER_LEN};
use crate::formats::{u16_at, u32_at, u64_at};
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::collections::HashMap;
use std::io::Read;

/// One table-of-contents entry of an embedded WAD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WadTocEntry {
    pub(super) path_hash: u64,
    offset: usize,
    csz: usize,
    usz: u32,
    /// Storage type (low nibble of the type byte).
    kind: u8,
}

/// Parse the header and TOC of a WAD (layouts: see [`crate::formats::wad`]). Tools write these, not Riot:
/// unlike [`crate::formats::wad::Toc::parse`] this takes any TOC start and any entry size that holds the
/// fields every version has.
pub(super) fn parse_wad_toc(buf: &[u8]) -> Result<((u8, u8), Vec<WadTocEntry>)> {
    if buf.len() < 4 || &buf[..2] != b"RW" {
        bail!("not a WAD archive (missing RW magic)");
    }
    let (maj, min) = (buf[2], buf[3]);
    let (toc_off, entry_size, count) = match maj {
        1 | 2 => {
            let fields = if maj == 1 { 4 } else { 4 + 1 + 83 + 8 };
            if buf.len() < fields + 8 {
                bail!("truncated WAD v{maj}.{min} header");
            }
            (u16_at(buf, fields) as usize, u16_at(buf, fields + 2) as usize, u32_at(buf, fields + 4) as usize)
        }
        3 => {
            if buf.len() < V3_HEADER_LEN {
                bail!("truncated WAD v3.{min} header");
            }
            (V3_HEADER_LEN, 32, u32_at(buf, 268) as usize)
        }
        _ => bail!("unsupported WAD version {maj}.{min}"),
    };
    if entry_size < 21 {
        bail!("WAD v{maj}.{min} TOC entry size {entry_size} is too small");
    }
    let Some(toc) = count.checked_mul(entry_size).and_then(|n| buf.get(toc_off..toc_off.checked_add(n)?)) else {
        bail!("truncated WAD v{maj}.{min} TOC ({count} entries of {entry_size} B at {toc_off})");
    };
    let entries = toc.chunks_exact(entry_size).map(|e| WadTocEntry {
        path_hash: u64_at(e, 0),
        offset: u32_at(e, 8) as usize,
        csz: u32_at(e, 12) as usize,
        usz: u32_at(e, 16),
        kind: e[20] & 0x0F,
    });
    Ok(((maj, min), entries.collect()))
}

/// Decode the stored bytes of one WAD entry into its uncompressed payload.
///
/// A redirect to another file on disk carries no payload and cannot be installed, so it is an error, like
/// any unknown kind. The decoded length must equal the TOC's uncompressed size, otherwise the entry is
/// reported as corrupt. Decompression stops one byte past `usz`, so a stream that inflates further (a
/// bomb) costs no more than `usz`.
pub(super) fn decode_wad_entry(kind: u8, stored: &[u8], usz: u32) -> Result<Vec<u8>> {
    let len = usz as u64;
    let data = match kind {
        TYPE_RAW => stored.to_vec(),
        TYPE_GZIP => read_capped(flate2::read::GzDecoder::new(stored), len).context("gzip decompression failed")?,
        TYPE_LINK => {
            // u32 length + target path (best effort, for the message only)
            let target = stored
                .get(..4)
                .and_then(|n| stored[4..].get(..u32_at(n, 0) as usize))
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .unwrap_or_default();
            bail!("entry is a redirect (type 2) to {target:?}, which has no data to install")
        }
        TYPE_ZSTD => match zstd_at_once(stored, len) {
            Some(v) => v,
            None => {
                let dec = zstd::stream::read::Decoder::new(stored).context("zstd decoder init failed")?;
                read_capped(dec, len).context("zstd decompression failed")?
            }
        },
        TYPE_ZSTD_MULTI => decode_zstd_subchunks(stored, usz as usize),
        other => bail!("unknown WAD entry type {other}"),
    };
    if data.len() as u64 != len {
        bail!("decoded size {} B does not match the TOC size {usz} B (type {kind})", size_found(data.len(), len));
    }
    Ok(data)
}

/// Type-4 entries are a concatenation of independently stored subchunks: each is a zstd frame,
/// or the raw bytes when compression did not help. Walk frame by frame; bytes that do not start
/// a decodable zstd frame are copied verbatim up to the next frame magic. The caller checks the
/// total against the TOC size, so a mis-split can only produce an error, never wrong data of the
/// right length (short of a raw subchunk containing a complete valid zstd frame). Never decodes
/// more than one byte past `usz`.
fn decode_zstd_subchunks(stored: &[u8], usz: usize) -> Vec<u8> {
    const FRAME_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
    let mut out = Vec::with_capacity(usz.min(64 << 20));
    let mut rest = stored;
    while !rest.is_empty() && out.len() <= usz {
        if rest.starts_with(&FRAME_MAGIC) {
            if let Ok(frame) = zstd::zstd_safe::find_frame_compressed_size(rest) {
                let before = out.len();
                let room = (usz + 1 - before) as u64;
                let decoded =
                    zstd::stream::read::Decoder::new(&rest[..frame]).and_then(|d| d.take(room).read_to_end(&mut out));
                if decoded.is_ok() {
                    rest = &rest[frame..];
                    continue;
                }
                out.truncate(before);
            }
        }
        // Stored (uncompressed) subchunk: copy up to the next zstd frame magic or the end.
        let next = rest[1..].windows(4).position(|w| w == FRAME_MAGIC).map_or(rest.len(), |i| 1 + i);
        out.extend_from_slice(&rest[..next]);
        rest = &rest[next..];
    }
    out
}

/// Add every entry of the WAD `buf`, named `wad_name`, to `out`. `known_paths` gives the paths of the
/// hashes the archive's author listed.
pub(super) fn unpack_embedded_wad(
    wad_name: &str,
    buf: &[u8],
    known_paths: &HashMap<u64, String>,
    out: &mut Entries,
    budget: &mut SizeBudget,
) -> Result<()> {
    let ((maj, min), toc) = parse_wad_toc(buf)?;
    let label = |path_hash: u64| match known_paths.get(&path_hash) {
        Some(p) => format!("{wad_name} (WAD v{maj}.{min}) entry {path_hash:016x} ({p})"),
        None => format!("{wad_name} (WAD v{maj}.{min}) entry {path_hash:016x}"),
    };

    let mut stored: Vec<&[u8]> = Vec::with_capacity(toc.len());
    for e in &toc {
        let Some(bytes) = buf.get(e.offset..e.offset + e.csz) else {
            bail!("{}: data [{}..+{}] lies outside the {} B archive", label(e.path_hash), e.offset, e.csz, buf.len());
        };
        budget.take(e.usz as u64, &label(e.path_hash))?;
        stored.push(bytes);
    }
    let decoded: Vec<Vec<u8>> = toc
        .par_iter()
        .zip(&stored)
        .map(|(e, bytes)| decode_wad_entry(e.kind, bytes, e.usz).with_context(|| label(e.path_hash)))
        .collect::<Result<_>>()?;
    for (e, data) in toc.iter().zip(decoded) {
        let path_hash = e.path_hash;
        let path_hint = known_paths.get(&path_hash).cloned();
        out.push(ModEntry { wad: wad_name.to_string(), path_hash, path_hint, data }, label(path_hash))?;
    }
    Ok(())
}
