//! The persisted apply state (backups, applied mods) and its atomic reading and writing.

use super::container::sha256_bytes;
use super::directives::{AppliedRecord, APPLIER_VERSION};
use crate::catalog::{ContainerSlot, ContainerWad};
use crate::files::{norm_path, write_atomic};
use crate::formats::wad::Toc;
use crate::game::index::GameIndex;
use crate::planning::own_shader::SpareShader;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct ReplacedWadBackup {
    /// Relative path under Game\ (e.g. "DATA/FINAL/Audio.wad.client")
    pub(crate) target_rel: String,
    pub(crate) backup_path: String,
    pub(crate) orig_sha256: String,
    pub(crate) built_wad_path: String,
    pub(crate) container_id: String,
    #[serde(default)]
    pub(crate) used_offsets: Vec<u32>,
    /// Slots mods wrote that are gone since: nothing names them any more, so they are free again,
    /// whatever they hold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) freed_offsets: Vec<u32>,
    #[serde(default)]
    pub(crate) owner_mod: String,
    /// SHA-256 of the built container file hardlinked/copied over `target_rel` (i.e. what Magnolia wrote
    /// there), updated when files are later added to it. Empty in older state files.
    #[serde(default)]
    pub(crate) built_sha256: String,
    /// Every slot written into this container, tagged with the mod that wrote it: containers belong
    /// to nobody, and the stock WAD comes back when the last of these mods is gone. Every offset
    /// here is also in `used_offsets`. States of the previous version list only the slots of other
    /// mods than `owner_mod` here; older ones none.
    #[serde(default)]
    pub(crate) piggyback: Vec<PiggybackSlot>,
    /// Earlier SHA-256 values of the container at `target_rel` (before later writes changed
    /// it): the mount is still Magnolia's when it holds any of them, so a later write that
    /// failed or never happened after its state commit stays restorable. Empty in older states.
    #[serde(default)]
    pub(crate) prior_built_sha256: Vec<String>,
    /// [`wad_layout`] of the built container (size + TOC; slot writes never change it): a
    /// mount still holding this layout is Magnolia's container, even when an interrupted write
    /// left a slot half written. Empty in older states.
    #[serde(default)]
    pub(crate) built_layout: String,
    /// Commit order of this record among every backup record of the state ([`commit_state`]);
    /// restore unwinds in reverse. 0 in older states.
    #[serde(default)]
    pub(crate) seq: u64,
}

/// One container slot and the mod that wrote it (see [`ReplacedWadBackup::piggyback`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PiggybackSlot {
    /// Physical offset of the slot in the container.
    pub(crate) off: u32,
    /// `owner_mod` key (mod path) of the mod that wrote it.
    pub(crate) owner_mod: String,
}

impl PiggybackSlot {
    /// The slots at `offsets`, written by the mod `owner_mod`.
    pub(super) fn of(owner_mod: &str, offsets: impl Iterator<Item = u32>) -> Vec<PiggybackSlot> {
        offsets.map(|off| PiggybackSlot { off, owner_mod: owner_mod.to_string() }).collect()
    }
}

impl ReplacedWadBackup {
    /// Whether the writer of every written slot is known.
    pub(super) fn all_slots_tagged(&self) -> bool {
        let tagged: HashSet<u32> = self.piggyback.iter().map(|p| p.off).collect();
        self.used_offsets.iter().all(|o| tagged.contains(o))
    }

    /// Forget the slots written by the mod `owns` matches: drops their records and exactly their
    /// offsets from `used_offsets`; a container the mod had mounted passes to a mod that still has
    /// files in it. The bytes stay in the container, unreferenced (the removed mod's stock BINs that
    /// linked to them are restored), in slots that are free again.
    pub(crate) fn forget_piggyback_of(&mut self, owns: impl Fn(&str) -> bool) {
        let gone: HashSet<u32> = self.piggyback.iter().filter(|p| owns(&p.owner_mod)).map(|p| p.off).collect();
        self.piggyback.retain(|p| !owns(&p.owner_mod));
        self.used_offsets.retain(|o| !gone.contains(o));
        self.freed_offsets.extend(gone);
        self.freed_offsets.sort_unstable();
        self.freed_offsets.dedup();
        if owns(&self.owner_mod) {
            if let Some(p) = self.piggyback.first() {
                self.owner_mod = p.owner_mod.clone();
            }
        }
    }

    /// Record that slots of the container at `target_rel` are about to be written, so that its
    /// SHA-256 becomes `new_sha`. The previous value stays accepted: the state is committed before
    /// the write, and a write that fails or never happens must not make the mount unrestorable.
    pub(crate) fn expect_rewrite(&mut self, new_sha: String) {
        if !self.built_sha256.is_empty()
            && self.built_sha256 != new_sha
            && !self.prior_built_sha256.contains(&self.built_sha256)
        {
            self.prior_built_sha256.push(std::mem::take(&mut self.built_sha256));
        }
        self.built_sha256 = new_sha;
    }

    /// The SHA-256 values that mean "still the container Magnolia mounted".
    pub(super) fn ours_sha(&self, sha: &str) -> bool {
        (!self.built_sha256.is_empty() && self.built_sha256 == sha) || self.prior_built_sha256.iter().any(|h| h == sha)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct PatchedSlotBackup {
    /// Relative path under Game\ (e.g. "DATA/FINAL/Champions/Zaahen.wad.client")
    pub(crate) target_rel: String,
    pub(crate) slot_offset: u64,
    pub(crate) slot_csz: usize,
    /// File holding the original bytes, with those of the other slots of the same part.
    pub(crate) backup_chunk_path: String,
    /// Where they start in it. 0 in older states: one file per slot.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) backup_offset: u64,
    pub(crate) orig_chunk_sha256: String,
    pub(crate) stub_link_path: String,
    #[serde(default)]
    pub(crate) owner_mod: String,
    /// SHA-256 of the exact bytes Magnolia wrote into the slot. Empty in older state files.
    #[serde(default)]
    pub(crate) written_sha256: String,
    /// [`wad_layout`] of the patched WAD (in-place writes never change it): a slot holding neither
    /// the original nor the written bytes of a WAD whose layout is unchanged is an interrupted
    /// write, restored from its backup. Empty in older states.
    #[serde(default)]
    pub(crate) wad_layout: String,
    /// Commit order (see [`ReplacedWadBackup::seq`]). 0 in older states.
    #[serde(default)]
    pub(crate) seq: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl PatchedSlotBackup {
    /// The original bytes of the slot as backed up, not checked.
    pub(super) fn read_backup(&self) -> std::io::Result<Vec<u8>> {
        let mut f = File::open(&self.backup_chunk_path)?;
        f.seek(SeekFrom::Start(self.backup_offset))?;
        let mut bytes = Vec::new();
        f.take(self.slot_csz as u64).read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

/// One applied mod. A mod applied in several parts (see `classify`) has one entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AppliedModEntry {
    pub mod_name: String,
    pub mod_path: String,
    /// Display label only (a champion name, or a part label such as "UI/HUD"); joined with " + " when
    /// several parts were applied. Never use it to decide anything.
    pub champion: String,
    /// See `AppliedRecord::skin_id`.
    #[serde(default)]
    pub skin_id: u32,
}

/// The names of `mods` as the state shows them together.
pub(super) fn joined_names(mods: &[AppliedModEntry]) -> String {
    mods.iter().map(|m| m.mod_name.as_str()).collect::<Vec<_>>().join(" + ")
}

pub(super) fn state_file(state_dir: &Path) -> PathBuf {
    state_dir.join("active_state.json")
}

/// Read and parse `<state_dir>/active_state.json`, `None` if absent or unreadable (display-only
/// readers; anything that plans, applies or restores uses [`load_state`], and the GUI reports a
/// damaged file through [`state_problem`]).
pub(super) fn read_state_lenient(state_dir: &Path) -> Option<ActiveState> {
    load_state(state_dir).ok().flatten()
}

/// The state in `state_dir`: `Ok(None)` when no mod is applied, an error naming the file when it
/// exists but cannot be read or parsed. A damaged state never reads as "no mods applied" (that
/// would apply over modded files and orphan the backups); nothing is deleted.
pub(crate) fn load_state(state_dir: &Path) -> Result<Option<ActiveState>> {
    let path = state_file(state_dir);
    let txt = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(state_damaged(state_dir, &e.to_string())),
    };
    serde_json::from_str::<ActiveState>(&txt).map(Some).map_err(|e| state_damaged(state_dir, &e.to_string()))
}

fn state_damaged(state_dir: &Path, why: &str) -> anyhow::Error {
    anyhow!(
        "Magnolia's record of the applied mods ({}) is damaged ({why}). Nothing was changed and every backup in {} is kept. \
         Repair the game in the Riot client to get stock files back, then delete that file.",
        state_file(state_dir).display(),
        state_dir.join("backups").display()
    )
}

/// Write the state file atomically (see [`write_atomic`]). The rename is on disk too when this returns:
/// the game may be on another drive, and its files are written next.
pub(super) fn write_state(path: &Path, state: &ActiveState) -> Result<()> {
    write_atomic(path, serde_json::to_string_pretty(state)?.as_bytes())?;
    OpenOptions::new().write(true).open(path)?.sync_all().with_context(|| format!("cannot flush {}", path.display()))
}

pub(super) fn remove_file_quiet(path: &str) {
    if !path.is_empty() {
        let _ = fs::remove_file(path);
    }
}

/// `N` of a state file named `s<N>_…` (backups and built containers), if the name has that form.
pub(super) fn stack_prefix_of(path: &str) -> Option<usize> {
    let name = Path::new(path).file_name()?.to_str()?;
    let (head, _) = name.strip_prefix('s')?.split_once('_')?;
    head.parse().ok()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct ActiveState {
    pub(crate) applied_at_unix: u64,
    pub(crate) mod_name: String,
    pub(crate) mod_path: String,
    pub(crate) champion: String,
    /// See `AppliedRecord::skin_id`.
    #[serde(default)]
    pub(crate) skin_id: u32,
    pub(crate) game_dir: String,
    #[serde(default)]
    pub(crate) applied_mods: Vec<AppliedModEntry>,
    pub(crate) replaced_wads: Vec<ReplacedWadBackup>,
    pub(crate) patched_slots: Vec<PatchedSlotBackup>,
    /// `GameIndex::fingerprint()` of the install when a mod was last applied. Empty in older state files.
    #[serde(default)]
    pub(crate) game_fingerprint: String,
    /// How each mod was applied, keyed by normalized mod path. Empty in older state files.
    #[serde(default)]
    pub(crate) applied_records: BTreeMap<String, AppliedRecord>,
    /// Files of each mod that were deliberately not installed (`ApplyOutcome::skipped`), keyed by
    /// normalized mod path; mods without skipped files have no entry.
    #[serde(default)]
    pub(crate) skipped_files: BTreeMap<String, Vec<String>>,
    /// The names shown for skins, by key (`state::names`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) names: BTreeMap<String, String>,
}

impl ActiveState {
    /// The applied mods, oldest first (a legacy state names its one mod in its own fields).
    pub(crate) fn mods_list(&self) -> Vec<AppliedModEntry> {
        if !self.applied_mods.is_empty() {
            self.applied_mods.clone()
        } else {
            vec![AppliedModEntry {
                mod_name: self.mod_name.clone(),
                mod_path: self.mod_path.clone(),
                champion: self.champion.clone(),
                skin_id: self.skin_id,
            }]
        }
    }

    /// The container mounted at `mount` (normalized), if any.
    pub(super) fn container_at(&self, mount: &str) -> Option<&ReplacedWadBackup> {
        self.replaced_wads.iter().find(|rw| norm_path(&rw.target_rel) == mount)
    }

    /// Every mount that holds a container (normalized).
    pub(crate) fn used_mounts_lower(&self) -> HashSet<String> {
        self.replaced_wads.iter().map(|r| norm_path(&r.target_rel)).collect()
    }

    /// The spare slots of `w` (path hashes) the applied mods hold, write or name: all of them when
    /// how a mod was applied is not known.
    pub(crate) fn held_spare_slots(&self, index: &GameIndex, w: &ContainerWad) -> HashSet<u64> {
        let slots = w.slots.iter().filter_map(ContainerSlot::hash);
        let known = self.records_known();
        let Some(toc) = index.toc(&w.wad_path).ok().filter(|_| known) else { return slots.collect() };
        self.written_or_used(&w.wad_path, &toc, slots)
    }

    /// The files of `shaders` (path hashes) the applied mods wrote or use as they are: all of them when
    /// how a mod was applied is not known.
    pub(crate) fn held_shader_hashes(&self, index: &GameIndex, shaders: &[SpareShader]) -> HashSet<u64> {
        let all = shaders.iter().flat_map(|s| s.files());
        let known = self.records_known();
        let Some((rel, toc)) =
            shaders.first().filter(|_| known).and_then(|s| Some((&s.wad_rel, index.toc(&s.wad_rel).ok()?)))
        else {
            return all.collect();
        };
        self.written_or_used(rel, &toc, all)
    }

    /// The entries `hashes` of the WAD `rel` (`toc`) that the applied mods wrote over or use
    /// ([`AppliedRecord::spare_used`]), and those it does not have.
    fn written_or_used(&self, rel: &str, toc: &Toc, hashes: impl Iterator<Item = u64>) -> HashSet<u64> {
        let rel = norm_path(rel);
        let written: HashSet<u64> =
            self.patched_slots.iter().filter(|p| norm_path(&p.target_rel) == rel).map(|p| p.slot_offset).collect();
        let used: HashSet<u64> = self.applied_records.values().flat_map(|r| r.spare_used.iter().copied()).collect();
        hashes.filter(|h| used.contains(h) || toc.get(*h).is_none_or(|e| written.contains(&(e.off as u64)))).collect()
    }

    /// Whether every applied mod has a record of this version, which names what it uses.
    fn records_known(&self) -> bool {
        self.mods_list()
            .iter()
            .all(|m| self.applied_records.get(&norm_path(&m.mod_path)).is_some_and(|r| r.applier == APPLIER_VERSION))
    }

    /// `(normalized WAD, offset)` of every stock slot a mod wrote over.
    pub(super) fn used_slots_lower(&self) -> HashSet<(String, u64)> {
        self.patched_slots.iter().map(|p| (norm_path(&p.target_rel), p.slot_offset)).collect()
    }

    /// The highest commit number of its records ([`ReplacedWadBackup::seq`]).
    pub(super) fn last_seq(&self) -> u64 {
        let wads = self.replaced_wads.iter().map(|r| r.seq);
        wads.chain(self.patched_slots.iter().map(|p| p.seq)).max().unwrap_or(0)
    }

    /// First file-name prefix index (`s<N>_…`) not used by any backup or built container of this
    /// state. Never reuses the index of a mod that is still applied, even after mods in the middle of
    /// the stack were removed (reusing it would overwrite that mod's backups or its hardlinked
    /// container clone).
    pub(crate) fn next_stack_idx(&self) -> usize {
        let files = self
            .replaced_wads
            .iter()
            .flat_map(|r| [r.backup_path.as_str(), r.built_wad_path.as_str()])
            .chain(self.patched_slots.iter().map(|p| p.backup_chunk_path.as_str()));
        files.filter_map(stack_prefix_of).map(|n| n + 1).fold(self.mods_list().len(), usize::max)
    }

    /// Original stored bytes of every stock slot the active mods overwrote, from their verified
    /// backups: `(Game-relative WAD, chunk offset, bytes)`, oldest patch first (the first backup of
    /// a slot holds the stock bytes). A backup that is missing or fails its SHA-256 is an error:
    /// planning would otherwise read another mod's bytes (a stub BIN, a rewritten file) as stock.
    pub(crate) fn original_chunks(&self) -> Result<Vec<(String, u32, Vec<u8>)>> {
        self.patched_slots
            .iter()
            .map(|ps| {
                let bad = |why: String| {
                    anyhow!(
                        "cannot read the stock content of {} at offset {}: its backup {} {why}. Restore the applied mods first \
                         (Stop patcher); if that fails too, repair the game in the Riot client.",
                        ps.target_rel,
                        ps.slot_offset,
                        ps.backup_chunk_path
                    )
                };
                let bytes = ps.read_backup().map_err(|e| bad(format!("cannot be read ({e})")))?;
                let off = u32::try_from(ps.slot_offset).map_err(|_| bad("has an offset past 4 GiB".into()))?;
                if bytes.len() != ps.slot_csz || sha256_bytes(&bytes) != ps.orig_chunk_sha256 {
                    return Err(bad("is damaged (SHA-256 mismatch)".into()));
                }
                Ok((ps.target_rel.replace('\\', "/"), off, bytes))
            })
            .collect()
    }

    /// Whether the mod at `mod_path` is applied (normalized comparison; legacy entries without a path never match).
    pub(super) fn has_mod_path(&self, mod_path: &str) -> bool {
        let key = norm_path(mod_path);
        self.mods_list().iter().any(|m| !m.mod_path.is_empty() && norm_path(&m.mod_path) == key)
    }
}
