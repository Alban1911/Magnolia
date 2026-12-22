//! Choosing one version of each container WAD: the ones that can be mounted together.

use super::candidate::Checked;
use super::evaluate::short_rel;
use super::patch_key;
use crate::files::norm_path;
use crate::formats::wad::Toc;
use crate::game::index::GameIndex;
use crate::game::livecheck;
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Rounds of [`select_versions`] (it converges in two or three on real catalogs).
const SELECT_ROUNDS: usize = 8;

/// Mark the versions to use among the valid ones of `checked` as `selected`, with the selected ones
/// each cannot be mounted with; the others get the reason.
pub(super) fn select(checked: &mut [Checked], index: &GameIndex, locale: &str) {
    let valid: Vec<usize> = (0..checked.len()).filter(|&i| checked[i].result.status == "valid").collect();
    let versions: Vec<VersionInfo> = valid
        .iter()
        .map(|&i| {
            let (seed, r) = (&checked[i].seed, &checked[i].result);
            VersionInfo {
                path: norm_path(&seed.wad_path),
                mounts: r.valid_mounts.len(),
                breaks: r.breaks_modes.len(),
                slots: r.usable_t3 + r.usable_t0,
                capacity: r.total_t3_csz + r.total_t0_usz,
                patch: patch_key(&seed.patch),
            }
        })
        .collect();
    let pairs: Vec<(usize, usize)> = (0..versions.len())
        .flat_map(|a| ((a + 1)..versions.len()).map(move |b| (a, b)))
        .filter(|&(a, b)| versions[a].path != versions[b].path)
        .collect();
    let compat: HashMap<(usize, usize), Result<(), String>> = pairs
        .par_iter()
        .map(|&(a, b)| {
            let (ca, cb) = (&checked[valid[a]], &checked[valid[b]]);
            let (ma, mb) = (&ca.result.valid_mounts, &cb.result.valid_mounts);
            ((a, b), compatible(index, locale, ca.toc(), ma, cb.toc(), mb))
        })
        .collect();
    let pair = |a: usize, b: usize| compat.get(&(a.min(b), a.max(b)));
    let picks = select_versions(&versions, &|a, b| pair(a, b).is_none_or(|r| r.is_ok()));
    let winner_of: HashMap<&str, String> =
        picks.iter().map(|&v| (versions[v].path.as_str(), checked[valid[v]].seed.id())).collect();
    for (v, &i) in valid.iter().enumerate() {
        if picks.contains(&v) {
            let mut inc: Vec<(String, String)> = picks
                .iter()
                .filter(|&&w| w != v)
                .filter_map(|&w| match pair(v, w) {
                    Some(Err(why)) => Some((checked[valid[w]].seed.id(), why.clone())),
                    _ => None,
                })
                .collect();
            inc.sort();
            let c = &mut checked[i];
            c.result.status = "selected".into();
            c.result.incompatible_with = inc.iter().map(|(id, why)| format!("{id}: {why}")).collect();
            c.incompatible_with = inc.into_iter().map(|(id, _)| id).collect();
        } else {
            checked[i].result.reason =
                format!("valid, but {} was preferred for this WAD path", winner_of[versions[v].path.as_str()]);
        }
    }
}

/// Can containers `a` and `b` be mounted together, each at one of its valid mounts (two different
/// mounts)? `Ok` when they share no path or some mount pair passes `livecheck::pair_findings`;
/// otherwise the findings of the first pair tried.
pub(super) fn compatible(
    index: &GameIndex,
    locale: &str,
    a: &Toc,
    a_mounts: &[String],
    b: &Toc,
    b_mounts: &[String],
) -> Result<(), String> {
    let (small, big) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if !small.iter().any(|e| big.contains(e.path_hash)) {
        return Ok(());
    }
    let mut first: Option<String> = None;
    for ma in a_mounts {
        for mb in b_mounts.iter().filter(|mb| norm_path(mb) != norm_path(ma)) {
            let f = livecheck::pair_findings(index, locale, a, ma, b, mb);
            if f.is_empty() {
                return Ok(());
            }
            first.get_or_insert_with(|| format!("at {} + {}: {}", short_rel(ma), short_rel(mb), f.join("; ")));
        }
    }
    Err(first.unwrap_or_else(|| "no two different valid mounts".to_string()))
}

/// One valid version of a WAD path, for [`select_versions`].
#[derive(Debug, Clone)]
pub(super) struct VersionInfo {
    /// WAD path (normalized): one version per path is selected.
    pub(super) path: String,
    /// Number of valid mounts.
    pub(super) mounts: usize,
    /// Number of disabled modes it breaks at its valid mounts.
    pub(super) breaks: usize,
    /// Usable slots.
    pub(super) slots: usize,
    /// Usable capacity (bytes).
    pub(super) capacity: u64,
    /// `(major, minor)` of its patch.
    pub(super) patch: (u32, u32),
}

/// Pick one version per WAD path. Per path: the version that breaks the fewest disabled modes,
/// then is valid at the most mounts, then is incompatible with the fewest versions picked for the
/// other paths (`compat(i, j)`: versions `i` and `j` can be mounted together), then has the most
/// slots, the most capacity, the newest patch. The compatibility term depends on the other picks,
/// so the choice is repeated until stable (bounded), from several starts: the best version of
/// each path, and for every patch the versions of that patch where a path has one (families of
/// WADs from one release, e.g. event WADs, tend to agree with each other). The result with the
/// fewest broken disabled modes, then the most valid mounts, the fewest incompatible pairs, the
/// most slots and capacity wins. Returns indices into `versions`.
pub(super) fn select_versions<'v>(versions: &'v [VersionInfo], compat: &dyn Fn(usize, usize) -> bool) -> Vec<usize> {
    let mut by_path: BTreeMap<&'v str, Vec<usize>> = BTreeMap::new();
    for (i, v) in versions.iter().enumerate() {
        by_path.entry(v.path.as_str()).or_default().push(i);
    }
    let key = |i: usize, conflicts: usize| {
        let v = &versions[i];
        (Reverse(v.breaks), v.mounts, Reverse(conflicts), v.slots, v.capacity, v.patch, Reverse(i))
    };
    let best_alone: BTreeMap<&'v str, usize> =
        by_path.iter().map(|(p, vs)| (*p, *vs.iter().max_by_key(|&&i| key(i, 0)).unwrap())).collect();
    let descend = |mut pick: BTreeMap<&'v str, usize>| {
        for _ in 0..SELECT_ROUNDS {
            let mut changed = false;
            for (path, vs) in &by_path {
                let others: Vec<usize> = pick.iter().filter(|(p, _)| *p != path).map(|(_, &i)| i).collect();
                let best =
                    *vs.iter().max_by_key(|&&i| key(i, others.iter().filter(|&&j| !compat(i, j)).count())).unwrap();
                if pick[path] != best {
                    pick.insert(path, best);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        pick.into_values().collect::<Vec<usize>>()
    };
    let score = |picks: &[usize]| {
        let mut bad_pairs = 0usize;
        for (k, &a) in picks.iter().enumerate() {
            bad_pairs += picks[k + 1..].iter().filter(|&&b| !compat(a, b)).count();
        }
        let sum = |f: &dyn Fn(&VersionInfo) -> u64| picks.iter().map(|&i| f(&versions[i])).sum::<u64>();
        (
            Reverse(sum(&|v| v.breaks as u64)),
            sum(&|v| v.mounts as u64),
            Reverse(bad_pairs),
            sum(&|v| v.slots as u64),
            sum(&|v| v.capacity),
        )
    };
    let patches: BTreeSet<(u32, u32)> = versions.iter().map(|v| v.patch).collect();
    let mut starts = vec![best_alone.clone()];
    for p in patches {
        let mut start = best_alone.clone();
        for (path, vs) in &by_path {
            if let Some(&i) = vs.iter().filter(|&&i| versions[i].patch == p).max_by_key(|&&i| key(i, 0)) {
                start.insert(path, i);
            }
        }
        if !starts.contains(&start) {
            starts.push(start);
        }
    }
    let mut best: Option<Vec<usize>> = None;
    for start in starts {
        let picks = descend(start);
        if best.as_ref().is_none_or(|b| score(&picks) > score(b)) {
            best = Some(picks);
        }
    }
    best.unwrap_or_default()
}
