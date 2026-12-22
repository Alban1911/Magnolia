//! The custom shaders of a mod: which it defines, uses and ships compiled files for.

use super::compiled::{
    bundled_shaders, bundles, parse_compiled_suffix, ShaderFileKey, ShaderStage, COMPILED_PREFIX, SEPARATORS,
};
use super::rewrite::shader_defs;
use super::spare::stock_shader_defs;
use super::{SHADERS_DEF_WAD, SHADER_CACHE_WAD};
use crate::files::norm_path;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{decode_object, is_prop_like, PropBin};
use crate::formats::wad::path_hash;
use crate::game::index::GameIndex;
use anyhow::{bail, Result};
use std::collections::{BTreeMap, HashMap, HashSet};

/// One custom shader defined, linked, and shipped by a mod (absent from the stock install).
#[derive(Debug, Clone)]
pub struct CustomShader {
    /// Original `objectPath` as written in the mod's BIN(s), e.g. `"Shaders/SkinnedMesh/AnimeShade"`.
    pub object_path: String,
    /// Lowercase `/`-normalized `objectPath`.
    pub key: String,
    /// Active compiled files to write into the allocated host shader's slots (`LoadedMod::entries` index).
    pub files: BTreeMap<ShaderFileKey, usize>,
    /// Every entry index in `LoadedMod::entries` claimed by this shader (sorted, unique): `files`, and
    /// the copies that are not used (legacy `.dx11` duplicates when `-dx11` is active), which would
    /// otherwise be planned as file overrides.
    pub claimed_entries: Vec<usize>,
}

/// The custom shaders of a mod ([`extract_custom_shaders`]).
#[derive(Debug, Clone, Default)]
pub struct OwnShaders {
    pub shaders: Vec<CustomShader>,
    /// Names of the shaders it defines and uses though neither it nor the game has their files.
    pub without_files: Vec<String>,
}

/// Extract every custom shader that `loaded` defines, links in applied BINs, and ships compiled
/// files for that the stock install does not have. Entries in `not_applied` load nothing and do not
/// count. A replaced file of a shader the game already has is left as an ordinary override.
///
/// Fails with an `UNHANDLED:` error when a custom shader's compiled files are incomplete or damaged.
pub fn extract_custom_shaders(
    loaded: &LoadedMod,
    not_applied: &HashSet<usize>,
    index: &GameIndex,
) -> Result<OwnShaders> {
    let mut out = OwnShaders::default();
    let defined = linked_shaders(loaded, not_applied);
    if defined.is_empty() {
        return Ok(out);
    }
    let stock = index.rel(SHADERS_DEF_WAD).map(|rel| stock_shader_defs(index, rel)).unwrap_or_default();
    let seps = separators(index, &stock);
    let in_game = |h: u64| !index.owners_of(h).is_empty();
    let mut by_hash: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, e) in loaded.entries.iter().enumerate() {
        by_hash.entry(e.path_hash).or_default().push(i);
    }
    for (key, name) in defined {
        let found = CompiledFiles::find(loaded, &by_hash, &key, seps);
        // A shader some compiled file of which the game has is a stock one: the mod overrides it (the
        // normal override path) and adds nothing.
        let known = seps.iter().any(|sep| {
            ShaderStage::ALL.iter().any(|&st| in_game(path_hash(&ShaderFileKey::index(st).asset_path(&key, sep))))
        });
        if found.files.is_empty() && found.unknown.is_empty() {
            if !known && !stock.iter().any(|(stock_name, _)| norm_path(stock_name) == key) {
                out.without_files.push(name);
            }
            continue;
        }
        if known || found.entries().any(|i| in_game(loaded.entries[i].path_hash)) {
            continue;
        }
        out.shaders.push(found.into_shader(loaded, name, key, seps)?);
    }
    Ok(out)
}

/// The shaders the applied BINs of `loaded` define and link to: normalized name -> name as written.
fn linked_shaders(loaded: &LoadedMod, not_applied: &HashSet<usize>) -> BTreeMap<String, String> {
    let mut defined: BTreeMap<String, (String, Vec<u32>)> = BTreeMap::new();
    let mut linked: HashSet<u32> = HashSet::new();
    let bins = loaded.entries.iter().enumerate().filter(|(i, e)| !not_applied.contains(i) && is_prop_like(&e.data));
    for (_, e) in bins {
        let Ok(pb) = PropBin::parse(&e.data) else { continue };
        for (class, blob) in pb.classes.iter().zip(&pb.objects) {
            if let Ok(object) = decode_object(*class, blob) {
                object.visit(&mut |v| linked.extend(v.link_target()));
            }
        }
        for (_, v) in pb.patches.iter().filter_map(|p| p.decode().ok()) {
            v.visit(&mut |v| linked.extend(v.link_target()));
        }
        for d in shader_defs(&pb) {
            defined.entry(d.key()).or_insert_with(|| (d.name(), Vec::new())).1.push(d.object);
        }
    }
    defined.retain(|_, (_, objects)| objects.iter().any(|o| linked.contains(o)));
    defined.into_iter().map(|(key, (name, _))| (key, name)).collect()
}

/// [`SEPARATORS`], first the one the installed `ShaderCache.dx11.wad.client` names the compiled files of
/// the shaders `defs` with (that of current patches when it cannot be told).
fn separators(index: &GameIndex, defs: &[(String, u32)]) -> [&'static str; 2] {
    let [new, old] = SEPARATORS;
    let Some(cache) = index.rel(SHADER_CACHE_WAD).and_then(|rel| index.toc(rel).ok()) else { return [new, old] };
    for (name, _) in defs {
        let key = norm_path(name);
        let named_with = |sep: &str| {
            [ShaderStage::Vs, ShaderStage::Ps]
                .iter()
                .any(|&st| cache.contains(path_hash(&ShaderFileKey::index(st).asset_path(&key, sep))))
        };
        if named_with(new) {
            return [new, old];
        }
        if named_with(old) {
            return [old, new];
        }
    }
    [new, old]
}

/// The compiled files a mod has for one shader.
struct CompiledFiles {
    /// Entries by separator and file.
    files: BTreeMap<(&'static str, ShaderFileKey), Vec<usize>>,
    /// Paths of DX11 files whose names are not understood.
    unknown: Vec<String>,
}

impl CompiledFiles {
    /// By path hint, and by path hash for archives without names: the index files first, then every
    /// bundle they declare. `by_hash`: the entries of the mod by path hash.
    fn find(loaded: &LoadedMod, by_hash: &HashMap<u64, Vec<usize>>, key: &str, seps: [&'static str; 2]) -> Self {
        let mut out = CompiledFiles { files: BTreeMap::new(), unknown: Vec::new() };
        let mut seen: HashSet<usize> = HashSet::new();
        let stem = format!("{COMPILED_PREFIX}{key}.");
        for (i, e) in loaded.entries.iter().enumerate() {
            let Some(path) = e.path_hint.as_deref().map(norm_path) else { continue };
            let Some(tail) = path.strip_prefix(&stem) else { continue };
            if let Some((file, sep)) = parse_compiled_suffix(tail) {
                out.files.entry((sep, file)).or_default().push(i);
                seen.insert(i);
            } else if tail.contains("dx11") {
                out.unknown.push(path);
            }
        }
        for sep in seps {
            let entries_of = |file: ShaderFileKey| {
                by_hash.get(&path_hash(&file.asset_path(key, sep))).map(Vec::as_slice).unwrap_or_default()
            };
            let mut add = |file: ShaderFileKey| {
                for &i in entries_of(file).iter().filter(|i| seen.insert(**i)) {
                    out.files.entry((sep, file)).or_default().push(i);
                }
            };
            for stage in ShaderStage::ALL {
                let indices = entries_of(ShaderFileKey::index(stage));
                if indices.is_empty() {
                    continue;
                }
                add(ShaderFileKey::index(stage));
                // A damaged index is refused later: one bundle is enough to know the shader by.
                let bundled = indices.iter().find_map(|&i| bundled_shaders(&loaded.entries[i].data)).unwrap_or(1);
                bundles(bundled).for_each(|b| add(ShaderFileKey { stage, bundle: Some(b) }));
            }
        }
        out
    }

    fn entries(&self) -> impl Iterator<Item = usize> + '_ {
        self.files.values().flatten().copied()
    }

    /// The shader made of these files, complete and readable, or why it cannot be installed. The files
    /// named like the install's (first of `seps`) are used, else those named the other way.
    fn into_shader(
        self,
        loaded: &LoadedMod,
        object_path: String,
        key: String,
        seps: [&'static str; 2],
    ) -> Result<CustomShader> {
        if !self.unknown.is_empty() {
            bail!(
                "UNHANDLED: custom shader '{object_path}' ships unsupported DX11 shader file(s): {}",
                self.unknown.join(", ")
            );
        }
        let sep = if self.files.keys().any(|(s, _)| *s == seps[0]) { seps[0] } else { seps[1] };
        let mut files: BTreeMap<ShaderFileKey, usize> = BTreeMap::new();
        for ((_, file), copies) in self.files.iter().filter(|((s, _), _)| *s == sep) {
            if copies.iter().any(|&i| loaded.entries[i].data != loaded.entries[copies[0]].data) {
                bail!(
                    "UNHANDLED: custom shader '{object_path}' ships two different copies of {}",
                    file.asset_path(&key, sep)
                );
            }
            files.insert(*file, copies[0]);
        }
        for stage in ShaderStage::ALL.into_iter().filter(|st| files.keys().any(|f| f.stage == *st)) {
            let index_file = ShaderFileKey::index(stage);
            let Some(&i) = files.get(&index_file) else {
                bail!(
                    "UNHANDLED: custom shader '{object_path}' is missing its {} index file ({})",
                    stage.as_str().to_uppercase(),
                    index_file.asset_path(&key, sep)
                );
            };
            let Some(bundled) = bundled_shaders(&loaded.entries[i].data) else {
                bail!(
                    "UNHANDLED: custom shader '{object_path}' has an invalid TOC3.0 file ({})",
                    index_file.asset_path(&key, sep)
                );
            };
            for file in bundles(bundled).map(|b| ShaderFileKey { stage, bundle: Some(b) }) {
                if !files.contains_key(&file) {
                    bail!(
                        "UNHANDLED: custom shader '{object_path}' declares {bundled} bundled {} shader(s) but is missing {}",
                        stage.as_str().to_uppercase(),
                        file.asset_path(&key, sep)
                    );
                }
            }
        }
        let mut claimed_entries: Vec<usize> = self.entries().collect();
        claimed_entries.sort_unstable();
        claimed_entries.dedup();
        Ok(CustomShader { object_path, key, files, claimed_entries })
    }
}
