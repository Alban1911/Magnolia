//! The stock BINs that must follow a file moved to another path.

use super::claim::RefSets;
use super::fonts::font_family;
use super::{owner_list, stock_contents, BinUnit, FileUnit};
use crate::files::norm_path;
use crate::formats::gamedata::list_lines;
use crate::planning::overrides::{kept_original_warning, relocation_referrers_many, PlanEnv, RelocationReferrers};
use anyhow::{bail, Result};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Add every stock BIN that references a file of `moved` (each overrides a stock file) to `bins`, so
/// that the override is seen everywhere, not only by the edited targets: those the file-override part
/// would rewrite (`overrides::relocation_referrers_many`: the BINs of the played game modes that load
/// one of the overridden copies), and those of `target_wads` and (`with_fonts`) of the WADs of the font
/// family. A BIN that loads a copy in some games only is not rewritten and, like a file that is no BIN,
/// keeps the original: said in the returned warning. One that must follow but cannot refuses the part.
pub(super) fn rehost_stock_bins(
    env: &PlanEnv,
    moved: &[&FileUnit],
    target_wads: &[String],
    with_fonts: bool,
    bins: &mut Vec<BinUnit>,
) -> Result<Option<String>> {
    let index = env.index;
    let not_stock: Vec<&str> = env.excluded_wads.iter().map(String::as_str).collect();
    let mut scan: BTreeSet<String> = target_wads.iter().cloned().collect();
    scan.extend(moved.iter().flat_map(|u| u.stock_owners.iter().map(|(rel, _)| rel.clone())));
    if with_fonts {
        scan.extend(font_family(index, &env.locale));
    }
    let scan: Vec<&str> =
        scan.iter().map(String::as_str).filter(|rel| !not_stock.iter().any(|x| x.eq_ignore_ascii_case(rel))).collect();
    let label_of: HashMap<u64, &str> = moved.iter().map(|u| (u.hash, u.label.as_str())).collect();
    let mut found = index.bins_referencing(&scan, &label_of.keys().copied().collect())?;

    // The referrers of each file, asked per stock WAD that holds it and merged.
    let query: Vec<(&str, &[u64])> = moved
        .iter()
        .flat_map(|u| u.stock_owners.iter().map(|(rel, _)| (rel.as_str(), std::slice::from_ref(&u.hash))))
        .collect();
    let mut answers = relocation_referrers_many(env, &query)?.into_iter();
    let referrers: Vec<RelocationReferrers> = moved
        .iter()
        .map(|u| RelocationReferrers::merge_owners(&answers.by_ref().take(u.stock_owners.len()).collect::<Vec<_>>()))
        .collect();
    found.extend(referrers.iter().flat_map(|r| r.rewrite.iter().cloned()));

    let mut done: HashSet<u64> = bins.iter().map(|b| b.hash).collect();
    let mut problems = Vec::new();
    for f in found {
        if !done.insert(f.bin_path_hash) {
            continue;
        }
        let why: Vec<&str> = f.matched.iter().filter_map(|h| label_of.get(h).copied()).collect();
        let what = format!("stock BIN {:016x}", f.bin_path_hash);
        for (bytes, owners) in stock_contents(index, f.bin_path_hash, &not_stock, &what)? {
            let label = format!("{what} in {} (references overridden {})", owner_list(&owners, " + "), why.join(", "));
            let refs = RefSets::of(&bytes);
            for h in f.matched.iter().filter(|h| !refs.can_follow(**h) && refs.implicit.contains(h)) {
                problems.push(format!(
                    "{label}: references override {h:016x} implicitly (resolution variant / bank sibling); it cannot be redirected"
                ));
            }
            bins.push(BinUnit { label, hash: f.bin_path_hash, owners, bytes, stock: true });
        }
    }

    // Every BIN that must follow is rewritten.
    let rewritten: HashSet<(String, u64)> =
        bins.iter().flat_map(|b| b.owners.iter().map(move |(rel, _)| (norm_path(rel), b.hash))).collect();
    let mut kept: Vec<(String, Vec<String>)> = Vec::new();
    for (u, r) in moved.iter().zip(&referrers) {
        let check = r.check(&rewritten);
        problems.extend(check.blockers.iter().map(|b| format!("{}: {b}", u.label)));
        if !check.kept_original.is_empty() {
            kept.push((u.label.clone(), check.kept_original));
        }
    }
    if !problems.is_empty() {
        bail!("relocated override(s) cannot be completed:\n{}", list_lines(&problems, 20));
    }
    Ok(kept_original_warning(&kept))
}
