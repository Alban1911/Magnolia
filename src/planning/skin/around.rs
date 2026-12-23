//! Skin BINs of companions whose stock slot is too small even for a stub (Jinx's trap: 262 bytes).
//!
//! The stock BIN stays as it is. The champion's skin BIN with the same skin id links three more BINs, last
//! and in this order: the new version, the stock BIN, the new version again under another path. The game
//! then uses the objects of the new version (seen in a match). Both copies are hosted like any BIN without
//! a stock slot, and nothing is written over the companion's own.

use super::items::stock_bin;
use super::*;
use crate::formats::propbin::{path_strings, PropBin};
use crate::formats::wad::path_hash;
use crate::packing::pathsynth::RefPaths;
use crate::planning::asset::{characters_in, skin_bin_path, MAX_PROBED_SKIN_ID};
use std::collections::BTreeSet;

/// Whether the stock slot `own`, prepared as `slot_path`, can hold `stub`.
pub(super) fn takes_stub(stub: &[u8], own: &StockSlot, slot_path: &str) -> Result<(), fit::NoFit> {
    let dims = SlotDims::from(&own.entry);
    match fit::fit(&PayloadSize::measure(stub), dims) {
        Ok(_) => Ok(()),
        // The estimate is pessimistic and there is one slot: the real aligner decides.
        Err(fit::NoFit::CompressedTooLarge { .. }) if aligns(stub, dims, own.entry.path_hash, slot_path) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Load around their stock version the BINs of `bins` that must change but that neither their slot nor a
/// stub can take (see the module docs). `targets`: the files that move. A BIN this is not known to work
/// for is left as it is: planning refuses it.
pub(super) fn load_around(input: &PlanInput, bins: &mut Vec<BinJob>, targets: &HashSet<u64>) -> Result<()> {
    let mut i = 0;
    while i < bins.len() {
        let companion = if is_stuck(input, &bins[i], targets)? { companion_of(input, &bins[i]) } else { None };
        let Some((path, owner)) = companion.and_then(|(path, id)| Some((path, owner_of(input, bins, id)?))) else {
            i += 1;
            continue;
        };
        let stem = path.strip_suffix(".bin").expect("the path of a BIN");
        let (first, last) = (format!("{stem}_first.bin"), format!("{stem}_last.bin"));
        let mut pb = PropBin::parse(bins[owner].data.bytes(input.loaded))
            .with_context(|| format!("reading {}", bins[owner].label))?;
        pb.dependencies.retain(|d| path_hash(&String::from_utf8_lossy(d)) != bins[i].path_hash);
        pb.dependencies.extend([&first, &path, &last].map(|p| p.clone().into_bytes()));
        bins[owner].data = Payload::Bytes(Arc::new(pb.to_bytes()));

        let job = bins.remove(i);
        for (path, when) in [(first, "before"), (last, "after")] {
            let label = format!("{} (loaded {when} the stock one)", job.label);
            bins.push(BinJob { path_hash: path_hash(&path), own: None, label, ..job.clone() });
        }
    }
    Ok(())
}

/// Whether `job` changes something in the champion's WAD and neither fits its slot nor leaves room for a
/// stub there.
fn is_stuck(input: &PlanInput, job: &BinJob, targets: &HashSet<u64>) -> Result<bool> {
    let Some(own) = job.own.as_ref().filter(|own| own.wad_rel == input.an.champ_wad_rel) else { return Ok(false) };
    let stub = build_stub_bin(&RefPaths::StandIn.get(job.path_hash, ".bin")?);
    if takes_stub(&stub, own, &input.label(job.path_hash)).is_ok() {
        return Ok(false);
    }
    let data = job.data.bytes(input.loaded);
    let follows = |h: &u64| targets.contains(h) || input.extra_redirects.contains_key(h);
    Ok(BinRefsInfo::of(data).hashes().iter().any(follows)
        || !(input.index.readers().holds(&own.wad_rel, &own.entry, data)
            || fit::fit_slot(data, SlotDims::from(&own.entry)).is_ok()))
}

/// The path and skin id of `job` when it is the skin BIN of a companion. Only its hash may be known: the
/// characters it can be of are those its own text names (it links the BIN of its character) and the
/// companions of the mod.
fn companion_of(input: &PlanInput, job: &BinJob) -> Option<(String, u32)> {
    let mut characters: BTreeSet<String> = input.an.sub_characters.iter().map(|(c, _)| c.clone()).collect();
    path_strings(job.data.bytes(input.loaded)).for_each(|s| characters_in(s, &mut characters));
    characters.remove(&input.an.champion);
    characters
        .iter()
        .flat_map(|c| (0..=MAX_PROBED_SKIN_ID).map(move |id| (skin_bin_path(c, id), id)))
        .find(|(path, _)| path_hash(path) == job.path_hash)
}

/// Where the champion's skin BIN with skin id `id` is in `bins`; the stock one is added when it is not there.
fn owner_of(input: &PlanInput, bins: &mut Vec<BinJob>, id: u32) -> Option<usize> {
    let (index, wad_rel) = (input.index, &input.an.champ_wad_rel);
    let hash = path_hash(&skin_bin_path(&input.an.champion, id));
    let is_it = |own: &StockSlot| own.entry.path_hash == hash && own.wad_rel == *wad_rel;
    if let Some(at) = bins.iter().position(|b| b.own.as_ref().is_some_and(is_it)) {
        return Some(at);
    }
    let entry = *index.toc(wad_rel).ok()?.get(hash)?;
    bins.push(BinJob {
        data: Payload::Bytes(stock_bin(index, wad_rel, &entry)?),
        path_hash: hash,
        own: Some(StockSlot { wad_rel: wad_rel.clone(), entry }),
        stock: true,
        label: format!("{} (stock)", input.label(hash)),
    });
    Some(bins.len() - 1)
}
