//! What the BINs of some WADs teach about editing them: their class schema and the objects a `ref:` edit
//! can name.

use crate::formats::gamedata::{harvest_ref_objects, ClassSchema};
use crate::formats::propbin::BinObject;
use crate::formats::wad::{Toc, TocEntry};
use crate::game::index::GameIndex;
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// TOC entries of the BINs of `rel` (one per physical chunk).
fn prop_entries(index: &GameIndex, rel: &str) -> Result<Vec<TocEntry>> {
    let toc = index.toc(rel)?;
    let mut seen: HashSet<u32> = HashSet::new();
    let bins = index.bin_refs(rel)?.iter().filter_map(|b| toc.get(b.bin_path_hash));
    Ok(bins.filter(|e| seen.insert(e.off)).copied().collect())
}

/// Decode every PROP/PTCH BIN of `wads` (in parallel) and hand each to `f`.
pub(super) fn for_each_bin<T: Send>(
    index: &GameIndex,
    wads: &[String],
    f: impl Fn(&TocEntry, &[u8]) -> T + Sync,
) -> Result<Vec<T>> {
    let mut out = Vec::new();
    for rel in wads {
        let entries = prop_entries(index, rel)?;
        out.extend(index.read_all(rel, &entries, |e, bin| Some(f(e, &bin.ok()?)))?.into_iter().flatten());
    }
    Ok(out)
}

type RefObjects = HashMap<u32, BinObject>;

pub(super) struct Harvest {
    pub(super) schema: ClassSchema,
    /// Every object by path hash, when edits use `ref:`.
    pub(super) refs: Option<RefObjects>,
    pub(super) bins: usize,
}

/// The last [`Harvest`], with what it was read from: the tables of contents of the WADs as cached
/// by one [`GameIndex`] (compared by address, so another index never gets it) and `with_refs`.
type Kept = Option<(Vec<Arc<Toc>>, bool, Arc<Harvest>)>;
static KEPT: Mutex<Kept> = Mutex::new(None);

/// Free the harvest kept by [`harvest_schema`].
pub(crate) fn forget_harvest() {
    *KEPT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Class schema (and, when edits use `ref:`, every object by path hash) of all BINs of `wads`. Kept
/// until another one is asked for: the same mod asks for it when its files are claimed, when it
/// is checked and when it is applied.
pub(super) fn harvest_schema(index: &GameIndex, wads: &[String], with_refs: bool) -> Result<Arc<Harvest>> {
    let tocs: Vec<Arc<Toc>> = wads.iter().map(|w| index.toc(w)).collect::<Result<_>>()?;
    let kept = || KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, r, h)) = kept().as_ref() {
        if *r == with_refs && t.len() == tocs.len() && t.iter().zip(&tocs).all(|(a, b)| Arc::ptr_eq(a, b)) {
            return Ok(h.clone());
        }
    }
    // Read without the lock: this runs on the thread pool.
    let h = Arc::new(read_schema(index, wads, with_refs)?);
    *kept() = Some((tocs, with_refs, h.clone()));
    Ok(h)
}

fn read_schema(index: &GameIndex, wads: &[String], with_refs: bool) -> Result<Harvest> {
    let mut per: Vec<(u64, ClassSchema, Option<RefObjects>)> = for_each_bin(index, wads, |e, bin| {
        let mut sc = ClassSchema::new();
        sc.harvest_bin(bin);
        let refs = with_refs.then(|| {
            let mut m = HashMap::new();
            harvest_ref_objects(bin, &mut m);
            m
        });
        (e.path_hash, sc, refs)
    })?;
    let bins = per.len();
    // Deterministic merge order (first BIN by path hash wins for duplicated object names).
    per.sort_by_key(|p| p.0);
    let mut schema = ClassSchema::new();
    let mut refs: Option<RefObjects> = with_refs.then(HashMap::new);
    for (_, sc, r) in per {
        schema.merge(&sc);
        if let (Some(all), Some(r)) = (refs.as_mut(), r) {
            for (k, v) in r {
                all.entry(k).or_insert(v);
            }
        }
    }
    Ok(Harvest { schema, refs, bins })
}
