//! The real install, for the ignored tests, and samples of its files.

use super::*;
use crate::packing::fit::PayloadKind;
use rayon::prelude::*;

/// Real install used by the `#[ignore]` tests (override with MAGNOLIA_GAME_DIR).
pub(crate) fn real_game_dir() -> Option<PathBuf> {
    let p = std::env::var("MAGNOLIA_GAME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\Riot Games\League of Legends\Game"));
    p.join("DATA").join("FINAL").is_dir().then_some(p)
}

/// Every payload kind, for [`sample_payloads`].
pub(crate) const ALL_KINDS: [PayloadKind; 8] = [
    PayloadKind::Prop,
    PayloadKind::Tex,
    PayloadKind::Dds,
    PayloadKind::Bank,
    PayloadKind::MapGeo,
    PayloadKind::Skl,
    PayloadKind::Anm,
    PayloadKind::Generic,
];

/// Up to `per_kind` real payloads of each of `kinds` from `wads` (sizes spread evenly over
/// the kind's size range, `<= max_len`), as `(kind, label, bytes)`.
pub(crate) fn sample_payloads(
    gi: &GameIndex,
    wads: &[&str],
    per_kind: usize,
    max_len: u32,
    kinds: &[PayloadKind],
) -> Vec<(PayloadKind, String, Vec<u8>)> {
    let mut cands: Vec<(PayloadKind, String, TocEntry)> = Vec::new();
    for w in wads {
        let Some(rel) = gi.rel(w).map(str::to_string) else { continue };
        let Ok(toc) = gi.toc(&rel) else { continue };
        let Ok(reader) = gi.reader(&rel) else { continue };
        let found: Vec<(PayloadKind, String, TocEntry)> = toc
            .entries()
            .par_iter()
            .filter(|e| e.usz >= 64 && e.usz <= max_len && matches!(e.typ, 0 | 3 | 4))
            .filter_map(|e| {
                // 8 bytes: SKL and ANM are not recognized from the first 4.
                let head = reader.head(e, 8).ok()?;
                Some((PayloadKind::detect(&head), rel.clone(), *e))
            })
            .collect();
        cands.extend(found);
    }
    let mut out = Vec::new();
    for &kind in kinds {
        let mut v: Vec<&(PayloadKind, String, TocEntry)> = cands.iter().filter(|c| c.0 == kind).collect();
        v.sort_by_key(|c| (c.2.usz, c.2.path_hash));
        if v.is_empty() {
            continue;
        }
        let n = per_kind.min(v.len());
        let picks: Vec<&(PayloadKind, String, TocEntry)> =
            (0..n).map(|i| if n <= 1 { v[0] } else { v[i * (v.len() - 1) / (n - 1)] }).collect();
        let read: Vec<(PayloadKind, String, Vec<u8>)> = picks
            .par_iter()
            .filter_map(|(k, rel, e)| {
                let data = gi.read_entry(rel, e).ok()?;
                Some((*k, format!("{rel}:{:016x}", e.path_hash), data))
            })
            .collect();
        out.extend(read);
    }
    out
}
