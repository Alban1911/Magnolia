//! Deciding which files of a mod belong to a champion's skin (the rules are in the module docs of
//! [`super`]).

use super::analysis::{FileOrigin, SkinAnalysis, SkinFile, StockSlot};
use super::detect::{chosen_skin_bins, detect_skin_bins_with, skin_bin_path, DetectedSkinBin, MAX_PROBED_SKIN_ID};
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

/// THE claim of a skin part: the entries of `loaded` the skin of `champion` takes for the user's
/// stock skin `skin_id` ([`SkinAnalysis::part_entries`]), and which of them it does not install
/// ([`SkinAnalysis::not_applied`]). `locale` is corrected to an installed one.
pub fn skin_claim(
    loaded: &LoadedMod,
    champion: &str,
    skin_id: u32,
    locale: &str,
    index: &GameIndex,
) -> Result<(Vec<usize>, Vec<usize>)> {
    let an = analyze_skin(loaded, champion, skin_id, &client_locale(index, locale), index)?;
    Ok((an.part_entries(), an.not_applied()))
}

/// Analyze the skin of `champion` in `loaded` for the user's stock skin `skin_id` (see the module
/// docs). `locale` must be an installed locale (canonical `ll_CC`).
pub fn analyze_skin(
    loaded: &LoadedMod,
    champion: &str,
    skin_id: u32,
    locale: &str,
    index: &GameIndex,
) -> Result<SkinAnalysis> {
    let cx = Context::new(loaded, champion, skin_id, locale, index)?;
    let mut claim = cx.claim();
    let mut other_skins = cx.other_skins_files(&claim);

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
            other_skins[i] = false;
        } else {
            twin_files.push(i);
        }
    }
    twin_files.sort_unstable();

    let (mut alternative_skins, mut alternative_files) = (Vec::new(), Vec::new());
    let (mut ignored_locale_entries, mut leftover_entries) = (Vec::new(), Vec::new());
    for i in 0..loaded.entries.len() {
        if claim.taken[i] || twin_files.binary_search(&i).is_ok() || unused_files.binary_search(&i).is_ok() {
            continue;
        }
        if let Some(id) = cx.other_bins.get(&i) {
            alternative_skins.push(*id);
            alternative_files.push(i);
        } else if other_skins[i] {
            alternative_files.push(i);
        } else if matches!(cx.groups[i], Group::OtherLocale(_)) {
            ignored_locale_entries.push(i);
        } else {
            leftover_entries.push(i);
        }
    }
    alternative_skins.sort_unstable();
    alternative_skins.dedup();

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
    let main = &cx.chosen[0];
    Ok(SkinAnalysis {
        skin_id,
        mod_skin_id: main.skin_id,
        chosen_entry: main.entry_index,
        locale: locale.to_string(),
        stock_skin_slot: cx.champion_slot(&cx.char_slots[&main.entry_index]),
        files,
        bin_refs: claim.bin_refs,
        live_stock_bins: live.into_iter().map(|l| l.0).collect(),
        stock_skin_deps: cx.stock_skin_deps(),
        sub_characters: cx.chosen.iter().skip(1).map(|b| (b.character.clone(), b.skin_id)).collect(),
        alternative_skins,
        alternative_files,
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
    /// The user's stock skin.
    skin_id: u32,
    /// Installed locale, canonical and lowercase.
    locale: &'a str,
    loc_low: String,
    champ_wad_rel: String,
    champ_toc: Arc<wad::Toc>,
    locale_wad_rel: Option<String>,
    loc_toc: Option<Arc<wad::Toc>>,
    /// The skin BINs applied, one per character of the champion's WAD: the main character's first.
    chosen: Vec<DetectedSkinBin>,
    /// Entry of each of those -> the user's stock skin slot of its character.
    char_slots: HashMap<usize, TocEntry>,
    /// Entries of the champion's other skin BINs -> their skin ids.
    other_bins: HashMap<usize, u32>,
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
    /// Stock BINs only the mod's other skins load.
    others: HashSet<u64>,
    /// Every hash the other stock BINs name.
    live_named: HashSet<u64>,
}

impl<'a> Context<'a> {
    fn new(
        loaded: &'a LoadedMod,
        champion: &str,
        skin_id: u32,
        locale: &'a str,
        index: &'a GameIndex,
    ) -> Result<Context<'a>> {
        let champion = champion.to_ascii_lowercase();
        let detected = detect_skin_bins_with(loaded, Some(index));
        let chosen: Vec<DetectedSkinBin> =
            chosen_skin_bins(&detected, &champion, skin_id).into_iter().cloned().collect();
        if chosen.is_empty() {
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
        let char_slots: HashMap<usize, TocEntry> = chosen
            .iter()
            .map(|b| Ok((b.entry_index, stock_skin_entry(b, skin_id, &champ_wad_rel, &champ_toc)?)))
            .collect::<Result<_>>()?;
        let other_bins = detected
            .iter()
            .filter(|d| d.champion == champion && !char_slots.contains_key(&d.entry_index))
            .map(|d| (d.entry_index, d.skin_id))
            .collect();
        let stock_bins = index.bin_refs(&champ_wad_rel)?;

        let loc_low = locale.to_ascii_lowercase();
        let groups = group_entries(loaded, &champion, &loc_low, &detected);
        let mut cx = Context {
            loaded,
            index,
            skin_id,
            locale,
            loc_low,
            champ_wad_rel,
            champ_toc,
            locale_wad_rel,
            loc_toc,
            chosen,
            char_slots,
            other_bins,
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
            if may_take && !cx.is_chosen(i) {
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

    fn is_chosen(&self, i: usize) -> bool {
        self.char_slots.contains_key(&i)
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
                if let Some(e) = self.char_slots.get(&i) {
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

    /// Take the applied skin BINs, every file of the champion's WADs the game loads ([`Self::is_loaded`])
    /// and everything the taken BINs reference. Files only the stock BINs of the mod's OTHER skins load
    /// (the mod replaces those BINs, so as shipped nothing loads them) belong to those skins, which are
    /// not applied.
    fn claim(&self) -> Claim {
        let n = self.loaded.entries.len();
        let mut queue: Vec<usize> = self.chosen.iter().map(|b| b.entry_index).collect();
        let mut taken = vec![false; n];
        queue.iter().for_each(|&i| taken[i] = true);
        // The stock BINs the other skins replace. The chosen BIN of another skin id goes to the user's
        // slot: its stock namesake is one too.
        let other_bins: HashSet<u64> = self
            .other_bins
            .keys()
            .chain(self.char_slots.keys())
            .map(|&i| self.hash(i))
            .filter(|h| self.stock_bin_set.contains(h) && !self.char_slots.values().any(|e| e.path_hash == *h))
            .collect();
        let mut c = Claim {
            taken,
            bin_refs: HashMap::new(),
            localized: HashMap::new(),
            others: other_bins.clone(),
            live_named: self.stock_named.clone(),
        };
        let (mut asked, mut away): (HashSet<u64>, HashSet<u64>) = Default::default();
        while !queue.is_empty() {
            self.follow_references(std::mem::take(&mut queue), &mut c.taken, &mut c.bin_refs, &mut c.localized);
            if !other_bins.is_empty() {
                (c.others, c.live_named) = self.other_skins_bins(&other_bins, &named_by(&c.bin_refs));
                // What a BIN of another WAD (core files, maps) names is loaded there as well.
                let ask: HashSet<u64> = (0..n)
                    .filter(|&i| !c.taken[i] && self.in_champion_wads(i))
                    .map(|i| self.hash(i))
                    .filter(|h| self.stock_named.contains(h) && !c.live_named.contains(h) && !asked.contains(h))
                    .collect();
                away.extend(self.named_in_other_wads(&ask));
                asked.extend(ask);
                c.live_named.extend(away.iter().copied());
            }
            for i in 0..n {
                if !c.taken[i] && !self.other_bins.contains_key(&i) && self.is_loaded(i, &c) {
                    c.taken[i] = true;
                    queue.push(i);
                }
            }
        }
        c
    }

    /// Whether the champion's stock files load mod file `i` of the champion's WADs: it overrides an
    /// entry some stock BIN of the champion references (or a stock BIN: the planner may rewrite the
    /// stock one, so the mod's own version must be this part's), or such a stock BIN names it without
    /// having it. An override no BIN references is left to the file-override part, where the shared
    /// skip rule applies (`overrides::OverridePlan`: written in place when it fits, else skipped with a
    /// warning).
    fn is_loaded(&self, i: usize, c: &Claim) -> bool {
        let h = self.hash(i);
        match (&self.groups[i], &self.own[i]) {
            (Group::Champion | Group::Locale, None) => {
                self.stock_bins.iter().any(|b| !c.others.contains(&b.bin_path_hash) && b.names_exactly(h))
            }
            (Group::Champion, Some(_)) => {
                c.live_named.contains(&h) || (self.is_bin(i) && !c.others.contains(&h) && self.champ_toc.contains(h))
            }
            // Voice-over files are referenced from the champion's BINs, directly or with another
            // locale segment (a file known only by hash cannot be checked that way: kept).
            (Group::Locale, Some(_)) => {
                let named_elsewhere = |p: &str| {
                    let p = norm_path(p);
                    [self.loc_low.as_str(), "en_us"]
                        .iter()
                        .filter_map(|l| with_path_locale(&p, l))
                        .any(|v| c.live_named.contains(&xxh64(v.as_bytes(), 0)))
                };
                c.live_named.contains(&h)
                    || (!self.stock_named.contains(&h)
                        && self.entry(i).path_hint.as_deref().is_none_or(named_elsewhere))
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

    /// The stock BINs of the champion only the mod's other (not applied) skins load, and every hash the
    /// remaining stock BINs name. `other_bins`: the stock skin BINs the mod has another version of, not
    /// applied; as the mod ships them nothing loads the stock ones, nor the stock BINs only they link.
    /// `named`: what the mod's applied BINs name.
    fn other_skins_bins(&self, other_bins: &HashSet<u64>, named: &HashSet<u64>) -> (HashSet<u64>, HashSet<u64>) {
        let mut others: HashSet<u64> = other_bins.difference(named).copied().collect();
        loop {
            let mut live: HashSet<u64> = HashSet::new();
            let mut linked: HashSet<u64> = HashSet::new();
            for b in self.stock_bins.iter() {
                let to = if others.contains(&b.bin_path_hash) { &mut linked } else { &mut live };
                to.extend(b.refs.iter().copied().filter(|h| *h != b.bin_path_hash));
            }
            let is_new = |h: &u64| {
                self.stock_bin_set.contains(h) && !others.contains(h) && !live.contains(h) && !named.contains(h)
            };
            let more: Vec<u64> = linked.into_iter().filter(is_new).collect();
            if more.is_empty() {
                return (others, live);
            }
            others.extend(more);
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

    /// Per entry: taken, or only for the mod's other skins of this champion (their BINs, what only
    /// they reference, and what only the stock BINs of those skins load).
    fn other_skins_files(&self, c: &Claim) -> Vec<bool> {
        let mut out = c.taken.clone();
        let seeds: Vec<usize> = self.other_bins.keys().copied().filter(|&i| !out[i]).collect();
        seeds.iter().for_each(|&i| out[i] = true);
        self.follow_references(seeds, &mut out, &mut HashMap::new(), &mut HashMap::new());
        for (i, of_others) in out.iter_mut().enumerate() {
            let h = self.hash(i);
            *of_others |= self.in_champion_wads(i)
                && (c.others.contains(&h) || (self.stock_named.contains(&h) && !c.live_named.contains(&h)));
        }
        out
    }

    /// The champion's stock BINs that stay and that the game loads: not the other skins', and not
    /// replaced by a BIN of the mod.
    fn kept_stock_bins(&self, c: &Claim) -> Vec<BinRefs<'_>> {
        let replaced: HashSet<u64> = self
            .char_slots
            .values()
            .map(|e| e.path_hash)
            .chain(self.taken_champion_bins(c).map(|i| self.hash(i)))
            .collect();
        self.stock_bins
            .iter()
            .filter(|b| !c.others.contains(&b.bin_path_hash) && !replaced.contains(&b.bin_path_hash))
            .collect()
    }

    fn taken_champion_bins<'c>(&'c self, c: &'c Claim) -> impl Iterator<Item = usize> + 'c {
        (0..c.taken.len()).filter(|&i| c.taken[i] && self.groups[i] == Group::Champion && self.is_bin(i))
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
                    && !self.is_chosen(i)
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

    /// Stock BINs the skin loads, sorted: closure of the taken BINs' references over stock BINs the mod
    /// does not override. The stock BIN of the replaced skin slot is included when a taken BIN
    /// references it under its own path (a mod skin ported from that skin links its stock BIN).
    fn live_stock_bins(&self, c: &Claim) -> Vec<(u64, Arc<BinRefsInfo>)> {
        let main = self.chosen[0].entry_index;
        let mut seen: HashSet<u64> = self.taken_champion_bins(c).filter(|&i| i != main).map(|i| self.hash(i)).collect();
        if self.hash(main) == self.char_slots[&main].path_hash {
            seen.insert(self.hash(main));
        }
        // A sub-character's stock skin slot holds the mod's BIN for that character: never a live
        // stock BIN of the skin.
        seen.extend(self.chosen.iter().skip(1).map(|b| self.char_slots[&b.entry_index].path_hash));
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

    /// Dependencies of the stock skin BINs of every chosen character (for stale mod dependencies).
    fn stock_skin_deps(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for b in &self.chosen {
            for id in [self.skin_id, b.skin_id] {
                let Some(info) = self.stock_refs(wad::path_hash(&skin_bin_path(&b.character, id))) else { continue };
                for dep in &info.deps {
                    if !out.contains(dep) {
                        out.push(dep.clone());
                    }
                }
            }
        }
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

    /// The taken files, the chosen skin BINs first.
    fn files(&self, c: &Claim, names: &HashMap<u64, String>) -> Vec<SkinFile> {
        let chosen = self.chosen.iter().map(|b| b.entry_index);
        let rest = (0..c.taken.len()).filter(|&i| c.taken[i] && !self.is_chosen(i));
        chosen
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

/// The stock entry of the skin `skin_id` of the character of `bin`, in the champion's WAD.
fn stock_skin_entry(
    bin: &DetectedSkinBin,
    skin_id: u32,
    champ_wad_rel: &str,
    champ_toc: &wad::Toc,
) -> Result<TocEntry> {
    let (champion, c) = (&bin.champion, &bin.character);
    let path = skin_bin_path(c, skin_id);
    if let Some(e) = champ_toc.get(wad::path_hash(&path)) {
        return Ok(*e);
    }
    let ids: Vec<String> = (0..=MAX_PROBED_SKIN_ID)
        .filter(|&i| champ_toc.contains(wad::path_hash(&skin_bin_path(c, i))))
        .map(|i| i.to_string())
        .collect();
    if c == champion {
        bail!("{champion} has no stock skin {skin_id} (installed skin ids: {})", ids.join(", "));
    }
    bail!(
        "{champion} skin {skin_id}: the mod's {c} skin{}.bin has no slot to go to: {champ_wad_rel} has no {path} (installed {c} skin ids: {})",
        bin.skin_id,
        if ids.is_empty() { "none".to_string() } else { ids.join(", ") }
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
