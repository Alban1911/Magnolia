//! Containers mounted next to ours by other mods or tools: what they are, what they hold, and
//! checking the ones that stay mounted again after a change.

use super::env::LiveEnv;
use super::findings::Finding;
use super::modes::{modes_of, GameMode};
use super::mounts::{mount_position, MountPos};
use super::store::ContainerStore;
use crate::catalog::{Catalog, ContainerWad};
use crate::files::norm_path;
use crate::formats::wad::{self, Toc};
use crate::game::index::GameIndex;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// A container another mod mounted (or, in a dry run, an earlier part planned): where its content
/// is read from, its TOC, and the catalog container it was built from.
pub(super) struct CoMount {
    /// Game-relative mount (installed spelling).
    pub(super) rel: String,
    /// File holding the content: the mount itself, or a dry run's built container.
    file: PathBuf,
    pub(super) toc: std::result::Result<Arc<Toc>, String>,
    /// The catalog container it is a copy of (its original bytes tell which slots were written).
    original: Option<ContainerWad>,
    /// `size:mtime` of `file` (cache keys).
    pub(super) stamp: String,
    /// Who mounted it, for messages: "another mod's" or "another tool's".
    pub(super) whose: &'static str,
    /// The modes that mount it ([`modes_of`]; every mode when its mount position is unknown):
    /// findings against it hit those modes.
    modes: Vec<GameMode>,
}

impl CoMount {
    /// Read the container at `rel`, or the file `planned` has for it.
    pub(super) fn read(
        index: &GameIndex,
        locale: &str,
        catalog: &Catalog,
        universe: &[GameMode],
        planned: &[(String, PathBuf)],
        rel: String,
        whose: &'static str,
    ) -> CoMount {
        let abs = index.abs(&rel);
        let key = norm_path(&abs.to_string_lossy());
        let file = planned.iter().find(|(m, _)| *m == key).map(|(_, p)| p.clone()).unwrap_or(abs);
        let toc = wad::read_toc(&file).map(Arc::new).map_err(|e| format!("{e:#}"));
        let meta = std::fs::metadata(&file).ok();
        let size = meta.as_ref().map_or(0, |m| m.len());
        let mtime = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        let original = toc.as_ref().ok().and_then(|t| identify_container(catalog, size, t)).cloned();
        let modes = match mount_position(index, &rel, locale) {
            MountPos::At(_) => modes_of(index, &rel, locale, universe),
            MountPos::Unknown => Vec::new(),
        };
        let modes = if modes.is_empty() { universe.to_vec() } else { modes };
        CoMount { rel, file, toc, original, stamp: format!("{size}:{mtime}"), whose, modes }
    }
}

/// The catalog container a WAD file is a copy of (same size, every catalog slot in its TOC; the
/// same identity test as `pack::detect_mounted_containers`).
fn identify_container<'c>(catalog: &'c Catalog, size: u64, toc: &Toc) -> Option<&'c ContainerWad> {
    catalog.wads.iter().find(|c| {
        c.size_bytes == size && !c.slots.is_empty() && c.slots.iter().all(|s| s.hash().is_some_and(|h| toc.contains(h)))
    })
}

/// Absolute path (lowercase) of a mount -> the file to read its content from ([`plan_mounts`]).
static PLANNED_MOUNTS: Mutex<Vec<(String, PathBuf)>> = Mutex::new(Vec::new());

pub(super) fn planned_mounts() -> Vec<(String, PathBuf)> {
    PLANNED_MOUNTS.lock().unwrap().clone()
}

/// While alive, [`LiveEnv`]s read the content of the listed mounts from the given files: the
/// containers earlier parts of a DRY RUN built for them (a dry run mounts nothing, but the next
/// part must be checked against what a real apply would have mounted there). Restores the previous
/// setting when dropped. Set only by dry runs.
pub struct PlannedMountsGuard(Vec<(String, PathBuf)>);

impl Drop for PlannedMountsGuard {
    fn drop(&mut self) {
        *PLANNED_MOUNTS.lock().unwrap() = std::mem::take(&mut self.0);
    }
}

/// See [`PlannedMountsGuard`]: `mounts` are `(absolute path of the mount WAD, built container
/// file)`; only [`LiveEnv`]s of that install see them.
pub fn plan_mounts(mounts: Vec<(PathBuf, PathBuf)>) -> PlannedMountsGuard {
    let mut cur = PLANNED_MOUNTS.lock().unwrap();
    let new: Vec<(String, PathBuf)> = mounts.into_iter().map(|(m, p)| (norm_path(&m.to_string_lossy()), p)).collect();
    PlannedMountsGuard(std::mem::replace(&mut *cur, new))
}

impl LiveEnv<'_> {
    /// Findings against the containers of other active mods, as they are on disk (mounted with
    /// ours in every mode): [`pair_findings`], and the later-mounted rule both ways. A slot we
    /// write is never a path another mounted container holds ([`LiveEnv::slot_use`]); and when
    /// ours mounts LATER than theirs, ours must not hold a path whose file they wrote: the
    /// later-mounted WAD serves the path, so ours would hide their file behind its original bytes
    /// (the TOC entry is the same, the consistency rule cannot see it).
    pub(super) fn co_mounted_findings(&self, ctoc: &Toc, mount: &str) -> Vec<Finding> {
        let mut findings = Vec::new();
        let pos = |m: &str| match mount_position(self.index, m, &self.locale) {
            MountPos::At(q) => Some(q),
            MountPos::Unknown => None,
        };
        for co in self.co_mounted.iter().filter(|c| norm_path(&c.rel) != norm_path(mount)) {
            let t = match &co.toc {
                Ok(t) => t,
                Err(e) => {
                    findings.push(Finding {
                        message: format!(
                            "{} container mounted at {} cannot be read ({e}): consistency with it cannot be checked",
                            co.whose, co.rel
                        ),
                        modes: co.modes.clone(),
                    });
                    continue;
                }
            };
            for message in self.pair_errors(ctoc, mount, t, &co.rel) {
                findings.push(Finding { message, modes: co.modes.clone() });
            }
            // Unknown order: either could win, treat ours as the later one.
            let ours_later = match (pos(mount), pos(&co.rel)) {
                (Some(a), Some(b)) => a > b,
                _ => true,
            };
            if !ours_later {
                continue;
            }
            let shared: Vec<u64> = ctoc.iter().map(|e| e.path_hash).filter(|h| t.contains(*h)).collect();
            if shared.is_empty() {
                continue;
            }
            let message = match self.written_in(co, &shared) {
                Ok(w) if w.is_empty() => continue,
                Ok(w) => format!(
                    "{} path(s) it shares with the container at {} hold files {} wrote there; mounted later, this container would serve its own bytes in their place",
                    w.len(),
                    co.rel,
                    co.whose.trim_end_matches("'s")
                ),
                Err(why) => format!(
                    "{} path(s) it shares with the container at {}, which may hold files {} wrote there ({why}); mounted later, this container would serve its own bytes in their place",
                    shared.len(),
                    co.rel,
                    co.whose.trim_end_matches("'s")
                ),
            };
            findings.push(Finding { message, modes: co.modes.clone() });
        }
        findings
    }

    /// The paths among `hashes` whose file another mod wrote into the co-mounted container `co`:
    /// its stored bytes differ from the catalog container's original bytes (the TOC entry stays the
    /// same when a slot is written). `Err` when that cannot be told (container not in the catalog,
    /// original not downloadable, file unreadable).
    fn written_in(&self, co: &CoMount, hashes: &[u64]) -> std::result::Result<Vec<u64>, String> {
        let key = |h: u64| (norm_path(&co.rel), h);
        let mut out = Vec::new();
        let mut todo = Vec::new();
        {
            let memo = self.written_memo.lock().unwrap();
            for &h in hashes {
                match memo.get(&key(h)) {
                    Some(true) => out.push(h),
                    Some(false) => {}
                    None => todo.push(h),
                }
            }
        }
        if todo.is_empty() {
            return Ok(out);
        }
        let toc = co.toc.as_ref().map_err(|e| e.clone())?;
        let cw = co
            .original
            .as_ref()
            .ok_or_else(|| "it is not a copy of a catalog container, so its original bytes are unknown".to_string())?;
        let orig = ContainerStore::global()
            .file(cw)
            .map_err(|e| format!("its original {} {} cannot be read: {e:#}", cw.patch, cw.wad_path))?;
        let f_orig = std::fs::File::open(&orig).map_err(|e| format!("cannot open {}: {e}", orig.display()))?;
        let f_live = std::fs::File::open(&co.file).map_err(|e| format!("cannot open {}: {e}", co.file.display()))?;
        let mut memo = self.written_memo.lock().unwrap();
        for h in todo {
            let Some(e) = toc.get(h) else { continue };
            let written = match (wad::read_raw_from(&f_orig, e), wad::read_raw_from(&f_live, e)) {
                (Ok(a), Ok(b)) => a != b,
                (Err(err), _) | (_, Err(err)) => return Err(format!("cannot read entry {h:016x}: {err:#}")),
            };
            memo.insert(key(h), written);
            if written {
                out.push(h);
            }
        }
        Ok(out)
    }

    /// Re-check the container on disk at `mount` (one of this environment's own, NOT listed in its
    /// `other_mod_mounts`) against the install as it is now, e.g. after another mod was removed
    /// and the stock WADs it held were restored: the container rules ([`LiveEnv::check_toc`]), and
    /// every file written into it must still be in a slot no WAD mounted in an enabled mode holds
    /// (a restored stock WAD mounted later would hide it; one mounted earlier would be served our
    /// bytes). Returns what breaks (empty: still fine).
    fn check_mounted(&self, catalog: &Catalog, mount: &str) -> Vec<String> {
        let Some(rel) = self.index.rel(mount).filter(|r| norm_path(r) == norm_path(mount)).map(str::to_string) else {
            return vec![format!("{mount} is not installed")];
        };
        let toc = match self.index.toc(&rel) {
            Ok(t) => t,
            Err(e) => return vec![format!("the container at {rel} cannot be read: {e:#}")],
        };
        let mut errors = self.check_toc(&toc, &rel).errors();
        let at_risk: Vec<u64> = toc
            .iter()
            .map(|e| e.path_hash)
            .filter(|&h| {
                self.slot_owner_modes(h, &rel).iter().any(|(_, ms)| ms.iter().any(|m| self.enabled.contains(m)))
            })
            .collect();
        if !at_risk.is_empty() {
            let size = self.index.wad(&rel).map_or(0, |w| w.size);
            let own = CoMount {
                rel: rel.clone(),
                file: self.index.abs(&rel),
                toc: Ok(toc.clone()),
                original: identify_container(catalog, size, &toc).cloned(),
                stamp: String::new(),
                whose: "this",
                modes: self.universe.clone(),
            };
            match self.written_in(&own, &at_risk) {
                Ok(w) if w.is_empty() => {}
                Ok(w) => errors.push(format!(
                    "{} file(s) written into it are in slots an installed WAD of a mode you play also holds now ({})",
                    w.len(),
                    self.slot_owner_modes(w[0], &rel).into_iter().map(|(o, _)| o).collect::<Vec<_>>().join(", ")
                )),
                Err(why) => errors.push(format!(
                    "{} of its slots are also held by an installed WAD of a mode you play now, and whether a mod wrote them cannot be told ({why})",
                    at_risk.len()
                )),
            }
        }
        errors
    }
}

/// [`LiveEnv::check_mounted`] for every mount in `mounts` (the containers active mods keep
/// mounted, Game-relative), each against the install with the others co-mounted. One line per
/// problem, `<mount>: <what breaks>`; empty when every container is still fine.
pub fn recheck_mounted(index: &GameIndex, locale: &str, catalog: &Catalog, mounts: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for m in mounts {
        let others: Vec<String> = mounts.iter().filter(|o| norm_path(o) != norm_path(m)).cloned().collect();
        let env = LiveEnv::new(index, locale, catalog, &others);
        out.extend(env.check_mounted(catalog, m).into_iter().map(|e| format!("{m}: {e}")));
    }
    out
}
