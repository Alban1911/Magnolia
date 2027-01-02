//! Applying planned mods to an install, one after another: the only way a mod's files get into the game.
//!
//! A container nobody mounted yet is built and swapped in, one that is already mounted by an earlier
//! part or mod is written in place, slot by slot. Containers belong to nobody: every slot written is
//! tagged with its mod (`ReplacedWadBackup::piggyback`), and the stock WAD comes back when the last
//! of them is gone. Everything is backed up and the state committed before the first game file changes.

use super::directives::APPLIER_VERSION;
use super::dry_run::DryMount;
use super::remove::remove_mod;
use super::write_part::Writing;
use super::*;
use crate::files::norm_path;
use crate::game::livecheck::client_locale;
use crate::planning::classify::PartKind;
use crate::planning::stack_solver::open::PlannedMod;
use anyhow::{bail, Result};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// What an apply (or dry run) actually did.
#[derive(Debug, Clone, Default)]
pub struct ApplyOutcome {
    /// Mount WADs this apply replaced (lowercase relative paths, sorted).
    pub mounts: Vec<String>,
    /// Mounts of the containers it shares with parts or mods applied before it (lowercase, sorted).
    pub shared_mounts: Vec<String>,
    /// Non-fatal notes the UI should show (e.g. collision warnings).
    pub warnings: Vec<String>,
    /// Every stock entry written (in place or as a stub): `(lowercase Game-relative WAD path,
    /// path_hash)`, sorted.
    pub stock_writes: Vec<(String, u64)>,
    /// Mod files deliberately not installed (`overrides::OverridePlan`), one line each:
    /// `<label>: <why>`. The GUI shows "applied with N skipped file(s)".
    pub skipped: Vec<String>,
}

/// Merge the outcomes of a mod's parts: mounts unioned (sorted), all warnings (prefixed with the
/// part label when there are several parts, deduplicated).
pub(super) fn merge_outcomes(outs: Vec<(String, ApplyOutcome)>) -> ApplyOutcome {
    let multi = outs.len() > 1;
    let mut merged = ApplyOutcome::default();
    for (label, out) in outs {
        merged.mounts.extend(out.mounts);
        merged.shared_mounts.extend(out.shared_mounts);
        for w in out.warnings {
            // A part may already label its own warnings with its part label: not twice.
            let w = if multi && !w.starts_with(&format!("{label}:")) { format!("{label}: {w}") } else { w };
            if !merged.warnings.contains(&w) {
                merged.warnings.push(w);
            }
        }
        merged.stock_writes.extend(out.stock_writes);
        for s in out.skipped {
            if !merged.skipped.contains(&s) {
                merged.skipped.push(s);
            }
        }
    }
    merged.mounts.sort();
    merged.mounts.dedup();
    // Mounted by one part of the mod and shared by the next ones: not shared with another mod.
    merged.shared_mounts.retain(|m| !merged.mounts.contains(m));
    merged.shared_mounts.sort();
    merged.shared_mounts.dedup();
    merged.stock_writes.sort();
    merged.stock_writes.dedup();
    merged
}

/// Point the process-wide caches at `cache_dir`: downloaded containers and synthesized slot paths.
/// Never in unit tests, which run in parallel on state folders of their own (they register their
/// containers with the store).
fn use_cache_dir(cache_dir: &Path) {
    #[cfg(not(test))]
    crate::game::livecheck::ContainerStore::global().set_dir(cache_dir);
    use_synth_cache(cache_dir);
}

/// Point the persistent cache of synthesized paths (`pathsynth`, `synth_paths.tsv`) at `cache_dir`
/// (loaded once per folder per process). Never in unit tests, which must not share a global cache
/// folder.
pub(crate) fn use_synth_cache(cache_dir: &Path) {
    #[cfg(not(test))]
    {
        static CURRENT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
        let mut cur = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
        if cur.as_deref() != Some(cache_dir) {
            crate::packing::pathsynth::set_cache_dir(cache_dir);
            *cur = Some(cache_dir.to_path_buf());
        }
    }
    #[cfg(test)]
    let _ = cache_dir;
}

/// Writes planned parts to one install (or, in a dry run, to container copies in the state folder
/// only), one after another.
pub(crate) struct Applier<'a> {
    pub(super) catalog: &'a Catalog,
    pub(super) game_dir: PathBuf,
    /// Canonical state folder (absolute, so a restore works from any working directory).
    pub(super) state_dir: PathBuf,
    /// The locale setting the mods are applied with (recorded with each).
    pub(super) locale: String,
    pub(super) dry_run: bool,
    /// Offsets already written per mounted container, once known.
    pub(super) held: HashMap<String, HashSet<u32>>,
    /// Parts written so far (names the files a dry run builds).
    parts_written: usize,
    /// What a dry run built so far.
    pub(super) dry_mounts: Vec<DryMount>,
    /// Dry runs: stock slots written so far, `(normalized WAD, offset)`.
    pub(super) dry_slots: HashSet<(String, u64)>,
}

impl<'a> Applier<'a> {
    pub fn new(catalog: &'a Catalog, game_dir: &Path, state_dir: &Path, locale: &str, dry_run: bool) -> Result<Self> {
        fs::create_dir_all(state_dir)?;
        let state_dir = fs::canonicalize(state_dir).unwrap_or_else(|_| state_dir.to_path_buf());
        use_cache_dir(&state_dir.join("cache"));
        Ok(Applier {
            catalog,
            game_dir: game_dir.to_path_buf(),
            state_dir,
            locale: locale.to_string(),
            dry_run,
            held: HashMap::new(),
            parts_written: 0,
            dry_mounts: Vec::new(),
            dry_slots: HashSet::new(),
        })
    }

    /// Refuse to write when League runs, the folder is no install, the applied mods belong to
    /// another folder, or the mod at `mod_path` is applied already.
    pub(super) fn check_ready(&self, state: Option<&ActiveState>, mod_path: &Path) -> Result<()> {
        if let Some(msg) = state.and_then(|st| other_game_dir(st, &self.game_dir)) {
            bail!(msg);
        }
        if self.dry_run {
            return Ok(());
        }
        if is_league_running() {
            bail!("League of Legends.exe is currently running! Close the game before applying.");
        }
        if !self.game_dir.join("DATA").join("FINAL").is_dir() {
            bail!("Invalid League Game directory: {}", self.game_dir.display());
        }
        if state.is_some_and(|s| s.has_mod_path(&mod_path.to_string_lossy())) {
            bail!("'{}' is already applied; remove it before applying it again.", mod_path.display());
        }
        Ok(())
    }

    /// Write a planned mod, part by part, on top of what is applied (or, in a dry run, of what this
    /// applier wrote so far). `index`: the install the mod was planned on. When a part fails,
    /// everything the mod wrote is rolled back. Afterwards the state records how the mod was
    /// applied ([`AppliedRecord`]) and the install's patch fingerprint.
    pub(crate) fn apply_mod(&mut self, index: &GameIndex, planned: &PlannedMod) -> Result<ApplyOutcome> {
        let open = &planned.about;
        let mod_path = open.desc.mod_path.to_string_lossy().into_owned();
        let mut existing = load_state(&self.state_dir)?;
        self.check_ready(existing.as_ref(), &open.desc.mod_path)?;
        check_parts_apart(&open.meta_name, &planned.parts)?;
        let in_the_way =
            |p: &PlannedPart| existing.as_ref().is_some_and(|st| names::are_in_the_way(st, index, &p.stock_writes));
        if !self.dry_run && planned.parts.iter().any(|(_, p)| in_the_way(p)) {
            hide_names(&self.state_dir)?;
            existing = load_state(&self.state_dir)?;
        }
        let locale = client_locale(index, &self.locale);
        let base = if self.dry_run {
            self.parts_written
        } else {
            existing.as_ref().map(ActiveState::next_stack_idx).unwrap_or(0)
        };
        let mut outs: Vec<(String, ApplyOutcome)> = Vec::new();
        for (i, (kind, part)) in planned.parts.iter().enumerate() {
            eprintln!("[PLAN ] {}: {}", kind.label(), part.summary.trim_end());
            let writing = Writing {
                index,
                locale: &locale,
                mod_name: &open.meta_name,
                mod_path: &mod_path,
                part,
                number: i,
                shelf: &planned.shelf,
                stack_idx: base + i,
            };
            match self.write_part(&writing) {
                Ok(out) => outs.push((kind.label(), out)),
                Err(e) => {
                    return Err(self.roll_back(
                        e.context(format!("part '{}' of '{}' failed", kind.label(), open.meta_name)),
                        &mod_path,
                        &open.meta_name,
                    ))
                }
            }
            self.parts_written += 1;
        }
        let mut outcome = merge_outcomes(outs);
        for w in &open.notes {
            if !outcome.warnings.contains(w) {
                outcome.warnings.push(w.clone());
            }
        }
        #[cfg(not(test))]
        crate::packing::pathsynth::flush_cache();
        if self.dry_run {
            return Ok(outcome);
        }
        match self.record(index, planned, &mod_path, &outcome.skipped) {
            Ok(()) => Ok(outcome),
            Err(e) => Err(self.roll_back(e, &mod_path, &open.meta_name)),
        }
    }

    /// Record in the state how `planned` was applied, without which files, and on which game version.
    fn record(&self, index: &GameIndex, planned: &PlannedMod, mod_path: &str, skipped: &[String]) -> Result<()> {
        let open = &planned.about;
        let parts = planned
            .parts
            .iter()
            .map(|(k, p)| PartDirectives { part: k.key(), directives: p.directives.normalized() })
            .collect();
        let record = AppliedRecord {
            applier: APPLIER_VERSION,
            skin_id: 0,
            reduction: open.desc.reduction,
            lossless: open.desc.lossless,
            locale: self.locale.clone(),
            content: open.content.clone(),
            spare_used: open.spare_used.clone(),
            without: open.desc.without.clone(),
            under: open.desc.under.clone(),
            named: open.desc.named.clone(),
            directives: ModDirectives { parts },
        };
        let Some(mut st) = load_state(&self.state_dir)? else { return Ok(()) };
        let key = norm_path(mod_path);
        st.applied_records.insert(key.clone(), record);
        if skipped.is_empty() {
            st.skipped_files.remove(&key);
        } else {
            st.skipped_files.insert(key, skipped.to_vec());
        }
        if !index.fingerprint().is_empty() {
            st.game_fingerprint = index.fingerprint().to_string();
        }
        write_state(&state_file(&self.state_dir), &st)
    }

    /// Remove whatever the failing mod committed: earlier parts, and the part that failed when it
    /// failed after its state commit (e.g. while writing game files). Returns the error to report.
    fn roll_back(&mut self, e: anyhow::Error, mod_path: &str, name: &str) -> anyhow::Error {
        // A dry run wrote nothing: what it built for the mods before stays taken.
        if self.dry_run {
            return e;
        }
        // What the mounted containers hold is read again from the state and the files.
        self.held.clear();
        if !load_state(&self.state_dir).ok().flatten().is_some_and(|s| s.has_mod_path(mod_path)) {
            return e;
        }
        match remove_mod(&self.state_dir, mod_path, name) {
            Ok((true, _)) => e.context("everything this mod had applied was rolled back"),
            Ok((false, _)) => e.context("what this mod had applied is still active: run restore (the GUI cleans it up on the next sync)"),
            Err(why) => e.context(format!(
                "what this mod had applied could not be rolled back ({why:#}): run restore (the GUI cleans it up on the next sync)"
            )),
        }
    }
}

/// Two parts of one mod never write the same stock entry.
fn check_parts_apart(mod_name: &str, parts: &[(PartKind, PlannedPart)]) -> Result<()> {
    let mut written: HashMap<&(String, u64), String> = HashMap::new();
    for (kind, part) in parts {
        let clash: Vec<String> = part
            .stock_writes
            .iter()
            .filter_map(|k| {
                written.get(k).map(|other| format!("{} {:016x} (also written by the {other} part)", k.0, k.1))
            })
            .collect();
        if !clash.is_empty() {
            bail!(
                "UNHANDLED: the {} part of '{mod_name}' and an earlier part write the same stock entr{}: {}",
                kind.label(),
                if clash.len() == 1 { "y" } else { "ies" },
                clash.iter().take(10).cloned().collect::<Vec<_>>().join(", ")
            );
        }
        written.extend(part.stock_writes.iter().map(|k| (k, kind.label())));
    }
    Ok(())
}
