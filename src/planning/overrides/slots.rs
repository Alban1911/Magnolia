//! Assigning planned files to container slots.

use super::banks::bank_id_map;
use super::fits::in_place_fit;
use super::given::Given;
use super::{unique, wad_file_name, OverridePlan, Placement};
use crate::catalog::{ContainerSlot, ContainerWad};
use crate::files::norm_path;
use crate::formats::propbin::{build_stub_bin, BankTarget, DUMMY_OVERHEAD};
use crate::formats::wad::{self, TocEntry};
use crate::game::index::bin_reference_hashes;
use crate::game::livecheck::is_boot_wad;
use crate::packing::fit::{fit, may_fit_tighter, BinGrowth, PayloadSize, SlotDims, MAX_LEVEL, TIGHT_LEVEL};
use crate::packing::pack::{pack, PackItem, PackResult, Unfitted};
use crate::packing::pathsynth::{short_link, RedirectJob, RefPaths, SlotRedirects, MAX_SUFFIX, MAX_SYNTH_LEN};
use crate::packing::slotprep::raw_slot_ok;
use crate::packing::stub::{needs_short_link, stub_for, takes_stub};
use crate::planning::own_shader::rewrite_shader_object_paths;
use anyhow::{bail, Result};
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use xxhash_rust::xxh64::xxh64;

/// Options of [`assign_with_shaders`].
#[derive(Debug, Clone, Copy)]
pub struct AssignOptions<'g> {
    /// Measure again at zstd levels 19 and 22 what level 3 finds too large: in-place BINs, hosted
    /// BINs and the last few relocated files (slower; use for the final assignment and for a
    /// container that failed without it, not for ranking containers).
    pub tight: bool,
    /// The paths the slots are given.
    pub paths: RefPaths,
    /// What was decided before about some files.
    pub given: Option<&'g Given<'g>>,
}

/// What a container slot receives.
#[derive(Debug, Clone)]
pub struct AssignedSlot {
    /// Slot path (catalog plaintext; for messages only: the slot is referenced through `ref_path`).
    pub slot_path: String,
    /// Slot path hash.
    pub slot_hash: u64,
    /// The synthesized path BINs use for this slot's (first) file (hash = `slot_hash`); a bank
    /// stored here gets its ID from this path's stem; a hosted BIN's stub links to it.
    pub ref_path: String,
    /// Plan files stored here (identical content shares one slot).
    pub files: Vec<usize>,
    /// True for a hosted BIN (its stock slot gets a stub), false for a relocated file.
    pub hosted_bin: bool,
}

/// Final placement of a BIN that has a stock slot.
#[derive(Debug, Clone)]
pub enum BinPlacement {
    /// Rewritten BIN written over its stock slot.
    InPlace {
        /// zstd level the fit was measured at.
        level: i32,
        /// What is written, when it was made to find out.
        stored: Option<Arc<Vec<u8>>>,
    },
    /// Rewritten BIN in container slot `slots[slot]`, stub in the stock slot.
    Hosted {
        /// Index into [`SlotAssignment::slots`].
        slot: usize,
    },
}

/// Output of [`assign_with_shaders`].
#[derive(Debug, Clone)]
pub struct SlotAssignment {
    /// Catalog id of the container.
    pub container_id: String,
    /// Container slots used.
    pub slots: Vec<AssignedSlot>,
    /// Final bytes of every BIN file of the plan (rewritten) and their reference counts.
    pub bin_bytes: HashMap<usize, (Vec<u8>, usize)>,
    /// Placement of every [`Placement::AtStockSlot`] file.
    pub bins: HashMap<usize, BinPlacement>,
    /// Bank-ID changes of the relocated banks ([`bank_id_map`]): applied to every bank written.
    pub bank_ids: HashMap<u32, BankTarget>,
    /// Custom shader host assignments `(orig objectPath lower, host objectPath)` rewritten in BINs.
    pub shaders_used: Vec<(String, String)>,
}

/// Why a container cannot take a plan (see [`assign_with_shaders`]).
#[derive(Debug, Clone)]
pub struct AssignFailure {
    /// True when the tighter check ([`AssignOptions::tight`]) may still succeed: only hosting
    /// rewritten BINs failed, or only a few relocated files, on their compressed size alone.
    pub hosting_stage: bool,
    /// One line per file that found no slot.
    pub reasons: Vec<String>,
}

/// Up to this many files without a slot are measured again at higher zstd levels (seconds per
/// file of several MB): more than that is a container far too small, not a near miss.
const TIGHT_FILES: usize = 8;

/// Length of the links of stubs: every hosted BIN gets a synthesized `.bin` path (fixed length).
const LINK_LEN: usize = MAX_SYNTH_LEN - MAX_SUFFIX + ".bin".len();

/// The zstd level to measure `size` at next, if one is left that may make it fit one of `slots`
/// ([`may_fit_tighter`]).
fn next_level<'s>(size: &PayloadSize, mut slots: impl Iterator<Item = &'s ContainerSlot>) -> Option<i32> {
    slots.any(|s| may_fit_tighter(size, SlotDims::from(s))).then_some(if size.level < TIGHT_LEVEL {
        TIGHT_LEVEL
    } else {
        MAX_LEVEL
    })
}

/// Can a PROP stub in `entry` hold a link of `len` characters (stub = 18 B + path)? Measured with
/// an incompressible stand-in path. Only gaps >= the PROP padding minimum are considered (the
/// exact-size case is ignored), which keeps it monotone in `len`.
fn stub_holds(entry: &TocEntry, len: usize) -> bool {
    if entry.typ != wad::TYPE_ZSTD {
        return false;
    }
    let mut s = String::with_capacity(len);
    let mut x: u32 = 0x9E37_79B9;
    for _ in 0..len {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        s.push(b"abcdefghijklmnopqrstuvwxyz0123456789_/."[(x % 39) as usize] as char);
    }
    let stub = build_stub_bin(&s);
    let gap = (entry.usz as usize).saturating_sub(stub.len());
    gap >= DUMMY_OVERHEAD && stub_fits(entry, &stub)
}

/// Longest link a PROP stub in `entry` can hold ([`stub_holds`]), for messages; 0 if the slot
/// cannot hold any stub.
fn stub_capacity(entry: &TocEntry) -> usize {
    if !stub_holds(entry, 1) {
        return 0;
    }
    let (mut lo, mut hi) = (0usize, 1024usize);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if stub_holds(entry, mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

fn stub_fits(entry: &TocEntry, stub: &[u8]) -> bool {
    takes_stub(stub, entry, "").is_ok()
}

/// `label`, the first of `n` files with the same content.
fn with_twins(label: &str, n: usize) -> String {
    if n > 1 {
        format!("{label} (+{} identical)", n - 1)
    } else {
        label.to_string()
    }
}

/// Assign container slots for `plan` in `container`, using only the slots for which
/// `usable(slot_index, slot)` is true (type 0/3 only), and rewrite `CustomShaderDef`/`FixedShaderDef`
/// `objectPath` fields according to `shaders` (`orig_lower -> host_object_path`). Returns
/// `Ok(Err(failure))` when the container cannot take everything (the caller may try another
/// container), `Err` on hard errors (a BIN that cannot be rewritten, ...).
///
/// Order: relocated files first (exact sizes; relocated BINs sized for the longest synthesized
/// path, [`OverridePlan::rewrite_growth`]), which fixes the redirect table; then every BIN is
/// rewritten; BINs with a stock slot go in place when they fit, else into a container slot their stub
/// links to (synthesized `.bin` path). Identical payloads share a slot. Slot names are irrelevant
/// (universal slots): every reference uses a synthesized path.
pub fn assign_with_shaders<'p>(
    plan: &'p OverridePlan<'p>,
    container: &ContainerWad,
    usable: &dyn Fn(usize, &ContainerSlot) -> bool,
    opts: AssignOptions<'p>,
    shaders: &'p BTreeMap<String, String>,
) -> Result<std::result::Result<SlotAssignment, AssignFailure>> {
    let free = container.slots.iter().enumerate().filter(|(i, s)| (s.t == 0 || s.t == 3) && usable(*i, s));
    let mut a = Assigner {
        plan,
        opts,
        shaders,
        free: free.map(|(_, s)| s.clone()).collect(),
        reserved: opts.given.iter().flat_map(|g| g.slots.values().copied()).collect(),
        taken: HashSet::new(),
        slots: Vec::new(),
    };
    if let Err(failure) = a.place_relocated()? {
        return Ok(Err(failure));
    }
    let redirects = a.redirects()?;
    let (bin_bytes, shaders_used) = a.rewrite_bins(&redirects)?;
    a.check_reached(&bin_bytes)?;
    let bins = match a.place_bins(&bin_bytes)? {
        Ok(bins) => bins,
        Err(failure) => return Ok(Err(failure)),
    };
    let relocated = a.slots.iter().filter(|s| !s.hosted_bin);
    let bank_ids = bank_id_map(relocated.map(|s| (plan.files[s.files[0]].data.as_ref(), s.ref_path.as_str())));
    let container_id = container.id.clone();
    Ok(Ok(SlotAssignment { container_id, slots: a.slots, bin_bytes, bins, bank_ids, shaders_used }))
}

struct Assigner<'p> {
    plan: &'p OverridePlan<'p>,
    opts: AssignOptions<'p>,
    shaders: &'p BTreeMap<String, String>,
    /// The slots that may be used.
    free: Vec<ContainerSlot>,
    /// Those reserved for one file each ([`Given::slots`]).
    reserved: HashSet<u64>,
    /// The path hashes of those used so far.
    taken: HashSet<u64>,
    slots: Vec<AssignedSlot>,
}

/// Relocated files with the same content, for one slot.
struct Group {
    files: Vec<usize>,
    raw_allowed: bool,
    size: PayloadSize,
    /// What a rewrite (BIN paths/shaders or bank ID/STID remap) may add, plus extra shrink.
    growth: Option<(BinGrowth, u64)>,
}

/// A BIN that needs a container slot and a stub in its stock slot: every file with the same bytes.
type Hosted = Vec<(usize, TocEntry)>;

/// Where BINs find the relocated files.
struct Redirects {
    common: SlotRedirects,
    /// For the BINs that name a path with several places.
    own: HashMap<usize, SlotRedirects>,
}

/// Final bytes and reference count of each BIN.
type BinBytes = HashMap<usize, (Vec<u8>, usize)>;

/// The keys `places` gives different values.
fn ambiguous(places: impl Iterator<Item = (u64, u64)>) -> HashSet<u64> {
    let mut first: HashMap<u64, u64> = HashMap::new();
    places.filter(|&(key, place)| *first.entry(key).or_insert(place) != place).map(|(key, _)| key).collect()
}

impl Assigner<'_> {
    fn suffix_of(&self, i: usize) -> String {
        match &self.plan.files[i].placement {
            Placement::Relocated { suffix, .. } => suffix.clone(),
            _ => ".bin".to_string(),
        }
    }

    /// The hash the path of slot `slot_hash`, which holds file `i`, is made for. A stand-in goes by the file,
    /// not by the slot: the BINs that name it are then the same bytes, measured once, wherever it goes.
    fn named_after(&self, slot_hash: u64, i: usize) -> u64 {
        let f = &self.plan.files[i];
        match self.opts.paths {
            RefPaths::Real => slot_hash,
            RefPaths::StandIn => xxh64(norm_path(&f.wad_rel).as_bytes(), f.path_hash),
        }
    }

    /// The slot reserved for file `i`.
    fn own_slot(&self, i: usize) -> Option<&ContainerSlot> {
        let h = *self.opts.given?.slots.get(&i)?;
        self.free.iter().find(|s| s.hash() == Some(h))
    }

    /// The relocated files, identical content together (hash match confirmed byte for byte;
    /// identical BINs are rewritten identically).
    fn groups(&self) -> Vec<Group> {
        let files = &self.plan.files;
        let keys = self.plan.relocated_keys();
        let moved_bank_ids = self.plan.moved_bank_ids();
        // BINs naming a path that has several relocated copies with different content: rewritten with
        // the copy they load, so equal ones may end up different (never merged).
        let several = ambiguous(files.iter().flat_map(|f| f.moved_keys().iter().map(|k| (k.0, f.content))));
        let picky: HashSet<usize> = files
            .iter()
            .filter(|f| f.moved_keys().iter().any(|k| several.contains(&k.0)))
            .flat_map(|f| f.referrers.iter().map(|r| r.0))
            .collect();
        let mut groups: Vec<Group> = Vec::new();
        let mut group_of: HashMap<(u64, usize, bool, bool, Option<usize>), usize> = HashMap::new();
        for (i, f) in files.iter().enumerate() {
            let Placement::Relocated { raw_allowed, .. } = f.placement else { continue };
            let is_bin = f.is_bin();
            let same = (f.content, f.data.len(), raw_allowed, is_bin, picky.contains(&i).then_some(i));
            if let Some(&g) = group_of.get(&same) {
                if files[groups[g].files[0]].data == f.data {
                    groups[g].files.push(i);
                    continue;
                }
            }
            let growth = if is_bin {
                Some((self.plan.rewrite_growth(i, &keys, self.shaders), 0))
            } else {
                let (g, shrink) = self.plan.bank_growth(i, &moved_bank_ids);
                (g.occurrences > 0).then_some((g, shrink))
            };
            let mut size = f.size();
            if let Some((g, shrink)) = growth {
                size = size.grown_with_shrink(g, shrink);
            }
            group_of.insert(same, groups.len());
            groups.push(Group { files: vec![i], raw_allowed, size, growth });
        }
        groups
    }

    /// Give every relocated file a slot.
    fn place_relocated(&mut self) -> Result<std::result::Result<(), AssignFailure>> {
        let mut groups = self.groups();
        if groups.is_empty() {
            return Ok(Ok(()));
        }
        // Each in the slot reserved for it, the others in those that are reserved for none.
        let try_pack = |groups: &[Group]| {
            let mut own: Vec<(u64, u64)> = Vec::new();
            let mut others: Vec<PackItem> = Vec::new();
            for (i, g) in groups.iter().enumerate() {
                let slot = self.own_slot(g.files[0]);
                let slot =
                    slot.filter(|s| (s.t == wad::TYPE_ZSTD || g.raw_allowed) && fit(&g.size, (*s).into()).is_ok());
                match slot.and_then(ContainerSlot::hash) {
                    Some(h) => own.push((i as u64, h)),
                    None => others.push(PackItem {
                        key: i as u64,
                        size: g.size,
                        prefer_raw: false,
                        raw_allowed: g.raw_allowed,
                        short_link: false,
                    }),
                }
            }
            let packed = pack(&others, &self.free, |s| s.hash().is_some_and(|h| !self.reserved.contains(&h)));
            (own, packed)
        };
        // The files left over and the level to measure them at, while each may still fit.
        let retry = |r: &PackResult, groups: &[Group]| -> Option<Vec<(usize, i32)>> {
            if r.fits() || r.unfitted.len() > TIGHT_FILES {
                return None;
            }
            let level = |g: usize| next_level(&groups[g].size, self.free.iter());
            r.unfitted.iter().map(|u| u.key as usize).map(|g| Some((g, level(g)?))).collect()
        };
        let (mut own, mut r) = try_pack(&groups);
        let mut again = retry(&r, &groups);
        while let Some(left) = again.as_ref().filter(|_| self.opts.tight) {
            let sizes: Vec<(usize, PayloadSize)> = left
                .par_iter()
                .map(|&(g, level)| {
                    let s = PayloadSize::measure_at(&self.plan.files[groups[g].files[0]].data, level);
                    (g, groups[g].growth.map_or(s, |(growth, shrink)| s.grown_with_shrink(growth, shrink)))
                })
                .collect();
            for (g, s) in sizes {
                groups[g].size = s;
            }
            (own, r) = try_pack(&groups);
            again = retry(&r, &groups);
        }
        if !r.fits() {
            let reason = |u: &Unfitted| {
                let files = &groups[u.key as usize].files;
                format!("{}: {}", with_twins(&self.plan.files[files[0]].label, files.len()), u.reason)
            };
            let reasons = r.unfitted.iter().map(reason).collect();
            return Ok(Err(AssignFailure { hosting_stage: again.is_some(), reasons }));
        }
        own.extend(r.assignments.iter().map(|a| (a.key, a.slot_hash)));
        let paths: HashMap<u64, &str> = self.free.iter().filter_map(|s| Some((s.hash()?, s.p.as_str()))).collect();
        let name = |files: &[usize], h: u64| (self.named_after(h, files[0]), self.suffix_of(files[0]));
        let named: Vec<(u64, String)> = own.iter().map(|&(g, h)| name(&groups[g as usize].files, h)).collect();
        let refs = self.opts.paths.get_all(&named)?;
        let slots: Vec<AssignedSlot> = own
            .into_iter()
            .zip(named)
            .map(|((g, slot_hash), named)| AssignedSlot {
                ref_path: refs[&named].clone(),
                slot_path: paths[&slot_hash].to_string(),
                slot_hash,
                files: std::mem::take(&mut groups[g as usize].files),
                hosted_bin: false,
            })
            .collect();
        self.taken.extend(slots.iter().map(|s| s.slot_hash));
        self.slots.extend(slots);
        Ok(Ok(()))
    }

    /// The final redirect tables (`hash a BIN may use -> synthesized path of its container slot`).
    /// Paths with several places (the same path in several WADs, with different content) are left out
    /// of the common one: each BIN that names one is the referrer of the copy it loads (`plan`), and
    /// is rewritten with that one's place.
    fn redirects(&self) -> Result<Redirects> {
        let files = &self.plan.files;
        // (file, where its keys lead)
        let mut jobs: Vec<(usize, RedirectJob)> = Vec::new();
        for s in &self.slots {
            let slot_hash = self.named_after(s.slot_hash, s.files[0]);
            jobs.extend(s.files.iter().map(|&i| {
                let keys = files[i].moved_keys().to_vec();
                (i, RedirectJob { keys, slot_hash, default_suffix: self.suffix_of(i) })
            }));
        }
        let split = ambiguous(jobs.iter().flat_map(|(_, j)| j.keys.iter().map(|k| (k.0, j.slot_hash))));
        let only = |j: &RedirectJob, in_split: bool| RedirectJob {
            keys: j.keys.iter().filter(|k| split.contains(&k.0) == in_split).cloned().collect(),
            ..j.clone()
        };
        let context = |e: anyhow::Error| {
            let labels: Vec<&str> = jobs.iter().take(10).map(|(i, _)| files[*i].label.as_str()).collect();
            e.context(format!("relocated files of this mod: {}", labels.join(", ")))
        };
        let shared: Vec<RedirectJob> = jobs.iter().map(|(_, j)| only(j, false)).collect();
        let common = SlotRedirects::build(&shared, self.opts.paths).map_err(context)?;
        let mut own_jobs: BTreeMap<usize, Vec<RedirectJob>> = BTreeMap::new();
        for (i, j) in &jobs {
            let job = only(j, true);
            if !job.keys.is_empty() {
                for r in &files[*i].referrers {
                    own_jobs.entry(r.0).or_default().push(job.clone());
                }
            }
        }
        let mut own: HashMap<usize, SlotRedirects> = HashMap::new();
        for (bin, jobs) in own_jobs {
            let mut table = common.clone();
            table.extend(&jobs).map_err(context)?;
            own.insert(bin, table);
        }
        Ok(Redirects { common, own })
    }

    /// Final bytes of every BIN of the plan, and the shaders they use. BINs of the startup WAD are
    /// written as they are: they are read before any container is mounted ([`is_boot_wad`]), so they
    /// never name a container path.
    fn rewrite_bins(&self, redirects: &Redirects) -> Result<(BinBytes, Vec<(String, String)>)> {
        let files = &self.plan.files;
        let (at_boot, others): (Vec<usize>, Vec<usize>) =
            (0..files.len()).filter(|&i| files[i].is_bin()).partition(|&i| is_boot_wad(&files[i].wad_rel));
        let rewritten: Vec<Result<(Vec<u8>, usize, Vec<(String, String)>)>> = others
            .par_iter()
            .map(|i| {
                let table = redirects.own.get(i).unwrap_or(&redirects.common);
                let (bytes, n) = table.rewrite(&files[*i].data)?;
                let (bytes, shaders, used) = rewrite_shader_object_paths(&bytes, self.shaders)?;
                Ok((bytes, n + shaders, used))
            })
            .collect();
        let as_is = |i: usize| (i, (files[i].data.to_vec(), 0));
        let mut out: BinBytes = at_boot.into_iter().map(as_is).collect();
        let mut shaders_used: Vec<(String, String)> = Vec::new();
        for (i, r) in others.into_iter().zip(rewritten) {
            match r {
                Ok((bytes, n, used)) => {
                    shaders_used.extend(used);
                    out.insert(i, (bytes, n));
                }
                Err(e) if files.iter().any(|t| t.referrers.iter().any(|r| r.0 == i)) => {
                    return Err(e.context(format!(
                        "UNHANDLED: cannot rewrite BIN {} that references relocated files",
                        files[i].label
                    )))
                }
                Err(_) => out.extend([as_is(i)]),
            }
        }
        Ok((out, unique(shaders_used)))
    }

    /// Every relocated file must really be named by a rewritten BIN (its slot hash appears in it,
    /// unless the paths are stand-ins).
    fn check_reached(&self, bins: &BinBytes) -> Result<()> {
        if self.opts.paths != RefPaths::Real {
            return Ok(());
        }
        let files = &self.plan.files;
        let placed = || self.slots.iter().flat_map(|s| s.files.iter().map(move |&t| (s, &files[t])));
        let referrers: BTreeSet<usize> = placed().flat_map(|(_, f)| f.referrers.iter().map(|r| r.0)).collect();
        let names: HashMap<usize, Vec<u64>> = referrers
            .into_par_iter()
            .filter_map(|j| {
                let (bytes, n) = bins.get(&j)?;
                (*n > 0).then(|| (j, bin_reference_hashes(bytes).0))
            })
            .collect();
        for (s, f) in placed() {
            let named = |j: usize| names.get(&j).is_some_and(|refs| refs.binary_search(&s.slot_hash).is_ok());
            if !f.referrers.iter().any(|r| named(r.0)) {
                bail!(
                    "UNHANDLED: {} was relocated to slot {:016x} ({}) but no rewritten BIN names it (internal consistency check)",
                    f.label,
                    s.slot_hash,
                    s.ref_path
                );
            }
        }
        Ok(())
    }

    /// BINs with a stock slot: in place, else hosted + stub.
    fn place_bins(
        &mut self,
        bytes: &BinBytes,
    ) -> Result<std::result::Result<HashMap<usize, BinPlacement>, AssignFailure>> {
        let files = &self.plan.files;
        let at_stock: Vec<(usize, TocEntry)> = files
            .iter()
            .enumerate()
            .filter_map(|(i, f)| match f.placement {
                Placement::AtStockSlot { entry } => Some((i, entry)),
                _ => None,
            })
            .collect();
        let fits: Vec<Result<Option<BinPlacement>>> =
            at_stock.par_iter().map(|(i, entry)| self.stay(*i, entry, &bytes[i].0)).collect();
        let mut bins: HashMap<usize, BinPlacement> = HashMap::new();
        let mut hosted: Vec<Hosted> = Vec::new();
        for ((i, entry), fit) in at_stock.into_iter().zip(fits) {
            if let Some(in_place) = fit? {
                bins.insert(i, in_place);
                continue;
            }
            match hosted.iter_mut().find(|g| bytes[&g[0].0].0 == bytes[&i].0) {
                Some(g) => g.push((i, entry)),
                None => hosted.push(vec![(i, entry)]),
            }
        }
        hosted.sort_by_key(|g| Reverse(bytes[&g[0].0].0.len()));
        // Each probe may recompress up to zstd level 22: all at once (memoized for `host`).
        hosted.par_iter().flatten().for_each(|(_, entry)| {
            stub_holds(entry, LINK_LEN);
        });
        for group in hosted {
            if let Err(failure) = self.host(&group, &bytes[&group[0].0].0)? {
                return Ok(Err(failure));
            }
            let slot = self.slots.len() - 1;
            bins.extend(group.iter().map(|(i, _)| (*i, BinPlacement::Hosted { slot })));
        }
        Ok(Ok(bins))
    }

    /// The placement of BIN `i`, whose final bytes are `bytes`, in its stock slot `entry` when it stays there.
    fn stay(&self, i: usize, entry: &TocEntry, bytes: &[u8]) -> Result<Option<BinPlacement>> {
        let f = &self.plan.files[i];
        let at_boot = is_boot_wad(&f.wad_rel);
        if let Some(given) = self.opts.given.filter(|_| !at_boot) {
            if given.slots.contains_key(&i) {
                return Ok(None);
            }
            if let Some(levels) = &given.levels {
                let stay = |&level: &i32| {
                    let stored = given.stored.get(i, bytes, entry, f.path.as_deref(), level)?;
                    Some(BinPlacement::InPlace { level, stored: Some(stored) })
                };
                return Ok(levels.get(&i).and_then(stay));
            }
        }
        match in_place_fit(bytes, entry, self.opts.tight) {
            Ok(level) => Ok(Some(BinPlacement::InPlace { level, stored: None })),
            Err(e) if at_boot => bail!(
                "UNHANDLED: {} does not fit its stock slot ({e}) and cannot be moved: the game reads {} at startup, before any container is mounted, so a stub there would point at nothing",
                f.label,
                wad_file_name(&f.wad_rel)
            ),
            Err(_) => Ok(None),
        }
    }

    /// Give the BINs `group`, whose final bytes are `bytes`, a container slot their stubs can link to.
    fn host(&mut self, group: &Hosted, bytes: &[u8]) -> Result<std::result::Result<(), AssignFailure>> {
        let label = &self.plan.files[group[0].0].label;
        // The usual stub, or the small one for the BINs whose slot has no room for it (then for all).
        let mut short = false;
        let mut takes_one = true;
        for (i, entry) in group.iter().filter(|(_, entry)| !stub_holds(entry, LINK_LEN)) {
            short = true;
            takes_one &= needs_short_link(entry, &self.plan.files[*i].data, "")?;
        }
        if !takes_one {
            let cap = group.iter().map(|(_, entry)| stub_capacity(entry)).min().unwrap_or(0);
            bail!("UNHANDLED: BIN {label} must be hosted but its stock slot cannot hold a PROP stub with a {LINK_LEN}-character link (capacity {cap})");
        }
        // A hosted PROP may use a raw slot like a relocated one.
        let raw_allowed = raw_slot_ok(bytes, Some(".bin"));
        let mut size = PayloadSize::measure(bytes);
        // Slots whose name makes a stub that does not fit.
        let mut refused: HashSet<u64> = HashSet::new();
        // First the slot reserved for them, then those that are reserved for none.
        let mut own: Option<u64> = group.iter().find_map(|(i, _)| self.own_slot(*i)).and_then(ContainerSlot::hash);
        loop {
            let open = |s: &ContainerSlot| {
                s.hash().is_some_and(|h| match own {
                    Some(own) => h == own,
                    None => !self.taken.contains(&h) && !refused.contains(&h) && !self.reserved.contains(&h),
                })
            };
            let item = PackItem { key: 0, size, prefer_raw: false, raw_allowed, short_link: short };
            let r = pack(std::slice::from_ref(&item), &self.free, open);
            let Some(a) = r.assignments.into_iter().next() else {
                if self.opts.tight {
                    if let Some(level) = next_level(&size, self.free.iter().filter(|s| open(s))) {
                        size = PayloadSize::measure_at(bytes, level);
                        continue;
                    }
                }
                if own.take().is_some() {
                    continue;
                }
                let why = r.unfitted.first().map(|u| u.reason.clone()).unwrap_or_default();
                return Ok(Err(AssignFailure {
                    hosting_stage: true,
                    reasons: vec![format!("{}: hosted BIN ({} B): {why}", with_twins(label, group.len()), bytes.len())],
                }));
            };
            let link = match short_link(a.slot_hash).filter(|_| short) {
                Some(link) => link,
                None => self.opts.paths.get(a.slot_hash, ".bin")?,
            };
            if !group.iter().all(|(i, entry)| stub_fits(entry, &stub_for(&link, entry, &self.plan.files[*i].data))) {
                refused.insert(a.slot_hash);
                own = None;
                continue;
            }
            self.taken.insert(a.slot_hash);
            self.slots.push(AssignedSlot {
                slot_path: a.slot_path,
                slot_hash: a.slot_hash,
                ref_path: link,
                files: group.iter().map(|(i, _)| *i).collect(),
                hosted_bin: true,
            });
            return Ok(Ok(()));
        }
    }
}
