//! Discovering unused Teamfight Tactics shaders in stock `ShaderCache.dx11.wad.client` that can host
//! custom shaders.

use super::compiled::{bundled_shaders, bundles, ShaderFileKey, ShaderStage, SEPARATORS};
use super::rewrite::shader_defs_in;
use super::uses::used_by_league;
use super::{SHADERS_DEF_WAD, SHADER_CACHE_WAD};
use crate::files::norm_path;
use crate::formats::propbin::is_prop_like;
use crate::formats::wad::{self, path_hash, TocEntry};
use crate::game::index::GameIndex;
use crate::game::livecheck::{mount_position, replaceable_mounts, MountPos};
use crate::log;
use crate::planning::league_wads;
use crate::planning::spare_slots::{is_tft_path, Remembered};
use anyhow::Result;
use std::collections::{BTreeMap, HashMap, HashSet};

/// One unused TFT shader in stock `DATA/FINAL/ShaderCache.dx11.wad.client`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpareShader {
    /// Original casing of `objectPath` (e.g. `"Shaders/SkinnedMesh/TFT_DistanceFade"`).
    pub object_path: String,
    /// `fnv1a_32` of `object_path` (the `CustomShaderDef` object's `path_hash`).
    pub def_hash: u32,
    /// Compiled file separator used by the install (`"-dx11"` or `".dx11"`).
    pub separator: String,
    /// Game-relative WAD path (`"DATA/FINAL/ShaderCache.dx11.wad.client"`).
    pub wad_rel: String,
    /// Unshared type-3 zstd slots of this shader in `ShaderCache.dx11.wad.client`.
    pub slots: BTreeMap<ShaderFileKey, TocEntry>,
}

impl SpareShader {
    /// The path hashes of its compiled files.
    pub fn files(&self) -> impl Iterator<Item = u64> + '_ {
        self.slots.values().map(|e| e.path_hash)
    }
}

pub(super) static KNOWN: Remembered<SpareShader> = Remembered::new(
    "spare_shaders.txt",
    1, // The version of the rules of `find_spare_shaders`.
    encode,
    decode,
    still_there,
);

/// The unused TFT shaders of `index` for a client in `locale`, remembered in memory and in the cache
/// folder until the game is patched. `not_stock` lists WADs currently replaced by containers: those a
/// container may replace hold no BINs, so the search can still proceed (its result is only written to
/// the cache folder when `stock`); any other one could hide what uses a shader, or be the shader cache.
pub fn spare_shaders<'i>(
    index: &'i GameIndex,
    locale: &str,
    stock: bool,
    not_stock: &[String],
) -> Option<&'i [SpareShader]> {
    if let Some(v) = index.spare_shaders.get() {
        return Some(v);
    }
    let shaders = KNOWN.get(index, locale, stock, || {
        let replaceable: HashSet<String> =
            replaceable_mounts(index, locale).into_iter().map(|m| norm_path(&m.rel)).collect();
        if not_stock.iter().any(|w| !replaceable.contains(&norm_path(w))) {
            return None;
        }
        let t = std::time::Instant::now();
        match find_spare_shaders(index, locale, not_stock) {
            Ok(v) => {
                eprintln!(
                    "[SHDR ] {} unused TFT shader host(s) in ShaderCache, found in {:.2}s",
                    v.len(),
                    t.elapsed().as_secs_f64()
                );
                Some(v)
            }
            Err(e) => {
                log::warn(format!("unused TFT shaders are not used: {e:#}"));
                None
            }
        }
    })?;
    Some(index.spare_shaders.get_or_init(|| shaders))
}

/// The unused TFT shaders of `index`, sorted by name, without reading the WADs `not_stock`. Fails if a
/// League WAD cannot be read (nothing is known to be unused then).
pub(super) fn find_spare_shaders(index: &GameIndex, locale: &str, not_stock: &[String]) -> Result<Vec<SpareShader>> {
    let (Some(cache_rel), Some(defs_rel)) = (index.rel(SHADER_CACHE_WAD), index.rel(SHADERS_DEF_WAD)) else {
        return Ok(Vec::new());
    };
    let not_stock: HashSet<String> = not_stock.iter().map(|w| norm_path(w)).collect();
    let mut league = league_wads(index, locale);
    league.retain(|w| !not_stock.contains(&norm_path(w)));
    let mounted: HashSet<&str> = league.iter().map(String::as_str).collect();

    let toc = index.toc(cache_rel)?;
    let reader = index.reader(cache_rel)?;
    let mut sharing: HashMap<u32, u32> = HashMap::new();
    toc.iter().for_each(|e| *sharing.entry(e.off).or_default() += 1);
    let is_free = |e: &TocEntry| {
        e.typ == wad::TYPE_ZSTD
            && !e.duplicate
            && e.csz > 0
            && sharing.get(&e.off) == Some(&1)
            && index.owners_of(e.path_hash).iter().all(|o| *o == cache_rel || !mounted.contains(o))
    };
    // Every compiled file of a shader; `None` when one is missing, damaged or cannot be written to.
    let slots_of = |key: &str, sep: &str| -> Option<BTreeMap<ShaderFileKey, TocEntry>> {
        let slot = |file: ShaderFileKey| toc.get(path_hash(&file.asset_path(key, sep))).copied();
        let mut slots = BTreeMap::new();
        for stage in ShaderStage::ALL {
            let Some(index_slot) = slot(ShaderFileKey::index(stage)) else { continue };
            if !is_free(&index_slot) {
                return None;
            }
            let bundled = bundled_shaders(&reader.entry(&index_slot).ok()?)?;
            slots.insert(ShaderFileKey::index(stage), index_slot);
            for file in bundles(bundled).map(|b| ShaderFileKey { stage, bundle: Some(b) }) {
                slots.insert(file, slot(file).filter(is_free)?);
            }
        }
        Some(slots)
    };
    let mut out: Vec<SpareShader> = Vec::new();
    for (object_path, def_hash) in stock_shader_defs(index, defs_rel) {
        if !is_tft_path(&object_path) {
            continue;
        }
        let key = norm_path(&object_path);
        let has_index =
            |sep: &str, st: ShaderStage| toc.contains(path_hash(&ShaderFileKey::index(st).asset_path(&key, sep)));
        let Some(sep) = SEPARATORS.into_iter().find(|sep| ShaderStage::ALL.iter().any(|&st| has_index(sep, st))) else {
            continue;
        };
        if let Some(slots) = slots_of(&key, sep) {
            let (separator, wad_rel) = (sep.to_string(), cache_rel.to_string());
            out.push(SpareShader { object_path, def_hash, separator, wad_rel, slots });
        }
    }
    if out.is_empty() {
        return Ok(out);
    }
    league.retain(|w| w != defs_rel && w != cache_rel);
    let used = used_by_league(index, locale, &league, &out)?;
    out.retain(|c| !used.contains(&c.def_hash));
    out.sort_by(|a, b| a.object_path.cmp(&b.object_path));
    Ok(out)
}

/// Every `(objectPath, path hash of the defining object)` of a shader the BINs of `wad_rel` define.
pub(super) fn stock_shader_defs(index: &GameIndex, wad_rel: &str) -> Vec<(String, u32)> {
    let Ok(toc) = index.toc(wad_rel) else { return Vec::new() };
    let Ok(reader) = index.reader(wad_rel) else { return Vec::new() };
    let mut out: BTreeMap<String, (String, u32)> = BTreeMap::new();
    for e in toc.iter() {
        if !matches!(e.typ, wad::TYPE_RAW | wad::TYPE_ZSTD | wad::TYPE_ZSTD_MULTI) || e.usz < 12 {
            continue;
        }
        if !reader.head(e, 4).is_ok_and(|head| is_prop_like(&head)) {
            continue;
        }
        let Ok(data) = reader.entry(e) else { continue };
        for d in shader_defs_in(&data) {
            out.entry(d.key()).or_insert_with(|| (d.name(), d.object));
        }
    }
    out.into_values().collect()
}

/// Whether a container mounted at `rel` hides the shader cache's own copy of a path it holds too: it is
/// mounted later, or nobody knows when.
pub fn hides_shader_cache(index: &GameIndex, rel: &str, locale: &str) -> bool {
    match (mount_position(index, rel, locale), mount_position(index, SHADER_CACHE_WAD, locale)) {
        (MountPos::At(p), MountPos::At(cache)) => p > cache,
        _ => true,
    }
}

fn still_there(index: &GameIndex, shaders: &[SpareShader]) -> bool {
    shaders.iter().all(|sh| {
        index.toc(&sh.wad_rel).is_ok_and(|toc| {
            sh.slots.values().all(|s| {
                toc.get(s.path_hash).is_some_and(|e| {
                    e.off == s.off && e.typ == s.typ && e.usz == s.usz && e.csz == s.csz && e.checksum == s.checksum
                })
            })
        })
    })
}

/// Per shader `>name|hash|separator|WAD` and a line per slot.
fn encode(shaders: &[SpareShader]) -> String {
    let mut o = String::new();
    for sh in shaders {
        o.push_str(&format!(">{}|{:08x}|{}|{}\n", sh.object_path, sh.def_hash, sh.separator, sh.wad_rel));
        for (fk, e) in &sh.slots {
            let b = match fk.bundle {
                None => "-".to_string(),
                Some(n) => n.to_string(),
            };
            o.push_str(&format!(
                "{} {b} {:016x} {} {} {} {} {:016x}\n",
                fk.stage.as_str(),
                e.path_hash,
                e.off,
                e.typ,
                e.usz,
                e.csz,
                e.checksum
            ));
        }
    }
    o
}

fn decode(text: &str) -> Option<Vec<SpareShader>> {
    let mut out: Vec<SpareShader> = Vec::new();
    for l in text.lines() {
        if let Some(rest) = l.strip_prefix('>') {
            let mut p = rest.split('|');
            let object_path = p.next()?.to_string();
            let def_hash = u32::from_str_radix(p.next()?, 16).ok()?;
            let separator = p.next()?.to_string();
            let wad_rel = p.next()?.to_string();
            if p.next().is_some() {
                return None;
            }
            out.push(SpareShader { object_path, def_hash, separator, wad_rel, slots: BTreeMap::new() });
            continue;
        }
        let mut f = l.split(' ');
        let stage = ShaderStage::from_str_tag(f.next()?)?;
        let bundle = match f.next()? {
            "-" => None,
            n => Some(n.parse::<u32>().ok()?),
        };
        let path_hash = u64::from_str_radix(f.next()?, 16).ok()?;
        let off = f.next()?.parse::<u32>().ok()?;
        let typ = f.next()?.parse::<u8>().ok()?;
        let usz = f.next()?.parse::<u32>().ok()?;
        let csz = f.next()?.parse::<u32>().ok()?;
        let checksum = u64::from_str_radix(f.next()?, 16).ok()?;
        if f.next().is_some() {
            return None;
        }
        let entry = TocEntry {
            path_hash,
            off,
            csz,
            usz,
            typ,
            subchunk_count: 0,
            duplicate: false,
            first_subchunk: 0,
            checksum,
        };
        out.last_mut()?.slots.insert(ShaderFileKey { stage, bundle }, entry);
    }
    Some(out)
}
