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
mod moved;
mod schema;
mod values;

use editor::Editor;
pub use join::join_game_data;
pub(crate) use moved::{entry_names, follow_entries, Moved};
use schema::{hash_width, parse_path, Segment, Sub};
pub use schema::{ClassSchema, Shape};
use values::*;

/// The edits of one target BIN.
#[derive(Debug, Clone, PartialEq)]
pub struct GameDataModule {
    pub target: String,
    pub target_hash: u64,
    pub edits: Vec<YVal>,
}

/// One module from a `game_data.yaml` document, before entry-selected modules are bound to their
/// declaring BINs in the install.
#[derive(Debug, Clone, PartialEq)]
pub enum ParsedGameDataModule {
    /// Bound to one BIN by path or hash (`target:`).
    Target(GameDataModule),
    /// Bound per entry name to every stock BIN declaring that object (`entries:`).
    Entries(Vec<(String, YVal)>),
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

/// A `game_data.yaml` document with LeagueToolkit's YAML tags written out as the mappings they stand for, as
/// in the compiled form of a `.modpkg`: `!ref`, `!u32` and the other types, `!pointer`, `!embed` (with or
/// without `(Class)`), and `!Class` for a new object under the `objects` of a batch of edits.
pub(crate) fn read_document(yaml_text: &str) -> Result<YVal> {
    let mut doc: YVal = serde_yaml::from_str(yaml_text)?;
    if let Some(modules) = doc.get_mut("modules").and_then(YVal::as_sequence_mut) {
        for module in modules {
            // The batches of a module, or its own keys as the only one.
            tag_new_objects(module)?;
            for batch in module.get_mut("edits").and_then(YVal::as_sequence_mut).into_iter().flatten() {
                tag_new_objects(batch)?;
            }
        }
    }
    without_tags(doc)
}

/// Write out the class tags of the new objects of `batch`: `Name: !Class {..}`.
fn tag_new_objects(batch: &mut YVal) -> Result<()> {
    let Some(objects) = batch.get_mut("objects").and_then(YVal::as_mapping_mut) else { return Ok(()) };
    for (_, object) in objects.iter_mut() {
        if let YVal::Tagged(tagged) = object {
            let class = tag_name(&tagged.tag);
            let fields = std::mem::take(&mut tagged.value);
            *object = struct_body(&class, Some(&class), fields)?;
        }
    }
    Ok(())
}

/// The name of a YAML tag, without the `!`.
fn tag_name(tag: &serde_yaml::value::Tag) -> String {
    let tag = tag.to_string();
    tag.strip_prefix('!').unwrap_or(&tag).to_string()
}

/// `{class, set}` of a tagged value whose fields are `fields`.
fn struct_body(tag: &str, class: Option<&str>, fields: YVal) -> Result<YVal> {
    let mut body = Mapping::new();
    if let Some(class) = class {
        body.insert(YVal::from("class"), YVal::from(class));
    }
    match fields {
        YVal::Null => {}
        YVal::Mapping(m) if m.is_empty() => {}
        YVal::Mapping(m) => {
            body.insert(YVal::from("set"), YVal::Mapping(m));
        }
        _ => bail!("game_data.yaml: the value of '!{tag}' must be a mapping or null"),
    }
    Ok(YVal::Mapping(body))
}

/// `val` with every tag in it written out.
fn without_tags(val: YVal) -> Result<YVal> {
    Ok(match val {
        YVal::Sequence(items) => YVal::Sequence(items.into_iter().map(without_tags).collect::<Result<_>>()?),
        YVal::Mapping(map) => {
            YVal::Mapping(map.into_iter().map(|(k, v)| Ok((k, without_tags(v)?))).collect::<Result<_>>()?)
        }
        YVal::Tagged(tagged) => {
            let tag = tag_name(&tagged.tag);
            let inner = without_tags(tagged.value)?;
            let (key, inner) = match parse_struct_tag(&tag)? {
                // The null pointer.
                Some((which, None)) if inner.is_null() => (which.to_string(), YVal::Null),
                Some((which, class)) => (which.to_string(), struct_body(&tag, class, inner)?),
                None if tag == "ref" || kind_from_name(&tag).is_some() => (tag, inner),
                None => bail!("unsupported game_data YAML tag '!{tag}'"),
            };
            YVal::Mapping(Mapping::from_iter([(YVal::from(key), inner)]))
        }
        other => other,
    })
}

/// Parse `pointer`, `embed`, `pointer(Class)`, or `embed(Class)`.
fn parse_struct_tag(tag: &str) -> Result<Option<(&'static str, Option<&str>)>> {
    for which in ["pointer", "embed"] {
        if tag == which {
            return Ok(Some((which, None)));
        }
        if let Some(rest) = tag.strip_prefix(which).and_then(|s| s.strip_prefix('(')) {
            let Some(cls) = rest.strip_suffix(')') else {
                bail!("game_data.yaml: malformed tag '!{tag}'");
            };
            if cls.is_empty() {
                bail!("game_data.yaml: empty class in tag '!{tag}'");
            }
            return Ok(Some((which, Some(cls))));
        }
    }
    Ok(None)
}

const RESERVED_BINDINGS: [&str; 5] = ["overrides", "objects", "links", "+links", "-links"];

/// Parse a `game_data.yaml` document: `version` (optional, 1) and `modules` (each either a
/// `target:` module with `edits:` or compact keys, or an `entries:` module selecting objects by
/// entry name). Strict: anything this parser does not understand is an error, never ignored.
pub fn parse_game_data_document(yaml_text: &str) -> Result<Vec<ParsedGameDataModule>> {
    let doc = read_document(yaml_text)?;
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
        let has_target = m.contains_key("target");
        let has_entries = m.contains_key("entries");
        if has_target && has_entries {
            bail!("game_data.yaml: module #{} cannot have both 'target' and 'entries'", i + 1);
        }
        if !has_target && !has_entries {
            bail!("game_data.yaml: module #{} has neither 'target' nor 'entries'", i + 1);
        }
        if has_entries {
            for (k, _) in m {
                if !matches!(k.as_str(), Some("entries" | "name" | "origin")) {
                    bail!(
                        "unsupported game_data feature: module key '{}' next to 'entries' (module #{})",
                        yaml_key_str(k),
                        i + 1
                    );
                }
            }
            let Some(entries_map) = m.get("entries").and_then(YVal::as_mapping) else {
                bail!("game_data.yaml: 'entries' of module #{} is not a mapping", i + 1);
            };
            let mut entries = Vec::with_capacity(entries_map.len());
            for (ek, ev) in entries_map {
                let name = yaml_key_str(ek);
                if name.is_empty() {
                    bail!("game_data.yaml: module #{} has an empty entry name", i + 1);
                }
                if RESERVED_BINDINGS.contains(&name.as_str()) {
                    bail!("game_data.yaml: module #{}: reserved key '{name}' cannot be an entry name", i + 1);
                }
                let Some(em) = ev.as_mapping() else {
                    bail!("game_data.yaml: entry '{name}' in module #{} is not a mapping", i + 1);
                };
                for forbidden in ["overrides", "objects"] {
                    if em.contains_key(forbidden) {
                        bail!(
                            "unsupported game_data feature: '{forbidden}' is not allowed inside entry '{name}' (module #{})",
                            i + 1
                        );
                    }
                }
                entries.push((name, ev.clone()));
            }
            out.push(ParsedGameDataModule::Entries(entries));
            continue;
        }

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
        out.push(ParsedGameDataModule::Target(GameDataModule {
            target: target.to_string(),
            target_hash: target_hash_of(target),
            edits,
        }));
    }
    Ok(out)
}

/// Bind every [`ParsedGameDataModule::Entries`] module to the stock BIN(s) declaring each entry.
/// `find_bins` is called only when at least one entry must be resolved, and maps each requested
/// object hash (`u32`) to the path hashes (`u64`) of the BINs that declare it.
pub fn resolve_game_data_modules(
    parsed: Vec<ParsedGameDataModule>,
    find_bins: impl FnOnce(&HashSet<u32>) -> Result<HashMap<u32, Vec<u64>>>,
) -> Result<Vec<GameDataModule>> {
    let mut needed: HashSet<u32> = HashSet::new();
    for m in &parsed {
        if let ParsedGameDataModule::Entries(entries) = m {
            for (name, _) in entries {
                needed.insert(entry_hash(name));
            }
        }
    }
    let owners = if needed.is_empty() { HashMap::new() } else { find_bins(&needed)? };

    let mut out = Vec::new();
    let mut unresolved: Vec<String> = Vec::new();
    for m in parsed {
        match m {
            ParsedGameDataModule::Target(t) => out.push(t),
            ParsedGameDataModule::Entries(entries) => {
                for (name, body) in entries {
                    let h = entry_hash(&name);
                    let Some(bins) = owners.get(&h).filter(|v| !v.is_empty()) else {
                        unresolved.push(format!("'{name}' ({h:08x})"));
                        continue;
                    };
                    let mut sorted = bins.clone();
                    sorted.sort_unstable();
                    sorted.dedup();
                    let mut batch = Mapping::new();
                    batch.insert(YVal::String(name), body);
                    let batch = YVal::Mapping(batch);
                    for bin_hash in sorted {
                        out.push(GameDataModule {
                            target: format!("{bin_hash:016x}"),
                            target_hash: bin_hash,
                            edits: vec![batch.clone()],
                        });
                    }
                }
            }
        }
    }
    if !unresolved.is_empty() {
        bail!(
            "game_data.yaml: {} entry/entries declared by no installed BIN:\n{}",
            unresolved.len(),
            list_lines(&unresolved, 20)
        );
    }
    Ok(out)
}

/// Parse a `game_data.yaml` document whose modules all specify `target:` directly.
pub fn parse_game_data_yaml(yaml_text: &str) -> Result<Vec<GameDataModule>> {
    parse_game_data_document(yaml_text)?
        .into_iter()
        .map(|m| match m {
            ParsedGameDataModule::Target(t) => Ok(t),
            ParsedGameDataModule::Entries(_) => {
                bail!("game_data.yaml: 'entries' module requires the League install index to resolve targets")
            }
        })
        .collect()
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
