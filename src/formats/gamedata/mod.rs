//! Edits of property BINs written as a `game_data.yaml` document, the format of LeagueToolkit.
//!
//! A document lists `modules`: a `target` BIN and `edits`. An edit sets, adds to (`+`) or removes from
//! (`-`) a property named by a dotted path with `[index]` and `{key}` subscripts, or creates, clones
//! and removes whole `objects`. A value may be a plain literal, a literal with its type (`{u32: 5}`), a
//! `pointer`/`embed` struct, or a `ref` to the value of another property.

use crate::formats::propbin::{
    decode_object, encode_object, fnv1a_32, BinField, BinObject, BinPatch, BinStruct, BinValue, PropBin, KIND_BOOL,
    KIND_EMBED, KIND_F32, KIND_FILE, KIND_FLAG, KIND_HASH, KIND_I16, KIND_I32, KIND_I64, KIND_I8, KIND_LINK, KIND_LIST,
    KIND_LIST2, KIND_MAP, KIND_MTX44, KIND_NONE, KIND_OPTION, KIND_POINTER, KIND_RGBA, KIND_STRING, KIND_U16, KIND_U32,
    KIND_U64, KIND_U8, KIND_VEC2, KIND_VEC3, KIND_VEC4,
};
use crate::formats::{hash_from_hex, u32_at, u64_at};
use anyhow::{anyhow, bail, Result};
use serde_yaml::{Mapping, Value as YVal};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use xxhash_rust::xxh3::xxh3_64;
use xxhash_rust::xxh64::xxh64;

mod editor;
mod edits;
mod join;
mod schema;
mod values;

use editor::Editor;
pub use join::join_game_data;
use schema::{hash_width, parse_path, Segment, Sub};
pub use schema::{ClassSchema, Shape};
use values::*;

/// The edits of one target BIN.
#[derive(Debug, Clone)]
pub struct GameDataModule {
    pub target: String,
    pub target_hash: u64,
    pub edits: Vec<YVal>,
}

/// What applying the edits of one target BIN did.
#[derive(Debug, Default, Clone)]
pub struct GameDataReport {
    pub properties: usize,
    pub objects: usize,
    pub links: usize,
    /// One line per edit that could not be applied: what and why. A strict applier refuses the mod
    /// when this is not empty (see [`GameDataReport::ensure_complete`]).
    pub skipped_details: Vec<String>,
}

impl GameDataReport {
    fn skip(&mut self, detail: String) {
        self.skipped_details.push(detail);
    }

    /// True if every edit was applied.
    pub fn is_complete(&self) -> bool {
        self.skipped_details.is_empty()
    }

    /// Error listing every edit that could not be applied to `target` (up to 20, then a count).
    pub fn ensure_complete(&self, target: &str) -> Result<()> {
        if self.is_complete() {
            return Ok(());
        }
        bail!(
            "game_data.yaml: {} edit(s) for {target} cannot be applied:\n{}",
            self.skipped_details.len(),
            list_lines(&self.skipped_details, 20)
        )
    }
}

/// `  - line` per item, at most `max` lines, then `  ... and N more`.
pub fn list_lines(items: &[String], max: usize) -> String {
    let mut out: Vec<String> = items.iter().take(max).map(|s| format!("  - {s}")).collect();
    if items.len() > max {
        out.push(format!("  ... and {} more", items.len() - max));
    }
    out.join("\n")
}

/// The number written as `0x` and exactly `digits` hexadecimal digits.
fn fixed_hex(s: &str, digits: usize) -> Option<u64> {
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    if hex.len() != digits || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

/// Hash of an object, class or property: its name, or the hash itself in hexadecimal.
pub(crate) fn entry_hash(name: &str) -> u32 {
    fixed_hex(name, 8).map_or_else(|| fnv1a_32(name), |n| n as u32)
}

/// WAD path hash of a target: its path, or the hash itself as 16 hexadecimal digits.
fn target_hash_of(target: &str) -> u64 {
    hash_from_hex(target).unwrap_or_else(|| xxh64(target.to_ascii_lowercase().as_bytes(), 0))
}

fn kind_from_name(name: &str) -> Option<u8> {
    match name {
        "none" => Some(KIND_NONE),
        "bool" => Some(KIND_BOOL),
        "i8" => Some(KIND_I8),
        "u8" => Some(KIND_U8),
        "i16" => Some(KIND_I16),
        "u16" => Some(KIND_U16),
        "i32" => Some(KIND_I32),
        "u32" => Some(KIND_U32),
        "i64" => Some(KIND_I64),
        "u64" => Some(KIND_U64),
        "f32" => Some(KIND_F32),
        "vec2" => Some(KIND_VEC2),
        "vec3" => Some(KIND_VEC3),
        "vec4" => Some(KIND_VEC4),
        "mtx44" => Some(KIND_MTX44),
        "rgba" => Some(KIND_RGBA),
        "string" => Some(KIND_STRING),
        "hash" => Some(KIND_HASH),
        "file" => Some(KIND_FILE),
        "list" => Some(KIND_LIST),
        "list2" => Some(KIND_LIST2),
        "pointer" => Some(KIND_POINTER),
        "embed" => Some(KIND_EMBED),
        "link" => Some(KIND_LINK),
        "option" => Some(KIND_OPTION),
        "map" => Some(KIND_MAP),
        "flag" => Some(KIND_FLAG),
        _ => None,
    }
}

/// Parse a `game_data.yaml` document: `version` (optional, 1) and `modules` (a list of
/// `{ name?, target, edits: [batch, ...] }` or the compact form where the module's own keys are the
/// single batch). Strict: anything this parser does not understand is an error, never ignored.
pub fn parse_game_data_yaml(yaml_text: &str) -> Result<Vec<GameDataModule>> {
    let doc: YVal = serde_yaml::from_str(yaml_text)?;
    let Some(map) = doc.as_mapping() else {
        bail!("game_data.yaml: the document is not a mapping");
    };
    for (k, v) in map {
        match k.as_str() {
            Some("modules") => {}
            Some("version") => {
                if v.as_u64() != Some(1) {
                    bail!("game_data.yaml: unsupported version {}", yaml_key_str(v));
                }
            }
            _ => bail!("unsupported game_data feature: top-level key '{}'", yaml_key_str(k)),
        }
    }
    let Some(mods_val) = map.get("modules") else {
        return Ok(Vec::new());
    };
    let Some(seq) = mods_val.as_sequence() else {
        bail!("game_data.yaml: 'modules' is not a list");
    };

    let mut out = Vec::with_capacity(seq.len());
    for (i, raw) in seq.iter().enumerate() {
        let Some(m) = raw.as_mapping() else {
            bail!("game_data.yaml: module #{} is not a mapping", i + 1);
        };
        let Some(target) = m.get("target").and_then(|v| v.as_str()) else {
            bail!("game_data.yaml: module #{} has no 'target' string", i + 1);
        };
        let edits = if let Some(ed) = m.get("edits") {
            let Some(seq) = ed.as_sequence() else {
                bail!("game_data.yaml: 'edits' of module #{} ({target}) is not a list", i + 1);
            };
            for (k, _) in m {
                if !matches!(k.as_str(), Some("target" | "name" | "origin" | "edits")) {
                    bail!(
                        "unsupported game_data feature: module key '{}' next to 'edits' (module #{}, {target})",
                        yaml_key_str(k),
                        i + 1
                    );
                }
            }
            seq.clone()
        } else {
            // Compact form: the module's other keys are the only batch.
            let own = |k: &YVal| k.as_str().is_some_and(|k| !matches!(k, "target" | "name" | "origin"));
            vec![YVal::Mapping(m.iter().filter(|(k, _)| own(k)).map(|(k, v)| (k.clone(), v.clone())).collect())]
        };
        out.push(GameDataModule { target: target.to_string(), target_hash: target_hash_of(target), edits });
    }
    Ok(out)
}

/// Add the objects of a BIN to `out`, for `ref`s to another BIN than the target. The first BIN that
/// holds an object wins.
pub fn harvest_ref_objects(data: &[u8], out: &mut HashMap<u32, BinObject>) {
    let Ok(pb) = PropBin::parse(data) else {
        return;
    };
    for (&class, blob) in pb.classes.iter().zip(&pb.objects) {
        if let Entry::Vacant(free) = out.entry(u32_at(blob, 0)) {
            if let Ok(obj) = decode_object(class, blob) {
                free.insert(obj);
            }
        }
    }
}

/// Apply all edit batches of one target BIN; returns the new BIN and what was done. `shared_schema`
/// types properties and classes the target does not hold itself, `extra_refs` holds the objects of
/// other BINs that `ref`s may name.
pub fn apply_module_edits_with_refs(
    orig_bin: &[u8],
    edits: &[YVal],
    shared_schema: &ClassSchema,
    extra_refs: Option<&HashMap<u32, BinObject>>,
) -> Result<(Vec<u8>, GameDataReport)> {
    let mut editor = Editor::new(orig_bin, shared_schema, extra_refs)?;
    for batch in edits {
        editor.apply_batch(batch);
    }
    if editor.report.properties == 0 && editor.report.objects == 0 && editor.report.links == 0 {
        return Ok((orig_bin.to_vec(), editor.report));
    }
    editor.finish()
}

#[cfg(test)]
mod tests;
