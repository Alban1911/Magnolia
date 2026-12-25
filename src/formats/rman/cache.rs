//! Published container WADs kept on disk, checked before each use.

use super::{fetch_chunks, Manifest, NetStats};
use crate::formats::wad::Toc;
use crate::log;
use crate::progress::Progress;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime};
use xxhash_rust::xxh3::xxh3_64;

/// Usual size of a release manifest, which has to be downloaded before the WAD.
const MANIFEST_SIZE: u64 = 20 << 20;

/// Where the container WAD `wad_path` of `patch` is kept.
pub fn cached_wad_path(cache_dir: &Path, patch: &str, wad_path: &str) -> PathBuf {
    cache_dir.join("wads").join(format!("{patch}_{}", wad_path.replace(['/', '\\', ':'], "_")))
}

/// Check that `bytes` is an intact copy of a published container WAD of `expected_size` bytes:
/// its header and table of contents parse, start with `expected_head` when the published header +
/// TOC bytes are known (the catalog refresh caches them from Riot's CDN), every entry lies inside
/// the file, and every entry's stored bytes hash (XXH3-64) to the checksum its TOC entry records
/// (the check the game itself makes on every entry it reads).
pub(super) fn verify_container_bytes(bytes: &[u8], expected_size: u64, expected_head: Option<&[u8]>) -> Result<()> {
    if bytes.len() as u64 != expected_size {
        bail!("{} bytes, expected {expected_size}", bytes.len());
    }
    if expected_head.is_some_and(|head| !bytes.starts_with(head)) {
        bail!("its header or table of contents differs from the published one");
    }
    let toc = Toc::parse(bytes).context("unreadable header or table of contents")?;
    for e in toc.iter() {
        let start = e.off as usize;
        let Some(stored) = bytes.get(start..start + e.csz as usize) else {
            bail!("entry {:016x} ({} B at {start}) runs past the end of the file", e.path_hash, e.csz);
        };
        if xxh3_64(stored) != e.checksum {
            bail!("entry {:016x} does not match its checksum (corrupt data)", e.path_hash);
        }
    }
    Ok(())
}

/// Cached container files verified by this process: path -> (size, modification time).
fn verified_files() -> &'static Mutex<HashMap<PathBuf, (u64, SystemTime)>> {
    static V: OnceLock<Mutex<HashMap<PathBuf, (u64, SystemTime)>>> = OnceLock::new();
    V.get_or_init(Default::default)
}

/// [`verify_container_bytes`] for a cached file (once per process while it is unchanged).
fn verify_cached_file(path: &Path, expected_size: u64, expected_head: Option<&[u8]>) -> Result<()> {
    let m = fs::metadata(path)?;
    let stamp = (m.len(), m.modified()?);
    if verified_files().lock().unwrap().get(path) == Some(&stamp) {
        return Ok(());
    }
    verify_container_bytes(&fs::read(path)?, expected_size, expected_head)?;
    verified_files().lock().unwrap().insert(path.to_path_buf(), stamp);
    Ok(())
}

/// True when the cached container at `dest` exists and is intact; a file that is not is removed.
pub(super) fn usable_cached(dest: &Path, expected_size: u64, expected_head: Option<&[u8]>) -> bool {
    if !dest.is_file() {
        return false;
    }
    match verify_cached_file(dest, expected_size, expected_head) {
        Ok(()) => true,
        Err(e) => {
            log::warn(format!("{} is not intact ({e:#}): downloading it again", dest.display()));
            let _ = fs::remove_file(dest);
            false
        }
    }
}

/// Ensure the container WAD is cached locally, downloading it from the release `manifest_url` if absent.
/// A cached file is used only once it is verified ([`verify_container_bytes`]: size, published
/// header + TOC when known, every entry's checksum); a file that fails is downloaded again, and a
/// download that fails the same check is never cached.
pub fn ensure_cached_wad(
    cache_dir: &Path,
    patch: &str,
    wad_path: &str,
    full_path: &str,
    manifest_url: &str,
    expected_size: u64,
) -> Result<PathBuf> {
    fs::create_dir_all(cache_dir.join("wads"))?;
    let dest = cached_wad_path(cache_dir, patch, wad_path);
    let head = crate::catalog::update::cached_head(cache_dir, patch, wad_path, expected_size);

    if usable_cached(&dest, expected_size, head.as_deref()) {
        return Ok(dest);
    }

    let mb = expected_size as f64 / 1_048_576.0;
    log::info(format!("downloading {wad_path} of patch {patch} ({mb:.1} MB)"));

    let start = Instant::now();
    let stats = NetStats::showing(Progress::start(format!("Downloading {mb:.0} MB"), MANIFEST_SIZE + expected_size));
    let manifest = Manifest::fetch(manifest_url, &stats)?;
    let target = manifest.file(full_path).ok_or_else(|| anyhow!("{full_path} not found in manifest {manifest_url}"))?;
    let bytes = fetch_chunks(&manifest.chunk_refs(&target.chunks)?, &stats)?;
    if bytes.len() as u64 != target.size || target.size != expected_size {
        bail!(
            "{full_path} from {manifest_url}: got {} bytes, manifest says {}, catalog expects {expected_size}",
            bytes.len(),
            target.size
        );
    }
    verify_container_bytes(&bytes, expected_size, head.as_deref())
        .with_context(|| format!("{full_path} downloaded from {manifest_url} is not intact"))?;

    let tmp = dest.with_extension("tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, &dest)?;
    log::info(format!("downloaded {wad_path} in {:.0} s", start.elapsed().as_secs_f64()));
    if let Ok(m) = fs::metadata(&dest) {
        if let Ok(t) = m.modified() {
            verified_files().lock().unwrap().insert(dest.clone(), (m.len(), t));
        }
    }
    Ok(dest)
}
