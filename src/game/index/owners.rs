//! Which installed WADs hold a path: the hash ownership index over the whole install.

use super::GameIndex;
use crate::formats::wad;
use rayon::prelude::*;
use std::collections::HashSet;

/// One WAD's `(hash, wad id)` pairs, or `(rel, error)` if its TOC could not be read.
type OwnerChunk = std::result::Result<Vec<(u64, u16)>, (String, String)>;

/// Sorted `(hash, wad id)` pairs stored as two parallel arrays (10 bytes per pair).
pub(super) struct HashOwners {
    hashes: Vec<u64>,
    wads: Vec<u16>,
    unreadable: Vec<(String, String)>,
}

impl GameIndex {
    fn owner_index(&self) -> &HashOwners {
        if let Some(o) = self.owners.get() {
            return o;
        }
        // Built outside `get_or_init`: the build runs a rayon par_iter, and a rayon worker waiting
        // for it can steal an outer job that calls this again; a reentrant `get_or_init` deadlocks.
        // Concurrent first callers may build it twice; the first result is kept.
        let built = {
            let per: Vec<OwnerChunk> = self
                .wads
                .par_iter()
                .enumerate()
                .map(|(i, w)| {
                    let entries: Vec<u64> = match self.tocs[i].get() {
                        Some(t) => t.iter().map(|e| e.path_hash).collect(),
                        None => match wad::read_toc(&self.abs(&w.rel)) {
                            Ok(t) => t.iter().map(|e| e.path_hash).collect(),
                            Err(err) => return Err((w.rel.clone(), format!("{err:#}"))),
                        },
                    };
                    Ok(entries.into_iter().map(|h| (h, i as u16)).collect())
                })
                .collect();
            let mut unreadable = Vec::new();
            let total: usize = per.iter().map(|r| r.as_ref().map(|v| v.len()).unwrap_or(0)).sum();
            let mut pairs: Vec<(u64, u16)> = Vec::with_capacity(total);
            for r in per {
                match r {
                    Ok(v) => pairs.extend(v),
                    Err(e) => unreadable.push(e),
                }
            }
            pairs.par_sort_unstable();
            pairs.dedup();
            let mut hashes = Vec::with_capacity(pairs.len());
            let mut wads = Vec::with_capacity(pairs.len());
            for (h, w) in pairs {
                hashes.push(h);
                wads.push(w);
            }
            HashOwners { hashes, wads, unreadable }
        };
        self.owners.get_or_init(|| built)
    }

    /// Build the hash ownership index now (it is otherwise built on the first ownership query).
    pub fn build_owner_index(&self) {
        self.owner_index();
    }

    /// WADs (Game-relative path, error) skipped by the ownership index because their TOC could
    /// not be read.
    pub fn unreadable_wads(&self) -> &[(String, String)] {
        &self.owner_index().unreadable
    }

    /// Indices into [`GameIndex::wads`] of every installed WAD containing `path_hash`, in the order
    /// of [`GameIndex::owners_of`] (no allocation: slot checks ask this for every container slot).
    pub(crate) fn owner_wads(&self, path_hash: u64) -> &[u16] {
        let o = self.owner_index();
        let lo = o.hashes.partition_point(|&h| h < path_hash);
        let hi = o.hashes.partition_point(|&h| h <= path_hash);
        &o.wads[lo..hi]
    }

    /// Game-relative paths of every installed WAD containing `path_hash` (path order).
    pub fn owners_of(&self, path_hash: u64) -> Vec<&str> {
        self.owner_wads(path_hash).iter().map(|&i| self.wads[i as usize].rel.as_str()).collect()
    }

    /// Like [`GameIndex::owners_of`], skipping the WADs listed in `excluded` (paths or file names,
    /// case-insensitive), e.g. the mount being replaced and mounts Magnolia currently replaces.
    pub fn owners_of_excluding(&self, path_hash: u64, excluded: &[&str]) -> Vec<&str> {
        let ex: HashSet<u16> = excluded.iter().filter_map(|w| self.id_of(w)).collect();
        self.owner_wads(path_hash)
            .iter()
            .filter(|i| !ex.contains(i))
            .map(|&i| self.wads[i as usize].rel.as_str())
            .collect()
    }
}
