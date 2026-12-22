//! Mod files the game reads at startup.
//!
//! The game opens the startup WAD ([`is_boot_wad`]) alone, reads some of its BINs (the font
//! configuration), and never reads them again from the WADs it mounts afterwards: a font
//! configuration changed in the UI WAD only is not used. So nothing a startup BIN
//! names can follow a move into a container, which is not mounted yet at that time. Instead:
//!
//! - a mod file goes over every copy of its path that the startup WAD shares with WADs of every
//!   game, whichever of them the mod names;
//! - a file too large for its own slot goes to the slot of another file the mod replaces in the
//!   startup WAD (a font mod often ships the same font under many names), and the startup BINs that
//!   name it are rewritten, in place, to name that one. When a slot is given to other content, the
//!   file that was there must have another place too, and nothing but those BINs may name it.

use super::fits::in_place_fit;
use super::referrers::{fixed_short, probe_references, referenced_string};
use super::roles::load_condition;
use super::warnings::kept_original_warning;
use super::{label_of, OverrideInput, OverridePlan, Placement, PlanEnv, PlannedFile};
use crate::files::norm_path;
use crate::formats::propbin::PropBin;
use crate::formats::wad::{self, TocEntry};
use crate::game::index::StockBinRef;
use crate::game::livecheck::is_boot_wad;
use crate::packing::fit::{PayloadKind, TIGHT_LEVEL};
use crate::packing::pack::engine_probed;
use anyhow::Result;
use rayon::prelude::*;
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Choices of slots tried until every rewritten BIN fits its own slot.
const MAX_TRIES: usize = 24;
/// Choices of slots looked at.
const MAX_CHOICES: usize = 2000;

/// One path of the startup WAD the mod replaces.
struct BootFile {
    hash: u64,
    path: Option<String>,
    /// The mod's file for it (index of the input), and its content.
    input: usize,
    content: u64,
    /// The path in every WAD that has it: `(WAD, entry, index in the plan)`.
    copies: Vec<(String, TocEntry, Option<usize>)>,
    /// zstd level it fits its own slot at; `None`: too large for it.
    level: Option<i32>,
}

/// A startup BIN that can be rewritten in every WAD that has it.
struct BootBin {
    copies: Vec<(String, TocEntry)>,
    data: Vec<u8>,
    /// Paths of the mod's files it names.
    names: Vec<u64>,
}

/// The copies of `hash` in the WADs of every game, when the startup WAD has one and all are stored
/// alike (one set of bytes fits them all) in chunks of their own.
fn copies_of(env: &PlanEnv, hash: u64) -> Option<Vec<(String, TocEntry)>> {
    let mut out: Vec<(String, TocEntry)> = Vec::new();
    for w in env.owners(hash) {
        if load_condition(env.index, w).is_some()
            || !(is_boot_wad(w) || env.searched.iter().any(|s| norm_path(s) == norm_path(w)))
        {
            continue;
        }
        let e = env.index.toc(w).ok()?.get(hash).copied()?;
        if env.index.chunk_aliases(w, &e).ok()?.len() > 1 {
            return None;
        }
        out.push((w.to_string(), e));
    }
    let first = out.iter().find(|(w, _)| is_boot_wad(w))?.1;
    let slot = |e: &TocEntry| (e.typ, e.usz, e.csz, e.checksum);
    out.iter().all(|(_, e)| slot(e) == slot(&first)).then_some(out)
}

/// Every way to give each of `slots.len()` contents a slot of its own (`slots[c]`: those it fits).
fn choices(slots: &[Vec<usize>]) -> Vec<Vec<usize>> {
    fn go(slots: &[Vec<usize>], picked: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if picked.len() == slots.len() {
            out.push(picked.clone());
            return;
        }
        for &s in &slots[picked.len()] {
            if out.len() >= MAX_CHOICES {
                return;
            }
            if !picked.contains(&s) {
                picked.push(s);
                go(slots, picked, out);
                picked.pop();
            }
        }
    }
    let mut out = Vec::new();
    go(slots, &mut Vec::new(), &mut out);
    out
}

/// The mod's files for paths of the startup WAD. `content[i]` is the hash of input `i`.
fn boot_files(p: &OverridePlan, env: &PlanEnv, content: &[u64]) -> Vec<BootFile> {
    // Per path: the plan's files for it, with their inputs.
    let mut by_hash: BTreeMap<u64, Vec<(usize, usize)>> = BTreeMap::new();
    for (j, f) in p.files.iter().enumerate() {
        let every_game = |_: &usize| load_condition(env.index, &f.wad_rel).is_none();
        if let Some(i) = f.input.filter(|_| f.stock_entry.is_some() && !f.is_bin()).filter(every_game) {
            by_hash.entry(f.path_hash).or_default().push((j, i));
        }
    }
    let mut files: Vec<BootFile> = Vec::new();
    for (hash, planned) in by_hash {
        let Some(copies) = copies_of(env, hash) else { continue };
        let input = planned[0].1;
        if planned.iter().any(|&(_, i)| content[i] != content[input]) {
            continue; // the mod has another file for each WAD
        }
        let js: Vec<usize> = planned.into_iter().map(|(j, _)| j).collect();
        let at = |w: &str| js.iter().copied().find(|&j| norm_path(&p.files[j].wad_rel) == norm_path(w));
        let copies: Vec<_> = copies
            .into_iter()
            .map(|(w, e)| {
                let j = at(&w);
                (w, e, j)
            })
            .collect();
        if js.iter().any(|j| !copies.iter().any(|c| c.2 == Some(*j))) {
            continue;
        }
        files.push(BootFile {
            hash,
            path: js.iter().find_map(|&j| p.files[j].path.clone()),
            input,
            content: content[input],
            copies,
            level: js.iter().find_map(|&j| match p.files[j].placement {
                Placement::InPlace { level, .. } => Some(level),
                _ => None,
            }),
        });
    }
    files
}

/// Place the mod's startup files (see the module docs). `content[i]` is the hash of input `i`.
/// Files it finds no place for stay as they are.
pub(super) fn place_boot_files<'a>(
    p: &mut OverridePlan<'a>,
    env: &PlanEnv,
    inputs: &[OverrideInput<'a>],
    content: &[u64],
) -> Result<()> {
    let files = boot_files(p, env, content);
    let shared = if files.iter().any(|f| f.level.is_none()) { share_slots(p, env, inputs, &files)? } else { None };
    let SharedSlots { mut hosts, gone, bins } = shared.unwrap_or_default();
    for (b, data) in bins {
        for (w, e) in &b.copies {
            let bin = PlannedFile::stock_bin(w, *e, data.clone(), vec![e.path_hash]);
            p.files.push(PlannedFile { edited: true, ..bin });
        }
    }
    // The slot of every other file that fits its own.
    for (s, f) in files.iter().enumerate() {
        if let Some(level) = f.level.filter(|_| !hosts.iter().any(|h| h.slot == s) && !gone.contains(&s)) {
            hosts.push(Host { slot: s, file: s, level });
        }
    }
    for Host { slot, file, level } in hosts {
        let (to, from) = (&files[slot], &files[file]);
        for (w, e, j) in &to.copies {
            if slot == file && j.is_some() {
                continue; // planned already
            }
            let data = inputs[from.input].data;
            let f = PlannedFile {
                label: label_of(w, to.path.as_deref(), to.hash),
                wad_rel: w.clone(),
                path_hash: to.hash,
                path: to.path.clone(),
                data: match to.copies.iter().find_map(|k| k.2).filter(|_| slot == file) {
                    Some(k) => p.files[k].data.clone(), // maybe its lossless shrink
                    None => Cow::Borrowed(data),
                },
                content: from.content,
                input: Some(from.input),
                kind: PayloadKind::detect(data),
                placement: Placement::InPlace { entry: *e, level },
                referrers: Vec::new(),
                stock_entry: Some(*e),
                aliases: vec![to.hash],
                edited: false,
            };
            match j {
                Some(j) => p.files[*j] = f,
                None => p.files.push(f),
            }
        }
    }
    let drop: Vec<usize> = gone.iter().flat_map(|&s| files[s].copies.iter().filter_map(|c| c.2)).collect();
    p.remove(&drop);
    Ok(())
}

/// A slot of the startup WAD and what it will hold, both by index into the startup files.
struct Host {
    slot: usize,
    file: usize,
    /// zstd level the file fits the slot at.
    level: i32,
}

/// What [`share_slots`] decides.
#[derive(Default)]
struct SharedSlots {
    hosts: Vec<Host>,
    /// The files that have no slot of their own any more.
    gone: Vec<usize>,
    /// The BINs to write, with their new bytes.
    bins: Vec<(BootBin, Vec<u8>)>,
}

/// What names the mod's startup files.
struct StartupNames {
    /// The startup BINs that can be rewritten in every WAD that has them.
    bins: BTreeMap<u64, BootBin>,
    /// Paths those BINs name.
    at_start: HashSet<u64>,
    /// Paths another BIN names.
    elsewhere: HashSet<u64>,
    /// Paths something names in a way that follows no rewrite (a file that is not a BIN, another
    /// BIN, a derived name).
    fixed_names: HashSet<u64>,
    /// The files that are not BINs among them.
    fixed: Vec<StockBinRef>,
}

impl StartupNames {
    fn find(p: &OverridePlan, env: &PlanEnv, files: &[BootFile]) -> Result<StartupNames> {
        let keys: HashSet<u64> = files.iter().map(|f| f.hash).collect();
        let mut wads: BTreeSet<&str> = env.searched.iter().map(String::as_str).collect();
        wads.extend(files.iter().flat_map(|f| &f.copies).map(|c| c.0.as_str()));
        let wads: Vec<&str> = wads.into_iter().collect();
        let named = env.index.bins_referencing(&wads, &keys)?;
        let fixed = env.index.files_naming(&wads, &keys)?;

        let has = |copies: &[(String, TocEntry)], wad: &str| copies.iter().any(|(w, _)| norm_path(w) == norm_path(wad));
        let mut bins: BTreeMap<u64, BootBin> = BTreeMap::new();
        for c in &named {
            if !is_boot_wad(&c.wad_rel) || c.toc_entry.typ != wad::TYPE_ZSTD || c.exact.is_empty() {
                continue;
            }
            let Some(copies) = copies_of(env, c.bin_path_hash) else { continue };
            if p.files.iter().any(|f| f.path_hash == c.bin_path_hash && has(&copies, &f.wad_rel)) {
                continue; // the mod has its own
            }
            let data = env.index.read_entry(&c.wad_rel, &c.toc_entry)?;
            if probe_references(&data, &c.exact).is_ok_and(|pr| pr.left.is_empty()) {
                bins.insert(c.bin_path_hash, BootBin { copies, data, names: c.exact.clone() });
            }
        }
        let mut elsewhere: HashSet<u64> = HashSet::new();
        let mut fixed_names: HashSet<u64> = fixed.iter().flat_map(|c| &c.matched).copied().collect();
        for c in &named {
            if bins.get(&c.bin_path_hash).is_some_and(|b| has(&b.copies, &c.wad_rel)) {
                fixed_names.extend(c.matched.iter().filter(|k| !c.exact.contains(k)));
            } else {
                elsewhere.extend(&c.exact);
                fixed_names.extend(&c.matched);
            }
        }
        let at_start = bins.values().flat_map(|b| &b.names).copied().collect();
        Ok(StartupNames { bins, at_start, elsewhere, fixed_names, fixed })
    }

    /// Can `f` leave its slot, which it does not fit?
    fn moves(&self, f: &BootFile) -> bool {
        f.level.is_none() && self.at_start.contains(&f.hash) && !self.elsewhere.contains(&f.hash)
    }

    /// Can the slot of `f`, called `name`, hold another file?
    fn can_host(&self, f: &BootFile, name: &str) -> bool {
        !self.fixed_names.contains(&f.hash)
            && !self.elsewhere.contains(&f.hash)
            && engine_probed(name).is_none()
            // Its own file must have another place: it moves too, or is never named.
            && (f.level.is_some() || self.moves(f))
    }

    /// The path of `f`, as given or as a startup BIN writes it.
    fn name_of(&self, f: &BootFile) -> Option<String> {
        f.path.clone().or_else(|| self.bins.values().find_map(|b| referenced_string(&b.data, f.hash)))
    }

    /// The bytes of every startup BIN that names one of `to`'s keys, naming its new path instead.
    /// `None`: one of them outgrows its slot.
    fn rewritten(&self, to: &HashMap<u64, String>) -> Result<Option<Vec<(u64, Vec<u8>)>>> {
        let mut out: Vec<(u64, Vec<u8>)> = Vec::new();
        for (hash, bin) in self.bins.iter().filter(|(_, b)| b.names.iter().any(|k| to.contains_key(k))) {
            let mut pb = PropBin::parse(&bin.data)?;
            pb.rewrite_paths(to)?;
            let data = pb.to_bytes();
            if in_place_fit(&data, &bin.copies[0].1, true).is_err() {
                return Ok(None);
            }
            out.push((*hash, data));
        }
        Ok(Some(out))
    }

    /// The warning about files that are not BINs and name one of `gone`: they cannot follow and keep
    /// the original.
    fn kept_warning(&self, env: &PlanEnv, gone: &[&BootFile]) -> Option<String> {
        let mut kept: Vec<(String, Vec<String>)> = Vec::new();
        for f in gone {
            let by = self.fixed.iter().filter(|c| c.exact.contains(&f.hash));
            let by: Vec<String> = by.map(|c| fixed_short(env, c, &[f.hash])).collect();
            if !by.is_empty() {
                kept.push((label_of(&f.copies[0].0, f.path.as_deref(), f.hash), by));
            }
        }
        kept_original_warning(&kept)
    }
}

/// Slots of `files` for those too large for their own, and the startup BINs rewritten for it.
/// `None`: nothing to do, or no choice works.
fn share_slots(
    p: &mut OverridePlan,
    env: &PlanEnv,
    inputs: &[OverrideInput],
    files: &[BootFile],
) -> Result<Option<SharedSlots>> {
    let mut names = StartupNames::find(p, env, files)?;
    // One file per content that needs a slot, the most used first.
    let mut needing: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for (s, f) in files.iter().enumerate().filter(|(_, f)| names.moves(f)) {
        needing.entry(f.content).or_default().push(s);
    }
    if needing.is_empty() {
        return Ok(None);
    }
    let mut needing: Vec<Vec<usize>> = needing.into_values().collect();
    needing.sort_by_key(|g| (Reverse(g.len()), g[0]));
    let index_of = |content: u64| needing.iter().position(|g| files[g[0]].content == content);

    // The slots: files whose content gets a place anyway. Their name is what BINs will say.
    let slots: Vec<(usize, String)> = files
        .iter()
        .enumerate()
        .filter(|(_, f)| f.copies[0].1.typ == wad::TYPE_ZSTD && index_of(f.content).is_some())
        .filter_map(|(s, f)| names.name_of(f).map(|n| (s, n)))
        .collect();
    // The level each content of `needing` fits each slot at.
    let fits: Vec<Vec<Option<i32>>> = needing
        .par_iter()
        .map(|g| {
            let f = &files[g[0]];
            let level = |(s, name): &(usize, String)| {
                let slot = &files[*s];
                if slot.content == f.content {
                    return slot.level;
                }
                let free = names.can_host(slot, name);
                free.then(|| in_place_fit(inputs[f.input].data, &slot.copies[0].1, true).ok()).flatten()
            };
            slots.iter().map(level).collect()
        })
        .collect();
    let options: Vec<Vec<usize>> =
        fits.iter().map(|v| (0..slots.len()).filter(|&k| v[k].is_some()).collect()).collect();
    let mut picks = choices(&options);
    // Short names first: the BINs must not outgrow their slots.
    picks.sort_by_key(|pick| pick.iter().zip(&needing).map(|(&k, g)| slots[k].1.len() * g.len()).sum::<usize>());
    for pick in picks.into_iter().take(MAX_TRIES) {
        let mut to: HashMap<u64, String> = HashMap::new();
        let mut gone: Vec<usize> = Vec::new();
        for (s, f) in files.iter().enumerate() {
            let Some(c) = index_of(f.content) else { continue };
            let (host, name) = &slots[pick[c]];
            let taken = pick.iter().enumerate().any(|(d, &k)| d != c && slots[k].0 == s);
            if *host == s || !(names.moves(f) || taken) {
                continue;
            }
            to.insert(f.hash, name.clone());
            if !taken {
                gone.push(s);
            }
        }
        let Some(written) = names.rewritten(&to)? else { continue };
        p.warnings.extend(names.kept_warning(env, &gone.iter().map(|&s| &files[s]).collect::<Vec<_>>()));
        let hosts = pick.iter().enumerate().map(|(c, &k)| {
            let (slot, file) = (slots[k].0, needing[c][0]);
            // A content that keeps a slot of its own is planned there already.
            let file = if files[slot].content == files[file].content { slot } else { file };
            Host { slot, file, level: fits[c][k].unwrap_or(TIGHT_LEVEL) }
        });
        let hosts = hosts.collect();
        let bins = written.into_iter().filter_map(|(h, data)| Some((names.bins.remove(&h)?, data))).collect();
        return Ok(Some(SharedSlots { hosts, gone, bins }));
    }
    Ok(None)
}
