//! What the installed result can load. A relocated file only reaches the game through a BIN that
//! names it: files no loadable BIN names are left out, and files a referrer that cannot follow the
//! move names are refused.

use super::super::fits::resize_in_place_deep;
use super::super::roles::load_condition;
use super::super::warnings::{
    inert_warning, named_only_by, not_loaded_warning, shared_slots_warning, unreferenced_warning,
};
use super::super::{shown, unique, FileKey, Placement, PlannedFile};
use super::search::Named;
use super::Planner;
use crate::files::norm_path;
use crate::formats::wad::{self, TocEntry};
use crate::game::index::texture_twin;
use crate::packing::fit::PayloadKind;
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use xxhash_rust::xxh3::xxh3_64;
use xxhash_rust::xxh64::xxh64;

/// A texture to write at the stock entry `entry`: its own one, or that of its `twin` (hash and path).
struct Rescue {
    t: usize,
    entry: TocEntry,
    twin: Option<(u64, String)>,
}

impl Planner<'_, '_> {
    /// Takes the files the game could not load out of the plan. `one_chunk`: the files that move only
    /// because their stock slot also holds another file of the mod. Returns, for the relocated files,
    /// what keeps loading the stock copy, and those among them that files which are no BINs load.
    pub(super) fn leave_out_unreachable(
        &mut self,
        mut named: Named,
        one_chunk: &HashSet<FileKey>,
    ) -> (HashMap<FileKey, Vec<String>>, HashSet<FileKey>) {
        let mut live = self.loadable(&named.by_stock);
        let not_written = self.rescue_fixed_textures(&mut live, &mut named, one_chunk);
        named.refusals.retain(|t, _| live[*t]);
        let files = &self.plan.files;
        let had_referrers: HashSet<FileKey> =
            files.iter().filter(|f| !f.referrers.is_empty()).map(|f| f.key()).collect();
        let kept_original = self.kept_original(&named, &live);
        let by_fixed: HashSet<FileKey> =
            named.fixed.keys().filter(|t| live[**t]).map(|&t| self.plan.files[t].key()).collect();
        let mut out: Vec<usize> = (0..live.len()).filter(|t| !live[*t] && !not_written.contains(t)).collect();
        for &t in &out {
            self.leave_out(t, &mut named, one_chunk);
        }
        out.extend(not_written);
        let mut refused: Vec<(usize, Vec<String>)> = named.refusals.into_iter().collect();
        refused.sort_unstable_by_key(|r| r.0);
        for (t, reasons) in refused {
            let f = &self.plan.files[t];
            let reason = format!("{}; {}", f.why(), shown(&unique(reasons), 3, "; "));
            self.plan.refuse(f.label.clone(), reason);
            out.push(t);
        }
        self.plan.remove(&out);
        self.refuse_unreachable(&had_referrers, &kept_original);
        self.plan.warnings.extend(inert_warning(&self.plan.inert));
        self.plan.warnings.extend(not_loaded_warning(&self.plan.not_loaded));
        self.plan.warnings.extend(unreferenced_warning(&self.plan.unreferenced));
        if self.env.allow_resize {
            self.keep_subchunked_textures();
        }
        self.drop_useless_bins();
        (kept_original, by_fixed)
    }

    /// Textures only files that are no BINs name (compiled Lua scripts, mapgeo, legacy particles). Those read
    /// the name as it is, so the texture cannot move: one that misses its stock slot is encoded again, smaller,
    /// to fit it (or the slot of its `.tex`/`.dds` twin, when the WAD has that one). Not when the user wants
    /// textures as they are ([`PlanEnv::lossless`](super::super::PlanEnv::lossless)): then they are left out.
    ///
    /// Paths the game stores in one chunk get one picture: the first by name that fits. Returns the files
    /// that are not written for one of these reasons, for the caller to take out of the plan.
    fn rescue_fixed_textures(
        &mut self,
        live: &mut [bool],
        named: &mut Named,
        one_chunk: &HashSet<FileKey>,
    ) -> Vec<usize> {
        let files = &self.plan.files;
        let fixed_only = |t: usize| {
            let f = &files[t];
            !live[t] && named.fixed.contains_key(&t) && !one_chunk.contains(&f.key()) && f.kind.is_texture()
        };
        let writable = |e: &TocEntry| matches!(e.typ, wad::TYPE_RAW | wad::TYPE_ZSTD);
        let chunk_of = |f: &PlannedFile| Some((norm_path(&f.wad_rel), f.stock_entry?.off));
        let written: HashMap<(String, u32), usize> = files
            .iter()
            .enumerate()
            .filter(|(_, f)| !f.is_relocated())
            .filter_map(|(j, f)| Some((chunk_of(f)?, j)))
            .collect();
        let by_key: HashMap<FileKey, usize> = files.iter().enumerate().map(|(j, f)| (f.key(), j)).collect();

        // Per chunk: the files that could go there, by name.
        let mut chunks: BTreeMap<(String, u32), Vec<Rescue>> = BTreeMap::new();
        // Files whose chunk another file of the mod has: `(file, the other one)`.
        let mut shared: Vec<(usize, usize)> = Vec::new();
        for t in (0..files.len()).filter(|&t| fixed_only(t)) {
            let f = &files[t];
            let wad_norm = norm_path(&f.wad_rel);
            let (entry, twin) = match f.stock_entry {
                Some(entry) => (entry, None),
                None => {
                    let Some(path) = f.path.as_deref().and_then(texture_twin) else { continue };
                    let hash = xxh64(path.as_bytes(), 0);
                    let Ok(toc) = self.env.index.toc(&f.wad_rel) else { continue };
                    let Some(&entry) = toc.get(hash) else { continue };
                    // The twin moves: its place cannot be both files'.
                    let other = by_key.get(&(wad_norm.clone(), hash));
                    if other.is_some_and(|&j| files[j].is_relocated() && !fixed_only(j)) {
                        continue;
                    }
                    (entry, Some((hash, path)))
                }
            };
            let chunk = (wad_norm, entry.off);
            if let Some(&j) = written.get(&chunk) {
                shared.push((t, j));
            } else if writable(&entry) {
                chunks.entry(chunk).or_default().push(Rescue { t, entry, twin });
            }
        }
        self.plan.quality_matters |= !chunks.is_empty();
        let mut as_they_are: Vec<usize> = Vec::new();
        if self.env.lossless {
            as_they_are = std::mem::take(&mut chunks).into_values().flatten().map(|r| r.t).collect();
        }
        let chunks: Vec<Vec<Rescue>> = chunks
            .into_values()
            .map(|mut c| {
                c.sort_by(|a, b| files[a.t].label.cmp(&files[b.t].label));
                c
            })
            .collect();
        let fitted: Vec<Option<(usize, Vec<u8>, i32)>> = chunks
            .par_iter()
            .map(|c| {
                c.iter().enumerate().find_map(|(k, r)| {
                    let f = &files[r.t];
                    let (bytes, level) = resize_in_place_deep(self.env.index, &f.wad_rel, &r.entry, &f.data)?;
                    Some((k, bytes, level))
                })
            })
            .collect();

        let mut rescued = 0usize;
        for (mut chunk, fit) in chunks.into_iter().zip(fitted) {
            let Some((k, bytes, level)) = fit else { continue };
            let Rescue { t, entry, twin } = chunk.remove(k);
            shared.extend(chunk.iter().map(|r| (r.t, t)));
            let f = &mut self.plan.files[t];
            if let Some((hash, path)) = twin {
                f.aliases = self.env.index.chunk_aliases(&f.wad_rel, &entry).unwrap_or_default();
                f.path_hash = hash;
                f.path = Some(path);
                f.stock_entry = Some(entry);
            }
            f.kind = PayloadKind::detect(&bytes);
            f.content = xxh3_64(&bytes);
            f.data = Cow::Owned(bytes);
            f.placement = Placement::InPlace { entry, level };
            live[t] = true;
            named.fixed.remove(&t);
            named.refusals.remove(&t);
            rescued += 1;
        }
        if rescued > 0 {
            self.plan.warnings.push(format!(
                "{rescued} texture(s) referenced only by non-BIN files (such as compiled Lua scripts) were re-encoded to fit their stock slot in place"
            ));
        }

        for &t in &as_they_are {
            let why = "it does not fit its place in the game at full quality, and the settings allow no other";
            self.plan.kept_stock.push((self.plan.files[t].label.clone(), why.to_string()));
        }
        if !as_they_are.is_empty() {
            self.plan.warnings.push(format!(
                "{} texture(s) only fit their stock slot at a lower quality, which the settings do not allow: the game keeps the original",
                as_they_are.len()
            ));
        }
        let mut conflicts: HashSet<usize> = HashSet::new();
        for &(t, by) in &shared {
            let own_bytes = |j: usize| self.plan.files[j].input.map(|i| self.inputs[i].data);
            if own_bytes(t) == own_bytes(by) {
                continue; // Written once for both.
            }
            conflicts.insert(by);
            let kept = &self.plan.files[by].label;
            let why = format!("the game stores it together with {kept}, which is shown in its place");
            self.plan.kept_stock.push((self.plan.files[t].label.clone(), why));
        }
        if !conflicts.is_empty() {
            self.plan.warnings.push(shared_slots_warning(conflicts.len()));
        }
        shared.into_iter().map(|(t, _)| t).chain(as_they_are).collect()
    }

    /// Which files of the plan the installed game can load (by index): every file written at its own
    /// stock slot, every stock BIN, and each relocated file named (derived names included) by another
    /// part of the mod, by a stock BIN that loads the owner's copy (`by_stock`) or by a BIN of the mod
    /// that can itself be loaded. A relocated BIN of the mod whose path a WAD of its own (or one of
    /// every game) ships counts as loaded: the game opens some BINs by their own name (skins, maps),
    /// so what they name is not known to be dead.
    fn loadable(&self, by_stock: &HashSet<usize>) -> Vec<bool> {
        let (env, files) = (self.env, &self.plan.files);
        let mut by_name: HashMap<u64, Vec<usize>> = HashMap::new();
        let mut live = vec![true; files.len()];
        let mut loaders: Vec<usize> = Vec::new();
        for (t, f) in files.iter().enumerate() {
            if f.is_relocated() && f.input.is_some() {
                let keys = self.keys_of(f);
                live[t] = by_stock.contains(&t)
                    || keys.iter().any(|k| env.external_refs.contains(k))
                    || f.referrers.iter().any(|r| files[r.0].input.is_none());
                if f.is_bin() && !live[t] {
                    let own = load_condition(env.index, &f.wad_rel);
                    let by_itself = keys.iter().flat_map(|&k| env.owners(k)).any(|holder| {
                        let c = load_condition(env.index, holder);
                        c.is_none() || c == own
                    });
                    if by_itself {
                        loaders.push(t);
                    }
                }
                for k in keys {
                    by_name.entry(k).or_default().push(t);
                }
            }
            if live[t] {
                loaders.push(t);
            }
        }
        let mut seen: HashSet<usize> = loaders.iter().copied().collect();
        while let Some(j) = loaders.pop() {
            for k in files[j].input.and_then(|i| self.bin_names.get(&i)).into_iter().flatten() {
                for &t in by_name.get(k).into_iter().flatten().filter(|&&t| t != j) {
                    live[t] = true;
                    if seen.insert(t) {
                        loaders.push(t);
                    }
                }
            }
        }
        live
    }

    /// What keeps loading the stock copy of each file, which a relocation leaves in place: the BINs
    /// that do not follow, and for a file that is installed the non-BIN files that name it. The same
    /// outcome as leaving the file out, for them only: a warning, not a refusal. Silent when no
    /// installed WAD has the original (nothing changes for them either way).
    fn kept_original(&self, named: &Named, live: &[bool]) -> HashMap<FileKey, Vec<String>> {
        let mut out: HashMap<FileKey, Vec<String>> = HashMap::new();
        let fixed = named.fixed.iter().filter(|(t, _)| live[**t]);
        for (&t, labels) in named.kept_bins.iter().chain(fixed) {
            let f = &self.plan.files[t];
            if self.env.installed(&self.keys_of(f)) {
                out.entry(f.key()).or_default().extend(unique(labels.clone()));
            }
        }
        out
    }

    fn searched(&self) -> String {
        format!(
            "searched every BIN of the {} WADs of the played game modes, and the mod's own BINs",
            self.env.searched.len()
        )
    }

    /// Report file `t`, which cannot stay in its own slot and nothing the game loads names.
    fn leave_out(&mut self, t: usize, named: &mut Named, one_chunk: &HashSet<FileKey>) {
        let f = &self.plan.files[t];
        let (label, why) = (f.label.clone(), f.why());
        // Not a file that had to be left out for its size.
        if one_chunk.contains(&f.key()) {
            let reason = format!("{why}, and no BIN that can be rewritten names it ({})", self.searched());
            self.plan.refuse(label, reason);
            return;
        }
        // Stock BINs that name it without loading this WAD's copy: in every game (their own WADs
        // ship the path), or in the games this WAD is not part of (they stay on the stock copy).
        let kept = unique(named.kept_bins.remove(&t).unwrap_or_default());
        let own: Vec<String> = named.own_loaders.remove(&t).unwrap_or_default().into_iter().collect();
        if !kept.is_empty() || !own.is_empty() {
            let mut by = Vec::new();
            if !own.is_empty() {
                by.push(format!("{}, which load(s) the copy of its own WAD", shown(&own, 3, ", ")));
            }
            if !kept.is_empty() {
                by.push(shown(&kept, 3, ", "));
            }
            let why = format!("{why}, and named only by {}", by.join("; "));
            // The game keeps showing the original of a file this WAD has; one it does not have
            // was never loaded from it.
            if f.stock_entry.is_some() {
                self.plan.unreferenced.push((label, why));
            } else {
                self.plan.not_loaded.push((label, why));
            }
            return;
        }
        let why = match named.fixed.remove(&t) {
            Some(fixed) => format!("{why}; {}", named_only_by(&unique(fixed))),
            None => why.to_string(),
        };
        let keys = self.keys_of(f);
        self.skip(label, why, &keys);
    }

    /// Relocated files no BIN names (any more) are unplaceable; removing one may orphan a file it was
    /// the only referrer of: repeat until stable.
    fn refuse_unreachable(&mut self, had_referrers: &HashSet<FileKey>, kept_original: &HashMap<FileKey, Vec<String>>) {
        loop {
            let mut unreachable = self.plan.relocated();
            unreachable.retain(|&t| self.plan.files[t].referrers.is_empty());
            if unreachable.is_empty() {
                return;
            }
            for &t in &unreachable {
                let f = &self.plan.files[t];
                let (key, why) = (f.key(), f.why());
                let reason = if had_referrers.contains(&key) {
                    format!("{why}, and every BIN that references it is itself unplaceable")
                } else if let Some(kept) = kept_original.get(&key) {
                    format!(
                        "{why}, and the only BINs that name it cannot follow a move: {}: nothing in the game could load it from another path",
                        kept[..kept.len().min(3)].join("; ")
                    )
                } else {
                    format!(
                        "{why}, and no BIN that can be rewritten names it ({}), though something names it \
                         (a derived name such as a 2x_ variant or a bank sibling, another part of the mod, or a file only a rewrite could follow): \
                         nothing in the game could load it from another path",
                        self.searched()
                    )
                };
                self.plan.refuse(f.label.clone(), reason);
            }
            self.plan.remove(&unreachable);
        }
    }

    /// Resize fallback: when only textures whose stock slots are subchunked (type 4) are left to
    /// relocate, they keep their default look rather than cost a container mount.
    fn keep_subchunked_textures(&mut self) {
        let left = self.plan.relocated();
        let subchunked = |&t: &usize| {
            let f = &self.plan.files[t];
            f.kind.is_texture() && f.stock_entry.is_some_and(|e| e.typ == wad::TYPE_ZSTD_MULTI)
        };
        if left.is_empty() || !left.iter().all(subchunked) {
            return;
        }
        for &t in &left {
            self.plan.kept_stock.push((
                self.plan.files[t].label.clone(),
                "its place in the game cannot be written, so the game keeps the original".to_string(),
            ));
        }
        self.plan
            .warnings
            .push(format!("{} texture(s) live in subchunked stock slots and kept their default look", left.len()));
        self.plan.remove(&left);
    }

    /// Stock BINs that ended up referencing nothing relocated are not written.
    pub(super) fn drop_useless_bins(&mut self) {
        loop {
            let files = &self.plan.files;
            let referrers: HashSet<usize> = files.iter().flat_map(|f| &f.referrers).map(|r| r.0).collect();
            let useless: Vec<usize> = (0..files.len())
                .filter(|&j| {
                    files[j].is_bin() && files[j].input.is_none() && !files[j].edited && !referrers.contains(&j)
                })
                .collect();
            if useless.is_empty() {
                return;
            }
            self.plan.remove(&useless);
        }
    }

    /// Drop stock banks that no longer reference any relocated bank's ID, and any stock BINs that
    /// were only kept for them (repeating until stable).
    pub(super) fn drop_useless_stock_banks_and_bins(&mut self) {
        loop {
            self.drop_useless_bins();
            let moved_ids = self.plan.moved_bank_ids();
            let useless: Vec<usize> = self
                .plan
                .files
                .iter()
                .enumerate()
                .filter(|(_, f)| f.kind == PayloadKind::Bank && f.input.is_none() && !f.edited)
                .filter(|(_, f)| {
                    let own = super::super::banks::bank_id(&f.data);
                    !crate::formats::propbin::bnk_referenced_bank_ids(&f.data)
                        .into_iter()
                        .any(|id| Some(id) != own && moved_ids.contains(&id))
                })
                .map(|(i, _)| i)
                .collect();
            if useless.is_empty() {
                return;
            }
            self.plan.remove(&useless);
        }
    }
}
