//! The stock file each mod file goes over.

use super::super::referrers::fixed_short;
use super::super::resolve::{now_in, resolve, Resolved};
use super::super::warnings::named_only_by;
use super::super::{label_of, shown, unique, wad_file_name, FileKey, PlanEnv};
use super::Planner;
use crate::files::norm_path;
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// A file of a WAD this patch does not have.
struct Missing {
    label: String,
    reason: String,
    keys: Vec<u64>,
}

/// What names each of some keys in the stock files.
#[derive(Default)]
struct StockNames {
    /// One BIN per key (derived names included).
    bins: HashMap<u64, String>,
    /// Every non-BIN file naming it exactly.
    fixed: HashMap<u64, Vec<String>>,
}

fn stock_naming(env: &PlanEnv, keys: &HashSet<u64>) -> Result<StockNames> {
    let wads: Vec<&str> = env.searched.iter().map(String::as_str).collect();
    let mut out = StockNames::default();
    for c in env.index.bins_referencing(&wads, keys)? {
        for h in c.matched {
            out.bins.entry(h).or_insert_with(|| label_of(&c.wad_rel, None, c.bin_path_hash));
        }
    }
    for c in env.index.files_naming(&wads, keys)? {
        for &h in &c.exact {
            out.fixed.entry(h).or_default().push(fixed_short(env, &c, &[h]));
        }
    }
    Ok(out)
}

impl Planner<'_, '_> {
    /// Resolve every input, in their order. Files resolved from another locale's WAD are kept only
    /// when no exact-locale file targets the same entry.
    pub(super) fn resolve_inputs(&mut self) -> Result<Vec<(usize, Resolved)>> {
        let mut resolved: Vec<(usize, Resolved)> = Vec::new();
        let mut missing: Vec<Missing> = Vec::new();
        // Files of missing WADs whose path other installed WADs have: (input, where it goes).
        let mut elsewhere: Vec<(usize, Vec<Resolved>)> = Vec::new();
        for (i, inp) in self.inputs.iter().enumerate() {
            let err = match resolve(inp, self.env) {
                Ok(r) => {
                    resolved.push((i, r));
                    continue;
                }
                Err(err) => err,
            };
            let name = inp.path.map(str::to_string).unwrap_or_else(|| format!("{:016x}", inp.path_hash));
            let label = format!("{}:{name}", inp.wad.to_ascii_lowercase());
            if !err.wad_missing {
                self.plan.refuse(label, err.reason);
                continue;
            }
            let at = now_in(inp, self.env);
            if at.is_empty() {
                missing.push(Missing { label, reason: err.reason, keys: self.env.keys(inp.path_hash, inp.path) });
            } else {
                elsewhere.push((i, at));
            }
        }
        self.settle_missing(missing)?;
        self.move_to_present_wads(elsewhere, &mut resolved);
        let (mut resolved, mapped): (Vec<_>, Vec<_>) = resolved.into_iter().partition(|(_, r)| r.mapped_from.is_none());
        let mapped = self.keep_one_language(mapped);
        self.add_mapped(mapped, &mut resolved);
        // Apply base <-> locale twin-WAD fallbacks where no other input targets the twin entry
        // directly (e.g. voice-over files a mod packed into `<champ>.wad.client`).
        let taken: HashSet<FileKey> = resolved.iter().map(|(_, r)| key(r)).collect();
        for (_, r) in &mut resolved {
            if r.stock.is_none() {
                if let Some(t) = r.twin.take() {
                    if !taken.contains(&(norm_path(&t.wad_rel), t.path_hash)) {
                        r.wad_rel = t.wad_rel;
                        r.path_hash = t.path_hash;
                        r.path = t.path;
                        r.stock = Some(t.stock);
                    }
                }
            }
        }
        resolved.sort_by_key(|(i, _)| *i);
        self.mod_files = resolved.iter().map(|(i, r)| (key(r), *i)).collect();
        Ok(resolved)
    }

    /// A WAD this patch does not have: the file has no stock slot. Left out when nothing names it
    /// (the mod's BINs, or any file of the played modes); refused when something does.
    fn settle_missing(&mut self, missing: Vec<Missing>) -> Result<()> {
        if missing.is_empty() {
            return Ok(());
        }
        let mod_refs: HashSet<u64> =
            self.bin_names.values().flatten().chain(&self.env.external_refs).copied().collect();
        let stock = stock_naming(self.env, &missing.iter().flat_map(|m| m.keys.iter().copied()).collect())?;
        for Missing { label, reason, keys } in missing {
            if let Some(bin) = keys.iter().find_map(|k| stock.bins.get(k)) {
                self.plan.refuse(label, format!("{reason}; {bin} names it"));
                continue;
            }
            let fixed = unique(keys.iter().filter_map(|k| stock.fixed.get(k)).flatten().cloned().collect());
            let reason = if fixed.is_empty() { reason } else { format!("{reason}; {}", named_only_by(&fixed)) };
            if keys.iter().any(|k| mod_refs.contains(k)) {
                self.plan.refuse(label, reason);
            } else {
                self.skip(label, reason, &keys);
            }
        }
        Ok(())
    }

    /// Leave out a file no BIN names, which cannot be written in its own slot because of `why`.
    pub(super) fn skip(&mut self, label: String, why: String, keys: &[u64]) {
        if self.env.installed(keys) {
            self.plan.unreferenced.push((label, why));
        } else {
            self.plan.inert.push(label);
        }
    }

    /// Files of missing WADs go where their path is now. A file the mod made for that WAD itself wins.
    fn move_to_present_wads(&mut self, elsewhere: Vec<(usize, Vec<Resolved>)>, resolved: &mut Vec<(usize, Resolved)>) {
        let direct: HashSet<FileKey> = resolved.iter().map(|(_, r)| key(r)).collect();
        // Per missing WAD: how many of its files go elsewhere, and to which WADs.
        let mut gone: BTreeMap<String, (usize, BTreeSet<String>)> = BTreeMap::new();
        for (i, mut at) in elsewhere {
            at.retain(|r| !direct.contains(&key(r)));
            if at.is_empty() {
                continue;
            }
            let (n, to) = gone.entry(self.inputs[i].wad.to_ascii_lowercase()).or_default();
            *n += 1;
            to.extend(at.iter().map(|r| wad_file_name(&r.wad_rel)));
            resolved.extend(at.into_iter().map(|r| (i, r)));
        }
        for (wad, (n, to)) in gone {
            let to: Vec<String> = to.into_iter().collect();
            self.plan.warnings.push(format!(
                "{n} file(s) made for {wad}, which this version of the game does not have, go over the same files in {}",
                shown(&to, 5, ", ")
            ));
        }
    }

    /// Several foreign locales for one WAD: one language, the most complete (as for a skin's
    /// voice-over), never a mix.
    fn keep_one_language(&mut self, mut mapped: Vec<(usize, Resolved)>) -> Vec<(usize, Resolved)> {
        let from = |r: &Resolved| r.mapped_from.clone().unwrap_or_default();
        let mut langs: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        for (_, r) in &mapped {
            *langs.entry(norm_path(&r.wad_rel)).or_default().entry(from(r)).or_default() += 1;
        }
        let used: HashMap<String, String> = langs
            .into_iter()
            .filter_map(|(w, l)| l.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0))).map(|(l, _)| (w, l)))
            .collect();
        let before = mapped.len();
        let mut left: BTreeSet<String> = BTreeSet::new();
        mapped.retain(|(_, r)| {
            let keep = used[&norm_path(&r.wad_rel)] == from(r);
            if !keep {
                left.insert(from(r));
            }
            keep
        });
        if !left.is_empty() {
            self.plan.warnings.push(format!(
                "{} file(s) for other client languages ({}) not installed: one language is used for a {} client",
                before - mapped.len(),
                left.into_iter().collect::<Vec<_>>().join(", "),
                self.env.locale
            ));
        }
        mapped
    }

    /// Files for another locale, where the mod has none for the client's.
    fn add_mapped(&mut self, mapped: Vec<(usize, Resolved)>, resolved: &mut Vec<(usize, Resolved)>) {
        let exact: HashSet<FileKey> = resolved.iter().map(|(_, r)| key(r)).collect();
        let mut count: BTreeMap<String, usize> = BTreeMap::new();
        for (i, r) in mapped {
            if !exact.contains(&key(&r)) {
                *count.entry(r.mapped_from.clone().unwrap_or_default()).or_default() += 1;
                resolved.push((i, r));
            }
        }
        let client = &self.env.locale;
        for (from, n) in count {
            self.plan.warnings.push(format!(
                "{n} file(s) made for locale {from} are installed into the {client} client's files (the mod has no {client} version of them)"
            ));
        }
    }
}

fn key(r: &Resolved) -> FileKey {
    (norm_path(&r.wad_rel), r.path_hash)
}
