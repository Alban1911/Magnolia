//! Remapping a skin's missing dependencies onto the stock files that replace them.

use crate::formats::mod_reader::LoadedMod;
use crate::formats::wad;
use crate::game::index::GameIndex;
use crate::planning::asset::SkinAnalysis;
use std::collections::{HashMap, HashSet};

/// Shape of a BIN dependency path, for matching a stale dependency with the current one:
/// lowercase, digit runs replaced by `#`, split into tokens at `/`, `_` and `.`, and immediately
/// repeated token groups (up to 4 tokens) collapsed. So a "multi skins" BIN named after the skins
/// that share it keeps its shape when Riot adds skins: `x_multi_skins_root_skins_skin0_skins_skin1`
/// and `x_multi_skins_root_skins_skin0_skins_skin1_skins_skin36` both become
/// `x multi skins root skins skin#`.
pub(super) fn dependency_shape(path: &str) -> Vec<String> {
    let low = path.replace('\\', "/").to_ascii_lowercase();
    let mut norm = String::with_capacity(low.len());
    let mut in_digits = false;
    for ch in low.chars() {
        if ch.is_ascii_digit() {
            if !in_digits {
                norm.push('#');
            }
            in_digits = true;
        } else {
            in_digits = false;
            norm.push(ch);
        }
    }
    let mut toks: Vec<String> = norm.split(['/', '_', '.']).filter(|t| !t.is_empty()).map(str::to_string).collect();
    loop {
        let mut changed = false;
        for n in 1..=4 {
            let mut i = 0;
            while i + 2 * n <= toks.len() {
                if toks[i..i + n] == toks[i + n..i + 2 * n] {
                    toks.drain(i + n..i + 2 * n);
                    changed = true;
                } else {
                    i += 1;
                }
            }
        }
        if !changed {
            break;
        }
    }
    toks
}

/// The one candidate with the same [`dependency_shape`] as `missing`, or the number of
/// candidates that have it (0 or several).
pub(super) fn match_dependency<'c>(missing: &str, candidates: &'c [String]) -> std::result::Result<&'c String, usize> {
    let shape = dependency_shape(missing);
    let hits: Vec<&String> = candidates.iter().filter(|c| dependency_shape(c) == shape).collect();
    if hits.len() == 1 {
        Ok(hits[0])
    } else {
        Err(hits.len())
    }
}

/// Dependencies (links) of the claimed mod BINs that exist neither in the mod nor anywhere in the
/// install (patch drift, e.g. a "multi skins" BIN renamed when Riot adds skins). One whose shape
/// matches exactly one dependency of the stock skin BINs (`SkinAnalysis::stock_skin_deps`) is
/// redirected there; any other is reported. Returns (redirects, warnings). `excluded`:
/// WADs whose content is not stock (mounted containers), which never count as "the install has it".
pub(super) fn remap_missing_dependencies(
    an: &SkinAnalysis,
    loaded: &LoadedMod,
    index: &GameIndex,
    excluded: &[&str],
) -> (HashMap<u64, String>, Vec<String>) {
    let mod_hashes: HashSet<u64> = loaded.entries.iter().map(|e| e.path_hash).collect();
    let installed = |h: u64| !index.owners_of_excluding(h, excluded).is_empty();
    let candidates: Vec<String> = an.stock_skin_deps.iter().filter(|d| installed(wad::path_hash(d))).cloned().collect();
    let mut redirects = HashMap::new();
    let mut warnings = Vec::new();
    let mut seen: HashSet<u64> = HashSet::new();
    for f in an.files.iter().filter(|f| f.is_bin) {
        let Some(info) = an.bin_refs.get(&f.entry) else { continue };
        for dep in &info.deps {
            let h = wad::path_hash(dep);
            if !seen.insert(h) || mod_hashes.contains(&h) || installed(h) {
                continue;
            }
            match match_dependency(dep, &candidates) {
                Ok(c) => {
                    eprintln!("[DEP  ] {}: stale dependency {dep}\n        -> {c}", an.name_of(f.path_hash));
                    redirects.insert(h, c.clone());
                }
                Err(k) => warnings.push(format!(
                    "{} skin{}: {} links {dep}, which does not exist in this game version ({})",
                    an.champion,
                    an.skin_id,
                    an.name_of(f.path_hash),
                    if k == 0 {
                        "no current skin dependency has the same shape".to_string()
                    } else {
                        format!("{k} current skin dependencies have the same shape")
                    }
                )),
            }
        }
    }
    (redirects, warnings)
}
