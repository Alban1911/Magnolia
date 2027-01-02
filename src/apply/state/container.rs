//! Container files, slot reads and writes, and the hashes files are recognized by.

use super::ReplacedWadBackup;
use crate::catalog::ContainerWad;
use crate::formats::rman::ensure_cached_wad;
use crate::formats::wad::{self, TocEntry};
use anyhow::{anyhow, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// `<state>/cache` (downloaded containers), `<state>/built` (container clones), `<state>/backups`.
pub(super) struct StateDirs {
    pub(super) cache: PathBuf,
    pub(super) built: PathBuf,
    pub(super) backups: PathBuf,
}

impl StateDirs {
    /// Resolve the sub-directories of `abs_state_dir`, creating `built` and `backups`.
    pub(super) fn create(abs_state_dir: &Path) -> Result<Self> {
        let dirs = StateDirs {
            cache: abs_state_dir.join("cache"),
            built: abs_state_dir.join("built"),
            backups: abs_state_dir.join("backups"),
        };
        fs::create_dir_all(&dirs.built)?;
        fs::create_dir_all(&dirs.backups)?;
        Ok(dirs)
    }
}

/// One aligned chunk to write at a physical offset of a container.
#[derive(Clone)]
pub(crate) struct SlotWrite {
    pub(crate) off: u32,
    pub(crate) bytes: Vec<u8>,
}

/// `writes` as `(offset, bytes)` pairs.
pub(super) fn slot_bytes(writes: &[SlotWrite]) -> Vec<(u64, &[u8])> {
    writes.iter().map(|w| (w.off as u64, w.bytes.as_slice())).collect()
}

/// Aligned bytes to write over one slot of a stock game WAD that is NOT replaced (stubs, in-place BINs, fonts).
#[derive(Clone)]
pub(crate) struct StockSlotPatch {
    /// Relative path under Game\ of the patched WAD.
    pub(crate) target_rel: String,
    /// The stock entry written over.
    pub(crate) slot: TocEntry,
    /// Original chunk bytes at the slot, read from the game file by the applier and backed up before
    /// writing.
    pub(super) orig_chunk: Vec<u8>,
    /// Exact bytes written (`slot.csz` long).
    pub(crate) bytes: Vec<u8>,
    /// Recorded as `stub_link_path` (what the slot now points to, or a label).
    pub(crate) link: String,
}

impl StockSlotPatch {
    pub(crate) fn new(target_rel: &str, slot: &TocEntry, bytes: Vec<u8>, link: String) -> Self {
        StockSlotPatch { target_rel: target_rel.to_string(), slot: *slot, orig_chunk: Vec::new(), bytes, link }
    }
}

/// Make sure catalog container `cw` is in the download cache; returns the cached file.
pub(crate) fn ensure_container_cached(cache_dir: &Path, cw: &ContainerWad) -> Result<PathBuf> {
    ensure_cached_wad(cache_dir, &cw.patch, &cw.wad_path, &cw.full_path, &cw.manifest, cw.size_bytes)
}

/// Copy `src` to a file `dst` of its own. A file already there is deleted first, never written into: a
/// container of an earlier apply may still be the same file on disk as a WAD of the game (hardlink).
pub(super) fn copy_to_new(src: &Path, dst: &Path) -> Result<u64> {
    match fs::remove_file(dst) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("cannot replace {}", dst.display()))
        }
        _ => {}
    }
    fs::copy(src, dst).with_context(|| format!("cannot copy {} to {}", src.display(), dst.display()))
}

/// Write aligned chunks at the given offsets of an existing WAD (opened read/write once) and fsync.
pub(super) fn write_slots_in_place(path: &Path, writes: &[(u64, &[u8])]) -> Result<()> {
    let mut f = OpenOptions::new().read(true).write(true).open(path)?;
    for (off, bytes) in writes {
        f.seek(SeekFrom::Start(*off))?;
        f.write_all(bytes)?;
    }
    f.sync_all()?;
    Ok(())
}

/// Write stock slot patches into their (non-replaced) game WADs: one open + fsync per target WAD,
/// patches written in the given order.
pub(super) fn write_stock_slot_patches(game_dir: &Path, patches: &[StockSlotPatch]) -> Result<()> {
    let mut order: Vec<&str> = Vec::new();
    let mut by_target: HashMap<&str, Vec<(u64, &[u8])>> = HashMap::new();
    for p in patches {
        let key = p.target_rel.as_str();
        if !by_target.contains_key(key) {
            order.push(key);
        }
        by_target.entry(key).or_default().push((p.slot.off as u64, p.bytes.as_slice()));
    }
    for target_rel in order {
        write_slots_in_place(&game_dir.join(target_rel), &by_target[target_rel])?;
    }
    Ok(())
}

/// `len` bytes at `off` of an open file.
pub(super) fn read_at(f: &mut File, off: u64, len: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    f.seek(SeekFrom::Start(off))?;
    f.read_exact(&mut buf)?;
    Ok(buf)
}

/// The raw (still compressed) chunk at `slot` of the WAD at `path`.
pub(super) fn read_slot_chunk(path: &Path, slot: &TocEntry) -> Result<Vec<u8>> {
    Ok(read_at(&mut File::open(path)?, slot.off as u64, slot.csz as usize)?)
}

/// Physical offsets of the slots of catalog container `cw` that are not free in the copy mounted
/// at `live` (recorded by `rw`): every recorded `used_offsets` entry, plus every catalog slot whose
/// live bytes differ from the original container's (`cache`), so a slot recorded by an older
/// version, or a write the state does not know about, is never overwritten. Not those a mod that is
/// gone wrote (`freed_offsets`). Fails when the mounted file is not laid out like `cw` (another file
/// than the one recorded).
pub(crate) fn written_offsets(
    rw: &ReplacedWadBackup,
    cw: &ContainerWad,
    cache: &Path,
    live: &Path,
) -> Result<HashSet<u32>> {
    let mut out: HashSet<u32> = rw.used_offsets.iter().copied().collect();
    let size = |p: &Path| fs::metadata(p).map(|m| m.len()).with_context(|| format!("cannot read {}", p.display()));
    let not_it = || {
        anyhow!(
            "the container mounted at {} is not laid out like catalog container {} {}: it cannot be shared",
            rw.target_rel,
            cw.patch,
            cw.wad_path
        )
    };
    if size(cache)? != size(live)? {
        return Err(not_it());
    }
    let orig_toc = wad::read_toc(cache)?;
    let live_toc = wad::read_toc(live)?;
    let f_orig = File::open(cache).with_context(|| format!("cannot open {}", cache.display()))?;
    let f_live = File::open(live).with_context(|| format!("cannot open {}", live.display()))?;
    for s in &cw.slots {
        let Some(h) = s.hash() else { continue };
        let (o, l) = match (orig_toc.get(h), live_toc.get(h)) {
            (Some(o), Some(l)) => (o, l),
            (None, None) => continue,
            _ => return Err(not_it()),
        };
        if o.off != l.off || o.csz != l.csz || o.usz != l.usz || o.typ != l.typ {
            return Err(not_it());
        }
        if out.contains(&o.off) || rw.freed_offsets.contains(&o.off) {
            continue;
        }
        let untouched =
            matches!((wad::read_raw_from(&f_orig, o), wad::read_raw_from(&f_live, l)), (Ok(a), Ok(b)) if a == b);
        if !untouched {
            out.insert(o.off);
        }
    }
    Ok(out)
}

/// Identity of a WAD's layout: file size plus a SHA-256 of its parsed table of contents (version
/// and every entry). Writing chunk bytes in place (Magnolia's aligned slot writes keep every
/// checksum) never changes it; a game update or repair that rewrites the file does.
pub(crate) fn wad_layout(path: &Path) -> Result<String> {
    let len = fs::metadata(path).with_context(|| format!("cannot read {}", path.display()))?.len();
    let toc = wad::read_toc(path)?;
    let mut h = Sha256::new();
    h.update([toc.version.0, toc.version.1]);
    for e in toc.iter() {
        h.update(e.path_hash.to_le_bytes());
        h.update(e.off.to_le_bytes());
        h.update(e.csz.to_le_bytes());
        h.update(e.usz.to_le_bytes());
        h.update([e.typ, e.subchunk_count, e.duplicate as u8]);
        h.update(e.first_subchunk.to_le_bytes());
        h.update(e.checksum.to_le_bytes());
    }
    Ok(format!("{len}:{:x}", h.finalize()))
}

pub(super) fn sha256_bytes(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

pub(super) fn sha256_file(path: &Path) -> Result<String> {
    sha256_file_patched(path, &[])
}

/// SHA-256 of the file at `path` as it will read once each `(offset, bytes)` patch is written over it
/// (patches must lie inside the file). Used to record what a container will hold once more slots of it
/// are written.
pub(super) fn sha256_file_patched(path: &Path, patches: &[(u64, &[u8])]) -> Result<String> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut pos: u64 = 0;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let end = pos + n as u64;
        for (off, bytes) in patches {
            let p_end = off + bytes.len() as u64;
            if *off < end && p_end > pos {
                let s = (*off).max(pos);
                let e = p_end.min(end);
                buf[(s - pos) as usize..(e - pos) as usize]
                    .copy_from_slice(&bytes[(s - off) as usize..(e - off) as usize]);
            }
        }
        h.update(&buf[..n]);
        pos = end;
    }
    Ok(format!("{:x}", h.finalize()))
}
