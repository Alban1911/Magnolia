//! The shaders a BIN defines, and giving them the name of the shader that hosts them.

use crate::files::norm_path;
use crate::formats::propbin::{decode_object, encode_object, fnv1a_32, is_prop_like, BinField, BinValue, PropBin};
use crate::packing::fit::BinGrowth;
use anyhow::Result;
use std::collections::{BTreeMap, HashSet};

/// `(shader, host)` pairs: the shader's lowercase `objectPath` and the host's `objectPath`.
pub type ShaderHosts = Vec<(String, String)>;

/// Whether an object of this class defines a shader.
pub(super) fn is_shader_def(class: u32) -> bool {
    class == fnv1a_32("CustomShaderDef") || class == fnv1a_32("FixedShaderDef")
}

/// The field with the shader's name in such an object: its bytes.
fn object_path(field: &mut BinField) -> Option<&mut Vec<u8>> {
    match &mut field.value {
        BinValue::String(name) if field.name == fnv1a_32("objectPath") => Some(name),
        _ => None,
    }
}

/// A shader a BIN defines.
pub(super) struct ShaderDef {
    /// `objectPath` as written.
    raw_name: Vec<u8>,
    /// Path hash of the defining object.
    pub object: u32,
}

impl ShaderDef {
    pub fn name(&self) -> String {
        String::from_utf8_lossy(&self.raw_name).into_owned()
    }

    /// The name as it is compared: lowercase, `/` separators.
    pub fn key(&self) -> String {
        norm_path(&self.name())
    }
}

/// The shaders `pb` defines. An object that cannot be decoded defines none.
pub(super) fn shader_defs(pb: &PropBin) -> Vec<ShaderDef> {
    let mut out = Vec::new();
    for (class, blob) in pb.classes.iter().zip(&pb.objects).filter(|(c, _)| is_shader_def(**c)) {
        let Ok(mut object) = decode_object(*class, blob) else { continue };
        for name in object.fields.iter_mut().filter_map(object_path) {
            out.push(ShaderDef { raw_name: std::mem::take(name), object: object.path_hash });
        }
    }
    out
}

/// [`shader_defs`] of the bytes of a file; none when it is not a BIN that can be read.
pub(super) fn shader_defs_in(data: &[u8]) -> Vec<ShaderDef> {
    if !is_prop_like(data) {
        return Vec::new();
    }
    PropBin::parse(data).map(|pb| shader_defs(&pb)).unwrap_or_default()
}

/// Rewrite `objectPath` inside every `CustomShaderDef`/`FixedShaderDef` object of `bin_data` whose
/// normalized `objectPath` appears in `rewrites` (`orig_lower -> host_object_path`).
///
/// `BinObject::path_hash` is kept untouched so every `StaticMaterialDef::shader` link still resolves
/// to the mod's definition. Returns `(bytes, count, used_pairs)` where `used_pairs` lists every
/// pair actually rewritten (sorted, deduplicated).
pub fn rewrite_shader_object_paths(
    bin_data: &[u8],
    rewrites: &BTreeMap<String, String>,
) -> Result<(Vec<u8>, usize, ShaderHosts)> {
    let unchanged = || Ok((bin_data.to_vec(), 0, Vec::new()));
    if rewrites.is_empty() || !is_prop_like(bin_data) {
        return unchanged();
    }
    let mut pb = PropBin::parse(bin_data)?;
    let mut changed = 0usize;
    let mut used: BTreeMap<String, String> = BTreeMap::new();
    for (class, blob) in pb.classes.iter().zip(&mut pb.objects).filter(|(c, _)| is_shader_def(**c)) {
        let mut object = decode_object(*class, blob)?;
        let before = changed;
        for name in object.fields.iter_mut().filter_map(object_path) {
            let key = norm_path(&String::from_utf8_lossy(name));
            if let Some(host) = rewrites.get(&key) {
                *name = host.as_bytes().to_vec();
                used.insert(key, host.clone());
                changed += 1;
            }
        }
        if changed > before {
            *blob = encode_object(&object)?;
        }
    }
    if changed == 0 {
        return unchanged();
    }
    Ok((pb.to_bytes(), changed, used.into_iter().collect()))
}

/// Whether `bin_data` contains any `CustomShaderDef`/`FixedShaderDef` whose normalized `objectPath`
/// is in `shader_keys`.
pub fn bin_defines_any_shader(bin_data: &[u8], shader_keys: &HashSet<String>) -> bool {
    !shader_keys.is_empty() && shader_defs_in(bin_data).iter().any(|d| shader_keys.contains(&d.key()))
}

/// Conservative size growth of `bin_data` when `rewrites` replaces shader `objectPath` strings.
pub fn shader_rewrite_growth(bin_data: &[u8], rewrites: &BTreeMap<String, String>) -> BinGrowth {
    let mut g = BinGrowth::default();
    if rewrites.is_empty() {
        return g;
    }
    for d in shader_defs_in(bin_data) {
        if let Some(host) = rewrites.get(&d.key()) {
            g.occurrences += 1;
            g.raw += (host.len() as u64).saturating_sub(d.raw_name.len() as u64);
            g.zstd += host.len() as u64 + 12;
        }
    }
    if g.occurrences > 0 {
        g.zstd += 32;
    }
    g
}
