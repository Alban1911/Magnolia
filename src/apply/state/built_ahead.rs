//! Containers built before they are asked for: copying and flushing one takes longer than all the rest of writing a
//! mod.

use super::container::{sha256_file, wad_layout};
use super::{copy_to_new, ensure_container_cached, slot_bytes, write_slots_in_place};
use crate::catalog::Catalog;
use crate::files::norm_path;
use crate::planning::stack_solver::open::PlannedMod;
use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// A container with the files of a part in it, on disk. Deleted when it is not used.
pub(super) struct BuiltContainer {
    file: PathBuf,
    size: u64,
    pub(super) sha256: String,
    pub(super) layout: String,
}

impl BuiltContainer {
    /// Make it the file `to`.
    pub(super) fn move_to(&self, to: &Path) -> Result<()> {
        Ok(fs::rename(&self.file, to)?)
    }
}

impl Drop for BuiltContainer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
    }
}

/// The containers built ahead for a mod, by the number of its part and their catalog id.
#[derive(Default)]
pub(crate) struct Shelf(Mutex<HashMap<(usize, String), BuiltContainer>>);

impl Shelf {
    pub(super) fn take(&self, part: usize, container: &str) -> Option<BuiltContainer> {
        self.0.lock().unwrap().remove(&(part, container.to_string()))
    }

    /// Their size on disk.
    pub(crate) fn size(&self) -> u64 {
        self.0.lock().unwrap().values().map(|b| b.size).sum()
    }
}

fn folder(state_dir: &Path) -> PathBuf {
    state_dir.join("ahead")
}

/// Delete what a crash left.
pub(crate) fn forget_built_ahead(state_dir: &Path) {
    let _ = fs::remove_dir_all(folder(state_dir));
}

/// The containers `planned` mounts that are not on its shelf: the number of the part and the place in its directives.
/// `shared`: the mounts (normalized) that hold a container already when it is written.
pub(crate) fn not_built(planned: &PlannedMod, shared: &HashSet<String>) -> Vec<(usize, usize)> {
    let shelf = planned.shelf.0.lock().unwrap();
    // The next parts write into the same container.
    let mut mounted = shared.clone();
    let mut out = Vec::new();
    for (n, (_, part)) in planned.parts.iter().enumerate() {
        for (i, pc) in part.directives.containers.iter().enumerate().filter(|(_, pc)| !pc.is_spare()) {
            if mounted.insert(norm_path(&pc.mount)) && !shelf.contains_key(&(n, pc.container.clone())) {
                out.push((n, i));
            }
        }
    }
    out
}

/// Build what is [`not_built`].
pub(crate) fn build_ahead(
    planned: &PlannedMod,
    catalog: &Catalog,
    state_dir: &Path,
    shared: &HashSet<String>,
) -> Result<()> {
    static MADE: AtomicUsize = AtomicUsize::new(0);
    for (n, i) in not_built(planned, shared) {
        let part = &planned.parts[n].1;
        let id = &part.directives.containers[i].container;
        let cw = catalog.wads.iter().find(|w| w.id == *id);
        let cw = cw.ok_or_else(|| anyhow!("container {id} is not in the catalog"))?;
        fs::create_dir_all(folder(state_dir))?;
        let file = folder(state_dir).join(format!("{}.wad", MADE.fetch_add(1, Ordering::Relaxed)));
        // From here on it is deleted when something fails.
        let mut built = BuiltContainer { file, size: 0, sha256: String::new(), layout: String::new() };
        built.size = copy_to_new(&ensure_container_cached(&state_dir.join("cache"), cw)?, &built.file)?;
        write_slots_in_place(&built.file, &slot_bytes(&(part.prepare)()?.containers[i]))?;
        built.sha256 = sha256_file(&built.file)?;
        built.layout = wad_layout(&built.file)?;
        planned.shelf.0.lock().unwrap().insert((n, id.clone()), built);
    }
    Ok(())
}
