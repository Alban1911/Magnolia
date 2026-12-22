//! What a container breaks: its findings against the installed WADs, and against another container.

use super::modes::{known_modes, modes_of, GameMode};
use super::mounts::{mount_position, mounted_before, replaceable_mount, MountPos};
use crate::files::norm_path;
use crate::formats::wad::{self, Toc};
use crate::game::index::GameIndex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// One thing that breaks a container, and the modes it breaks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// What breaks.
    pub message: String,
    /// The modes in which it breaks (those that mount the conflicting WAD).
    #[serde(deserialize_with = "known_modes")]
    pub modes: Vec<GameMode>,
}

/// Rules 1 and 2 (see the module docs) for a container TOC that would replace `mount`, against
/// every installed WAD of every mode of `universe` except `excluded` (the mount itself and WADs whose
/// content is not stock).
pub fn container_findings(
    index: &GameIndex,
    locale: &str,
    ctoc: &Toc,
    mount: &str,
    excluded: &[&str],
    universe: &[GameMode],
) -> Vec<Finding> {
    let Some(rm) = replaceable_mount(index, locale, mount) else {
        return vec![Finding {
            message: format!(
                "{mount} is not a mount Magnolia may replace (Audio, Maps/Shipping/Common.<locale>, UI.<locale>)"
            ),
            modes: universe.to_vec(),
        }];
    };
    let p = rm.pos;
    // WADs whose table of contents cannot be read: nothing about them can be vouched for.
    let mut out = unreadable_findings(index, locale, excluded, universe);
    let mut failed: BTreeMap<String, String> = BTreeMap::new();
    // Per conflicting WAD: (differing entries, type-4 entries served over it, type-4 entries shared
    // with it while its position is unknown).
    let mut per_wad: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    let mut modes_cache: HashMap<String, Vec<GameMode>> = HashMap::new();
    for e in ctoc.iter() {
        for w in index.owners_of_excluding(e.path_hash, excluded) {
            let ms = modes_cache.entry(w.to_string()).or_insert_with(|| modes_of(index, w, locale, universe));
            if ms.is_empty() {
                continue;
            }
            let wt = match index.toc(w) {
                Ok(t) => t,
                Err(err) => {
                    failed.entry(w.to_string()).or_insert_with(|| format!("{err:#}"));
                    continue;
                }
            };
            let Some(le) = wt.get(e.path_hash) else { continue };
            let slot = per_wad.entry(w.to_string()).or_default();
            if le.checksum != e.checksum || le.usz != e.usz {
                slot.0 += 1;
            }
            if e.typ == wad::TYPE_ZSTD_MULTI {
                match mounted_before(index, w, locale, p) {
                    Some(true) => slot.1 += 1,
                    Some(false) => {}
                    None => slot.2 += 1,
                }
            }
        }
    }
    for (w, err) in failed {
        out.push(Finding {
            message: format!("{w} cannot be read ({err}): whether the paths shared with it are consistent cannot be checked (is League updating?)"),
            modes: modes_cache[&w].clone(),
        });
    }
    let mut champs: BTreeMap<String, usize> = BTreeMap::new();
    for (w, (d, t4, t4u)) in &per_wad {
        let modes = modes_cache[w].clone();
        if *d > 0 {
            match index.champion_of(w) {
                Some(c) => *champs.entry(c.to_string()).or_default() += d,
                None => out.push(Finding {
                    message: format!("{d} path(s) shared with {w} have another checksum or size (the game refuses to mount: 'Inconsistent')"),
                    modes: modes.clone(),
                }),
            }
        }
        if *t4 > 0 {
            out.push(Finding {
                message: format!(
                    "{t4} type-4 path(s) shared with {w}, which mounts before {mount}: the container would serve them and cannot read them"
                ),
                modes: modes.clone(),
            });
        }
        if *t4u > 0 {
            out.push(Finding {
                message: format!(
                    "{t4u} type-4 path(s) shared with {w}, whose mount position is unknown (it may mount before {mount}: the container would serve them and cannot read them)"
                ),
                modes,
            });
        }
    }
    if !champs.is_empty() {
        let list: Vec<String> = champs.iter().map(|(c, n)| format!("{c} ({n})")).collect();
        out.push(Finding {
            message: format!(
                "paths shared with live champion files have another checksum or size: {} — the game refuses to start whenever one of these champions is in the match",
                list.join(", ")
            ),
            modes: universe.to_vec(),
        });
    }
    out
}

/// One finding per installed WAD whose table of contents could not be read, not in `excluded`
/// (paths or file names) and mounted in some mode of `universe`: whether a container is
/// consistent with it, or whether it holds a slot path, cannot be told.
fn unreadable_findings(index: &GameIndex, locale: &str, excluded: &[&str], universe: &[GameMode]) -> Vec<Finding> {
    let ex: HashSet<String> = excluded.iter().map(|e| norm_path(index.rel(e).unwrap_or(e))).collect();
    index
        .unreadable_wads()
        .iter()
        .filter(|(r, _)| !ex.contains(&norm_path(r)))
        .filter_map(|(r, err)| {
            let modes = modes_of(index, r, locale, universe);
            (!modes.is_empty()).then(|| Finding {
                message: format!("{r} cannot be read ({err}): whether a container is consistent with it cannot be checked (is League updating?)"),
                modes,
            })
        })
        .collect()
}

/// Rules between two containers mounted together (`a` at `a_mount`, `b` at `b_mount`, both
/// replaceable mounts, so together in every mode): shared paths must be consistent, and the
/// later-mounted one must not serve a shared path as type 4.
pub fn pair_findings(index: &GameIndex, locale: &str, a: &Toc, a_mount: &str, b: &Toc, b_mount: &str) -> Vec<String> {
    let pos = |m: &str| match mount_position(index, m, locale) {
        MountPos::At(q) => q,
        MountPos::Unknown => 0,
    };
    let (pa, pb) = (pos(a_mount), pos(b_mount));
    let (mut d, mut t4) = (0usize, 0usize);
    for e in a.iter() {
        let Some(o) = b.get(e.path_hash) else { continue };
        if o.checksum != e.checksum || o.usz != e.usz {
            d += 1;
        }
        let later = if pa > pb { e } else { o };
        if later.typ == wad::TYPE_ZSTD_MULTI {
            t4 += 1;
        }
    }
    let mut out = Vec::new();
    if d > 0 {
        out.push(format!(
            "{d} path(s) shared with the container at {b_mount} have another checksum or size ('Inconsistent')"
        ));
    }
    if t4 > 0 {
        out.push(format!(
            "{t4} path(s) shared with the container at {b_mount} are type 4 in the later-mounted one (unreadable)"
        ));
    }
    out
}
