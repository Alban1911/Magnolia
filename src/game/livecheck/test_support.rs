//! Containers and settings the tests of every area give the live checks.

use super::*;
use crate::catalog::Catalog;
use crate::files::norm_path;
use crate::formats::wad::{Toc, TocEntry};
use std::path::Path;
use std::sync::Arc;

/// Register a TOC for every container of `catalog` built from its catalog slots (type and sizes
/// as listed, checksum derived from the hash), so tests need no download.
pub(crate) fn register_catalog(catalog: &Catalog) {
    for cw in &catalog.wads {
        let entries: Vec<TocEntry> = cw
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                let h = s.hash()?;
                Some(TocEntry {
                    path_hash: h,
                    off: 1000 + i as u32 * 16,
                    csz: s.c as u32,
                    usz: s.u as u32,
                    typ: s.t,
                    subchunk_count: 0,
                    duplicate: false,
                    first_subchunk: 0,
                    checksum: h ^ 0x5A5A_5A5A,
                })
            })
            .collect();
        ContainerStore::global().insert_toc(&cw.id, Toc::from_entries((3, 4), entries));
    }
}

impl ContainerStore {
    /// Register a container's TOC, in place of a download.
    fn insert_toc(&self, id: &str, toc: Toc) {
        self.tocs.lock().unwrap().insert(id.to_string(), Arc::new(toc));
    }

    /// Register a container's original file, in place of the download cache.
    pub(crate) fn insert_file(&self, id: &str, path: &Path) {
        self.files.lock().unwrap().insert(id.to_string(), path.to_path_buf());
    }
}

impl LiveEnv<'_> {
    /// Same environment with other enabled modes.
    pub(crate) fn with_modes(mut self, enabled: Vec<GameMode>) -> Self {
        self.enabled = enabled;
        self.slot_blockers = Default::default();
        self
    }

    /// Same environment where the content of the installed WAD `rel` is not stock.
    pub(super) fn with_not_stock(mut self, rel: &str) -> Self {
        self.not_stock.push(norm_path(rel));
        self.slot_blockers = Default::default();
        self
    }
}

impl Validity {
    /// Nothing breaks in an enabled mode.
    pub(crate) fn is_valid(&self) -> bool {
        self.errors().is_empty()
    }
}
