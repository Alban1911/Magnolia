//! What a skin writes, whatever containers are mounted: the files that stay in place, the files
//! that need a container slot, and the BINs to rewrite for them.

use super::around::load_around;
use super::*;
use crate::files::norm_path;
use crate::formats::textures::lossless_shrink_for_slot;
use crate::game::index::{Readers, StockBinRef};
use crate::packing::fit::{NoFit, PayloadKind};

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

/// What the stock files of the played modes that name each claimed non-BIN file with a stock copy
/// that does not stay in place mean for its relocation, by path hash
/// (`overrides::relocation_referrers_many`: the same search and rule as the generic engine). Files
/// without a stock slot have no stock copy any stock file could load: only the mod's BINs name them.
fn cross_refs(input: &PlanInput, facts: &[Compared]) -> Result<HashMap<u64, RelocationReferrers>> {
    let mut files: Vec<(u64, String, Vec<u64>)> = Vec::new();
    for (f, facts) in input.an.files.iter().zip(facts) {
        let (Some(s), Compared::Differs { in_place: None, .. }) = (&f.own_slot, facts) else { continue };
        let mut keys = vec![f.path_hash];
        keys.extend(f.localized_refs.iter().map(|r| r.0).filter(|h| *h != f.path_hash));
        files.push((f.path_hash, s.wad_rel.clone(), keys));
    }
    let env = PlanEnv::new(input.index, &input.live.locale, input.live.not_stock.clone());
    let query: Vec<(&str, &[u64])> = files.iter().map(|(_, w, k)| (w.as_str(), k.as_slice())).collect();
    let found =
        relocation_referrers_many(&env, &query).context("cannot search the files that name the relocated files")?;
    Ok(files.into_iter().map(|f| f.0).zip(found).collect())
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
        });
    }
    out
}

/// The claimed mod BINs, and a copy of the stock skin BIN they link to, if they do.
fn mod_bins(input: &PlanInput) -> Vec<BinJob> {
    let an = input.an;
    let mut bins: Vec<BinJob> = Vec::new();
    for f in an.files.iter().filter(|f| f.is_bin) {
        let label = input.label(f.path_hash);
        bins.push(BinJob {
            data: Payload::Mod(f.entry),
            path_hash: f.path_hash,
            own: f.own_slot.clone(),
            stock: false,
            label: if f.entry == an.chosen_entry { format!("{label} (as skin{}.bin)", an.skin_id) } else { label },
        });
    }
    // The mod's skin BIN replaces the stock BIN of the user's skin slot. If a claimed BIN links
    // that stock BIN by its own path (a mod skin ported from that skin), keep a hosted copy of
    // the stock BIN and point those references at it: otherwise they would resolve to our stub.
    let slot = &an.stock_skin_slot;
    let stock_hash = slot.entry.path_hash;
    if input.loaded.entries[an.chosen_entry].path_hash != stock_hash && an.live_stock_bins.contains(&stock_hash) {
        if let Some(data) = stock_bin(input.index, &slot.wad_rel, &slot.entry) {
            bins.push(BinJob {
                data: Payload::Bytes(data),
                path_hash: stock_hash,
                own: None,
                stock: true,
                label: format!("{} (stock copy linked by the mod)", input.label(stock_hash)),
            });
        }
    }
    bins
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

/// The gate: every stock BIN that loads a relocated file's stock copy is rewritten (one of `bins`, or
/// replaced by the mod's own version). Returns the relocated files that files keeping the original also
/// name, with those files (non-BIN files, BINs loaded in other games too).
fn check_followed(
    items: &[Item],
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
        if !check.kept_original.is_empty() {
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
    /// Fails (`UNHANDLED:`) when a file must move but something that names it cannot follow.
    pub fn new(input: &PlanInput) -> Result<SkinItems> {
        let (an, loaded) = (input.an, input.loaded);
        let stock = input.index.readers();
        let facts: Vec<Compared> =
            an.files.par_iter().map(|f| compare(f, &loaded.entries[f.entry].data, &stock)).collect();
        let Sorted { relocated: items, in_place, unchanged } = sort_files(input, &facts);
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
            cross = cross_refs(input, &facts)?;
            let others: Vec<StockBinRef> =
                items.iter().filter_map(|it| cross.get(&it.path_hash)).flat_map(|r| r.rewrite.clone()).collect();
            for (job, hits) in stock_referrers(input, &targets, others, &slots_of(&bins))? {
                referenced.extend(hits);
                bins.push(job);
            }
        }
        check_reachable(an, &items, &facts, &referenced)?;
        let kept_original = check_followed(&items, &cross, &bins)?;
        load_around(input, &mut bins, &targets)?;
        let relocated = items.len();
        Ok(SkinItems { items: merge_identical(items, loaded), relocated, in_place, unchanged, bins, kept_original })
    }
}
