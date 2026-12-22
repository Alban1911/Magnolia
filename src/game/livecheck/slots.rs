//! Which slots of a container may be written, and the warning for what breaks in modes the user does
//! not play.

use super::env::LiveEnv;
use super::modes::{modes_of, GameMode};
use crate::catalog::{ContainerSlot, ContainerWad};
use crate::files::norm_path;
use crate::packing::pack::{self, SlotUse};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

impl LiveEnv<'_> {
    /// The installed WADs holding `slot_hash`, stock ones and not `mount`, with the modes that mount them.
    pub(super) fn slot_owner_modes(&self, slot_hash: u64, mount: &str) -> Vec<(String, Vec<GameMode>)> {
        let ex = self.excluded_for(mount);
        let ex_refs: Vec<&str> = ex.iter().map(String::as_str).collect();
        self.index
            .owners_of_excluding(slot_hash, &ex_refs)
            .into_iter()
            .map(|o| (o.to_string(), modes_of(self.index, o, &self.locale, &self.universe)))
            .collect()
    }

    /// Per index into `GameIndex::wads`, whether the WAD forbids the slots it holds of a container at
    /// `mount`: its content is stock, it is not the replaced mount, and an enabled mode mounts it.
    /// Computed once per mount.
    fn slot_blockers(&self, mount: &str) -> Arc<Vec<bool>> {
        let mut memo = self.slot_blockers.lock().unwrap();
        if let Some(b) = memo.get(mount) {
            return b.clone();
        }
        let excluded: HashSet<String> =
            self.excluded_for(mount).iter().filter_map(|w| self.index.rel(w)).map(norm_path).collect();
        let blocks: Vec<bool> = self
            .index
            .wads()
            .iter()
            .map(|w| {
                !excluded.contains(&norm_path(&w.rel))
                    && modes_of(self.index, &w.rel, &self.locale, &self.universe)
                        .iter()
                        .any(|m| self.enabled.contains(m))
            })
            .collect();
        let blocks = Arc::new(blocks);
        memo.insert(mount.to_string(), blocks.clone());
        blocks
    }

    /// Slot policy (THE policy for every applier): a container slot we write at `mount` must exist
    /// in no WAD mounted in an enabled mode (an earlier WAD would serve our bytes in place of its
    /// own, a later one would shadow ours) and must not be a path the engine probes by name
    /// ([`pack::engine_probed`]), nor a path another co-mounted container holds. A slot only disabled
    /// modes mount is usable; [`LiveEnv::mode_warning`] reports it.
    pub fn slot_use(&self, slot: &ContainerSlot, mount: &str) -> SlotUse {
        let Some(h) = slot.hash() else {
            return SlotUse::Forbidden(format!("unparsable slot hash {}", slot.h));
        };
        if let Some(why) = pack::engine_probed(&slot.p) {
            return SlotUse::Forbidden(format!("engine-probed path ({why})"));
        }
        let owners = self.index.owner_wads(h);
        if !owners.is_empty() {
            let blocks = self.slot_blockers(mount);
            if let Some(&i) = owners.iter().find(|&&i| blocks[i as usize]) {
                return SlotUse::Forbidden(self.index.wads()[i as usize].rel.clone());
            }
        }
        // A WAD that cannot be read may hold the path: never treated as free.
        for (r, err, ms) in &self.unreadable {
            if norm_path(r) != norm_path(mount) && ms.iter().any(|m| self.enabled.contains(m)) {
                return SlotUse::Forbidden(format!("{r} cannot be read ({err})"));
            }
        }
        for co in self.co_mounted.iter().filter(|c| norm_path(&c.rel) != norm_path(mount)) {
            match &co.toc {
                Ok(t) if t.contains(h) => return SlotUse::Forbidden(format!("{} ({} container)", co.rel, co.whose)),
                Ok(_) => {}
                Err(e) => {
                    return SlotUse::Forbidden(format!("{} ({} container) cannot be read: {e}", co.rel, co.whose))
                }
            }
        }
        SlotUse::Free
    }

    /// ONE warning for what a plan breaks in disabled modes: findings of its containers that only
    /// disabled modes hit, and written slots that WADs of disabled modes hold. `None` when nothing.
    pub fn mode_warning(
        &self,
        label: &str,
        containers: &[(&ContainerWad, &str)],
        written: &[(u64, &str)],
    ) -> Option<String> {
        let mut per_mode: BTreeMap<GameMode, BTreeSet<String>> = BTreeMap::new();
        for (cw, mount) in containers {
            let Ok(v) = self.validity(cw, mount) else { continue };
            for (m, msgs) in v.disabled_only() {
                let e = per_mode.entry(m).or_default();
                for msg in msgs {
                    e.insert(format!("{} {}: {msg}", cw.patch, cw.wad_path));
                }
            }
        }
        let mut slot_hits: BTreeMap<GameMode, usize> = BTreeMap::new();
        for (h, mount) in written {
            let mut seen: BTreeSet<GameMode> = BTreeSet::new();
            for (_, ms) in self.slot_owner_modes(*h, mount) {
                seen.extend(ms.into_iter().filter(|m| !self.enabled.contains(m)));
            }
            for m in seen {
                *slot_hits.entry(m).or_default() += 1;
            }
        }
        for (m, n) in slot_hits {
            per_mode
                .entry(m)
                .or_default()
                .insert(format!("{n} written container slot(s) also exist in {} WADs (theirs mount later and shadow ours, or ours serve in place of theirs)", m.label()));
        }
        if per_mode.is_empty() {
            return None;
        }
        let modes: Vec<String> = per_mode.keys().map(|m| m.label()).collect();
        let mut reasons: Vec<String> = per_mode.values().flatten().cloned().collect();
        reasons.dedup();
        let more = reasons.len().saturating_sub(4);
        reasons.truncate(4);
        Some(format!(
            "{label}: not safe in {} (disabled game mode(s)): {}{} — turn the patcher off before playing {}",
            modes.join(", "),
            reasons.join("; "),
            if more > 0 { format!("; {more} more") } else { String::new() },
            modes.join(" or ")
        ))
    }
}

/// True for a warning made by [`LiveEnv::mode_warning`] (something breaks in a disabled mode).
pub fn is_mode_warning(w: &str) -> bool {
    w.contains("(disabled game mode(s))") && w.contains("turn the patcher off before playing")
}
