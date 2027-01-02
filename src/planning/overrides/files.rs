//! The plan: every file written, where it goes, and what is left out.

use super::banks::bank_id;
use super::{label_of, FileKey};
use crate::files::norm_path;
use crate::formats::wad::{self, TocEntry};
use crate::packing::fit::{bank_ref_growth, bin_growth_upper_bound, BinGrowth, PayloadKind, PayloadSize};
use crate::packing::pathsynth::{MAX_BANK_STEM, MAX_SYNTH_LEN, MIN_BANK_STEM};
use crate::planning::own_shader::shader_rewrite_growth;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use xxhash_rust::xxh3::xxh3_64;

/// Where a planned file goes.
#[derive(Debug, Clone)]
pub enum Placement {
    /// Written over its own stock slot (fit measured at zstd `level`).
    InPlace {
        /// The stock slot.
        entry: TocEntry,
        /// zstd level the fit was measured at.
        level: i32,
    },
    /// A PROP/PTCH BIN with a writable (type-3) stock slot whose final bytes depend on the
    /// redirect table: the slot assignment writes it in place when the rewritten BIN fits, else
    /// hosts it in the container with a stub in this slot.
    AtStockSlot {
        /// The stock slot.
        entry: TocEntry,
    },
    /// Moved into a container slot; the referrers (see [`PlannedFile::referrers`]) are rewritten.
    Relocated {
        /// May go into a type-0 (raw) slot (`slotprep::raw_slot_ok`).
        raw_allowed: bool,
        /// Hashes BINs may use to name it (its path hash, plus locale-segment variants), with the
        /// spelling when known.
        keys: Vec<(u64, Option<String>)>,
        /// Suffix of its synthesized reference when a key's spelling is unknown (`pathsynth`).
        suffix: String,
        /// Measured size of the original bytes ([`PlannedFile::size`]; BINs are grown for their
        /// rewrite by the slot assignment, [`OverridePlan::rewrite_growth`]).
        size: Option<PayloadSize>,
        /// Why it cannot stay in place.
        why: String,
    },
}

/// One file of the plan: a mod override or a stock BIN pulled in for rewriting.
#[derive(Debug, Clone)]
pub struct PlannedFile<'a> {
    /// Short human label (`<wad file>:<path or hash>`).
    pub label: String,
    /// Installed WAD (Game-relative path) the file belongs to.
    pub wad_rel: String,
    /// Path hash inside that WAD (after locale mapping).
    pub path_hash: u64,
    /// Plaintext path when known (after locale mapping).
    pub path: Option<String>,
    /// Content (borrowed from the mod, or the stock BIN read from the game).
    pub data: Cow<'a, [u8]>,
    /// `xxh3_64` of `data` (identical payloads share measurements and container slots).
    pub content: u64,
    /// Index of the input this file comes from; `None` for stock BINs.
    pub input: Option<usize>,
    /// Payload kind (from the bytes).
    pub kind: PayloadKind,
    /// Placement decision.
    pub placement: Placement,
    /// For relocated files: the BIN files (indices into [`OverridePlan::files`]) whose rewrite
    /// points at the new location, with `(string refs, FILE-hash refs)` counts.
    pub referrers: Vec<(usize, usize, usize)>,
    /// The stock entry of `path_hash` in `wad_rel`, when there is one.
    pub stock_entry: Option<TocEntry>,
    /// Every path hash of `wad_rel` stored in the same chunk as the stock entry
    /// (`GameIndex::chunk_aliases`, `path_hash` included; empty without a stock entry): writing
    /// the slot changes them all.
    pub aliases: Vec<u64>,
    /// A stock BIN whose `data` is changed already (a startup BIN that names another file of its own
    /// WAD, `boot`): written whatever else the plan does.
    pub edited: bool,
}

/// A mod file the engine cannot place, with the reason.
#[derive(Debug, Clone)]
pub struct Unplaceable {
    /// Short label of the file.
    pub label: String,
    /// Why.
    pub reason: String,
}

/// Output of [`plan`](super::plan).
///
/// A file that cannot be written in its own stock slot can only reach the game through a BIN that
/// names it. When none does (no BIN in any WAD of the played game modes, of the mod or of another
/// part of it, and no `game_data.yaml` string, not even through a derived name; non-BIN files such
/// as Lua scripts and mapgeo do not count and are listed in the warning), it is left out with a
/// warning: `inert`, `unreferenced` or `not_loaded`. A file some BIN names that cannot be placed is
/// `unplaceable`.
#[derive(Debug, Clone, Default)]
pub struct OverridePlan<'a> {
    /// Every file the plan writes somewhere.
    pub files: Vec<PlannedFile<'a>>,
    /// Textures of `files` that move, a second time: as they also go to their own stock slot, for the files that are
    /// not BINs and name them there.
    pub copies: Vec<PlannedFile<'a>>,
    /// Mod files that cannot be placed (the caller must fail with `UNHANDLED:`).
    pub unplaceable: Vec<Unplaceable>,
    /// Labels of the files whose path exists in no installed WAD: installed or not, nothing changes.
    pub inert: Vec<String>,
    /// `(label, why it cannot stay in its own slot)` of the files whose path exists in the install:
    /// the game keeps the original.
    pub unreferenced: Vec<(String, String)>,
    /// `(label, why)` of the textures that are not installed though the game has a place for them: another
    /// one is there, or they do not fit it. Each has a count in [`OverridePlan::warnings`].
    pub kept_stock: Vec<(String, String)>,
    /// `(label, why)` of the mod files whose WAD does not have their path and that only BINs which
    /// never load them from there name (other champions' or maps' BINs, with their own copy).
    pub not_loaded: Vec<(String, String)>,
    /// Whether some textures can only be installed at a lower quality, which is the user's choice
    /// ([`PlanEnv::lossless`](super::PlanEnv::lossless)).
    pub quality_matters: bool,
    /// Non-fatal notes for the user.
    pub warnings: Vec<String>,
}

impl Placement {
    /// A file that leaves its place because of `why`; the rest is filled in once every file that
    /// moves is known.
    pub(super) fn relocated(why: impl Into<String>) -> Placement {
        Placement::Relocated {
            raw_allowed: false,
            keys: Vec::new(),
            suffix: String::new(),
            size: None,
            why: why.into(),
        }
    }
}

impl<'a> PlannedFile<'a> {
    /// The stock BIN in `entry` of `wad_rel`, to be rewritten from `data`: at its stock slot when
    /// that can hold it or a PROP stub.
    pub(super) fn stock_bin(wad_rel: &str, entry: TocEntry, data: Vec<u8>, aliases: Vec<u64>) -> PlannedFile<'a> {
        PlannedFile {
            label: label_of(wad_rel, None, entry.path_hash),
            wad_rel: wad_rel.to_string(),
            path_hash: entry.path_hash,
            path: None,
            content: xxh3_64(&data),
            data: Cow::Owned(data),
            input: None,
            kind: PayloadKind::Prop,
            placement: if entry.typ == wad::TYPE_ZSTD {
                Placement::AtStockSlot { entry }
            } else {
                Placement::relocated(format!(
                    "stock BIN that references relocated files, in a storage type-{} slot that cannot hold it or a PROP stub",
                    entry.typ
                ))
            },
            referrers: Vec::new(),
            stock_entry: Some(entry),
            aliases,
            edited: false,
        }
    }

    /// A stock Wwise bank pulled in because its Play actions reference a relocated bank by ID.
    pub(super) fn stock_bank(
        wad_rel: &str,
        entry: TocEntry,
        data: Vec<u8>,
        aliases: Vec<u64>,
        placement: Placement,
    ) -> PlannedFile<'a> {
        PlannedFile {
            label: label_of(wad_rel, None, entry.path_hash),
            wad_rel: wad_rel.to_string(),
            path_hash: entry.path_hash,
            path: None,
            content: xxh3_64(&data),
            data: Cow::Owned(data),
            input: None,
            kind: PayloadKind::Bank,
            placement,
            referrers: Vec::new(),
            stock_entry: Some(entry),
            aliases,
            edited: false,
        }
    }

    /// True for PROP/PTCH payloads.
    pub fn is_bin(&self) -> bool {
        self.kind == PayloadKind::Prop
    }

    /// True for a file that moves into a container slot.
    pub fn is_relocated(&self) -> bool {
        matches!(self.placement, Placement::Relocated { .. })
    }

    /// A relocated texture that would stay in its stock slot if it were small enough.
    pub(crate) fn is_resizable(&self) -> bool {
        self.is_relocated() && self.kind.is_texture() && self.stock_entry.is_some_and(|e| e.typ != wad::TYPE_ZSTD_MULTI)
    }

    pub(super) fn key(&self) -> FileKey {
        (norm_path(&self.wad_rel), self.path_hash)
    }

    /// Why a relocated file cannot stay in place.
    pub(super) fn why(&self) -> &str {
        match &self.placement {
            Placement::Relocated { why, .. } => why,
            _ => "",
        }
    }

    /// Hashes BINs may use to name a relocated file, with the spelling when known.
    pub(super) fn moved_keys(&self) -> &[(u64, Option<String>)] {
        match &self.placement {
            Placement::Relocated { keys, .. } => keys,
            _ => &[],
        }
    }

    /// Measured size of the bytes.
    pub(crate) fn size(&self) -> PayloadSize {
        match &self.placement {
            Placement::Relocated { size: Some(size), .. } => *size,
            _ => PayloadSize::measure(&self.data),
        }
    }

    /// Count one more set of references of BIN `j` (`strings`, and `hashes` of kind FILE) to this file.
    pub(super) fn add_referrer(&mut self, j: usize, strings: usize, hashes: usize) {
        match self.referrers.iter_mut().find(|r| r.0 == j) {
            Some(r) => {
                r.1 += strings;
                r.2 += hashes;
            }
            None => self.referrers.push((j, strings, hashes)),
        }
    }
}

impl OverridePlan<'_> {
    /// True if some file needs a container slot (relocated files, or BINs that may be hosted).
    pub fn needs_container(&self) -> bool {
        self.files.iter().any(|f| !matches!(f.placement, Placement::InPlace { .. }))
    }

    /// Number of relocated files.
    pub fn relocated_count(&self) -> usize {
        self.files.iter().filter(|f| f.is_relocated()).count()
    }

    /// Indices of the relocated files.
    pub(super) fn relocated(&self) -> Vec<usize> {
        self.files.iter().enumerate().filter(|(_, f)| f.is_relocated()).map(|(i, _)| i).collect()
    }

    /// Every hash BINs may use to name a relocated file.
    pub(crate) fn relocated_keys(&self) -> HashSet<u64> {
        self.files.iter().flat_map(|f| f.moved_keys()).map(|k| k.0).collect()
    }

    /// Bank IDs of every relocated Wwise bank in the plan.
    pub(crate) fn moved_bank_ids(&self) -> HashSet<u32> {
        self.files.iter().filter(|f| f.is_relocated()).filter_map(|f| bank_id(&f.data)).collect()
    }

    /// How much file `i`, a Wwise bank, may grow (and shrink) when its references to `moved_ids`
    /// are remapped after packing (`bank_ref_growth`).
    pub(crate) fn bank_growth(&self, i: usize, moved_ids: &HashSet<u32>) -> (BinGrowth, u64) {
        if self.files[i].kind != PayloadKind::Bank || moved_ids.is_empty() {
            return (BinGrowth::default(), 0);
        }
        bank_ref_growth(&self.files[i].data, moved_ids, MIN_BANK_STEM, MAX_BANK_STEM)
    }

    /// How much file `i`, a BIN, may grow when it is rewritten for the relocated files (`keys`:
    /// [`OverridePlan::relocated_keys`]) and for `shaders`, whatever slots those get.
    pub(crate) fn rewrite_growth(
        &self,
        i: usize,
        keys: &HashSet<u64>,
        shaders: &BTreeMap<String, String>,
    ) -> BinGrowth {
        let data = &self.files[i].data;
        let mut g = bin_growth_upper_bound(data, keys, MAX_SYNTH_LEN);
        // FILE hashes are rewritten 8 -> 8 bytes: no raw growth, but each new hash may cost
        // its 8 bytes as literals plus one extra sequence (same reasoning as the string bound).
        let hashes: usize = self.files.iter().flat_map(|f| &f.referrers).filter(|r| r.0 == i).map(|r| r.2).sum();
        g.zstd += hashes as u64 * 20;
        let s = shader_rewrite_growth(data, shaders);
        BinGrowth { occurrences: g.occurrences + s.occurrences, raw: g.raw + s.raw, zstd: g.zstd + s.zstd }
    }

    /// The files that go to a stock slot, as they are, rewritten or as a stub.
    pub(crate) fn in_stock_slots(&self) -> impl Iterator<Item = &PlannedFile<'_>> {
        self.files.iter().filter(|f| !f.is_relocated()).chain(&self.copies)
    }

    /// Every stock entry this plan writes (in place, in-place BIN or stub), with every path stored
    /// in the same chunk ([`PlannedFile::aliases`]): `(lowercase Game-relative WAD path,
    /// path_hash)`, sorted. These are the exact locks of the part.
    pub fn stock_writes(&self) -> Vec<(String, u64)> {
        let written = self.in_stock_slots().flat_map(|f| {
            let (wad, hash) = f.key();
            let hashes = if f.aliases.is_empty() { vec![hash] } else { f.aliases.clone() };
            hashes.into_iter().map(move |h| (wad.clone(), h))
        });
        super::unique(written.collect())
    }

    /// The stored chunks among them (WAD and offset) that hold stock BINs rewritten only for the files that
    /// move.
    pub fn follows(&self) -> Vec<(String, u32)> {
        let stock = self.files.iter().filter(|f| !f.is_relocated() && f.input.is_none() && !f.edited);
        super::unique(stock.filter_map(|f| Some((norm_path(&f.wad_rel), f.stock_entry?.off))).collect())
    }

    /// `UNHANDLED: ...` error text for the unplaceable files (up to 20, then a count), or `None`.
    pub fn unhandled_error(&self) -> Option<String> {
        if self.unplaceable.is_empty() {
            return None;
        }
        let mut s = format!("UNHANDLED: {} file(s) cannot be placed:", self.unplaceable.len());
        for u in self.unplaceable.iter().take(20) {
            s.push_str(&format!("\n  - {}: {}", u.label, u.reason));
        }
        if self.unplaceable.len() > 20 {
            s.push_str(&format!("\n  ... and {} more", self.unplaceable.len() - 20));
        }
        Some(s)
    }

    pub(super) fn refuse(&mut self, label: impl Into<String>, reason: impl Into<String>) {
        self.unplaceable.push(Unplaceable { label: label.into(), reason: reason.into() });
    }

    /// Take the files `idx` out of the plan; the referrers that stay follow their new indices.
    pub(super) fn remove(&mut self, idx: &[usize]) {
        if idx.is_empty() {
            return;
        }
        let drop: HashSet<usize> = idx.iter().copied().collect();
        let kept = (0..self.files.len()).filter(|i| !drop.contains(i));
        let new_index: HashMap<usize, usize> = kept.enumerate().map(|(new, old)| (old, new)).collect();
        let mut old = 0..;
        self.files.retain(|_| old.next().is_some_and(|i| new_index.contains_key(&i)));
        for f in &mut self.files {
            f.referrers = f.referrers.iter().filter_map(|&(j, s, h)| Some((*new_index.get(&j)?, s, h))).collect();
        }
    }
}
