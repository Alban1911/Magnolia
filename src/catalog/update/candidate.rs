//! One candidate container through a refresh: checked against the install, then turned into a catalog
//! entry.

use super::evaluate::{evaluate, short_rel, Evaluation};
use super::fetch::FetchedToc;
use super::live::LiveSide;
use super::report::CandidateResult;
use super::seeds::Seed;
use crate::catalog::{ContainerSlot, ContainerWad, MountVerdict};
use crate::files::norm_path;
use crate::formats::wad::{Toc, WadName, TYPE_RAW, TYPE_ZSTD};
use std::collections::HashSet;

/// A candidate checked against the install.
pub(super) struct Checked {
    pub(super) seed: Seed,
    /// Its table of contents and what the check found; `None` when the table could not be fetched.
    pub(super) found: Option<(FetchedToc, Evaluation)>,
    pub(super) result: CandidateResult,
    /// Ids of the selected containers it cannot be mounted with (`super::select`).
    pub(super) incompatible_with: Vec<String>,
}

impl Checked {
    /// Check the candidate `seed` (rules 1-3 of the module docs).
    pub(super) fn new(seed: Seed, fetched: Result<FetchedToc, String>, live: &LiveSide) -> Checked {
        let mut r = CandidateResult { id: seed.id(), origin: seed.origin.clone(), ..Default::default() };
        let fetched = match fetched {
            Ok(f) => f,
            Err(e) => {
                r.status = "unchecked".into();
                r.reason = format!("table of contents unavailable: {e}");
                r.toc_source = "error".into();
                return Checked { seed, found: None, result: r, incompatible_with: Vec::new() };
            }
        };
        r.toc_source = fetched.source.into();
        let ev = evaluate(&fetched.toc, live);
        describe_slots(&mut r, &ev);
        judge(&mut r, &seed, &ev, live);
        Checked { seed, found: Some((fetched, ev)), result: r, incompatible_with: Vec::new() }
    }

    /// The table of contents of a candidate that was checked.
    pub(super) fn toc(&self) -> &Toc {
        &self.found.as_ref().expect("a checked candidate has its table of contents").0.toc
    }

    /// The catalog entry of a selected candidate. `champions`: the installed champions (lowercase).
    pub(super) fn container(&self, live: &LiveSide, champions: &HashSet<String>, verdict_key: &str) -> ContainerWad {
        let (fetched, ev) = self.found.as_ref().expect("a selected candidate was checked");
        let (seed, toc) = (&self.seed, &fetched.toc);
        let name = WadName::parse(&seed.wad_path);
        let champion = norm_path(&seed.wad_path)
            .strip_prefix("champions/")
            .and(name.as_ref())
            .map(|n| n.stem.clone())
            .filter(|s| champions.contains(s));
        let mut w = ContainerWad {
            id: seed.id(),
            patch: seed.patch.clone(),
            wad_path: seed.wad_path.clone(),
            full_path: seed.full_path.clone(),
            manifest: seed.manifest.clone(),
            size_bytes: seed.size_bytes,
            ver: format!("{}.{}", toc.version.0, toc.version.1),
            champion,
            is_locale_vo: name.is_some_and(|n| n.locale.is_some()),
            total_entries: toc.len(),
            total_t3: toc.iter().filter(|e| e.typ == TYPE_ZSTD).count(),
            total_t0: toc.iter().filter(|e| e.typ == TYPE_RAW).count(),
            slots: ev
                .slots
                .iter()
                .map(|e| ContainerSlot {
                    p: live.names.get(&e.path_hash).cloned().unwrap_or_default(),
                    h: format!("{:016x}", e.path_hash),
                    t: e.typ,
                    u: e.usz as u64,
                    c: e.csz as u64,
                })
                .collect(),
            valid_mounts: self.result.valid_mounts.clone(),
            incompatible_with: self.incompatible_with.clone(),
            verdicts: ev
                .per_target
                .iter()
                .map(|t| MountVerdict { mount: t.target.clone(), findings: t.findings.clone() })
                .collect(),
            verdict_key: verdict_key.to_string(),
            breaks_modes: ev.breaks_at_valid().into_keys().collect(),
            ..Default::default()
        };
        w.recount_slots();
        w
    }
}

/// Fill in what the check says about the entries and slots of the candidate.
fn describe_slots(r: &mut CandidateResult, ev: &Evaluation) {
    r.entries = ev.entries;
    r.shared = ev.shared;
    r.skipped = ev.skipped;
    r.slots_taken_by = ev.slots_taken_by.iter().take(6).map(|(w, n)| format!("{} ({n})", short_rel(w))).collect();
    r.slots_in_disabled_modes = ev.slots_in_disabled.iter().map(|(m, n)| format!("{} ({n})", m.label())).collect();
    for s in &ev.slots {
        if s.typ == TYPE_ZSTD {
            r.usable_t3 += 1;
            r.max_t3_csz = r.max_t3_csz.max(s.csz as u64);
            r.max_t3_usz = r.max_t3_usz.max(s.usz as u64);
            r.total_t3_csz += s.csz as u64;
        } else {
            r.usable_t0 += 1;
            r.max_t0_usz = r.max_t0_usz.max(s.usz as u64);
            r.total_t0_usz += s.usz as u64;
        }
    }
}

/// Decide whether the candidate is `valid` or `dropped`, and say why.
fn judge(r: &mut CandidateResult, seed: &Seed, ev: &Evaluation, live: &LiveSide) {
    let seed_key = u64::from_str_radix(&seed.key, 16).ok();
    if matches!((live.key, seed_key), (Some(live), Some(seed)) if live != seed) {
        r.status = "dropped".into();
        r.reason = "signed with another key than the installed game (the game would refuse it as Corrupt)".into();
        return;
    }
    let at_mount = |t: &super::evaluate::TargetResult| format!("at {}: {}", short_rel(&t.target), t.reasons.join("; "));
    r.valid_mounts = ev.valid_mounts();
    if r.valid_mounts.is_empty() {
        r.status = "dropped".into();
        let own = format!("data/final/{}", norm_path(&seed.wad_path));
        let same_size = live.index.wad(&own).is_some_and(|w| norm_path(&w.rel) == own && w.size == seed.size_bytes);
        r.reason = if same_size && ev.shared == ev.entries {
            format!("identical to the installed {own} (every path is live)")
        } else if live.targets.is_empty() {
            "no replaceable mount is installed".into()
        } else {
            ev.per_target.iter().map(at_mount).collect::<Vec<_>>().join(" | ")
        };
        return;
    }
    r.status = "valid".into();
    r.invalid_at = ev.per_target.iter().filter(|t| !t.valid).map(at_mount).collect();
    let breaks = ev.breaks_at_valid();
    r.breaks_modes = breaks.keys().map(|m| m.label()).collect();
    r.mode_notes =
        breaks.iter().flat_map(|(m, msgs)| msgs.iter().map(move |x| format!("{}: {x}", m.label()))).collect();
    if seed_key.is_none() || live.key.is_none() {
        r.reason = "signing key not verified".into();
    }
}
