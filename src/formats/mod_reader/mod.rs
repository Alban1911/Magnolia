//! Mod files: `.fantome` (a zip) and `.modpkg` archives, read into the files they install.

use super::{hash_from_hex, u32_at, u64_at};
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use xxhash_rust::xxh64::xxh64;

mod embedded;
mod fantome;
mod limits;
mod modpkg;
mod msgpack;

/// What a mod says about itself.
#[derive(Debug, Clone)]
pub struct ModMetadata {
    /// `fantome` or `modpkg`.
    pub format: String,
    pub name: String,
    pub author: String,
    pub version: String,
}

impl ModMetadata {
    /// The metadata of a mod that has none: named after its file.
    fn unnamed(format: &str, path: &Path) -> Self {
        ModMetadata {
            format: format.to_string(),
            name: path.file_stem().and_then(|s| s.to_str()).unwrap_or("unknown").to_string(),
            author: String::new(),
            version: String::new(),
        }
    }
}

/// One file of a mod.
#[derive(Debug, Clone)]
pub struct ModEntry {
    /// File name of the target WAD, lowercase (`zed.wad.client`).
    pub wad: String,
    /// `xxh64` of the lowercase path.
    pub path_hash: u64,
    /// The path, when the archive names it.
    pub path_hint: Option<String>,
    pub data: Vec<u8>,
}

/// A mod file in memory.
#[derive(Debug, Clone)]
pub struct LoadedMod {
    /// Size of the mod file.
    pub archive_size: u64,
    pub meta: ModMetadata,
    pub entries: Vec<ModEntry>,
    /// The `game_data.yaml` of the base layer: edits of property BINs (see [`super::gamedata`]).
    pub game_data_yaml: Option<String>,
    /// The picture next to the metadata (`META/image.*` / `_meta_/image.*`, else another `META/`
    /// picture): extension and bytes.
    pub thumbnail: Option<(String, Vec<u8>)>,
    /// Dedicated background picture next to the metadata (`META/background.*` /
    /// `_meta_/background.*`): extension and bytes.
    pub background: Option<(String, Vec<u8>)>,
    /// Archive members that were NOT loaded as mod content, each with the reason in parentheses
    /// (e.g. a .fantome file outside `META/` and `WAD/`, or a `WAD/` member that is not inside a
    /// `<name>.wad[.client]` folder): whatever they contain is not installed.
    pub ignored_files: Vec<String>,
}

impl LoadedMod {
    /// The warning listing [`LoadedMod::ignored_files`] (none when every member was loaded).
    pub fn ignored_files_warning(&self) -> Option<String> {
        (!self.ignored_files.is_empty()).then(|| {
            let mut list: Vec<&str> = self.ignored_files.iter().take(10).map(String::as_str).collect();
            if self.ignored_files.len() > 10 {
                list.push("…");
            }
            format!(
                "{} archive member(s) are not mod content and are not installed: {}",
                self.ignored_files.len(),
                list.join("; ")
            )
        })
    }

    /// The same mod restricted to `entries[idx]` (in `idx` order; metadata, `game_data.yaml` and
    /// the ignored-member list kept, no thumbnail): what one part of a split mod applies
    /// (`classify::split_mod`).
    pub fn subset(&self, idx: &[usize]) -> LoadedMod {
        LoadedMod {
            archive_size: self.archive_size,
            meta: self.meta.clone(),
            entries: idx.iter().map(|&i| self.entries[i].clone()).collect(),
            game_data_yaml: self.game_data_yaml.clone(),
            thumbnail: None,
            background: None,
            ignored_files: self.ignored_files.clone(),
        }
    }
}

/// Read a mod file, whichever of the two formats it has.
pub fn load_mod(path: &Path) -> Result<LoadedMod> {
    let archive_size = std::fs::metadata(path).with_context(|| format!("cannot stat {}", path.display()))?.len();
    let mut head = [0u8; 8];
    let mut file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    if file.read(&mut head)? < 4 {
        bail!("file is too small to be a .fantome or .modpkg");
    }

    if &head == modpkg::MAGIC {
        modpkg::load_modpkg(path, archive_size)
    } else if &head[..2] == b"PK" {
        fantome::load_fantome(path, archive_size)
    } else {
        bail!("unrecognized mod format (magic {:02x?}); expected .fantome (ZIP) or .modpkg", &head[..4])
    }
}

/// `Zed.wad`, `WAD/Zed.wad.client`... as `zed.wad.client`; `None` for any other name.
fn normalize_wad_name(raw: &str) -> Option<String> {
    let path = lower_path(raw.trim());
    let name = path.rsplit('/').next()?;
    if name.ends_with(".wad.client") {
        Some(name.to_string())
    } else {
        name.ends_with(".wad").then(|| format!("{name}.client"))
    }
}

/// Lowercase, with `/` separators.
fn lower_path(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

/// Path hash and path of a file named `inner` in the folder of its WAD. A name of 16 hexadecimal digits
/// is the hash itself, and the path is not known.
fn entry_path(inner: &str) -> (u64, Option<String>) {
    let inner = inner.to_ascii_lowercase();
    let stem = inner.split('.').next().unwrap_or_default();
    match hash_from_hex(stem).filter(|_| !inner.contains('/')) {
        Some(hash) => (hash, None),
        None => (xxh64(inner.as_bytes(), 0), Some(inner)),
    }
}

/// Extension of a picture's (lowercase) name, and its preference rank (`.png` first, then JPEG,
/// then WebP).
fn image_ext_rank(name: &str) -> Option<(&str, u8)> {
    let (_, ext) = name.rsplit_once('.')?;
    match ext {
        "png" => Some((ext, 0)),
        "jpg" | "jpeg" => Some((ext, 1)),
        "webp" => Some((ext, 2)),
        _ => None,
    }
}

/// Deterministic selection of `background.*` and `image.*` (or fallback picture) from `META/` or
/// `_meta_/`, independent of archive entry order.
#[derive(Default)]
struct MetaImages {
    background: Option<(u8, String, Vec<u8>)>,
    thumbnail: Option<(u8, String, Vec<u8>)>,
}

impl MetaImages {
    /// Whether `lower_path` (under `prefix`, e.g. `"meta/"` or `"_meta_/"`) would improve either
    /// slot. Returns `(is_background, rank, ext)` when the caller should read the entry bytes.
    fn wants(&self, lower_path: &str, prefix: &str) -> Option<(bool, u8, String)> {
        let rest = lower_path.strip_prefix(prefix)?;
        let (ext, ext_rank) = image_ext_rank(rest)?;
        let is_direct = !rest.contains('/');
        let file = rest.rsplit('/').next().unwrap_or(rest);
        let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
        let depth_penalty = if is_direct { 0 } else { 4 };
        let (is_bg, rank) = match stem {
            "background" => (true, ext_rank + depth_penalty),
            "image" => (false, ext_rank + depth_penalty),
            _ => (false, 10 + ext_rank + depth_penalty),
        };
        let current = if is_bg { &self.background } else { &self.thumbnail };
        let better = current.as_ref().is_none_or(|(r, _, _)| rank < *r);
        better.then(|| (is_bg, rank, ext.to_string()))
    }

    fn insert(&mut self, is_bg: bool, rank: u8, ext: String, data: Vec<u8>) {
        if data.is_empty() {
            return;
        }
        let slot = if is_bg { &mut self.background } else { &mut self.thumbnail };
        if slot.as_ref().is_none_or(|(r, _, _)| rank < *r) {
            *slot = Some((rank, ext, data));
        }
    }

    fn finish(self) -> (Option<(String, Vec<u8>)>, Option<(String, Vec<u8>)>) {
        (self.thumbnail.map(|(_, e, d)| (e, d)), self.background.map(|(_, e, d)| (e, d)))
    }
}

/// The files of a mod, with where each came from.
#[derive(Default)]
struct Entries {
    list: Vec<ModEntry>,
    /// How many of `list` were loose files next to the packed WADs read after them.
    loose: usize,
    /// Index into `list` and name of the member, by WAD and path hash.
    seen: HashMap<(String, u64), (usize, String)>,
}

impl Entries {
    /// Add `entry` (from member `name`) unless its `(wad, path hash)` is already loaded. Two members
    /// naming the same entry (paths that differ only in case, a hex name and a plain one) are one file
    /// when their bytes are equal; when they differ, which one the mod means is unknown and the mod is
    /// refused. A loose file replaces the one in the packed WAD: mods are repaired that way.
    fn push(&mut self, entry: ModEntry, name: String) -> Result<()> {
        let key = (entry.wad.clone(), entry.path_hash);
        if let Some((i, first)) = self.seen.get(&key) {
            if *i < self.loose || self.list[*i].data == entry.data {
                return Ok(());
            }
            bail!(
                "the archive has two different files for {} entry {:016x}: {first} and {name} (they differ only in letter case or name the same path); which one the mod means is unknown",
                key.0,
                key.1
            );
        }
        self.seen.insert(key, (self.list.len(), name));
        self.list.push(entry);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
