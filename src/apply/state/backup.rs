//! Backups of replaced WADs and patched slots, committing them to the state, and swapping the
//! containers in.

use super::container::{sha256_bytes, sha256_file, wad_layout, StockSlotPatch};
use super::schema::{remove_file_quiet, write_state};
use super::*;
use crate::files::{norm_path, replace_via_temp};
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// A built container that will replace (hardlink over) a stock mount WAD.
pub(super) struct BuiltMount {
    /// Relative path under Game\ of the replaced WAD.
    pub(super) target_rel: String,
    pub(super) container_id: String,
    pub(super) built_path: PathBuf,
    /// Its SHA-256 and layout, when they are known.
    pub(super) identity: Option<(String, String)>,
    /// Offsets of the slots written.
    pub(super) used_offsets: Vec<u32>,
}

/// Copy the current target WAD of `mount` to `<backups>/<backup_name>` and describe the replacement
/// (SHA-256 of the original WAD and of the built container that will be hardlinked over it).
pub(super) fn backup_replaced_wad(
    game_dir: &Path,
    backups_dir: &Path,
    backup_name: &str,
    mount: &BuiltMount,
    owner_mod: &str,
) -> Result<ReplacedWadBackup> {
    let target_abs = game_dir.join(&mount.target_rel);
    if !target_abs.is_file() {
        bail!("target game WAD does not exist: {}", target_abs.display());
    }
    let bak_path = backups_dir.join(backup_name);
    // The backup (target WAD and backup file) and the built container's identity (another file)
    // are independent: done side by side.
    let (backup, built) = std::thread::scope(|s| {
        let built = s.spawn(|| -> Result<(String, String)> {
            match &mount.identity {
                Some(known) => Ok(known.clone()),
                None => Ok((sha256_file(&mount.built_path)?, wad_layout(&mount.built_path)?)),
            }
        });
        // Durable and verified before any game file is touched: the original is hashed while it
        // is copied (one read), the flushed copy is read back and must hash the same, and the
        // original must not have changed while it was copied.
        let backup = (|| -> Result<String> {
            let before = file_stamp(&target_abs)?;
            let mut orig_sha = String::new();
            replace_via_temp(&bak_path, |tmp| {
                orig_sha = copy_hashing(&target_abs, tmp)?;
                if sha256_file(tmp)? != orig_sha {
                    bail!(
                        "the copy does not match {} (did the file change while it was copied?)",
                        target_abs.display()
                    );
                }
                if file_stamp(&target_abs)? != before {
                    bail!("{} changed while it was copied", target_abs.display());
                }
                Ok(())
            })?;
            Ok(orig_sha)
        })()
        .with_context(|| format!("cannot back up {}", target_abs.display()));
        (backup, built.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
    });
    let orig_sha = backup?;
    let (built_sha256, built_layout) = built?;
    Ok(ReplacedWadBackup {
        target_rel: mount.target_rel.clone(),
        backup_path: bak_path.to_string_lossy().into_owned(),
        orig_sha256: orig_sha,
        built_wad_path: mount.built_path.to_string_lossy().into_owned(),
        container_id: mount.container_id.clone(),
        used_offsets: mount.used_offsets.clone(),
        freed_offsets: Vec::new(),
        owner_mod: owner_mod.to_string(),
        built_sha256,
        piggyback: PiggybackSlot::of(owner_mod, mount.used_offsets.iter().copied()),
        prior_built_sha256: Vec::new(),
        built_layout,
        seq: 0,
    })
}

/// Size and modification time of the file at `path` (detects a file rewritten under a copy).
fn file_stamp(path: &Path) -> Result<(u64, Option<SystemTime>)> {
    let md = fs::metadata(path).with_context(|| format!("cannot read {}", path.display()))?;
    Ok((md.len(), md.modified().ok()))
}

/// Copy `src` to a new file `dst` (1 MiB blocks) and flush it to disk; returns the SHA-256 of the
/// bytes copied.
fn copy_hashing(src: &Path, dst: &Path) -> Result<String> {
    let mut input = File::open(src)?;
    let mut output = OpenOptions::new().write(true).create_new(true).open(dst)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        h.update(&buf[..n]);
        output.write_all(&buf[..n])?;
    }
    output.sync_all()?;
    Ok(format!("{:x}", h.finalize()))
}

/// Save the original chunks of `patches` in one file, `<backups>/<backup_name>`, and describe each.
pub(super) fn backup_patched_slots(
    backups_dir: &Path,
    backup_name: &str,
    patches: &[StockSlotPatch],
    owner_mod: &str,
) -> Result<Vec<PatchedSlotBackup>> {
    if patches.is_empty() {
        return Ok(Vec::new());
    }
    let file = backups_dir.join(backup_name);
    replace_via_temp(&file, |tmp| {
        let mut f = std::io::BufWriter::with_capacity(1 << 20, File::create(tmp)?);
        for p in patches {
            f.write_all(&p.orig_chunk)?;
        }
        Ok(f.flush()?)
    })
    .with_context(|| format!("cannot write {}", file.display()))?;
    let mut end = 0u64;
    let starts: Vec<u64> = patches
        .iter()
        .map(|p| {
            end += p.orig_chunk.len() as u64;
            end - p.orig_chunk.len() as u64
        })
        .collect();
    Ok(patches
        .par_iter()
        .zip(starts)
        .map(|(p, backup_offset)| PatchedSlotBackup {
            target_rel: p.target_rel.clone(),
            slot_offset: p.slot.off as u64,
            slot_csz: p.slot.csz as usize,
            backup_chunk_path: file.to_string_lossy().into_owned(),
            backup_offset,
            orig_chunk_sha256: sha256_bytes(&p.orig_chunk),
            stub_link_path: p.link.clone(),
            owner_mod: owner_mod.to_string(),
            written_sha256: sha256_bytes(&p.bytes),
            wad_layout: String::new(),
            seq: 0,
        })
        .collect())
}

/// Delete the backup and built files of records that were never committed.
fn discard_backup_files(wads: &[ReplacedWadBackup], slots: &[PatchedSlotBackup]) {
    for rw in wads {
        remove_file_quiet(&rw.backup_path);
        remove_file_quiet(&rw.built_wad_path);
    }
    for ps in slots {
        remove_file_quiet(&ps.backup_chunk_path);
    }
}

/// Append a newly applied mod (and its new backups) to the stacked state, or start a fresh state,
/// then write `active_state.json`. Returns the written state. When this fails, nothing refers to the new
/// backups: they are deleted.
///
/// When the state already has an entry for the same mod path (an earlier part of a multi-part apply),
/// the backups are appended and the entry is kept single: its display label gains the new part's label.
pub(super) fn commit_state(
    state_path: &Path,
    existing: Option<ActiveState>,
    entry: AppliedModEntry,
    game_dir: &Path,
    new_wads: &[ReplacedWadBackup],
    new_slots: &[PatchedSlotBackup],
) -> Result<ActiveState> {
    commit_new(state_path, existing, entry, game_dir, new_wads.to_vec(), new_slots.to_vec())
        .inspect_err(|_| discard_backup_files(new_wads, new_slots))
}

fn commit_new(
    state_path: &Path,
    existing: Option<ActiveState>,
    entry: AppliedModEntry,
    game_dir: &Path,
    mut new_wads: Vec<ReplacedWadBackup>,
    mut new_slots: Vec<PatchedSlotBackup>,
) -> Result<ActiveState> {
    // Commit order (restore unwinds in reverse): containers are swapped in first, then slots are
    // written. Each patched WAD's layout is recorded (in-place writes keep it).
    let mut seq = existing.as_ref().map(ActiveState::last_seq).unwrap_or(0);
    for rw in &mut new_wads {
        seq += 1;
        rw.seq = seq;
    }
    let mut layouts: HashMap<String, String> = HashMap::new();
    for ps in &mut new_slots {
        seq += 1;
        ps.seq = seq;
        let key = norm_path(&ps.target_rel);
        if !layouts.contains_key(&key) {
            layouts.insert(key.clone(), wad_layout(&game_dir.join(&ps.target_rel))?);
        }
        ps.wad_layout = layouts[&key].clone();
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let state = if let Some(mut prev) = existing {
        let mut mods = prev.mods_list();
        let key = norm_path(&entry.mod_path);
        match mods.iter_mut().find(|m| !m.mod_path.is_empty() && norm_path(&m.mod_path) == key) {
            Some(m) => {
                if !m.champion.split(" + ").any(|l| l == entry.champion) {
                    m.champion = format!("{} + {}", m.champion, entry.champion);
                }
            }
            None => mods.push(entry),
        }
        prev.applied_at_unix = now;
        prev.mod_name = joined_names(&mods);
        prev.applied_mods = mods;
        prev.replaced_wads.extend(new_wads);
        prev.patched_slots.extend(new_slots);
        prev
    } else {
        ActiveState {
            applied_at_unix: now,
            mod_name: entry.mod_name.clone(),
            mod_path: entry.mod_path.clone(),
            champion: entry.champion.clone(),
            skin_id: entry.skin_id,
            game_dir: game_dir.to_string_lossy().into_owned(),
            applied_mods: vec![entry],
            replaced_wads: new_wads,
            patched_slots: new_slots,
            ..Default::default()
        }
    };
    write_state(state_path, &state)?;
    Ok(state)
}

/// Swap the built containers in: each target WAD is replaced by an NTFS hardlink to its built
/// container (cross-volume fallback: a flushed copy), made under a temporary name in the target's
/// folder and renamed over the target. The target is never missing: if linking, copying or the
/// rename fails, it is left as it was.
pub(super) fn swap_in_built_wads(game_dir: &Path, new_wads: &[ReplacedWadBackup]) -> Result<()> {
    for rw in new_wads {
        let target_abs = game_dir.join(&rw.target_rel);
        let built_abs = Path::new(&rw.built_wad_path);
        replace_via_temp(&target_abs, |tmp| {
            if fs::hard_link(built_abs, tmp).is_err() {
                fs::copy(built_abs, tmp)?;
            }
            Ok(())
        })
        .with_context(|| format!("cannot mount the container over {}", target_abs.display()))?;
    }
    Ok(())
}
