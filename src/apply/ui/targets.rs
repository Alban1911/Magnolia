//! The BINs a mod's `game_data.yaml` edits, and the mod files that go with them.

use super::claim::{claim, Claim};
use super::harvest::{harvest_schema, Harvest};
use super::{owner_list, stock_contents, stock_owners, BinUnit, Owner, UiEnv};
use crate::apply::{group_edits_by_target, TargetEdits};
use crate::catalog::Catalog;
use crate::formats::gamedata::{apply_module_edits_with_refs, list_lines, GameDataModule};
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::is_prop_like;
use crate::game::index::GameIndex;
use crate::packing::pack::detect_mounted_containers;
use anyhow::{bail, Result};
use rayon::prelude::*;
use serde_yaml::Value as YVal;
use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

/// The edited targets of a mod and the files they reference.
pub(super) struct Edited<'a> {
    /// The WADs that hold a mounted container now.
    pub(super) mounted: Vec<String>,
    /// WADs whose content is not stock now: those, and the mounts of other mods.
    pub(super) not_stock: Vec<String>,
    /// The edited target BINs.
    pub(super) bins: Vec<BinUnit>,
    /// Game-relative WADs holding a target.
    pub(super) target_wads: Vec<String>,
    pub(super) claim: Claim<'a>,
    pub(super) warnings: Vec<String>,
    pub(super) summary: Vec<String>,
}

/// The files of a mod its UI part takes (indices into `loaded.entries`, sorted): its own versions of the edited
/// targets, and those they reference, directly or through its own BINs. `classify::split_mod` hands the part exactly
/// these. `other_mounts`: the mounts other active mods replace.
pub(crate) fn ui_claim(
    loaded: &LoadedMod,
    modules: &[GameDataModule],
    locale: &str,
    catalog: &Catalog,
    index: &GameIndex,
    other_mounts: &[String],
) -> Result<Vec<usize>> {
    let claimed = edit_targets(loaded, modules, &UiEnv { locale, catalog, index, other_mounts })?.claim.hashes;
    Ok((0..loaded.entries.len()).filter(|&i| claimed.contains(&loaded.entries[i].path_hash)).collect())
}

/// A target BIN as the install holds it.
struct Target {
    path: String,
    hash: u64,
    edits: Vec<YVal>,
    contents: Vec<(Vec<u8>, Vec<Owner>)>,
}

/// Edit the targets of `modules` and claim the mod files they reference. Read-only.
pub(super) fn edit_targets<'a>(loaded: &'a LoadedMod, modules: &[GameDataModule], env: &UiEnv) -> Result<Edited<'a>> {
    let t0 = Instant::now();
    let index = env.index;
    let mut warnings: Vec<String> = Vec::new();
    let mut summary: Vec<String> = Vec::new();
    let mounted: Vec<String> = detect_mounted_containers(index, env.catalog).into_iter().map(|(rel, _)| rel).collect();
    if !mounted.is_empty() {
        summary
            .push(format!("WADs currently holding a mounted container (not stock, excluded): {}", mounted.join(", ")));
    }
    let not_stock: Vec<String> = mounted.iter().chain(env.other_mounts).cloned().collect();
    let targets = locate_targets(loaded, modules, index, &not_stock)?;

    let owners = targets.iter().flat_map(|t| &t.contents).flat_map(|(_, owners)| owners);
    let target_wads: Vec<String> = owners.map(|(rel, _)| rel.clone()).collect::<BTreeSet<_>>().into_iter().collect();
    let needs_refs = |t: &Target| t.edits.iter().any(uses_ref) || t.contents.iter().any(|c| c.0.starts_with(b"PTCH"));
    let harvest = harvest_schema(index, &target_wads, targets.iter().any(needs_refs))?;
    summary.push(format!(
        "class schema from {} BINs of {} ({} ref objects) in {:.2}s",
        harvest.bins,
        target_wads.join(", "),
        harvest.refs.as_ref().map_or(0, |m| m.len()),
        t0.elapsed().as_secs_f64()
    ));
    let bins = apply_edits(&targets, &harvest, &mut warnings, &mut summary)?;
    let claim = claim(loaded, &bins)?;
    Ok(Edited { mounted, not_stock, bins, target_wads, claim, warnings, summary })
}

/// Find every target BIN of `modules` in the installed WADs, but those of `not_stock`. A file of the mod
/// takes the place of what they hold: the edits apply on top of it.
fn locate_targets(
    loaded: &LoadedMod,
    modules: &[GameDataModule],
    index: &GameIndex,
    not_stock: &[String],
) -> Result<Vec<Target>> {
    let not_stock: Vec<&str> = not_stock.iter().map(String::as_str).collect();
    let shipped: HashMap<u64, &[u8]> = loaded.entries.iter().map(|e| (e.path_hash, e.data.as_slice())).collect();
    let mut targets: Vec<Target> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    for TargetEdits { hash, target: path, edits } in group_edits_by_target(modules.to_vec()) {
        let mut contents = match shipped.get(&hash) {
            Some(own) => vec![(own.to_vec(), stock_owners(index, hash, &not_stock))],
            None => stock_contents(index, hash, &not_stock, &format!("target {path}"))?,
        };
        contents.retain(|(_, owners)| !owners.is_empty());
        if contents.is_empty() {
            missing.push(format!("{path} ({hash:016x})"));
            continue;
        }
        contents.retain(|(data, owners)| {
            let ok = is_prop_like(data);
            if !ok {
                problems.extend(owners.iter().map(|(rel, _)| format!("{path} in {rel} is not a PROP/PTCH BIN")));
            }
            ok
        });
        targets.push(Target { path, hash, edits, contents });
    }
    if !missing.is_empty() {
        bail!(
            "game_data target(s) found in no installed WAD (WADs holding a mounted container excluded):\n{}",
            list_lines(&missing, 20)
        );
    }
    if !problems.is_empty() {
        bail!("game_data target(s) cannot be patched:\n{}", list_lines(&problems, 20));
    }
    Ok(targets)
}

/// Whether an edit names an object of another BIN (`ref:`).
fn uses_ref(edit: &YVal) -> bool {
    match edit {
        YVal::Mapping(m) => m.iter().any(|(k, v)| k.as_str() == Some("ref") || uses_ref(v)),
        YVal::Sequence(s) => s.iter().any(uses_ref),
        YVal::Tagged(t) => uses_ref(&t.value),
        _ => false,
    }
}

/// Every content of every target, edited. Fails unless every edit applies.
fn apply_edits(
    targets: &[Target],
    harvest: &Harvest,
    warnings: &mut Vec<String>,
    summary: &mut Vec<String>,
) -> Result<Vec<BinUnit>> {
    let jobs: Vec<(&Target, &(Vec<u8>, Vec<Owner>))> =
        targets.iter().flat_map(|t| t.contents.iter().map(move |c| (t, c))).collect();
    let results: Vec<_> = jobs
        .par_iter()
        .map(|(t, (src, _))| apply_module_edits_with_refs(src, &t.edits, &harvest.schema, harvest.refs.as_ref()))
        .collect();
    let mut bins: Vec<BinUnit> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for ((t, (src, owners)), res) in jobs.into_iter().zip(results) {
        let (bytes, rep) = match res {
            Ok(r) => r,
            Err(e) => {
                failures.push(format!("{}: {e:#}", t.path));
                continue;
            }
        };
        failures.extend(rep.skipped_details.iter().map(|d| format!("{}: {d}", t.path)));
        if rep.properties == 0 && rep.objects == 0 && rep.links == 0 && rep.is_complete() {
            warnings.push(format!("game_data module(s) for {} contain no edit; target left unchanged", t.path));
            continue;
        }
        summary.push(format!(
            "patched {} in {} ({} properties, {} objects, {} links; {} -> {} B)",
            t.path,
            owner_list(owners, " + "),
            rep.properties,
            rep.objects,
            rep.links,
            src.len(),
            bytes.len()
        ));
        bins.push(BinUnit { label: t.path.clone(), hash: t.hash, owners: owners.clone(), bytes, stock: false });
    }
    if !failures.is_empty() {
        bail!(
            "game_data.yaml cannot be applied completely; {} edit(s) failed:\n{}",
            failures.len(),
            list_lines(&failures, 20)
        );
    }
    Ok(bins)
}
