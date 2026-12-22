//! The candidate containers: the embedded seed list, and the ones deep rescans found.

use crate::files::write_atomic;
use crate::formats::rman::ChunkRef;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// A candidate container: one WAD of one past release.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Seed {
    /// `major.minor` of the release.
    pub(super) patch: String,
    /// Path relative to `DATA/FINAL` (`Maps/Shipping/Map22.fr_FR.wad.client`).
    pub(super) wad_path: String,
    /// Path inside the release manifest (`DATA/FINAL/...`).
    pub(super) full_path: String,
    /// Release manifest URL (Riot CDN).
    pub(super) manifest: String,
    pub(super) size_bytes: u64,
    /// Signing-key fingerprint of the release ([`super::key_fingerprint`], hex); empty = unknown.
    #[serde(default)]
    pub(super) key: String,
    /// CDN chunks holding the WAD's header + TOC (empty = resolve through the manifest).
    #[serde(default)]
    pub(super) toc: Vec<ChunkRef>,
    /// Where the candidate comes from, for the report ([`DEEP_RESCAN`], `previous-catalog`, or how the
    /// embedded list was made).
    #[serde(default)]
    pub(super) origin: String,
}

impl Seed {
    /// Catalog id (`<patch>:<wad_path>`).
    pub(super) fn id(&self) -> String {
        format!("{}:{}", self.patch, self.wad_path)
    }
}

/// The embedded seed list (or `discovered_seeds.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct SeedFile {
    pub(super) schema: u32,
    #[serde(default)]
    pub(super) built_from: String,
    /// Common signing-key fingerprint of the seeds (hex).
    #[serde(default)]
    pub(super) key: String,
    pub(super) seeds: Vec<Seed>,
}

/// [`Seed::origin`] of what a deep rescan found.
pub(super) const DEEP_RESCAN: &str = "deep-rescan";

/// The seed list compiled into this binary.
pub(super) fn embedded_seeds() -> SeedFile {
    serde_json::from_str(include_str!("../seeds.json")).expect("src/catalog/seeds.json is valid")
}

fn discovered_path(state_dir: &Path) -> PathBuf {
    state_dir.join("catalog").join("discovered_seeds.json")
}

/// The candidates earlier deep rescans found.
pub(super) fn discovered_seeds(state_dir: &Path) -> Option<SeedFile> {
    serde_json::from_str(&std::fs::read_to_string(discovered_path(state_dir)).ok()?).ok()
}

/// Add `finds` to the `known` discovered seeds and save them, so later refreshes check them without a
/// rescan.
pub(super) fn save_discovered(state_dir: &Path, known: Option<SeedFile>, finds: Vec<Seed>) -> Result<()> {
    if finds.is_empty() {
        return Ok(());
    }
    let mut file = known.unwrap_or_else(|| SeedFile { schema: 1, ..Default::default() });
    file.built_from = "catalog_update deep rescan".into();
    for s in finds {
        if !file.seeds.iter().any(|x| x.id().eq_ignore_ascii_case(&s.id())) {
            file.seeds.push(s);
        }
    }
    write_atomic(&discovered_path(state_dir), &serde_json::to_vec_pretty(&file)?)
}
