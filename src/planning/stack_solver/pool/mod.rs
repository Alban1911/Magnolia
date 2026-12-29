//! The one pool of container slots a whole mod stack shares.
//!
//! Every payload that needs a container slot is a [`PoolItem`] (its measured size and what kind of
//! slot may take it). [`PoolSolver`] picks which catalog container goes on which mount for the
//! WHOLE stack and gives every item its own slot in one of them, type 3 and type 0 alike; no
//! mount or container belongs to a mod.
//!
//! The search is exact for a given set of containers: items are placed scarcest first (the ones
//! the fewest slots can take, each in the slot the fewest other items could use), and an item
//! that finds no free slot moves earlier ones along an augmenting path. When there is no such path
//! no placement of these items into these containers exists (bipartite matching), so an accepted
//! set really has room by size and a refused one really has not. Sets are tried by number of
//! mounts, mount preference, then total download size: the first that fits is the answer, which
//! depends on the items and the catalog only, never on the order the mods were enabled in.
//!
//! What sizes cannot tell (a BIN rewritten with real paths, a BIN split because no slot takes it
//! whole) is settled by the parts' own planners, which plan for real in the slots reserved here
//! (`stack_solver::solve`); [`Layouts`] hands out the next set when that fails.
//!
//! A path held by two of the mounted containers is ambiguous (which one the engine reads depends on
//! the mount order), so no such slot is ever used.
//!
//! The spare slots of the install itself ([`PoolRules::spares`]) are containers that are always
//! mounted and take no mount. A file goes there only when the containers of the set have no slot for
//! it; when the spare slots alone hold everything, no container is mounted.

use crate::catalog::ContainerWad;
use crate::files::norm_path;
use crate::packing::fit::{self, Form, PayloadKind, PayloadSize, SlotDims};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

mod layouts;
mod solver;

pub use layouts::Layouts;
pub use solver::PoolSolver;

/// [`PayloadSize`] in a form that can be stored with a mod's conditions and compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ItemSize {
    kind: u8,
    level: i32,
    /// `raw_len`, `zstd_len`, `zstd_by_tier`.
    exact: (u64, u64, [u64; 4]),
    padded: Option<(u64, u64, [u64; 4])>,
    bkhd_end: Option<u64>,
    raw_ok: bool,
    may_shrink: u64,
}

const KINDS: [PayloadKind; 8] = [
    PayloadKind::Prop,
    PayloadKind::Tex,
    PayloadKind::Dds,
    PayloadKind::Bank,
    PayloadKind::MapGeo,
    PayloadKind::Skl,
    PayloadKind::Anm,
    PayloadKind::Generic,
];

impl From<PayloadSize> for ItemSize {
    fn from(s: PayloadSize) -> Self {
        let form = |f: Form| (f.raw_len, f.zstd_len, f.zstd_by_tier);
        ItemSize {
            kind: KINDS.iter().position(|k| *k == s.kind).unwrap_or(KINDS.len() - 1) as u8,
            level: s.level,
            exact: form(s.exact),
            padded: s.padded.map(form),
            bkhd_end: s.bkhd_end,
            raw_ok: s.raw_ok,
            may_shrink: s.may_shrink,
        }
    }
}

impl From<ItemSize> for PayloadSize {
    fn from(s: ItemSize) -> Self {
        let form = |(raw_len, zstd_len, zstd_by_tier): (u64, u64, [u64; 4])| Form { raw_len, zstd_len, zstd_by_tier };
        PayloadSize {
            kind: KINDS[(s.kind as usize).min(KINDS.len() - 1)],
            level: s.level,
            exact: form(s.exact),
            padded: s.padded.map(form),
            bkhd_end: s.bkhd_end,
            raw_ok: s.raw_ok,
            may_shrink: s.may_shrink,
        }
    }
}

impl ItemSize {
    /// Decoded length of the payload.
    pub fn raw_len(&self) -> u64 {
        self.exact.0
    }

    /// Compressed length of the payload at its measuring level.
    pub fn zstd_len(&self) -> u64 {
        self.exact.1
    }
}

/// One payload that needs a container slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolItem {
    /// Identifies the payload within its part (a path hash; see [`part_key`] for split parts).
    pub key: u64,
    /// Human label.
    pub label: String,
    pub size: ItemSize,
    /// May go into a type-0 (raw) slot.
    pub raw_allowed: bool,
    /// A BIN its planner can split into linked parts when no slot takes it whole: the solver
    /// places it whole when it can, and otherwise only checks that room for its parts is left.
    #[serde(default)]
    pub splittable: bool,
    /// See [`PackItem::short_link`](crate::packing::pack::PackItem::short_link).
    #[serde(default)]
    pub short_link: bool,
}

/// Key of part `i` of a payload split in several (part 0 is the payload itself).
pub fn part_key(key: u64, i: usize) -> u64 {
    if i == 0 {
        key
    } else {
        xxhash_rust::xxh64::xxh64(&(i as u64).to_le_bytes(), key)
    }
}

/// Whether a payload of `size` fits a slot of `dims` (raw slots only when `raw_allowed`).
pub fn takes(size: &PayloadSize, raw_allowed: bool, dims: SlotDims) -> bool {
    match dims.typ {
        3 => fit::fit(size, dims).is_ok(),
        0 => raw_allowed && fit::fit(size, dims).is_ok(),
        _ => false,
    }
}

/// The typed error of everything refused because of SIZE: a file no container slot can take, a
/// mod or a stack that needs more or larger slots than there are. Smaller files may make it fit
/// (`stack_solver::reduce`); any other refusal stays whatever the sizes are. Found through
/// contexts with [`is_size_refusal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeRefusal(pub String);

impl std::fmt::Display for SizeRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SizeRefusal {}

/// Whether `e` was refused for size (see [`SizeRefusal`]).
pub fn is_size_refusal(e: &anyhow::Error) -> bool {
    e.downcast_ref::<SizeRefusal>().is_some()
}

/// What a stack lacks in the containers that come closest to holding it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortage {
    /// Files competing for the same slots.
    pub needed: usize,
    /// Slots that can take them.
    pub available: usize,
    /// Smallest of those files (decoded bytes).
    pub min_len: u64,
    /// Storage type when all those slots share it (0 raw, 3 zstd).
    pub slot_type: Option<u8>,
    /// `(part index, number of those files)`, most first.
    pub by_part: Vec<(usize, usize)>,
    /// Labels of the files left without a slot (largest first).
    pub left_out: Vec<String>,
}

pub(crate) fn megabytes(n: u64) -> String {
    if n >= 100 * 1024 {
        format!("{:.1} MB", n as f64 / 1_048_576.0)
    } else {
        format!("{} KB", n.div_ceil(1024))
    }
}

impl std::fmt::Display for Shortage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.slot_type {
            Some(0) => "raw ",
            Some(3) => "compressed ",
            _ => "",
        };
        write!(
            f,
            "needs {} {kind}container slot{} of {} or more, {} available",
            self.needed,
            if self.needed == 1 { "" } else { "s" },
            megabytes(self.min_len),
            self.available
        )
    }
}

/// One mount of the pool.
#[derive(Debug, Clone)]
pub struct PoolMount {
    /// Game-relative WAD path.
    pub rel: String,
    /// A container already mounted there that stays: its catalog index, and the slots (path
    /// hashes) other mods hold in it.
    pub fixed: Option<(usize, HashSet<u64>)>,
}

/// What the live install allows (implemented over `livecheck` by the stack planner, and by fakes in
/// tests).
pub trait PoolRules: Sync {
    /// The mounts containers may go on, most preferred first, then one per [`PoolRules::spares`] with
    /// that one `fixed` (at most 8 in all).
    fn mounts(&self) -> &[PoolMount];
    /// The WADs of the install with spare slots (`planning::spare_slots`): containers `n..`, `n` being
    /// the number of catalog containers.
    fn spares(&self) -> &[ContainerWad];
    /// Mounts that take no container in this stack, as reasons for the refusal of a stack that
    /// does not fit.
    fn unusable(&self) -> &[String];
    /// Per catalog slot of `container`: may it be written with the container at `mount`?
    fn writable(&self, container: usize, mount: usize) -> Vec<bool>;
    /// Every path the container holds (as far as known without a download).
    fn paths(&self, container: usize) -> Arc<HashSet<u64>>;
    /// Whether `container` is valid at `mount`, when that is known without a download.
    fn known_valid(&self, container: usize, mount: usize) -> Option<bool>;
    /// Whether these containers `(container, mount)` may be mounted together (reads them, so it may
    /// download): the reason when they may not.
    fn check(&self, set: &[(usize, usize)]) -> Result<(), String>;
}

/// Whether a part that may use the mounts `only` (`None`: any) may use `rel`.
pub(super) fn may_use(only: Option<&[String]>, rel: &str) -> bool {
    only.is_none_or(|o| o.iter().any(|x| norm_path(x) == norm_path(rel)))
}

/// The mounts such a part may use, for [`PoolPart::mounts`].
pub(super) fn mount_mask(only: Option<&[String]>, mounts: &[PoolMount]) -> u8 {
    mounts.iter().enumerate().filter(|(_, m)| may_use(only, &m.rel)).map(|(i, _)| 1u8 << i).sum()
}

/// The items of one part of one mod.
#[derive(Debug, Clone, Copy)]
pub struct PoolPart<'a> {
    pub items: &'a [PoolItem],
    /// Mounts (bit per [`PoolRules::mounts`] index) whose containers may hold them.
    pub mounts: u8,
}

/// Which container goes on which mount, and the slot of every item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolLayout {
    /// `(mount index, container index)`, by mount index.
    pub mounts: Vec<(usize, usize)>,
    /// Per part, per item: `(index into mounts, index into the container's catalog slots)`;
    /// `None` only for a splittable item no slot takes whole.
    pub slots: Vec<Vec<Option<(usize, usize)>>>,
    /// Per entry of `mounts`: the usable catalog slots no item holds.
    pub spare: Vec<Vec<usize>>,
}

impl PoolLayout {
    fn empty(parts: usize) -> PoolLayout {
        PoolLayout { mounts: Vec::new(), slots: vec![Vec::new(); parts], spare: Vec::new() }
    }
}

#[cfg(test)]
pub(super) mod tests;
