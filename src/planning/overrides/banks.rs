//! Wwise banks that move: a bank stored under a synthesized path takes the ID of that name, and
//! what loads it by ID must follow.

use super::roles::{bank_search_wads, referrer_role, RefRole};
use super::{label_of, unique, FileKey, PlanEnv};
use crate::files::norm_path;
use crate::formats::propbin::{retarget_bnk_refs, wwise_hash};
use anyhow::Result;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Wwise bank ID (`BKHD` `dwSoundBankID`) of a bank payload, `None` for anything else.
pub fn bank_id(data: &[u8]) -> Option<u32> {
    (data.len() >= 16 && &data[..4] == b"BKHD").then(|| u32::from_le_bytes(data[12..16].try_into().unwrap()))
}

/// Bank-ID changes of relocated banks (shared by every path): a bank stored under a synthesized
/// path gets the ID of that path's stem (`propbin::retarget_bnk`, done by `slotprep`), so
/// `old ID -> new ID` for each `(payload, reference path)` whose ID changes. Every bank the part
/// writes is passed through `propbin::retarget_bnk_refs` with this map, so Play actions that
/// load a moved bank by ID follow it.
pub fn bank_id_map<'a>(relocated: impl Iterator<Item = (&'a [u8], &'a str)>) -> HashMap<u32, u32> {
    let mut map = HashMap::new();
    for (data, ref_path) in relocated {
        let Some(old) = bank_id(data) else { continue };
        let name = ref_path.replace('\\', "/");
        let file = name.rsplit('/').next().unwrap_or(&name);
        let new = wwise_hash(file.strip_suffix(".bnk").unwrap_or(file));
        if old != new {
            map.insert(old, new);
        }
    }
    map
}

/// `data` with its Play-action references to moved banks remapped (`ids`, see [`bank_id_map`]);
/// borrowed unchanged when it is not a bank or nothing applies.
pub fn with_bank_refs<'d>(data: &'d [u8], ids: &HashMap<u32, u32>) -> Cow<'d, [u8]> {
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

/// THE bank-ID rule of relocated Wwise banks, for every applier: a bank moved under a synthesized
/// path takes a new ID ([`bank_id_map`]); a stock bank whose Play actions load it by its old ID must
/// follow, and cannot (only the mod's banks are remapped), which makes the move impossible. Searched
/// like paths: every WAD of the played game modes ([`PlanEnv::searched`]), the owner's own WADs and
/// the WADs that ship the same path under the same load condition; a referrer that never loads the
/// owner's copy ([`referrer_role`]: its own load condition ships the bank) is left alone, and so are
/// a bank's references to its own ID (`retarget_bnk` keeps those). `moved`: `(owner WAD, keys naming
/// the bank, old ID)`; `overridden`: `(lowercase WAD, path hash)` of the stock entries the mod
/// replaces (their new versions are remapped). Returns `(index into moved, refusal reason)`.
pub fn bank_id_blockers(
    env: &PlanEnv,
    moved: &[(&str, &[u64], u32)],
    overridden: &HashSet<(String, u64)>,
) -> Result<Vec<(usize, String)>> {
    if moved.is_empty() {
        return Ok(Vec::new());
    }
    let ids: HashSet<u32> = moved.iter().map(|m| m.2).collect();
    let mut wads: BTreeSet<String> = env.searched.iter().cloned().collect();
    for (owner, keys, _) in moved {
        wads.extend(keys.iter().flat_map(|&k| bank_search_wads(env, owner, k)));
    }
    let wads: Vec<&str> = wads.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    for bank in env.index.banks_referencing(&wads, &ids)? {
        let key: FileKey = (norm_path(&bank.wad_rel), bank.bin_path_hash);
        if overridden.contains(&key) {
            continue;
        }
        let label = label_of(&bank.wad_rel, None, bank.bin_path_hash);
        for (i, (owner, keys, old)) in moved.iter().enumerate() {
            if !bank.exact.contains(&(*old as u64)) || (keys.contains(&key.1) && key.0 == norm_path(owner)) {
                continue;
            }
            let why = match referrer_role(env, owner, keys, &bank.wad_rel, &label) {
                RefRole::Ignore => continue,
                RefRole::Rewrite => String::new(),
                RefRole::Keep(r) => format!(" ({r})"),
            };
            out.push((
                i,
                format!("relocating this Wwise bank changes its bank ID ({old:08x}), but stock bank {label} plays events from it by that ID and cannot be rewritten{why}"),
            ));
        }
    }
    Ok(unique(out))
}
