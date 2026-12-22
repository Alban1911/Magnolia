//! One part planned alone, the way a stack is: for the tests of the part planners.

use super::env::StackEnv;
use super::pool::{mount_mask, PoolPart, PoolRules, PoolSolver, SizeRefusal};
use super::view::{PoolCont, PoolView};
use crate::apply::state::PartPlanner;
use anyhow::{anyhow, Result};
use std::collections::HashSet;

/// The slots the solver gives `part` on the install `env` (`accept`: the layouts it may use), with
/// the slots nobody took. Fails for size when no layout holds the part's files.
pub(crate) fn view_where<'p>(
    part: &dyn PartPlanner,
    env: &StackEnv<'p>,
    accept: impl Fn(&PoolView) -> bool,
) -> Result<PoolView<'p>> {
    let need = part.plan(&env.union_view(part.mounts().as_deref()))?;
    let patched: HashSet<String> = need.stock_writes.iter().map(|w| w.0.clone()).collect();
    let rules = env.without_mounts(&patched);
    let parts = [PoolPart { items: &need.items, mounts: mount_mask(part.mounts().as_deref(), rules.mounts()) }];
    let solver = PoolSolver::new(env.catalog, &rules, &parts);
    let mut layouts = solver.layouts();
    let mut tried = 0;
    for l in layouts.by_ref() {
        let conts: Vec<PoolCont<'p>> = l
            .mounts
            .iter()
            .map(|&(m, c)| PoolCont { mount: rules.mounts()[m].rel.clone(), cw: env.conts[c] })
            .collect();
        let mine = need.items.iter().zip(&l.slots[0]).filter_map(|(it, s)| s.map(|(c, slot)| (c, slot, Some(it.key))));
        let spare = l.spare.iter().enumerate().flat_map(|(c, v)| v.iter().map(move |&s| (c, s, None)));
        let mut view = PoolView::new(conts, mine.chain(spare));
        view.to_split = need.items.iter().zip(&l.slots[0]).filter(|(_, s)| s.is_none()).map(|(it, _)| it.key).collect();
        if accept(&view) {
            return Ok(view);
        }
        tried += 1;
    }
    Err(match layouts.shortage() {
        Some(s) => anyhow!(SizeRefusal(format!("{s}: {}", layouts.refused.join("; ")))),
        None => anyhow!("none of {tried} layouts accepted: {}", layouts.refused.join("; ")),
    })
}

/// [`view_where`] with the solver's first layout.
pub(crate) fn view_of<'p>(part: &dyn PartPlanner, env: &StackEnv<'p>) -> Result<PoolView<'p>> {
    view_where(part, env, |_| true)
}
