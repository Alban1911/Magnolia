//! Per-WAD index of the PROP object hashes declared by each stock BIN, for resolving `entries:`
//! selectors in `game_data.yaml`. Kept on disk separately from `refs/` so existing reference caches
//! stay valid.

use super::ahead::reads;
use super::ref_cache::{cache_subdir, ref_cache_prefix};
use super::GameIndex;
use crate::formats::propbin::declared_object_hashes;
use crate::formats::wad::{self, TocEntry};
use crate::game::livecheck::is_tft_wad;
use crate::log;
use crate::progress::Progress;
use anyhow::{Context, Result};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;
use xxhash_rust::xxh3::xxh3_64;

const OBJ_SCAN_VERSION: u32 = 1;
const OBJ_CACHE_MAGIC: &[u8; 8] = b"MGOBJS01";
const LARGE: u32 = 256 << 10;

/// Objects declared by every PROP/PTCH BIN of one installed WAD: `(object_hash, bin_path_hash)`,
/// sorted and deduplicated for binary-search lookup.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct WadObjects {
    pub(super) entries: Vec<(u32, u64)>,
}

fn obj_cache_file(name: &str, key: u64) -> String {
    format!("{}{key:016x}.objs", ref_cache_prefix(name))
}

impl GameIndex {
    /// Stock BINs across the install (excluding `excluded` WADs) that declare any object hash in
    /// `objects`. Returns `object_hash -> sorted, deduplicated declaring bin_path_hashes`.
    pub fn bins_declaring(&self, objects: &HashSet<u32>, excluded: &[&str]) -> Result<HashMap<u32, Vec<u64>>> {
        if objects.is_empty() {
            return Ok(HashMap::new());
        }
        let excluded_ids: HashSet<u16> = excluded.iter().filter_map(|w| self.id_of(w)).collect();
        let ids: Vec<u16> = (0..self.wads.len() as u16)
            .filter(|&id| !excluded_ids.contains(&id) && !is_tft_wad(&self.wads[id as usize].rel))
            .collect();

        let uncached: Vec<u16> = ids.iter().copied().filter(|&id| self.objects[id as usize].get().is_none()).collect();
        if uncached.len() > 1 {
            let total: u64 = uncached.iter().map(|&id| self.wads[id as usize].size).sum();
            let progress = Progress::start("Indexing game data objects", total);
            let start = Instant::now();
            uncached.par_iter().for_each(|&id| {
                let _ = self.wad_objects(id);
                progress.add(self.wads[id as usize].size);
            });
            if start.elapsed().as_millis() >= 100 {
                log::info(format!("indexed game data objects in {:.1} s", start.elapsed().as_secs_f64()));
            }
        }

        let per: Vec<Result<Vec<(u32, u64)>>> = ids
            .par_iter()
            .map(|&id| {
                let objs = self.wad_objects(id)?;
                let mut hits = Vec::new();
                for &obj in objects {
                    let i = objs.entries.partition_point(|&(o, _)| o < obj);
                    for &(o, bin) in &objs.entries[i..] {
                        if o != obj {
                            break;
                        }
                        hits.push((o, bin));
                    }
                }
                Ok(hits)
            })
            .collect();
        let mut out: HashMap<u32, Vec<u64>> = HashMap::new();
        for r in per {
            for (o, bin) in r? {
                out.entry(o).or_default().push(bin);
            }
        }
        for bins in out.values_mut() {
            bins.sort_unstable();
            bins.dedup();
        }
        Ok(out)
    }

    fn wad_objects(&self, id: u16) -> Result<&WadObjects> {
        let slot = &self.objects[id as usize];
        if let Some(v) = slot.get() {
            return Ok(v);
        }
        let v = self.cached_objects(id)?;
        Ok(slot.get_or_init(|| v))
    }

    fn cached_objects(&self, id: u16) -> Result<WadObjects> {
        let name = &self.wads[id as usize].name.file_lower;
        let dir = cache_subdir("objs");
        let key = match &dir {
            Some(_) => Some(self.toc_cache_key(id, OBJ_SCAN_VERSION)?),
            None => None,
        };
        if let (Some(d), Some(k)) = (&dir, key) {
            if let Some(v) = std::fs::read(d.join(obj_cache_file(name, k))).ok().and_then(|b| decode_objects(&b)) {
                return Ok(v);
            }
        }
        let v = self.compute_objects(id)?;
        if let (Some(d), Some(k), true) = (&dir, key, self.stock[id as usize]) {
            let _ = store_objects(d, name, k, &v);
        }
        Ok(v)
    }

    /// Known BIN path hashes of WAD `id` if its reference table is already in memory or in the
    /// on-disk `refs/` cache (avoids scanning non-BIN entries when refs are cached, and avoids
    /// computing full reference tables when they are not).
    fn known_bin_hashes(&self, id: u16) -> Result<Option<Vec<u64>>> {
        if let Some(r) = self.refs[id as usize].get() {
            return Ok(Some(r.bins.iter().map(|b| b.bin_path_hash).collect()));
        }
        Ok(self.read_cached_refs(id)?.map(|r| r.bins.iter().map(|b| b.bin_path_hash).collect()))
    }

    fn compute_objects(&self, id: u16) -> Result<WadObjects> {
        let toc = self.toc_id(id)?;
        let known = self.known_bin_hashes(id)?;
        if known.as_ref().is_some_and(Vec::is_empty) {
            return Ok(WadObjects::default());
        }

        let may_be_bin =
            |e: &&TocEntry| matches!(e.typ, wad::TYPE_RAW | wad::TYPE_ZSTD | wad::TYPE_ZSTD_MULTI) && e.usz >= 8;
        let candidates: Vec<&TocEntry> = match &known {
            Some(bins) => bins.iter().filter_map(|&h| toc.get(h)).collect(),
            None => toc.iter().filter(may_be_bin).collect(),
        };
        // Each chunk once, with the paths that share it.
        let mut first_at: HashMap<u32, usize> = HashMap::new();
        let mut unique: Vec<(&TocEntry, Vec<u64>)> = Vec::new();
        for e in candidates {
            let at = *first_at.entry(e.off).or_insert(unique.len());
            if at == unique.len() {
                unique.push((e, Vec::new()));
            }
            unique[at].1.push(e.path_hash);
        }
        if unique.is_empty() {
            return Ok(WadObjects::default());
        }
        unique.sort_unstable_by_key(|(e, _)| e.off);

        let reader = self.reader_id(id)?;
        let only_bins = known.is_some();
        let wanted = |(e, _): &(&TocEntry, Vec<u64>)| {
            let size = if !only_bins && e.csz > LARGE { wad::HEAD_SIZE } else { e.csz };
            e.off as u64..e.off as u64 + size as u64
        };
        let scanned: Vec<Result<Vec<u32>>> = reads(unique.iter().map(wanted))
            .into_par_iter()
            .flat_map_iter(|(read, of)| {
                let ahead = reader.ahead(read);
                unique[of]
                    .iter()
                    .map(|(e, _)| {
                        if !only_bins {
                            let head = reader.head_from(&ahead, e, 8)?;
                            if !head.starts_with(b"PROP") && !head.starts_with(b"PTCH") {
                                return Ok(Vec::new());
                            }
                        }
                        let bytes = reader.entry_from(&ahead, e)?;
                        Ok(declared_object_hashes(&bytes).unwrap_or_default())
                    })
                    .collect::<Vec<_>>()
            })
            .collect();

        let mut entries = Vec::new();
        for ((e, bin_hashes), objs) in unique.into_iter().zip(scanned) {
            let objs = objs.with_context(|| {
                format!("scanning {:016x} of {} for declared objects", e.path_hash, self.wads[id as usize].rel)
            })?;
            for obj in objs {
                for &bin in &bin_hashes {
                    entries.push((obj, bin));
                }
            }
        }
        entries.sort_unstable();
        entries.dedup();
        entries.shrink_to_fit();
        Ok(WadObjects { entries })
    }
}

pub(super) fn encode_objects(objs: &WadObjects) -> Vec<u8> {
    let mut o = Vec::with_capacity(20 + objs.entries.len() * 12);
    o.extend_from_slice(OBJ_CACHE_MAGIC);
    o.extend_from_slice(&(objs.entries.len() as u32).to_le_bytes());
    for &(obj, bin) in &objs.entries {
        o.extend_from_slice(&obj.to_le_bytes());
        o.extend_from_slice(&bin.to_le_bytes());
    }
    let ck = xxh3_64(&o);
    o.extend_from_slice(&ck.to_le_bytes());
    o
}

pub(super) fn decode_objects(b: &[u8]) -> Option<WadObjects> {
    if b.len() < 20 || &b[..8] != OBJ_CACHE_MAGIC {
        return None;
    }
    let (body, ck) = b.split_at(b.len() - 8);
    if xxh3_64(body) != u64::from_le_bytes(ck.try_into().ok()?) {
        return None;
    }
    let count = u32::from_le_bytes(body[8..12].try_into().ok()?) as usize;
    let rows = &body[12..];
    if rows.len() != count.checked_mul(12)? {
        return None;
    }
    let entries = rows
        .as_chunks::<12>()
        .0
        .iter()
        .map(|r| {
            let obj = u32::from_le_bytes(r[..4].try_into().unwrap());
            let bin = u64::from_le_bytes(r[4..12].try_into().unwrap());
            (obj, bin)
        })
        .collect();
    Some(WadObjects { entries })
}

fn store_objects(dir: &Path, name: &str, key: u64, v: &WadObjects) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let file = obj_cache_file(name, key);
    let tmp = dir.join(format!("{file}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, encode_objects(v))?;
    std::fs::rename(&tmp, dir.join(&file))?;
    let prefix = ref_cache_prefix(name);
    for ent in std::fs::read_dir(dir)?.flatten() {
        let n = ent.file_name().to_string_lossy().into_owned();
        if n.starts_with(&prefix) && n.ends_with(".objs") && n != file {
            let _ = std::fs::remove_file(ent.path());
        }
    }
    Ok(())
}
