//! Riot release manifests (RMAN 2.0 and 2.1), and the files they list.
//!
//! Riot's CDN serves releases as content-addressed *bundles* of zstd-compressed *chunks*; a
//! manifest lists every file of a release as a sequence of chunk ids and where each chunk lives
//! (bundle, offset, sizes). Any byte range of a file can therefore be fetched with HTTP range
//! requests on the bundles, without downloading the whole file. Riot's WAD chunking cuts at
//! entry boundaries, so a WAD's header + table of contents usually is its own first chunk.

use anyhow::{Context, Result};
use std::collections::HashMap;

mod cache;
mod download;
mod parse;

pub use cache::{cached_wad_path, ensure_cached_wad};
pub use download::{fetch_chunks, http_get, NetStats};

/// Where one chunk of a file lives on Riot's CDN: `bundle` (`<bundle hex>.bundle`), byte `offset`
/// and compressed size `csz` inside the bundle, and its decompressed size `usz`.
/// Chunks are single zstd frames; a file is the concatenation of its decompressed chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChunkRef {
    #[serde(with = "hex_u64")]
    pub bundle: u64,
    pub offset: u64,
    pub csz: u32,
    pub usz: u32,
}

mod hex_u64 {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("{v:016X}"))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        let s = String::deserialize(d)?;
        u64::from_str_radix(&s, 16).map_err(serde::de::Error::custom)
    }
}

/// One file listed in a release manifest.
#[derive(Debug, Clone)]
pub struct ManifestFile {
    /// Path inside the release, e.g. `DATA/FINAL/Champions/Ahri.wad.client`.
    pub path: String,
    pub size: u64,
    /// Chunk ids in file order.
    pub chunks: Vec<u64>,
}

/// A parsed release manifest: which chunks make up each file and where every chunk lives.
pub struct Manifest {
    chunks: HashMap<u64, ChunkRef>,
    files: Vec<ManifestFile>,
}

impl Manifest {
    /// Download and parse a release manifest.
    pub fn fetch(url: &str, stats: &NetStats) -> Result<Manifest> {
        let raw = http_get(url, None, stats).with_context(|| format!("failed to fetch manifest {url}"))?;
        parse::parse(&raw).with_context(|| format!("failed to parse manifest {url}"))
    }

    pub fn files(&self) -> &[ManifestFile] {
        &self.files
    }

    /// The file at `path` (case-insensitive).
    pub fn file(&self, path: &str) -> Option<&ManifestFile> {
        self.files.iter().find(|f| f.path.eq_ignore_ascii_case(path))
    }

    fn chunk(&self, id: u64) -> Result<ChunkRef> {
        self.chunks.get(&id).copied().ok_or_else(|| anyhow::anyhow!("missing chunk {id:#x} in RMAN"))
    }

    /// CDN locations of `ids`, in order.
    pub fn chunk_refs(&self, ids: &[u64]) -> Result<Vec<ChunkRef>> {
        ids.iter().map(|&id| self.chunk(id)).collect()
    }

    /// The leading chunks of `file` that together hold at least its first `n` bytes.
    pub fn prefix_refs(&self, file: &ManifestFile, n: u64) -> Result<Vec<ChunkRef>> {
        let mut out = Vec::new();
        let mut have = 0u64;
        for &id in &file.chunks {
            if have >= n {
                break;
            }
            let c = self.chunk(id)?;
            have += c.usz as u64;
            out.push(c);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
