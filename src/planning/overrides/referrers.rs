//! What names a file that moves: the search in the stock files, and what a BIN rewrite can follow.

use super::roles::{own_wads, referrer_role, RefRole};
use super::{label_of, unique, FileKey, PlanEnv};
use crate::files::norm_path;
use crate::formats::propbin::{extract_all_file_hashes, texture_path_variants, PropBin};
use crate::game::index::{fixed_spelling, format_label, scan_bin, StockBinRef};
use crate::planning::asset::extract_bin_references;
use anyhow::Result;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use xxhash_rust::xxh64::xxh64;

/// A unique placeholder path used to see what `rewrite_paths` would rewrite for `key`.
fn probe_path(key: u64) -> String {
    format!("magnolia/probe/{key:016x}.probe")
}

/// What a trial rewrite of a BIN does for a set of keys ([`probe_references`]).
#[derive(Debug, Default)]
pub(super) struct Probe {
    /// `key -> (string refs, FILE refs)` it rewrites (string refs counted once per distinct string).
    pub(super) refs: HashMap<u64, (usize, usize)>,
    /// Keys the BIN still names exactly after the rewrite ([`scan_bin`]): named in a form
    /// `PropBin::rewrite_paths` does not change (a string it does not match, a hash-typed
    /// value); a relocation would leave that reference on the old path.
    pub(super) left: Vec<u64>,
}

/// What `PropBin::rewrite_paths` rewrites in `bin` for each of `keys`, and what it leaves. Errors
/// if the BIN cannot be parsed or rewritten.
pub(super) fn probe_references(bin: &[u8], keys: &[u64]) -> Result<Probe> {
    let mut out = Probe::default();
    if keys.is_empty() {
        return Ok(out);
    }
    let mut pb = PropBin::parse(bin)?;
    let redirects: HashMap<u64, String> = keys.iter().map(|&k| (k, probe_path(k))).collect();
    let after: Cow<[u8]> =
        if pb.rewrite_paths(&redirects)? == 0 { Cow::Borrowed(bin) } else { Cow::Owned(pb.to_bytes()) };
    let exact = scan_bin(&after).exact;
    out.left = keys.iter().copied().filter(|k| exact.binary_search(k).is_ok()).collect();
    if matches!(after, Cow::Borrowed(_)) {
        return Ok(out);
    }
    let strs = extract_bin_references(&after);
    let mut files: HashMap<u64, usize> = HashMap::new();
    for h in extract_all_file_hashes(&after) {
        *files.entry(h).or_default() += 1;
    }
    for &k in keys {
        let hp = xxh64(probe_path(k).as_bytes(), 0);
        let s = strs.contains_key(&hp) as usize;
        let f = files.get(&hp).copied().unwrap_or(0);
        if s + f > 0 {
            out.refs.insert(k, (s, f));
        }
    }
    Ok(out)
}

/// The plaintext string a BIN uses for `key`, if it names it by string (for slot rules of files
/// whose own path is unknown).
pub(super) fn referenced_string(bin: &[u8], key: u64) -> Option<String> {
    let refs = extract_bin_references(bin);
    refs.get(&key).cloned().or_else(|| {
        refs.values().find(|s| texture_path_variants(s).iter().any(|v| xxh64(v.as_bytes(), 0) == key)).cloned()
    })
}

/// A non-BIN file that names one of `keys`, for warnings: `<wad>:<hash> (<format>, as <name>)`.
pub(super) fn fixed_short(env: &PlanEnv, c: &StockBinRef, keys: &[u64]) -> String {
    let label = label_of(&c.wad_rel, None, c.bin_path_hash);
    let data = env.index.read_entry(&c.wad_rel, &c.toc_entry).unwrap_or_default();
    let what = format_label(&data);
    match fixed_spelling(&data, keys) {
        Some(name) => format!("{label} ({what}, as {name})"),
        None => format!("{label} ({what})"),
    }
}

/// What the stock files of the played game modes that name a file do when another applier moves
/// it into a container: [`relocation_referrers_many`].
#[derive(Debug, Clone, Default)]
pub struct RelocationReferrers {
    /// Stock BINs that load the owner's copy whenever they are loaded ([`referrer_role`]): each
    /// must be rewritten to the new location, or the move is impossible.
    pub rewrite: Vec<StockBinRef>,
    /// BINs that load the owner's copy in some games only ([`RefRole::Keep`]): not rewritten, they
    /// keep showing the original (a warning), as `((lowercase Game-relative WAD, BIN path hash),
    /// label)`. A blocker only when the applier rewrites them anyway ([`RelocationReferrers::check`]).
    pub kept_bins: Vec<((String, u64), String)>,
    /// Non-BIN files (compiled Lua, mapgeo, legacy particles) that name it where the owner's copy
    /// loads ([`fixed_short`]): they cannot be rewritten, and since a relocation leaves the stock
    /// file in place they keep loading the original (a warning, not a refusal: the same outcome as
    /// a skip for that referrer). Empty when the original path exists in no installed WAD (nothing
    /// changes for them either way). [`RelocationReferrers::check`] adds the kept BINs.
    pub kept_original: Vec<String>,
}

/// THE referrer search and rule of relocations ([`plan`](super::plan) uses the same rule), for
/// appliers that move files themselves. `files`: each file's owner WAD and the keys naming it (its
/// path hash and the spellings a BIN may use). Every file of the played modes
/// ([`PlanEnv::searched`]) and the owners' own WADs is searched; [`referrer_role`] decides what each
/// referrer means for the move.
pub fn relocation_referrers_many(env: &PlanEnv, files: &[(&str, &[u64])]) -> Result<Vec<RelocationReferrers>> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let keyset: HashSet<u64> = files.iter().flat_map(|f| f.1.iter().copied()).collect();
    let mut wads: BTreeSet<String> = env.searched.iter().cloned().collect();
    for (owner, _) in files {
        wads.extend(own_wads(env, owner));
    }
    let wad_list: Vec<&str> = wads.iter().map(String::as_str).collect();
    let bins = env.index.bins_referencing(&wad_list, &keyset)?;
    let fixed = env.index.files_naming(&wad_list, &keyset)?;
    let referrers = |&(owner_rel, keys): &(&str, &[u64])| {
        let names = |c: &&StockBinRef| {
            c.exact.iter().any(|k| keys.contains(k))
                && !(keys.contains(&c.bin_path_hash) && norm_path(&c.wad_rel) == norm_path(owner_rel))
        };
        let role = |c: &StockBinRef| {
            referrer_role(env, owner_rel, keys, &c.wad_rel, &label_of(&c.wad_rel, None, c.bin_path_hash))
        };
        let mut r = RelocationReferrers::default();
        if env.installed(keys) {
            let fixed = fixed.iter().filter(names).filter(|c| role(c) != RefRole::Ignore);
            r.kept_original = unique(fixed.map(|c| fixed_short(env, c, keys)).collect());
        }
        for c in bins.iter().filter(names) {
            match role(c) {
                RefRole::Rewrite => r.rewrite.push(c.clone()),
                RefRole::Keep(why) => r.kept_bins.push(((norm_path(&c.wad_rel), c.bin_path_hash), why)),
                RefRole::Ignore => {}
            }
        }
        r.kept_bins = unique(r.kept_bins);
        r
    };
    Ok(files.iter().map(referrers).collect())
}

impl RelocationReferrers {
    /// The final gate for a move whose applier rewrites the BINs in `rewritten` (`(lowercase
    /// Game-relative WAD, BIN path hash)`): every BIN that must follow and is not in `rewritten`
    /// blocks it; non-BIN referrers never do, they are passed on for the warning.
    pub fn check(&self, rewritten: &HashSet<(String, u64)>) -> RelocationCheck {
        let mut blockers: Vec<String> = Vec::new();
        let mut kept_original = self.kept_original.clone();
        for (bin, label) in &self.kept_bins {
            if rewritten.contains(bin) {
                blockers
                    .push(format!("{label}, but it is rewritten for other moved files and would follow this one too"));
            } else {
                kept_original.push(label.clone());
            }
        }
        for c in &self.rewrite {
            if !rewritten.contains(&(norm_path(&c.wad_rel), c.bin_path_hash)) {
                blockers.push(format!(
                    "{} names it and loads this copy, but is not rewritten",
                    label_of(&c.wad_rel, None, c.bin_path_hash)
                ));
            }
        }
        RelocationCheck { blockers: unique(blockers), kept_original }
    }

    /// The referrers of one file the applier overrides in EVERY stock WAD that ships it (one
    /// [`RelocationReferrers`] per owner WAD): a BIN that loads one of those copies is rewritten
    /// (it then loads the override wherever it loaded any copy); a BIN some owner's rule keeps on
    /// the stock copy stays there only when no owner's rule rewrites it.
    pub fn merge_owners(per_owner: &[RelocationReferrers]) -> RelocationReferrers {
        let mut seen: HashSet<FileKey> = HashSet::new();
        let rewrite = per_owner
            .iter()
            .flat_map(|r| &r.rewrite)
            .filter(|c| seen.insert((norm_path(&c.wad_rel), c.bin_path_hash)))
            .cloned()
            .collect();
        let kept_bins = per_owner.iter().flat_map(|r| &r.kept_bins).filter(|k| !seen.contains(&k.0)).cloned();
        let kept_original = per_owner.iter().flat_map(|r| &r.kept_original).cloned();
        RelocationReferrers {
            rewrite,
            kept_bins: unique(kept_bins.collect()),
            kept_original: unique(kept_original.collect()),
        }
    }
}

/// What [`RelocationReferrers::check`] found.
#[derive(Debug, Clone, Default)]
pub struct RelocationCheck {
    /// Why the move would not be followed by every BIN that loads the owner's copy (empty: the
    /// move is possible, provided the rewrites of the BINs in `rewritten` succeed).
    pub blockers: Vec<String>,
    /// Non-BIN files that keep loading the original ([`RelocationReferrers::kept_original`]): a
    /// warning ([`kept_original_warning`](super::kept_original_warning)).
    pub kept_original: Vec<String>,
}
