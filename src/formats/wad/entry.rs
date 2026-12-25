//! The stored chunks of a WAD: read, decoded whole, or only their first bytes.

use super::*;
use crate::formats::u32_at;
use anyhow::{bail, Context, Result};
use std::cell::RefCell;
use std::io::Read;

/// Where the bytes of a WAD come from.
pub trait ReadAt {
    /// Fill `buf` with what is at `offset`.
    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()>;
}

impl ReadAt for File {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
        read_exact_at(self, buf, offset)
    }
}

/// A WAD with a part of it read ahead: many small entries next to each other cost one read.
pub struct ReadAhead<'a> {
    file: &'a File,
    start: u64,
    bytes: Vec<u8>,
}

impl<'a> ReadAhead<'a> {
    /// `file` with the bytes `range` at hand. None are when they can't be read: whoever asks for them gets the
    /// error.
    pub fn new(file: &'a File, range: std::ops::Range<u64>) -> Self {
        let mut bytes = vec![0u8; (range.end - range.start) as usize];
        if read_exact_at(file, &mut bytes, range.start).is_err() {
            bytes.clear();
        }
        ReadAhead { file, start: range.start, bytes }
    }
}

impl ReadAt for ReadAhead<'_> {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
        let here = offset.checked_sub(self.start).and_then(|at| self.bytes.get(at as usize..at as usize + buf.len()));
        match here {
            Some(bytes) => buf.copy_from_slice(bytes),
            None => read_exact_at(self.file, buf, offset)?,
        }
        Ok(())
    }
}

/// Read the stored (still compressed) chunk bytes of `e` from an open WAD file.
pub fn read_raw_from(file: &impl ReadAt, e: &TocEntry) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; e.csz as usize];
    file.read_at(&mut buf, e.off as u64)
        .with_context(|| format!("cannot read chunk {:016x} ({} B at {})", e.path_hash, e.csz, e.off))?;
    Ok(buf)
}

/// Read and decode entry `e` from an open WAD file (see [`decode`] for `subchunks`).
pub fn read_entry_from(file: &impl ReadAt, e: &TocEntry, subchunks: Option<&[SubChunk]>) -> Result<Vec<u8>> {
    let raw = read_raw_from(file, e)?;
    decode(&raw, e, subchunks)
}

/// One subchunk record of a WAD's `.subchunktoc` (16 B: `u32 csz, u32 usz, u64 checksum`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubChunk {
    /// Stored size; equal to `usz` means the subchunk is stored raw.
    pub csz: u32,
    /// Decoded size.
    pub usz: u32,
}

/// Path of the subchunk TOC entry Riot stores inside a WAD, derived from the WAD's path
/// relative to the Game folder: `DATA/FINAL/Champions/Ahri.wad.client` ->
/// `data/final/champions/ahri.wad.subchunktoc`. `None` if `wad_rel` does not end in `.wad.client`.
pub(super) fn subchunk_toc_path(wad_rel: &str) -> Option<String> {
    let low = wad_rel.replace('\\', "/").to_ascii_lowercase();
    low.strip_suffix(".wad.client").map(|s| format!("{s}.wad.subchunktoc"))
}

/// Read a WAD's own subchunk TOC. `Ok(None)` if the WAD has none (e.g. it has no type-4 entries, or
/// it is a container mounted under another WAD's name).
pub fn read_subchunk_toc(file: &File, toc: &Toc, wad_rel: &str) -> Result<Option<Vec<SubChunk>>> {
    let Some(e) = subchunk_toc_path(wad_rel).and_then(|p| toc.get(path_hash(&p))) else {
        return Ok(None);
    };
    let bytes = read_entry_from(file, e, None)?;
    Ok(Some(bytes.chunks_exact(16).map(|c| SubChunk { csz: u32_at(c, 0), usz: u32_at(c, 4) }).collect()))
}

/// The subchunk records of `e` if `subchunks` covers it consistently (sizes add up).
fn entry_subchunks<'a>(e: &TocEntry, subchunks: Option<&'a [SubChunk]>) -> Option<&'a [SubChunk]> {
    let start = e.first_subchunk as usize;
    let subs = subchunks?.get(start..start + e.subchunk_count as usize).filter(|s| !s.is_empty())?;
    let csum: u64 = subs.iter().map(|s| s.csz as u64).sum();
    let usum: u64 = subs.iter().map(|s| s.usz as u64).sum();
    (csum == e.csz as u64 && usum == e.usz as u64).then_some(subs)
}

/// Decode a stored chunk into the file's bytes, checking the decoded length against `e.usz`.
///
/// Types 0, 3 and 4 are supported. Type 4 is decoded per subchunk when `subchunks` (the WAD's
/// subchunk TOC) is given and consistent with `e`; otherwise as concatenated zstd frames, which
/// fails with a clear error if one of the subchunks is stored raw.
pub fn decode(raw: &[u8], e: &TocEntry, subchunks: Option<&[SubChunk]>) -> Result<Vec<u8>> {
    let usz = e.usz as usize;
    match e.typ {
        TYPE_RAW => {
            if raw.len() != usz {
                bail!("raw entry {:016x}: stored {} B but usz is {usz} B", e.path_hash, raw.len());
            }
            Ok(raw.to_vec())
        }
        TYPE_ZSTD => zstd_frames(raw, usz).with_context(|| format!("zstd entry {:016x}", e.path_hash)),
        TYPE_ZSTD_MULTI => {
            if raw.len() != e.csz as usize {
                bail!("type-4 entry {:016x}: got {} stored bytes, csz is {}", e.path_hash, raw.len(), e.csz);
            }
            let Some(subs) = entry_subchunks(e, subchunks) else {
                return zstd_frames(raw, usz).with_context(|| {
                    format!(
                        "type-4 entry {:016x} is not plain concatenated zstd frames (a subchunk may be stored raw; \
                         pass the WAD's subchunk TOC)",
                        e.path_hash
                    )
                });
            };
            let mut out = Vec::with_capacity(usz);
            let mut rest = raw;
            for (i, s) in subs.iter().enumerate() {
                let (part, after) = rest.split_at(s.csz as usize);
                rest = after;
                if s.csz == s.usz {
                    out.extend_from_slice(part);
                } else {
                    let dec = zstd_frames(part, s.usz as usize)
                        .with_context(|| format!("subchunk {i} of entry {:016x}", e.path_hash))?;
                    out.extend_from_slice(&dec);
                }
            }
            Ok(out)
        }
        TYPE_GZIP => bail!("entry {:016x} uses gzip storage (type 1), which is not supported", e.path_hash),
        TYPE_LINK => bail!("entry {:016x} is a file redirection (type 2), it has no content of its own", e.path_hash),
        t => bail!("entry {:016x} has unknown storage type {t}", e.path_hash),
    }
}

/// Decode one or more concatenated zstd frames (skippable frames allowed) into exactly `usz` bytes.
fn zstd_frames(raw: &[u8], usz: usize) -> Result<Vec<u8>> {
    // `ZSTD_decompressDCtx` handles concatenated and skippable frames; capacity usz + 1 lets us
    // detect content longer than declared.
    let out = zstd_decompress(raw, usz + 1).map_err(|err| anyhow::anyhow!("zstd decode failed: {err}"))?;
    if out.len() != usz {
        bail!("zstd data decoded to {} B, expected {usz} B", out.len());
    }
    Ok(out)
}

thread_local! {
    /// This thread's zstd decompressor: a new one for each of an install's 700,000 entries costs more
    /// than decoding most of them.
    static DECOMPRESSOR: RefCell<Option<zstd::bulk::Decompressor<'static>>> = const { RefCell::new(None) };
}

/// The zstd frames of `raw`, which may decode to at most `cap` bytes.
pub(crate) fn zstd_decompress(raw: &[u8], cap: usize) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(cap);
    DECOMPRESSOR.with_borrow_mut(|d| {
        if d.is_none() {
            *d = Some(zstd::bulk::Decompressor::new()?);
        }
        d.as_mut().expect("just made").decompress_to_buffer(raw, &mut out)
    })?;
    Ok(out)
}

/// The decoded first block (128 KB at most) of the zstd frame `raw` starts with. `Some(Err(n))`: it takes
/// the first `n` bytes of the chunk, more than `raw` has. `None`: not a plain frame.
///
/// A frame's first block refers to nothing before it, so it decodes as a frame of its own, without the
/// buffer of the whole content a streaming decoder would allocate.
pub(super) fn zstd_first_block(raw: &[u8]) -> Option<Result<Vec<u8>, usize>> {
    const BLOCK_MAX: usize = 128 << 10;
    let descriptor = *raw.strip_prefix(&[0x28, 0xB5, 0x2F, 0xFD])?.first()?;
    // Reserved bit, or a dictionary.
    if descriptor & 0b1011 != 0 {
        return None;
    }
    let single_segment = descriptor & 0x20 != 0;
    let content_size = match descriptor >> 6 {
        0 => single_segment as usize,
        n => 1 << n,
    };
    let start = 5 + !single_segment as usize + content_size;
    let head = raw.get(start..start + 3)?;
    let header = u32::from_le_bytes([head[0], head[1], head[2], 0]);
    let (kind, size) = ((header >> 1) & 3, (header >> 3) as usize);
    // A run is stored as its one byte.
    let stored = if kind == 1 { 1 } else { size };
    if kind == 3 || size > BLOCK_MAX {
        return None;
    }
    let Some(block) = raw.get(start + 3..start + 3 + stored) else { return Some(Err(start + 3 + stored)) };
    // No content size, no checksum, a window of 128 KB, and this block as the last one.
    let mut one = Vec::with_capacity(9 + stored);
    one.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD, 0, 7 << 3]);
    one.extend_from_slice(&(header | 1).to_le_bytes()[..3]);
    one.extend_from_slice(block);
    zstd_decompress(&one, BLOCK_MAX).ok().map(Ok)
}

/// `Read` adapter over a byte range of a shared file using positional reads.
struct RangeReader<'a, F> {
    file: &'a F,
    pos: u64,
    end: u64,
}

impl<F: ReadAt> Read for RangeReader<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = ((self.end - self.pos) as usize).min(buf.len());
        self.file.read_at(&mut buf[..n], self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

/// How much of a compressed entry is read to decode its first block: most are smaller.
pub const HEAD_SIZE: u32 = 24 << 10;

/// Decode only the first `n` bytes of entry `e` (fewer if the file is shorter), reading as little
/// of the chunk as possible. Used to sniff file magics (e.g. find PROP BINs) without decoding
/// whole textures. Type 4 entries whose first subchunk is stored raw are handled when
/// `subchunks` is given.
pub fn read_head_from(file: &impl ReadAt, e: &TocEntry, n: usize, subchunks: Option<&[SubChunk]>) -> Result<Vec<u8>> {
    let want = n.min(e.usz as usize);
    let first_raw = match e.typ {
        TYPE_RAW => true,
        TYPE_ZSTD_MULTI => entry_subchunks(e, subchunks).is_some_and(|s| s[0].csz == s[0].usz),
        TYPE_ZSTD => false,
        _ => bail!("entry {:016x}: cannot sniff storage type {}", e.path_hash, e.typ),
    };
    if first_raw {
        let mut buf = vec![0u8; want];
        file.read_at(&mut buf, e.off as u64)?;
        return Ok(buf);
    }
    let mut raw = vec![0u8; e.csz.min(HEAD_SIZE) as usize];
    file.read_at(&mut raw, e.off as u64)?;
    let mut first = zstd_first_block(&raw);
    if let Some(Err(needed)) = first {
        let have = raw.len();
        raw.resize(needed.clamp(have, e.csz as usize), 0);
        file.read_at(&mut raw[have..], e.off as u64 + have as u64)?;
        first = zstd_first_block(&raw);
    }
    if let Some(Ok(mut block)) = first {
        if block.len() >= want {
            block.truncate(want);
            return Ok(block);
        }
    }
    // Several short frames, or a frame that starts with an empty block.
    let chunk = RangeReader { file, pos: e.off as u64, end: e.off as u64 + e.csz as u64 };
    let buffered = std::io::BufReader::with_capacity(16 * 1024, chunk);
    let mut head = Vec::with_capacity(want);
    zstd::stream::read::Decoder::with_buffer(buffered)?.take(want as u64).read_to_end(&mut head)?;
    Ok(head)
}
