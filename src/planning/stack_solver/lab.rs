//! Measuring stacks offline: every mod is read and planned once, then any combination of them is
//! solved and dry-applied (`examples/stack_check.rs`). Nothing outside the state folder is written.

pub use super::reduce::solve_least_reduced;
pub use crate::planning::prepare::MAX_REDUCTION;

use super::env::StackEnv;
use super::open::{OpenMod, OpenPart, PlannedMod};
use super::view::PoolView;
use super::{solve_and, solve_opened, ModConditions, ModDescriptor, Opened, StackSolution};
use crate::apply::state::{Applier, ApplyOutcome, ModDirectives, Shelf};
use anyhow::{anyhow, bail, Context, Result};
use std::path::Path;
use std::time::Instant;

/// How far one combination got.
pub struct Trial {
    /// Indices into the mods given.
    pub mods: Vec<usize>,
    pub solution: Result<StackSolution>,
    pub solve_seconds: f64,
    /// The dry apply of the whole stack: outcome per mod, and the container slots checked. `None`
    /// when not asked for or not solved.
    pub applied: Option<Result<(Vec<ApplyOutcome>, usize)>>,
}

/// Read and plan `mods` (`conditions` receives each result), then try the combinations `sets`
/// (indices into `mods`), reporting each to `trial`. With `dry_apply` every solved mod is planned
/// again from its recorded slots, as a later session would, and written to container copies in
/// `state_dir`, one after another; the copies are then checked from scratch.
pub fn try_combinations(
    mods: &[ModDescriptor],
    env: &StackEnv,
    state_dir: &Path,
    dry_apply: bool,
    mut conditions: impl FnMut(usize, &Result<ModConditions>, f64),
    sets: Vec<Vec<usize>>,
    mut trial: impl FnMut(Trial),
) -> Result<()> {
    // Each mod opened, or why not, and the seconds it took.
    let mut open: Vec<Option<OpenMod>> = Vec::new();
    let mut opening: Vec<(Option<anyhow::Error>, f64)> = Vec::new();
    for d in mods {
        let t = Instant::now();
        let (o, e) = match OpenMod::open(d, env) {
            Ok(o) => (Some(o), None),
            Err(e) => (None, Some(e)),
        };
        open.push(o);
        opening.push((e, t.elapsed().as_secs_f64()));
    }
    // The planners and the conditions of each mod that can be installed alone.
    let mut known: Vec<Option<(Vec<OpenPart>, ModConditions)>> = Vec::new();
    for (i, (o, (failed, seconds))) in open.iter().zip(opening).enumerate() {
        let t = Instant::now();
        let planned = match o {
            Some(o) => o.planners(env).and_then(|p| Ok((o.conditions(&p, env)?, p))),
            None => Err(failed.expect("why it did not open")),
        };
        let (c, p) = match planned {
            Ok((c, p)) => (Ok(c), Some(p)),
            Err(e) => (Err(e), None),
        };
        conditions(i, &c, seconds + t.elapsed().as_secs_f64());
        known.push(p.zip(c.ok()));
    }
    for set in sets {
        let stack: Option<Vec<Opened>> = set
            .iter()
            .map(|&i| {
                let (planners, conditions) = known[i].as_ref()?;
                Some(Opened { conditions, open: open[i].as_ref()?, planners })
            })
            .collect();
        let t = Instant::now();
        let solution = match &stack {
            Some(s) => solve_opened(s, env, |solution, _| Ok(solution)),
            None => Err(anyhow!("one of the mods is refused alone")),
        };
        let solve_seconds = t.elapsed().as_secs_f64();
        let applied = match (&solution, stack) {
            (Ok(sol), Some(stack)) if dry_apply => Some(dry_apply_all(sol, &stack, env, state_dir)),
            _ => None,
        };
        trial(Trial { mods: set, solution, solve_seconds, applied });
    }
    Ok(())
}

/// Solve and apply a stack the way the app does (`ui`): on a scratch copy of an
/// install, or as a dry run.
pub fn apply_stack(
    conditions: &[ModConditions],
    env: &StackEnv,
    state_dir: &Path,
    dry_run: bool,
) -> Result<(StackSolution, Vec<ApplyOutcome>)> {
    solve_and(conditions, env, |solution, planned| {
        let mut applier = Applier::new(env.catalog, env.index.game_dir(), state_dir, env.locale(), dry_run)?;
        let outcomes = planned
            .iter()
            .zip(&solution.plans)
            .map(|(m, p)| applier.apply_mod(env.index, m).with_context(|| format!("applying '{}'", p.mod_name)))
            .collect::<Result<_>>()?;
        Ok((solution, outcomes))
    })
}

/// Plan an open mod again in the slots recorded for each of its parts. The same slots give the same
/// plan: anything else is an error.
pub(crate) fn replay<'p>(
    open: &'p OpenMod,
    planners: &'p [OpenPart<'p>],
    given: &ModDirectives,
    env: &StackEnv<'p>,
) -> Result<PlannedMod<'p>> {
    if !given.parts.iter().map(|p| p.part.clone()).eq(planners.iter().map(|p| p.kind.key())) {
        bail!("internal error: '{}' does not split into the parts recorded for it", open.about.meta_name);
    }
    let parts = planners
        .iter()
        .zip(&given.parts)
        .map(|(p, d)| {
            let view = PoolView::from_directives(&d.directives, &env.conts, |m| env.mount_rel(m))?;
            let part = p
                .planner
                .plan(&view)
                .with_context(|| format!("part '{}' of '{}' failed", p.kind.label(), open.about.meta_name))?;
            if part.directives.normalized() != d.directives.normalized() {
                bail!(
                    "internal error: planned again in the slots it was given, the {} of '{}' uses other ones",
                    p.kind.label(),
                    open.about.meta_name
                );
            }
            Ok((p.kind.clone(), part))
        })
        .collect::<Result<_>>()?;
    Ok(PlannedMod { about: open.about.clone(), parts, shelf: Shelf::default() })
}

fn dry_apply_all(
    solution: &StackSolution,
    stack: &[Opened],
    env: &StackEnv,
    state_dir: &Path,
) -> Result<(Vec<ApplyOutcome>, usize)> {
    let mut applier = Applier::new(env.catalog, env.index.game_dir(), state_dir, env.locale(), true)?;
    let mut outcomes = Vec::new();
    for plan in &solution.plans {
        let o = stack.iter().find(|o| o.conditions.mod_id == plan.mod_id).expect("a mod of the stack");
        // Through text, as the state file stores them.
        let text = serde_json::to_string(&plan.directives())?;
        let given: ModDirectives = serde_json::from_str(&text)?;
        let planned = replay(o.open, o.planners, &given, env).with_context(|| format!("'{}'", plan.mod_name))?;
        outcomes.push(applier.apply_mod(env.index, &planned).with_context(|| format!("'{}'", plan.mod_name))?);
    }
    let slots = applier.verify_dry_run(env.index)?;
    Ok((outcomes, slots))
}
