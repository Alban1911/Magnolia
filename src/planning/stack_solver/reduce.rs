//! Making a stack fit by lowering texture quality, as little as possible.
//!
//! Only used when the user allows it. Every mod has a quality-reduction step
//! (`planning::prepare`; 0 = none), which is part of its conditions and of its applied record. The
//! search looks for the fewest mods to reduce, then for the lowest steps, and reacts to refusals
//! for SIZE only ([`is_size_refusal`]): smaller files cannot lift any other.

use super::pool::is_size_refusal;
use super::solve::AboutMod;
use super::{ModConditions, ModDescriptor};
use anyhow::{Error, Result};
use std::collections::HashMap;

/// Most stacks solved for real before giving up (one that fits by size may still be refused by the
/// proof).
const MAX_SOLVES: usize = 3;

/// Why a stack was refused.
#[derive(Debug)]
pub struct Refusal {
    /// The mod refused on its own (index into the mods given); `None`: the mods do not go together.
    pub culprit: Option<usize>,
    pub error: Error,
}

/// Solve `mods` with as little quality reduction as possible, at most step `max` (0: none) and at least the
/// steps the mods name, below which they are known not to fit.
/// `conditions` plans one mod at the step its descriptor names, `fits` is the quick check of a stack
/// by size, `solve` the real thing.
pub fn solve_least_reduced<R>(
    mods: &[ModDescriptor],
    max: u8,
    conditions: impl FnMut(&ModDescriptor) -> Result<ModConditions>,
    fits: impl FnMut(&[ModConditions]) -> Result<()>,
    mut solve: impl FnMut(&[ModConditions]) -> Result<R>,
) -> Result<R, Refusal> {
    let mut s = Search { mods, max, conditions, fits, known: HashMap::new(), rejected: Vec::new() };
    // Size is a matter of the whole stack; anything else is about the mod the error names, if any.
    let stack = |error: Error| {
        let about = error.downcast_ref::<AboutMod>().filter(|_| !is_size_refusal(&error));
        Refusal { culprit: about.and_then(|a| mods.iter().position(|m| m.id == a.mod_id)), error }
    };
    let mut base = Vec::with_capacity(mods.len());
    for i in 0..mods.len() {
        base.push(s.alone(i).map_err(|error| Refusal { culprit: Some(i), error })?);
    }
    let mut first: Option<Error> = None;
    for _ in 0..MAX_SOLVES {
        let steps = match s.least(&base) {
            Ok(v) => v,
            Err(e) => return Err(stack(first.unwrap_or(e))),
        };
        match solve(&s.stack(&steps).map_err(stack)?) {
            Ok(r) => return Ok(r),
            Err(e) if is_size_refusal(&e) && steps.iter().any(|&x| x < max) => {
                first.get_or_insert(e);
                s.rejected.push(steps);
            }
            Err(e) => return Err(stack(e)),
        }
    }
    Err(stack(first.expect("every failed round records its error")))
}

/// Steps tried one after the other before the search looks further.
const FIRST_STEPS: u8 = 3;

/// How many steps more or less of a mod that is reduced anyway are hard to see (`planning::prepare`).
pub const HARDLY_SEEN: u8 = 2;

/// The conditions of `m` at the lowest quality-reduction step at which it can be installed alone: at most
/// `max`, and at least the one its descriptor names, below which it is known not to fit. The error is the one
/// at that step.
pub fn lowest_step(
    m: &ModDescriptor,
    max: u8,
    mut conditions: impl FnMut(&ModDescriptor) -> Result<ModConditions>,
) -> Result<ModConditions> {
    // `None`: too large.
    let mut refusal: Option<Error> = None;
    let mut at = |step: u8| match conditions(&ModDescriptor { reduction: step, ..m.clone() }) {
        Ok(c) => Ok(Some(c)),
        Err(e) if is_size_refusal(&e) => {
            refusal.get_or_insert(e);
            Ok(None)
        }
        Err(e) => Err(e),
    };
    // Most mods fit at once, or with the first steps.
    let mut low = m.reduction;
    while low <= max.max(m.reduction) && low < m.reduction + FIRST_STEPS {
        if let Some(c) = at(low)? {
            return Ok(c);
        }
        low += 1;
    }
    // More reduction never needs more room: when the last step is not enough, none is.
    if low <= max {
        if let Some(mut best) = at(max)? {
            let mut high = max;
            while low < high {
                let step = (low + high) / 2;
                match at(step)? {
                    Some(c) => (best, high) = (c, step),
                    None => low = step + 1,
                }
            }
            return Ok(best);
        }
    }
    let refusal = refusal.expect("a step was refused");
    Err(if max > 0 {
        refusal.context("it does not fit, not even with its textures reduced as far as allowed")
    } else {
        refusal
    })
}

struct Search<'m, C, F> {
    mods: &'m [ModDescriptor],
    max: u8,
    conditions: C,
    fits: F,
    known: HashMap<(usize, u8), ModConditions>,
    /// Steps the solver refused although the files fit by size: nothing at or below them.
    rejected: Vec<Vec<u8>>,
}

impl<C: FnMut(&ModDescriptor) -> Result<ModConditions>, F: FnMut(&[ModConditions]) -> Result<()>> Search<'_, C, F> {
    fn at(&mut self, i: usize, step: u8) -> Result<ModConditions> {
        if let Some(c) = self.known.get(&(i, step)) {
            return Ok(c.clone());
        }
        let c = (self.conditions)(&ModDescriptor { reduction: step, ..self.mods[i].clone() })?;
        self.known.insert((i, step), c.clone());
        Ok(c)
    }

    /// The lowest step at which mod `i` fits alone (see [`lowest_step`]).
    fn alone(&mut self, i: usize) -> Result<u8> {
        let (mods, max) = (self.mods, self.max);
        let fitting = |d: &ModDescriptor| {
            let c = self.at(i, d.reduction)?;
            (self.fits)(std::slice::from_ref(&c)).map(|()| c)
        };
        lowest_step(&mods[i], max, fitting).map(|c| c.reduction)
    }

    fn stack(&mut self, steps: &[u8]) -> Result<Vec<ModConditions>> {
        steps.iter().enumerate().map(|(i, &s)| self.at(i, s)).collect()
    }

    fn check(&mut self, steps: &[u8]) -> Result<bool> {
        if self.rejected.iter().any(|r| steps.iter().zip(r).all(|(a, b)| a <= b)) {
            return Ok(false);
        }
        let c = self.stack(steps)?;
        match (self.fits)(&c) {
            Ok(()) => Ok(true),
            Err(e) if is_size_refusal(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The steps, each at least `base`, with which the stack fits: one of the mods that are reduced anyway up
    /// to [`HARDLY_SEEN`] steps further, when that is enough; else fewest mods above `base`, then the smallest
    /// sum of steps, then the first mods.
    fn least(&mut self, base: &[u8]) -> Result<Vec<u8>> {
        if self.check(base)? {
            return Ok(base.to_vec());
        }
        let max = self.max;
        // The others keep their quality, and need not be planned at any other step.
        let reduced: Vec<usize> = (0..base.len()).filter(|&i| base[i] > 0).collect();
        for more in 1..=HARDLY_SEEN {
            for &i in reduced.iter().filter(|&&i| base[i] + more <= max) {
                let mut steps = base.to_vec();
                steps[i] += more;
                if self.check(&steps)? {
                    return Ok(steps);
                }
            }
        }
        let may: Vec<usize> = (0..base.len()).filter(|&i| base[i] < max).collect();
        // One mod is enough most of the time.
        let mut best: Option<Vec<u8>> = None;
        for &i in &may {
            if self.may_help(base, i)? {
                let one = self.with_one(base, i)?;
                best = one.filter(|s| best.as_ref().is_none_or(|b| sum(s) < sum(b))).or(best);
            }
        }
        if best.is_none() && may.len() > 1 && self.check(&vec![max; base.len()])? {
            best = Some(self.with_several(base, &may)?);
        }
        if let Some(steps) = best {
            return Ok(steps);
        }
        let e = match self.stack(base).and_then(|c| (self.fits)(&c)) {
            Err(e) => e,
            Ok(()) => super::pool::SizeRefusal("These mods do not fit together.".into()).into(),
        };
        Err(if max == 0 {
            e
        } else {
            e.context("they do not fit together, not even with every mod's textures reduced as far as allowed")
        })
    }

    /// Whether the stack could fit with mod `i` reduced: not when the others do not even fit without it.
    fn may_help(&mut self, base: &[u8], i: usize) -> Result<bool> {
        let mut others = self.stack(base)?;
        others.remove(i);
        Ok(others.is_empty() || !(self.fits)(&others).is_err_and(|e| is_size_refusal(&e)))
    }

    /// The lowest step of mod `i` above that of `base` with which the stack fits.
    fn with_one(&mut self, base: &[u8], i: usize) -> Result<Option<Vec<u8>>> {
        // Of one that is reduced anyway the next steps were tried ([`Search::least`]). The first one left is
        // often enough.
        let first = base[i] + 1 + if base[i] > 0 { HARDLY_SEEN } else { 0 };
        let mut steps = base.to_vec();
        for step in [first.min(self.max), self.max] {
            steps[i] = step;
            if self.check(&steps)? {
                if step > first {
                    self.lower(&mut steps, i, first + 1)?;
                }
                return Ok(Some(steps));
            }
        }
        Ok(None)
    }

    /// The steps of as few of the mods `may` as possible, two at least, above those of `base` with which the
    /// stack fits: it does with all of them at the last step.
    fn with_several(&mut self, base: &[u8], may: &[usize]) -> Result<Vec<u8>> {
        let mut tries = 0usize;
        for k in 2..=may.len() {
            let mut best: Option<Vec<u8>> = None;
            let mut pick: Vec<usize> = (0..k).collect();
            loop {
                tries += 1;
                if tries > MAX_TRIES {
                    return best.map_or_else(|| self.relaxed(base), Ok);
                }
                let chosen: Vec<usize> = pick.iter().map(|&p| may[p]).collect();
                let mut steps = base.to_vec();
                chosen.iter().for_each(|&i| steps[i] = self.max);
                if self.check(&steps)? {
                    for &i in &chosen {
                        self.lower(&mut steps, i, base[i] + 1)?;
                    }
                    if best.as_ref().is_none_or(|b| sum(&steps) < sum(b)) {
                        best = Some(steps);
                    }
                }
                if !next_pick(&mut pick, may.len()) {
                    break;
                }
            }
            if let Some(steps) = best {
                return Ok(steps);
            }
        }
        Ok(vec![self.max; base.len()])
    }

    /// Give mod `i` of `steps`, which fit, the lowest step from `from` on that still fits (more reduction
    /// never needs more room).
    fn lower(&mut self, steps: &mut [u8], i: usize, from: u8) -> Result<()> {
        let (mut lo, mut hi) = (from, steps[i]);
        while lo < hi {
            steps[i] = (lo + hi) / 2;
            if self.check(steps)? {
                hi = steps[i];
            } else {
                lo = steps[i] + 1;
            }
        }
        steps[i] = hi;
        Ok(())
    }

    /// Steps that fit when there are too many choices to try them all: every mod reduced as far as
    /// allowed, then each, the last first, given back as much as it can.
    fn relaxed(&mut self, base: &[u8]) -> Result<Vec<u8>> {
        let mut steps = vec![self.max; base.len()];
        for i in (0..base.len()).rev() {
            self.lower(&mut steps, i, base[i])?;
        }
        Ok(steps)
    }
}

fn sum(steps: &[u8]) -> u32 {
    steps.iter().map(|&s| s as u32).sum()
}

/// Choices of mods to reduce that are tried before settling for [`Search::relaxed`]: all there are of nine
/// mods.
const MAX_TRIES: usize = 512;

/// The next choice of as many of `n` things (ascending indices; the choices of the first things come
/// first). `false` after the last one.
fn next_pick(pick: &mut [usize], n: usize) -> bool {
    for j in 0..pick.len() {
        let end = pick.get(j + 1).copied().unwrap_or(n);
        if pick[j] + 1 < end {
            pick[j] += 1;
            pick[..j].iter_mut().enumerate().for_each(|(i, p)| *p = i);
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::super::pool::SizeRefusal;
    use super::*;
    use anyhow::{anyhow, bail};
    use std::cell::RefCell;

    fn descs(n: usize) -> Vec<ModDescriptor> {
        (0..n)
            .map(|i| ModDescriptor {
                id: format!("m{i}"),
                name: format!("mod {i}"),
                mod_path: format!("C:/mods/{i}.modpkg").into(),
                ..ModDescriptor::default()
            })
            .collect()
    }

    fn cond(d: &ModDescriptor) -> ModConditions {
        ModConditions {
            mod_id: d.id.clone(),
            mod_name: d.name.clone(),
            mod_path: d.mod_path.clone(),
            reduction: d.reduction,
            lossless: d.lossless,
            quality_matters: false,
            without: Vec::new(),
            under: Vec::new(),
            named: d.named.clone(),
            files: (0, 0),
            parts: Vec::new(),
            locks: Vec::new(),
            spare_used: Vec::new(),
            repairs: Default::default(),
            warnings: Vec::new(),
        }
    }

    fn steps(c: &[ModConditions]) -> Vec<u8> {
        c.iter().map(|c| c.reduction).collect()
    }

    /// Mods of `sizes[i][step]` units in a room of `room`.
    fn run(sizes: &[[u32; 4]], room: u32, max: u8, refuse: &[&[u8]]) -> Result<Vec<u8>, Refusal> {
        let index = |id: &str| -> usize { id[1..].parse().unwrap() };
        let need =
            |c: &[ModConditions]| -> u32 { c.iter().map(|c| sizes[index(&c.mod_id)][c.reduction as usize]).sum() };
        solve_least_reduced(
            &descs(sizes.len()),
            max,
            |d| {
                if sizes[index(&d.id)][d.reduction as usize] > room {
                    bail!(SizeRefusal(format!("{} is too large", d.name)));
                }
                Ok(cond(d))
            },
            |c| if need(c) <= room { Ok(()) } else { Err(SizeRefusal(format!("needs {}", need(c))).into()) },
            |c| {
                if refuse.contains(&steps(c).as_slice()) {
                    Err(anyhow!(SizeRefusal("refused by the proof".into())).context("planning"))
                } else {
                    Ok(steps(c))
                }
            },
        )
    }

    #[test]
    fn nothing_is_reduced_without_need_or_permission() {
        let sizes = [[5, 4, 3, 2], [5, 4, 3, 2]];
        assert_eq!(run(&sizes, 10, 3, &[]).unwrap(), vec![0, 0]);
        let e = run(&sizes, 9, 0, &[]).unwrap_err();
        assert!(e.culprit.is_none() && is_size_refusal(&e.error) && e.error.to_string() == "needs 10", "{:?}", e.error);
        // A mod too large alone names itself.
        let e = run(&[[5, 4, 3, 2], [12, 11, 9, 8]], 10, 0, &[]).unwrap_err();
        assert_eq!((e.culprit, e.error.to_string().as_str()), (Some(1), "mod 1 is too large"));
    }

    #[test]
    fn the_fewest_mods_and_the_lowest_steps_are_reduced() {
        // One unit too many: either mod at step 1; the first is taken.
        assert_eq!(run(&[[5, 4, 3, 2], [5, 4, 3, 2]], 9, 3, &[]).unwrap(), vec![1, 0]);
        // The second mod gets there with a lower step.
        assert_eq!(run(&[[5, 5, 5, 3], [5, 3, 3, 3]], 8, 3, &[]).unwrap(), vec![0, 1]);
        // One mod is enough at a high step: preferred over two at low steps.
        assert_eq!(run(&[[5, 4, 3, 2], [5, 4, 4, 4]], 7, 3, &[]).unwrap(), vec![3, 0]);
        // Both are needed.
        assert_eq!(run(&[[5, 4, 4, 4], [5, 4, 4, 4]], 8, 3, &[]).unwrap(), vec![1, 1]);
        // A mod that needs a step to be installed at all keeps it.
        assert_eq!(run(&[[12, 11, 6, 5], [4, 4, 4, 4]], 10, 3, &[]).unwrap(), vec![2, 0]);
        // One or two steps more of a mod that is reduced anyway: rather that than another one.
        assert_eq!(run(&[[4, 3, 3, 3], [12, 11, 7, 6]], 10, 3, &[]).unwrap(), vec![0, 3]);
        assert_eq!(run(&[[4, 3, 3, 3], [12, 7, 7, 6]], 10, 3, &[]).unwrap(), vec![0, 3]);
        assert_eq!(run(&[[4, 3, 3, 3], [12, 11, 7, 7]], 10, 3, &[]).unwrap(), vec![1, 2]);
        // Not even everything reduced fits.
        let e = run(&[[5, 4, 4, 4], [5, 4, 4, 4]], 7, 3, &[]).unwrap_err();
        assert!(is_size_refusal(&e.error) && format!("{:#}", e.error).contains("needs 10"), "{:#}", e.error);
    }

    #[test]
    fn a_stack_the_proof_refuses_is_tried_again_with_more_reduction() {
        let sizes = [[5, 4, 3, 2], [5, 4, 3, 2]];
        assert_eq!(run(&sizes, 10, 3, &[&[0, 0]]).unwrap(), vec![1, 0]);
        assert_eq!(run(&sizes, 10, 3, &[&[0, 0], &[1, 0]]).unwrap(), vec![0, 1]);
        // Without permission the refusal stands.
        assert!(format!("{:#}", run(&sizes, 10, 0, &[&[0, 0]]).unwrap_err().error).contains("refused by the proof"));
    }

    /// A mod is planned at another step only when that may make the room: not while one that is reduced anyway
    /// does, nor when there is none even without it.
    #[test]
    fn the_others_are_not_planned_at_other_steps() {
        for (needed, more) in [(8, vec![7, 8]), (9, vec![7, 8, 9]), (10, vec![7, 8, 9, 12, 11, 10])] {
            let mut asked = Vec::new();
            let mut mods = descs(3);
            mods[1].reduction = 6;
            let room = |c: &[ModConditions]| c.iter().all(|c| c.mod_id != "m1" || c.reduction >= needed);
            let steps = solve_least_reduced(
                &mods,
                12,
                |d| {
                    asked.push((d.id.clone(), d.reduction));
                    Ok(cond(d))
                },
                // Alone each has room.
                |c| if c.len() == 1 || room(c) { Ok(()) } else { Err(SizeRefusal("too large".into()).into()) },
                |c| Ok(steps(c)),
            );
            assert_eq!(steps.unwrap(), vec![0, needed, 0]);
            let others = asked.iter().filter(|(m, _)| m != "m1");
            assert!(others.clone().count() == 2 && others.clone().all(|(_, step)| *step == 0), "{asked:?}");
            let own: Vec<u8> = asked.iter().filter(|(m, _)| m == "m1").map(|(_, step)| *step).collect();
            assert_eq!(own, [vec![6], more].concat());
        }
    }

    /// The lowest step that is enough, at least the one asked for, without trying them all.
    #[test]
    fn the_lowest_step_is_found_in_few_tries() {
        for (from, needed) in (0..=13).flat_map(|needed| [(0u8, needed), (2, needed), (7, needed)]) {
            let mut asked = Vec::new();
            let m = ModDescriptor { reduction: from, ..descs(1).remove(0) };
            let got = lowest_step(&m, 12, |d| {
                asked.push(d.reduction);
                if d.reduction < needed {
                    bail!(SizeRefusal(format!("too large at step {}", d.reduction)));
                }
                Ok(cond(d))
            });
            match got {
                Ok(c) => assert!(needed <= 12 && c.reduction == needed.max(from), "{from}, {needed}: {asked:?}"),
                Err(e) => {
                    assert!(needed == 13 && is_size_refusal(&e), "{from}, {needed}: {e:#}");
                    assert!(format!("{e:#}").ends_with(&format!("allowed: too large at step {from}")), "{e:#}");
                }
            }
            assert!(asked.len() <= 8, "{from}, {needed}: {asked:?}");
        }
        // Without permission only the step asked for is tried.
        for from in [0, 4] {
            let mut asked = Vec::new();
            let m = ModDescriptor { reduction: from, ..descs(1).remove(0) };
            let e = lowest_step(&m, 0, |d| {
                asked.push(d.reduction);
                bail!(SizeRefusal("too large".into()))
            });
            assert_eq!((e.unwrap_err().to_string(), asked), ("too large".to_string(), vec![from]));
        }
    }

    #[test]
    fn choices_come_in_order_and_once() {
        let mut pick = vec![0, 1];
        let mut all = vec![pick.clone()];
        while next_pick(&mut pick, 4) {
            all.push(pick.clone());
        }
        assert_eq!(all, [[0, 1], [0, 2], [1, 2], [0, 3], [1, 3], [2, 3]]);
        assert!(!next_pick(&mut [0], 1));
    }

    /// Many mods: an answer at once, and the least reduction while the choices can be tried.
    #[test]
    fn many_mods_are_solved_at_once() {
        for n in [24usize, 40, 66, 200] {
            // One unit too many, then more than any two mods can give up.
            let got = run(&vec![[5, 4, 3, 2]; n], 5 * n as u32 - 1, 3, &[]).unwrap();
            assert_eq!((got[0], got.iter().map(|&x| x as u32).sum::<u32>()), (1, 1), "{n} mods");
            let got = run(&vec![[5, 4, 3, 2]; n], 4 * n as u32, 3, &[]).unwrap();
            assert!(5 * n as u32 - got.iter().map(|&x| x as u32).sum::<u32>() == 4 * n as u32, "{n} mods: {got:?}");
        }
    }

    #[test]
    fn other_refusals_are_never_answered_with_reduction() {
        let asked = RefCell::new(0);
        let e = solve_least_reduced::<()>(
            &descs(2),
            3,
            |d| {
                *asked.borrow_mut() += 1;
                if d.id == "m1" {
                    bail!("a BIN cannot be rewritten");
                }
                Ok(cond(d))
            },
            |_| Ok(()),
            |_| unreachable!(),
        )
        .unwrap_err();
        assert_eq!((e.culprit, *asked.borrow()), (Some(1), 2));
        let e = solve_least_reduced::<()>(
            &descs(2),
            3,
            |d| Ok(cond(d)),
            |c| if c.len() == 1 { Ok(()) } else { bail!("both modify x.bin") },
            |_| unreachable!(),
        )
        .unwrap_err();
        assert!(e.culprit.is_none() && e.error.to_string().contains("both modify"));
        let e =
            solve_least_reduced::<()>(&descs(2), 3, |d| Ok(cond(d)), |_| Ok(()), |_| bail!("wrong bytes")).unwrap_err();
        assert!(e.error.to_string().contains("wrong bytes"));
    }
}
