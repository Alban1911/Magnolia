//! Which unused TFT shader hosts each custom shader of a stack.

use super::compiled::ShaderFileKey;
use super::{CustomShader, SpareShader};
use crate::files::norm_path;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::wad::TocEntry;
use crate::packing::fit::{self, PayloadSize, SlotDims};
use crate::planning::stack_solver::pool::{ItemSize, SizeRefusal};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

/// What one custom shader of a mod needs from `ShaderCache.dx11.wad.client` (stored in
/// `ModConditions` so the stack solver can check and allocate shader hosts without reopening mods).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaderNeed {
    /// Original `objectPath` as written in the mod's BIN(s).
    pub object_path: String,
    /// Lowercase `/`-normalized `objectPath`.
    pub key: String,
    /// Per active compiled shader file: its key and measured size.
    pub files: Vec<(ShaderFileKey, ItemSize)>,
    /// Sorted `SpareShader::def_hash`es verified against real bytes via [`spare_fits_shader_bytes`]
    /// (covers small `TOC3.0` slots where `fit::fit`'s 296 B generic padding margin exceeds
    /// `prefix_budget(csz)` even though zero-padded `TOC3.0` aligns easily). `None` falls back to
    /// [`fit::fit`] per file.
    #[serde(default)]
    pub verified_hosts: Option<Vec<u32>>,
}

/// Stand-in target `objectPath` used during `union_view` sizing so any BIN containing a
/// `CustomShaderDef` is measured at least as large as the longest spare shader path on the install.
pub fn stand_in_shader_path(spares: &[SpareShader]) -> String {
    let max_len = spares.iter().map(|s| s.object_path.len()).max().unwrap_or(64).max(64);
    let prefix = "Shaders/SkinnedMesh/TFT_MagnoliaStandIn_";
    let mut s = String::with_capacity(max_len);
    s.push_str(prefix);
    let mut x: u32 = 0x9E37_79B9;
    while s.len() < max_len {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        s.push(b"abcdefghijklmnopqrstuvwxyz0123456789_"[(x % 37) as usize] as char);
    }
    s.truncate(max_len);
    s
}

/// Minimum zstd level that fits `data` into `slot`, falling back to exact `slotprep::aligns` on
/// `NoFit::CompressedTooLarge` (small `TOC3.0` slots such as `usz=450, csz=312` have a prefix
/// budget below `fit`'s 296 B generic padding margin even though zero-padded `TOC3.0` aligns in
/// ~70 bytes).
pub fn fit_shader_slot_bytes(data: &[u8], slot: &TocEntry) -> std::result::Result<i32, fit::NoFit> {
    let dims = SlotDims::from(slot);
    match fit::fit_slot(data, dims) {
        Ok((level, _)) => Ok(level),
        Err(err @ fit::NoFit::CompressedTooLarge { .. }) => {
            if crate::packing::slotprep::aligns(data, dims, slot.path_hash, "") {
                Ok(fit::MEASURE_LEVEL)
            } else {
                Err(err)
            }
        }
        Err(err) => Err(err),
    }
}

/// Whether `spare` has a fitting slot for every compiled file of `need`.
pub fn spare_fits_need(spare: &SpareShader, need: &ShaderNeed) -> bool {
    if !need.files.iter().all(|(fk, _)| spare.slots.contains_key(fk)) {
        return false;
    }
    if let Some(verified) = &need.verified_hosts {
        return verified.binary_search(&spare.def_hash).is_ok();
    }
    need.files.iter().all(|(fk, item_size)| {
        spare.slots.get(fk).is_some_and(|e| {
            let size: PayloadSize = (*item_size).into();
            fit::fit(&size, SlotDims::from(e)).is_ok()
        })
    })
}

/// Whether `spare` can hold every real compiled file payload of `sh` (trying higher zstd levels
/// through `fit_slot` and exact `slotprep::aligns` for small `TOC3.0` slots).
pub fn spare_fits_shader_bytes(spare: &SpareShader, sh: &CustomShader, loaded: &LoadedMod) -> bool {
    sh.files.iter().all(|(fk, &idx)| {
        spare.slots.get(fk).is_some_and(|e| fit_shader_slot_bytes(&loaded.entries[idx].data, e).is_ok())
    })
}

/// Allocate one distinct [`SpareShader`] per `(mod_label, ShaderNeed)` across the whole stack using
/// exact bipartite matching (scarcest need first, smallest-capacity fitting host first so large
/// multi-bundle hosts stay free for big shaders).
///
/// Any `SpareShader` that owns a path hash in `blocked_hashes` (already patched by an active mod,
/// written by a stock write in the stack, or shadowed by a container mounted after
/// `ShaderCache.dx11.wad.client`) is excluded. Returns the index into `spares` assigned to each
/// need (same order as `needs`). Refused for size ([`SizeRefusal`]) when they do not all fit: with fewer
/// mods they may.
pub fn solve_shader_hosts(
    needs: &[(&str, &ShaderNeed)],
    spares: &[SpareShader],
    blocked_hashes: &HashSet<u64>,
) -> Result<Vec<usize>> {
    if needs.is_empty() {
        return Ok(Vec::new());
    }
    // Usable hosts ordered smallest-capacity first (fewest slots, then smallest total usz, then name).
    let mut usable: Vec<usize> =
        (0..spares.len()).filter(|&h| spares[h].files().all(|f| !blocked_hashes.contains(&f))).collect();
    usable.sort_by_key(|&h| {
        let s = &spares[h];
        let total_u: u64 = s.slots.values().map(|e| e.usz as u64).sum();
        (s.slots.len(), total_u, s.object_path.as_str())
    });
    let fitting: Vec<Vec<usize>> = needs
        .iter()
        .map(|(_, need)| {
            let mut hosts: Vec<usize> = usable.iter().copied().filter(|&h| spare_fits_need(&spares[h], need)).collect();
            // Hosts in the same shader folder first (`shaders/skinnedmesh/` for a `SkinnedMesh` shader).
            let folder = |p: &str| p.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
            hosts.sort_by_key(|&h| folder(&norm_path(&spares[h].object_path)) != folder(&need.key));
            hosts
        })
        .collect();
    if let Some(((who, need), _)) = needs.iter().zip(&fitting).find(|(_, hosts)| hosts.is_empty()) {
        bail!(SizeRefusal(format!("'{who}': every unused shader slot large enough for its custom shader '{}' is taken or hidden by a container", need.object_path)));
    }
    match_hosts(&fitting).ok_or_else(|| {
        let (n, left) = (needs.len(), usable.len());
        SizeRefusal(format!("the {n} custom shaders of these mods do not fit in the {left} unused shader slots left"))
            .into()
    })
}

/// One distinct host per need out of those that fit it (`fitting`, best first): bipartite matching with
/// augmenting paths, the needs with the fewest hosts first. `None` when they cannot all have one.
fn match_hosts(fitting: &[Vec<usize>]) -> Option<Vec<usize>> {
    let mut order: Vec<usize> = (0..fitting.len()).collect();
    order.sort_by_key(|&need| fitting[need].len());
    let mut owner: HashMap<usize, usize> = HashMap::new();
    let mut assigned: Vec<Option<usize>> = vec![None; fitting.len()];
    for need in order {
        if let Some(&h) = fitting[need].iter().find(|h| !owner.contains_key(h)) {
            owner.insert(h, need);
            assigned[need] = Some(h);
            continue;
        }
        // All taken: look (breadth first) for a chain of needs that can each move to another host.
        let mut via: HashMap<usize, usize> = HashMap::new();
        let mut queue = VecDeque::from([need]);
        let mut free: Option<usize> = None;
        'search: while let Some(asking) = queue.pop_front() {
            for &h in &fitting[asking] {
                if via.contains_key(&h) {
                    continue;
                }
                via.insert(h, asking);
                match owner.get(&h) {
                    None => {
                        free = Some(h);
                        break 'search;
                    }
                    Some(&other) => queue.push_back(other),
                }
            }
        }
        // Move them along it, from the free host back to `need`.
        let mut next = Some(free?);
        while let Some(h) = next {
            let mover = via[&h];
            owner.insert(h, mover);
            next = assigned[mover].replace(h);
        }
    }
    assigned.into_iter().collect()
}
