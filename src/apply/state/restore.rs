//! Writing backup records back over the game files, latest first.

use super::container::{read_at, sha256_bytes, sha256_file, wad_layout};
use super::schema::{remove_file_quiet, stack_prefix_of};
use super::*;
use crate::files::{norm_path, replace_via_temp, temp_sibling};
use crate::formats::wad;
use anyhow::{anyhow, bail, Context, Result};
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// What a backup's target looks like on disk right now.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OnDisk {
    /// Still exactly what Magnolia wrote: restoring the backup is safe.
    Ours,
    /// Magnolia's layout (size and table of contents unchanged) with other bytes in the written
    /// part: a write that was interrupted (crash, power loss) or a piggyback write recorded in the
    /// state but never completed. Restored from the backup.
    Interrupted,
    /// The mount WAD is missing (a swap that never completed): restored from the backup.
    Missing,
    /// Already the original bytes: nothing to write.
    AlreadyStock,
    /// Neither (the game was updated or repaired since): writing the old backup would corrupt the new
    /// file, so it is skipped and the stale backup dropped.
    Changed(String),
}

/// Classify the current bytes of a patched stock slot. `toc_slots`: `(offset, csz)` of every entry
/// of the WAD's current TOC (`None` if unreadable), only asked for states without `written_sha256`;
/// `layout_now`: the WAD's current [`wad_layout`], only asked when the slot holds unknown bytes.
fn check_patched_slot(
    current: Option<&[u8]>,
    ps: &PatchedSlotBackup,
    toc_slots: impl FnOnce() -> Option<HashSet<(u64, u64)>>,
    layout_now: impl FnOnce() -> Option<String>,
) -> OnDisk {
    let Some(cur) = current else {
        return OnDisk::Changed("the slot is past the end of the file".into());
    };
    let sha = sha256_bytes(cur);
    if sha == ps.orig_chunk_sha256 {
        return OnDisk::AlreadyStock;
    }
    if !ps.written_sha256.is_empty() {
        if sha == ps.written_sha256 {
            return OnDisk::Ours;
        }
        // Neither the original nor the written bytes, in a WAD whose layout Magnolia recorded and
        // that still has it: only a write that did not finish changes a slot without changing the
        // table of contents (a game update or repair rewrites the WAD and its checksums).
        if !ps.wad_layout.is_empty() && layout_now().as_deref() == Some(ps.wad_layout.as_str()) {
            return OnDisk::Interrupted;
        }
        return OnDisk::Changed("the slot no longer holds the bytes Magnolia wrote".into());
    }
    // Older state without the written hash: trust the slot only if the WAD still has an entry with
    // exactly this offset and size (a patched WAD has a different layout).
    match toc_slots() {
        Some(s) if s.contains(&(ps.slot_offset, ps.slot_csz as u64)) => OnDisk::Ours,
        Some(_) => OnDisk::Changed("the WAD no longer has an entry at this offset".into()),
        None => OnDisk::Changed("the WAD's table of contents cannot be read".into()),
    }
}

/// Classify the current content of a replaced (hardlinked) mount WAD.
fn check_replaced_wad(game_dir: &Path, rw: &ReplacedWadBackup) -> Result<OnDisk> {
    let target = game_dir.join(&rw.target_rel);
    match fs::metadata(&target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(OnDisk::Missing),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", target.display())),
        Ok(_) => {}
    }
    let sha = sha256_file(&target)?;
    if rw.ours_sha(&sha) {
        return Ok(OnDisk::Ours);
    }
    if sha == rw.orig_sha256 {
        return Ok(OnDisk::AlreadyStock);
    }
    if rw.built_sha256.is_empty() {
        // Older state without the built hash: compare with the built container itself.
        let built = Path::new(&rw.built_wad_path);
        if built.is_file() && sha256_file(built)? == sha {
            return Ok(OnDisk::Ours);
        }
        return Ok(OnDisk::Changed("cannot verify the WAD is still Magnolia's container".into()));
    }
    if !rw.built_layout.is_empty() && wad_layout(&target).ok().as_deref() == Some(rw.built_layout.as_str()) {
        return Ok(OnDisk::Interrupted);
    }
    Ok(OnDisk::Changed("the WAD is no longer the container Magnolia mounted".into()))
}

/// One backup record of a state, ordered by when it was made: by its commit sequence number; for records
/// of older states (no sequence number) by the `s<N>_` prefix of its backup file (it grows with every
/// apply), then mounts before slots (containers are swapped in before slots are written), then list order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct RecordKey {
    seq: u64,
    stack_idx: usize,
    /// A patched slot, else a replaced WAD.
    is_slot: bool,
    /// Its place in the list of patched slots or replaced WADs.
    index: usize,
}

impl RecordKey {
    fn new(seq: u64, backup_path: &str, is_slot: bool, index: usize) -> Self {
        let stack_idx = if seq > 0 { 0 } else { stack_prefix_of(backup_path).unwrap_or(0) };
        RecordKey { seq, stack_idx, is_slot, index }
    }

    pub(super) fn of_wad(rw: &ReplacedWadBackup, index: usize) -> Self {
        Self::new(rw.seq, &rw.backup_path, false, index)
    }

    pub(super) fn of_slot(ps: &PatchedSlotBackup, index: usize) -> Self {
        Self::new(ps.seq, &ps.backup_chunk_path, true, index)
    }
}

/// One stock WAD opened for restoring patched slots (kept open while consecutive slot records of
/// the restore order target it).
struct OpenWad {
    path: PathBuf,
    /// `Ok(None)`: the WAD does not exist. `Err`: it exists but cannot be opened for writing.
    file: std::result::Result<Option<File>, String>,
    len: u64,
    /// `(offset, csz)` of every entry, once asked for (`None`: unreadable).
    toc_slots: Option<Option<HashSet<(u64, u64)>>>,
    /// Its [`wad_layout`], once asked for (`None`: unreadable).
    layout: Option<Option<String>>,
    /// Records written back into this file (durable once [`OpenWad::finish`] succeeds).
    written: Vec<usize>,
}

impl OpenWad {
    fn open(path: PathBuf) -> OpenWad {
        let file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(f) => Ok(Some(f)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("cannot open {} for writing: {e}", path.display())),
        };
        let len = match &file {
            Ok(Some(f)) => f.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        };
        OpenWad { path, file, len, toc_slots: None, layout: None, written: Vec::new() }
    }

    /// Restore one slot record if its target still holds what Magnolia wrote (or an interrupted
    /// write of it). Errors: the record could not be restored (its backup is kept).
    fn restore(&mut self, ps: &PatchedSlotBackup) -> Result<OnDisk> {
        let f = match &mut self.file {
            // Nothing to write back when the apply could not open it for writing either.
            Err(why) => match File::open(&self.path).and_then(|mut f| read_at(&mut f, ps.slot_offset, ps.slot_csz)) {
                Ok(cur) if sha256_bytes(&cur) == ps.orig_chunk_sha256 => return Ok(OnDisk::AlreadyStock),
                _ => bail!("{why}"),
            },
            Ok(None) => return Ok(OnDisk::Changed("the WAD no longer exists".into())),
            Ok(Some(f)) => f,
        };
        let in_file = ps.slot_offset + ps.slot_csz as u64 <= self.len;
        let current = in_file.then(|| read_at(f, ps.slot_offset, ps.slot_csz)).transpose()?;
        let (path, toc_cache, layout_cache) = (&self.path, &mut self.toc_slots, &mut self.layout);
        let toc_slots = || wad::read_toc(path).ok().map(|t| t.iter().map(|e| (e.off as u64, e.csz as u64)).collect());
        let check = check_patched_slot(
            current.as_deref(),
            ps,
            || toc_cache.get_or_insert_with(toc_slots).clone(),
            || layout_cache.get_or_insert_with(|| wad_layout(path).ok()).clone(),
        );
        if matches!(check, OnDisk::Ours | OnDisk::Interrupted) {
            let orig =
                ps.read_backup().with_context(|| format!("cannot read the slot backup {}", ps.backup_chunk_path))?;
            if orig.len() != ps.slot_csz || sha256_bytes(&orig) != ps.orig_chunk_sha256 {
                bail!("the slot backup {} is damaged (SHA-256 mismatch)", ps.backup_chunk_path);
            }
            f.seek(SeekFrom::Start(ps.slot_offset))?;
            f.write_all(&orig)?;
            if sha256_bytes(&read_at(f, ps.slot_offset, ps.slot_csz)?) != ps.orig_chunk_sha256 {
                bail!("post-restore verification failed");
            }
        }
        Ok(check)
    }

    /// Flush what was written back. Returns the records written into this file.
    fn finish(self) -> (Vec<usize>, Result<()>) {
        let res = match (&self.file, self.written.is_empty()) {
            (Ok(Some(f)), false) => f.sync_all().with_context(|| format!("cannot flush {}", self.path.display())),
            _ => Ok(()),
        };
        (self.written, res)
    }
}

/// Write the backup of a replaced mount WAD back over it: copied under a temporary name in the
/// target's folder, verified against the recorded SHA-256, flushed, then renamed over the target
/// (which is never missing or half written, and a hardlinked container is never written through).
fn restore_replaced_wad(game_dir: &Path, rw: &ReplacedWadBackup) -> Result<()> {
    let target = game_dir.join(&rw.target_rel);
    let bak = Path::new(&rw.backup_path);
    replace_via_temp(&target, |tmp| {
        fs::copy(bak, tmp).with_context(|| format!("cannot read the WAD backup {}", bak.display()))?;
        let got = sha256_file(tmp)?;
        if got != rw.orig_sha256 {
            bail!("the WAD backup {} is damaged (SHA-256 {got}, recorded {})", bak.display(), rw.orig_sha256);
        }
        Ok(())
    })
}

/// What [`restore_records`] did.
#[derive(Debug, Default)]
pub(super) struct RestoreRun {
    /// Targets left alone because the game changed them (their stale backups are dropped).
    pub(super) warnings: Vec<String>,
    /// Records that could not be restored (missing or damaged backup, I/O error): they stay in the
    /// state with their backups, and the next restore retries them.
    pub(super) failures: Vec<String>,
    /// Per input record: keep it in the state (it failed).
    pub(super) keep_wads: Vec<bool>,
    pub(super) keep_slots: Vec<bool>,
    /// Backup and built-container files of the handled records: deleted once the state no longer
    /// references them ([`RestoreRun::drop_obsolete`]).
    obsolete: Vec<String>,
}

impl RestoreRun {
    pub(super) fn drop_obsolete(&self) {
        self.obsolete.par_iter().for_each(|p| remove_file_quiet(p));
    }

    /// The error reporting the failures (the warnings are appended), or the warnings.
    pub(super) fn result(self) -> Result<Vec<String>> {
        if self.failures.is_empty() {
            return Ok(self.warnings);
        }
        let mut msg = format!(
            "{} file(s) could not be restored; they stay recorded with their backups and the next restore retries them (everything else was restored):\n  - {}",
            self.failures.len(),
            self.failures.join("\n  - ")
        );
        if !self.warnings.is_empty() {
            msg.push_str(&format!(
                "\nAlso left alone because the game changed them:\n  - {}",
                self.warnings.join("\n  - ")
            ));
        }
        Err(anyhow!(msg))
    }
}

/// What became of one backup record.
enum Outcome {
    /// Written back (the text says how the target was found).
    Restored(&'static str),
    AlreadyStock,
    /// Left alone, and why.
    Changed(String),
    /// Kept for the next restore, and why.
    Failed(String),
}

/// Restore the records of one WAD, in the order given.
fn restore_target(
    game_dir: &Path,
    wads: &[ReplacedWadBackup],
    slots: &[PatchedSlotBackup],
    records: &[RecordKey],
) -> Vec<Outcome> {
    let mut out: Vec<Outcome> = Vec::with_capacity(records.len());
    let mut open: Option<OpenWad> = None;
    // What was written back counts once it is on disk.
    let finish = |open: &mut Option<OpenWad>, out: &mut Vec<Outcome>| {
        let Some((written, Err(e))) = open.take().map(OpenWad::finish) else { return };
        written.into_iter().for_each(|at| out[at] = Outcome::Failed(format!("{e:#}")));
    };
    for (at, r) in records.iter().enumerate() {
        if r.is_slot {
            let ps = &slots[r.index];
            let ow = open.get_or_insert_with(|| OpenWad::open(game_dir.join(&ps.target_rel)));
            out.push(match ow.restore(ps) {
                Ok(OnDisk::Ours | OnDisk::Interrupted | OnDisk::Missing) => {
                    ow.written.push(at);
                    Outcome::Restored("")
                }
                Ok(OnDisk::AlreadyStock) => Outcome::AlreadyStock,
                Ok(OnDisk::Changed(why)) => Outcome::Changed(why),
                Err(e) => Outcome::Failed(format!("{e:#}")),
            });
            continue;
        }
        // Slots restored into this WAD so far are made durable before the WAD is replaced.
        finish(&mut open, &mut out);
        let rw = &wads[r.index];
        let res = check_replaced_wad(game_dir, rw).and_then(|c| match c {
            OnDisk::Ours | OnDisk::Interrupted | OnDisk::Missing => restore_replaced_wad(game_dir, rw).map(|_| c),
            other => Ok(other),
        });
        out.push(match res {
            Ok(OnDisk::AlreadyStock) => {
                // A mount interrupted before its last step leaves its temporary file.
                remove_file_quiet(&temp_sibling(&game_dir.join(&rw.target_rel)).to_string_lossy());
                Outcome::AlreadyStock
            }
            Ok(OnDisk::Changed(why)) => Outcome::Changed(why),
            Ok(OnDisk::Missing) => Outcome::Restored(", it was missing"),
            Ok(OnDisk::Interrupted) => Outcome::Restored(", after an interrupted write"),
            Ok(OnDisk::Ours) => Outcome::Restored(""),
            Err(e) => Outcome::Failed(format!("{e:#}")),
        });
    }
    finish(&mut open, &mut out);
    out
}

/// Restore the given backup records, replaced mount WADs and patched slots together, latest
/// first ([`RecordKey`]), so every backup is written back over exactly what its own step wrote
/// (a container mounted over a WAD an earlier mod patched is unwound before that patch). Each
/// target is written back only if it still holds what Magnolia wrote, an interrupted write of
/// it, or (mounts) nothing at all; targets the game changed are left alone. One record failing
/// never stops the others. The WADs are independent: they are restored side by side.
pub(super) fn restore_records(game_dir: &Path, wads: &[ReplacedWadBackup], slots: &[PatchedSlotBackup]) -> RestoreRun {
    let mut run =
        RestoreRun { keep_wads: vec![false; wads.len()], keep_slots: vec![false; slots.len()], ..Default::default() };
    let mut order: Vec<RecordKey> = wads.iter().enumerate().map(|(i, rw)| RecordKey::of_wad(rw, i)).collect();
    order.extend(slots.iter().enumerate().map(|(i, ps)| RecordKey::of_slot(ps, i)));
    order.sort_by_key(|r| Reverse(*r));

    let mut targets: BTreeMap<String, Vec<RecordKey>> = BTreeMap::new();
    for r in &order {
        let rel = if r.is_slot { &slots[r.index].target_rel } else { &wads[r.index].target_rel };
        targets.entry(norm_path(rel)).or_default().push(*r);
    }
    let per_target: Vec<_> =
        targets.into_values().par_bridge().map(|r| (restore_target(game_dir, wads, slots, &r), r)).collect();
    let mut done: HashMap<RecordKey, Outcome> =
        per_target.into_iter().flat_map(|(out, r)| r.into_iter().zip(out)).collect();
    for r in order {
        let i = r.index;
        let (kind, what) = if r.is_slot {
            ("slot", format!("{} @{}", slots[i].target_rel, slots[i].slot_offset))
        } else {
            ("WAD ", wads[i].target_rel.clone())
        };
        match done.remove(&r).expect("every record is of one WAD") {
            Outcome::Restored(how) => println!("  RESTORED {kind} : {what} (SHA-256 verified{how})"),
            Outcome::AlreadyStock => println!("  STOCK {kind}    : {what} (already original)"),
            Outcome::Changed(why) => {
                let target = if r.is_slot {
                    format!("a slot of {} at offset {}", slots[i].target_rel, slots[i].slot_offset)
                } else {
                    what
                };
                let w = format!("skipped restoring {target}: {why} (the game was probably updated or repaired); its backup was dropped");
                println!("  SKIPPED {kind}  : {w}");
                run.warnings.push(w);
            }
            Outcome::Failed(why) => {
                println!("  FAILED {kind}   : {what}: {why}");
                run.failures.push(format!("{what}: {why}"));
                if r.is_slot {
                    run.keep_slots[i] = true;
                } else {
                    run.keep_wads[i] = true;
                }
                continue;
            }
        }
        if r.is_slot {
            run.obsolete.push(slots[i].backup_chunk_path.clone());
        } else {
            run.obsolete.push(wads[i].backup_path.clone());
            run.obsolete.push(wads[i].built_wad_path.clone());
        }
    }
    // One backup file holds many slots: it stays while a record that failed needs it.
    let kept: HashSet<&str> =
        slots.iter().zip(&run.keep_slots).filter(|(_, k)| **k).map(|(ps, _)| ps.backup_chunk_path.as_str()).collect();
    run.obsolete.sort();
    run.obsolete.dedup();
    run.obsolete.retain(|p| !kept.contains(p.as_str()));
    run
}
