//! Wwise banks that move: a bank stored under a synthesized path takes the ID of that name, and
//! what loads it by ID must follow.

use super::roles::{bank_search_wads, referrer_role_in, RefRole};
use super::{label_of, unique, FileKey, PlanEnv};
use crate::files::norm_path;
use crate::formats::propbin::{retarget_bnk_refs, BankTarget};
use crate::game::index::StockBinRef;
use anyhow::Result;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Wwise bank ID (`BKHD` `dwSoundBankID`) of a bank payload, `None` for anything else.
pub fn bank_id(data: &[u8]) -> Option<u32> {
    (data.len() >= 16 && &data[..4] == b"BKHD").then(|| u32::from_le_bytes(data[12..16].try_into().unwrap()))
}

/// Bank-ID changes of relocated banks (shared by every path): a bank stored under a synthesized
/// path gets the ID of that path's stem (`propbin::retarget_bnk`, done by `slotprep`), so
/// `old ID -> BankTarget { new ID, new stem }` for each `(payload, reference path)` whose ID
/// changes. Every bank the part writes is passed through `propbin::retarget_bnk_refs` with this
/// map, so Play actions and `STID` entries that load a moved bank by ID follow it.
pub fn bank_id_map<'a>(relocated: impl Iterator<Item = (&'a [u8], &'a str)>) -> HashMap<u32, BankTarget> {
    let mut map = HashMap::new();
    for (data, ref_path) in relocated {
        let Some(old) = bank_id(data) else { continue };
        let target = BankTarget::from_path(ref_path);
        if old != target.id {
            map.insert(old, target);
        }
    }
    map
}

/// `data` with its Play-action and `STID` references to moved banks remapped (`ids`, see
/// [`bank_id_map`]); borrowed unchanged when it is not a bank or nothing applies.
pub fn with_bank_refs<'d>(data: &'d [u8], ids: &HashMap<u32, BankTarget>) -> Cow<'d, [u8]> {
    if ids.is_empty() || bank_id(data).is_none() {
        return Cow::Borrowed(data);
    }
    let out = retarget_bnk_refs(data, ids);
    if out == data {
        Cow::Borrowed(data)
    } else {
        Cow::Owned(out)
    }
}

/// Stock banks that load one or more moved banks by their old ID ([`referencing_banks`]).
#[derive(Debug, Default)]
pub struct BankReferrers {
    /// Stock banks that always load the moved bank(s) when loaded (`RefRole::Rewrite`): pull them
    /// into the plan so their Play actions and `STID` entries are remapped, paired with the indices
    /// into `moved` whose IDs they load.
    pub rewrite: Vec<(StockBinRef, Vec<usize>)>,
    /// `(index into moved, refusal reason)` for stock banks that load a moved bank in some games
    /// only (`RefRole::Keep`, or startup WAD): rewriting them would break the other games.
    pub blocked: Vec<(usize, String)>,
}

/// THE bank-ID search of relocated Wwise banks, for every applier: a bank moved under a synthesized
/// path takes a new ID ([`bank_id_map`]), so every stock bank whose Play actions load it by its old
/// ID must follow. Searched like paths: every WAD of the played game modes ([`PlanEnv::searched`]),
/// the owner's own WADs and the WADs that ship the same path under the same load condition; a
/// referrer that never loads the owner's copy ([`referrer_role_in`]: its own load condition ships
/// the bank) is ignored, and so are a bank's references to its own ID (`retarget_bnk` keeps those).
/// `moved`: `(owner WAD, keys naming the bank, old ID)`; `overridden`: `(lowercase WAD, path hash)`
/// of the entries already in the plan (their written versions are remapped); `same(i, holder, key)`:
/// whether `holder`'s copy of `key` holds the same bytes as `moved[i]`.
pub fn referencing_banks(
    env: &PlanEnv,
    moved: &[(&str, &[u64], u32)],
    overridden: &HashSet<(String, u64)>,
    same: &dyn Fn(usize, &str, u64) -> bool,
) -> Result<BankReferrers> {
    if moved.is_empty() {
        return Ok(BankReferrers::default());
    }
    let ids: HashSet<u32> = moved.iter().map(|m| m.2).collect();
    let mut wads: BTreeSet<String> = env.searched.iter().cloned().collect();
    for (owner, keys, _) in moved {
        wads.extend(keys.iter().flat_map(|&k| bank_search_wads(env, owner, k)));
    }
    let wads: Vec<&str> = wads.iter().map(String::as_str).collect();
    let mut rewrite: Vec<(StockBinRef, Vec<usize>)> = Vec::new();
    let mut blocked: Vec<(usize, String)> = Vec::new();
    for bank in env.index.banks_referencing(&wads, &ids)? {
        let key: FileKey = (norm_path(&bank.wad_rel), bank.bin_path_hash);
        if overridden.contains(&key) {
            continue;
        }
        let label = label_of(&bank.wad_rel, None, bank.bin_path_hash);
        let mut deps: Vec<usize> = Vec::new();
        for (i, (owner, keys, old)) in moved.iter().enumerate() {
            if !bank.exact.contains(&(*old as u64)) || (keys.contains(&key.1) && key.0 == norm_path(owner)) {
                continue;
            }
            match referrer_role_in(env, owner, keys, &bank.wad_rel, &label, &|h, k| same(i, h, k)) {
                RefRole::Ignore => continue,
                RefRole::Rewrite => deps.push(i),
                RefRole::Keep(r) => blocked.push((
                    i,
                    format!("relocating this Wwise bank changes its bank ID ({old:08x}), but stock bank {label} plays events from it by that ID and cannot be rewritten ({r})"),
                )),
            }
        }
        if !deps.is_empty() {
            rewrite.push((bank, deps));
        }
    }
    Ok(BankReferrers { rewrite, blocked: unique(blocked) })
}

/// Final safety check: every stock bank not in `overridden` that loads a moved bank by its old ID
/// (both `Keep` and unhandled `Rewrite` referrers) is returned as `(index into moved, reason)`.
pub fn bank_id_blockers(
    env: &PlanEnv,
    moved: &[(&str, &[u64], u32)],
    overridden: &HashSet<(String, u64)>,
) -> Result<Vec<(usize, String)>> {
    let refs = referencing_banks(env, moved, overridden, &|_, _, _| false)?;
    let mut out = refs.blocked;
    for (bank, deps) in refs.rewrite {
        let label = label_of(&bank.wad_rel, None, bank.bin_path_hash);
        for i in deps {
            let old = moved[i].2;
            out.push((
                i,
                format!("relocating this Wwise bank changes its bank ID ({old:08x}), but stock bank {label} plays events from it by that ID and cannot be rewritten"),
            ));
        }
    }
    Ok(unique(out))
}
