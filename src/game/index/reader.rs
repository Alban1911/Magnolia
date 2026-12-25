//! Reading the stock entries of installed WADs.

use super::GameIndex;
use crate::formats::u32_at;
use crate::formats::wad::{self, ReadAhead, ReadAt, SubChunk, TocEntry};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs::File;
use std::ops::Range;
use std::sync::{Arc, RwLock};

/// An open installed WAD ([`GameIndex::reader`]): decoded entries and decoded heads (magic
/// sniffing) of its stock content. A chunk an active mod overwrote is read from its original bytes
/// ([`GameIndex::with_original_chunks`]); everything else from the file (positional reads, so one
/// reader serves parallel iterators).
pub struct WadReader<'a> {
    index: &'a GameIndex,
    id: u16,
    file: File,
    subs: Option<Arc<Vec<SubChunk>>>,
}

impl WadReader<'_> {
    fn subs(&self) -> Option<&[SubChunk]> {
        self.subs.as_deref().map(|v| v.as_slice())
    }

    fn rel(&self) -> &str {
        &self.index.wads[self.id as usize].rel
    }

    /// The WAD with the bytes `range` at hand, for [`WadReader::entry_from`] and
    /// [`WadReader::head_from`].
    pub(super) fn ahead(&self, range: Range<u64>) -> ReadAhead<'_> {
        ReadAhead::new(&self.file, range)
    }

    /// The decoded entry `e`.
    pub fn entry(&self, e: &TocEntry) -> Result<Vec<u8>> {
        self.entry_from(&self.file, e)
    }

    pub(super) fn entry_from(&self, file: &impl ReadAt, e: &TocEntry) -> Result<Vec<u8>> {
        match self.index.original(self.id, e) {
            Some(raw) => wad::decode(raw, e, self.subs())
                .with_context(|| format!("decoding the original bytes of {:016x} in {}", e.path_hash, self.rel())),
            None => wad::read_entry_from(file, e, self.subs())
                .with_context(|| format!("reading {:016x} from {}", e.path_hash, self.rel())),
        }
    }

    /// The first `n` decoded bytes of `e` (fewer if it is shorter), decoding as little as possible.
    pub fn head(&self, e: &TocEntry, n: usize) -> Result<Vec<u8>> {
        self.head_from(&self.file, e, n)
    }

    pub(super) fn head_from(&self, file: &impl ReadAt, e: &TocEntry, n: usize) -> Result<Vec<u8>> {
        match self.index.original(self.id, e) {
            Some(raw) => {
                let mut d = wad::decode(raw, e, self.subs())?;
                d.truncate(n);
                Ok(d)
            }
            None => wad::read_head_from(file, e, n, self.subs()),
        }
    }

    /// The Wwise bank `e` without the sounds in it, when it is stored as it is: they make up nearly all of
    /// a large one, and name nothing.
    pub(super) fn bank_from(&self, file: &impl ReadAt, e: &TocEntry) -> Result<Vec<u8>> {
        if e.typ != wad::TYPE_RAW || self.index.original(self.id, e).is_some() {
            return self.entry_from(file, e);
        }
        let mut bank = Vec::new();
        let (mut at, end) = (e.off as u64, e.off as u64 + e.csz as u64);
        while at + 8 <= end {
            let mut head = [0u8; 8];
            file.read_at(&mut head, at)?;
            let next = at + 8 + u32_at(&head, 4) as u64;
            if next > end {
                break;
            }
            if !head.starts_with(b"DATA") {
                let start = bank.len();
                bank.resize(start + (next - at) as usize, 0);
                file.read_at(&mut bank[start..], at)?;
            }
            at = next;
        }
        Ok(bank)
    }
}

/// [`GameIndex::reader`]s that stay open until this is dropped: opening a WAD costs more than reading a
/// small entry. Only for one step of a plan (an open WAD is in the way of whoever replaces it).
pub struct Readers<'a> {
    index: &'a GameIndex,
    open: RwLock<HashMap<u16, Arc<WadReader<'a>>>>,
}

impl<'a> Readers<'a> {
    /// The decoded entry `e` of `wad`.
    pub fn entry(&self, wad: &str, e: &TocEntry) -> Result<Vec<u8>> {
        let id = self.index.id_or_err(wad)?;
        let known = self.open.read().unwrap().get(&id).cloned();
        let reader = match known {
            Some(r) => r,
            None => {
                let r = Arc::new(self.index.reader_id(id)?);
                self.open.write().unwrap().entry(id).or_insert(r).clone()
            }
        };
        reader.entry(e)
    }

    /// Whether the entry `e` of `wad` holds exactly `data`.
    pub fn holds(&self, wad: &str, e: &TocEntry, data: &[u8]) -> bool {
        e.usz as usize == data.len() && self.entry(wad, e).is_ok_and(|stock| stock == data)
    }
}

impl GameIndex {
    /// The original stored bytes of `e` when a mod overwrote its chunk (see
    /// [`GameIndex::with_original_chunks`]).
    fn original(&self, id: u16, e: &TocEntry) -> Option<&[u8]> {
        self.originals.get(&(id, e.off)).map(|b| b.as_slice()).filter(|b| b.len() == e.csz as usize)
    }

    /// An open reader over an installed WAD's stock content (see [`WadReader`]): THE way to read
    /// entries of the install (one file handle, usable from parallel iterators).
    pub fn reader(&self, wad: &str) -> Result<WadReader<'_>> {
        self.reader_id(self.id_or_err(wad)?)
    }

    pub(super) fn reader_id(&self, id: u16) -> Result<WadReader<'_>> {
        let subs = self.subchunks_id(id)?;
        let rel = &self.wads[id as usize].rel;
        let file = File::open(self.abs(rel)).with_context(|| format!("cannot open {rel}"))?;
        Ok(WadReader { index: self, id, file, subs })
    }

    /// Read and decode one entry of an installed WAD (subchunk-aware for type 4). Chunks another
    /// mod overwrote are read from their original bytes ([`GameIndex::with_original_chunks`]).
    pub fn read_entry(&self, wad: &str, e: &TocEntry) -> Result<Vec<u8>> {
        self.reader(wad)?.entry(e)
    }

    /// Readers of the install's WADs for many entries of any of them (see [`Readers`]).
    pub fn readers(&self) -> Readers<'_> {
        Readers { index: self, open: Default::default() }
    }

    /// Read and decode the entry with `path_hash` from an installed WAD; `Ok(None)` if absent.
    pub fn read_hash(&self, wad: &str, path_hash: u64) -> Result<Option<Vec<u8>>> {
        let toc = self.toc(wad)?;
        match toc.get(path_hash) {
            Some(e) => self.read_entry(wad, e).map(Some),
            None => Ok(None),
        }
    }
}
