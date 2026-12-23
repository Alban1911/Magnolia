//! Which of the mods that are turned on go together, and which make way.

use super::Sync;
use crate::files::norm_path;
use crate::log;
use crate::planning::classify::PartKind;
use crate::planning::stack_solver::clash::{beside, Beside};
use crate::planning::stack_solver::pool::is_size_refusal;
use crate::planning::stack_solver::reduce::{lowest_step, Refusal};
use crate::planning::stack_solver::{check_sizes, ModConditions, ModDescriptor};
use crate::ui::checks::max_reduction;
use crate::ui::library::LibraryMod;
use crate::ui::messages::{no_room_with, replaced};
use anyhow::{bail, Result};
use std::path::PathBuf;

/// A mod of the stack and what it needs on the install without any mod.
#[derive(Clone)]
pub(super) struct Want {
    pub(super) m: LibraryMod,
    /// The mods it is installed on top of, as one mod with it (`ModDescriptor::under`).
    pub(super) under: Vec<LibraryMod>,
    /// What they need together.
    pub(super) c: ModConditions,
}

impl Want {
    fn mods(&self) -> impl Iterator<Item = &LibraryMod> {
        std::iter::once(&self.m).chain(&self.under)
    }

    /// The skin slot its skin parts replace, when it has any.
    fn skin_slot(&self) -> Option<u32> {
        let skin = self.c.parts.iter().any(|p| matches!(p.kind, PartKind::Skin { .. }));
        skin.then_some(self.c.skin_id)
    }
}

/// The order mods were turned on in (older libraries: imported).
fn turned_on(m: &LibraryMod) -> (u64, u64) {
    (m.enabled_at, m.added_at)
}

impl Sync<'_> {
    /// Which of `mods` go together, and how: two that change different things about the same files are
    /// installed as one mod; of two that change the same thing the one turned on last stays, unless it is
    /// only a few pictures, which the older one then goes without. Also what to tell about those that make
    /// way.
    pub(super) fn settle(&self, mods: &[Want]) -> (Vec<Want>, Vec<String>) {
        let mut newest: Vec<&Want> = mods.iter().collect();
        newest.sort_by_key(|w| std::cmp::Reverse(turned_on(&w.m)));
        let mut kept: Vec<Want> = Vec::new();
        let mut off: Vec<String> = Vec::new();
        for w in newest {
            let newer: Vec<&ModConditions> = kept.iter().map(|k| &k.c).collect();
            let (with, lock) = match beside(&w.c, &newer) {
                Beside::Whole => {
                    kept.push(w.clone());
                    continue;
                }
                Beside::Without { files, with, lock } => {
                    let less = ModDescriptor { without: files, ..w.c.descriptor() };
                    match self.at(&less) {
                        Ok(c) if beside(&c, &newer) == Beside::Whole => {
                            kept.push(Want { c, ..w.clone() });
                            continue;
                        }
                        _ => (with, lock),
                    }
                }
                Beside::Joined { files, with, lock } => match self.join(w, &kept, &with, files) {
                    Ok(joined) => {
                        kept[with[0]] = joined;
                        with[1..].iter().rev().for_each(|&i| {
                            kept.remove(i);
                        });
                        continue;
                    }
                    Err(e) => {
                        log::info(format!("{} can't be combined with {}: {e:#}", w.m.name, kept[with[0]].m.name));
                        if is_size_refusal(&e) {
                            off.push(no_room_with(&w.m, &kept[with[0]].m));
                            continue;
                        }
                        (with[0], lock)
                    }
                },
                Beside::Not { with, lock } => (with, lock),
            };
            let theirs = kept[with].c.locks.iter().find(|l| l.wad == lock.wad && l.path_hash == lock.path_hash);
            off.push(replaced(&w.m, &kept[with].m, [&lock.label, theirs.map_or("", |l| &l.label)]));
        }
        (kept, off)
    }

    /// `older` under the mods `with` of `kept`, as one mod, without the pictures `files` that others of
    /// `kept` bring. Fails when that is not possible, or has no room.
    fn join(&self, older: &Want, kept: &[Want], with: &[usize], files: Vec<u64>) -> Result<Want> {
        let parts: Vec<&Want> = with.iter().map(|&i| &kept[i]).chain([older]).collect();
        let mut mods: Vec<LibraryMod> = parts.iter().flat_map(|w| w.mods()).cloned().collect();
        mods.sort_by_key(|m| std::cmp::Reverse(turned_on(m)));
        let under = mods.split_off(1);
        let m = mods.remove(0);
        let mut slots: Vec<u32> = parts.iter().filter_map(|w| w.skin_slot()).collect();
        slots.sort_unstable();
        slots.dedup();
        if slots.len() > 1 {
            bail!("their skins replace different ones");
        }
        let mut without: Vec<u64> = parts.iter().flat_map(|w| w.c.without.iter().copied()).chain(files).collect();
        without.sort_unstable();
        without.dedup();
        let joined = ModDescriptor {
            id: m.id.clone(),
            name: m.name.clone(),
            mod_path: PathBuf::from(&m.mod_path),
            skin_id: slots.first().copied().unwrap_or(m.skin_id),
            // They need no less room than each of them.
            reduction: parts.iter().map(|w| w.c.reduction).max().unwrap_or(0),
            without,
            under: under.iter().map(|m| PathBuf::from(&m.mod_path)).collect(),
        };
        let c = lowest_step(&joined, max_reduction(self.settings), |d| {
            let c = self.at(d)?;
            check_sizes(std::slice::from_ref(&c), &self.env).map(|()| c)
        })?;
        let others: Vec<&ModConditions> =
            kept.iter().enumerate().filter(|(i, _)| !with.contains(i)).map(|(_, k)| &k.c).collect();
        if beside(&c, &others) != Beside::Whole {
            bail!("together they change what another mod changes");
        }
        Ok(Want { m, under, c })
    }

    /// Which mods of a refused stack to leave out: the one the refusal is about; else, for size, those
    /// that find no room after the others (first those in the game already, then in the order they were
    /// turned on); else the newest.
    pub(super) fn without_room(&self, stack: &[Want], refusal: &Refusal) -> Vec<usize> {
        if let Some(i) = refusal.culprit {
            return vec![i];
        }
        let mut order: Vec<usize> = (0..stack.len()).collect();
        order.sort_by_key(|&i| (!self.before.contains(&norm_path(&stack[i].m.mod_path)), turned_on(&stack[i].m)));
        if is_size_refusal(&refusal.error) {
            let mut fit: Vec<&Want> = Vec::new();
            let mut out: Vec<usize> = Vec::new();
            for &i in &order {
                fit.push(&stack[i]);
                if self.check_room(&fit).is_err() {
                    fit.pop();
                    out.push(i);
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        order.pop().into_iter().collect()
    }

    /// Refuses `stack` when its files have no room by size, not even at the lowest quality allowed.
    fn check_room(&self, stack: &[&Want]) -> Result<()> {
        let as_is: Vec<ModConditions> = stack.iter().map(|w| w.c.clone()).collect();
        let max = max_reduction(self.settings);
        match check_sizes(&as_is, &self.env) {
            Err(e) if max > 0 && is_size_refusal(&e) => {
                let least = |w: &&Want| self.at(&ModDescriptor { reduction: max, ..w.c.descriptor() });
                check_sizes(&stack.iter().map(least).collect::<Result<Vec<_>>>()?, &self.env)
            }
            result => result,
        }
    }
}
