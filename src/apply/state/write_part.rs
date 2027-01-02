//! Writing one planned part of a mod: its containers and stock slots, with their backups.

use super::applier::Applier;
use super::dry_run::DryMount;
use super::part::spare_as_patches;
use super::*;
use crate::files::norm_path;
use crate::formats::wad;
use crate::game::livecheck::{replaceable_mount, ContainerStore, LiveEnv};
use anyhow::{anyhow, bail, Result};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// The part being written.
pub(super) struct Writing<'x> {
    /// The install the part was planned on: it spells the mounts and gives the live check its stock WADs.
    pub(super) index: &'x GameIndex,
    /// The installed locale the part was planned with.
    pub(super) locale: &'x str,
    pub(super) mod_name: &'x str,
    pub(super) mod_path: &'x str,
    pub(super) part: &'x PlannedPart<'x>,
    /// Its number in the mod, and the containers built for the mod already.
    pub(super) number: usize,
    pub(super) shelf: &'x Shelf,
    /// `N` of the `s<N>_…` files made for it.
    pub(super) stack_idx: usize,
}

/// A container the part being written has files in.
pub(super) struct Target<'c> {
    /// The mount as the install spells it.
    pub(super) mount: String,
    pub(super) cw: &'c ContainerWad,
    /// Mounted already, by an earlier part or mod; else it is built and swapped in.
    pub(super) joined: bool,
    /// The file its slots are written to: the mounted WAD (its copy in a dry run), or the new container.
    pub(super) file: PathBuf,
    /// SHA-256 and layout of the new container, when it was built ahead.
    pub(super) identity: Option<(String, String)>,
}

/// Delete the files made for the containers of `targets` that were not mounted yet.
fn discard_built(targets: &[Target]) {
    targets.iter().filter(|t| !t.joined).for_each(|t| remove_file_quiet(&t.file.to_string_lossy()));
}

impl<'a> Applier<'a> {
    /// Write one planned part. Real applies commit the state before the first game file is touched; the
    /// caller rolls the mod back when this fails.
    pub(super) fn write_part(&mut self, w: &Writing) -> Result<ApplyOutcome> {
        let t0 = Instant::now();
        let (part, label) = (w.part, &w.part.label);
        let dirs = StateDirs::create(&self.state_dir)?;
        let state = load_state(&self.state_dir)?;
        let mut used_mounts = state.as_ref().map(ActiveState::used_mounts_lower).unwrap_or_default();
        used_mounts.extend(self.dry_mounts.iter().map(|m| norm_path(&m.mount)));
        let mut targets = self.targets(w, state.as_ref(), &dirs)?;
        self.check_new_mounts(w, &dirs, &used_mounts, &targets)?;
        let prepared = self.build(w, state.as_ref(), &dirs, &used_mounts, &mut targets)?;
        let slots: usize = prepared.containers.iter().map(Vec::len).sum();
        eprintln!(
            "[BUILD] {}, {label}: {slots} container slot(s) and {} stock slot(s) ({} of them unused by the game) aligned, XXH3-64 verified, in {:.2}s",
            w.mod_name,
            prepared.patches.len(),
            part.directives.containers.iter().filter(|c| c.is_spare()).map(|c| c.slots.len()).sum::<usize>(),
            t0.elapsed().as_secs_f64()
        );
        let mounts_where = |joined: bool| -> Vec<String> {
            let mut v: Vec<String> =
                targets.iter().filter(|t| t.joined == joined).map(|t| norm_path(&t.mount)).collect();
            v.sort();
            v
        };
        let outcome = ApplyOutcome {
            mounts: mounts_where(false),
            shared_mounts: mounts_where(true),
            warnings: part.warnings.clone(),
            stock_writes: part.stock_writes.clone(),
            skipped: part.skipped.clone(),
        };
        if self.dry_run {
            self.keep_dry(&targets, &prepared)?;
            return Ok(outcome);
        }

        let (state, new_wads) =
            self.commit(w, state, &dirs, &targets, &prepared).inspect_err(|_| discard_built(&targets))?;
        let t_swap = Instant::now();
        for (t, writes) in targets.iter().zip(&prepared.containers) {
            if t.joined {
                write_slots_in_place(&t.file, &slot_bytes(writes))?;
            }
            self.held.entry(norm_path(&t.mount)).or_default().extend(writes.iter().map(|w| w.off));
        }
        swap_in_built_wads(&self.game_dir, &new_wads)?;
        write_stock_slot_patches(&self.game_dir, &prepared.patches)?;
        println!(
            "APPLIED '{}' ({label}) in {:.1} ms swap ({:.2}s): {} container(s) mounted, {} shared, {slots} container slot(s), {} stock slot(s); {} active mod(s)",
            w.mod_name,
            t_swap.elapsed().as_secs_f64() * 1000.0,
            t0.elapsed().as_secs_f64(),
            outcome.mounts.len(),
            outcome.shared_mounts.len(),
            prepared.patches.len(),
            state.mods_list().len()
        );
        Ok(outcome)
    }

    /// The containers the part has files in, in the order of its directives.
    fn targets(&mut self, w: &Writing, state: Option<&ActiveState>, dirs: &StateDirs) -> Result<Vec<Target<'a>>> {
        let mut targets: Vec<Target> = Vec::new();
        for (k, pc) in w.part.directives.containers.iter().filter(|pc| !pc.is_spare()).enumerate() {
            let cw = self
                .catalog
                .wads
                .iter()
                .find(|w| w.id == pc.container)
                .ok_or_else(|| anyhow!("container {} is not in the catalog", pc.container))?;
            let mount =
                w.index.rel(&pc.mount).ok_or_else(|| anyhow!("the mount {} is not installed", pc.mount))?.to_string();
            if replaceable_mount(w.index, w.locale, &mount).is_none() {
                bail!("{mount} is not a mount Magnolia may replace");
            }
            let mounted = self.mounted(state, &norm_path(&pc.mount), dirs)?;
            if let Some((other, _)) = mounted.as_ref().filter(|m| m.0 != pc.container) {
                bail!("the plan needs container {} at {mount}, but {other} is mounted there", pc.container);
            }
            let joined = mounted.is_some();
            let file = mounted.map(|m| m.1).unwrap_or_else(|| {
                let of = cw.wad_path.replace(['/', '\\'], "_");
                dirs.built.join(format!("s{}_{}{k}_{}_{of}", w.stack_idx, w.part.tag, cw.patch))
            });
            targets.push(Target { mount, cw, joined, file, identity: None });
        }
        Ok(targets)
    }

    /// The container mounted at `mount` by what was applied before, if any: its catalog id and the file to
    /// write into. A dry run works on a copy of a container the active mods mounted.
    fn mounted(
        &mut self,
        state: Option<&ActiveState>,
        mount: &str,
        dirs: &StateDirs,
    ) -> Result<Option<(String, PathBuf)>> {
        if let Some(m) = self.dry_mounts.iter().find(|m| norm_path(&m.mount) == mount) {
            return Ok(Some((m.container.clone(), m.file.clone())));
        }
        let Some(rw) = state.and_then(|st| st.container_at(mount)) else { return Ok(None) };
        let live = self.game_dir.join(&rw.target_rel);
        if !self.dry_run {
            return Ok(Some((rw.container_id.clone(), live)));
        }
        let file = dirs.built.join(format!("dry_active_{}", rw.target_rel.replace(['/', '\\'], "_")));
        copy_to_new(&live, &file)?;
        self.dry_mounts.push(DryMount {
            mount: rw.target_rel.clone(),
            container: rw.container_id.clone(),
            file: file.clone(),
        });
        Ok(Some((rw.container_id.clone(), file)))
    }

    /// Check every container this part mounts against the live install, with the containers mounted
    /// already and each other, before anything is built or written.
    fn check_new_mounts(
        &self,
        w: &Writing,
        dirs: &StateDirs,
        used: &HashSet<String>,
        targets: &[Target],
    ) -> Result<()> {
        let new: Vec<&Target> = targets.iter().filter(|t| !t.joined).collect();
        if new.is_empty() {
            return Ok(());
        }
        let _guard = self.dry_run.then(|| self.dry_mounts_in_place(w.index));
        let mut others: Vec<String> = used.iter().cloned().collect();
        others.sort();
        let live = LiveEnv::new(w.index, w.locale, self.catalog, &others);
        let tocs: Vec<Arc<wad::Toc>> = new.iter().map(|t| ContainerStore::global().toc(t.cw)).collect::<Result<_>>()?;
        for (k, t) in new.iter().enumerate() {
            let with: Vec<(&str, &wad::Toc)> = new
                .iter()
                .zip(&tocs)
                .enumerate()
                .filter(|(o, _)| *o != k)
                .map(|(_, (o, toc))| (o.mount.as_str(), toc.as_ref()))
                .collect();
            let original = ensure_container_cached(&dirs.cache, t.cw)?;
            live.recheck_file(&format!("{} {}", t.cw.patch, t.cw.wad_path), &original, &t.mount, &with)?;
        }
        Ok(())
    }

    /// The exact bytes of the part, checked, with its new containers built. No game file changes; when this
    /// fails, nothing it made is left.
    fn build(
        &mut self,
        w: &Writing,
        state: Option<&ActiveState>,
        dirs: &StateDirs,
        used_mounts: &HashSet<String>,
        targets: &mut [Target],
    ) -> Result<PreparedPart> {
        for t in targets.iter_mut().filter(|t| !t.joined) {
            if let Some(built) = w.shelf.take(w.number, &t.cw.id) {
                t.identity = built.move_to(&t.file).is_ok().then(|| (built.sha256.clone(), built.layout.clone()));
            }
        }
        let targets = &*targets;
        let new: Vec<(PathBuf, &Path)> = targets
            .iter()
            .filter(|t| !t.joined && t.identity.is_none())
            .map(|t| Ok((ensure_container_cached(&dirs.cache, t.cw)?, t.file.as_path())))
            .collect::<Result<_>>()?;
        // The bytes are made while the new containers are copied.
        let (copied, prepared) = std::thread::scope(|s| {
            let copies: Vec<_> = new.iter().map(|(src, dst)| s.spawn(move || copy_to_new(src, dst))).collect();
            let prepared = (w.part.prepare)().and_then(|p| spare_as_patches(w.index, &w.part.directives, p));
            let copied: Result<Vec<u64>> =
                copies.into_iter().map(|c| c.join().unwrap_or_else(|p| std::panic::resume_unwind(p))).collect();
            (copied, prepared)
        });
        let built = copied.and(prepared).and_then(|mut prepared| {
            self.check_slots(state, targets, &prepared, dirs)?;
            let patched = wads_with_patched_slots(state, self.dry_slots.iter().map(|(w, _)| w));
            check_mounts_and_patches(targets, &prepared.patches, used_mounts, &patched)?;
            for (t, writes) in targets.iter().zip(&prepared.containers) {
                if t.joined || t.identity.is_some() {
                    continue;
                }
                write_slots_in_place(&t.file, &slot_bytes(writes))?;
            }
            for p in &mut prepared.patches {
                p.orig_chunk = read_slot_chunk(&self.game_dir.join(&p.target_rel), &p.slot)?;
            }
            Ok(prepared)
        });
        built.inspect_err(|_| discard_built(targets))
    }

    /// No slot is written twice: container slots against what every mounted container already
    /// holds, stock slots against those other parts and mods patched. The stock entries must still
    /// be the ones the part was planned with.
    fn check_slots(
        &mut self,
        state: Option<&ActiveState>,
        targets: &[Target],
        prepared: &PreparedPart,
        dirs: &StateDirs,
    ) -> Result<()> {
        if prepared.containers.len() != targets.len() {
            bail!("internal error: {} container(s) planned, {} prepared", targets.len(), prepared.containers.len());
        }
        for (t, writes) in targets.iter().zip(&prepared.containers) {
            let mut seen: HashSet<u32> = HashSet::with_capacity(writes.len());
            if let Some(w) = writes.iter().find(|w| !seen.insert(w.off)) {
                bail!("internal error: two writes at offset {} of {}", w.off, t.cw.wad_path);
            }
            if !t.joined {
                continue;
            }
            let key = norm_path(&t.mount);
            if !self.held.contains_key(&key) {
                let rw = state.and_then(|st| st.container_at(&key)).expect("a mounted container is in the state");
                let original = ensure_container_cached(&dirs.cache, t.cw)?;
                self.held.insert(key.clone(), written_offsets(rw, t.cw, &original, &t.file)?);
            }
            if let Some(w) = writes.iter().find(|w| self.held[&key].contains(&w.off)) {
                bail!("the slot at offset {} of the container at {} is already written", w.off, t.mount);
            }
        }
        let mut patched: HashSet<(String, u64)> = state.map(ActiveState::used_slots_lower).unwrap_or_default();
        patched.extend(self.dry_slots.iter().cloned());
        let mut tocs: HashMap<String, wad::Toc> = HashMap::new();
        for p in &prepared.patches {
            let rel = norm_path(&p.target_rel);
            if patched.contains(&(rel.clone(), p.slot.off as u64)) {
                bail!("{} ({}) is already patched by another active mod", p.link, p.target_rel);
            }
            if !tocs.contains_key(&rel) {
                tocs.insert(rel.clone(), wad::read_toc(&self.game_dir.join(&p.target_rel))?);
            }
            if tocs[&rel].get(p.slot.path_hash) != Some(&p.slot) {
                bail!("{} changed since this mod was planned (is the game being updated?)", p.target_rel);
            }
        }
        Ok(())
    }

    /// Back up every file the part changes, then commit the state with it. Returns the new state and the
    /// records of the containers to swap in.
    fn commit(
        &self,
        w: &Writing,
        mut state: Option<ActiveState>,
        dirs: &StateDirs,
        targets: &[Target],
        prepared: &PreparedPart,
    ) -> Result<(ActiveState, Vec<ReplacedWadBackup>)> {
        let backup_name = |what: String| format!("s{}_{}_{what}", w.stack_idx, w.part.tag);
        let with_writes = || targets.iter().zip(&prepared.containers);
        let mut new_wads = Vec::new();
        for (k, (t, writes)) in with_writes().enumerate().filter(|(_, (t, _))| !t.joined) {
            let built = BuiltMount {
                target_rel: t.mount.clone(),
                container_id: t.cw.id.clone(),
                built_path: t.file.clone(),
                identity: t.identity.clone(),
                used_offsets: writes.iter().map(|w| w.off).collect(),
            };
            let name = backup_name(format!("replaced_{k}.wad.bak"));
            new_wads.push(backup_replaced_wad(&self.game_dir, &dirs.backups, &name, &built, w.mod_path)?);
        }
        let new_slots =
            backup_patched_slots(&dirs.backups, &backup_name("slots.bak".into()), &prepared.patches, w.mod_path)?;
        // Containers that are mounted already: record the slots and the SHA-256 each will
        // have; the current one stays accepted (the write happens after the commit and may
        // not complete).
        let joined: Vec<(&Target, &Vec<SlotWrite>)> = with_writes().filter(|(t, _)| t.joined).collect();
        let shas: Vec<String> = joined
            .par_iter()
            .map(|(t, writes)| sha256_file_patched(&t.file, &slot_bytes(writes)))
            .collect::<Result<_>>()?;
        for ((t, writes), sha) in joined.into_iter().zip(shas) {
            let mount = norm_path(&t.mount);
            let rw = state
                .iter_mut()
                .flat_map(|st| &mut st.replaced_wads)
                .find(|rw| norm_path(&rw.target_rel) == mount)
                .expect("a mounted container is in the state");
            rw.used_offsets.extend(writes.iter().map(|w| w.off));
            rw.piggyback.extend(PiggybackSlot::of(w.mod_path, writes.iter().map(|w| w.off)));
            rw.expect_rewrite(sha);
        }
        let entry = AppliedModEntry {
            mod_name: w.mod_name.to_string(),
            mod_path: w.mod_path.to_string(),
            champion: w.part.label.clone(),
            skin_id: 0,
        };
        let state = commit_state(&state_file(&self.state_dir), state, entry, &self.game_dir, &new_wads, &new_slots)?;
        Ok((state, new_wads))
    }
}

/// No in-place write into a WAD a container replaces (it would land in the container), and no container
/// over a WAD with slots patched in place (it would hide them). `used_mounts`: mounted already;
/// `patched`: [`wads_with_patched_slots`] before this part.
pub(super) fn check_mounts_and_patches(
    targets: &[Target],
    patches: &[StockSlotPatch],
    used_mounts: &HashSet<String>,
    patched: &HashSet<String>,
) -> Result<()> {
    let written: HashSet<String> = patches.iter().map(|p| norm_path(&p.target_rel)).collect();
    let mounts = targets.iter().map(|t| norm_path(&t.mount)).chain(used_mounts.iter().cloned());
    if let Some(w) = mounts.into_iter().find(|m| written.contains(m)) {
        bail!("UNHANDLED: this part patches {w} in place, but a container is mounted over it");
    }
    if let Some(t) = targets.iter().find(|t| !t.joined && patched.contains(&norm_path(&t.mount))) {
        bail!("UNHANDLED: refusing to mount a container over {}: it holds slots patched in place, which the container would hide", t.mount);
    }
    Ok(())
}
