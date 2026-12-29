//! Placing what a UI part writes in the slots it is given.

use super::analyze::Analysis;
use super::fonts::FontSlot;
use super::{owner_list, BinUnit, FileUnit, Owner};
use crate::apply::pool_key;
use crate::files::norm_path;
use crate::formats::gamedata::list_lines;
use crate::formats::wad::TocEntry;
use crate::game::livecheck::is_boot_wad;
use crate::packing::fit::{
    bin_growth_upper_bound, fit, fit_slot, may_fit_tighter, Fit, NoFit, PayloadKind, PayloadSize, SlotDims, MAX_LEVEL,
    TIGHT_LEVEL,
};
use crate::packing::pack::PackItem;
use crate::packing::pathsynth::{content_suffix, short_link, RedirectJob, SlotRedirects, MAX_SYNTH_LEN};
use crate::packing::slotprep::{aligns, raw_slot_ok};
use crate::packing::stub::{needs_short_link, stub_for};
use crate::planning::overrides::{bank_id_map, with_bank_refs};
use crate::planning::stack_solver::pool::{PoolItem, SizeRefusal};
use crate::planning::stack_solver::view::PoolView;
use anyhow::{anyhow, bail, Result};
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use xxhash_rust::xxh3::xxh3_64;

/// What a write into a stock WAD is, for messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WriteKind {
    /// One-link PROP stub pointing at a BIN hosted in a container.
    Stub,
    /// Edited or rewritten BIN over its own stock slot.
    InPlaceBin,
    /// Mod file over the stock file it overrides.
    InPlaceFile,
    /// Mod font in an unused stock font slot.
    HostedFont,
}

/// One write into a stock (not replaced) game WAD.
pub(super) struct StockWrite {
    /// Game-relative path of the WAD (original case).
    pub(super) wad_rel: String,
    pub(super) entry: TocEntry,
    /// Final payload (before slot preparation).
    pub(super) data: Vec<u8>,
    pub(super) kind: PayloadKind,
    pub(super) what: WriteKind,
    /// What the slot holds afterwards (stub link / hosted path / label), recorded in the state.
    pub(super) link: String,
}

/// One write into a container slot.
pub(super) struct ContainerWrite {
    /// Pool key of the payload.
    pub(super) key: u64,
    /// The synthesized path BINs use for the slot (hash = `slot_hash`; a bank's ID comes from it).
    pub(super) slot_path: String,
    pub(super) slot_hash: u64,
    pub(super) data: Vec<u8>,
    pub(super) label: String,
}

/// Everything the part writes.
pub(super) struct UiPlan {
    pub(super) stock: Vec<StockWrite>,
    pub(super) slots: Vec<ContainerWrite>,
    /// Every payload that needs a container slot, for the solver.
    pub(super) items: Vec<PoolItem>,
    pub(super) summary: Vec<String>,
}

/// A BIN at its stock path after the font redirects.
struct StockBin<'a> {
    unit: &'a BinUnit,
    bytes: Vec<u8>,
    size: PayloadSize,
}

impl StockBin<'_> {
    /// Whether it fits every slot of its own when it has the size `size`.
    fn fits(&self, size: &PayloadSize) -> bool {
        self.unit.owners.iter().all(|(_, e)| fit(size, SlotDims::from(e)).is_ok())
    }
}

/// A file that needs a container slot.
struct Relocated<'a> {
    unit: &'a FileUnit,
    /// For a BIN: its bytes after the font redirects, with their size.
    bin: Option<(Vec<u8>, PayloadSize)>,
}

/// Place everything of `a`, what needs a container in the slots of `view`. `mounts`: the replaceable
/// mounts (normalized). Refused for size when some file has no slot.
pub(super) fn place(a: &Analysis, mounts: &HashSet<String>, view: &PoolView) -> Result<UiPlan> {
    let mut summary = a.summary.clone();
    let mut redirects = SlotRedirects::new(view.paths());
    let font_writes = host_fonts(a, mounts, &mut redirects, &mut summary)?;
    let bins: Vec<StockBin> = a
        .bins
        .par_iter()
        .map(|unit| {
            let (bytes, _) = redirects.rewrite(&unit.bytes)?;
            let size = measure_bin(&a.measured, &bytes, &unit.owners);
            Ok(StockBin { unit, bytes, size })
        })
        .collect::<Result<_>>()?;
    let mut relocated: Vec<Relocated> = a.relocs.iter().map(|unit| Relocated { unit, bin: None }).collect();
    relocated.extend(
        a.new_bins
            .par_iter()
            .map(|unit| {
                let (bytes, _) = redirects.rewrite(&unit.data)?;
                let size = PayloadSize::measure(&bytes);
                Ok(Relocated { unit, bin: Some((bytes, size)) })
            })
            .collect::<Result<Vec<_>>>()?,
    );

    let mut stock: Vec<StockWrite> = Vec::new();
    let mut hosted = Hosted::default();
    if relocated.is_empty() && bins.iter().all(|b| b.fits(&b.size)) {
        for b in &bins {
            push_in_place_bin(&mut stock, b.unit, &b.bytes, false)?;
        }
    } else {
        hosted = fill_slots(&relocated, &bins, &mut redirects, view, &mut summary)?;
        for b in &hosted.in_place {
            let (data, _) = redirects.rewrite(&b.unit.bytes)?;
            // Beyond the fonts, which are in stock slots, it now names files in containers.
            push_in_place_bin(&mut stock, b.unit, &data, data != b.bytes)?;
        }
    }
    let Hosted { mut slots, items, bins: hosted_bins, .. } = hosted;

    let stubs: Vec<Vec<StockWrite>> =
        hosted_bins.par_iter().map(|(unit, host)| stubs_for(unit, host)).collect::<Result<_>>()?;
    for ((unit, host), writes) in hosted_bins.iter().zip(stubs) {
        summary.push(format!("{} hosted at {host} (stub in {} WAD(s))", unit.label, writes.len()));
        stock.extend(writes);
    }
    for u in &a.in_place {
        stock.extend(u.stock_owners.iter().map(|(rel, e)| StockWrite {
            wad_rel: rel.clone(),
            entry: *e,
            data: u.data.clone(),
            kind: u.kind,
            what: WriteKind::InPlaceFile,
            link: u.label.clone(),
        }));
    }
    stock.extend(font_writes);

    // A relocated bank takes the ID of its new name: the mod's banks that load it by ID follow
    // (IDs are rewritten in place: sizes do not change; stock banks were checked by the analysis).
    let ids = bank_id_map(slots.iter().map(|w| (w.data.as_slice(), w.slot_path.as_str())));
    if !ids.is_empty() {
        for d in slots.iter_mut().map(|w| &mut w.data).chain(stock.iter_mut().map(|w| &mut w.data)) {
            if let Cow::Owned(v) = with_bank_refs(d, &ids) {
                *d = v;
            }
        }
        summary.push(format!("{} relocated Wwise bank ID(s) remapped in the mod's banks", ids.len()));
    }

    check_written_once(&stock)?;
    stock.sort_by_cached_key(|w| (w.wad_rel.to_ascii_lowercase(), w.entry.off));
    if slots.is_empty() && stock.is_empty() {
        bail!("game_data.yaml produced nothing to write");
    }
    Ok(UiPlan { stock, slots, items, summary })
}

/// Give every font of `a` that does not fit where it belongs an unused stock font slot: first one no
/// container could hide. The BINs that name it are redirected there.
fn host_fonts(
    a: &Analysis,
    mounts: &HashSet<String>,
    redirects: &mut SlotRedirects,
    summary: &mut Vec<String>,
) -> Result<Vec<StockWrite>> {
    let on_mount = |s: &FontSlot| s.owners.iter().any(|(r, _)| mounts.contains(&norm_path(r)));
    let mut fonts: Vec<&FileUnit> = a.fonts.iter().collect();
    fonts.sort_by(|x, y| y.data.len().cmp(&x.data.len()).then(x.hash.cmp(&y.hash)));
    let mut writes: Vec<StockWrite> = Vec::new();
    let mut used: HashSet<u64> = HashSet::new();
    let mut refused = Vec::new();
    for u in fonts {
        let fits = |s: &&FontSlot| {
            !used.contains(&s.hash) && s.owners.iter().all(|(_, e)| fit(&u.size, SlotDims::from(e)).is_ok())
        };
        let pick = a.font_slots.iter().filter(|s| !on_mount(s)).find(fits).or_else(|| a.font_slots.iter().find(fits));
        let Some(s) = pick else {
            refused.push(format!(
                "{} ({} B): no unused stock font slot of the font family fits it ({} candidate slot(s))",
                u.label,
                u.data.len(),
                a.font_slots.len()
            ));
            continue;
        };
        used.insert(s.hash);
        redirects.insert_path(u.hash, s.path.clone());
        writes.extend(s.owners.iter().map(|(rel, e)| StockWrite {
            wad_rel: rel.clone(),
            entry: *e,
            data: u.data.clone(),
            kind: u.kind,
            what: WriteKind::HostedFont,
            link: s.path.clone(),
        }));
        summary.push(format!("font {} hosted in unused font slot {} ({} WAD(s))", u.label, s.path, s.owners.len()));
    }
    if !refused.is_empty() {
        bail!(SizeRefusal(format!("font(s) cannot be placed:\n{}", list_lines(&refused, 20))));
    }
    Ok(writes)
}

/// Measure a BIN that keeps its stock path. Stock slots hold strongly compressed BINs, so the
/// default measuring level (3) rarely fits them; when compression is the only obstacle for its
/// own slots, measure again at level 19 and then at the aligner's strongest level (`fit` accepts any
/// level the aligner tries, see `fit::ALIGN_LEVELS`). Results are cached by content.
pub(super) fn measure_bin(cache: &Mutex<HashMap<u64, PayloadSize>>, bytes: &[u8], owners: &[Owner]) -> PayloadSize {
    let key = xxh3_64(bytes);
    if let Some(s) = cache.lock().unwrap().get(&key) {
        return *s;
    }
    let mut size = PayloadSize::measure(bytes);
    for level in [TIGHT_LEVEL, MAX_LEVEL] {
        let verdicts: Vec<Result<Fit, NoFit>> = owners.iter().map(|(_, e)| fit(&size, SlotDims::from(e))).collect();
        let compression_only = verdicts.iter().any(|v| v.is_err())
            && verdicts.iter().all(|v| matches!(v, Ok(_) | Err(NoFit::CompressedTooLarge { .. })));
        // The slowest level only when it can still help (a BIN going to a container has its tight size).
        let mut refused = owners.iter().zip(&verdicts).filter(|(_, v)| v.is_err());
        let hopeless = level == MAX_LEVEL && refused.any(|((_, e), _)| !may_fit_tighter(&size, SlotDims::from(e)));
        if !compression_only || hopeless {
            break;
        }
        size = PayloadSize::measure_at(bytes, level);
    }
    cache.lock().unwrap().insert(key, size);
    size
}

/// What goes to a container slot.
#[derive(Clone, Copy)]
enum Item<'x, 'a> {
    File(&'x Relocated<'a>),
    /// Leaves a stub in its own slots.
    Bin(&'x StockBin<'a>),
}

impl Item<'_, '_> {
    fn label(&self) -> &str {
        match self {
            Item::File(f) => &f.unit.label,
            Item::Bin(b) => &b.unit.label,
        }
    }

    fn pool_key(&self) -> u64 {
        match self {
            Item::File(f) => f.unit.hash,
            Item::Bin(b) => {
                let owner = b.unit.owners.first().map_or("", |(rel, _)| rel);
                pool_key(owner, b.unit.hash)
            }
        }
    }
}

/// What [`fill_slots`] did with the files it was given.
#[derive(Default)]
struct Hosted<'x, 'a> {
    slots: Vec<ContainerWrite>,
    /// The payloads of `slots` as the solver sees them.
    items: Vec<PoolItem>,
    /// BINs at stock paths now in a container, each with its path there.
    bins: Vec<(&'a BinUnit, String)>,
    /// BINs that fit their own slots.
    in_place: Vec<&'x StockBin<'a>>,
}

/// Put the files `relocated`, and those of `bins` that do not fit their own slots, in the slots of
/// `view`. `redirects` leads to them afterwards.
fn fill_slots<'x, 'a>(
    relocated: &[Relocated<'a>],
    bins: &'x [StockBin<'a>],
    redirects: &mut SlotRedirects,
    view: &PoolView,
    summary: &mut Vec<String>,
) -> Result<Hosted<'x, 'a>> {
    let mut out = Hosted::default();
    // Slots are named by synthesized paths of a fixed length: a BIN rewritten for the relocated files
    // grows by at most that much per reference.
    let moved: HashSet<u64> = relocated.iter().map(|r| r.unit.hash).collect();
    let grown = |bytes: &[u8], size: PayloadSize| {
        if moved.is_empty() {
            size
        } else {
            size.grown(bin_growth_upper_bound(bytes, &moved, MAX_SYNTH_LEN))
        }
    };
    let bin_sizes: Vec<PayloadSize> = bins.par_iter().map(|b| grown(&b.bytes, b.size)).collect();
    let path_of = |u: &FileUnit| u.label.contains('/').then(|| u.label.clone());
    // What needs a slot, with its size, whether an uncompressed slot can take it and whether the slot must
    // have a short link (`PackItem::short_link`).
    let mut items: Vec<(Item, PayloadSize, bool, bool)> = relocated
        .iter()
        .map(|f| match &f.bin {
            Some((bytes, size)) => (Item::File(f), grown(bytes, *size), false, false),
            None => (Item::File(f), f.unit.size, raw_slot_ok(&f.unit.data, path_of(f.unit).as_deref()), false),
        })
        .collect();
    for (b, size) in bins.iter().zip(bin_sizes) {
        if b.fits(&size) {
            out.in_place.push(b);
        } else {
            let mut short = false;
            for (_, e) in owners_for(b.unit, true)? {
                short |= needs_short_link(e, &b.unit.bytes, &b.unit.label)?;
            }
            items.push((Item::Bin(b), size, false, short));
        }
    }
    let packed: Vec<(u64, PackItem)> = items
        .iter()
        .map(|&(item, size, raw_allowed, short_link)| {
            (item.pool_key(), PackItem { key: 0, size, prefer_raw: false, raw_allowed, short_link })
        })
        .collect();
    out.items = items
        .iter()
        .map(|&(item, size, raw_allowed, short_link)| PoolItem {
            key: item.pool_key(),
            label: item.label().to_string(),
            size: size.into(),
            raw_allowed,
            splittable: false,
            short_link,
        })
        .collect();

    let mut used = vec![false; view.slots.slots.len()];
    let (at, left) = view.place(&packed, &mut used, &|_, _| false);
    if !left.is_empty() {
        let lines: Vec<String> = left.iter().map(|(i, why)| format!("{}: {why}", items[*i].0.label())).collect();
        bail!(SizeRefusal(format!(
            "{} of the {} relocated file(s) and hosted BIN(s) of this UI mod do not fit: no container slot can take them:\n{}",
            left.len(),
            items.len(),
            list_lines(&lines, 5)
        )));
    }
    // Each item with its slot.
    let placed: Vec<(Item, usize)> = items.iter().zip(at).map(|((item, ..), k)| (*item, k.expect("placed"))).collect();
    let mut jobs: Vec<RedirectJob> = Vec::new();
    let mut bin_slots: Vec<(u64, String)> = Vec::new();
    let mut short_paths: HashMap<u64, String> = HashMap::new();
    for ((item, k), (.., short)) in placed.iter().zip(&items) {
        let slot_hash = view.slot_hash(*k);
        match item {
            Item::File(f) => {
                let default_suffix = if f.bin.is_some() { ".bin".to_string() } else { content_suffix(&f.unit.data) };
                jobs.push(RedirectJob { keys: vec![(f.unit.hash, path_of(f.unit))], slot_hash, default_suffix });
            }
            Item::Bin(_) => match short_link(slot_hash).filter(|_| *short) {
                Some(link) => drop(short_paths.insert(slot_hash, link)),
                None => bin_slots.push((slot_hash, ".bin".to_string())),
            },
        }
    }
    let bin_paths = view.paths().get_all(&bin_slots)?;
    redirects.extend(&jobs)?;
    let redirects = &*redirects;

    // The final payloads, those rewritten checked against their slots.
    out.slots = placed
        .par_iter()
        .map(|(item, k)| {
            let (slot, slot_hash) = (&view.slots.slots[*k], view.slot_hash(*k));
            let label = item.label().to_string();
            let (slot_path, source, is_bin) = match item {
                Item::File(f) => {
                    let path = redirects.map.get(&f.unit.hash).ok_or_else(|| anyhow!("no redirect for {label}"))?;
                    (path.clone(), &f.unit.data, f.bin.is_some())
                }
                Item::Bin(b) => {
                    let path =
                        short_paths.get(&slot_hash).unwrap_or_else(|| &bin_paths[&(slot_hash, ".bin".to_string())]);
                    (path.clone(), &b.unit.bytes, true)
                }
            };
            let data = if is_bin {
                let data = redirects.rewrite(source)?.0;
                verify_fit(&data, SlotDims::from(slot), slot_hash, &slot_path, &label, &slot.p)?;
                data
            } else {
                source.clone()
            };
            Ok(ContainerWrite { key: item.pool_key(), slot_path, slot_hash, data, label })
        })
        .collect::<Result<_>>()?;
    for ((item, k), w) in placed.iter().zip(&out.slots) {
        match item {
            Item::File(f) => summary.push(format!(
                "{} {} relocated to container slot {} as {}",
                if f.bin.is_some() { "mod BIN" } else { "file" },
                w.label,
                view.slots.slots[*k].p,
                w.slot_path
            )),
            Item::Bin(b) => out.bins.push((b.unit, w.slot_path.clone())),
        }
    }
    Ok(out)
}

/// The writes that make every WAD holding `unit` lead to its copy at `host`.
fn stubs_for(unit: &BinUnit, host: &str) -> Result<Vec<StockWrite>> {
    owners_for(unit, true)?
        .into_iter()
        .map(|(rel, e)| {
            let stub = stub_for(host, e, &unit.bytes);
            verify_fit(&stub, SlotDims::from(e), e.path_hash, host, &format!("stub for {}", unit.label), rel)?;
            Ok(StockWrite {
                wad_rel: rel.clone(),
                entry: *e,
                data: stub,
                kind: PayloadKind::Prop,
                what: WriteKind::Stub,
                link: host.to_string(),
            })
        })
        .collect()
}

/// The owners of `u` to write a payload into: all of them, except, when the payload needs a
/// container (a stub, or paths redirected into one), the startup WAD
/// (`livecheck::is_boot_wad`): the game reads it before any container is mounted. Its copy stays
/// stock; the later-mounted owners serve the path once everything is mounted. Fails when the
/// startup WAD is the only owner.
fn owners_for(u: &BinUnit, needs_container: bool) -> Result<Vec<&Owner>> {
    if !needs_container {
        return Ok(u.owners.iter().collect());
    }
    let later: Vec<&Owner> = u.owners.iter().filter(|(rel, _)| !is_boot_wad(rel)).collect();
    if later.is_empty() {
        bail!(
            "UNHANDLED: {} exists only in the startup WAD ({}), which the game reads before any container is mounted; it cannot point into a container",
            u.label,
            owner_list(&u.owners, ", ")
        );
    }
    Ok(later)
}

fn push_in_place_bin(stock: &mut Vec<StockWrite>, u: &BinUnit, data: &[u8], redirected: bool) -> Result<()> {
    for (rel, e) in owners_for(u, redirected)? {
        verify_fit(data, SlotDims::from(e), e.path_hash, &u.label, &u.label, rel)?;
        stock.push(StockWrite {
            wad_rel: rel.clone(),
            entry: *e,
            data: data.to_vec(),
            kind: PayloadKind::detect(data),
            what: WriteKind::InPlaceBin,
            link: u.label.clone(),
        });
    }
    Ok(())
}

/// Exact check of a final payload against its slot (the plan used upper bounds; this catches a
/// bound that was too small before anything is built). `path_hash`/`slot_path`: the slot's path hash
/// and the name the real write passes to `prepare_for_slot`, so that the probe below pads and
/// retargets like the write.
fn verify_fit(data: &[u8], dims: SlotDims, path_hash: u64, slot_path: &str, label: &str, place: &str) -> Result<()> {
    let r = fit_slot(data, dims);
    // One slot: when only the (pessimistic) compressed estimate refuses, the real aligner decides.
    if matches!(r, Err(NoFit::CompressedTooLarge { .. })) && aligns(data, dims, path_hash, slot_path) {
        return Ok(());
    }
    r.map(|_| ())
        .map_err(|e| anyhow!("{label} does not fit {place} (usz {} csz {} type {}): {e}", dims.usz, dims.csz, dims.typ))
}

/// One write per stock entry. (That none is inside a WAD a container replaces is the solver's rule,
/// checked again before writing: `wads_with_patched_slots`.)
fn check_written_once(stock: &[StockWrite]) -> Result<()> {
    let mut seen: HashMap<(String, u64), WriteKind> = HashMap::new();
    let mut clashes = Vec::new();
    for w in stock {
        if let Some(prev) = seen.insert((w.wad_rel.to_ascii_lowercase(), w.entry.path_hash), w.what) {
            clashes
                .push(format!("{} [{:016x}] written twice ({prev:?} and {:?})", w.wad_rel, w.entry.path_hash, w.what));
        }
    }
    if !clashes.is_empty() {
        bail!("conflicting writes:\n{}", list_lines(&clashes, 20));
    }
    Ok(())
}
