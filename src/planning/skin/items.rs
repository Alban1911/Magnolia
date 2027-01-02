//! What a skin writes, whatever containers are mounted: the files that stay in place, the files
//! that need a container slot, and the BINs to rewrite for them.

use super::around::load_around;
use super::*;
use crate::files::norm_path;
use crate::formats::textures::lossless_shrink_for_slot;
use crate::game::index::{Readers, StockBinRef};
use crate::packing::fit::{bank_ref_growth, NoFit, PayloadKind};
use crate::packing::pathsynth::{MAX_BANK_STEM, MIN_BANK_STEM};
use crate::planning::asset::FileOrigin;
use crate::planning::overrides::{bank_id, copy_in_place, in_place_fit_grown, referencing_banks};

/// See the module docs. Holds everything planning in some slots starts from.
pub struct SkinItems {
    /// Files relocated into containers (identical ones as one item, see [`merge_identical`]).
    pub(super) items: Vec<Item>,
    /// Mod files those are.
    pub(super) relocated: usize,
    /// Files written over the stock entry they override.
    pub(super) in_place: Vec<StockWrite>,
    /// Files identical to the stock entry they override.
    pub(super) unchanged: usize,
    /// BINs to rewrite: the claimed mod BINs, and the stock BINs naming relocated files.
    pub(super) bins: Vec<BinJob>,
    /// How many of the relocated textures are `in_place` too, smaller, for the files that are no BINs and name them.
    pub(super) copies: usize,
    /// Whether there are such textures, which is the user's choice (`PlanEnv::lossless`).
    pub(crate) quality_matters: bool,
    /// Relocated files that files keeping the original also name, with those files (warning).
    pub(super) kept_original: Vec<(String, Vec<String>)>,
}

/// The content of a stock entry, when it is a BIN.
pub(super) fn stock_bin(index: &GameIndex, rel: &str, e: &TocEntry) -> Option<Arc<Vec<u8>>> {
    index.read_entry(rel, e).ok().filter(|d| is_prop_like(d)).map(Arc::new)
}

/// The `targets` a BIN really references (strings as written, their texture twins, FILE hashes,
/// dependencies).
fn exact_refs(data: &[u8], targets: &HashSet<u64>) -> Vec<u64> {
    let info = BinRefsInfo::of(data);
    info.hashes().intersection(targets).copied().collect()
}

/// How a claimed file compares with its own stock slot.
fn compare(f: &SkinFile, data: &[u8], stock: &Readers) -> Compared {
    if f.is_bin {
        return Compared::Bin;
    }
    let Some(own) = &f.own_slot else {
        return Compared::Differs { size: PayloadSize::measure(data), in_place: None, refusal: None };
    };
    // Before anything is compressed: many mods ship most files of the champion as they are.
    if stock.holds(&own.wad_rel, &own.entry, data) {
        return Compared::Unchanged;
    }
    let size = PayloadSize::measure(data);
    let dims = SlotDims::from(&own.entry);
    let fitted = fit::fit_slot(data, dims);
    let in_place = match &fitted {
        // Slot preparation sets the ID of a bank from its path, which must be known then.
        Ok((level, _)) => {
            (size.kind != PayloadKind::Bank || f.path.is_some()).then_some(InPlace { shrunk: None, level: *level })
        }
        // A texture with the same pixels may still fit (HUD icons exported as opaque DXT5 with mips
        // over DXT1 without).
        Err(_) if matches!(size.kind, PayloadKind::Tex | PayloadKind::Dds) => stock
            .entry(&own.wad_rel, &own.entry)
            .ok()
            .and_then(|old| lossless_shrink_for_slot(data, &old))
            .and_then(|small| Some((fit::fit_slot(&small, dims).ok()?.0, small)))
            .map(|(level, small)| InPlace { shrunk: Some(Arc::new(small)), level }),
        Err(_) => None,
    };
    let refusal = fitted.err().filter(|_| in_place.is_none()).map(|e| match e {
        NoFit::NotPaddable(k @ (PayloadKind::Skl | PayloadKind::Anm)) => format!(
            "{k:?} whose size field does not hold its size, so it cannot be padded; it can only fill a slot of exactly its {} B",
            data.len()
        ),
        e => e.to_string(),
    });
    Compared::Differs { size, in_place, refusal }
}

/// What the stock files of the played modes that name each relocated non-BIN file with a stock copy
/// mean for its relocation, by path hash (`overrides::relocation_referrers_many`: the same search
/// and rule as the generic engine). Files without a stock slot have no stock copy any stock file
/// could load: only the mod's BINs name them.
fn cross_refs(
    input: &PlanInput,
    facts: &[Compared],
    extra_stock: &[(u64, String)],
) -> Result<HashMap<u64, RelocationReferrers>> {
    let mut files: Vec<(u64, String, Vec<u64>)> = Vec::new();
    let mut seen: HashSet<u64> = HashSet::new();
    for (f, facts) in input.an.files.iter().zip(facts) {
        let (Some(s), Compared::Differs { in_place: None, .. }) = (&f.own_slot, facts) else { continue };
        let mut keys = vec![f.path_hash];
        keys.extend(f.localized_refs.iter().map(|r| r.0).filter(|h| *h != f.path_hash));
        seen.insert(f.path_hash);
        files.push((f.path_hash, s.wad_rel.clone(), keys));
    }
    for (hash, wad_rel) in extra_stock {
        if seen.insert(*hash) {
            files.push((*hash, wad_rel.clone(), vec![*hash]));
        }
    }
    let env = PlanEnv::new(input.index, &input.live.locale, input.live.not_stock.clone());
    let query: Vec<(&str, &[u64])> = files.iter().map(|(_, w, k)| (w.as_str(), k.as_slice())).collect();
    let found =
        relocation_referrers_many(&env, &query).context("cannot search the files that name the relocated files")?;
    Ok(files.into_iter().map(|f| f.0).zip(found).collect())
}

/// Pull in stock Wwise banks whose Play actions reference a relocated bank by ID (`RefRole::Rewrite`),
/// and promote in-place banks that outgrow their slot once remapped, transitively. Returns
/// `(path_hash, wad_rel)` for every promoted or pulled-in relocated bank so `cross_refs` includes it.
fn pull_referencing_banks(
    input: &PlanInput,
    items: &mut Vec<Item>,
    in_place: &mut Vec<StockWrite>,
) -> Result<Vec<(u64, String)>> {
    let (an, loaded) = (input.an, input.loaded);
    let env = PlanEnv::new(input.index, &input.live.locale, input.live.not_stock.clone());
    let mut extra_stock: Vec<(u64, String)> = Vec::new();
    let mut stock_owners: HashMap<u64, String> = HashMap::new();
    loop {
        let mut moved: Vec<(String, Vec<u64>, u32)> = Vec::new();
        for it in items.iter() {
            let Some(old) = bank_id(it.payload.bytes(loaded)) else { continue };
            let owner = match (&it.payload, &it.stock_key) {
                (_, Some((w, _))) => w.clone(),
                (Payload::Mod(e), None) => match an.files.iter().find(|f| f.entry == *e) {
                    Some(f) => match (&f.own_slot, f.origin) {
                        (Some(s), _) => s.wad_rel.clone(),
                        (None, FileOrigin::LocaleWad) => {
                            an.locale_wad_rel.clone().unwrap_or_else(|| an.champ_wad_rel.clone())
                        }
                        _ => an.champ_wad_rel.clone(),
                    },
                    None => an.champ_wad_rel.clone(),
                },
                _ => stock_owners.get(&it.path_hash).cloned().unwrap_or_else(|| an.champ_wad_rel.clone()),
            };
            let keys: Vec<u64> = it.keys.iter().map(|k| k.0).collect();
            moved.push((owner, keys, old));
        }
        if moved.is_empty() {
            break;
        }
        let moved_ids: HashSet<u32> = moved.iter().map(|m| m.2).collect();
        let mut changed = false;

        // Re-check in-place banks referencing any moved bank ID.
        let mut idx = 0usize;
        while idx < in_place.len() {
            let bytes = in_place[idx].payload.bytes(loaded);
            if PayloadKind::detect(bytes) == PayloadKind::Bank {
                let (g, shrink) = bank_ref_growth(bytes, &moved_ids, MIN_BANK_STEM, MAX_BANK_STEM);
                if g.occurrences > 0 {
                    let keep_name = in_place[idx].slot_path.to_ascii_lowercase().ends_with(".bnk");
                    match keep_name.then(|| in_place_fit_grown(bytes, &in_place[idx].entry, g, shrink)) {
                        Some(Ok(level)) => in_place[idx].min_level = level,
                        _ => {
                            let w = in_place.remove(idx);
                            let data = w.payload.bytes(loaded);
                            let name = w.slot_path.to_ascii_lowercase().ends_with(".bnk").then(|| w.slot_path.clone());
                            let suffix = name
                                .as_deref()
                                .map(ref_suffix)
                                .filter(|x| !x.is_empty())
                                .unwrap_or_else(|| content_suffix(data));
                            let size = PayloadSize::measure(data).grown_with_shrink(g, shrink);
                            let raw_allowed = raw_slot_ok(data, name.as_deref());
                            let h = w.entry.path_hash;
                            extra_stock.push((h, w.wad_rel.clone()));
                            stock_owners.insert(h, w.wad_rel.clone());
                            items.push(Item {
                                key: xxhash_rust::xxh64::xxh64(norm_path(&w.wad_rel).as_bytes(), h),
                                path_hash: h,
                                keys: vec![(h, name)],
                                suffix,
                                payload: w.payload,
                                size,
                                prefer_raw: false,
                                raw_allowed,
                                label: w.label,
                                refs_rewritten: 0,
                                short_link: false,
                                bank_growth: Some((g, shrink)),
                                stock_key: Some((w.wad_rel, h)),
                            });
                            changed = true;
                            continue;
                        }
                    }
                }
            }
            idx += 1;
        }

        let mut overridden: HashSet<(String, u64)> = an
            .files
            .iter()
            .filter_map(|f| f.own_slot.as_ref().map(|s| (norm_path(&s.wad_rel), s.entry.path_hash)))
            .collect();
        for w in in_place.iter() {
            overridden.insert((norm_path(&w.wad_rel), w.entry.path_hash));
        }
        for it in items.iter() {
            if let Some((w, h)) = &it.stock_key {
                overridden.insert((norm_path(w), *h));
            }
        }
        let query: Vec<(&str, &[u64], u32)> = moved.iter().map(|(o, k, id)| (o.as_str(), k.as_slice(), *id)).collect();
        let refs = referencing_banks(&env, &query, &overridden, &|_, _, _| false)?;
        if let Some((_, why)) = refs.blocked.first() {
            bail!(SizeRefusal(format!(
                "UNHANDLED: the {} skin cannot be placed: {why} ({} such reference(s))",
                an.champion,
                refs.blocked.len()
            )));
        }
        for (bank, _) in refs.rewrite {
            let bytes = input.index.read_entry(&bank.wad_rel, &bank.toc_entry)?;
            let name = an.names.get(&bank.bin_path_hash).cloned();
            let (g, shrink) = bank_ref_growth(&bytes, &moved_ids, MIN_BANK_STEM, MAX_BANK_STEM);
            let label = format!("{} (stock)", input.label(bank.bin_path_hash));
            let fit_in_place = name
                .as_deref()
                .filter(|p| p.to_ascii_lowercase().ends_with(".bnk"))
                .and_then(|_| in_place_fit_grown(&bytes, &bank.toc_entry, g, shrink).ok());
            if let Some(level) = fit_in_place {
                in_place.push(StockWrite {
                    wad_rel: bank.wad_rel,
                    entry: bank.toc_entry,
                    payload: Payload::Bytes(Arc::new(bytes)),
                    slot_path: name.unwrap(),
                    kind: WriteKind::RewrittenStock,
                    link: format!("in-place:{label}"),
                    label,
                    min_level: level,
                });
            } else {
                let suffix =
                    name.as_deref().map(ref_suffix).filter(|x| !x.is_empty()).unwrap_or_else(|| content_suffix(&bytes));
                let size = PayloadSize::measure(&bytes).grown_with_shrink(g, shrink);
                let raw_allowed = raw_slot_ok(&bytes, name.as_deref());
                let h = bank.bin_path_hash;
                extra_stock.push((h, bank.wad_rel.clone()));
                stock_owners.insert(h, bank.wad_rel.clone());
                items.push(Item {
                    key: xxhash_rust::xxh64::xxh64(norm_path(&bank.wad_rel).as_bytes(), h),
                    path_hash: h,
                    keys: vec![(h, name)],
                    suffix,
                    payload: Payload::Bytes(Arc::new(bytes)),
                    size,
                    prefer_raw: false,
                    raw_allowed,
                    label,
                    refs_rewritten: 0,
                    short_link: false,
                    bank_growth: (g.occurrences > 0).then_some((g, shrink)),
                    stock_key: Some((bank.wad_rel, h)),
                });
            }
            changed = true;
        }
        if !changed {
            break;
        }
    }

    // Refresh bank-ref growth on every relocated bank against the final set of moved bank IDs.
    let final_ids: HashSet<u32> = items.iter().filter_map(|it| bank_id(it.payload.bytes(loaded))).collect();
    if !final_ids.is_empty() {
        for it in items.iter_mut() {
            let data = it.payload.bytes(loaded);
            if PayloadKind::detect(data) != PayloadKind::Bank {
                continue;
            }
            let (g, shrink) = bank_ref_growth(data, &final_ids, MIN_BANK_STEM, MAX_BANK_STEM);
            if g.occurrences > 0 {
                it.bank_growth = Some((g, shrink));
                it.size = PayloadSize::measure(data).grown_with_shrink(g, shrink);
            }
        }
    }
    Ok(extra_stock)
}

/// Relocated files with the same content share one slot: every BIN names a container slot by a
/// synthesized path, so one copy serves the paths of all of them. Not banks, whose ID is tied to
/// their own path.
fn merge_identical(items: Vec<Item>, loaded: &LoadedMod) -> Vec<Item> {
    let hashes: Vec<u128> = items.par_iter().map(|it| xxhash_rust::xxh3::xxh3_128(it.payload.bytes(loaded))).collect();
    let mut first: HashMap<(u128, String, bool), usize> = HashMap::new();
    let mut out: Vec<Item> = Vec::with_capacity(items.len());
    for (it, h) in items.into_iter().zip(hashes) {
        if it.prefer_raw || it.size.kind == PayloadKind::Bank {
            out.push(it);
            continue;
        }
        match first.entry((h, it.suffix.clone(), it.raw_allowed)) {
            std::collections::hash_map::Entry::Occupied(e)
                if out[*e.get()].payload.bytes(loaded) == it.payload.bytes(loaded) =>
            {
                let same = &mut out[*e.get()];
                let new: Vec<(u64, Option<String>)> =
                    it.keys.into_iter().filter(|(h, _)| !same.keys.iter().any(|k| k.0 == *h)).collect();
                same.keys.extend(new);
            }
            std::collections::hash_map::Entry::Occupied(_) => out.push(it),
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(out.len());
                out.push(it);
            }
        }
    }
    out
}

/// The claimed files that are not BINs, by what happens to them.
#[derive(Default)]
struct Sorted {
    relocated: Vec<Item>,
    in_place: Vec<StockWrite>,
    unchanged: usize,
}

fn sort_files(input: &PlanInput, facts: &[Compared]) -> Sorted {
    let mut out = Sorted::default();
    for (f, facts) in input.an.files.iter().zip(facts) {
        let (size, in_place) = match facts {
            Compared::Bin => continue,
            Compared::Unchanged => {
                out.unchanged += 1;
                continue;
            }
            Compared::Differs { size, in_place, .. } => (*size, in_place),
        };
        let label = input.label(f.path_hash);
        if let (Some(own), Some(fitted)) = (&f.own_slot, in_place) {
            out.in_place.push(StockWrite {
                wad_rel: own.wad_rel.clone(),
                entry: own.entry,
                payload: fitted.shrunk.clone().map_or(Payload::Mod(f.entry), Payload::Bytes),
                slot_path: f.path.clone().unwrap_or_else(|| format!("{:016x}", f.path_hash)),
                kind: WriteKind::InPlace,
                link: format!("in-place:{label}"),
                label,
                min_level: fitted.level,
            });
            continue;
        }
        let data = &input.loaded.entries[f.entry].data;
        let mut keys: Vec<(u64, Option<String>)> = vec![(f.path_hash, f.path.clone())];
        for (h, s) in &f.localized_refs {
            if !keys.iter().any(|k| k.0 == *h) {
                keys.push((*h, Some(s.clone())));
            }
        }
        let suffix = f.path.as_deref().map(ref_suffix).filter(|x| !x.is_empty());
        out.relocated.push(Item {
            key: f.path_hash,
            path_hash: f.path_hash,
            keys,
            suffix: suffix.unwrap_or_else(|| content_suffix(data)),
            payload: Payload::Mod(f.entry),
            size,
            prefer_raw: f.kind.is_audio(),
            raw_allowed: raw_slot_ok(data, f.path.as_deref()),
            label,
            refs_rewritten: 0,
            short_link: false,
            bank_growth: None,
            stock_key: None,
        });
    }
    out
}

/// The claimed mod BINs.
fn mod_bins(input: &PlanInput) -> Vec<BinJob> {
    let bins = input.an.files.iter().filter(|f| f.is_bin);
    bins.map(|f| BinJob {
        data: Payload::Mod(f.entry),
        path_hash: f.path_hash,
        own: f.own_slot.clone(),
        stock: false,
        label: input.label(f.path_hash),
    })
    .collect()
}

/// `(WAD, path hash)` of the stock slots of `bins`.
fn slots_of(bins: &[BinJob]) -> HashSet<(String, u64)> {
    bins.iter().filter_map(|b| b.own.as_ref().map(|o| (norm_path(&o.wad_rel), o.entry.path_hash))).collect()
}

/// The stock BINs that name one of `targets` and that the mod does not replace (`replaced`), with the
/// targets each names: those of the champion's own WADs, and `others`.
fn stock_referrers(
    input: &PlanInput,
    targets: &HashSet<u64>,
    others: Vec<StockBinRef>,
    replaced: &HashSet<(String, u64)>,
) -> Result<Vec<(BinJob, Vec<u64>)>> {
    let own_wads: Vec<&str> =
        std::iter::once(input.an.champ_wad_rel.as_str()).chain(input.an.locale_wad_rel.as_deref()).collect();
    let mut refs = input.index.bins_referencing(&own_wads, targets).context("cannot index the champion's BINs")?;
    refs.extend(others);
    let mut seen: HashSet<(String, u64)> = HashSet::new();
    let mut out = Vec::new();
    for r in refs {
        let slot = (norm_path(&r.wad_rel), r.bin_path_hash);
        if replaced.contains(&slot) || !seen.insert(slot) {
            continue;
        }
        let Some(data) = stock_bin(input.index, &r.wad_rel, &r.toc_entry) else { continue };
        let hits = exact_refs(&data, targets);
        if hits.is_empty() {
            continue; // matched through a guessed variant only: nothing to rewrite
        }
        let job = BinJob {
            data: Payload::Bytes(data),
            path_hash: r.bin_path_hash,
            label: format!("{} (stock)", input.label(r.bin_path_hash)),
            own: Some(StockSlot { wad_rel: r.wad_rel, entry: r.toc_entry }),
            stock: true,
        };
        out.push((job, hits));
    }
    Ok(out)
}

/// Fails unless every relocated file can be reached through a BIN that gets rewritten (`referenced`:
/// what those name).
fn check_reachable(an: &SkinAnalysis, items: &[Item], facts: &[Compared], referenced: &HashSet<u64>) -> Result<()> {
    let refusal: HashMap<u64, &str> = an
        .files
        .iter()
        .zip(facts)
        .filter_map(|(f, facts)| match facts {
            Compared::Differs { refusal, .. } => Some((f.path_hash, refusal.as_deref()?)),
            _ => None,
        })
        .collect();
    let orphans: Vec<String> = items
        .iter()
        .filter(|it| !it.keys.iter().any(|(h, _)| referenced.contains(h)))
        .map(|it| match refusal.get(&it.path_hash) {
            Some(r) => format!("{} ({r})", it.label),
            None => it.label.clone(),
        })
        .collect();
    if orphans.is_empty() {
        return Ok(());
    }
    bail!(SizeRefusal(unhandled_message(
        &format!(
            "{} files that do not fit their stock slot and that no BIN of {} references by path, so they cannot be relocated",
            an.champion, an.champion
        ),
        &orphans,
    )))
}

/// The relocated textures that files which are no BINs name too (compiled Lua scripts), as they fit their own stock
/// slot (`overrides::copy_in_place`): those files look there.
fn copies_for_fixed(input: &PlanInput, items: &[Item], cross: &HashMap<u64, RelocationReferrers>) -> Vec<StockWrite> {
    let slots: HashMap<u64, &StockSlot> =
        input.an.files.iter().filter_map(|f| Some((f.path_hash, f.own_slot.as_ref()?))).collect();
    items
        .par_iter()
        .filter(|it| cross.get(&it.path_hash).is_some_and(|r| !r.kept_original.is_empty()))
        .filter_map(|it| {
            let own = slots.get(&it.path_hash)?;
            let (bytes, level) = copy_in_place(input.index, &own.wad_rel, &own.entry, it.payload.bytes(input.loaded))?;
            Some(StockWrite {
                wad_rel: own.wad_rel.clone(),
                entry: own.entry,
                payload: Payload::Bytes(Arc::new(bytes)),
                slot_path: it.keys[0].1.clone().unwrap_or_else(|| format!("{:016x}", it.path_hash)),
                kind: WriteKind::InPlace,
                link: format!("in-place:{}", it.label),
                label: it.label.clone(),
                min_level: level,
            })
        })
        .collect()
}

/// The gate: every stock BIN that loads a relocated file's stock copy is rewritten (one of `bins`, or
/// replaced by the mod's own version). Returns the relocated files that files keeping the original also
/// name, with those files (non-BIN files, BINs loaded in other games too), but not for the files `copied`: there is no
/// original of them any more.
fn check_followed(
    items: &[Item],
    copied: &HashSet<u64>,
    cross: &HashMap<u64, RelocationReferrers>,
    bins: &[BinJob],
) -> Result<Vec<(String, Vec<String>)>> {
    let rewritten = slots_of(bins);
    let mut blocked: Vec<String> = Vec::new();
    let mut kept_original: Vec<(String, Vec<String>)> = Vec::new();
    for it in items {
        let Some(r) = cross.get(&it.path_hash) else { continue };
        let check = r.check(&rewritten);
        if !check.blockers.is_empty() {
            blocked.push(format!("{} ({})", it.label, check.blockers.join("; ")));
        }
        if !check.kept_original.is_empty() && !copied.contains(&it.path_hash) {
            kept_original.push((it.label.clone(), check.kept_original));
        }
    }
    if !blocked.is_empty() {
        bail!(SizeRefusal(unhandled_message(
            "files that do not fit their stock slot, named by a stock BIN that cannot be rewritten",
            &blocked
        )));
    }
    Ok(kept_original)
}

impl SkinItems {
    /// Fails (`UNHANDLED:`) when a file must move but something that names it cannot follow. `lossless`: no texture
    /// is written smaller than it is (`PlanEnv::lossless`).
    pub fn new(input: &PlanInput, lossless: bool) -> Result<SkinItems> {
        let (an, loaded) = (input.an, input.loaded);
        let stock = input.index.readers();
        let facts: Vec<Compared> =
            an.files.par_iter().map(|f| compare(f, &loaded.entries[f.entry].data, &stock)).collect();
        let Sorted { relocated: mut items, mut in_place, unchanged } = sort_files(input, &facts);
        let extra_stock = pull_referencing_banks(input, &mut items, &mut in_place)?;
        let mut bins = mod_bins(input);

        let targets: HashSet<u64> = items.iter().flat_map(|it| it.keys.iter().map(|k| k.0)).collect();
        // Hashes some rewritten BIN really references.
        let mut referenced: HashSet<u64> =
            an.bin_refs.values().flat_map(|info| info.hashes().intersection(&targets).copied()).collect();
        for b in bins.iter().filter(|b| b.stock) {
            referenced.extend(exact_refs(b.data.bytes(loaded), &targets));
        }
        let mut cross = HashMap::new();
        if !items.is_empty() {
            // Stock BINs that name a relocated file and load the copy it replaces: the champion's own
            // WADs, and every other WAD of the played game modes the referrer rule says follows the
            // move (`overrides::relocation_referrers_many`, as for the generic engine). A BIN that loads
            // it in some games only is not rewritten and keeps the original (a warning, like non-BIN
            // files that name it); one that must follow but cannot refuses the mod.
            cross = cross_refs(input, &facts, &extra_stock)?;
            let others: Vec<StockBinRef> =
                items.iter().filter_map(|it| cross.get(&it.path_hash)).flat_map(|r| r.rewrite.clone()).collect();
            for (job, hits) in stock_referrers(input, &targets, others, &slots_of(&bins))? {
                referenced.extend(hits);
                bins.push(job);
            }
        }
        check_reachable(an, &items, &facts, &referenced)?;
        let mut copied = copies_for_fixed(input, &items, &cross);
        let quality_matters = !copied.is_empty();
        if lossless {
            copied.clear();
        }
        let copies = copied.len();
        let copied_hashes: HashSet<u64> = copied.iter().map(|w| w.entry.path_hash).collect();
        in_place.append(&mut copied);
        let kept_original = check_followed(&items, &copied_hashes, &cross, &bins)?;
        load_around(input, &mut bins, &targets)?;
        let relocated = items.len();
        let items = merge_identical(items, loaded);
        Ok(SkinItems { items, relocated, in_place, unchanged, bins, copies, quality_matters, kept_original })
    }
}
