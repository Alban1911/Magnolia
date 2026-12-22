//! What editing the target BINs of a WAD takes from other BINs: the class schema and the objects a `ref:`
//! names.

use super::split::object_hash;
use crate::formats::gamedata::{entry_hash, ClassSchema};
use crate::formats::propbin::{decode_object, BinObject, PropBin};
use crate::formats::wad::{self, TocEntry};
use crate::game::index::GameIndex;
use anyhow::Result;
use rayon::prelude::*;
use serde_yaml::Value as YVal;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// Schema and `ref:` objects for editing the target BINs of one WAD.
pub(super) struct EditContext {
    pub(super) schema: ClassSchema,
    pub(super) refs: HashMap<u32, BinObject>,
    pub(super) warnings: Vec<String>,
    pub(super) linked_bins: usize,
    pub(super) wad_bins: usize,
}

/// Every object path hash named by a `ref:` anywhere in an edit batch.
pub(super) fn collect_ref_entries(v: &YVal, out: &mut HashSet<u32>) {
    match v {
        YVal::Mapping(m) => {
            for (k, val) in m {
                if let (Some("ref"), Some(s)) = (k.as_str(), val.as_str()) {
                    if let Some((entry, _)) = s.split_once(':') {
                        out.insert(entry_hash(entry));
                    }
                }
                collect_ref_entries(val, out);
            }
        }
        YVal::Sequence(s) => s.iter().for_each(|x| collect_ref_entries(x, out)),
        YVal::Tagged(t) => collect_ref_entries(&t.value, out),
        _ => {}
    }
}

/// An object of a BIN of the WAD.
struct Def {
    object: u32,
    bin: u64,
    class: u32,
    bytes: Vec<u8>,
}

/// Build the schema and `ref:` objects for editing the BINs `roots` (`(hash, stock bytes)`) of
/// `wad_rel`, from (1) the roots' dependency (linked) BINs, transitively, and (2) every other BIN of
/// the same WAD. A `ref:` resolves to the first definition found in (1) (link order); otherwise to
/// the definition in (2), which must agree across BINs (if not, the one held by most BINs wins and a
/// warning says so). The schema is harvested from all of them.
pub(super) fn edit_context(
    index: &GameIndex,
    wad_rel: &str,
    roots: &[(u64, &[u8])],
    needed: &HashSet<u32>,
    excluded: &[&str],
) -> Result<EditContext> {
    let mut schema = ClassSchema::new();
    let mut refs: HashMap<u32, BinObject> = HashMap::new();
    let mut warnings = Vec::new();
    let toc = index.toc(wad_rel)?;

    // (1) Dependency closure, breadth first (same WAD first, else wherever the install has it).
    let mut seen: HashSet<u64> = roots.iter().map(|r| r.0).collect();
    let mut queue: VecDeque<String> = VecDeque::new();
    for (_, b) in roots {
        if let Ok(pb) = PropBin::parse(b) {
            queue.extend(pb.dependencies.iter().map(|d| String::from_utf8_lossy(d).into_owned()));
        }
    }
    let mut linked_bins = 0usize;
    while let Some(dep) = queue.pop_front() {
        let h = wad::path_hash(&dep);
        if !seen.insert(h) {
            continue;
        }
        let loc = if toc.contains(h) {
            Some(wad_rel.to_string())
        } else {
            index.owners_of_excluding(h, excluded).first().map(|s| s.to_string())
        };
        let Some(loc) = loc else { continue };
        let Ok(Some(bytes)) = index.read_hash(&loc, h) else { continue };
        let Ok(pb) = PropBin::parse(&bytes) else { continue };
        linked_bins += 1;
        schema.harvest_bin(&bytes);
        for (c, blob) in pb.classes.iter().zip(&pb.objects) {
            let ph = object_hash(blob);
            if needed.contains(&ph) && !refs.contains_key(&ph) {
                if let Ok(obj) = decode_object(*c, blob) {
                    refs.insert(ph, obj);
                }
            }
        }
        queue.extend(pb.dependencies.iter().map(|d| String::from_utf8_lossy(d).into_owned()));
    }

    // (2) Every BIN of the WAD (one decode per stored chunk), in parallel.
    let bins = index.bin_refs(wad_rel)?;
    let mut offs: HashSet<u32> = HashSet::new();
    let entries: Vec<TocEntry> =
        bins.iter().filter_map(|b| toc.get(b.bin_path_hash).copied()).filter(|e| offs.insert(e.off)).collect();
    let unresolved: HashSet<u32> = needed.iter().copied().filter(|h| !refs.contains_key(h)).collect();
    let (wad_schema, defs): (ClassSchema, Vec<Def>) = entries
        .par_iter()
        .filter_map(|e| {
            let bytes = index.read_entry(wad_rel, e).ok()?;
            let pb = PropBin::parse(&bytes).ok()?;
            let mut sc = ClassSchema::new();
            sc.harvest_bin(&bytes);
            let defs: Vec<Def> = pb
                .classes
                .iter()
                .zip(&pb.objects)
                .filter(|(_, o)| unresolved.contains(&object_hash(o)))
                .map(|(c, o)| Def { object: object_hash(o), bin: e.path_hash, class: *c, bytes: o.clone() })
                .collect();
            Some((sc, defs))
        })
        .reduce(
            || (ClassSchema::new(), Vec::new()),
            |mut a, b| {
                a.0.merge(&b.0);
                a.1.extend(b.1);
                a
            },
        );
    schema.merge(&wad_schema);
    let mut by_obj: BTreeMap<u32, Vec<&Def>> = BTreeMap::new();
    for d in &defs {
        by_obj.entry(d.object).or_default().push(d);
    }
    for (ph, ds) in by_obj {
        // Identical definitions as one: how many BINs share it and the lowest hash of those. The most
        // common first, then the one with the lowest BIN hash.
        let mut variants: Vec<(usize, u64, &Def)> = Vec::new();
        for d in &ds {
            match variants.iter_mut().find(|(.., v)| v.class == d.class && v.bytes == d.bytes) {
                Some((count, bin, _)) => {
                    *count += 1;
                    *bin = d.bin.min(*bin);
                }
                None => variants.push((1, d.bin, d)),
            }
        }
        variants.sort_by_key(|&(count, bin, _)| (std::cmp::Reverse(count), bin));
        if variants.len() > 1 {
            warnings.push(format!(
                "ref:{ph:08x} is defined differently by {} BINs of {wad_rel}; used the definition {} of them share",
                ds.len(),
                variants[0].0
            ));
        }
        let d = variants[0].2;
        if let Ok(obj) = decode_object(d.class, &d.bytes) {
            refs.insert(ph, obj);
        }
    }
    Ok(EditContext { schema, refs, warnings, linked_bins, wad_bins: entries.len() })
}
