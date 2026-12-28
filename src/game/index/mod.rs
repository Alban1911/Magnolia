//! Read-only index of an installed League `Game` folder, built once per install.
//!
//! - every `*.wad.client` under `DATA/FINAL/**` (file name -> Game-relative path),
//! - champion / locale classification derived from install location and file names,
//! - a patch fingerprint,
//! - lazily cached TOCs and subchunk TOCs,
//! - hash ownership over the whole install ("which installed WADs contain this path hash"),
//! - a per-WAD index of what every stock PROP BIN references.
//!
//! Nothing here ever writes to the game folder.
//!
//! Caveat: the index reflects the files on disk. While Magnolia has containers mounted (a mount
//! WAD hardlinked to an old-patch container), that mount's TOC is the container's TOC, not the
//! stock one. [`GameIndex::with_original_wads`] reads the stock files instead; other callers exclude
//! the replaced mounts ([`GameIndex::owners_of_excluding`]; `pack::detect_mounted_containers` finds
//! them from the catalog).
//!
//! WAD arguments (`wad: &str`) accept either a Game-relative path (`DATA/FINAL/UI.wad.client`,
//! any case, `\` or `/`) or a bare file name (`ui.wad.client`).

use crate::files::norm_path;
use crate::formats::wad::{self, SubChunk, Toc, TocEntry, WadName};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

mod ahead;
mod install;
mod objects;
mod owners;
mod reader;
mod ref_cache;
mod refs;
mod scan;
mod types;

use install::{compute_fingerprint, mtime_of, walk_wads, FoundWad};
pub use reader::Readers;
pub use refs::{BinRefs, RefTable, StockBinRef};
pub use scan::{bin_reference_hashes, fixed_spelling, format_label, names_no_paths, path_names, scan_bin, scan_fixed};
pub(crate) use scan::{path_key_bytes, texture_twin};
pub(crate) use types::types_in;

/// One installed WAD.
#[derive(Debug, Clone)]
pub struct WadInfo {
    /// Path relative to the Game folder, forward slashes, original case
    /// (`DATA/FINAL/Champions/Ahri.wad.client`).
    pub rel: String,
    /// Parsed file name (lowercase name, stem, locale).
    pub name: WadName,
    /// Lowercase champion name when the WAD lives under `DATA/FINAL/Champions/` (with or without
    /// a locale segment), e.g. `ahri` for both `Ahri.wad.client` and `Ahri.fr_FR.wad.client`.
    pub champion: Option<String>,
    /// File size in bytes at index time.
    pub size: u64,
    /// Modification time (seconds since the Unix epoch) at index time, 0 if unknown.
    pub mtime: u64,
}

/// The subchunk table of one WAD, if it has one.
type SubChunks = Option<Arc<Vec<SubChunk>>>;

/// Chunk offset -> path hashes stored at it, for the chunks of one WAD that several paths share.
type SharedChunks = Arc<HashMap<u32, Vec<u64>>>;

/// Read-only index of one install. Cheap to share (`Sync`); all caches are lazy and thread-safe.
pub struct GameIndex {
    game_dir: PathBuf,
    wads: Vec<WadInfo>,
    by_name: HashMap<String, u16>,
    by_rel: HashMap<String, u16>,
    fingerprint: String,
    tocs: Vec<OnceLock<Arc<Toc>>>,
    subchunks: Vec<OnceLock<SubChunks>>,
    owners: OnceLock<owners::HashOwners>,
    refs: Vec<OnceLock<refs::WadRefs>>,
    objects: Vec<OnceLock<objects::WadObjects>>,
    shared_chunks: Vec<OnceLock<SharedChunks>>,
    /// Original stored bytes of stock chunks another mod overwrote: `(WAD id, chunk offset) ->
    /// raw chunk` (see [`GameIndex::with_original_chunks`]).
    originals: HashMap<(u16, u32), Arc<Vec<u8>>>,
    /// Where a WAD's stock file is while a container of ours is mounted over it
    /// ([`GameIndex::with_original_wads`]).
    moved: HashMap<u16, PathBuf>,
    /// Per WAD: whether what is read of it is known to be stock ([`GameIndex::known_stock`]).
    stock: Vec<bool>,
    /// The slots of the install no League game reads (`planning::spare_slots::spare_wads`), once
    /// looked for.
    pub(crate) spare: OnceLock<Arc<Vec<crate::catalog::ContainerWad>>>,
    /// The unused TFT shaders of `ShaderCache.dx11.wad.client` (`planning::own_shader::spare_shaders`),
    /// once looked for.
    pub(crate) spare_shaders: OnceLock<Arc<Vec<crate::planning::own_shader::SpareShader>>>,
    /// See [`GameIndex::champion_types`].
    types: OnceLock<crate::formats::gamedata::ClassSchema>,
}

impl GameIndex {
    /// Index the install at `game_dir` (the folder containing `DATA/FINAL`). Only walks the
    /// directory tree and reads a few metadata files; TOCs are read on demand.
    pub fn build(game_dir: &Path) -> Result<GameIndex> {
        let final_dir = game_dir.join("DATA").join("FINAL");
        if !final_dir.is_dir() {
            bail!("{} is not a League Game folder (missing DATA/FINAL)", game_dir.display());
        }
        let mut found: Vec<FoundWad> = Vec::new();
        walk_wads(&final_dir, "DATA/FINAL", &mut found)?;
        found.sort_by_key(|a| a.0.to_ascii_lowercase());
        if found.len() > u16::MAX as usize {
            bail!("too many WADs under {} ({})", final_dir.display(), found.len());
        }

        let mut wads = Vec::with_capacity(found.len());
        let mut by_name: HashMap<String, u16> = HashMap::new();
        let mut by_rel: HashMap<String, u16> = HashMap::new();
        for (rel, size, mtime) in found {
            let Some(name) = WadName::parse(&rel) else { continue };
            let id = wads.len() as u16;
            let champion = norm_path(&rel).starts_with("data/final/champions/").then(|| name.stem.clone());
            // A file name found in two folders means the first, in path order.
            by_name.entry(name.file_lower.clone()).or_insert(id);
            by_rel.insert(norm_path(&rel), id);
            wads.push(WadInfo { rel, name, champion, size, mtime });
        }
        let fingerprint = compute_fingerprint(game_dir, &wads);
        let n = wads.len();
        Ok(GameIndex {
            game_dir: game_dir.to_path_buf(),
            wads,
            by_name,
            by_rel,
            fingerprint,
            tocs: (0..n).map(|_| OnceLock::new()).collect(),
            subchunks: (0..n).map(|_| OnceLock::new()).collect(),
            owners: OnceLock::new(),
            refs: (0..n).map(|_| OnceLock::new()).collect(),
            objects: (0..n).map(|_| OnceLock::new()).collect(),
            shared_chunks: (0..n).map(|_| OnceLock::new()).collect(),
            originals: HashMap::new(),
            moved: HashMap::new(),
            stock: vec![false; n],
            spare: OnceLock::new(),
            spare_shaders: OnceLock::new(),
            types: OnceLock::new(),
        })
    }

    /// The Game folder this index was built from.
    pub fn game_dir(&self) -> &Path {
        &self.game_dir
    }

    /// All installed WADs, sorted by relative path (case-insensitive).
    pub fn wads(&self) -> &[WadInfo] {
        &self.wads
    }

    pub(crate) fn id_of(&self, wad: &str) -> Option<u16> {
        let n = norm_path(wad);
        if let Some(&id) = self.by_rel.get(&n) {
            return Some(id);
        }
        let base = n.rsplit('/').next().unwrap_or(&n);
        self.by_name.get(base).copied()
    }

    fn id_or_err(&self, wad: &str) -> Result<u16> {
        self.id_of(wad).ok_or_else(|| anyhow!("WAD '{wad}' is not installed under {}", self.game_dir.display()))
    }

    /// Info about an installed WAD.
    pub fn wad(&self, wad: &str) -> Option<&WadInfo> {
        self.id_of(wad).map(|i| &self.wads[i as usize])
    }

    /// Game-relative path (original case) of an installed WAD, looked up by file name or path,
    /// case-insensitively. `rel("ahri.fr_fr.wad.client")` -> `DATA/FINAL/Champions/Ahri.fr_FR.wad.client`.
    pub fn rel(&self, wad: &str) -> Option<&str> {
        self.wad(wad).map(|w| w.rel.as_str())
    }

    /// Absolute path for a Game-relative path (no existence check): the backup of a WAD whose stock
    /// file is there ([`GameIndex::with_original_wads`]), until it is put back.
    pub fn abs(&self, rel: &str) -> PathBuf {
        if !self.moved.is_empty() {
            if let Some(p) = self.by_rel.get(&norm_path(rel)).and_then(|id| self.moved.get(id)).filter(|p| p.is_file())
            {
                return p.clone();
            }
        }
        self.game_dir.join(rel.replace('\\', "/"))
    }

    /// True if `wad` is installed under `DATA/FINAL/Champions/` and has no locale segment
    /// (`Ahri.wad.client`, not `Ahri.fr_FR.wad.client`).
    pub fn is_champion_wad(&self, wad: &str) -> bool {
        self.wad(wad).is_some_and(|w| w.champion.is_some() && w.name.locale.is_none())
    }

    /// Lowercase champion name for any WAD installed under `DATA/FINAL/Champions/` (localized or not).
    pub fn champion_of(&self, wad: &str) -> Option<&str> {
        self.wad(wad).and_then(|w| w.champion.as_deref())
    }

    /// Lowercase names of all champions (one per non-localized champion WAD), sorted.
    pub fn champion_names(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .wads
            .iter()
            .filter(|w| w.champion.is_some() && w.name.locale.is_none())
            .map(|w| w.name.stem.clone())
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// Locales (canonical `ll_CC`) that appear in at least one installed WAD name, sorted.
    pub fn installed_locales(&self) -> Vec<String> {
        let mut v: Vec<String> = self.wads.iter().filter_map(|w| w.name.locale.clone()).collect();
        v.sort();
        v.dedup();
        v
    }

    /// The client's locale, derived from file names: the locale used by the most installed WADs
    /// (ties broken by having a `UI.<locale>` WAD, then alphabetically). `None` if no WAD has a
    /// locale segment.
    pub fn detect_locale(&self) -> Option<String> {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        let mut has_ui: HashSet<&str> = HashSet::new();
        for w in &self.wads {
            if let Some(l) = w.name.locale.as_deref() {
                *counts.entry(l).or_default() += 1;
                if w.name.stem == "ui" {
                    has_ui.insert(l);
                }
            }
        }
        let mut v: Vec<(&str, usize)> = counts.into_iter().collect();
        v.sort_by(|a, b| {
            b.1.cmp(&a.1).then_with(|| has_ui.contains(b.0).cmp(&has_ui.contains(a.0))).then_with(|| a.0.cmp(b.0))
        });
        v.first().map(|(l, _)| l.to_string())
    }

    /// Patch fingerprint: changes when Riot patches the game, stable otherwise.
    ///
    /// Built from the version metadata files Riot writes next to the executable
    /// (`content-metadata.json`, `code-metadata.json`, `compat-version-metadata.json`) and the
    /// list of installed WAD paths (so installing another locale also changes it). WAD sizes and
    /// mtimes are deliberately NOT included when metadata exists, because Magnolia's own mounts
    /// change them. Without metadata files it falls back to a hash of relative paths + sizes +
    /// mtimes. Format: `<content version or "files">#<16 hex digits>`.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Cached TOC of an installed WAD (read on first use).
    pub fn toc(&self, wad: &str) -> Result<Arc<Toc>> {
        self.toc_id(self.id_or_err(wad)?)
    }

    fn toc_id(&self, id: u16) -> Result<Arc<Toc>> {
        let slot = &self.tocs[id as usize];
        if let Some(t) = slot.get() {
            return Ok(t.clone());
        }
        let toc = Arc::new(wad::read_toc(&self.abs(&self.wads[id as usize].rel))?);
        Ok(slot.get_or_init(|| toc).clone())
    }

    /// Cached subchunk TOC of a WAD (`None` if it has none).
    fn subchunks_id(&self, id: u16) -> Result<SubChunks> {
        let slot = &self.subchunks[id as usize];
        if let Some(s) = slot.get() {
            return Ok(s.clone());
        }
        let toc = self.toc_id(id)?;
        let rel = &self.wads[id as usize].rel;
        let f = File::open(self.abs(rel)).with_context(|| format!("cannot open {rel}"))?;
        let sub = wad::read_subchunk_toc(&f, &toc, rel)?.map(Arc::new);
        Ok(slot.get_or_init(|| sub).clone())
    }

    /// Read stock content through `chunks`: `(Game-relative WAD, chunk offset, original stored
    /// bytes)` of every stock slot active mods overwrote (their backups). Entry reads and the BIN
    /// reference index then see the stock bytes, not the stub or rewritten BIN a mod wrote there.
    /// A chunk whose length differs from its TOC entry's `csz` is ignored (stale backup). Call
    /// before any BIN reference query (the per-WAD reference index is cached).
    pub fn with_original_chunks(mut self, chunks: Vec<(String, u32, Vec<u8>)>) -> Self {
        for (rel, off, bytes) in chunks {
            if let Some(id) = self.id_of(&rel) {
                self.originals.entry((id, off)).or_insert_with(|| Arc::new(bytes));
            }
        }
        self
    }

    /// Read the WADs `files` (`(Game-relative path, stock file)`) from those files instead of the
    /// install's: containers of ours are mounted over them. The index then describes the install as it
    /// is without them, now and once they are gone (a file no longer there is back in the install).
    /// Call before anything of the WADs is read.
    pub fn with_original_wads(mut self, files: Vec<(String, PathBuf)>) -> Result<Self> {
        for (rel, file) in files {
            let id = self.id_or_err(&rel)?;
            let md = std::fs::metadata(&file)
                .with_context(|| format!("cannot read the stock file of {rel} ({})", file.display()))?;
            let w = &mut self.wads[id as usize];
            w.size = md.len();
            w.mtime = mtime_of(&md);
            self.moved.insert(id, file);
        }
        Ok(self)
    }

    /// What this index reads is stock, but in the WADs `except`: what those reference is remembered in
    /// the cache folder. (An index of files that may hold a mod's data never writes there: a WAD
    /// written in place keeps the table of contents its entries are filed under.)
    pub fn known_stock<S: AsRef<str>>(mut self, except: &[S]) -> Self {
        self.stock.fill(true);
        for id in except.iter().filter_map(|r| self.id_of(r.as_ref())).collect::<Vec<_>>() {
            self.stock[id as usize] = false;
        }
        self
    }

    /// Every path hash of `wad` whose stored data is the chunk of `e` (same offset), sorted, `e`'s
    /// own included: writing that chunk in place changes all of them. Riot stores identical files
    /// once and points several TOC entries at the data.
    pub fn chunk_aliases(&self, wad: &str, e: &TocEntry) -> Result<Vec<u64>> {
        let id = self.id_or_err(wad)?;
        let slot = &self.shared_chunks[id as usize];
        let map = match slot.get() {
            Some(m) => m.clone(),
            None => {
                let mut by_off: HashMap<u32, Vec<u64>> = HashMap::new();
                for t in self.toc_id(id)?.iter() {
                    by_off.entry(t.off).or_default().push(t.path_hash);
                }
                by_off.retain(|_, v| v.len() > 1);
                for v in by_off.values_mut() {
                    v.sort_unstable();
                    v.dedup();
                }
                slot.get_or_init(|| Arc::new(by_off)).clone()
            }
        };
        let mut v = map.get(&e.off).cloned().unwrap_or_default();
        if !v.contains(&e.path_hash) {
            v.push(e.path_hash);
            v.sort_unstable();
        }
        Ok(v)
    }
}

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
mod tests;
