//! Two mods that write the same stock entry: how the older one goes next to the newer one.

use super::join::is_whole_enough;
use super::{LooseFile, ModConditions, StockLock};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// How a mod goes next to newer ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Beside {
    /// They share nothing.
    Whole,
    /// Without these `files` of its own (`ModDescriptor::without`): the newer mods, `with` the first,
    /// bring theirs.
    Without { files: Vec<u64>, with: usize, lock: StockLock },
    /// As one mod with the newer mods `with`, which change other things about the same files (`lock`: one of
    /// them), under them (`ModDescriptor::under`). Without these `files`, which other newer mods bring.
    Joined { files: Vec<u64>, with: Vec<usize>, lock: StockLock },
    /// Not at all: the newer mod `with` (its index) replaces what it is about. `lock`: a stock entry
    /// both write.
    Not { with: usize, lock: StockLock },
}

/// How `older` goes next to `newer`: a few pictures both have are left to the newer ones when they are
/// at most a quarter of its files ([`is_whole_enough`]).
pub fn beside(older: &ModConditions, newer: &[&ModConditions]) -> Beside {
    // The pictures left to newer mods, with the mods that bring them.
    let mut loose: BTreeMap<LooseFile, BTreeSet<usize>> = BTreeMap::new();
    let mut joined: BTreeMap<usize, &StockLock> = BTreeMap::new();
    let mut first: Option<(usize, &StockLock)> = None;
    for (with, n) in newer.iter().enumerate() {
        let theirs: HashMap<(&str, u64), &StockLock> =
            n.locks.iter().map(|l| ((l.wad.as_str(), l.path_hash), l)).collect();
        for lock in &older.locks {
            let Some(their) = theirs.get(&(lock.wad.as_str(), lock.path_hash)) else { continue };
            if let Some(file) = lock.loose {
                loose.entry(file).or_default().insert(with);
            } else if lock.change.goes_under(their.change) {
                joined.entry(with).or_insert(lock);
            } else {
                return Beside::Not { with, lock: lock.clone() };
            }
            first.get_or_insert((with, lock));
        }
    }
    let Some((with, lock)) = first else { return Beside::Whole };
    if !is_whole_enough((loose.len(), loose.keys().map(|f| f.bytes).sum()), older.files) {
        return Beside::Not { with, lock: lock.clone() };
    }
    let mut files: Vec<u64> =
        loose.iter().filter(|(_, by)| by.iter().any(|w| !joined.contains_key(w))).map(|(f, _)| f.path_hash).collect();
    files.sort_unstable();
    match joined.first_key_value() {
        Some((_, &lock)) => Beside::Joined { files, with: joined.keys().copied().collect(), lock: lock.clone() },
        None => Beside::Without { files, with, lock: lock.clone() },
    }
}
