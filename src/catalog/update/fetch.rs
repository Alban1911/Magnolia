//! Fetching the header + TOC of a candidate container: from the cache, Riot's CDN, or a release
//! manifest.

use super::seeds::Seed;
use crate::formats::rman::{self, ChunkRef, Manifest, NetStats};
use crate::formats::wad::{self, Toc};
use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// A candidate's header + TOC.
pub(super) struct FetchedToc {
    pub(super) head: Vec<u8>,
    pub(super) toc: Toc,
    /// The CDN chunks holding them.
    pub(super) refs: Vec<ChunkRef>,
    /// `cache`, `cdn` or `manifest`.
    pub(super) source: &'static str,
}

/// One release manifest, fetched once (or the error).
type ManifestCell = Arc<OnceLock<std::result::Result<Arc<Manifest>, String>>>;

/// The network use of one run: what was downloaded, and the release manifests (each is 15-23 MB:
/// fetched once).
#[derive(Default)]
pub(super) struct Downloads {
    pub(super) stats: NetStats,
    manifests: Mutex<HashMap<String, ManifestCell>>,
    pub(super) manifests_fetched: AtomicUsize,
}

impl Downloads {
    pub(super) fn manifest(&self, url: &str) -> Result<Arc<Manifest>> {
        let cell = self.manifests.lock().unwrap().entry(url.to_string()).or_default().clone();
        cell.get_or_init(|| {
            eprintln!("[CAT ] fetching release manifest {url}");
            self.manifests_fetched.fetch_add(1, Ordering::Relaxed);
            Manifest::fetch(url, &self.stats).map(Arc::new).map_err(|e| format!("{e:#}"))
        })
        .clone()
        .map_err(|e| anyhow!(e))
    }
}

/// Where the header + TOC of the container `<patch>:<wad_path>` (`size` bytes) is cached under
/// `cache_dir` (`<state>/cache`).
pub(super) fn toc_cache_path(cache_dir: &Path, patch: &str, wad_path: &str, size: u64) -> PathBuf {
    let clean: String = wad_path
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
        .collect();
    cache_dir.join("tocs").join(format!("{patch}_{clean}_{size}.toc"))
}

/// The cached TOC of a container ([`toc_cache_path`]), if a refresh fetched it.
pub fn cached_toc(cache_dir: &Path, patch: &str, wad_path: &str, size: u64) -> Option<Toc> {
    let bytes = std::fs::read(toc_cache_path(cache_dir, patch, wad_path, size)).ok()?;
    parse_head_toc(&bytes).ok().map(|(_, t)| t)
}

/// The cached header + TOC bytes of a container ([`toc_cache_path`]), exactly as published (the
/// first bytes of the container file), if a refresh fetched them.
pub fn cached_head(cache_dir: &Path, patch: &str, wad_path: &str, size: u64) -> Option<Vec<u8>> {
    let bytes = std::fs::read(toc_cache_path(cache_dir, patch, wad_path, size)).ok()?;
    parse_head_toc(&bytes).ok().map(|(head, _)| head)
}

/// Length of header + TOC of a v3 WAD from its first 272 bytes.
pub(super) fn toc_len(head: &[u8]) -> Result<usize> {
    if head.len() < wad::V3_HEADER_LEN || &head[..2] != b"RW" || head[2] != 3 {
        bail!("not a WAD v3 header");
    }
    let n = u32::from_le_bytes(head[268..272].try_into().unwrap()) as usize;
    if n > 4_000_000 {
        bail!("implausible WAD entry count {n}");
    }
    Ok(wad::V3_HEADER_LEN + n * 32)
}

pub(super) fn parse_head_toc(bytes: &[u8]) -> Result<(Vec<u8>, Toc)> {
    let need = toc_len(bytes)?;
    if bytes.len() < need {
        bail!("got {} bytes of a {need}-byte header+TOC", bytes.len());
    }
    let toc = Toc::parse(&bytes[..need])?;
    Ok((bytes[..need].to_vec(), toc))
}

/// Header + TOC of `file` from a release manifest: the first chunk, then as many more as the
/// entry count requires.
pub(super) fn fetch_toc_via_manifest(
    m: &Manifest,
    full_path: &str,
    size: Option<u64>,
    stats: &NetStats,
) -> Result<(Vec<u8>, Vec<ChunkRef>)> {
    let file = m.file(full_path).ok_or_else(|| anyhow!("{full_path} is not in the manifest"))?;
    if let Some(s) = size {
        if file.size != s {
            bail!("{full_path} is {} bytes in the manifest, expected {s}", file.size);
        }
    }
    let mut refs = m.prefix_refs(file, wad::V3_HEADER_LEN as u64)?;
    let mut bytes = rman::fetch_chunks(&refs, stats)?;
    let need = toc_len(&bytes)? as u64;
    if (bytes.len() as u64) < need {
        let all = m.prefix_refs(file, need)?;
        bytes.extend(rman::fetch_chunks(&all[refs.len()..], stats)?);
        refs = all;
    }
    Ok((bytes, refs))
}

/// Header + TOC of the candidate `seed`: cached, else from its CDN chunks, else through its release
/// manifest (then cached).
pub(super) fn fetch_seed_toc(seed: &Seed, cache_dir: &Path, net: &Downloads) -> Result<FetchedToc> {
    let cache = toc_cache_path(cache_dir, &seed.patch, &seed.wad_path, seed.size_bytes);
    if let Ok(bytes) = std::fs::read(&cache) {
        if let Ok((head, toc)) = parse_head_toc(&bytes) {
            return Ok(FetchedToc { head, toc, refs: seed.toc.clone(), source: "cache" });
        }
    }
    let mut first_err = None;
    let mut got = None;
    if !seed.toc.is_empty() {
        match rman::fetch_chunks(&seed.toc, &net.stats).and_then(|b| parse_head_toc(&b)) {
            Ok((head, toc)) => got = Some((head, toc, seed.toc.clone(), "cdn")),
            Err(e) => first_err = Some(e),
        }
    }
    if got.is_none() {
        let r = net
            .manifest(&seed.manifest)
            .and_then(|m| fetch_toc_via_manifest(&m, &seed.full_path, Some(seed.size_bytes), &net.stats))
            .and_then(|(b, refs)| parse_head_toc(&b).map(|(h, t)| (h, t, refs)));
        match r {
            Ok((head, toc, refs)) => got = Some((head, toc, refs, "manifest")),
            Err(e) => {
                return Err(match first_err {
                    Some(f) => e.context(format!("chunk list failed too: {f:#}")),
                    None => e,
                })
            }
        }
    }
    let (head, toc, refs, source) = got.unwrap();
    if let Some(dir) = cache.parent() {
        let _ = std::fs::create_dir_all(dir);
        let tmp = cache.with_extension("tmp");
        if std::fs::write(&tmp, &head).is_ok() {
            let _ = std::fs::rename(&tmp, &cache);
        }
    }
    Ok(FetchedToc { head, toc, refs, source })
}
