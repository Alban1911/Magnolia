//! The reference tables of [`super::refs`] kept on disk between runs.

use super::refs::{RefRow, RefTable, WadRefs};
use super::GameIndex;
use crate::game::livecheck::ContainerStore;
use anyhow::Result;
use std::path::{Path, PathBuf};
use xxhash_rust::xxh3::xxh3_64;

/// Version of the reference scanners ([`super::scan`]): part of every cache key.
const REF_SCAN_VERSION: u32 = 4;

const REF_CACHE_MAGIC: &[u8; 8] = b"MGREFS03";

/// Folder of a persistent per-WAD cache (`refs`, `objs`, …) next to the container cache of the
/// state folder ([`ContainerStore`]), `None` (memory only) when no state folder is set. Entries
/// are keyed by the WAD's TOC (data checksums included), so a patched or modified WAD never reuses
/// a stale entry.
pub(super) fn cache_subdir(sub: &str) -> Option<PathBuf> {
    ContainerStore::global().dir().map(|d| d.join(sub))
}

fn ref_cache_dir() -> Option<PathBuf> {
    cache_subdir("refs")
}

pub(super) fn ref_cache_prefix(name: &str) -> String {
    format!("{}-", name.replace(['/', '\\'], "_"))
}

fn ref_cache_file(name: &str, key: u64) -> String {
    format!("{}{key:016x}.refs", ref_cache_prefix(name))
}

impl GameIndex {
    /// Read the cached references of WAD `id` from disk if present, without computing them.
    pub(super) fn read_cached_refs(&self, id: u16) -> Result<Option<WadRefs>> {
        let Some(dir) = ref_cache_dir() else { return Ok(None) };
        let name = &self.wads[id as usize].name.file_lower;
        let key = self.ref_cache_key(id)?;
        Ok(std::fs::read(dir.join(ref_cache_file(name, key))).ok().and_then(|b| decode_refs(&b)))
    }

    /// The references of WAD `id` from the cache folder, else computed (and stored there when they are
    /// known to be the stock ones).
    pub(super) fn cached_refs(&self, id: u16) -> Result<WadRefs> {
        let name = &self.wads[id as usize].name.file_lower;
        let dir = ref_cache_dir();
        let key = match &dir {
            Some(_) => Some(self.ref_cache_key(id)?),
            None => None,
        };
        if let (Some(d), Some(k)) = (&dir, key) {
            if let Some(v) = std::fs::read(d.join(ref_cache_file(name, k))).ok().and_then(|b| decode_refs(&b)) {
                return Ok(v);
            }
        }
        let v = self.compute_refs(id)?;
        if let (Some(d), Some(k), true) = (&dir, key, self.stock[id as usize]) {
            // Best effort: a cache that cannot be written is recomputed next time.
            let _ = store_refs(d, name, k, &v);
        }
        Ok(v)
    }

    /// Key of a TOC-derived cache of WAD `id`: the scanner `version` and every TOC entry (with its
    /// data checksum).
    pub(super) fn toc_cache_key(&self, id: u16, version: u32) -> Result<u64> {
        let toc = self.toc_id(id)?;
        let mut buf: Vec<u8> = Vec::with_capacity(toc.len() * 33 + 16);
        buf.extend_from_slice(&version.to_le_bytes());
        for e in toc.iter() {
            buf.extend_from_slice(&e.path_hash.to_le_bytes());
            buf.extend_from_slice(&e.off.to_le_bytes());
            buf.extend_from_slice(&e.csz.to_le_bytes());
            buf.extend_from_slice(&e.usz.to_le_bytes());
            buf.push(e.typ);
            buf.extend_from_slice(&e.checksum.to_le_bytes());
        }
        Ok(xxhash_rust::xxh3::xxh3_64(&buf))
    }

    /// Key of the reference cache of WAD `id`: the scanner version and every TOC entry (with its data
    /// checksum).
    fn ref_cache_key(&self, id: u16) -> Result<u64> {
        self.toc_cache_key(id, REF_SCAN_VERSION)
    }
}

/// The three tables as they are in memory (counts of files and references, then the arrays), then a
/// checksum.
pub(super) fn encode_refs(refs: &WadRefs) -> Vec<u8> {
    let tables = [&refs.bins, &refs.fixed, &refs.banks];
    let mut o: Vec<u8> = Vec::with_capacity(
        16 + tables.iter().map(|t| 8 + t.files.len() * 17 + (t.refs.len() + t.exact.len()) * 8).sum::<usize>(),
    );
    o.extend_from_slice(REF_CACHE_MAGIC);
    for t in tables {
        o.extend_from_slice(&(t.files.len() as u32).to_le_bytes());
        o.extend_from_slice(&(t.refs.len() as u32).to_le_bytes());
        for f in &t.files {
            o.extend_from_slice(&f.path_hash.to_le_bytes());
            o.extend_from_slice(&f.start.to_le_bytes());
            o.extend_from_slice(&f.len.to_le_bytes());
            o.push(f.complete as u8);
        }
        for w in t.refs.iter().chain(&t.exact) {
            o.extend_from_slice(&w.to_le_bytes());
        }
    }
    let ck = xxh3_64(&o);
    o.extend_from_slice(&ck.to_le_bytes());
    o
}

pub(super) fn decode_refs(b: &[u8]) -> Option<WadRefs> {
    if b.len() < 16 || &b[..8] != REF_CACHE_MAGIC {
        return None;
    }
    let (body, ck) = b.split_at(b.len() - 8);
    if xxh3_64(body) != u64::from_le_bytes(ck.try_into().ok()?) {
        return None;
    }
    let mut rest = &body[8..];
    let mut table = || decode_table(&mut rest);
    let refs = WadRefs { bins: table()?, fixed: table()?, banks: table()? };
    rest.is_empty().then_some(refs)
}

fn decode_table(rest: &mut &[u8]) -> Option<RefTable> {
    let u32_at = |s: &[u8]| u32::from_le_bytes(s[..4].try_into().unwrap());
    let u64_at = |s: &[u8]| u64::from_le_bytes(s[..8].try_into().unwrap());
    let (counts, body) = rest.split_at_checked(8)?;
    let (files, refs) = (u32_at(counts) as usize, u32_at(&counts[4..]) as usize);
    let (rows, body) = body.split_at_checked(files.checked_mul(17)?)?;
    let words = refs.checked_add(refs.div_ceil(64))?.checked_mul(8)?;
    let (words, after) = body.split_at_checked(words)?;
    *rest = after;
    let files: Vec<RefRow> = rows
        .chunks_exact(17)
        .map(|r| RefRow { path_hash: u64_at(r), start: u32_at(&r[8..]), len: u32_at(&r[12..]), complete: r[16] != 0 })
        .collect();
    if files.iter().any(|f| f.start as usize + f.len as usize > refs) {
        return None;
    }
    let (refs, exact) = words.split_at(refs * 8);
    let all = |s: &[u8]| s.chunks_exact(8).map(u64_at).collect::<Vec<u64>>();
    Some(RefTable { files, refs: all(refs), exact: all(exact) })
}

/// Write the cache entry atomically (temporary file, then rename) and drop older entries of the
/// same WAD.
fn store_refs(dir: &Path, name: &str, key: u64, v: &WadRefs) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let file = ref_cache_file(name, key);
    let tmp = dir.join(format!("{file}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, encode_refs(v))?;
    std::fs::rename(&tmp, dir.join(&file))?;
    let prefix = ref_cache_prefix(name);
    for ent in std::fs::read_dir(dir)?.flatten() {
        let n = ent.file_name().to_string_lossy().into_owned();
        if n.starts_with(&prefix) && n.ends_with(".refs") && n != file {
            let _ = std::fs::remove_file(ent.path());
        }
    }
    Ok(())
}
