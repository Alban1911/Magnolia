//! Which skins get their name on the loading screen.

use super::together::Want;
use super::Sync;
use crate::apply::names::{shown_key, table_slot};
use crate::files::norm_path;
use crate::log;
use crate::planning::stack_solver::{check_sizes, ModConditions, ModDescriptor};
use crate::ui::names::{base_skin_of, ready};
use std::collections::HashSet;

impl Sync<'_> {
    /// `stack` with the mods named that can be (`ModDescriptor::named`): one per champion, the last one turned on. A
    /// name takes nothing from the others: it is left out when it changes a file another mod changes, or has no room.
    pub(super) fn named(&self, stack: &[Want]) -> Vec<Want> {
        let mut named = stack.to_vec();
        let Some(table) = ready(self.game.app, self.env.index) else { return named };
        let Ok((wad, slot)) = table_slot(self.env.index, self.env.locale()) else { return named };
        // A mod that brings the texts of the game itself has them as it wants.
        let texts = (norm_path(&wad), slot.path_hash);
        if stack.iter().any(|w| writes(&w.c).any(|lock| lock == (texts.0.as_str(), texts.1))) {
            return named;
        }
        let mut order: Vec<usize> = (0..stack.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse((stack[i].m.enabled_at, stack[i].m.added_at)));
        let mut champions: HashSet<String> = HashSet::new();
        for i in order {
            let Some(champion) = stack[i].mods().find_map(base_skin_of) else { continue };
            if !table.has(&shown_key(&champion, 0)) || !champions.insert(champion.clone()) {
                continue;
            }
            match self.at(&ModDescriptor { named: Some(champion), ..stack[i].c.descriptor() }) {
                Ok(c) if self.is_alone_with(&c, i, &named) => named[i].c = c,
                Ok(_) => log::info(format!("{} gets no name: another mod changes the same file", stack[i].m.name)),
                Err(e) => log::info(format!("{} gets no name: {e:#}", stack[i].m.name)),
            }
        }
        named
    }

    /// Whether the mod `i` of `stack`, with a name (`c`), fits and writes nothing more that another one writes.
    fn is_alone_with(&self, c: &ModConditions, i: usize, stack: &[Want]) -> bool {
        let before: HashSet<(&str, u64)> = writes(&stack[i].c).collect();
        let more: HashSet<(&str, u64)> = writes(c).filter(|lock| !before.contains(lock)).collect();
        let others = stack.iter().enumerate().filter(|(k, _)| *k != i);
        !others.into_iter().any(|(_, w)| writes(&w.c).any(|lock| more.contains(&lock)))
            && check_sizes(std::slice::from_ref(c), &self.env).is_ok()
    }
}

/// The stock entries a mod writes.
fn writes(c: &ModConditions) -> impl Iterator<Item = (&str, u64)> {
    c.locks.iter().map(|l| (l.wad.as_str(), l.path_hash))
}
