//! The best-fit packer of every applier, and what may be written into a container at all.
//!
//! [`pack`] places payloads into container slots. Whether one fits is decided by [`crate::packing::fit`]
//! alone: a placement made here is one `slotprep::prepare_for_slot` can carry out.
//!
//! A slot's own name does not matter: the engine only hashes the strings BINs give it, so any free
//! type-3 or type-0 slot can hold any asset; callers reference it through a synthesized path
//! (`pathsynth`) with the asset's real extension, or through the slot hash for `KIND_FILE` fields.
//! The storage type does matter: type-0 (raw) slots only take formats whose raw rules `slotprep`
//! implements ([`PackItem::raw_allowed`], checked again by `fit::fit_t0`).
//!
//! Placement order:
//! 1. items with `prefer_raw` (large/incompressible audio): smallest fitting type-0 slot, else best
//!    type-3 slot;
//! 2. all other items: best type-3 slot, else (if `raw_allowed`) smallest fitting type-0 slot.
//!
//! Within each group items go largest first. "Best" type-3 slot = least waste, where
//! `waste = spare compressed bytes + spare decoded bytes / 4`.
//!
//! A slot whose path the engine opens by a name it builds itself is never written ([`engine_probed`]).

use crate::catalog::{Catalog, ContainerSlot};
use crate::formats::wad::{TYPE_RAW, TYPE_ZSTD};
use crate::game::index::GameIndex;
use crate::packing::fit::{fit, fit_t0, fit_t3_with_budget, Fit, PayloadSize, SlotDims, SKIPPABLE_HEADER};
use crate::packing::pathsynth::has_short_link;
use crate::packing::xxh3_align::prefix_budget;

/// One payload to place.
#[derive(Debug, Clone)]
pub struct PackItem {
    /// Caller's identifier (e.g. the asset's path hash); echoed in the result.
    pub key: u64,
    /// Measured size (see [`PayloadSize::measure`]; use [`PayloadSize::grown`] for BINs whose
    /// paths will be rewritten after packing).
    pub size: PayloadSize,
    /// Try type-0 (raw) slots first (large or incompressible audio).
    pub prefer_raw: bool,
    /// May use a type-0 slot at all (`slotprep::raw_slot_ok`: the format states its own sizes;
    /// `fit` additionally requires a raw-safe payload kind).
    pub raw_allowed: bool,
    /// Only a slot with a short link will do (`pathsynth::short_link`): the stub that leads there has no room
    /// for another one (`packing::stub`).
    pub short_link: bool,
}

impl PackItem {
    /// Whether the name of slot `hash` will do.
    pub fn takes_name(&self, hash: u64) -> bool {
        !self.short_link || has_short_link(hash)
    }
}

/// One placement.
#[derive(Debug, Clone)]
pub struct Assignment {
    /// The item's key.
    pub key: u64,
    /// Index of the slot in the `slots` slice given to [`pack`].
    pub slot_index: usize,
    /// Slot path (catalog plaintext).
    pub slot_path: String,
    /// Slot path hash.
    pub slot_hash: u64,
}

/// An item that could not be placed.
#[derive(Debug, Clone)]
pub struct Unfitted {
    /// The item's key.
    pub key: u64,
    /// Human-readable reason.
    pub reason: String,
}

/// Result of [`pack`].
#[derive(Debug, Clone, Default)]
pub struct PackResult {
    /// Placements, in placement order.
    pub assignments: Vec<Assignment>,
    /// Items without a slot.
    pub unfitted: Vec<Unfitted>,
}

impl PackResult {
    /// True if every item was placed.
    pub fn fits(&self) -> bool {
        self.unfitted.is_empty()
    }
}

struct SlotRef<'a> {
    idx: usize,
    slot: &'a ContainerSlot,
    hash: u64,
    /// `prefix_budget(csz)` for type-3 slots (computed once per pack call).
    budget: u64,
}

/// A best-fit candidate this close to perfect ends the search.
const GOOD_ENOUGH_WASTE: u64 = 512;

/// Place `items` into `slots` (a container's catalog slots). Only slots of type 0 or 3 for which
/// `usable` returns true are considered (e.g. safe, not used by another mod). Each slot takes
/// at most one item.
pub fn pack(items: &[PackItem], slots: &[ContainerSlot], usable: impl Fn(&ContainerSlot) -> bool) -> PackResult {
    let mut t3: Vec<SlotRef> = Vec::new();
    let mut t0: Vec<SlotRef> = Vec::new();
    for (idx, slot) in slots.iter().enumerate() {
        if !matches!(slot.t, TYPE_RAW | TYPE_ZSTD) || !usable(slot) {
            continue;
        }
        let Some(hash) = slot.hash() else { continue };
        if slot.t == TYPE_ZSTD {
            t3.push(SlotRef { idx, slot, hash, budget: prefix_budget(slot.c as usize) as u64 });
        } else {
            t0.push(SlotRef { idx, slot, hash, budget: 0 });
        }
    }
    t3.sort_by_key(|r| (r.budget, r.slot.u));
    t0.sort_by_key(|r| r.slot.u);
    let mut used3 = vec![false; t3.len()];
    let mut used0 = vec![false; t0.len()];

    let mut order: Vec<&PackItem> = items.iter().collect();
    order.sort_by(|a, b| {
        b.prefer_raw
            .cmp(&a.prefer_raw)
            .then_with(|| {
                if a.prefer_raw {
                    b.size.exact.raw_len.cmp(&a.size.exact.raw_len)
                } else {
                    b.size.exact.zstd_len.cmp(&a.size.exact.zstd_len)
                }
            })
            .then(b.size.exact.raw_len.cmp(&a.size.exact.raw_len))
            .then(a.key.cmp(&b.key))
    });

    let mut res = PackResult::default();
    for it in order {
        let placed = if it.prefer_raw {
            best_t0(it, &t0, &used0).or_else(|| best_t3(it, &t3, &used3))
        } else {
            best_t3(it, &t3, &used3).or_else(|| if it.raw_allowed { best_t0(it, &t0, &used0) } else { None })
        };
        match placed {
            Some((i, fit)) => {
                let (refs, used) = if fit.typ == TYPE_ZSTD { (&t3, &mut used3) } else { (&t0, &mut used0) };
                used[i] = true;
                let r = &refs[i];
                res.assignments.push(Assignment {
                    key: it.key,
                    slot_index: r.idx,
                    slot_path: r.slot.p.clone(),
                    slot_hash: r.hash,
                });
            }
            None => res.unfitted.push(Unfitted { key: it.key, reason: explain(it, &t3, &used3, &t0, &used0) }),
        }
    }
    res
}

fn best_t3(it: &PackItem, t3: &[SlotRef], used: &[bool]) -> Option<(usize, Fit)> {
    // A slot can only fit if its budget holds the smallest frame we could need (any form, any
    // zstd tier).
    let padded_min = it
        .size
        .padded
        .map_or(u64::MAX, |f| f.zstd_by_tier.iter().copied().filter(|&z| z > 0).min().unwrap_or(f.zstd_len));
    let min_z = it.size.exact.zstd_len.min(padded_min);
    let max_raw = it.size.exact.raw_len.max(it.size.padded.map(|f| f.raw_len).unwrap_or(0));
    let start = t3.partition_point(|r| r.budget < min_z + SKIPPABLE_HEADER);
    let mut best: Option<(usize, Fit, u64)> = None;
    for (i, r) in t3.iter().enumerate().skip(start) {
        if used[i] {
            continue;
        }
        // waste >= spare decoded bytes / 4: skip slots that can't beat the best without fitting.
        if let Some((_, _, w)) = best {
            if r.slot.u.saturating_sub(max_raw) / 4 >= w {
                continue;
            }
        }
        let Ok(f) = fit_t3_with_budget(&it.size, r.slot.u, r.slot.c, r.budget) else { continue };
        if !it.takes_name(r.hash) {
            continue;
        }
        let waste = f.slack() + f.pad_bytes / 4;
        if best.as_ref().is_none_or(|b| waste < b.2) {
            best = Some((i, f, waste));
            if waste < GOOD_ENOUGH_WASTE {
                break;
            }
        }
    }
    best.map(|(i, f, _)| (i, f))
}

fn best_t0(it: &PackItem, t0: &[SlotRef], used: &[bool]) -> Option<(usize, Fit)> {
    let start = t0.partition_point(|r| r.slot.u <= it.size.exact.raw_len);
    for (i, r) in t0.iter().enumerate().skip(start) {
        if used[i] {
            continue;
        }
        if let Some(f) = fit_t0(&it.size, r.slot.u).ok().filter(|_| it.takes_name(r.hash)) {
            return Some((i, f));
        }
    }
    None
}

fn explain(it: &PackItem, t3: &[SlotRef], used3: &[bool], t0: &[SlotRef], used0: &[bool]) -> String {
    let free3: Vec<&SlotRef> =
        t3.iter().zip(used3).filter(|(r, u)| !**u && it.takes_name(r.hash)).map(|(r, _)| r).collect();
    let free0: Vec<&SlotRef> = if it.prefer_raw || it.raw_allowed {
        t0.iter().zip(used0).filter(|(r, u)| !**u && it.takes_name(r.hash)).map(|(r, _)| r).collect()
    } else {
        Vec::new()
    };
    let p = &it.size;
    let mut why = format!(
        "{:?} payload ({} B, zstd {} B{}): ",
        p.kind,
        p.exact.raw_len,
        p.exact.zstd_len,
        if it.prefer_raw || it.raw_allowed { "" } else { ", type-3 slots only" }
    );
    if it.short_link {
        why.push_str("only slots with a short link; ");
    }
    if free3.is_empty() && free0.is_empty() {
        why.push_str("no free usable slot left");
        return why;
    }
    // Report the reason given by the largest free slot of each type.
    let mut parts = Vec::new();
    let verdict = |s: &ContainerSlot| match fit(p, SlotDims::from(s)) {
        Err(e) => e.to_string(),
        Ok(_) => "fits (packer bug: it should have been chosen)".to_string(),
    };
    if let Some(r) = free3.iter().max_by_key(|r| (r.slot.c, r.slot.u)) {
        parts.push(format!(
            "{} free t3 slots, largest ({} usz {} csz {}): {}",
            free3.len(),
            r.slot.p,
            r.slot.u,
            r.slot.c,
            verdict(r.slot)
        ));
    }
    if let Some(r) = free0.iter().max_by_key(|r| r.slot.u) {
        parts.push(format!(
            "{} free t0 slots, largest ({} usz {}): {}",
            free0.len(),
            r.slot.p,
            r.slot.u,
            verdict(r.slot)
        ));
    }
    why.push_str(&parts.join("; "));
    why
}

/// Paths the engine opens by a name it builds itself (from the map id, the game mode, a WAD name)
/// and loads when present: no installed WAD has to hold them for the engine to read them, so looking for
/// an owner cannot tell. A container slot at such a path must never receive our bytes (the engine would
/// read them as that file). `(substring of the lowercase path, why)`. Engine-level only, never per mod.
const ENGINE_PROBED: &[(&str, &str)] = &[
    // `levels/<map>/aipath[_<mode>].aimesh_ngrid`
    (".aimesh_ngrid", "navigation grid the map loader opens for the map and game mode being played"),
    // `levels/<map>/scene/navmeshmask[_<mode>].dds`
    ("navmeshmask", "navigation mesh mask the map loader opens for the map and game mode"),
    ("milkshake", "map environment variant (geometry/materials/textures) chosen by the game mode"),
    // `objectcfg_<mode>.cfgbin`, `particles_<mode>.inibin`...
    (".cfgbin", "legacy binary config opened by a constructed name"),
    (".inibin", "legacy binary config opened by a constructed name"),
    // `data/final/<wad path>.wad.legacydirlistinfo`
    (".legacydirlistinfo", "per-WAD directory listing named after a WAD file"),
];

/// Why the engine may open `path` by a name it builds itself (see [`ENGINE_PROBED`]).
pub fn engine_probed(path: &str) -> Option<&'static str> {
    let low = path.replace('\\', "/").to_ascii_lowercase();
    ENGINE_PROBED.iter().find(|(pat, _)| low.contains(pat)).map(|(_, why)| *why)
}

/// May a container slot be written? (decided by `game::livecheck`.) A path that a WAD mounted before the
/// container holds is served from that WAD, one in a WAD mounted after it would be shadowed by ours;
/// neither is acceptable, whatever the match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotUse {
    /// No installed WAD (outside the excluded ones) has the path, and the engine does not probe it.
    Free,
    /// Never write it; why (the WAD that holds the path, or the engine-probed reason).
    Forbidden(String),
}

/// True for game-mode map WADs: `DATA/FINAL/Maps/Shipping/Map<digits>…` (any suffix, locale or not).
pub fn is_mode_map_wad(rel: &str) -> bool {
    let low = rel.replace('\\', "/").to_ascii_lowercase();
    let Some(file) = low.strip_prefix("data/final/maps/shipping/") else {
        return false;
    };
    let b = file.as_bytes();
    b.len() > 3 && file.starts_with("map") && b[3].is_ascii_digit()
}

/// Installed WADs whose content is currently a catalog container from another location
/// (i.e. a container mounted there): same file size as the container, every catalog slot hash
/// present in the installed TOC, and the container's own path is not this WAD's path (an
/// unchanged VO WAD can be byte-identical to its own old-patch container; that is stock).
/// Returns `(Game-relative path, container id)`. Their TOCs say nothing about the stock game, so
/// callers should exclude them from ownership queries.
pub fn detect_mounted_containers(index: &GameIndex, catalog: &Catalog) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for w in index.wads() {
        let rel_low = w.rel.to_ascii_lowercase();
        for c in catalog.wads.iter().filter(|c| c.size_bytes == w.size) {
            let own = format!("data/final/{}", c.wad_path.replace('\\', "/").to_ascii_lowercase());
            if own == rel_low {
                continue;
            }
            let Ok(toc) = index.toc(&w.rel) else { continue };
            let all = c.slots.iter().all(|s| s.hash().is_some_and(|h| toc.contains(h)));
            if all {
                out.push((w.rel.clone(), c.id.clone()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packing::fit::{PayloadKind, PayloadSize};

    fn slot(p: &str, h: u64, t: u8, u: u64, c: u64) -> ContainerSlot {
        ContainerSlot { p: p.to_string(), h: format!("{h:016x}"), t, u, c }
    }

    fn item(key: u64, kind: PayloadKind, raw: u64, z: u64) -> PackItem {
        PackItem {
            key,
            size: PayloadSize::estimate(kind, raw, z),
            prefer_raw: false,
            raw_allowed: false,
            short_link: false,
        }
    }

    #[test]
    fn best_fit_any_slot_name() {
        // Slot names do not matter: a texture may take a `.bin` slot, a WPK an events-bank slot.
        let slots = vec![
            slot("a/big.bin", 1, 3, 200_000, 100_000),
            slot("a/small.skn", 2, 3, 20_000, 6_000),
            slot("a/mid.bin", 3, 3, 50_000, 30_000),
            slot("a/x_events.bnk", 4, 3, 50_000, 30_000),
            slot("a/raw.dds", 5, 0, 100_000, 100_000),
        ];
        let items = vec![
            item(10, PayloadKind::Dds, 10_000, 4_000),
            item(11, PayloadKind::Prop, 30_000, 10_000),
            PackItem { prefer_raw: true, raw_allowed: true, ..item(12, PayloadKind::Generic, 80_000, 79_000) },
        ];
        let r = pack(&items, &slots, |_| true);
        assert!(r.fits(), "{:?}", r.unfitted);
        let by_key = |k: u64| r.assignments.iter().find(|a| a.key == k).unwrap();
        assert_eq!(by_key(10).slot_path, "a/small.skn"); // tightest slot, whatever its name
        assert!(["a/mid.bin", "a/x_events.bnk"].contains(&by_key(11).slot_path.as_str()));
        assert_eq!(by_key(12).slot_path, "a/raw.dds");

        // Unusable slots are ignored; a reason is given.
        let r2 = pack(&items[..1], &slots, |s| s.t == 0);
        assert!(!r2.fits());
        assert!(r2.unfitted[0].reason.contains("no free usable slot"), "{}", r2.unfitted[0].reason);

        // Too large for every slot: the largest slot's refusal is reported.
        let huge = vec![item(20, PayloadKind::Dds, 300_000, 290_000)];
        let r3 = pack(&huge, &slots, |_| true);
        assert!(r3.unfitted[0].reason.contains("a/big.bin"), "{}", r3.unfitted[0].reason);

        // Raw slots only when allowed.
        let r4 = pack(&[item(30, PayloadKind::Generic, 90_000, 89_000)], &slots, |s| s.t == 0);
        assert!(!r4.fits());
    }

    #[test]
    fn pruning_uses_smallest_tier() {
        // Data made of 4-byte words + 1 random byte compresses very differently in zstd's
        // parameter tiers (minimum match length 4 vs 5). A slot in the cheapest tier must be
        // found even though the max-over-tiers estimate would not fit it.
        let mut st = 0x1234_5678u32;
        let mut rnd = || {
            st = st.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (st >> 16) as u8
        };
        let words: Vec<[u8; 4]> = (0..64).map(|_| [rnd(), rnd(), rnd(), rnd()]).collect();
        let mut data = Vec::new();
        while data.len() < 100_000 {
            let w = words[(rnd() % 64) as usize];
            data.extend_from_slice(&w);
            data.push(rnd());
        }
        data.truncate(100_000);
        let size = PayloadSize::measure(&data);
        let p = size.padded.unwrap();
        let (tier, lo) =
            p.zstd_by_tier.iter().copied().enumerate().filter(|&(_, z)| z > 0).min_by_key(|&(_, z)| z).unwrap();
        let usz = [12_000u64, 120_000, 200_000, 300_000][tier];
        // pack must agree with fit for every csz around the threshold.
        let mut agreed_fits = 0;
        for csz in (lo..p.zstd_len + 2_000).step_by(97) {
            let slots = vec![slot("a/x.bin", 1, 3, usz, csz)];
            let it = PackItem { key: 1, size, prefer_raw: false, raw_allowed: false, short_link: false };
            let direct = fit(&it.size, SlotDims::from(&slots[0]));
            let r = pack(&[it], &slots, |_| true);
            assert_eq!(r.fits(), direct.is_ok(), "csz {csz}: {direct:?} {:?}", r.unfitted);
            agreed_fits += r.fits() as usize;
        }
        assert!(agreed_fits > 0);
    }

    #[test]
    fn one_item_per_slot() {
        let slots = vec![slot("a/one.tex", 1, 3, 50_000, 30_000)];
        let items = vec![item(1, PayloadKind::Dds, 10_000, 5_000), item(2, PayloadKind::Dds, 10_000, 5_000)];
        let r = pack(&items, &slots, |_| true);
        assert_eq!(r.assignments.len(), 1);
        assert_eq!(r.unfitted.len(), 1);
    }

    #[test]
    fn engine_probed_paths() {
        for p in [
            "levels/map11/aipath.aimesh_ngrid",
            "levels/map11/aipath_trials.aimesh_ngrid",
            "levels/map11/scene/navmeshmask_siege.dds",
            "levels/map11/info/grasstint_srx.milkshake_env.dds",
            "levels/map11/scene/cfg/objectcfg_urf.cfgbin",
            "levels/map11/particles.inibin",
            "data/final/maps/shipping/map11levels.wad.legacydirlistinfo",
        ] {
            assert!(engine_probed(p).is_some(), "{p}");
        }
        for p in [
            "assets/sounds/wwise2016/vo/en_us/shared/x_audio.wpk",
            "levels/map11/info/2dlevelminimap.dds",
            "0123456789abcdef",
        ] {
            assert!(engine_probed(p).is_none(), "{p}");
        }
    }

    #[test]
    fn mode_map_detection() {
        assert!(is_mode_map_wad("DATA/FINAL/Maps/Shipping/Map22.fr_FR.wad.client"));
        assert!(is_mode_map_wad("data/final/maps/shipping/map11levels.wad.client"));
        assert!(!is_mode_map_wad("DATA/FINAL/Maps/Shipping/Common.wad.client"));
        assert!(!is_mode_map_wad("DATA/FINAL/TFTSet13.wad.client"));
        assert!(!is_mode_map_wad("DATA/FINAL/Global.wad.client"));
    }

    #[test]
    fn an_item_that_needs_a_short_link_gets_a_slot_that_has_one() {
        let with_hash =
            |hash: u64, c: u64| ContainerSlot { p: String::new(), h: format!("{hash:016x}"), t: 3, u: 50_000, c };
        // The first slot is the better fit, but no short path leads to it.
        let none = (1..).find(|&h| !has_short_link(h)).unwrap();
        let short = crate::formats::wad::path_hash("abcdefghij.bin");
        let slots = [with_hash(none, 20_000), with_hash(short, 40_000)];
        let plain = item(1, PayloadKind::Prop, 40_000, 5_000);
        let needy = PackItem { key: 2, short_link: true, ..plain.clone() };
        assert_eq!(pack(std::slice::from_ref(&plain), &slots, |_| true).assignments[0].slot_hash, none);
        assert_eq!(pack(std::slice::from_ref(&needy), &slots, |_| true).assignments[0].slot_hash, short);
        let r = pack(std::slice::from_ref(&needy), &slots[..1], |_| true);
        assert!(!r.fits() && r.unfitted[0].reason.contains("short link"), "{:?}", r.unfitted);
    }
}
