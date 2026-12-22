//! What a refresh found, kept as `<state>/catalog/last_refresh.json`.

use super::candidate::Checked;
use super::evaluate::SlotSkips;
use super::live::LiveSide;
use crate::catalog::Catalog;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One candidate in the report.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CandidateResult {
    pub id: String,
    pub origin: String,
    /// `selected` (in the catalog), `valid` (valid, but another version of the same WAD path was
    /// selected), `dropped`, `unchecked` (TOC unavailable).
    pub status: String,
    pub reason: String,
    pub valid_mounts: Vec<String>,
    /// For a container valid somewhere: why it is invalid at the other mounts.
    pub invalid_at: Vec<String>,
    /// Disabled game modes it breaks at one of its valid mounts (labels): usable with a warning.
    pub breaks_modes: Vec<String>,
    /// What breaks there: `<mode>: <finding>`.
    pub mode_notes: Vec<String>,
    /// Usable slots WADs of disabled modes also hold: `<mode> (<n>)`.
    pub slots_in_disabled_modes: Vec<String>,
    /// Selected containers it cannot be mounted with at any pair of valid mounts: `<id>: <why>`.
    pub incompatible_with: Vec<String>,
    pub toc_source: String,
    pub entries: usize,
    pub shared: usize,
    pub usable_t3: usize,
    pub usable_t0: usize,
    pub max_t3_csz: u64,
    pub max_t3_usz: u64,
    pub max_t0_usz: u64,
    pub total_t3_csz: u64,
    pub total_t0_usz: u64,
    pub skipped: SlotSkips,
    /// Installed WADs holding the most type-0/3 paths of the candidate (`<rel> (<n>)`).
    pub slots_taken_by: Vec<String>,
}

/// Containers valid at one replaceable mount.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TargetSummary {
    pub target: String,
    /// Valid candidates (any version).
    pub valid_candidates: usize,
    /// Selected containers valid there.
    pub selected: usize,
    /// Of those, the ones that break a disabled mode there.
    pub selected_breaking_disabled: usize,
    pub slots_t3: usize,
    pub slots_t0: usize,
}

/// Deep rescan outcome.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeepReport {
    pub since: String,
    pub patches_scanned: Vec<String>,
    pub patches_skipped: Vec<String>,
    pub wads_peeked: usize,
    pub discovered: Vec<String>,
    pub through: String,
}

/// What a refresh did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RefreshReport {
    pub game_fingerprint: String,
    pub game_patch: String,
    pub locale: String,
    /// `livecheck::rules_key()` the containers were judged under.
    pub rules_key: String,
    /// Game modes the user plays / does not play (labels).
    pub enabled_modes: Vec<String>,
    pub disabled_modes: Vec<String>,
    pub finished_unix: u64,
    pub seconds: f64,
    pub net_requests: u64,
    pub net_bytes: u64,
    pub manifests_fetched: usize,
    pub tocs_from_cache: usize,
    pub tocs_from_cdn: usize,
    pub tocs_via_manifest: usize,
    pub installed_wads_checked: usize,
    /// Installed WADs left out of the checks: `<rel>: <reason>`.
    pub excluded: Vec<String>,
    /// Containers of the previous catalog that were not candidates (champion containers):
    /// `<id>: <why>`.
    pub retired: Vec<String>,
    pub key_check: String,
    pub candidates: Vec<CandidateResult>,
    pub selected: usize,
    pub valid: usize,
    pub dropped: usize,
    pub unchecked: usize,
    /// Selected containers that break a disabled mode: `mode label -> count`.
    pub selected_breaking: BTreeMap<String, usize>,
    pub per_target: Vec<TargetSummary>,
    pub slots_t3: usize,
    pub slots_t0: usize,
    pub largest_t3_csz: u64,
    pub largest_t3_usz: u64,
    pub largest_t0: u64,
    pub deep: Option<DeepReport>,
    pub catalog_path: String,
}

impl RefreshReport {
    /// One-line result for the UI.
    pub fn summary(&self) -> String {
        let mut s = format!(
            "Containers checked against {}: {} in use ({} type-3 + {} type-0 slots), {} dropped",
            if self.game_patch.is_empty() { "this install" } else { &self.game_patch },
            self.selected,
            self.slots_t3,
            self.slots_t0,
            self.dropped
        );
        for (mode, n) in &self.selected_breaking {
            s.push_str(&format!(", {n} usable only while you don't play {mode}"));
        }
        if self.unchecked > 0 {
            s.push_str(&format!(", {} could not be checked (network)", self.unchecked));
        }
        if let Some(d) = &self.deep {
            s.push_str(&format!(", deep rescan found {} new", d.discovered.len()));
        }
        s.push('.');
        s
    }

    /// Fill in what the report says of the `checked` candidates and of the `catalog` made from them.
    pub(super) fn count(&mut self, checked: &[Checked], live: &LiveSide, catalog: &Catalog) {
        self.per_target = live.targets.iter().map(|t| TargetSummary::of(&t.rel, checked)).collect();
        for w in &catalog.wads {
            self.slots_t3 += w.usable_t3;
            self.slots_t0 += w.usable_t0;
            self.largest_t3_csz = self.largest_t3_csz.max(w.max_t3_csz);
            self.largest_t3_usz = self.largest_t3_usz.max(w.max_t3_usz);
            self.largest_t0 = self.largest_t0.max(w.max_t0_usz);
            for m in &w.breaks_modes {
                *self.selected_breaking.entry(m.label()).or_default() += 1;
            }
        }
        for c in checked {
            match c.result.status.as_str() {
                "selected" => self.selected += 1,
                "valid" => self.valid += 1,
                "dropped" => self.dropped += 1,
                _ => self.unchecked += 1,
            }
            match c.result.toc_source.as_str() {
                "cache" => self.tocs_from_cache += 1,
                "cdn" => self.tocs_from_cdn += 1,
                "manifest" => self.tocs_via_manifest += 1,
                _ => {}
            }
        }
        self.valid += self.selected;
        self.candidates = checked.iter().map(|c| c.result.clone()).collect();
        let rank = |s: &str| ["selected", "valid", "dropped"].iter().position(|x| *x == s).unwrap_or(3);
        self.candidates.sort_by(|a, b| rank(&a.status).cmp(&rank(&b.status)).then(a.id.cmp(&b.id)));
    }
}

impl TargetSummary {
    fn of(target: &str, checked: &[Checked]) -> TargetSummary {
        let mut s = TargetSummary { target: target.to_string(), ..Default::default() };
        for c in checked.iter().filter(|c| c.result.valid_mounts.iter().any(|m| m == target)) {
            s.valid_candidates += 1;
            if c.result.status == "selected" {
                s.selected += 1;
                s.slots_t3 += c.result.usable_t3;
                s.slots_t0 += c.result.usable_t0;
                let breaks_here = c
                    .found
                    .as_ref()
                    .is_some_and(|(_, ev)| ev.per_target.iter().any(|t| t.target == target && !t.breaks.is_empty()));
                if breaks_here {
                    s.selected_breaking_disabled += 1;
                }
            }
        }
        s
    }
}

/// Path of the last refresh report inside a state dir.
pub fn report_path(state_dir: &Path) -> PathBuf {
    state_dir.join("catalog").join("last_refresh.json")
}

/// The report of the last refresh, if any.
pub fn last_report(state_dir: &Path) -> Option<RefreshReport> {
    serde_json::from_str(&std::fs::read_to_string(report_path(state_dir)).ok()?).ok()
}
