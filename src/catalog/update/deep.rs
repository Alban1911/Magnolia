//! The deep rescan: looking for new containers in the releases newer than the seeds.

use super::evaluate::evaluate;
use super::fetch::{fetch_toc_via_manifest, parse_head_toc, Downloads, FetchedToc};
use super::live::LiveSide;
use super::report::DeepReport;
use super::seeds::{Seed, DEEP_RESCAN};
use super::{key_fingerprint, key_hex, patch_key, Progress};
use crate::formats::rman::{self, Manifest, NetStats};
use crate::formats::wad::{self, WadName};
use anyhow::{anyhow, bail, Context, Result};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashSet};

/// Index of Riot's release manifests: a public GitHub repository.
const INDEX_API: &str = "https://api.github.com/repos/Morilli/riot-manifests/contents/LoL/EUW1/windows/lol-game-client";
const INDEX_RAW: &str =
    "https://raw.githubusercontent.com/Morilli/riot-manifests/master/LoL/EUW1/windows/lol-game-client";
/// Manifests named by the index must live on Riot's CDN (never follow another host).
pub(super) const RIOT_MANIFEST_PREFIX: &str = "https://lol.secure.dyn.riotcdn.net/";
/// WADs smaller than this offer too little capacity to be worth a TOC fetch.
const MIN_SIZE: u64 = 5 * 1024 * 1024;
/// At most this many patches per run (each costs one 15-23 MB manifest).
const MAX_PATCHES: usize = 6;

/// Releases listed by the manifest index: `(major, minor) -> index file name`, newest build per
/// patch.
fn list_index(stats: &NetStats) -> Result<BTreeMap<(u32, u32), String>> {
    eprintln!("[CAT ] deep rescan: listing {INDEX_API}");
    let raw = rman::http_get(INDEX_API, None, stats)?;
    let v: serde_json::Value = serde_json::from_slice(&raw).context("manifest index is not JSON")?;
    let mut best: BTreeMap<(u32, u32), (u64, String)> = BTreeMap::new();
    for item in v.as_array().ok_or_else(|| anyhow!("manifest index is not a list"))? {
        let Some(name) = item.get("name").and_then(|n| n.as_str()) else { continue };
        let parts: Vec<&str> = name.trim_end_matches(".txt").split('.').collect();
        if parts.len() < 3 {
            continue;
        }
        let (Ok(a), Ok(b), Ok(build)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>(), parts[2].parse::<u64>())
        else {
            continue;
        };
        let e = best.entry((a, b)).or_insert((0, String::new()));
        if build >= e.0 {
            *e = (build, name.to_string());
        }
    }
    Ok(best.into_iter().map(|(k, (_, n))| (k, n)).collect())
}

fn manifest_url_from_index(name: &str, stats: &NetStats) -> Result<String> {
    let raw = rman::http_get(&format!("{INDEX_RAW}/{name}"), None, stats)?;
    let text = String::from_utf8_lossy(&raw);
    let url = text.lines().next().unwrap_or("").trim().to_string();
    if !url.starts_with(RIOT_MANIFEST_PREFIX) || !url.ends_with(".manifest") {
        bail!("index entry {name} does not point to a Riot CDN manifest ({url:?})");
    }
    Ok(url)
}

/// Signing-key fingerprint of a release: the first empty WAD it lists (`None` if it has none).
fn release_key(m: &Manifest, stats: &NetStats) -> Result<Option<u64>> {
    let Some(f) = m
        .files()
        .iter()
        .find(|f| f.size == wad::V3_HEADER_LEN as u64 && f.path.to_ascii_lowercase().ends_with(".wad.client"))
    else {
        return Ok(None);
    };
    let bytes = rman::fetch_chunks(&m.chunk_refs(&f.chunks)?, stats)?;
    Ok(key_fingerprint(&bytes))
}

/// Check the WADs of the releases newer than `since` against the install and return the usable ones.
/// `known_first_chunks`: where the first chunk of every known candidate is, to skip those.
pub(super) fn deep_rescan(
    live: &LiveSide,
    since: &str,
    known_first_chunks: HashSet<(u64, u64)>,
    net: &Downloads,
    progress: Progress,
) -> Result<(Vec<(Seed, FetchedToc)>, DeepReport)> {
    let mut rep = DeepReport { since: since.to_string(), ..Default::default() };
    progress("Deep rescan: listing releases…".into());
    let releases = list_index(&net.stats)?;
    let since_k = patch_key(since);
    let todo: Vec<((u32, u32), String)> =
        releases.into_iter().filter(|(k, _)| *k > since_k).take(MAX_PATCHES).collect();
    eprintln!(
        "[CAT ] deep rescan: {} release(s) newer than {since}: {}",
        todo.len(),
        todo.iter().map(|(k, _)| format!("{}.{}", k.0, k.1)).collect::<Vec<_>>().join(", ")
    );
    let mut seen_first = known_first_chunks;
    let mut found = Vec::new();
    let n_rel = todo.len();
    for (i, ((a, b), name)) in todo.into_iter().enumerate() {
        let patch = format!("{a}.{b}");
        progress(format!("Deep rescan: release {patch} ({}/{n_rel})…", i + 1));
        let url = match manifest_url_from_index(&name, &net.stats) {
            Ok(u) => u,
            Err(e) => {
                rep.patches_skipped.push(format!("{patch}: {e:#}"));
                continue;
            }
        };
        let m = match net.manifest(&url) {
            Ok(m) => m,
            Err(e) => {
                rep.patches_skipped.push(format!("{patch}: {e:#}"));
                continue;
            }
        };
        let key = release_key(&m, &net.stats).unwrap_or(None);
        match (key, live.key) {
            (Some(k), Some(lk)) if k == lk => {}
            (k, lk) => {
                rep.patches_skipped.push(format!(
                    "{patch}: signing key {} vs install {}",
                    k.map(key_hex).unwrap_or_else(|| "unknown".into()),
                    lk.map(key_hex).unwrap_or_else(|| "unknown".into())
                ));
                continue;
            }
        }
        let mut peek = Vec::new();
        for f in m.files() {
            let low = f.path.to_ascii_lowercase();
            if !low.starts_with("data/final/")
                || !low.ends_with(".wad.client")
                || f.size < MIN_SIZE
                || f.chunks.is_empty()
            {
                continue;
            }
            let Some(wn) = WadName::parse(&f.path) else { continue };
            if wn.locale.as_deref().is_some_and(|l| !l.eq_ignore_ascii_case(&live.locale)) {
                continue;
            }
            if let Some(w) = live.index.wad(&f.path) {
                // Same file as installed (no free slot), or another version of a champion's own
                // WAD (shares its paths with other contents: never consistent).
                if w.size == f.size || w.champion.is_some() {
                    continue;
                }
            }
            let Ok(first) = m.chunk_refs(&f.chunks[..1]) else { continue };
            if !seen_first.insert((first[0].bundle, first[0].offset)) {
                continue;
            }
            peek.push(f);
        }
        rep.wads_peeked += peek.len();
        let results: Vec<Option<(Seed, FetchedToc)>> = peek
            .par_iter()
            .map(|f| {
                let (bytes, refs) = fetch_toc_via_manifest(&m, &f.path, None, &net.stats).ok()?;
                let (head, toc) = parse_head_toc(&bytes).ok()?;
                let ev = evaluate(&toc, live);
                if ev.valid_mounts().is_empty() {
                    return None;
                }
                let seed = Seed {
                    patch: patch.clone(),
                    wad_path: f.path["DATA/FINAL/".len()..].to_string(),
                    full_path: f.path.clone(),
                    manifest: url.clone(),
                    size_bytes: f.size,
                    key: key.map(key_hex).unwrap_or_default(),
                    toc: refs.clone(),
                    origin: DEEP_RESCAN.into(),
                };
                Some((seed, FetchedToc { head, toc, refs, source: "manifest" }))
            })
            .collect();
        for (s, f) in results.into_iter().flatten() {
            rep.discovered.push(s.id());
            found.push((s, f));
        }
        rep.patches_scanned.push(patch.clone());
        rep.through = patch;
    }
    eprintln!(
        "[CAT ] deep rescan: scanned {:?}, peeked {} WAD(s), {} new candidate(s)",
        rep.patches_scanned,
        rep.wads_peeked,
        rep.discovered.len()
    );
    Ok((found, rep))
}
