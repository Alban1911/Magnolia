//! `.fantome` archives: a zip with `META/` and `WAD/`.

use super::embedded::unpack_embedded_wad;
use super::limits::{read_declared, read_exactly, SizeBudget};
use super::*;

/// A file read by several threads at once: each clone has its own position.
#[derive(Clone)]
struct SharedFile {
    file: Arc<File>,
    len: u64,
    pos: u64,
}

impl SharedFile {
    fn open(path: &Path) -> std::io::Result<SharedFile> {
        let file = File::open(path)?;
        Ok(SharedFile { len: file.metadata()?.len(), file: Arc::new(file), pos: 0 })
    }
}

impl Read for SharedFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = (buf.len() as u64).min(self.len.saturating_sub(self.pos)) as usize;
        crate::formats::wad::read_exact_at(&self.file, &mut buf[..n], self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for SharedFile {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.len.checked_add_signed(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
        };
        self.pos = pos.ok_or(std::io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

type Zip = zip::ZipArchive<SharedFile>;

/// What `META/` holds.
struct Meta {
    meta: ModMetadata,
    game_data_yaml: Option<String>,
    thumbnail: Option<(String, Vec<u8>)>,
    background: Option<(String, Vec<u8>)>,
    /// Paths by hash, from the lists in `META/hashes/`.
    known_paths: HashMap<u64, String>,
}

/// One file of `WAD/`.
struct Member {
    index: usize,
    name: String,
    size: u64,
    wad: String,
    /// Path hash and path of a loose file; `None` for a packed WAD.
    loose: Option<(u64, Option<String>)>,
}

pub(super) fn load_fantome(path: &Path, archive_size: u64) -> Result<LoadedMod> {
    let mut zip = Zip::new(SharedFile::open(path)?).context("failed to open .fantome ZIP archive")?;
    let mut budget = SizeBudget::default();
    let Meta { meta, game_data_yaml, thumbnail, background, known_paths } = read_meta(&mut zip, path, &mut budget)?;
    let (members, ignored_files) = list_members(&mut zip, &known_paths, &mut budget)?;

    // The loose files are read all at once, each packed WAD when its turn comes (its own files at once).
    let read = |zip: &mut Zip, m: &Member| read_exactly(zip.by_index(m.index)?, m.size, &m.name);
    let loose: Vec<Option<ModEntry>> = members
        .par_iter()
        .map_init(
            || zip.clone(),
            |zip, m| {
                let Some((path_hash, path_hint)) = m.loose.clone() else { return Ok(None) };
                Ok(Some(ModEntry { wad: m.wad.clone(), path_hash, path_hint, data: read(zip, m)? }))
            },
        )
        .collect::<Result<_>>()?;
    let mut entries = Entries::default();
    let mut packed: Vec<Member> = Vec::new();
    for (m, entry) in members.into_iter().zip(loose) {
        match entry {
            Some(entry) => entries.push(entry, m.name)?,
            None => packed.push(m),
        }
    }
    entries.loose = entries.list.len();
    for m in packed {
        let wad = read(&mut zip, &m)?;
        unpack_embedded_wad(&m.wad, &wad, &known_paths, &mut entries, &mut budget)
            .with_context(|| format!("cannot read embedded WAD {}", m.name))?;
    }

    Ok(LoadedMod { archive_size, meta, entries: entries.list, game_data_yaml, thumbnail, background, ignored_files })
}

fn read_meta(zip: &mut Zip, path: &Path, budget: &mut SizeBudget) -> Result<Meta> {
    let mut out = Meta {
        meta: ModMetadata::unnamed("fantome", path),
        game_data_yaml: None,
        thumbnail: None,
        background: None,
        known_paths: HashMap::new(),
    };
    let mut images = MetaImages::default();
    for i in 0..zip.len() {
        let zf = zip.by_index(i)?;
        if zf.is_dir() {
            continue;
        }
        let name = zf.name().to_string();
        let lower = name.replace('\\', "/").to_ascii_lowercase();
        let size = zf.size();
        if lower == "meta/info.json" {
            let raw = read_declared(zf, size, budget, &name)?;
            if let Ok(info) = serde_json::from_slice(&raw) {
                read_info(&info, &mut out);
            }
        } else if lower == "meta/game_data/base/game_data.yaml" || lower == "meta/game_data/base/game_data.yml" {
            let raw = read_declared(zf, size, budget, &name)?;
            let txt = String::from_utf8(raw).with_context(|| format!("cannot read {name} (must be UTF-8 text)"))?;
            if !txt.trim().is_empty() {
                out.game_data_yaml = Some(txt);
            }
        } else if !lower.starts_with("meta/") {
            continue;
        } else if let Some((is_bg, rank, ext)) = images.wants(&lower, "meta/") {
            let buf = read_declared(zf, size, budget, &name)?;
            images.insert(is_bg, rank, ext, buf);
        } else if lower.starts_with("meta/hashes/") && lower.ends_with(".txt") {
            let raw = read_declared(zf, size, budget, &name)?;
            for line in String::from_utf8_lossy(&raw).lines() {
                let Some((hash, path)) = line.split_once(' ') else { continue };
                let path = path.trim().to_ascii_lowercase();
                if let (Ok(hash), false) = (u64::from_str_radix(hash.trim(), 16), path.is_empty()) {
                    out.known_paths.insert(hash, path);
                }
            }
        }
    }
    (out.thumbnail, out.background) = images.finish();
    Ok(out)
}

/// `META/info.json`: the mod's name, author and version, and in archives with layers the `game_data`
/// document of the base layer (as JSON, which is YAML too).
fn read_info(info: &serde_json::Value, out: &mut Meta) {
    let text = |key: &str| info.get(key).and_then(|x| x.as_str()).map(|s| s.trim().to_string());
    if let Some(name) = text("Name").filter(|s| !s.is_empty()) {
        out.meta.name = name;
    }
    if let Some(author) = text("Author") {
        out.meta.author = author;
    }
    if let Some(version) = text("Version") {
        out.meta.version = version;
    }
    if out.game_data_yaml.is_none() {
        let layers = info.get("Layers").and_then(|x| x.as_object());
        out.game_data_yaml = layers
            .into_iter()
            .flatten()
            .filter(|(name, _)| name.eq_ignore_ascii_case("base"))
            .find_map(|(_, layer)| layer.get("GameData").filter(|x| !x.is_null()))
            .map(|edits| edits.to_string());
    }
}

/// The files of `WAD/`: loose ones (`WAD/<wad>/<path>`) and packed WADs (`WAD/<wad>.wad.client`). Second
/// result: the members that are not mod content.
fn list_members(
    zip: &mut Zip,
    known_paths: &HashMap<u64, String>,
    budget: &mut SizeBudget,
) -> Result<(Vec<Member>, Vec<String>)> {
    let mut members: Vec<Member> = Vec::new();
    let mut ignored: Vec<String> = Vec::new();
    for index in 0..zip.len() {
        let zf = zip.by_index(index)?;
        if zf.is_dir() {
            continue;
        }
        let name = zf.name().replace('\\', "/");
        let size = zf.size();
        // Top-level folder names are matched in any letter case.
        let rest = match name.split_once('/') {
            Some((top, rest)) if top.eq_ignore_ascii_case("wad") => rest,
            Some((top, _)) if top.eq_ignore_ascii_case("meta") => continue,
            _ => {
                ignored.push(format!("{name} (outside META/ and WAD/)"));
                continue;
            }
        };

        let (wad, loose) = if let Some((folder, inner)) = rest.split_once('/') {
            let Some(wad) = normalize_wad_name(folder) else {
                ignored.push(format!("{name} (folder is not a .wad/.wad.client name)"));
                continue;
            };
            if inner.is_empty() {
                continue;
            }
            let (hash, path) = entry_path(inner);
            (wad, Some((hash, path.or_else(|| known_paths.get(&hash).cloned()))))
        } else if let Some(wad) = normalize_wad_name(rest) {
            (wad, None)
        } else {
            ignored.push(format!("{name} (not a .wad/.wad.client file)"));
            continue;
        };
        budget.take(size, &name)?;
        members.push(Member { index, name, size, wad, loose });
    }
    Ok((members, ignored))
}
