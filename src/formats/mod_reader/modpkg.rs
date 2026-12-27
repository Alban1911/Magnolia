//! `.modpkg` archives.

use super::limits::{read_exactly, zstd_at_once, SizeBudget};
use super::msgpack::{self, Value};
use super::*;
use xxhash_rust::xxh3::xxh3_64;

pub(super) const MAGIC: &[u8; 8] = b"_modpkg_";
/// The layer or WAD index of a chunk that has none.
const NONE: u32 = u32::MAX;

/// The archive's tables; the chunks' data stays in `bytes`.
struct Package<'a> {
    bytes: &'a [u8],
    paths: Vec<String>,
    wads: Vec<String>,
    base_layer: u32,
    chunks: Vec<Chunk>,
}

/// One stored file. Its indexes and its range were checked when it was read.
struct Chunk {
    path_hash: u64,
    data_offset: u64,
    zstd: bool,
    compressed_size: u64,
    uncompressed_size: u64,
    uncompressed_checksum: u64,
    path_index: u32,
    layer_index: u32,
    wad_index: u32,
}

struct ByteCursor<'a> {
    data: &'a [u8],
    off: usize,
}

impl<'a> ByteCursor<'a> {
    fn remaining(&self) -> usize {
        self.data.len() - self.off
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.remaining() {
            bail!("truncated .modpkg file");
        }
        let s = &self.data[self.off..self.off + n];
        self.off += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32_at(self.take(4)?, 0))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64_at(self.take(8)?, 0))
    }
    /// The size of a table of items of at least `min_size` bytes. Refused when the rest of the file
    /// cannot hold it, before anything is allocated.
    fn check_count(&self, count: usize, min_size: usize, what: &str) -> Result<usize> {
        if count.saturating_mul(min_size) > self.remaining() {
            bail!("damaged .modpkg: {count} {what}(s) declared but only {} B left", self.remaining());
        }
        Ok(count)
    }
    fn counted_name(&mut self) -> Result<String> {
        let len = self.u32()? as usize;
        String::from_utf8(self.take(len)?.to_vec()).context("invalid UTF-8 in .modpkg table")
    }
    fn terminated_name(&mut self) -> Result<String> {
        let len = self.data[self.off..]
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| anyhow::anyhow!("unterminated string in .modpkg"))?;
        let raw = self.take(len)?;
        self.off += 1;
        String::from_utf8(raw.to_vec()).context("invalid UTF-8 in .modpkg string")
    }
    /// A count, then that many zero-terminated names.
    fn name_table(&mut self, what: &str) -> Result<Vec<String>> {
        let count = self.u32()? as usize;
        (0..self.check_count(count, 1, what)?).map(|_| self.terminated_name()).collect()
    }
}

impl<'a> Package<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self> {
        let mut cur = ByteCursor { data: bytes, off: 0 };
        if cur.take(8)? != MAGIC {
            bail!("not a valid .modpkg");
        }
        let version = cur.u32()?;
        if version != 1 {
            bail!("unsupported .modpkg format version {version}");
        }
        let signature_len = cur.u32()? as usize;
        let chunk_count = cur.u32()? as usize;
        cur.take(signature_len)?;

        let layer_count = cur.u32()? as usize;
        let mut layers = Vec::with_capacity(cur.check_count(layer_count, 8, "layer")?);
        for _ in 0..layer_count {
            layers.push(cur.counted_name()?);
            let _priority = cur.u32()?;
        }
        let paths = cur.name_table("path")?;
        let wads = cur.name_table("WAD name")?;
        let base_layer = layers
            .iter()
            .position(|name| name.eq_ignore_ascii_case("base"))
            .ok_or_else(|| anyhow::anyhow!(".modpkg has no base layer"))? as u32;

        cur.take(cur.off.next_multiple_of(8) - cur.off)?;
        let mut chunks = Vec::with_capacity(cur.check_count(chunk_count, 61, "chunk record")?);
        for _ in 0..chunk_count {
            let path_hash = cur.u64()?;
            let data_offset = cur.u64()?;
            let compression = cur.u8()?;
            let compressed_size = cur.u64()?;
            let uncompressed_size = cur.u64()?;
            let _compressed_checksum = cur.u64()?;
            let uncompressed_checksum = cur.u64()?;
            let (path_index, layer_index, wad_index) = (cur.u32()?, cur.u32()?, cur.u32()?);
            if compression > 1
                || path_index as usize >= paths.len()
                || (layer_index != NONE && layer_index as usize >= layers.len())
                || (wad_index != NONE && wad_index as usize >= wads.len())
                || data_offset.saturating_add(compressed_size) > bytes.len() as u64
            {
                bail!("damaged or legacy unsupported .modpkg TOC record");
            }
            chunks.push(Chunk {
                path_hash,
                data_offset,
                zstd: compression == 1,
                compressed_size,
                uncompressed_size,
                uncompressed_checksum,
                path_index,
                layer_index,
                wad_index,
            });
        }
        Ok(Package { bytes, paths, wads, base_layer, chunks })
    }

    fn path(&self, chunk: &Chunk) -> &str {
        &self.paths[chunk.path_index as usize]
    }

    fn what(&self, chunk: &Chunk) -> String {
        format!(".modpkg chunk {}", self.path(chunk))
    }

    /// The content of a chunk already counted in the budget.
    fn unpack(&self, chunk: &Chunk) -> Result<Vec<u8>> {
        let start = chunk.data_offset as usize;
        let stored = &self.bytes[start..start + chunk.compressed_size as usize];
        let content = if !chunk.zstd {
            stored.to_vec()
        } else if let Some(v) = zstd_at_once(stored, chunk.uncompressed_size) {
            v
        } else {
            let dec = zstd::stream::read::Decoder::new(stored).context("zstd decoder init failed")?;
            read_exactly(dec, chunk.uncompressed_size, &self.what(chunk))?
        };
        if content.len() as u64 != chunk.uncompressed_size || xxh3_64(&content) != chunk.uncompressed_checksum {
            bail!("corrupted chunk in .modpkg: {}", self.path(chunk));
        }
        Ok(content)
    }

    fn read(&self, chunk: &Chunk, budget: &mut SizeBudget) -> Result<Vec<u8>> {
        budget.take(chunk.uncompressed_size, &self.what(chunk))?;
        self.unpack(chunk)
    }

    /// WAD, path hash and path of the file a chunk of the base layer holds. `None`: it names no WAD.
    fn target(&self, chunk: &Chunk) -> Option<(String, u64, Option<String>)> {
        let path = self.path(chunk);
        if chunk.wad_index != NONE {
            let wad = normalize_wad_name(&self.wads[chunk.wad_index as usize])?;
            let named = !path.is_empty() && !path.starts_with("0x");
            return Some((wad, chunk.path_hash, named.then(|| lower_path(path))));
        }
        let path = path.replace('\\', "/");
        let (folder, inner) = path.split_once('/')?;
        let (hash, hint) = entry_path(inner);
        Some((normalize_wad_name(folder)?, hash, hint))
    }
}

pub(super) fn load_modpkg(path: &Path, archive_size: u64) -> Result<LoadedMod> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let package = Package::parse(&bytes)?;
    let mut budget = SizeBudget::default();

    // A missing name or picture is not worth refusing a mod for. Metadata that cannot be read is: it may hold
    // the mod's `game_data`, which would be missing without a word.
    let mut meta = ModMetadata::unnamed("modpkg", path);
    let mut thumbnail: Option<(String, Vec<u8>)> = None;
    let mut game_data_yaml: Option<String> = None;
    for chunk in package.chunks.iter().filter(|c| c.layer_index == NONE && c.wad_index == NONE) {
        let p = lower_path(package.path(chunk));
        if p == "_meta_/info.msgpack" || p == "_meta_/metadata.msgpack" {
            let raw = package.read(chunk, &mut budget)?;
            if let Some(gd) = read_info(&raw, &mut meta).with_context(|| package.what(chunk))? {
                game_data_yaml = Some(gd);
            }
        } else if let Some(ext) = image_ext(&p).filter(|_| thumbnail.is_none() && p.starts_with("_meta_/")) {
            if let Ok(image) = package.read(chunk, &mut budget) {
                thumbnail = Some((ext.to_string(), image)).filter(|(_, image)| !image.is_empty());
            }
        }
    }

    let mut files: Vec<(&Chunk, (String, u64, Option<String>))> = Vec::new();
    let mut ignored_files: Vec<String> = Vec::new();
    for chunk in package.chunks.iter().filter(|c| c.layer_index == package.base_layer) {
        let path = package.path(chunk);
        let lower = lower_path(path);
        let file = lower.rsplit('/').next().unwrap_or_default();
        if chunk.wad_index == NONE && matches!(file, "game_data.yaml" | "game_data.yml") {
            let text = String::from_utf8(package.read(chunk, &mut budget)?)
                .with_context(|| format!("{path} is not UTF-8 text"))?;
            if !text.trim().is_empty() {
                game_data_yaml = Some(text);
            }
            continue;
        }
        let Some(target) = package.target(chunk) else {
            ignored_files.push(format!("{path} (no target .wad/.wad.client)"));
            continue;
        };
        budget.take(chunk.uncompressed_size, &package.what(chunk))?;
        files.push((chunk, target));
    }

    let unpacked: Vec<Vec<u8>> = files.par_iter().map(|(chunk, _)| package.unpack(chunk)).collect::<Result<_>>()?;
    let mut entries = Entries::default();
    for ((chunk, (wad, path_hash, path_hint)), data) in files.into_iter().zip(unpacked) {
        entries.push(ModEntry { wad, path_hash, path_hint, data }, package.path(chunk).to_string())?;
    }

    Ok(LoadedMod { archive_size, meta, entries: entries.list, game_data_yaml, thumbnail, ignored_files })
}

/// The mod's name, version and authors from the metadata chunk, plus the base layer's compiled
/// `game_data` document (when present and non-empty), serialized as YAML.
fn read_info(raw: &[u8], meta: &mut ModMetadata) -> Result<Option<String>> {
    if raw.is_empty() {
        return Ok(None);
    }
    let root = msgpack::read(raw).context("the information about the mod is damaged")?;
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(|s| s.trim().to_string());
    if let Some(name) = text(root.get("display_name").or_else(|| root.get("name"))).filter(|s| !s.is_empty()) {
        meta.name = name;
    }
    if let Some(version) = text(root.get("version")) {
        meta.version = version;
    }
    if let Some(Value::Array(authors)) = root.get("authors") {
        let names: Vec<String> = authors
            .iter()
            .filter_map(|a| match a {
                Value::Map(_) => text(a.get("name")),
                _ => text(Some(a)),
            })
            .filter(|s| !s.is_empty())
            .collect();
        if !names.is_empty() {
            meta.author = names.join(", ");
        }
    }
    let base_gd = match root.get("layers") {
        Some(Value::Array(layers)) => layers
            .iter()
            .find(|l| l.get("name").and_then(Value::as_str).is_some_and(|n| n.eq_ignore_ascii_case("base")))
            .and_then(|l| l.get("game_data")),
        Some(Value::Map(layers)) => layers
            .iter()
            .find(|(k, _)| k.as_str().is_some_and(|n| n.eq_ignore_ascii_case("base")))
            .and_then(|(_, l)| l.get("game_data")),
        _ => None,
    };
    let Some(gd) = base_gd.filter(|v| !matches!(v, Value::Null)) else {
        return Ok(None);
    };
    if matches!(gd.get("modules"), Some(Value::Array(mods)) if mods.is_empty()) {
        return Ok(None);
    }
    let gd = gd.to_yaml().context("its game_data holds a value of an unknown kind")?;
    Ok(Some(serde_yaml::to_string(&gd).context("its game_data cannot be read")?))
}
