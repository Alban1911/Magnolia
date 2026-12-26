//! Resolving one override input against the install.

use super::roles::load_condition;
use super::{locale_variants, OverrideInput, PlanEnv, REFERENCE_LOCALE};
use crate::files::norm_path;
use crate::formats::wad::{TocEntry, WadName};
use std::collections::HashSet;
use xxhash_rust::xxh64::xxh64;

/// Fallback stock slot in the base/locale twin WAD (e.g. voice files a mod packed in
/// `<champ>.wad.client` whose stock slot lives in `<champ>.<locale>.wad.client`).
pub(super) struct TwinSlot {
    pub(super) wad_rel: String,
    pub(super) path_hash: u64,
    pub(super) path: Option<String>,
    pub(super) stock: TocEntry,
}

/// The stock file an input goes over.
pub(super) struct Resolved {
    pub(super) wad_rel: String,
    pub(super) path_hash: u64,
    pub(super) path: Option<String>,
    pub(super) stock: Option<TocEntry>,
    /// The mod WAD's locale when it was mapped to the client locale (`None`: it is the client's, or
    /// the WAD is not localized).
    pub(super) mapped_from: Option<String>,
    /// Stock entry in the base/locale twin WAD when `stock` is `None` (applied in `resolve_inputs`
    /// unless another input targets that twin entry directly).
    pub(super) twin: Option<TwinSlot>,
}

/// Why an override cannot be resolved to an installed stock WAD.
pub(super) struct ResolveError {
    pub(super) reason: String,
    /// The target WAD is not installed at all (its files may be inert).
    pub(super) wad_missing: bool,
}

impl From<String> for ResolveError {
    fn from(reason: String) -> Self {
        ResolveError { reason, wad_missing: false }
    }
}

/// Look up `path_hash` in `toc`, trying locale-segment variants of `path` when absent.
fn lookup_in_toc(
    toc: &crate::formats::wad::Toc,
    path_hash: u64,
    path: Option<&str>,
    locales: &[&str],
) -> (u64, Option<String>, Option<TocEntry>) {
    let mut hash = path_hash;
    let mut resolved_path = path.map(str::to_string);
    if let Some(p) = path.filter(|_| !toc.contains(hash)) {
        let held = locale_variants(p, locales).into_iter().map(|v| (xxh64(v.as_bytes(), 0), v));
        if let Some((h, v)) = held.into_iter().find(|(h, _)| toc.contains(*h)) {
            hash = h;
            resolved_path = Some(v);
        }
    }
    let stock = toc.get(hash).copied();
    (hash, resolved_path, stock)
}

pub(super) fn resolve(inp: &OverrideInput, env: &PlanEnv) -> Result<Resolved, ResolveError> {
    let name = WadName::parse(inp.wad).ok_or_else(|| format!("'{}' is not a WAD file name", inp.wad))?;
    let client = &env.locale;
    let mapped_from = name.locale.as_deref().filter(|l| !l.eq_ignore_ascii_case(client)).map(str::to_string);
    let file = match &mapped_from {
        Some(_) => format!("{}.{client}.wad.client", name.stem),
        None => name.file_lower,
    };
    let rel = env.index.rel(&file).map(str::to_string).ok_or_else(|| ResolveError {
        reason: match &mapped_from {
            Some(l) => format!("targets locale {l}; the client locale is {client} and {file} is not installed"),
            None => format!("WAD {file} is not installed"),
        },
        wad_missing: true,
    })?;
    if env.is_excluded(&rel) {
        return Err(
            format!("{rel} currently holds a mounted container (not stock content); it cannot be modified").into()
        );
    }
    let toc = env.index.toc(&rel).map_err(|e| format!("cannot read {rel}: {e:#}"))?;
    let norm = inp.path.map(norm_path);
    let mut locales = vec![client.as_str(), REFERENCE_LOCALE];
    locales.extend(mapped_from.as_deref());
    let (path_hash, path, stock) = lookup_in_toc(&toc, inp.path_hash, norm.as_deref(), &locales);
    // Base and locale WADs of the same stem load in the same games: if the path is absent here
    // (e.g. voice files a mod packed into `<champ>.wad.client`), remember the twin WAD's stock slot.
    let twin = if stock.is_none() {
        let twin_file = match name.locale {
            None => format!("{}.{client}.wad.client", name.stem),
            Some(_) => format!("{}.wad.client", name.stem),
        };
        env.index
            .rel(&twin_file)
            .filter(|t| !env.is_excluded(t) && load_condition(env.index, t) == load_condition(env.index, &rel))
            .and_then(|twin_rel| {
                let twin_toc = env.index.toc(twin_rel).ok()?;
                let (th, tp, ts) = lookup_in_toc(&twin_toc, inp.path_hash, norm.as_deref(), &locales);
                Some(TwinSlot { wad_rel: twin_rel.to_string(), path_hash: th, path: tp, stock: ts? })
            })
    } else {
        None
    };
    Ok(Resolved { wad_rel: rel, path_hash, path, stock, mapped_from, twin })
}

/// The number of a numbered map's WAD (`map11`, `map11levels` -> `11`).
fn map_number(stem: &str) -> Option<&str> {
    let d = stem.strip_prefix("map")?;
    let n = d.bytes().take_while(u8::is_ascii_digit).count();
    (n > 0).then(|| &d[..n])
}

/// Where an override goes when the WAD it was made for is not installed (this patch merged or
/// renamed it: old map WADs, a locale WAD the client has no more): over the same path in the WADs
/// of the played game modes that have it now, among those loaded when the missing one was: a
/// numbered map's file goes to WADs of that map, a champion's to that champion's, any other to
/// WADs of every game (a champion's or map's own copy wins over a core one, so as shipped the file
/// never replaced it). Empty when none has the path.
pub(super) fn now_in(inp: &OverrideInput, env: &PlanEnv) -> Vec<Resolved> {
    let Some(name) = WadName::parse(inp.wad) else { return Vec::new() };
    let mapped_from = name.locale.filter(|l| !l.eq_ignore_ascii_case(&env.locale));
    let played: HashSet<&str> = env.searched.iter().map(String::as_str).collect();
    let base = env.index.rel(&format!("{}.wad.client", name.stem));
    let same_games = |w: &str| match map_number(&name.stem) {
        Some(n) => WadName::parse(w).is_some_and(|x| map_number(&x.stem) == Some(n)),
        None => load_condition(env.index, w) == base.and_then(|b| load_condition(env.index, b)),
    };
    let holders = |(h, path): (u64, Option<String>)| -> Vec<Resolved> {
        let wads = env.owners(h).into_iter().filter(|w| played.contains(w) && same_games(w));
        wads.filter_map(|w| {
            let stock = env.index.toc(w).ok()?.get(h).copied()?;
            Some(Resolved {
                wad_rel: w.to_string(),
                path_hash: h,
                path: path.clone(),
                stock: Some(stock),
                mapped_from: mapped_from.clone(),
                twin: None,
            })
        })
        .collect()
    };
    let spellings = env.spellings(inp.path_hash, inp.path.map(norm_path).as_deref());
    spellings.into_iter().map(holders).find(|found| !found.is_empty()).unwrap_or_default()
}
