//! Container files and their tables of contents, and the validity findings kept between runs.

use super::findings::Finding;
use super::RULES_VERSION;
use crate::catalog::update::cached_toc;
use crate::catalog::ContainerWad;
use crate::formats::rman;
use crate::formats::wad::{self, Toc};
use anyhow::{anyhow, Result};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Where container WADs are downloaded (`<state>/cache`) and their TOCs, memoized.
#[derive(Default)]
pub struct ContainerStore {
    dir: Mutex<Option<PathBuf>>,
    pub(super) tocs: Mutex<HashMap<String, Arc<Toc>>>,
    /// Container files registered by tests, used in place of the download cache.
    #[cfg(test)]
    pub(super) files: Mutex<HashMap<String, PathBuf>>,
    /// Validity findings: in memory, mirrored in `<dir>/validity.json`.
    validity: Mutex<Option<BTreeMap<String, Vec<Finding>>>>,
}

impl ContainerStore {
    /// The process-wide store.
    pub fn global() -> &'static ContainerStore {
        static S: OnceLock<ContainerStore> = OnceLock::new();
        S.get_or_init(ContainerStore::default)
    }

    /// Set the download cache directory (`<state>/cache`). Appliers set it from their state dir;
    /// read-only planners (`*_requirements`) need it set by their caller (GUI, CLI, harness).
    pub fn set_dir(&self, dir: &Path) {
        // The validity functions lock `validity` first, then `dir`: same order here, or two threads
        // can wait for each other for ever.
        let mut validity = self.validity.lock().unwrap();
        let mut d = self.dir.lock().unwrap();
        if d.as_deref() != Some(dir) {
            *d = Some(dir.to_path_buf());
            *validity = None;
        }
    }

    /// The download cache directory, if set.
    pub fn dir(&self) -> Option<PathBuf> {
        self.dir.lock().unwrap().clone()
    }

    /// The original (as published) file of a catalog container, from the download cache (downloaded
    /// and verified through `rman` when missing).
    pub fn file(&self, cw: &ContainerWad) -> Result<PathBuf> {
        #[cfg(test)]
        if let Some(p) = self.files.lock().unwrap().get(&cw.id) {
            return Ok(p.clone());
        }
        let dir = self.dir().ok_or_else(|| {
            anyhow!("container cache directory not set: cannot read container {} {}", cw.patch, cw.wad_path)
        })?;
        download(&dir, cw)
    }

    /// Full TOC of a catalog container: known without its file ([`ContainerStore::known_toc`]), else
    /// read from the downloaded file (downloaded through `rman` when missing).
    pub fn toc(&self, cw: &ContainerWad) -> Result<Arc<Toc>> {
        if let Some(t) = self.known_toc(cw) {
            return Ok(t);
        }
        let dir = self.dir().ok_or_else(|| {
            anyhow!(
                "container cache directory not set: cannot read container {} {} to check it against the install",
                cw.patch,
                cw.wad_path
            )
        })?;
        Ok(self.keep(cw, wad::read_toc(&download(&dir, cw)?)?))
    }

    /// Full TOC of a catalog container when it is known WITHOUT any network access: as in
    /// [`ContainerStore::known_toc`], or read from an already-downloaded copy in the download cache.
    /// `None` when only a download could tell (never downloads).
    pub fn cached_toc_only(&self, cw: &ContainerWad) -> Option<Arc<Toc>> {
        if let Some(t) = self.known_toc(cw) {
            return Some(t);
        }
        let path = rman::cached_wad_path(&self.dir()?, &cw.patch, &cw.wad_path);
        let complete = std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == cw.size_bytes);
        complete.then(|| wad::read_toc(&path).ok())?.map(|t| self.keep(cw, t))
    }

    /// The TOC of `cw` when it was read before, or from the header + TOC the catalog refresh keeps of
    /// every candidate (the same bytes as the file's: no need to download the whole container).
    fn known_toc(&self, cw: &ContainerWad) -> Option<Arc<Toc>> {
        if let Some(t) = self.tocs.lock().unwrap().get(&cw.id) {
            return Some(t.clone());
        }
        #[cfg(test)]
        if let Some(p) = self.files.lock().unwrap().get(&cw.id) {
            return Some(self.keep(cw, wad::read_toc(p).ok()?));
        }
        let toc = cached_toc(&self.dir()?, &cw.patch, &cw.wad_path, cw.size_bytes)?;
        Some(self.keep(cw, toc))
    }

    /// Remember the TOC of `cw`.
    fn keep(&self, cw: &ContainerWad, toc: Toc) -> Arc<Toc> {
        let toc = Arc::new(toc);
        self.tocs.lock().unwrap().insert(cw.id.clone(), toc.clone());
        toc
    }

    pub(super) fn cached_validity(&self, key: &str) -> Option<Vec<Finding>> {
        let mut v = self.validity.lock().unwrap();
        if v.is_none() {
            *v = Some(
                self.dir()
                    .and_then(|d| std::fs::read_to_string(d.join("validity.json")).ok())
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default(),
            );
        }
        v.as_ref().and_then(|m| m.get(key).cloned())
    }

    pub(super) fn store_validity(&self, key: String, findings: Vec<Finding>) {
        let mut v = self.validity.lock().unwrap();
        let map = v.get_or_insert_with(BTreeMap::new);
        prune_validity(map, &key);
        map.insert(key, findings);
        if let Some(d) = self.dir() {
            if std::fs::create_dir_all(&d).is_ok() {
                if let Ok(s) = serde_json::to_string(&*map) {
                    let tmp = d.join("validity.json.tmp");
                    if std::fs::write(&tmp, s).is_ok() {
                        let _ = std::fs::rename(&tmp, d.join("validity.json"));
                    }
                }
            }
        }
    }
}

/// The file of `cw` in the download cache `dir`, downloaded when missing or not intact.
fn download(dir: &Path, cw: &ContainerWad) -> Result<PathBuf> {
    rman::ensure_cached_wad(dir, &cw.patch, &cw.wad_path, &cw.full_path, &cw.manifest, cw.size_bytes)
}

/// Drop the cached findings that can never be used again once `current` (a [`LiveEnv`] cache key:
/// `rules|game dir|install fingerprint|...`) is stored: keys of other rules versions, keys that do
/// not parse, and keys of the same install folder under another fingerprint (the game was patched
/// or repaired since).
pub(super) fn prune_validity(map: &mut BTreeMap<String, Vec<Finding>>, current: &str) {
    let head = |k: &str| -> Option<(String, String, String)> {
        let mut it = k.splitn(4, '|');
        let (r, g, f) = (it.next()?, it.next()?, it.next()?);
        it.next()?;
        Some((r.to_string(), g.to_string(), f.to_string()))
    };
    let Some((_, dir, fp)) = head(current) else { return };
    map.retain(|k, _| head(k).is_some_and(|(r, g, f)| r == RULES_VERSION && (g != dir || f == fp)));
}
