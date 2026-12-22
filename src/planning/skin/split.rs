//! Splitting a hosted skin BIN that no free container slot can take.

use super::*;
use crate::formats::propbin::{decode_object, fnv1a_32, object_hash, PropBin};
use crate::packing::fit::BinGrowth;

/// Growth of a split part once the next part of the chain is appended to its dependency list (a
/// synthesized slot path of at most [`MAX_SYNTH_LEN`] bytes, its u16 length; compressed: all
/// literals plus a split sequence, the bound `fit::bin_growth_upper_bound` uses).
pub(super) fn chain_link_growth() -> BinGrowth {
    let raw = MAX_SYNTH_LEN as u64 + 2;
    BinGrowth { occurrences: 1, raw, zstd: raw + 12 + 32 }
}

/// `part` (a split part from [`split_particle_systems`]) with `next` appended to its dependencies.
pub(super) fn with_chain_link(part: &[u8], next: &str) -> anyhow::Result<Vec<u8>> {
    let mut pb = PropBin::parse(part)?;
    pb.dependencies.push(next.as_bytes().to_vec());
    Ok(pb.to_bytes())
}

/// Particle systems of the BIN each particle system links to (`KIND_LINK`; raw 4-byte matches
/// when an object cannot be decoded), by object index.
fn vfx_links(pb: &PropBin, vfx: &[usize]) -> HashMap<usize, Vec<usize>> {
    let index_of: HashMap<u32, usize> = vfx.iter().filter_map(|&i| Some((object_hash(&pb.objects[i])?, i))).collect();
    let mut out = HashMap::new();
    for &i in vfx {
        let blob = &pb.objects[i];
        let mut hashes: Vec<u32> = Vec::new();
        match decode_object(pb.classes[i], blob) {
            Ok(o) => o.visit(&mut |v| hashes.extend(v.object_ref())),
            Err(_) if blob.len() > 4 => {
                hashes.extend(blob[4..].windows(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())))
            }
            Err(_) => {}
        }
        let mut targets: Vec<usize> =
            hashes.into_iter().filter_map(|h| index_of.get(&h).copied()).filter(|&t| t != i).collect();
        targets.sort_unstable();
        targets.dedup();
        out.insert(i, targets);
    }
    out
}

/// Some object of `which` links to an object this BIN does not define (it may live in a dependency).
fn has_outside_links(pb: &PropBin, which: &[usize]) -> bool {
    let own: HashSet<u32> = pb.objects.iter().filter_map(|o| object_hash(o)).collect();
    which.iter().any(|&i| {
        let mut outside = false;
        if let Ok(o) = decode_object(pb.classes[i], &pb.objects[i]) {
            o.visit(&mut |v| outside |= v.link_target().is_some_and(|h| h != 0 && !own.contains(&h)));
        }
        outside
    })
}

/// `systems` with parents before their children (`links`: parent -> children), the largest (`cost`)
/// first among those that can come next. The members of a cycle, if any, follow in size order.
fn parents_first(systems: &[usize], links: &HashMap<usize, Vec<usize>>, cost: impl Fn(usize) -> usize) -> Vec<usize> {
    let mut waiting_for: HashMap<usize, usize> = systems.iter().map(|&i| (i, 0)).collect();
    for t in links.values().flatten() {
        *waiting_for.get_mut(t).expect("a particle system") += 1;
    }
    let by_size = |v: &mut Vec<usize>| v.sort_by(|&a, &b| cost(b).cmp(&cost(a)).then(a.cmp(&b)));
    let mut ready: Vec<usize> = systems.iter().copied().filter(|i| waiting_for[i] == 0).collect();
    let mut order: Vec<usize> = Vec::with_capacity(systems.len());
    let mut done: HashSet<usize> = HashSet::new();
    while order.len() < systems.len() {
        if ready.is_empty() {
            // A cycle: take the largest particle system left.
            let mut rest: Vec<usize> = systems.iter().copied().filter(|i| !done.contains(i)).collect();
            by_size(&mut rest);
            ready.push(rest[0]);
        }
        by_size(&mut ready);
        let i = ready.remove(0);
        if !done.insert(i) {
            continue;
        }
        order.push(i);
        for &t in &links[&i] {
            let n = waiting_for.get_mut(&t).expect("a particle system");
            *n = n.saturating_sub(1);
            if *n == 0 && !done.contains(&t) {
                ready.push(t);
            }
        }
    }
    order
}

/// Split `bytes` (a PROP BIN) into a chain of parts of at most `limit` decoded bytes that each fit
/// `dims` (the slot the parts are sized for) with room for one chain link: every object other than
/// a `VfxSystemDefinitionData` stays in the base (part 0, which keeps the BIN's dependency list);
/// particle systems fill the base while it fits, then add-on BINs. The caller makes each part list
/// the next one as a dependency ([`with_chain_link`]) once their slots are known, and the stub in
/// the stock slot links the base only. Each part keeps the original relative order of its objects.
/// `None` when the BIN cannot be split that way: not a plain PROP, no particle system, the base
/// alone or one particle system too large, or a part that does not fit `dims` once measured.
///
/// Chain, not siblings: the game loads a BIN's dependencies with it, and a link can only be relied
/// on when the object it names is in the same BIN or in one the linking BIN depends on, directly or
/// not (as in Riot's own skins, whose resource table links particle systems of the shared skin BIN
/// they depend on, and in the map applier's split). So a particle system never goes to a part
/// before one holding a particle system that links to it: parents are placed before their children
/// (topological order of the links), each at or after the parts of its parents; the root objects
/// (which link to every particle system) stay in the base, the head of the chain.
pub(super) fn split_particle_systems(bytes: &[u8], limit: usize, dims: SlotDims) -> Option<Vec<Vec<u8>>> {
    if !bytes.starts_with(b"PROP") {
        return None;
    }
    let pb = PropBin::parse(bytes).ok()?;
    if pb.ptch_header.is_some() || !pb.patches.is_empty() {
        return None;
    }
    let cls_vfx = fnv1a_32("VfxSystemDefinitionData");
    let mut vfx: Vec<usize> = (0..pb.classes.len()).filter(|&i| pb.classes[i] == cls_vfx).collect();
    if vfx.is_empty() {
        return None;
    }
    // Objects particle systems link to (StaticMaterialDef in stock BINs), transitively: movable too,
    // so a link never points from an add-on back to the base.
    let everything: Vec<usize> = (0..pb.classes.len()).collect();
    let all_links = vfx_links(&pb, &everything);
    let mut movable: HashSet<usize> = vfx.iter().copied().collect();
    let mut todo = vfx.clone();
    while let Some(i) = todo.pop() {
        for &t in &all_links[&i] {
            if movable.insert(t) {
                todo.push(t);
            }
        }
    }
    vfx = movable.iter().copied().collect();
    vfx.sort_unstable();
    let outside = has_outside_links(&pb, &vfx);
    let part_of = |members: &[usize], deps: Vec<Vec<u8>>| PropBin {
        version: pb.version,
        dependencies: deps,
        classes: members.iter().map(|&i| pb.classes[i]).collect(),
        objects: members.iter().map(|&i| pb.objects[i].clone()).collect(),
        ..PropBin::default()
    };
    // Room for the exact-size padding of the slot and the chain link; the real fit is measured on
    // the final bytes below.
    let link = chain_link_growth();
    let limit = limit.min(dims.usz as usize).saturating_sub(4096 + link.raw as usize);
    let cost = |i: usize| pb.objects[i].len() + 4; // the object and its class hash
    let base_members: Vec<usize> = (0..pb.classes.len()).filter(|i| !movable.contains(i)).collect();
    let mut members: Vec<Vec<usize>> = vec![base_members];
    let mut sizes: Vec<usize> = vec![part_of(&members[0], pb.dependencies.clone()).to_bytes().len()];
    if sizes[0] > limit {
        return None;
    }
    let addon_header = part_of(&[], Vec::new()).to_bytes().len();

    let links = vfx_links(&pb, &vfx);
    let mut parents: HashMap<usize, Vec<usize>> = HashMap::new();
    for (&p, ts) in &links {
        ts.iter().for_each(|&t| parents.entry(t).or_default().push(p));
    }
    // First fit, never before the parts of its parents.
    let mut part_at: HashMap<usize, usize> = HashMap::new();
    for i in parents_first(&vfx, &links, cost) {
        let c = cost(i);
        let lb = parents.get(&i).map_or(0, |ps| ps.iter().filter_map(|p| part_at.get(p)).copied().max().unwrap_or(0));
        let p = match (lb..members.len()).find(|&p| sizes[p] + c <= limit) {
            Some(p) => p,
            None => {
                if addon_header + c > limit {
                    return None;
                }
                members.push(Vec::new());
                sizes.push(addon_header);
                members.len() - 1
            }
        };
        members[p].push(i);
        sizes[p] += c;
        part_at.insert(i, p);
    }
    let n = members.len();
    let out: Vec<Vec<u8>> = members
        .iter_mut()
        .enumerate()
        .map(|(p, m)| {
            m.sort_unstable();
            part_of(m, if p == 0 || (outside && p + 1 == n) { pb.dependencies.clone() } else { Vec::new() }).to_bytes()
        })
        .collect();
    let fits = |p: usize, b: &[u8]| {
        let size = if p + 1 < n { PayloadSize::measure(b).grown(link) } else { PayloadSize::measure(b) };
        fit::fit(&size, dims).is_ok()
    };
    out.iter().enumerate().all(|(p, b)| fits(p, b)).then_some(out)
}
