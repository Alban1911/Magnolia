//! Planning a stack: conflicts, the search for containers, and the proof that every part's own
//! planner accepts the slots it got.

use super::env::{StackEnv, StackRules};
use super::open::{OpenMod, OpenPart, PlannedMod};
use super::pool::{is_size_refusal, mount_mask, PoolLayout, PoolPart, PoolRules, PoolSolver, Shortage, SizeRefusal};
use super::view::{PoolCont, PoolView};
use super::{ModConditions, ModDescriptor, SolvedModPlan, SolvedPart, StackSolution};
use crate::apply::shaders::NOT_SEARCHED;
use crate::apply::state::{wads_with_patched_slots, PlannedPart};
use crate::files::norm_path;
use crate::planning::own_shader::{hides_shader_cache, solve_shader_hosts, ShaderNeed};
use anyhow::{anyhow, bail, Result};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};

/// The context of an error that is about one mod of a stack.
#[derive(Debug)]
pub(crate) struct AboutMod {
    pub(crate) mod_id: String,
    text: String,
}

impl std::fmt::Display for AboutMod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// Most container layouts planned for real before a stack is refused.
const MAX_PROOFS: usize = 8;

/// The one order of the mods of a stack, whatever order they were enabled in.
fn order(a: &ModConditions, b: &ModConditions) -> std::cmp::Ordering {
    a.mod_id
        .cmp(&b.mod_id)
        .then_with(|| norm_path(&a.mod_path.to_string_lossy()).cmp(&norm_path(&b.mod_path.to_string_lossy())))
}

/// `conditions` in that order, after [`check_stack`].
pub(super) fn ordered(conditions: &[ModConditions]) -> Result<Vec<&ModConditions>> {
    let mut mods: Vec<&ModConditions> = conditions.iter().collect();
    mods.sort_by(|a, b| order(a, b));
    check_stack(&mods)?;
    Ok(mods)
}

/// The checks that need no container: ids, and the stock entries two mods would both write.
fn check_stack(mods: &[&ModConditions]) -> Result<()> {
    for w in mods.windows(2) {
        if w[0].mod_id == w[1].mod_id {
            bail!("two enabled mods share the id '{}'", w[0].mod_id);
        }
    }
    check_locks(mods)
}

/// The WADs the mods write stock entries of: no container goes over them (it would hide the
/// writes).
pub(super) fn patched_by(mods: &[&ModConditions]) -> HashSet<String> {
    wads_with_patched_slots(
        None,
        mods.iter().flat_map(|c| c.parts.iter().flat_map(|p| p.requirements.stock_writes.iter().map(|(w, _)| w))),
    )
}

/// The stock entries the mods write (path hashes): like those they name themselves
/// ([`ModConditions::spare_used`]), no spare slot for a file of the stack.
fn written_by<'m>(mods: &'m [&ModConditions]) -> impl Iterator<Item = u64> + 'm {
    mods.iter().flat_map(|c| c.parts.iter().flat_map(|p| p.requirements.stock_writes.iter().map(|w| w.1)))
}

/// The parts of `mods` as the pool solver sees them, with `(mod, part)` of each.
pub(super) fn pool_parts<'c>(
    mods: &[&'c ModConditions],
    rules: &dyn PoolRules,
) -> (Vec<PoolPart<'c>>, Vec<(usize, usize)>) {
    let mounts = rules.mounts();
    mods.iter()
        .enumerate()
        .flat_map(|(m, c)| c.parts.iter().enumerate().map(move |(p, pc)| (pc, (m, p))))
        .map(|(pc, at)| {
            let need = &pc.requirements;
            (PoolPart { items: &need.items, mounts: mount_mask(need.mounts.as_deref(), mounts) }, at)
        })
        .unzip()
}

/// Try the layouts of `solver`, best first, until `prove` accepts one. The error is the first
/// layout's, or what is missing when there is no layout at all.
pub(super) fn first_proven<T>(
    solver: &PoolSolver,
    mods: &[&ModConditions],
    at: &[(usize, usize)],
    prove: impl Fn(&PoolLayout) -> Result<T>,
) -> Result<T> {
    let mut layouts = solver.layouts();
    let mut error: Option<anyhow::Error> = None;
    for n in 1..=MAX_PROOFS {
        let t = std::time::Instant::now();
        let Some(l) = layouts.next() else { break };
        let searched = t.elapsed().as_secs_f64();
        match prove(&l) {
            Ok(r) => {
                eprintln!(
                    "[SOLVE] container layout {n} accepted (search {searched:.2}s, planning {:.2}s)",
                    t.elapsed().as_secs_f64() - searched
                );
                return Ok(r);
            }
            Err(e) => {
                eprintln!("[SOLVE] container layout {n} refused: {e:#}");
                error.get_or_insert(e);
            }
        }
    }
    Err(error.unwrap_or_else(|| {
        let mut limits = solver.unusable().to_vec();
        limits.extend(
            solver.all_refused().map(|why| format!("no container of the catalog is valid on this install ({why})")),
        );
        no_room(mods, at, layouts.shortage(), &limits, &layouts.refused)
    }))
}

/// The refusal of a stack whose files have no room: what is short, and which mods need most of it.
fn no_room(
    mods: &[&ModConditions],
    at: &[(usize, usize)],
    short: Option<Shortage>,
    limits: &[String],
    refused: &[String],
) -> anyhow::Error {
    let who = match mods {
        [one] => format!("'{}' does not fit the game's file containers", one.mod_name),
        _ => format!("These {} mods do not fit together", mods.len()),
    };
    let mut msg = match short {
        None => who,
        Some(s) => {
            let mut per_mod: BTreeMap<usize, usize> = BTreeMap::new();
            for (p, n) in &s.by_part {
                *per_mod.entry(at[*p].0).or_default() += n;
            }
            let mut per_mod: Vec<(usize, usize)> = per_mod.into_iter().collect();
            per_mod.sort_by_key(|&(m, n)| (std::cmp::Reverse(n), m));
            let users: Vec<String> =
                per_mod.iter().take(4).map(|&(m, n)| format!("'{}' {n}", mods[m].mod_name)).collect();
            let files: Vec<&str> = s.left_out.iter().take(3).map(String::as_str).collect();
            let mut t = format!("{who}: {} {s}.", if mods.len() == 1 { "it" } else { "the stack" });
            if mods.len() > 1 {
                t.push_str(&format!(" Files per mod: {}.", users.join(", ")));
            }
            if !files.is_empty() {
                let more = s.left_out.len().saturating_sub(files.len());
                t.push_str(&format!(
                    " Left without a slot: {}{}.",
                    files.join(", "),
                    if more > 0 { format!(" and {more} more") } else { String::new() }
                ));
            }
            t
        }
    };
    if !limits.is_empty() {
        msg.push_str(&format!(" Also: {}.", limits.join("; ")));
    }
    if let Some(why) = refused.first() {
        msg.push_str(&format!(
            " {} set(s) of containers with enough room cannot be mounted on this install (first: {why}).",
            refused.len()
        ));
    }
    anyhow!(SizeRefusal(msg))
}

fn descriptor(c: &ModConditions) -> ModDescriptor {
    ModDescriptor {
        id: c.mod_id.clone(),
        name: c.mod_name.clone(),
        mod_path: c.mod_path.clone(),
        skin_id: c.skin_id,
        reduction: c.reduction,
        without: c.without.clone(),
    }
}

/// The quick checks of a stack: no stock entry written twice, custom shaders fit unused TFT shader
/// hosts, and containers have a slot for every file by size. The full answer is [`solve_and`]'s, which
/// plans for real.
pub fn check_sizes(conditions: &[ModConditions], env: &StackEnv) -> Result<()> {
    let mods = ordered(conditions)?;
    let written: HashSet<u64> = written_by(&mods).collect();
    solve_stack_shaders(&mods, env, &written, &HashSet::new())?;
    let used = mods.iter().flat_map(|c| c.spare_used.iter().copied()).chain(written.iter().copied()).collect();
    let rules = env.without_mounts(&patched_by(&mods)).sparing(&used);
    let (parts, at) = pool_parts(&mods, &rules);
    first_proven(&PoolSolver::new(env.catalog, &rules, &parts), &mods, &at, |_| Ok(()))
}

/// Allocate unused TFT shader hosts across all mods in `mods` (`mod_idx -> (orig_lower -> host_object_path)`):
/// none that a mod writes or uses, nor one a container hides (`shadowed`).
fn solve_stack_shaders(
    mods: &[&ModConditions],
    env: &StackEnv,
    written: &HashSet<u64>,
    shadowed: &HashSet<u64>,
) -> Result<Vec<BTreeMap<String, String>>> {
    // Per need: the mod it is of, and what the search asks for.
    let (of, needs): (Vec<usize>, Vec<(&str, &ShaderNeed)>) = mods
        .iter()
        .enumerate()
        .flat_map(|(m, c)| {
            c.parts.iter().flat_map(|p| &p.requirements.shader_needs).map(move |need| (m, (c.mod_name.as_str(), need)))
        })
        .unzip();
    let mut out = vec![BTreeMap::new(); mods.len()];
    if needs.is_empty() {
        return Ok(out);
    }
    let mut blocked: HashSet<u64> = env.spare_shader_held().clone();
    blocked.extend(written.iter().copied());
    blocked.extend(mods.iter().flat_map(|c| &c.spare_used).copied());
    blocked.extend(shadowed.iter().copied());
    // Not a word about the mods: the next try may find them.
    let spares = env.spare_shaders().ok_or_else(|| std::io::Error::other(NOT_SEARCHED))?;
    let hosts = solve_shader_hosts(&needs, spares, &blocked)?;
    for ((m, (_, need)), host) in of.into_iter().zip(needs).zip(hosts) {
        out[m].insert(need.key.clone(), spares[host].object_path.clone());
    }
    Ok(out)
}

/// Plan the stack `conditions` and hand the solution, with the mods planned in apply order, to
/// `then`: what is applied is what was proven.
pub(crate) fn solve_and<R>(
    conditions: &[ModConditions],
    env: &StackEnv,
    then: impl FnOnce(StackSolution, &[PlannedMod]) -> Result<R>,
) -> Result<R> {
    // Conflicts and stacks without room are refused before any archive is read.
    check_sizes(conditions, env)?;
    let mods = ordered(conditions)?;
    let open: Vec<OpenMod> = mods.par_iter().map(|c| env.open(&descriptor(c))).collect::<Result<_>>()?;
    let planners: Vec<Vec<OpenPart>> = open.par_iter().map(|o| o.planners(env)).collect::<Result<_>>()?;
    solve_opened(&Opened::all(mods, &open, &planners), env, then)
}

/// Plan the mods `stock` next to those `env` has applied ([`StackEnv::with_active`]), which stay as they
/// are, in the slots they left free. `stock`: the conditions of the new mods on the install without any
/// mod. An error says nothing about the mods: the whole stack planned together may still fit.
pub(crate) fn solve_on_top<R>(
    stock: &[ModConditions],
    env: &StackEnv,
    then: impl FnOnce(StackSolution, &[PlannedMod]) -> Result<R>,
) -> Result<R> {
    let open: Vec<OpenMod> = stock.par_iter().map(|c| OpenMod::open(&descriptor(c), env)).collect::<Result<_>>()?;
    let planners: Vec<Vec<OpenPart>> = open.par_iter().map(|o| o.planners(env)).collect::<Result<_>>()?;
    let here: Vec<ModConditions> =
        open.iter().zip(&planners).map(|(o, p)| o.conditions(p, env)).collect::<Result<_>>()?;
    // Under the containers that are mounted there may be stock files the mods write to, and the applied
    // mods may hold spare slots these mods need as they are.
    let entries = |c: &ModConditions| c.locks.iter().map(|l| (l.wad.clone(), l.path_hash)).collect::<Vec<_>>();
    if let Some((_, c)) = stock.iter().zip(&here).find(|(s, h)| entries(s) != entries(h)) {
        bail!("'{}' writes to files a mounted container covers", c.mod_name);
    }
    let mods: Vec<&ModConditions> = here.iter().collect();
    let covered = env.live.not_stock.iter().map(|w| norm_path(w)).collect::<HashSet<_>>();
    if let Some(w) = patched_by(&mods).iter().find(|w| covered.contains(*w)) {
        bail!("the new mods write to {w}, which a mounted container covers");
    }
    let used: HashSet<u64> = here.iter().flat_map(|c| c.spare_used.iter().copied()).chain(written_by(&mods)).collect();
    if env.holds_spare(&used) {
        bail!("the applied mods hold spare slots or shaders the new mods use themselves");
    }
    solve_opened(&Opened::all(mods, &open, &planners), env, then)
}

/// A mod with everything known about it.
#[derive(Clone, Copy)]
pub(crate) struct Opened<'p> {
    pub(crate) conditions: &'p ModConditions,
    pub(crate) open: &'p OpenMod,
    pub(crate) planners: &'p [OpenPart<'p>],
}

impl<'p> Opened<'p> {
    /// The mods whose conditions, files and planners are given in one order.
    fn all(mods: Vec<&'p ModConditions>, open: &'p [OpenMod], planners: &'p [Vec<OpenPart<'p>>]) -> Vec<Opened<'p>> {
        mods.into_iter()
            .zip(open)
            .zip(planners)
            .map(|((conditions, open), planners)| Opened { conditions, open, planners })
            .collect()
    }
}

/// [`solve_and`] for mods that are open already.
pub(crate) fn solve_opened<R>(
    stack: &[Opened],
    env: &StackEnv,
    then: impl FnOnce(StackSolution, &[PlannedMod]) -> Result<R>,
) -> Result<R> {
    let mut stack = stack.to_vec();
    stack.sort_by(|a, b| order(a.conditions, b.conditions));
    let mods: Vec<&ModConditions> = stack.iter().map(|o| o.conditions).collect();
    check_stack(&mods)?;
    for o in &stack {
        // The archive still holds the parts its conditions were made from.
        if !o.open.kinds().eq(o.conditions.parts.iter().map(|p| &p.kind)) {
            bail!("'{}' changed since it was checked: try again", o.conditions.mod_name);
        }
    }
    let written: HashSet<u64> = written_by(&mods).collect();
    let used = stack.iter().flat_map(|o| o.open.spare_used.iter().copied()).chain(written.iter().copied()).collect();
    let rules = env.without_mounts(&patched_by(&mods)).sparing(&used);
    let (parts, at) = pool_parts(&mods, &rules);
    let solver = PoolSolver::new(env.catalog, &rules, &parts);
    let proof = Proof { env, stack: &stack, mods: &mods, written: &written, rules: &rules, parts: &parts, at: &at };
    let planned = first_proven(&solver, &mods, &at, |l| proof.run(l))?;
    finish(&stack, planned, then)
}

/// A stack to be planned for real in a layout.
struct Proof<'s, 'p> {
    env: &'s StackEnv<'p>,
    stack: &'s [Opened<'p>],
    /// The conditions of `stack`.
    mods: &'s [&'p ModConditions],
    /// See [`written_by`].
    written: &'s HashSet<u64>,
    rules: &'s StackRules<'s, 'p>,
    /// See [`pool_parts`].
    parts: &'s [PoolPart<'s>],
    at: &'s [(usize, usize)],
}

impl<'p> Proof<'_, 'p> {
    fn planner(&self, part: usize) -> &'p OpenPart<'p> {
        let (m, p) = self.at[part];
        &self.stack[m].planners[p]
    }

    fn failed(&self, part: usize, e: anyhow::Error) -> anyhow::Error {
        let c = self.stack[self.at[part].0].conditions;
        e.context(AboutMod {
            mod_id: c.mod_id.clone(),
            text: format!("'{}': cannot place the {}", c.mod_name, self.planner(part).kind.label()),
        })
    }

    /// The slots `layout` gives a part, each for one of its files.
    fn reserved(&self, layout: &PoolLayout, part: usize) -> Vec<(usize, usize, Option<u64>)> {
        let items = self.parts[part].items.iter().zip(&layout.slots[part]);
        items.filter_map(|(it, s)| s.map(|(c, slot)| (c, slot, Some(it.key)))).collect()
    }

    /// Plan every part for real in the slots `layout` gives it. The parts whose files all have a slot
    /// come first, side by side; then, in mod order, those that need more than their own slots (a BIN
    /// to split, a file whose final form outgrew its slot), which may also use the slots nobody took.
    fn run(&self, layout: &PoolLayout) -> Result<Vec<PlannedPart<'p>>> {
        let mount = |m: usize| &self.rules.mounts()[m].rel;
        let conts: Vec<PoolCont<'p>> =
            layout.mounts.iter().map(|&(m, c)| PoolCont { mount: mount(m).clone(), cw: self.env.conts[c] }).collect();
        // Any container mounted after ShaderCache.dx11.wad.client would shadow ShaderCache entries of
        // the same path hash: exclude those host shaders for this layout.
        let mut shadowed: HashSet<u64> = HashSet::new();
        for &(m, c) in layout.mounts.iter().filter(|&&(_, c)| !self.env.conts[c].is_spare()) {
            if hides_shader_cache(self.env.index, mount(m), self.env.locale()) {
                shadowed.extend(self.rules.paths(c).iter().copied());
            }
        }
        let mod_shaders = solve_stack_shaders(self.mods, self.env, self.written, &shadowed)?;
        let shaders = |part: usize| mod_shaders[self.at[part].0].clone();
        let n = self.parts.len();
        let own: Vec<Option<Result<PlannedPart<'p>>>> = (0..n)
            .into_par_iter()
            .map(|i| {
                layout.slots[i].iter().all(Option::is_some).then(|| {
                    let view = PoolView::new(conts.clone(), self.reserved(layout, i)).with_shaders(shaders(i));
                    self.planner(i).planner.plan(&view)
                })
            })
            .collect();
        // Slots nobody took: those no file was given, and those a finished part did not need.
        let hash = |c: usize, s: usize| conts[c].cw.slots[s].hash().unwrap_or(0);
        let taken = |p: &PlannedPart| -> HashSet<u64> {
            p.directives.containers.iter().flat_map(|c| c.slots.iter().map(|s| s.0)).collect()
        };
        let mut free: Vec<(usize, usize)> =
            layout.spare.iter().enumerate().flat_map(|(c, v)| v.iter().map(move |&s| (c, s))).collect();
        let mut out: Vec<Option<PlannedPart<'p>>> = Vec::with_capacity(n);
        for (i, r) in own.into_iter().enumerate() {
            out.push(match r {
                Some(Ok(p)) => {
                    let used = taken(&p);
                    let mine = self.reserved(layout, i).into_iter().map(|(c, s, _)| (c, s));
                    free.extend(mine.filter(|&(c, s)| !used.contains(&hash(c, s))));
                    Some(p)
                }
                Some(Err(e)) if !is_size_refusal(&e) => return Err(self.failed(i, e)),
                _ => None,
            });
        }
        for i in 0..n {
            if out[i].is_some() {
                continue;
            }
            free.sort_unstable();
            let mine = self.reserved(layout, i);
            let may = |c: usize| self.parts[i].mounts & (1 << layout.mounts[c].0) != 0;
            let extra = free.iter().copied().filter(|&(c, _)| may(c)).map(|(c, s)| (c, s, None));
            let mut view = PoolView::new(conts.clone(), mine.iter().copied().chain(extra)).with_shaders(shaders(i));
            let items = self.parts[i].items.iter().zip(&layout.slots[i]);
            view.to_split = items.filter(|(_, s)| s.is_none()).map(|(it, _)| it.key).collect();
            let p = self.planner(i).planner.plan(&view).map_err(|e| self.failed(i, e))?;
            let used = taken(&p);
            free.extend(mine.into_iter().map(|(c, s, _)| (c, s)));
            free.retain(|&(c, s)| !used.contains(&hash(c, s)));
            out[i] = Some(p);
        }
        Ok(out.into_iter().flatten().collect())
    }
}

/// The solution of `stack` planned as `planned` (every part, in order), handed to `then`.
fn finish<'p, R>(
    stack: &[Opened<'p>],
    planned: Vec<PlannedPart<'p>>,
    then: impl FnOnce(StackSolution, &[PlannedMod]) -> Result<R>,
) -> Result<R> {
    let mut planned = planned.into_iter();
    let ready: Vec<PlannedMod> = stack
        .iter()
        .map(|o| PlannedMod {
            open: o.open,
            parts: o
                .planners
                .iter()
                .map(|p| p.kind.clone())
                .zip(planned.by_ref().take(o.planners.len()).collect::<Vec<_>>())
                .collect(),
        })
        .collect();
    let plans = stack
        .iter()
        .map(|o| o.conditions)
        .zip(&ready)
        .map(|(c, m)| SolvedModPlan {
            mod_id: c.mod_id.clone(),
            mod_name: c.mod_name.clone(),
            mod_path: c.mod_path.to_string_lossy().into_owned(),
            parts: m
                .parts
                .iter()
                .map(|(k, p)| SolvedPart { key: k.key(), label: k.label(), directives: p.directives.clone() })
                .collect(),
        })
        .collect();
    then(StackSolution { plans }, &ready)
}

/// Reject any stock entry written by two different mods; one message per conflicting pair.
fn check_locks(mods: &[&ModConditions]) -> Result<()> {
    let mut first: HashMap<(&str, u64), (usize, &str)> = HashMap::new();
    let mut pairs: BTreeMap<(usize, usize), Vec<String>> = BTreeMap::new();
    for (m, c) in mods.iter().enumerate() {
        for l in &c.locks {
            match first.get(&(l.wad.as_str(), l.path_hash)) {
                Some(&(o, label)) if o != m => {
                    pairs.entry((o, m)).or_default().push(format!("{} in {}", label, l.wad));
                }
                Some(_) => {}
                None => {
                    first.insert((l.wad.as_str(), l.path_hash), (m, l.label.as_str()));
                }
            }
        }
    }
    if pairs.is_empty() {
        return Ok(());
    }
    let msgs: Vec<String> = pairs
        .into_iter()
        .map(|((a, b), what)| {
            let more =
                if what.len() > 3 { format!(" and {} more stock file(s)", what.len() - 3) } else { String::new() };
            format!(
                "Cannot stack '{}' with '{}': both modify {}{more}.",
                mods[b].mod_name,
                mods[a].mod_name,
                what.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
            )
        })
        .collect();
    bail!("{}", msgs.join(" "))
}
