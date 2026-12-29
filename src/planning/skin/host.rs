//! Finding container slots for the BINs that do not fit their stock slot.

use super::split::{chain_link_growth, split_particle_systems};
use super::*;

/// The BINs hosted with a stub in their stock slot, once placed.
#[derive(Default)]
pub(super) struct Hosted {
    /// Where each BIN is: one slot, or those of a base and its add-ons, base first.
    pub(super) groups: Vec<Vec<Placed>>,
    pub(super) notes: Vec<String>,
    pub(super) splits: Vec<BinSplit>,
}

/// Place the BINs hosted in containers (with a stub in their stock slot). A BIN that no free slot can
/// take is split ([`split_particle_systems`]) for the largest type-3 slot still free once the others are
/// placed, then for smaller slots while its parts do not all fit; one the view records a split for is
/// split that way. Refused for size when no split fits.
pub(super) fn host_bins(loaded: &LoadedMod, fill: &mut Fill, bins: &[Item]) -> Result<Hosted> {
    let recorded: HashMap<u64, BinSplit> = fill.view.splits.iter().map(|s| (s.key, *s)).collect();
    let how: HashMap<usize, BinSplit> =
        bins.iter().enumerate().filter_map(|(i, it)| recorded.get(&it.key).map(|s| (i, *s))).collect();
    if !how.is_empty() {
        if let Some(h) = place_split(loaded, fill, bins, &how) {
            return Ok(h);
        }
    }
    let mut trial = fill.clone();
    let (_, unf) = trial.place(bins, &|it, dims| it.fits(loaded, dims));
    if unf.is_empty() {
        return Ok(place_split(loaded, fill, bins, &HashMap::new()).expect("the same placement"));
    }
    // Tighter estimates for those left out (the solver has tried those it says to split).
    let hopeless = unf.iter().any(|(i, _)| fill.view.to_split.contains(&bins[*i].key));
    for level in [fit::TIGHT_LEVEL, fit::MAX_LEVEL].into_iter().filter(|_| !hopeless) {
        let mut tight = bins.to_vec();
        tight.par_iter_mut().enumerate().for_each(|(i, it)| {
            if unf.iter().any(|(u, _)| *u == i) && it.size.level < level {
                it.size = PayloadSize::measure_at(it.payload.bytes(loaded), level);
            }
        });
        if let Some(h) = place_split(loaded, fill, &tight, &HashMap::new()) {
            return Ok(h);
        }
    }
    // Each part is sized for the free slot holding the most of this BIN (its compression
    // ratio decides whether a slot's decoded or compressed size binds), with a margin for
    // parts compressing worse than the whole; then smaller while the parts do not all fit.
    let mut shrink = 0.85f64;
    for _ in 0..4 {
        let how: Option<HashMap<usize, BinSplit>> = unf
            .iter()
            .map(|(i, _)| {
                let it = &bins[*i];
                let ratio = it.size.exact.zstd_len as f64 / it.size.exact.raw_len.max(1) as f64;
                let (dims, cap) = trial.largest_free_t3(ratio)?;
                Some((*i, BinSplit { key: it.key, limit: (cap as f64 * shrink) as u64, usz: dims.usz, csz: dims.csz }))
            })
            .collect();
        let Some(how) = how else { break };
        if let Some(h) = place_split(loaded, fill, bins, &how) {
            return Ok(h);
        }
        shrink *= 2.0 / 3.0;
    }
    Err(no_room(unf.into_iter().map(|(i, r)| (bins[i].label.clone(), r)).collect()))
}

/// Place `bins` with those of `how` split. `None`, and `fill` as it was, when some part has no slot or a
/// BIN cannot be split that small.
fn place_split(loaded: &LoadedMod, fill: &mut Fill, bins: &[Item], how: &HashMap<usize, BinSplit>) -> Option<Hosted> {
    let mut out = Hosted::default();
    let mut units: Vec<Item> = Vec::new();
    let mut sizes: Vec<usize> = Vec::with_capacity(bins.len());
    for (i, it) in bins.iter().enumerate() {
        let Some(split) = how.get(&i) else {
            sizes.push(1);
            units.push(it.clone());
            continue;
        };
        let dims = SlotDims { typ: 3, usz: split.usz, csz: split.csz };
        let parts = split_particle_systems(it.payload.bytes(loaded), split.limit as usize, dims)?;
        let n = parts.len();
        for (pi, part) in parts.into_iter().enumerate() {
            // Every part but the last gets the chain link to the next one after placement.
            let size = PayloadSize::measure(&part);
            let size = if pi + 1 < n { size.grown(chain_link_growth()) } else { size };
            let (label, refs) = match pi {
                0 => (format!("{} (base)", it.label), it.refs_rewritten),
                _ => (format!("{} (add-on {pi}/{})", it.label, n - 1), 0),
            };
            let payload = Payload::Bytes(Arc::new(part));
            let unit = Item::bin(part_key(it.key, pi), it.path_hash, payload, size, label, refs);
            // The stub leads to the first part.
            units.push(Item { short_link: it.short_link && pi == 0, ..unit });
        }
        out.notes.push(format!("{} was too large for any free container slot: split into {n} linked BINs (particle systems moved to add-ons)", it.label));
        out.splits.push(*split);
        sizes.push(n);
    }
    let mut trial = fill.clone();
    // The link a part gets later is not in its bytes yet: its estimate decides.
    let whole: HashSet<u64> =
        bins.iter().enumerate().filter(|(i, _)| !how.contains_key(i)).map(|(_, it)| it.key).collect();
    let (at, left) = trial.place(&units, &|it, dims| whole.contains(&it.key) && it.fits(loaded, dims));
    if !left.is_empty() {
        return None;
    }
    let mut at = at.into_iter().map(|p| p.expect("placed"));
    out.groups = sizes.into_iter().map(|n| at.by_ref().take(n).collect()).collect();
    *fill = trial;
    Some(out)
}
