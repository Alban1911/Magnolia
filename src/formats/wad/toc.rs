//! The table of contents of a WAD.

use super::V3_HEADER_LEN;
use crate::formats::{u16_at, u32_at, u64_at};
use anyhow::{bail, Context, Result};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// One table-of-contents entry. Field widths mirror the on-disk format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TocEntry {
    /// `xxh64(lowercase path)`.
    pub path_hash: u64,
    /// Absolute byte offset of the chunk in the WAD file.
    pub off: u32,
    /// Stored (compressed) size of the chunk.
    pub csz: u32,
    /// Decoded size of the file.
    pub usz: u32,
    /// Storage type (see the `TYPE_*` constants).
    pub typ: u8,
    /// Number of subchunks (type 4 only; 0 otherwise and for v1/v2).
    pub subchunk_count: u8,
    /// Riot's "duplicate" flag: the chunk bytes are shared with another entry (same offset).
    pub duplicate: bool,
    /// Index of the first subchunk in the WAD's subchunk TOC (type 4 only).
    pub first_subchunk: u16,
    /// Chunk checksum (v3.4: XXH3-64 of the stored chunk bytes; v3.1-3.3: XXH64; v2: SHA-256
    /// prefix; v1: 0). Magnolia's slot alignment keeps this value unchanged.
    pub checksum: u64,
}

/// Parsed table of contents: entries in file order plus a hash lookup.
#[derive(Debug, Clone)]
pub struct Toc {
    /// `(major, minor)` WAD version.
    pub version: (u8, u8),
    entries: Vec<TocEntry>,
    /// The entries sorted by hash, when they are not in the file (Riot's are).
    by_hash: Option<Vec<u32>>,
}

impl Toc {
    /// Build a TOC from already parsed entries (keeps the first entry for a repeated hash).
    pub fn from_entries(version: (u8, u8), entries: Vec<TocEntry>) -> Self {
        let by_hash = (!entries.is_sorted_by_key(|e| e.path_hash)).then(|| {
            let mut v: Vec<u32> = (0..entries.len() as u32).collect();
            v.sort_by_key(|&i| entries[i as usize].path_hash);
            v
        });
        Self { version, entries, by_hash }
    }

    /// Parse a TOC from the beginning of a WAD held in memory (e.g. a WAD embedded in a mod).
    pub fn parse(mut bytes: &[u8]) -> Result<Self> {
        Self::read_from(&mut bytes)
    }

    /// Parse a TOC from a reader positioned at the start of a WAD.
    pub fn read_from(r: &mut impl Read) -> Result<Self> {
        let (version, entries) = read_entries(r)?;
        Ok(Self::from_entries(version, entries))
    }

    /// Entries in file (TOC) order.
    pub fn entries(&self) -> &[TocEntry] {
        &self.entries
    }

    /// Iterate entries in file (TOC) order.
    pub fn iter(&self) -> std::slice::Iter<'_, TocEntry> {
        self.entries.iter()
    }

    /// Look up an entry by path hash.
    pub fn get(&self, path_hash: u64) -> Option<&TocEntry> {
        let e = match &self.by_hash {
            None => self.entries.get(self.entries.partition_point(|e| e.path_hash < path_hash)),
            Some(v) => v
                .get(v.partition_point(|&i| self.entries[i as usize].path_hash < path_hash))
                .map(|&i| &self.entries[i as usize]),
        };
        e.filter(|e| e.path_hash == path_hash)
    }

    /// True if the WAD contains `path_hash`.
    pub fn contains(&self, path_hash: u64) -> bool {
        self.get(path_hash).is_some()
    }

    /// Number of entries.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Read the TOC of a WAD file on disk.
pub fn read_toc(path: &Path) -> Result<Toc> {
    let f = File::open(path).with_context(|| format!("cannot open WAD {}", path.display()))?;
    let mut r = std::io::BufReader::with_capacity(1 << 20, f);
    Toc::read_from(&mut r).with_context(|| format!("cannot read TOC of {}", path.display()))
}

fn read_entries(r: &mut impl Read) -> Result<((u8, u8), Vec<TocEntry>)> {
    let mut head = [0u8; V3_HEADER_LEN];
    r.read_exact(&mut head[..4]).context("truncated WAD header")?;
    if &head[..2] != b"RW" {
        bail!("not a WAD file (bad magic)");
    }
    let (major, minor) = (head[2], head[3]);
    let header_len = match major {
        3 => V3_HEADER_LEN,
        2 => 104,
        1 => 12,
        _ => bail!("unsupported WAD version {major}.{minor}"),
    };
    r.read_exact(&mut head[4..header_len]).with_context(|| format!("truncated WAD v{major} header"))?;
    let (toc_start, entry_size, count) = if major == 3 {
        (V3_HEADER_LEN, 32, u32_at(&head, 268) as usize)
    } else {
        // The last 8 bytes of the header.
        let at = header_len - 8;
        let entry_size = u16_at(&head, at + 2) as usize;
        if entry_size != if major == 2 { 32 } else { 24 } {
            bail!("unsupported WAD v{major} TOC entry size {entry_size}");
        }
        (u16_at(&head, at) as usize, entry_size, u32_at(&head, at + 4) as usize)
    };
    // The start is absolute; there may be a gap between the header and the TOC.
    let Some(gap) = toc_start.checked_sub(header_len) else {
        bail!("WAD v{major}.{minor} TOC start {toc_start} overlaps its header");
    };
    r.read_exact(&mut vec![0u8; gap]).context("truncated WAD before TOC")?;
    if count > 16_000_000 {
        bail!("implausible WAD entry count {count}");
    }
    let mut raw = vec![0u8; count * entry_size];
    r.read_exact(&mut raw).context("truncated WAD TOC")?;
    let entries = raw.chunks_exact(entry_size).map(|e| TocEntry {
        path_hash: u64_at(e, 0),
        off: u32_at(e, 8),
        csz: u32_at(e, 12),
        usz: u32_at(e, 16),
        typ: e[20] & 0x0F,
        subchunk_count: if major == 3 { e[20] >> 4 } else { 0 },
        duplicate: e[21] != 0,
        first_subchunk: if major == 3 { u16_at(e, 22) } else { 0 },
        checksum: if entry_size == 32 { u64_at(e, 24) } else { 0 },
    });
    Ok(((major, minor), entries.collect()))
}
