//! What names the files that move, in every file of the played game modes, and which BINs are
//! rewritten for it ([`referrer_role_in`]'s rule). A BIN that cannot stay in its slot moves too, and
//! what names it is searched in turn, until no new file moves.

use super::super::banks::bank_id;
use super::super::referrers::{fixed_short, probe_references, Probe};
use super::super::roles::{boot_keep, load_condition, own_copies, own_wads, referrer_role, referrer_role_in, RefRole};
use super::super::{label_of, FileKey, PlannedFile};
use super::Planner;
use crate::files::norm_path;
use crate::formats::propbin::bnk_referenced_bank_ids;
use crate::game::index::{fixed_spelling, format_label, scan_bin, StockBinRef};
use crate::game::livecheck::is_boot_wad;
use crate::packing::fit::PayloadKind;
use anyhow::Result;
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// What the search found, by index into the plan's files.
#[derive(Default)]
pub(super) struct Named {
    /// Files a stock BIN that loads the owner's copy names, derived names included, or that a BIN
    /// of the startup WAD names: never left out.
    pub(super) by_stock: HashSet<usize>,
    /// Stock BINs that name a file but load their own WADs' copy of it ([`RefRole::Ignore`]).
    pub(super) own_loaders: HashMap<usize, BTreeSet<String>>,
    /// Why relocating a file is impossible.
    pub(super) refusals: HashMap<usize, Vec<String>>,
    /// Non-BIN files that name a file where the owner's copy loads ([`fixed_short`] labels). They
    /// cannot be rewritten and never block anything: a file only they name is left out, a relocated
    /// file keeps its stock copy for them (warning).
    pub(super) fixed: HashMap<usize, Vec<String>>,
    /// BINs that load a relocated file in some games only ([`RefRole::Keep`]): left on the stock
    /// copy (warning).
    pub(super) kept_bins: HashMap<usize, Vec<String>>,
}

impl Named {
    pub(super) fn refuse(&mut self, t: usize, why: String) {
        self.refusals.entry(t).or_default().push(why);
    }
}

struct Search<'s, 'a, 'e> {
    p: &'s mut Planner<'a, 'e>,
    named: Named,
    /// The plan's files per WAD and path.
    by_key: HashMap<FileKey, usize>,
    /// Written stock chunk -> the plan file that writes it.
    writers: HashMap<(String, u32), usize>,
    /// Files whose names were searched.
    searched: HashSet<usize>,
    /// `(BIN, key)` whose references were counted.
    probed: HashSet<(usize, u64)>,
    /// The moving files each key names, in this round.
    owners: HashMap<u64, Vec<usize>>,
}

/// The bytes of a stock BIN, and why it cannot be rewritten, when it cannot.
type ToRewrite = (Vec<u8>, Option<String>);

/// Is `c` the plan's file `f` itself?
fn is_file(c: &StockBinRef, f: &PlannedFile) -> bool {
    f.path_hash == c.bin_path_hash && norm_path(&f.wad_rel) == norm_path(&c.wad_rel)
}

fn unchangeable(label: &str) -> String {
    format!("{label} names it in a form the BIN rewriter cannot change")
}

fn unparseable(label: &str, e: &anyhow::Error) -> String {
    format!("{label} names it but cannot be parsed to rewrite it ({e:#})")
}

impl Planner<'_, '_> {
    /// Fills in the referrers of every relocated file, adding the stock BINs among them to the plan.
    pub(super) fn find_referrers(&mut self) -> Result<Named> {
        let pending = self.plan.relocated();
        self.find_referrers_for(pending)
    }

    /// Fills in the referrers of the relocated files `initial`, adding any stock BINs naming them
    /// (and looping if a stock BIN itself relocates).
    pub(super) fn find_referrers_for(&mut self, mut pending: Vec<usize>) -> Result<Named> {
        let files = self.plan.files.iter().enumerate();
        let by_key = files.clone().map(|(j, f)| (f.key(), j)).collect();
        let writers = files
            .filter(|(_, f)| !f.is_relocated())
            .filter_map(|(j, f)| f.stock_entry.map(|e| ((norm_path(&f.wad_rel), e.off), j)))
            .collect();
        let mut search = Search {
            p: self,
            named: Named::default(),
            by_key,
            writers,
            searched: HashSet::new(),
            probed: HashSet::new(),
            owners: HashMap::new(),
        };
        while !pending.is_empty() {
            pending = search.round(&pending)?;
        }
        let mut named = search.named;
        for (t, why) in self.split_same_paths() {
            named.refuse(t, why);
        }
        Ok(named)
    }
}

impl Search<'_, '_, '_> {
    /// Search what names the files `moving`. Returns the BINs that move because of it.
    fn round(&mut self, moving: &[usize]) -> Result<Vec<usize>> {
        let env = self.p.env;
        self.owners.clear();
        let mut wads: BTreeSet<String> = env.searched.iter().cloned().collect();
        for &t in moving {
            let f = &self.p.plan.files[t];
            for k in self.p.keys_of(f) {
                self.owners.entry(k).or_default().push(t);
            }
            wads.extend(own_wads(env, &f.wad_rel));
            self.searched.insert(t);
        }
        let keys: HashSet<u64> = self.owners.keys().copied().collect();
        let wads: Vec<&str> = wads.iter().map(String::as_str).collect();
        let bins = env.index.bins_referencing(&wads, &keys)?;
        for c in env.index.files_naming(&wads, &keys)? {
            self.note_fixed(&c);
        }
        self.note_mod_fixed();
        let mut rewritten = self.pull_in(&bins)?;
        let files = self.p.plan.files.iter().enumerate();
        rewritten.extend(files.filter(|(_, f)| f.input.is_some() && f.is_bin()).map(|(j, _)| j));
        Ok(self.count_references(rewritten.into_iter().collect()))
    }

    /// Files that are not BINs cannot be rewritten: they keep loading the stock file.
    fn note_fixed(&mut self, c: &StockBinRef) {
        let env = self.p.env;
        let label = label_of(&c.wad_rel, None, c.bin_path_hash);
        for &t in c.exact.iter().flat_map(|k| &self.owners[k]) {
            let f = &self.p.plan.files[t];
            if is_file(c, f) {
                continue;
            }
            let keys = self.p.keys_of(f);
            if referrer_role(env, &f.wad_rel, &keys, &c.wad_rel, &label) != RefRole::Ignore {
                self.named.fixed.entry(t).or_default().push(fixed_short(env, c, &keys));
            }
        }
    }

    /// Same for non-BIN files shipped by the mod itself (such as modified `.luaobj` scripts).
    fn note_mod_fixed(&mut self) {
        for (j, f) in self.p.plan.files.iter().enumerate() {
            let Some(inp) = f.input else { continue };
            let Some(refs) = self.p.fixed_names.get(&inp) else { continue };
            let what = format_label(&f.data);
            for k in refs {
                let Some(targets) = self.owners.get(k) else { continue };
                for &t in targets {
                    if t == j {
                        continue;
                    }
                    let keys = self.p.keys_of(&self.p.plan.files[t]);
                    let desc = match fixed_spelling(&f.data, &keys) {
                        Some(name) => format!("{} ({what}, as {name})", f.label),
                        None => format!("{} ({what})", f.label),
                    };
                    self.named.fixed.entry(t).or_default().push(desc);
                }
            }
        }
    }

    /// What moving `t` means for the stock BIN `label` of `wad_rel`.
    fn role(&self, t: usize, keys: &[u64], wad_rel: &str, label: &str) -> RefRole {
        let owner = &self.p.plan.files[t].wad_rel;
        referrer_role_in(self.p.env, owner, keys, wad_rel, label, &|h, k| self.p.same_copy(t, h, k))
    }

    /// The moving files the stock BIN `c` must follow; the others it names are noted.
    fn followed_by(&mut self, c: &StockBinRef, label: &str) -> BTreeSet<usize> {
        let mut follows: BTreeSet<usize> = BTreeSet::new();
        for k in &c.matched {
            // A derived name (a `2x_` variant, a bank sibling) follows no rewrite.
            let exact = c.exact.contains(k);
            for &t in &self.owners[k] {
                let f = &self.p.plan.files[t];
                if is_file(c, f) {
                    continue;
                }
                match self.role(t, &self.p.keys_of(f), &c.wad_rel, label) {
                    RefRole::Rewrite => {
                        self.named.by_stock.insert(t);
                        if exact {
                            follows.insert(t);
                        }
                    }
                    RefRole::Keep(why) => {
                        if is_boot_wad(&c.wad_rel) {
                            self.named.by_stock.insert(t);
                        }
                        if exact || !self.named.by_stock.contains(&t) {
                            self.named.kept_bins.entry(t).or_default().push(why);
                        }
                    }
                    RefRole::Ignore => {
                        self.named.own_loaders.entry(t).or_default().insert(label.to_string());
                    }
                }
            }
        }
        follows
    }

    /// The plan's files for those of the stock BINs `bins` that must be rewritten: the mod's version of each,
    /// or the stock one, added here.
    fn pull_in(&mut self, bins: &[StockBinRef]) -> Result<BTreeSet<usize>> {
        let mut follow: Vec<(&StockBinRef, String, BTreeSet<usize>)> = Vec::new();
        for c in bins {
            let label = label_of(&c.wad_rel, None, c.bin_path_hash);
            let follows = self.followed_by(c, &label);
            if !follows.is_empty() {
                follow.push((c, label, follows));
            }
        }
        // Reading them takes most of the time: side by side.
        let this = &*self;
        let read: Vec<Option<Result<ToRewrite>>> = follow
            .par_iter()
            .map(|(c, label, _)| this.planned(c).is_none().then(|| this.read_to_rewrite(c, label)))
            .collect();
        let mut out = BTreeSet::new();
        for ((c, _, follows), read) in follow.into_iter().zip(read) {
            // One added just now may be stored with it.
            if let Some(j) = self.planned(c) {
                out.insert(j);
                continue;
            }
            let (bytes, why) = read.expect("read when the plan had no file for it")?;
            if let Some(why) = why {
                for t in follows {
                    self.named.refuse(t, why.clone());
                }
                continue;
            }
            let aliases = self.p.env.index.chunk_aliases(&c.wad_rel, &c.toc_entry)?;
            let bin = PlannedFile::stock_bin(&c.wad_rel, c.toc_entry, bytes, aliases);
            let j = self.p.plan.files.len();
            let wad = norm_path(&c.wad_rel);
            if !bin.is_relocated() {
                self.writers.insert((wad.clone(), c.toc_entry.off), j);
            }
            self.by_key.insert((wad, c.bin_path_hash), j);
            self.p.plan.files.push(bin);
            out.insert(j);
        }
        Ok(out)
    }

    /// The plan's file that is written for the stock BIN `c`, if there is one.
    fn planned(&self, c: &StockBinRef) -> Option<usize> {
        let wad = norm_path(&c.wad_rel);
        if let Some(&j) = self.by_key.get(&(wad.clone(), c.bin_path_hash)) {
            return Some(j);
        }
        // Its chunk is already written by the plan (an alias path): that write is the referrer.
        self.writers.get(&(wad, c.toc_entry.off)).copied().filter(|&j| self.p.plan.files[j].is_bin())
    }

    /// The stock BIN `c`, and why it cannot be rewritten, when it cannot.
    fn read_to_rewrite(&self, c: &StockBinRef, label: &str) -> Result<ToRewrite> {
        let bytes = self.p.env.index.read_entry(&c.wad_rel, &c.toc_entry)?;
        let why = match probe_references(&bytes, &c.exact) {
            Ok(probe) if probe.left.is_empty() && !probe.refs.is_empty() => None,
            Ok(_) => Some(unchangeable(label)),
            Err(e) => Some(unparseable(label, &e)),
        };
        Ok((bytes, why))
    }

    /// Count the references of `bins` to the moving files, by a trial rewrite. Returns those of
    /// `bins` that move themselves and were not searched yet.
    fn count_references(&mut self, bins: Vec<usize>) -> Vec<usize> {
        let keys: Vec<u64> = self.owners.keys().copied().collect();
        let probes: Vec<Result<Probe>> = bins
            .par_iter()
            .map(|&j| {
                let new: Vec<u64> = keys.iter().copied().filter(|k| !self.probed.contains(&(j, *k))).collect();
                probe_references(&self.p.plan.files[j].data, &new)
            })
            .collect();
        let mut moving: BTreeSet<usize> = BTreeSet::new();
        for (j, probe) in bins.into_iter().zip(probes) {
            self.probed.extend(keys.iter().map(|&k| (j, k)));
            let label = self.p.plan.files[j].label.clone();
            let probe = match probe {
                Ok(probe) => probe,
                Err(e) => {
                    // A BIN that cannot be parsed cannot be rewritten: what it names cannot move.
                    let named = scan_bin(&self.p.plan.files[j].data).exact;
                    let named = keys.iter().filter(|k| named.binary_search(k).is_ok());
                    self.refuse_all(j, named, &unparseable(&label, &e));
                    continue;
                }
            };
            self.refuse_all(j, probe.left.iter(), &unchangeable(&label));
            for (k, (strings, hashes)) in probe.refs {
                for t in self.owners[&k].clone().into_iter().filter(|&t| t != j) {
                    if !self.follows(j, t, k, &label) {
                        continue;
                    }
                    self.p.plan.files[t].add_referrer(j, strings, hashes);
                    if self.p.plan.files[j].is_relocated() && !self.searched.contains(&j) {
                        moving.insert(j);
                    }
                }
            }
        }
        moving.into_iter().collect()
    }

    /// The files `keys` name cannot move, because of BIN `j`.
    fn refuse_all<'k>(&mut self, j: usize, keys: impl Iterator<Item = &'k u64>, why: &str) {
        for k in keys {
            for &t in self.owners[k].iter().filter(|&&t| t != j) {
                self.named.refuse(t, why.to_string());
            }
        }
    }

    /// Whether BIN `j`, which names `t` by `key`, is rewritten with its new place. A move `j` would
    /// follow wrongly is refused.
    fn follows(&mut self, j: usize, t: usize, key: u64, label: &str) -> bool {
        let env = self.p.env;
        let files = &self.p.plan.files;
        let wad = &files[j].wad_rel;
        // A BIN of the startup WAD (the mod's own too) is read before any container is mounted: it
        // keeps naming the original (`slots` does not rewrite it).
        if is_boot_wad(wad) {
            self.named.kept_bins.entry(t).or_default().push(boot_keep(label));
            return false;
        }
        if files[j].input.is_some() {
            return true;
        }
        // A stock BIN rewritten for some file is rewritten for every relocated file it names: each
        // of those must be one it loads the owner's copy of.
        let keys = self.p.keys_of(&files[t]);
        let why = match self.role(t, &keys, wad, label) {
            RefRole::Rewrite => return true,
            RefRole::Keep(why) => {
                format!("{why}, but it is rewritten for other relocated files and would follow this one too")
            }
            RefRole::Ignore => {
                let own = own_copies(env, &keys, wad);
                // Its own copy gets the same content: this file's new place serves both.
                if !own.is_empty() && own.iter().all(|(h, k)| self.p.same_copy(t, h, *k)) {
                    return true;
                }
                // Its own copy moves too: it follows that one.
                let moved =
                    |c: &FileKey| self.by_key.get(&(norm_path(&c.0), c.1)).is_some_and(|&o| files[o].is_relocated());
                let here = load_condition(env.index, wad);
                let own_moves = |o: &PlannedFile| {
                    o.is_relocated()
                        && self.p.keys_of(o).contains(&key)
                        && load_condition(env.index, &o.wad_rel) == here
                };
                if own.iter().all(moved) && files.iter().any(own_moves) {
                    return false;
                }
                format!("{label} is rewritten for other relocated files but loads its own copy of this one, which a rewrite would replace")
            }
        };
        self.named.refuse(t, why);
        false
    }
}

impl Planner<'_, '_> {
    fn same_bytes(&self, files: &[usize]) -> bool {
        files.iter().all(|&t| self.plan.files[t].data == self.plan.files[files[0]].data)
    }

    /// Relocated files of one path in several WADs that the mod gives different content: a BIN's
    /// references can only point at one of them, the copy its WAD makes it load ([`referrer_role`]:
    /// its own WADs' copy first, else the one it must follow). Each such BIN stays a referrer of that
    /// copy only (the slot assignment then rewrites it with that copy's place). Returns the files no
    /// such choice exists for, with the reason.
    fn split_same_paths(&mut self) -> Vec<(usize, String)> {
        let mut by_name: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
        for t in self.plan.relocated() {
            for k in self.keys_of(&self.plan.files[t]) {
                by_name.entry(k).or_default().push(t);
            }
        }
        let mut out: Vec<(usize, String)> = Vec::new();
        let mut done: HashSet<Vec<usize>> = HashSet::new();
        for group in by_name.into_values() {
            if self.same_bytes(&group) || !done.insert(group.clone()) {
                continue;
            }
            out.extend(self.ambiguous_banks(&group));
            let referrers = |t: usize| self.plan.files[t].referrers.iter().map(|r| r.0);
            let bins: BTreeSet<usize> = group.iter().flat_map(|&t| referrers(t)).collect();
            for j in bins {
                let names = |t: &usize| self.plan.files[*t].referrers.iter().any(|r| r.0 == j);
                let named: Vec<usize> = group.iter().copied().filter(names).collect();
                if self.same_bytes(&named) {
                    continue;
                }
                let pick = self.loaded_by(j, &named);
                if !pick.is_empty() && self.same_bytes(&pick) {
                    for t in named.into_iter().filter(|t| !pick.contains(t)) {
                        self.plan.files[t].referrers.retain(|r| r.0 != j);
                    }
                    continue;
                }
                let labels: Vec<&str> = named.iter().map(|&t| self.plan.files[t].label.as_str()).collect();
                let why = format!(
                    "{} names this path, for which the mod has different files ({}): it cannot be told which one it loads",
                    self.plan.files[j].label,
                    labels.join(", ")
                );
                out.extend(named.iter().map(|&t| (t, why.clone())));
            }
        }
        out
    }

    /// Those of the files `named` (copies of one path) that BIN `j` loads.
    fn loaded_by(&self, j: usize, named: &[usize]) -> Vec<usize> {
        let (index, files) = (self.env.index, &self.plan.files);
        let bin = &files[j];
        let here = load_condition(index, &bin.wad_rel);
        let own = named.iter().copied().filter(|&t| load_condition(index, &files[t].wad_rel) == here);
        let own: Vec<usize> = own.collect();
        if !own.is_empty() {
            return own;
        }
        let must_follow = |t: &usize| {
            let f = &files[*t];
            referrer_role(self.env, &f.wad_rel, &self.keys_of(f), &bin.wad_rel, &bin.label) == RefRole::Rewrite
        };
        named.iter().copied().filter(must_follow).collect()
    }

    /// Banks of one path with different content that another bank of the mod loads by ID: both would
    /// have the same old ID and different new ones.
    fn ambiguous_banks(&self, group: &[usize]) -> Vec<(usize, String)> {
        let files = &self.plan.files;
        let ids: HashSet<u32> = group.iter().filter_map(|&t| bank_id(&files[t].data)).collect();
        if ids.is_empty() {
            return Vec::new();
        }
        let loads = |f: &PlannedFile| {
            f.kind == PayloadKind::Bank && bnk_referenced_bank_ids(&f.data).iter().any(|i| ids.contains(i))
        };
        let others = files.iter().enumerate().filter(|(j, f)| !group.contains(j) && loads(f));
        let by: Vec<&str> = others.map(|(_, f)| f.label.as_str()).collect();
        if by.is_empty() {
            return Vec::new();
        }
        let why = format!(
            "the mod has several Wwise banks with this ID and different content, and {} plays events from it by that ID: it cannot be told which one it loads",
            by.join(", ")
        );
        group.iter().map(|&t| (t, why.clone())).collect()
    }
}
