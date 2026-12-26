//! What a skin plan is checked for before anything is built: bank IDs, shared chunks and the paths its
//! BINs name.

use crate::apply::state::view_tocs;
use crate::files::norm_path;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{is_prop_like, BankTarget};
use crate::game::index::GameIndex;
use crate::game::livecheck::LiveEnv;
use crate::game::selfcheck::FinalSet;
use crate::planning::asset::{FileOrigin, SkinAnalysis};
use crate::planning::overrides::{
    bank_id, bank_id_blockers, bank_id_map, shared_chunks, ChunkWrite, PlanEnv, SharedChunks,
};
use crate::planning::skin::{Payload, SkinPlan, WriteKind};
use crate::planning::stack_solver::view::PoolView;
use anyhow::{anyhow, bail, Result};
use std::collections::{HashMap, HashSet};

/// Bank-ID changes of the banks `plan` relocates (`overrides::bank_id_map`; the mod's banks are
/// remapped when written). Refused (`UNHANDLED:`) when a stock bank the mod does not replace loads
/// one of them by its old ID (`overrides::bank_id_blockers`: every WAD of the played game modes):
/// it cannot be rewritten to follow.
pub(super) fn skin_bank_ids(
    plan: &SkinPlan,
    an: &SkinAnalysis,
    loaded: &LoadedMod,
    live: &LiveEnv,
) -> Result<HashMap<u32, BankTarget>> {
    let map = bank_id_map(plan.fills.iter().map(|f| (f.payload.bytes(loaded), f.ref_path.as_str())));
    if map.is_empty() {
        return Ok(map);
    }
    // The moved banks whose ID changes: their owner WAD (the stock slot they replace, else the
    // WAD of their origin) and the hashes BINs name them by.
    let mut moved: Vec<(&str, Vec<u64>, u32)> = Vec::new();
    for f in &plan.fills {
        let Some(old) = bank_id(f.payload.bytes(loaded)).filter(|id| map.contains_key(id)) else { continue };
        if let Some((wad_rel, path_hash)) = &f.stock_key {
            moved.push((wad_rel.as_str(), vec![*path_hash], old));
            continue;
        }
        let file = match f.payload {
            Payload::Mod(e) => an.files.iter().find(|x| x.entry == e),
            _ => None,
        };
        let owner = match file.map(|x| (&x.own_slot, x.origin)) {
            Some((Some(slot), _)) => &slot.wad_rel,
            Some((None, FileOrigin::LocaleWad)) => an.locale_wad_rel.as_ref().unwrap_or(&an.champ_wad_rel),
            _ => &an.champ_wad_rel,
        };
        let keys = file
            .map_or(Vec::new(), |x| std::iter::once(x.path_hash).chain(x.localized_refs.iter().map(|r| r.0)).collect());
        moved.push((owner, keys, old));
    }
    let mut overridden: HashSet<(String, u64)> = an
        .files
        .iter()
        .filter_map(|f| f.own_slot.as_ref().map(|s| (norm_path(&s.wad_rel), s.entry.path_hash)))
        .collect();
    for f in &plan.fills {
        if let Some((w, h)) = &f.stock_key {
            overridden.insert((norm_path(w), *h));
        }
    }
    for w in &plan.stock_writes {
        overridden.insert((norm_path(&w.wad_rel), w.entry.path_hash));
    }
    let env = PlanEnv::new(live.index, &live.locale, live.not_stock.clone());
    let query: Vec<(&str, &[u64], u32)> = moved.iter().map(|(o, k, id)| (*o, k.as_slice(), *id)).collect();
    let refs = bank_id_blockers(&env, &query, &overridden)?;
    if let Some((_, why)) = refs.first() {
        bail!("UNHANDLED: the {} skin cannot be placed: {why} ({} such reference(s))", an.champion, refs.len());
    }
    Ok(map)
}

/// The rule for chunks several paths share (`overrides::shared_chunks`) on the stock writes of `plan`:
/// the mod's files are the claimed files with a stock slot; a write carries mod content when it is an
/// in-place mod file or targets a slot the mod overrides (its BIN, or the stub of its hosted BIN).
pub(super) fn skin_chunks(
    plan: &SkinPlan,
    an: &SkinAnalysis,
    loaded: &LoadedMod,
    index: &GameIndex,
) -> Result<SharedChunks> {
    let mut mod_files: HashMap<(String, u64), &[u8]> = an
        .files
        .iter()
        .filter_map(|f| {
            let s = f.own_slot.as_ref()?;
            Some(((norm_path(&s.wad_rel), s.entry.path_hash), loaded.entries[f.entry].data.as_slice()))
        })
        .collect();
    let mod_by_hash: HashMap<u64, &[u8]> = mod_files.iter().map(|(&(_, h), &b)| (h, b)).collect();
    for w in &plan.stock_writes {
        if let Some(&b) = mod_by_hash.get(&w.entry.path_hash) {
            mod_files.entry((norm_path(&w.wad_rel), w.entry.path_hash)).or_insert(b);
        }
    }
    let writes: Vec<ChunkWrite> = plan
        .stock_writes
        .iter()
        .map(|w| ChunkWrite {
            wad_rel: &w.wad_rel,
            entry: w.entry,
            content: w.payload.bytes(loaded),
            from_mod: w.kind == WriteKind::InPlace
                || mod_files.contains_key(&(norm_path(&w.wad_rel), w.entry.path_hash)),
            label: &w.label,
        })
        .collect();
    shared_chunks(index, &writes, &mod_files)?.map_err(|e| anyhow!("UNHANDLED: {e}"))
}

/// The check of a skin plan before it is built (`selfcheck`): every BIN it writes (container slots and
/// stock writes: the skin BIN, rewritten stock BINs, stubs) names only paths that resolve once
/// applied, with the content their extension promises; none still names a mod file the plan
/// moved into a container.
pub(super) fn skin_self_check(plan: &SkinPlan, loaded: &LoadedMod, index: &GameIndex, view: &PoolView) -> Result<()> {
    let tocs = view_tocs(index, view)?;
    let mut written: HashMap<u64, &[u8]> = HashMap::new();
    let mut bins: Vec<(String, &[u8])> = Vec::new();
    for f in &plan.fills {
        let data = f.payload.bytes(loaded);
        written.insert(f.slot_hash, data);
        if is_prop_like(data) {
            bins.push((format!("{} (container slot {})", f.label, f.ref_path), data));
        }
    }
    for w in &plan.stock_writes {
        let data = w.payload.bytes(loaded);
        for h in index.chunk_aliases(&w.wad_rel, &w.entry)? {
            written.insert(h, data);
        }
        if is_prop_like(data) {
            bins.push((w.label.clone(), data));
        }
    }
    let set = FinalSet {
        index,
        replaced: view.replaced(),
        containers: tocs.iter().map(|t| t.as_ref()).collect(),
        written,
        moved: plan.moved.clone(),
        synthesized: plan.fills.iter().map(|f| f.slot_hash).collect(),
    };
    set.check(&bins)
}
