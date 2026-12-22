//! The sets of containers a stack fits in, best first.

use super::{PoolLayout, PoolSolver, Shortage};
use rayon::prelude::*;
use std::collections::{HashSet, VecDeque};

/// Containers checked per round (in parallel).
const ROUND: usize = 64;

/// Free mounts, and as many containers for them.
struct Pick {
    mounts: Vec<usize>,
    conts: Vec<usize>,
}

/// Container sets that hold every item, best first (see the docs of `pool`). Also remembers why the
/// others were refused, for the error when none is left.
pub struct Layouts<'s, 'a> {
    solver: &'s PoolSolver<'a>,
    /// Still to look at.
    queue: std::vec::IntoIter<Pick>,
    /// Those with room, when each container is counted for every mount.
    ready: VecDeque<Pick>,
    /// The set missing the fewest items so far: `(items left out, containers)`.
    closest: Option<(usize, Vec<(usize, u8)>)>,
    /// Sets with room that the install does not allow, with the reason.
    pub refused: Vec<String>,
    nothing_needed: bool,
}

impl<'s, 'a> Layouts<'s, 'a> {
    pub(super) fn new(solver: &'s PoolSolver<'a>) -> Self {
        let mounts = solver.rules.mounts();
        let empty: Vec<usize> = (0..mounts.len()).filter(|&m| mounts[m].fixed.is_none()).collect();
        let taken: HashSet<usize> = mounts.iter().filter_map(|m| m.fixed.as_ref().map(|f| f.0)).collect();
        let usable: Vec<usize> = (0..solver.conts.len()).filter(|c| !taken.contains(c)).collect();
        let mut queue: Vec<Pick> = Vec::new();
        for k in 0..=empty.len() {
            let mut picks = combinations(&empty, k);
            // Mount preference: the sum of the positions, then the positions.
            picks.sort_by_key(|p| (p.iter().sum::<usize>(), p.clone()));
            for mounts in picks {
                let mut sets = combinations(&usable, k);
                sets.sort_by_cached_key(|s| {
                    let mut ids: Vec<&str> = s.iter().map(|&c| solver.wads[c].id.as_str()).collect();
                    ids.sort_unstable();
                    (s.iter().map(|&c| solver.conts[c].bytes).sum::<u64>(), ids.join("\n"))
                });
                queue.extend(sets.into_iter().map(|conts| Pick { mounts: mounts.clone(), conts }));
            }
        }
        Layouts {
            solver,
            queue: queue.into_iter(),
            ready: VecDeque::new(),
            closest: None,
            refused: Vec::new(),
            nothing_needed: solver.is_empty(),
        }
    }

    fn fixed(&self) -> Vec<(usize, usize)> {
        self.solver.rules.mounts().iter().enumerate().filter_map(|(m, x)| x.fixed.as_ref().map(|f| (m, f.0))).collect()
    }

    /// What is missing in the containers that come closest (once the layouts ran out).
    pub fn shortage(&self) -> Option<Shortage> {
        let (_, conts) = self.closest.as_ref()?;
        let set = self.solver.set(conts.clone());
        let mut p = self.solver.place(&set, usize::MAX);
        (!p.unplaced.is_empty()).then(|| self.solver.shortage(&set, &mut p))
    }

    /// The first arrangement of `conts` over the free `mounts` that the install allows and that
    /// still holds every item.
    fn arrange(&mut self, mounts: &[usize], conts: &[usize]) -> Option<PoolLayout> {
        let s = self.solver;
        for perm in permutations(conts) {
            let mut at: Vec<(usize, usize)> = self.fixed();
            at.extend(mounts.iter().copied().zip(perm.iter().copied()));
            at.sort_unstable();
            if at.iter().any(|&(m, c)| s.free[c][m].is_none()) {
                continue;
            }
            let pairs: Vec<(usize, usize)> = at.iter().map(|&(m, c)| (c, m)).collect();
            if let Err(why) = s.rules.check(&pairs) {
                if !self.refused.contains(&why) {
                    self.refused.push(why);
                }
                continue;
            }
            let set = s.set(at.iter().map(|&(m, c)| (c, 1u8 << m)).collect());
            let p = s.place(&set, usize::MAX);
            if p.unplaced.is_empty() {
                return Some(s.layout(at, &set, &p));
            }
            self.note(p.unplaced.len(), &set.conts);
        }
        None
    }

    fn note(&mut self, missing: usize, conts: &[(usize, u8)]) {
        if self.closest.as_ref().is_none_or(|(n, _)| missing < *n) {
            self.closest = Some((missing, conts.to_vec()));
        }
    }
}

impl Iterator for Layouts<'_, '_> {
    type Item = PoolLayout;

    fn next(&mut self) -> Option<PoolLayout> {
        if std::mem::take(&mut self.nothing_needed) {
            // No container needed: nothing to mount, whatever is mounted already.
            self.queue = Vec::new().into_iter();
            return Some(PoolLayout::empty(self.solver.parts.len()));
        }
        loop {
            while let Some(pick) = self.ready.pop_front() {
                if let Some(l) = self.arrange(&pick.mounts, &pick.conts) {
                    return Some(l);
                }
            }
            let round: Vec<Pick> = self.queue.by_ref().take(ROUND).collect();
            if round.is_empty() {
                return None;
            }
            // Necessary condition first, whatever the arrangement: each container counted for every
            // mount of the set it may go on.
            let fixed = self.fixed();
            let s = self.solver;
            // Of the sets that miss something, only one missing less than the closest so far counts.
            let limit = self.closest.as_ref().map_or(usize::MAX, |c| c.0);
            let fits: Vec<(usize, Vec<(usize, u8)>)> = round
                .par_iter()
                .map(|pick| {
                    let mask: u8 = pick.mounts.iter().map(|m| 1u8 << m).sum();
                    let mut v: Vec<(usize, u8)> = fixed.iter().map(|&(m, c)| (c, 1u8 << m)).collect();
                    v.extend(pick.conts.iter().map(|&c| (c, mask)));
                    let set = s.set(v);
                    (s.place(&set, limit).unplaced.len(), set.conts)
                })
                .collect();
            for (pick, (missing, set)) in round.into_iter().zip(fits) {
                if missing == 0 {
                    self.ready.push_back(pick);
                } else {
                    self.note(missing, &set);
                }
            }
        }
    }
}

/// Every choice of `k` elements of `v`, in order.
fn combinations(v: &[usize], k: usize) -> Vec<Vec<usize>> {
    if k == 0 {
        return vec![Vec::new()];
    }
    if v.len() < k {
        return Vec::new();
    }
    let mut out: Vec<Vec<usize>> = combinations(&v[1..], k - 1)
        .into_iter()
        .map(|mut c| {
            c.insert(0, v[0]);
            c
        })
        .collect();
    out.extend(combinations(&v[1..], k));
    out
}

/// Every order of `v`, the given one first.
fn permutations(v: &[usize]) -> Vec<Vec<usize>> {
    if v.len() <= 1 {
        return vec![v.to_vec()];
    }
    let mut out = Vec::new();
    for i in 0..v.len() {
        let mut rest = v.to_vec();
        let x = rest.remove(i);
        out.extend(permutations(&rest).into_iter().map(|mut p| {
            p.insert(0, x);
            p
        }));
    }
    out
}
