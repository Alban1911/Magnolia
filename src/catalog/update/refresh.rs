//! The catalog refresh: when it is due, and its steps.

use super::candidate::Checked;
use super::deep::deep_rescan;
use super::fetch::{fetch_seed_toc, toc_len, Downloads, FetchedToc};
use super::live::LiveSide;
use super::report::{last_report, report_path, RefreshReport};
use super::seeds::{discovered_seeds, embedded_seeds, save_discovered, Seed, SeedFile, DEEP_RESCAN};
use super::select::select;
use super::{key_hex, patch_key, Progress};
use crate::catalog::{fingerprint_patch, Catalog};
use crate::files::{norm_path, write_atomic};
use crate::formats::wad;
use crate::game::index::GameIndex;
use crate::game::livecheck;
use anyhow::{bail, Result};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

/// Written to `Catalog::generator`.
const GENERATOR: &str = concat!("catalog_update ", env!("CARGO_PKG_VERSION"));

pub struct RefreshOptions<'a> {
    pub game_dir: &'a Path,
    pub state_dir: &'a Path,
    /// Client locale of the settings (see [`livecheck::client_locale`]).
    pub locale: &'a str,
    /// The catalog in use: slot names to keep, mounted-container detection, extra candidates
    /// (its non-champion containers).
    pub previous: &'a Catalog,
    /// More WADs to leave out of the live side, `(Game-relative path, reason)`: the mounts Magnolia's own
    /// active mods hold.
    pub extra_excluded: Vec<(String, String)>,
    /// Also look for new candidates in newer patches (network: GitHub index + manifests).
    pub deep: bool,
}

/// Re-verify every candidate against the installed game, build the catalog to use and write it, with its
/// report, to the state folder. `progress` receives short human-readable steps. Network use: see the
/// module docs.
pub fn refresh(opts: &RefreshOptions, progress: Progress) -> Result<(Catalog, RefreshReport)> {
    let t0 = Instant::now();
    let net = Downloads::default();
    progress("Reading the installed game…".into());
    // Stock content under the mods applied to this folder, if any.
    let index =
        crate::apply::state::stock_index(opts.game_dir, opts.state_dir).or_else(|_| GameIndex::build(opts.game_dir))?;
    let fingerprint = index.fingerprint().to_string();
    let game_patch = fingerprint_patch(&fingerprint).map(|(a, b)| format!("{a}.{b}")).unwrap_or_default();
    // The one the mods are planned with.
    let locale = match livecheck::client_locale(&index, opts.locale) {
        l if l.is_empty() => "en_US".to_string(),
        l => l,
    };

    let discovered = discovered_seeds(opts.state_dir);
    let mut items = fetch_tables(candidates(opts.previous, discovered.as_ref()), opts.state_dir, &net, progress);

    progress("Reading installed WAD tables…".into());
    let excluded = mounted_containers(&index, &items, opts);
    let live = LiveSide::build(&index, &locale, &excluded)?.with_names(known_slot_names(opts.previous));
    let disabled = live.disabled();
    eprintln!(
        "[CAT ] game modes: enabled {:?}, disabled {:?}; mounts {:?}",
        live.enabled,
        disabled,
        live.targets.iter().map(|t| t.rel.as_str()).collect::<Vec<_>>()
    );

    let mut deep = None;
    if opts.deep {
        let since = match opts.previous.deep_scanned_through.as_str() {
            "" => embedded_seeds().seeds.into_iter().map(|s| s.patch).max_by_key(|p| patch_key(p)).unwrap_or_default(),
            through => through.to_string(),
        };
        let (found, report) = deep_rescan(&live, &since, first_chunks(&items), &net, progress)?;
        let known: HashSet<String> = items.iter().map(|(s, _)| s.id().to_ascii_lowercase()).collect();
        let new = found.into_iter().filter(|(s, _)| !known.contains(&s.id().to_ascii_lowercase()));
        items.extend(new.map(|(s, f)| (s, Ok(f))));
        deep = Some(report);
    }

    progress("Checking containers against the install…".into());
    let mut checked: Vec<Checked> = items.into_par_iter().map(|(seed, f)| Checked::new(seed, f, &live)).collect();
    progress("Choosing container versions…".into());
    select(&mut checked, &index, &locale);

    let catalog = Catalog {
        schema_version: 3,
        key_min_patch: checked
            .iter()
            .filter(|c| c.result.status == "selected")
            .map(|c| c.seed.patch.clone())
            .min_by_key(|p| patch_key(p))
            .unwrap_or_default(),
        verified_against_patch: if game_patch.is_empty() { fingerprint.clone() } else { game_patch.clone() },
        wads: selected_containers(&checked, &live),
        verified_fingerprint: fingerprint.clone(),
        verified_locale: locale.clone(),
        verified_at_unix: now_unix(),
        generator: GENERATOR.to_string(),
        excluded_mounted: excluded.iter().map(|(r, why)| format!("{r} ({why})")).collect(),
        deep_scanned_through: match &deep {
            Some(d) if !d.through.is_empty() => d.through.clone(),
            _ => opts.previous.deep_scanned_through.clone(),
        },
        rules_key: livecheck::rules_key(),
        universe: live.universe.clone(),
        disabled_modes: disabled.clone(),
    };
    let mut report = RefreshReport {
        game_fingerprint: fingerprint,
        game_patch,
        locale,
        rules_key: catalog.rules_key.clone(),
        enabled_modes: live.enabled.iter().map(|m| m.label()).collect(),
        disabled_modes: disabled.iter().map(|m| m.label()).collect(),
        installed_wads_checked: live.wad_count(),
        excluded: live.excluded.iter().chain(live.ignored.iter()).map(|(r, why)| format!("{r}: {why}")).collect(),
        retired: retired(opts.previous),
        key_check: match live.key {
            Some(k) => format!("install key {}", key_hex(k)),
            None => "unknown: the install has no empty WAD to compare signatures with".into(),
        },
        deep,
        ..Default::default()
    };
    report.count(&checked, &live, &catalog);

    if checked.iter().all(|c| c.found.is_none()) && !checked.is_empty() {
        bail!("no container table of contents could be fetched (offline?): {}", checked[0].result.reason);
    }
    save_discovered(opts.state_dir, discovered, deep_finds(&checked))?;

    report.seconds = t0.elapsed().as_secs_f64();
    report.net_requests = net.stats.requests();
    report.net_bytes = net.stats.bytes();
    report.manifests_fetched = net.manifests_fetched.load(Ordering::Relaxed);
    report.finished_unix = now_unix();
    let path = Catalog::refreshed_path(opts.state_dir);
    report.catalog_path = path.display().to_string();
    write_atomic(&path, &serde_json::to_vec(&catalog)?)?;
    write_atomic(&report_path(opts.state_dir), &serde_json::to_vec_pretty(&report)?)?;
    progress(report.summary());
    Ok((catalog, report))
}

/// The candidates to check: the embedded seeds, what earlier deep rescans found, and the non-champion
/// containers of the previous catalog (resolved through their manifest), each once.
fn candidates(previous: &Catalog, discovered: Option<&SeedFile>) -> Vec<Seed> {
    let mut cands = embedded_seeds().seeds;
    cands.extend(discovered.iter().flat_map(|d| d.seeds.iter().cloned()));
    for w in previous.wads.iter().filter(|w| w.champion.is_none() && !w.manifest.is_empty()) {
        cands.push(Seed {
            patch: w.patch.clone(),
            wad_path: w.wad_path.clone(),
            full_path: w.full_path.clone(),
            manifest: w.manifest.clone(),
            size_bytes: w.size_bytes,
            key: String::new(),
            toc: Vec::new(),
            origin: "previous-catalog".into(),
        });
    }
    let mut seen = HashSet::new();
    cands.retain(|s| seen.insert(s.id().to_ascii_lowercase()));
    cands
}

/// The champion containers of the previous catalog, which are not candidates, with why.
fn retired(previous: &Catalog) -> Vec<String> {
    previous
        .wads
        .iter()
        .filter(|w| w.champion.is_some())
        .map(|w| {
            format!(
                "{}: champion container, not re-checked (an old version of a champion's own WAD shares that champion's paths with other contents, so it breaks whenever the champion is in the match)",
                w.id
            )
        })
        .collect()
}

/// A candidate and its table of contents, or why there is none.
type Fetched = (Seed, std::result::Result<FetchedToc, String>);

fn fetch_tables(cands: Vec<Seed>, state_dir: &Path, net: &Downloads, progress: Progress) -> Vec<Fetched> {
    let cache_dir = state_dir.join("cache");
    let done = AtomicUsize::new(0);
    let total = cands.len();
    progress(format!("Fetching container tables (0/{total})…"));
    cands
        .into_par_iter()
        .map(|s| {
            let r = fetch_seed_toc(&s, &cache_dir, net).map_err(|e| format!("{e:#}"));
            let n = done.fetch_add(1, Ordering::Relaxed) + 1;
            progress(format!("Fetching container tables ({n}/{total})…"));
            (s, r)
        })
        .collect()
}

/// Where the first CDN chunk of each candidate is, `(bundle, offset)`.
fn first_chunks(items: &[Fetched]) -> HashSet<(u64, u64)> {
    items
        .iter()
        .filter_map(|(s, f)| {
            let fetched = f.as_ref().ok().and_then(|f| f.refs.first());
            fetched.or(s.toc.first()).map(|r| (r.bundle, r.offset))
        })
        .collect()
}

/// Installed WADs a container is mounted over, `(Game-relative path, why)`: found by header identity with
/// a candidate or by the slots of the previous catalog, or known to the caller.
fn mounted_containers(index: &GameIndex, items: &[Fetched], opts: &RefreshOptions) -> Vec<(String, String)> {
    let heads = items.iter().filter_map(|(s, f)| Some((s, f.as_ref().ok()?.head.as_slice())));
    let by_header = detect_by_header(index, heads)
        .into_iter()
        .map(|(rel, id)| (rel, format!("holds a mounted container ({id}, identical header)")));
    let by_slots = crate::packing::pack::detect_mounted_containers(index, opts.previous)
        .into_iter()
        .map(|(rel, id)| (rel, format!("holds a mounted container ({id}, all its slots present)")));
    let mut excluded: Vec<(String, String)> = Vec::new();
    for (rel, why) in by_header.chain(by_slots).chain(opts.extra_excluded.iter().cloned()) {
        if !excluded.iter().any(|(r, _)| norm_path(r) == norm_path(&rel)) {
            excluded.push((rel, why));
        }
    }
    for (rel, why) in &excluded {
        eprintln!("[CAT ] live side excludes {rel}: {why}");
    }
    excluded
}

/// Installed WADs whose header (signature + checksum + entry count) and size equal those of a
/// candidate (`heads`: header + TOC bytes) from another location: a container is mounted there. Returns `(rel, candidate id)`.
/// Empty candidates are ignored (Riot's empty WADs are byte-identical under many names).
pub(super) fn detect_by_header<'c>(
    index: &GameIndex,
    heads: impl IntoIterator<Item = (&'c Seed, &'c [u8])>,
) -> Vec<(String, String)> {
    let mut by_size: HashMap<u64, Vec<(&Seed, &[u8])>> = HashMap::new();
    for (s, h) in heads {
        if toc_len(h).is_ok_and(|n| n > wad::V3_HEADER_LEN) {
            by_size.entry(s.size_bytes).or_default().push((s, h));
        }
    }
    let mut out = Vec::new();
    for w in index.wads() {
        let Some(list) = by_size.get(&w.size) else { continue };
        let mut head = [0u8; wad::V3_HEADER_LEN];
        if std::fs::File::open(index.abs(&w.rel)).and_then(|mut f| f.read_exact(&mut head)).is_err() {
            continue;
        }
        for (s, h) in list {
            let own = format!("data/final/{}", norm_path(&s.wad_path));
            if h.len() >= head.len() && h[..head.len()] == head[..] && norm_path(&w.rel) != own {
                out.push((w.rel.clone(), s.id()));
                break;
            }
        }
    }
    out
}

/// Slot names known from the embedded catalog and `previous` (path hash -> path).
fn known_slot_names(previous: &Catalog) -> HashMap<u64, String> {
    let embedded = Catalog::embedded().unwrap_or_default();
    let mut names: HashMap<u64, String> = HashMap::new();
    for s in embedded.wads.iter().chain(&previous.wads).flat_map(|w| &w.slots).filter(|s| !s.p.is_empty()) {
        if let Some(h) = s.hash() {
            names.entry(h).or_insert_with(|| s.p.clone());
        }
    }
    names
}

/// The catalog entries of the selected candidates, those with the largest slots first.
fn selected_containers(checked: &[Checked], live: &LiveSide) -> Vec<crate::catalog::ContainerWad> {
    let mut sel: Vec<&Checked> = checked.iter().filter(|c| c.result.status == "selected").collect();
    sel.sort_by(|a, b| {
        b.result
            .max_t3_usz
            .cmp(&a.result.max_t3_usz)
            .then(b.result.usable_t3.cmp(&a.result.usable_t3))
            .then(b.result.max_t0_usz.cmp(&a.result.max_t0_usz))
            .then(a.result.id.cmp(&b.result.id))
    });
    let champions: HashSet<String> = live.index.champion_names().into_iter().collect();
    let verdict_key = live.verdict_key();
    sel.into_iter().map(|c| c.container(live, &champions, &verdict_key)).collect()
}

/// What deep rescans found, with where the tables of contents are on the CDN.
fn deep_finds(checked: &[Checked]) -> Vec<Seed> {
    checked
        .iter()
        .filter(|c| c.seed.origin == DEEP_RESCAN)
        .map(|c| {
            let mut s = c.seed.clone();
            if let Some((f, _)) = &c.found {
                s.toc = f.refs.clone();
            }
            s
        })
        .collect()
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Why the catalog should be refreshed for the install with `game_fingerprint` (and the client
/// `locale`, empty when not known), or `None` when it is up to date (verified for this exact install and
/// locale under the current rules and game-mode setting, and the last refresh checked every
/// candidate).
pub fn refresh_reason(catalog: &Catalog, game_fingerprint: &str, locale: &str, state_dir: &Path) -> Option<String> {
    if catalog.verified_fingerprint.is_empty() {
        return Some("the container catalog has not been checked against this install yet".into());
    }
    let locale = locale.trim();
    if !locale.is_empty() && !catalog.verified_locale.eq_ignore_ascii_case(locale) {
        return Some(format!("the client locale changed ({} -> {locale})", catalog.verified_locale));
    }
    if !catalog.is_verified_for(game_fingerprint) {
        return Some(format!(
            "League changed since the containers were checked ({} -> {})",
            catalog.verified_fingerprint.split('#').next().unwrap_or(""),
            game_fingerprint.split('#').next().unwrap_or("")
        ));
    }
    if catalog.rules_key != livecheck::rules_key() {
        return Some(if catalog.rules_key.is_empty() {
            "the containers were checked with older validity rules".into()
        } else {
            format!(
                "the game modes you play or the validity rules changed since the containers were checked ({} -> {})",
                catalog.rules_key,
                livecheck::rules_key()
            )
        });
    }
    match last_report(state_dir) {
        Some(r) if r.unchecked > 0 && r.game_fingerprint == game_fingerprint => {
            Some(format!("{} container(s) could not be checked last time", r.unchecked))
        }
        _ => None,
    }
}
