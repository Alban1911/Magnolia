//! Dry runs of an [`Applier`]: what the developer examples and the tests apply without touching the
//! game, and the check of what they built.

use super::applier::Applier;
use super::write_part::Target;
use super::{slot_bytes, write_slots_in_place, PreparedPart};
use crate::files::norm_path;
use crate::formats::wad::{self, TocEntry};
use crate::game::index::GameIndex;
use crate::game::livecheck::{plan_mounts, ContainerStore, LiveEnv, PlannedMountsGuard};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

/// A container a dry run built: what a real apply would have mounted.
#[derive(Debug, Clone)]
pub(super) struct DryMount {
    /// Game-relative mount WAD.
    pub(super) mount: String,
    /// Catalog container id.
    pub(super) container: String,
    /// The built file, with every slot written so far.
    pub(super) file: PathBuf,
}

impl Applier<'_> {
    /// Makes the live checks see the containers a dry run built as mounted, until dropped.
    pub(super) fn dry_mounts_in_place(&self, index: &GameIndex) -> PlannedMountsGuard {
        plan_mounts(self.dry_mounts.iter().map(|m| (index.abs(&m.mount), m.file.clone())).collect())
    }

    /// The end of a dry run's part: its slots go to the container copies, and the chunks it would write
    /// to stock WADs are checked.
    pub(super) fn keep_dry(&mut self, targets: &[Target], prepared: &PreparedPart) -> Result<()> {
        for (t, writes) in targets.iter().zip(&prepared.containers) {
            if t.joined {
                write_slots_in_place(&t.file, &slot_bytes(writes))?;
            } else {
                self.dry_mounts.push(DryMount {
                    mount: t.mount.clone(),
                    container: t.cw.id.clone(),
                    file: t.file.clone(),
                });
            }
            self.held.entry(norm_path(&t.mount)).or_default().extend(writes.iter().map(|w| w.off));
        }
        for p in &prepared.patches {
            verify_chunk(&p.slot, &p.bytes).with_context(|| format!("{} in {}", p.link, p.target_rel))?;
        }
        self.dry_slots.extend(prepared.patches.iter().map(|p| (norm_path(&p.target_rel), p.slot.off as u64)));
        Ok(())
    }

    /// Check the containers a dry run built, independently of the code that wrote them: the size
    /// and table of contents of the original container, a valid chunk in every slot written
    /// ([`verify_chunk`]) and the original bytes everywhere else; and that they may be mounted
    /// together on the install. Returns the number of slots written.
    pub(crate) fn verify_dry_run(&self, index: &GameIndex) -> Result<usize> {
        let mut slots = 0;
        let _guard = self.dry_mounts_in_place(index);
        for m in &self.dry_mounts {
            let what = || format!("container {} built for {}", m.container, m.mount);
            let cw = self
                .catalog
                .wads
                .iter()
                .find(|w| w.id == m.container)
                .ok_or_else(|| anyhow!("{} is not in the catalog", what()))?;
            let original = ContainerStore::global().file(cw)?;
            let (a, b) = (fs::read(&original)?, fs::read(&m.file)?);
            let (toc, built) = (wad::read_toc(&original)?, wad::read_toc(&m.file)?);
            if a.len() != b.len() || toc.entries() != built.entries() {
                bail!("{}: its size or table of contents changed", what());
            }
            let written = self.held.get(&norm_path(&m.mount)).cloned().unwrap_or_default();
            let mut seen: HashSet<u32> = HashSet::new();
            let mut holes: Vec<(usize, usize)> = Vec::new();
            for e in toc.iter().filter(|e| written.contains(&e.off) && seen.insert(e.off)) {
                let (from, to) = (e.off as usize, e.off as usize + e.csz as usize);
                verify_chunk(e, &b[from..to]).with_context(|| format!("{}, slot {:016x}", what(), e.path_hash))?;
                holes.push((from, to));
            }
            slots += holes.len();
            if seen.len() != written.len() {
                bail!("{}: {} of its written offsets are no slots", what(), written.len() - seen.len());
            }
            holes.sort_unstable();
            let mut at = 0;
            for (from, to) in holes.into_iter().chain([(a.len(), a.len())]) {
                if from > at && a[at..from] != b[at..from] {
                    bail!("{}: bytes outside the slots written changed (between {at} and {from})", what());
                }
                at = at.max(to);
            }
            let others: Vec<String> =
                self.dry_mounts.iter().filter(|o| o.mount != m.mount).map(|o| o.mount.clone()).collect();
            let errors = LiveEnv::new(index, &self.locale, self.catalog, &others).check_toc(&built, &m.mount).errors();
            if !errors.is_empty() {
                bail!("{} cannot be mounted with the others: {}", what(), errors.join("; "));
            }
        }
        Ok(slots)
    }
}

/// Check that `bytes` are a valid chunk for `slot`, the way the game reads it: exact length,
/// checksum, and content that decodes to the length the table of contents says.
pub(crate) fn verify_chunk(slot: &TocEntry, bytes: &[u8]) -> Result<()> {
    if bytes.len() != slot.csz as usize {
        bail!("{} bytes for a chunk of {}", bytes.len(), slot.csz);
    }
    let sum = xxhash_rust::xxh3::xxh3_64(bytes);
    if sum != slot.checksum {
        bail!("checksum {sum:016x} instead of {:016x}", slot.checksum);
    }
    let len = match slot.typ {
        wad::TYPE_RAW => bytes.len(),
        wad::TYPE_ZSTD => zstd::stream::decode_all(bytes)?.len(),
        t => bail!("a chunk of storage type {t}"),
    };
    if len != slot.usz as usize {
        bail!("decodes to {len} bytes instead of {}", slot.usz);
    }
    Ok(())
}
