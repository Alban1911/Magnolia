//! Two mods that write the same stock entry: how the older one goes next to the newer one.

use super::{LooseFile, ModConditions, StockLock};
use std::collections::{BTreeSet, HashSet};

/// How a mod goes next to newer ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Beside {
    /// They share nothing.
    Whole,
    /// Without these `files` of its own (`ModDescriptor::without`): the newer mods, `with` the first,
    /// bring theirs.
    Without { files: Vec<u64>, with: usize, lock: StockLock },
    /// Not at all: the newer mod `with` (its index) replaces what it is about. `lock`: a stock entry
    /// both write.
    Not { with: usize, lock: StockLock },
}

/// How `older` goes next to `newer`: a few pictures both have are left to the newer ones when they are
/// at most a quarter of its files, by number and by size.
pub fn beside(older: &ModConditions, newer: &[&ModConditions]) -> Beside {
    let mut loose: BTreeSet<LooseFile> = BTreeSet::new();
    let mut first: Option<(usize, &StockLock)> = None;
    for (with, n) in newer.iter().enumerate() {
        let theirs: HashSet<(&str, u64)> = n.locks.iter().map(|l| (l.wad.as_str(), l.path_hash)).collect();
        for lock in older.locks.iter().filter(|l| theirs.contains(&(l.wad.as_str(), l.path_hash))) {
            let Some(file) = lock.loose else { return Beside::Not { with, lock: lock.clone() } };
            loose.insert(file);
            first.get_or_insert((with, lock));
        }
    }
    let Some((with, lock)) = first else { return Beside::Whole };
    let (files, bytes) = older.files;
    if loose.len() * 4 > files || loose.iter().map(|f| f.bytes).sum::<u64>() * 4 > bytes {
        return Beside::Not { with, lock: lock.clone() };
    }
    let mut files: Vec<u64> = loose.into_iter().map(|f| f.path_hash).collect();
    files.sort_unstable();
    Beside::Without { files, with, lock: lock.clone() }
}
