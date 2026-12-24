//! Deciding which files of a mod belong to a champion's skin (the rules are in the module docs of
//! [`super`]).

use super::analysis::{FileOrigin, SkinAnalysis, SkinFile, StockSlot};
use super::detect::{detect_skin_bins_with, skin_bin_path, DetectedSkinBin, MAX_PROBED_SKIN_ID};
use super::kind::classify_asset;
use super::refs::BinRefsInfo;
use super::with_path_locale;
use crate::files::norm_path;
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::formats::propbin::{is_prop_like, texture_path_variants};
use crate::formats::wad::{self, TocEntry, WadName};
use crate::game::index::{BinRefs, GameIndex, RefTable};
use crate::game::livecheck::client_locale;
use crate::packing::fit::{fit_slot, SlotDims};
use anyhow::{anyhow, bail, Result};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use xxhash_rust::xxh64::xxh64;

/// THE claim of a skin part: the entries of `loaded` the skins of `champion` take
/// ([`SkinAnalysis::part_entries`]), and which of them are not installed ([`SkinAnalysis::not_applied`]).
/// `locale` is corrected to an installed one.
pub fn skin_claim(
    loaded: &LoadedMod,
    champion: &str,
    locale: &str,
    index: &GameIndex,
) -> Result<(Vec<usize>, Vec<usize>)> {
    let an = analyze_skin(loaded, champion, &client_locale(index, locale), index)?;
    Ok((an.part_entries(), an.not_applied()))
}

/// Analyze the skins of `champion` in `loaded` (see the module docs). `locale` must be an installed locale
/// (canonical `ll_CC`).
pub fn analyze_skin(loaded: &LoadedMod, champion: &str, locale: &str, index: &GameIndex) -> Result<SkinAnalysis> {
    let cx = Context::new(loaded, champion, locale, index)?;
    let mut claim = cx.claim();
    let mut absent = cx.absent_skins_files(&claim);

    // Files nothing in the installed result loads.
    let kept = cx.kept_stock_bins(&claim);
    let mut twin_files = cx.redundant_twins(&claim, &kept);
    let unused_files = cx.unused_files(&claim, &kept, &twin_files);
    for &i in twin_files.iter().chain(&unused_files) {
        claim.taken[i] = false;
    }
    for i in cx.shadowed_copies(&claim) {
        claim.taken[i] = false;
        let e = &loaded.entries[i];
        // A copy in a WAD that has the path overrides that WAD's own file (left to the file-override
        // part); any other one is never loaded.
        if index.rel(&e.wad).and_then(|r| index.toc(r).ok()).is_some_and(|t| t.contains(e.path_hash)) {
            absent[i] = false;
        } else {
            twin_files.push(i);
        }
    }
    twin_files.sort_unstable();

    let mut absent_files = Vec::new();
    let (mut ignored_locale_entries, mut leftover_entries) = (Vec::new(), Vec::new());
    for i in 0..loaded.entries.len() {
        if claim.taken[i] || twin_files.binary_search(&i).is_ok() || unused_files.binary_search(&i).is_ok() {
            continue;
        }
        if absent[i] {
            absent_files.push(i);
        } else if matches!(cx.groups[i], Group::OtherLocale(_)) {
            ignored_locale_entries.push(i);
        } else {
            leftover_entries.push(i);
        }
    }
    let live = cx.live_stock_bins(&claim);
    let names = cx.names(&claim, &live);
    let unused_names = unused_files
        .iter()
        .map(|&i| {
            let e = &loaded.entries[i];
            format!("{}:{}", e.wad, names.get(&e.path_hash).cloned().unwrap_or_else(|| format!("{:016x}", e.path_hash)))
        })
        .collect();
    let files = cx.files(&claim, &names);
    Ok(SkinAnalysis {
        skins: cx.skins.iter().map(|b| (b.character.clone(), b.skin_id)).collect(),
        locale: locale.to_string(),
        files,
        bin_refs: claim.bin_refs,
        absent_skins: cx.absent_skins,
        absent_files,
        twin_files,
        unused_files,
        unused_names,
        ignored_locale_entries,
        leftover_entries,
        names,
        champion: cx.champion,
        champ_wad_rel: cx.champ_wad_rel,
        locale_wad_rel: cx.locale_wad_rel,
    })
}

/// Which WAD a mod entry is for, seen from the champion.
#[derive(Clone, PartialEq)]
enum Group {
    /// `<champ>.wad.client`.
    Champion,
    /// `<champ>.<locale>.wad.client` for the installed locale.
    Locale,
    /// The same for another locale (lowercase).
    OtherLocale(String),
    /// Another champion the mod has a skin for.
    OtherPart,
    /// Any other WAD.
    Foreign,
}

/// What the analysis starts from: the mod's files, sorted by WAD, beside the champion's stock WADs.
struct Context<'a> {
    loaded: &'a LoadedMod,
    index: &'a GameIndex,
    /// Lowercase name.
    champion: String,
    /// Installed locale, canonical and lowercase.
    locale: &'a str,
    loc_low: String,
    champ_wad_rel: String,
    champ_toc: Arc<wad::Toc>,
    locale_wad_rel: Option<String>,
    loc_toc: Option<Arc<wad::Toc>>,
    /// The mod's skin BINs of the champion the game has too: the main character's first, by skin id.
    skins: Vec<DetectedSkinBin>,
    /// Entry of each of those -> its stock slot.
    skin_slots: HashMap<usize, TocEntry>,
    /// Entries of its other skin BINs, which nothing loads: those of skins the game does not have, and
    /// second copies.
    absent: HashSet<usize>,
    /// How many skins the game does not have.
    absent_skins: usize,
    /// Per entry: the WAD it is for.
    groups: Vec<Group>,
    /// Per entry: the stock entry it overrides ([`SkinFile::own_slot`]).
    own: Vec<Option<StockSlot>>,
    /// Entries a BIN reference may claim, by path hash.
    by_hash: HashMap<u64, Vec<usize>>,
    /// References of the BINs of the champion's stock WAD, their targets, and the BINs themselves.
    stock_bins: &'a RefTable,
    stock_named: HashSet<u64>,
    stock_bin_set: HashSet<u64>,
}

/// The files the skin takes, growing with what they reference.
struct Claim {
    /// Per entry: taken.
    taken: Vec<bool>,
    /// References of every taken BIN, by entry.
    bin_refs: HashMap<usize, Arc<BinRefsInfo>>,
    /// Entries named through another locale ([`SkinFile::localized_refs`]).
    localized: HashMap<usize, Vec<(u64, String)>>,
}

impl<'a> Context<'a> {
    fn new(loaded: &'a LoadedMod, champion: &str, locale: &'a str, index: &'a GameIndex) -> Result<Context<'a>> {
        let champion = champion.to_ascii_lowercase();
        let detected = detect_skin_bins_with(loaded, Some(index));
        if !detected.iter().any(|b| b.champion == champion) {
            bail!("the mod has no skin BIN for champion '{champion}'");
        }
        let champ_wad_rel = index
            .rel(&format!("{champion}.wad.client"))
            .filter(|r| index.is_champion_wad(r))
            .map(str::to_string)
            .ok_or_else(|| anyhow!("{champion}.wad.client is not installed under DATA/FINAL/Champions"))?;
        let locale_wad_rel = index.rel(&format!("{champion}.{locale}.wad.client")).map(str::to_string);
        let champ_toc = index.toc(&champ_wad_rel)?;
        let loc_toc = locale_wad_rel.as_deref().map(|r| index.toc(r)).transpose()?;
        let (mut skins, mut absent): (Vec<DetectedSkinBin>, Vec<DetectedSkinBin>) = Default::default();
        let mut skin_slots: HashMap<usize, TocEntry> = HashMap::new();
        for b in detected.iter().filter(|b| b.champion == champion) {
            // One BIN for each: a mod may have the same one in two WADs.
            let is_new = skins.last().is_none_or(|s| (&s.character, s.skin_id) != (&b.character, b.skin_id));
            match champ_toc.get(wad::path_hash(&skin_bin_path(&b.character, b.skin_id))) {
                Some(slot) if is_new => {
                    skin_slots.insert(b.entry_index, *slot);
                    skins.push(b.clone());
                }
                _ => absent.push(b.clone()),
            }
        }
        if skins.is_empty() {
            bail!(no_such_skin(&champion, &absent, &champ_toc));
        }
        skins.sort_by_key(|b| b.character != champion);
        let missing =
            |b: &&DetectedSkinBin| !champ_toc.contains(wad::path_hash(&skin_bin_path(&b.character, b.skin_id)));
        let absent_skins: HashSet<_> = absent.iter().filter(missing).map(|b| (&b.character, b.skin_id)).collect();
        let absent_skins = absent_skins.len();
        let stock_bins = index.bin_refs(&champ_wad_rel)?;

        let loc_low = locale.to_ascii_lowercase();
        let groups = group_entries(loaded, &champion, &loc_low, &detected);
        let mut cx = Context {
            loaded,
            index,
            locale,
            loc_low,
            champ_wad_rel,
            champ_toc,
            locale_wad_rel,
            loc_toc,
            skins,
            skin_slots,
            absent: absent.iter().map(|b| b.entry_index).collect(),
            absent_skins,
            groups,
            own: Vec::new(),
            by_hash: HashMap::new(),
            stock_named: stock_bins.iter().flat_map(|b| b.refs.iter().copied()).collect(),
            stock_bin_set: stock_bins.iter().map(|b| b.bin_path_hash).collect(),
            stock_bins,
            champion,
        };
        cx.own = cx.own_slots();
        for i in 0..loaded.entries.len() {
            let may_take = cx.in_champion_wads(i) || cx.groups[i] == Group::Foreign;
            if may_take && !cx.is_skin(i) {
                cx.by_hash.entry(cx.hash(i)).or_default().push(i);
            }
        }
        Ok(cx)
    }

    fn entry(&self, i: usize) -> &ModEntry {
        &self.loaded.entries[i]
    }

    fn hash(&self, i: usize) -> u64 {
        self.entry(i).path_hash
    }

    fn is_bin(&self, i: usize) -> bool {
        is_prop_like(&self.entry(i).data)
    }

    /// Whether mod file `i` is one of [`Self::skins`].
    fn is_skin(&self, i: usize) -> bool {
        self.skin_slots.contains_key(&i)
    }

    fn in_champion_wads(&self, i: usize) -> bool {
        matches!(self.groups[i], Group::Champion | Group::Locale)
    }

    fn champion_slot(&self, entry: &TocEntry) -> StockSlot {
        StockSlot { wad_rel: self.champ_wad_rel.clone(), entry: *entry }
    }

    /// The references of a BIN of the champion's stock WAD.
    fn stock_refs(&self, bin: u64) -> Option<Arc<BinRefsInfo>> {
        self.index.read_hash(&self.champ_wad_rel, bin).ok().flatten().map(|d| BinRefsInfo::of(&d))
    }

    /// The stock entry each mod entry overrides ([`SkinFile::own_slot`]).
    fn own_slots(&self) -> Vec<Option<StockSlot>> {
        let hashes_of = |g: Group| -> HashSet<u64> {
            (0..self.groups.len()).filter(|&i| self.groups[i] == g).map(|i| self.hash(i)).collect()
        };
        let (in_base, in_locale) = (hashes_of(Group::Champion), hashes_of(Group::Locale));
        (0..self.groups.len())
            .map(|i| {
                if let Some(e) = self.skin_slots.get(&i) {
                    return Some(self.champion_slot(e));
                }
                let h = self.hash(i);
                let base = || self.champ_toc.get(h).map(|e| self.champion_slot(e));
                let local = || {
                    let entry = *self.loc_toc.as_ref()?.get(h)?;
                    Some(StockSlot { wad_rel: self.locale_wad_rel.clone()?, entry })
                };
                // Both WADs load in the same games: a path only the other one has is that stock file
                // (voice lines a mod packs in the base WAD), unless the mod has a file for it there too.
                match self.groups[i] {
                    Group::Champion => base().or_else(|| if in_locale.contains(&h) { None } else { local() }),
                    Group::Locale => local().or_else(|| if in_base.contains(&h) { None } else { base() }),
                    _ => None,
                }
            })
            .collect()
    }

    /// Take the skin BINs, every file of the champion's WADs the game loads ([`Self::is_loaded`]) and
    /// everything the taken BINs reference.
    fn claim(&self) -> Claim {
        let n = self.loaded.entries.len();
        let queue: Vec<usize> =
            (0..n).filter(|&i| self.is_skin(i) || (!self.absent.contains(&i) && self.is_loaded(i))).collect();
        let mut c = Claim { taken: vec![false; n], bin_refs: HashMap::new(), localized: HashMap::new() };
        queue.iter().for_each(|&i| c.taken[i] = true);
        self.follow_references(queue, &mut c.taken, &mut c.bin_refs, &mut c.localized);
        c
    }

    /// Whether the champion's stock files load mod file `i` of the champion's WADs: it overrides an
    /// entry some stock BIN of the champion references (or a stock BIN: the planner may rewrite the
    /// stock one, so the mod's own version must be this part's), or such a stock BIN names it without
    /// having it. An override no BIN references is left to the file-override part, where the shared
    /// skip rule applies (`overrides::OverridePlan`: written in place when it fits, else skipped with a
    /// warning).
    fn is_loaded(&self, i: usize) -> bool {
        let h = self.hash(i);
        match (&self.groups[i], &self.own[i]) {
            (Group::Champion | Group::Locale, None) => self.stock_bins.iter().any(|b| b.names_exactly(h)),
            (Group::Champion, Some(_)) => {
                self.stock_named.contains(&h) || (self.is_bin(i) && self.champ_toc.contains(h))
            }
            // Voice-over files are referenced from the champion's BINs, directly or with another
            // locale segment (a file known only by hash cannot be checked that way: kept).
            (Group::Locale, Some(_)) => {
                let named_elsewhere = |p: &str| {
                    let p = norm_path(p);
                    [self.loc_low.as_str(), "en_us"]
                        .iter()
                        .filter_map(|l| with_path_locale(&p, l))
                        .any(|v| self.stock_named.contains(&xxh64(v.as_bytes(), 0)))
                };
                self.stock_named.contains(&h) || self.entry(i).path_hint.as_deref().is_none_or(named_elsewhere)
            }
            _ => false,
        }
    }

    /// Mark (in `taken`) every mod entry the BINs in `queue` reference, transitively through the mod
    /// BINs reached. A string naming a path that exists neither in the mod nor in the champion's
    /// WADs is also tried with its locale segment replaced by the installed locale (old-patch
    /// layout); such matches are recorded in `localized`. `infos` receives the references of every
    /// BIN scanned.
    fn follow_references(
        &self,
        mut queue: Vec<usize>,
        taken: &mut [bool],
        infos: &mut HashMap<usize, Arc<BinRefsInfo>>,
        localized: &mut HashMap<usize, Vec<(u64, String)>>,
    ) {
        let entries_at = |h: &u64| self.by_hash.get(h).map(Vec::as_slice).unwrap_or(&[]);
        let is_known = |h: &u64| {
            self.by_hash.contains_key(h)
                || self.champ_toc.contains(*h)
                || self.loc_toc.as_ref().is_some_and(|t| t.contains(*h))
        };
        while !queue.is_empty() {
            let batch: Vec<usize> = queue.drain(..).filter(|&i| self.is_bin(i) && !infos.contains_key(&i)).collect();
            let scanned: Vec<(usize, Arc<BinRefsInfo>)> =
                batch.par_iter().map(|&i| (i, BinRefsInfo::of(&self.entry(i).data))).collect();
            for (i, info) in scanned {
                let mut take = |j: usize| {
                    if !std::mem::replace(&mut taken[j], true) {
                        queue.push(j);
                    }
                };
                info.hashes().iter().flat_map(entries_at).for_each(|&j| take(j));
                for (h, s) in info.strings.iter().filter(|(h, _)| !is_known(h)) {
                    let Some(local) = with_path_locale(s, &self.loc_low) else { continue };
                    for &j in entries_at(&xxh64(local.as_bytes(), 0)) {
                        localized.entry(j).or_default().push((*h, s.clone()));
                        take(j);
                    }
                }
                infos.insert(i, info);
            }
        }
    }

    /// The hashes of `hashes` that BINs of WADs other than the champion's name (derived names included),
    /// among the WADs of the played game modes. All of them when those cannot be searched.
    fn named_in_other_wads(&self, hashes: &HashSet<u64>) -> HashSet<u64> {
        if hashes.is_empty() {
            return HashSet::new();
        }
        let env = crate::planning::overrides::PlanEnv::new(self.index, self.locale, Vec::new());
        let is_other = |w: &&str| self.index.champion_of(w) != Some(self.champion.as_str());
        let wads: Vec<&str> = env.searched.iter().map(String::as_str).filter(is_other).collect();
        match self.index.bins_referencing(&wads, hashes) {
            Ok(v) => v.into_iter().flat_map(|c| c.matched).collect(),
            Err(_) => hashes.clone(),
        }
    }

    /// Per entry: taken, or only for the skin BINs of `absent` (these and what only they reference).
    fn absent_skins_files(&self, c: &Claim) -> Vec<bool> {
        let mut out = c.taken.clone();
        let seeds: Vec<usize> = self.absent.iter().copied().collect();
        seeds.iter().for_each(|&i| out[i] = true);
        self.follow_references(seeds, &mut out, &mut HashMap::new(), &mut HashMap::new());
        out
    }

    /// The champion's stock BINs that stay: not replaced by a BIN of the mod.
    fn kept_stock_bins(&self, c: &Claim) -> Vec<BinRefs<'_>> {
        let replaced = self.replaced_bins(c);
        self.stock_bins.iter().filter(|b| !replaced.contains(&b.bin_path_hash)).collect()
    }

    /// The paths of the champion's WAD that get a BIN of the mod.
    fn replaced_bins(&self, c: &Claim) -> HashSet<u64> {
        let taken = |&i: &usize| c.taken[i] && self.groups[i] == Group::Champion && self.is_bin(i);
        let skins = self.skin_slots.values().map(|e| e.path_hash);
        (0..c.taken.len()).filter(taken).map(|i| self.hash(i)).chain(skins).collect()
    }

    /// Taken textures without a stock slot that BINs only reach through the other spelling of their
    /// path (`.dds` for `.tex` or the reverse), when the mod has a file under the path as written: the
    /// game opens that one. `kept`: [`Self::kept_stock_bins`]. Sorted.
    fn redundant_twins(&self, c: &Claim, kept: &[BinRefs]) -> Vec<usize> {
        let is_texture = |data: &[u8]| data.starts_with(b"DDS ") || data.starts_with(b"TEX\0");
        let candidates: Vec<usize> = (0..c.taken.len())
            .filter(|&i| c.taken[i] && self.own[i].is_none() && is_texture(&self.entry(i).data))
            .collect();
        if candidates.is_empty() {
            return Vec::new();
        }
        let mut written: HashSet<u64> = HashSet::new();
        // Hash of a spelling no BIN need write -> the written ones it is the twin of.
        let mut twin_of: HashMap<u64, HashSet<u64>> = HashMap::new();
        let mut add = |info: &BinRefsInfo| {
            written.extend(info.strings.keys().copied());
            written.extend(info.file_hashes.iter().copied());
            written.extend(info.deps.iter().map(|d| wad::path_hash(d)));
            for (h, s) in &info.strings {
                for v in texture_path_variants(s) {
                    let t = xxh64(v.as_bytes(), 0);
                    if t != *h {
                        twin_of.entry(t).or_default().insert(*h);
                    }
                }
            }
        };
        c.bin_refs.values().for_each(|info| add(info));
        let mut unread: HashSet<u64> = HashSet::new();
        for h in candidates.iter().map(|&i| self.hash(i)) {
            for b in kept.iter().filter(|b| b.names_exactly(h)) {
                match self.stock_refs(b.bin_path_hash) {
                    Some(info) => add(&info),
                    None => {
                        unread.insert(h);
                    }
                }
            }
        }
        let has_file = |i: usize, written: &u64| {
            let same_wad = |&j: &usize| c.taken[j] && self.entry(j).wad == self.entry(i).wad;
            self.by_hash.get(written).is_some_and(|v| v.iter().any(same_wad))
        };
        candidates
            .into_iter()
            .filter(|&i| {
                let h = self.hash(i);
                !written.contains(&h)
                    && !unread.contains(&h)
                    && twin_of.get(&h).is_some_and(|names| names.iter().all(|w| has_file(i, w)))
            })
            .collect()
    }

    /// Taken files only stock BINs the mod replaces name, and that do not fit their stock slot. One
    /// that fits is still written over its stock file: files that are not BINs may load it (as in the
    /// file-override part). `kept`: [`Self::kept_stock_bins`]. Sorted.
    fn unused_files(&self, c: &Claim, kept: &[BinRefs], twins: &[usize]) -> Vec<usize> {
        let mut named = named_by(&c.bin_refs);
        named.extend(kept.iter().flat_map(|b| b.refs.iter().copied()));
        let unnamed: Vec<usize> = (0..c.taken.len())
            .filter(|&i| {
                let h = self.hash(i);
                c.taken[i]
                    && !self.is_skin(i)
                    && !twins.contains(&i)
                    && !c.localized.contains_key(&i)
                    && !self.is_bin(i)
                    && self.stock_named.contains(&h)
                    && !named.contains(&h)
            })
            .collect();
        let away = self.named_in_other_wads(&unnamed.iter().map(|&i| self.hash(i)).collect());
        unnamed
            .into_par_iter()
            .filter(|&i| !away.contains(&self.hash(i)))
            .filter(|&i| {
                let slot = self.own[i].as_ref().map(|s| SlotDims::from(&s.entry));
                slot.is_none_or(|dims| fit_slot(&self.entry(i).data, dims).is_err())
            })
            .collect()
    }

    /// Taken copies in WADs that are not the champion's of a path the mod has in several WADs, when
    /// another copy is the one the skin loads: the champion's WADs are mounted last, so theirs wins.
    /// Two core copies, or two BINs (each brings its own references), are only the same file when they
    /// are identical.
    fn shadowed_copies(&self, c: &Claim) -> Vec<usize> {
        let mut out = Vec::new();
        for copies in self.by_hash.values() {
            let taken = || copies.iter().copied().filter(|&i| c.taken[i]);
            let own_copy = taken().find(|&i| self.in_champion_wads(i));
            for i in taken().filter(|&i| self.groups[i] == Group::Foreign) {
                let same_as = |j: usize| self.entry(j).data == self.entry(i).data;
                if own_copy.is_some_and(|j| !self.is_bin(i) || same_as(j))
                    || taken().any(|j| j < i && self.groups[j] == Group::Foreign && same_as(j))
                {
                    out.push(i);
                }
            }
        }
        out
    }

    /// Stock BINs the skins load, sorted: closure of the taken BINs' references over stock BINs the mod
    /// does not override.
    fn live_stock_bins(&self, c: &Claim) -> Vec<(u64, Arc<BinRefsInfo>)> {
        let mut seen = self.replaced_bins(c);
        let mut frontier: Vec<u64> = named_by(&c.bin_refs).into_iter().collect();
        let mut out = Vec::new();
        while !frontier.is_empty() {
            frontier.retain(|h| self.stock_bin_set.contains(h) && seen.insert(*h));
            let read: Vec<(u64, Arc<BinRefsInfo>)> =
                frontier.par_iter().filter_map(|&h| Some((h, self.stock_refs(h)?))).collect();
            frontier = read.iter().flat_map(|(_, info)| info.hashes().iter().copied()).collect();
            out.extend(read);
        }
        out.sort_unstable_by_key(|b| b.0);
        out
    }

    /// Known plaintext names: the mod's path hints, then what the taken and the `live` stock BINs spell.
    fn names(&self, c: &Claim, live: &[(u64, Arc<BinRefsInfo>)]) -> HashMap<u64, String> {
        let mut names: HashMap<u64, String> = HashMap::new();
        for e in &self.loaded.entries {
            if let Some(h) = &e.path_hint {
                names.insert(e.path_hash, norm_path(h));
            }
        }
        for info in c.bin_refs.values().chain(live.iter().map(|l| &l.1)) {
            for (h, s) in &info.strings {
                names.entry(*h).or_insert_with(|| s.clone());
            }
            for d in &info.deps {
                names.entry(wad::path_hash(d)).or_insert_with(|| norm_path(d));
            }
        }
        for (j, refs) in &c.localized {
            if let Some(local) = refs.first().and_then(|(_, s)| with_path_locale(s, &self.loc_low)) {
                names.entry(self.hash(*j)).or_insert(local);
            }
        }
        names
    }

    /// The taken files, the skin BINs first.
    fn files(&self, c: &Claim, names: &HashMap<u64, String>) -> Vec<SkinFile> {
        let skins = self.skins.iter().map(|b| b.entry_index);
        let rest = (0..c.taken.len()).filter(|&i| c.taken[i] && !self.is_skin(i));
        skins
            .chain(rest)
            .map(|i| {
                let e = self.entry(i);
                let path = names.get(&e.path_hash).cloned();
                let mut localized_refs = c.localized.get(&i).cloned().unwrap_or_default();
                localized_refs.sort();
                localized_refs.dedup();
                SkinFile {
                    entry: i,
                    path_hash: e.path_hash,
                    kind: classify_asset(&e.data, path.as_deref()),
                    path,
                    is_bin: self.is_bin(i),
                    origin: match self.groups[i] {
                        Group::Locale => FileOrigin::LocaleWad,
                        Group::Foreign => FileOrigin::Foreign,
                        _ => FileOrigin::ChampionWad,
                    },
                    own_slot: self.own[i].clone(),
                    localized_refs,
                }
            })
            .collect()
    }
}

/// Every hash the BINs of `infos` name.
fn named_by(infos: &HashMap<usize, Arc<BinRefsInfo>>) -> HashSet<u64> {
    infos.values().flat_map(|i| i.hashes().iter().copied()).collect()
}

/// Start of the refusal of a mod that is only for skins the game does not have.
pub(crate) const NO_SUCH_SKIN: &str = "this game has no ";

/// Why a mod with only the skins `absent` of `champion` cannot be installed.
fn no_such_skin(champion: &str, absent: &[DetectedSkinBin], champ_toc: &wad::Toc) -> String {
    let list = |ids: Vec<u32>| ids.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
    let main = |b: &&DetectedSkinBin| b.character == champion;
    let character = absent.iter().find(main).or(absent.first()).map_or(champion, |b| b.character.as_str());
    let ids = (0..=MAX_PROBED_SKIN_ID).filter(|&i| champ_toc.contains(wad::path_hash(&skin_bin_path(character, i))));
    format!(
        "{NO_SUCH_SKIN}{character} skin {} (it has: {})",
        list(absent.iter().filter(|b| b.character == character).map(|b| b.skin_id).collect()),
        list(ids.collect())
    )
}

/// Which WAD each entry is for ([`Group`]). A mod with voice-over only for other client languages: the
/// most complete one is used in place of the installed locale's (its files are relocated: their paths
/// do not exist in this client).
fn group_entries(loaded: &LoadedMod, champion: &str, loc_low: &str, bins: &[DetectedSkinBin]) -> Vec<Group> {
    let other_champs: HashSet<&str> = bins.iter().map(|d| d.champion.as_str()).filter(|c| *c != champion).collect();
    let mut groups: Vec<Group> = loaded
        .entries
        .iter()
        .map(|e| match WadName::parse(&e.wad) {
            Some(n) if n.stem == champion => match n.locale_lower() {
                None => Group::Champion,
                Some(l) if l == loc_low => Group::Locale,
                Some(l) => Group::OtherLocale(l),
            },
            Some(n) if other_champs.contains(n.stem.as_str()) => Group::OtherPart,
            _ => Group::Foreign,
        })
        .collect();
    if !groups.contains(&Group::Locale) {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for g in &groups {
            if let Group::OtherLocale(l) = g {
                *counts.entry(l).or_default() += 1;
            }
        }
        // Among equals, the first by name.
        let best = counts.iter().rev().max_by_key(|(_, n)| **n).map(|(l, _)| Group::OtherLocale(l.to_string()));
        if let Some(best) = best {
            groups.iter_mut().filter(|g| **g == best).for_each(|g| *g = Group::Locale);
        }
    }
    groups
}
