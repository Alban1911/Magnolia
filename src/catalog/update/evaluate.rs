//! Checking one candidate container: what it breaks at each replaceable mount, and its usable slots.

use super::live::{LiveSide, WadRole};
use crate::files::norm_path;
use crate::formats::wad::{Toc, TocEntry, TYPE_RAW, TYPE_ZSTD};
use crate::game::livecheck::{self, Finding, GameMode, Validity};
use crate::packing::pack::engine_probed;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Validity of a candidate at one replaceable mount.
#[derive(Debug)]
pub(super) struct TargetResult {
    pub(super) target: String,
    /// Nothing breaks in an enabled mode and the container has a usable slot.
    pub(super) valid: bool,
    /// Why it is not valid (what breaks in an enabled mode; no usable slot).
    pub(super) reasons: Vec<String>,
    /// Disabled modes something breaks in here (only those).
    pub(super) breaks: Vec<GameMode>,
    /// Every finding, with the modes it breaks (`livecheck::container_findings`).
    pub(super) findings: Vec<Finding>,
}

/// Why type-0/3 entries are not usable slots.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SlotSkips {
    /// Path hash present in an installed WAD mounted in an enabled mode, or in a champion WAD.
    pub in_install: usize,
    /// Duplicate flag set or chunk offset shared with another entry.
    pub shared_chunk: usize,
    /// Zero size.
    pub empty: usize,
    /// Known name at a path the engine opens by name (`pack::engine_probed`).
    pub engine_probed: usize,
}

/// Result of checking one candidate TOC against the install (rules 2-3 of the module docs; the key is
/// checked by the caller).
#[derive(Debug)]
pub(super) struct Evaluation {
    pub(super) entries: usize,
    /// Entries whose path also exists in an installed WAD (excluded WADs aside).
    pub(super) shared: usize,
    pub(super) per_target: Vec<TargetResult>,
    /// Usable slots, in TOC order.
    pub(super) slots: Vec<TocEntry>,
    pub(super) skipped: SlotSkips,
    /// Installed WADs holding type-0/3 paths of the candidate (slots lost to them): `(rel, n)`,
    /// most first.
    pub(super) slots_taken_by: Vec<(String, usize)>,
    /// Usable slots that WADs of disabled modes also hold: `(mode, n)`.
    pub(super) slots_in_disabled: Vec<(GameMode, usize)>,
}

impl Evaluation {
    pub(super) fn valid_mounts(&self) -> Vec<String> {
        self.per_target.iter().filter(|t| t.valid).map(|t| t.target.clone()).collect()
    }

    /// Disabled modes broken at one of the valid mounts, with what breaks: `mode -> messages`.
    pub(super) fn breaks_at_valid(&self) -> BTreeMap<GameMode, BTreeSet<String>> {
        let mut out: BTreeMap<GameMode, BTreeSet<String>> = BTreeMap::new();
        for t in self.per_target.iter().filter(|t| t.valid) {
            for f in &t.findings {
                for m in f.modes.iter().filter(|m| t.breaks.contains(m)) {
                    out.entry(*m).or_default().insert(f.message.clone());
                }
            }
        }
        out
    }
}

/// `rel` without `DATA/FINAL/`, for messages.
pub(super) fn short_rel(rel: &str) -> &str {
    if norm_path(rel).starts_with("data/final/") {
        &rel["DATA/FINAL/".len()..]
    } else {
        rel
    }
}

/// Check one candidate TOC against the install: findings per replaceable mount and usable slots
/// (module docs, rules 2-3).
pub(super) fn evaluate(toc: &Toc, live: &LiveSide) -> Evaluation {
    let index = live.index;
    let ex_refs = live.excluded_refs();
    let mut off_count: HashMap<u32, u32> = HashMap::with_capacity(toc.len());
    for e in toc.iter() {
        *off_count.entry(e.off).or_default() += 1;
    }
    let mut taken: HashMap<&str, usize> = HashMap::new();
    let mut in_disabled: BTreeMap<GameMode, usize> = BTreeMap::new();
    let mut shared = 0usize;
    let mut slots = Vec::new();
    let mut skipped = SlotSkips::default();
    for e in toc.iter() {
        let owners = index.owners_of_excluding(e.path_hash, &ex_refs);
        if !owners.is_empty() {
            shared += 1;
        }
        if e.typ != TYPE_RAW && e.typ != TYPE_ZSTD {
            continue;
        }
        let mut blocked: Vec<&str> = Vec::new();
        let mut disabled: BTreeSet<GameMode> = BTreeSet::new();
        for o in owners {
            match live.roles.get(o) {
                Some(WadRole::Blocks) => blocked.push(o),
                Some(WadRole::DisabledOnly(ms)) => disabled.extend(ms.iter().copied()),
                _ => {}
            }
        }
        if !blocked.is_empty() {
            skipped.in_install += 1;
            for o in blocked {
                *taken.entry(o).or_default() += 1;
            }
        } else if e.duplicate || off_count[&e.off] > 1 {
            skipped.shared_chunk += 1;
        } else if e.csz == 0 || e.usz == 0 {
            skipped.empty += 1;
        } else if live.names.get(&e.path_hash).is_some_and(|p| engine_probed(p).is_some()) {
            skipped.engine_probed += 1;
        } else {
            slots.push(*e);
            for m in disabled {
                *in_disabled.entry(m).or_default() += 1;
            }
        }
    }
    let per_target = live
        .targets
        .iter()
        .map(|t| {
            let mut ex = ex_refs.clone();
            ex.push(t.rel.as_str());
            let findings = livecheck::container_findings(index, &live.locale, toc, &t.rel, &ex, &live.universe);
            let v = Validity { findings, enabled: live.enabled.clone() };
            let mut reasons = v.errors();
            if slots.is_empty() {
                reasons.push(
                    "no usable slot (every type-0/3 path exists in a WAD of a mode you play or shares its chunk)"
                        .into(),
                );
            }
            let breaks = v.disabled_only().keys().copied().collect();
            TargetResult { target: t.rel.clone(), valid: reasons.is_empty(), reasons, breaks, findings: v.findings }
        })
        .collect();
    let mut slots_taken_by: Vec<(String, usize)> = taken.into_iter().map(|(w, n)| (w.to_string(), n)).collect();
    slots_taken_by.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Evaluation {
        entries: toc.len(),
        shared,
        per_target,
        slots,
        skipped,
        slots_taken_by,
        slots_in_disabled: in_disabled.into_iter().collect(),
    }
}
