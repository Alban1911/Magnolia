//! The stock font slots no font of the installed languages needs, for a mod's fonts that do not fit where
//! they belong.

use super::claim::RefSets;
use super::harvest::for_each_bin;
use super::{stock_owners, Owner};
use crate::files::norm_path;
use crate::formats::propbin::{decode_object, BinField, BinValue, PropBin, KIND_FILE};
use crate::formats::wad::{self, is_locale_segment, TocEntry};
use crate::game::index::GameIndex;
use anyhow::{bail, Result};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};

/// A stock font slot that no BIN of the installed locales uses.
pub(super) struct FontSlot {
    pub(super) hash: u64,
    pub(super) path: String,
    pub(super) owners: Vec<Owner>,
}

/// TrueType / OpenType / collection magic.
pub(super) fn is_font(d: &[u8]) -> bool {
    d.starts_with(&[0x00, 0x01, 0x00, 0x00])
        || d.starts_with(b"OTTO")
        || d.starts_with(b"ttcf")
        || d.starts_with(b"true")
}

/// The WADs fonts live in and are configured from: `UI.wad.client`, `UI.<locale>.wad.client` and
/// `Bootstrap.*.wad.client` (Game-relative paths of those installed).
pub(super) fn font_family(index: &GameIndex, locale: &str) -> Vec<String> {
    index
        .wads()
        .iter()
        .filter(|w| {
            (w.name.stem == "ui" && w.name.locale.as_deref().is_none_or(|l| l.eq_ignore_ascii_case(locale)))
                || (w.name.stem.starts_with("bootstrap") && w.name.locale.is_none())
        })
        .map(|w| w.rel.clone())
        .collect()
}

/// Which font paths the installed locales may use, from the BINs of `wads`.
///
/// Every path string / `KIND_FILE` hash in a BIN is recorded with its *locale scope*: a struct (or
/// object) that has a string field holding a locale code (`ll_cc`, e.g. Riot's font config
/// entries `{ locale: "ja_jp", font: "ASSETS/UX/Fonts/SpiegelJa-Regular.ttf" }`), or a map value
/// whose key is a locale code, scopes everything inside it to that locale; anything else is
/// unscoped. A path is **used** when at least one of its occurrences is unscoped or scoped to an
/// installed locale (or the apply locale). BINs that cannot be decoded count every path string
/// they contain as used. Returns `(used hashes, plaintext of every recorded path)`.
fn font_usage(
    index: &GameIndex,
    wads: &[String],
    locales: &HashSet<String>,
) -> Result<(HashSet<u64>, HashMap<u64, String>)> {
    let per: Vec<(Vec<u64>, Vec<(u64, String)>)> = for_each_bin(index, wads, |_, bin| {
        let mut used = Vec::new();
        let mut names = Vec::new();
        let mut rec = |h: u64, name: Option<&str>, scope: Option<&str>| {
            if let Some(n) = name {
                names.push((h, n.to_string()));
            }
            if scope.is_none_or(|s| locales.contains(s)) {
                used.push(h);
            }
        };
        match PropBin::parse(bin) {
            Ok(pb) => {
                let mut ok = true;
                for (i, blob) in pb.objects.iter().enumerate() {
                    match decode_object(pb.classes[i], blob) {
                        Ok(o) => walk_fields(&o.fields, None, &mut rec),
                        Err(_) => ok = false,
                    }
                }
                for p in &pb.patches {
                    match p.decode() {
                        Ok((_, v)) => walk_value(&v, None, &mut rec),
                        Err(_) => ok = false,
                    }
                }
                for d in &pb.dependencies {
                    if let Ok(s) = std::str::from_utf8(d) {
                        let n = norm_path(s);
                        rec(wad::path_hash(&n), Some(&n), None);
                    }
                }
                if !ok {
                    for h in RefSets::of(bin).direct {
                        rec(h, None, None);
                    }
                }
            }
            Err(_) => {
                for h in RefSets::of(bin).direct {
                    rec(h, None, None);
                }
            }
        }
        (used, names)
    })?;
    let mut used = HashSet::new();
    let mut names = HashMap::new();
    for (u, n) in per {
        used.extend(u);
        for (h, s) in n {
            names.entry(h).or_insert(s);
        }
    }
    Ok((used, names))
}

fn locale_of(v: &BinValue) -> Option<String> {
    match v {
        BinValue::String(b) => {
            std::str::from_utf8(b).ok().filter(|s| is_locale_segment(s)).map(|s| s.to_ascii_lowercase())
        }
        _ => None,
    }
}

pub(super) fn walk_fields(
    fields: &[BinField],
    scope: Option<&str>,
    rec: &mut impl FnMut(u64, Option<&str>, Option<&str>),
) {
    let own = fields.iter().find_map(|f| locale_of(&f.value));
    let scope = own.as_deref().or(scope);
    for f in fields {
        walk_value(&f.value, scope, rec);
    }
}

fn walk_value(v: &BinValue, scope: Option<&str>, rec: &mut impl FnMut(u64, Option<&str>, Option<&str>)) {
    match v {
        BinValue::String(b) => {
            if let Ok(s) = std::str::from_utf8(b) {
                let n = norm_path(s);
                rec(wad::path_hash(&n), Some(&n), scope);
            }
        }
        BinValue::Fixed(KIND_FILE, b) if b.len() == 8 => {
            rec(u64::from_le_bytes(b[..8].try_into().unwrap()), None, scope)
        }
        BinValue::List(_, _, items) => items.iter().for_each(|it| walk_value(it, scope, rec)),
        BinValue::Option(_, Some(inner)) => walk_value(inner, scope, rec),
        BinValue::Map(_, _, pairs) => {
            for (k, val) in pairs {
                let ks = locale_of(k);
                let s = ks.as_deref().or(scope);
                walk_value(k, scope, rec);
                walk_value(val, s, rec);
            }
        }
        BinValue::Struct(_, Some(st)) => walk_fields(&st.fields, scope, rec),
        _ => {}
    }
}

/// Stock font entries (by magic) of the font family that no BIN of the installed locales uses
/// (see [`font_usage`]) and whose path is known from a BIN string. A slot whose hash also exists
/// outside the family is skipped. Refuses when a family WAD's stock content is not visible (a
/// mounted container): its BINs could use any font.
pub(super) fn unused_font_slots(
    index: &GameIndex,
    locale: &str,
    not_stock: &[String],
    mounted: &[String],
    taken: &HashSet<u64>,
) -> Result<Vec<FontSlot>> {
    let family = font_family(index, locale);
    if let Some(m) = family.iter().find(|r| mounted.iter().any(|x| x.eq_ignore_ascii_case(r))) {
        bail!(
            "cannot host fonts: {m} currently holds a mounted container, so which fonts its stock BINs use is unknown"
        );
    }
    let family: Vec<String> =
        family.into_iter().filter(|r| !not_stock.iter().any(|x| x.eq_ignore_ascii_case(r))).collect();
    let mut locales: HashSet<String> = index.installed_locales().iter().map(|l| l.to_ascii_lowercase()).collect();
    locales.insert(locale.to_ascii_lowercase());
    let (used, names) = font_usage(index, &family, &locales)?;
    let not_stock_refs: Vec<&str> = not_stock.iter().map(String::as_str).collect();
    let mut seen: HashSet<u64> = HashSet::new();
    let mut out = Vec::new();
    for rel in &family {
        let toc = index.toc(rel)?;
        let reader = index.reader(rel)?;
        let fonts: Vec<TocEntry> = toc
            .entries()
            .par_iter()
            .filter(|e| matches!(e.typ, wad::TYPE_RAW | wad::TYPE_ZSTD) && e.usz >= 12)
            .filter(|e| names.contains_key(&e.path_hash) && !used.contains(&e.path_hash))
            .filter(|e| reader.head(e, 4).is_ok_and(|h| is_font(&h)))
            .copied()
            .collect();
        for e in fonts {
            let h = e.path_hash;
            if taken.contains(&h) || !seen.insert(h) {
                continue;
            }
            let owners = stock_owners(index, h, &not_stock_refs);
            if owners.iter().any(|(rel, _)| !family.contains(rel)) {
                continue;
            }
            out.push(FontSlot { hash: h, path: names[&h].clone(), owners });
        }
    }
    out.sort_by_key(|s| (s.owners.iter().map(|(_, e)| e.usz).min().unwrap_or(0), s.hash));
    Ok(out)
}
