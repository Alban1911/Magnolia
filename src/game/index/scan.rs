//! What a file names: the paths, hashes and bank IDs in BINs, Wwise banks and other files.

use crate::formats::propbin::{decode_object, BinValue, PropBin, KIND_FILE, KIND_I64, KIND_U64};
use std::collections::HashSet;
use xxhash_rust::xxh64::xxh64;

/// The other banks a Wwise bank's HIRC Play actions load by ID (its own ID left out), as a
/// [`BinScan`] of `u64` IDs, all exact; `None` when there are none (or it is not a bank).
pub(super) fn scan_bank(data: &[u8]) -> Option<BinScan> {
    let own =
        (data.len() >= 16 && &data[..4] == b"BKHD").then(|| u32::from_le_bytes(data[12..16].try_into().unwrap()))?;
    let mut ids: Vec<u64> = crate::formats::propbin::bnk_referenced_bank_ids(data)
        .into_iter()
        .filter(|&i| i != own)
        .map(u64::from)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    (!ids.is_empty()).then(|| BinScan { exact: ids.clone(), refs: ids, deps: Vec::new(), complete: true })
}

/// Formats that never name another file: pixel data (`DDS `, `TEX\0`), Wwise banks and packages
/// (`BKHD`, `r3d2` wpk), meshes, skeletons and animations (`r3d2Mesh`, `r3d2sklt`, `r3d2anmd`,
/// `r3d2canm`, SKN `0x00112233`, SKL with its magic at offset 4): no entry of these formats in a whole
/// install holds the path of an installed file. Mapgeo (`OEGM`, lightmaps), `.luaobj` scripts (icons)
/// and the legacy particle files of `DATA.wad.client` do.
pub fn names_no_paths(head: &[u8]) -> bool {
    head.starts_with(b"DDS ")
        || head.starts_with(b"TEX\0")
        || head.starts_with(b"BKHD")
        || head.starts_with(b"r3d2")
        || head.starts_with(&[0x33, 0x22, 0x11, 0x00])
        || head.get(4..8) == Some(&[0xC3, 0x4F, 0xFD, 0x22][..])
}

/// Short description of a file format from its first bytes (for messages about the files that
/// name paths, see [`scan_fixed`]).
pub fn format_label(head: &[u8]) -> &'static str {
    if head.starts_with(b"\x1bLua") {
        "a compiled Lua script"
    } else if head.starts_with(b"OEGM") {
        "a map geometry file"
    } else if head.starts_with(b"PROP") || head.starts_with(b"PTCH") {
        "a BIN"
    } else {
        "a file that is not a BIN"
    }
}

/// The runs of printable ASCII bytes of `data`, in order.
fn printable_runs(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|b| !(0x20..0x7f).contains(b)).filter(|run| !run.is_empty())
}

/// The spelling `data` (a file [`scan_fixed`] reads) uses for one of `keys`, if any.
pub fn fixed_spelling(data: &[u8], keys: &[u64]) -> Option<String> {
    for run in printable_runs(data) {
        for k in 0..run.len().min(4) {
            let mut exact = HashSet::new();
            register_path(&run[k..], &mut exact, &mut HashSet::new());
            if keys.iter().any(|h| exact.contains(h)) {
                return Some(String::from_utf8_lossy(&run[k..]).into_owned());
            }
        }
    }
    None
}

/// What a file that is neither a BIN nor a bank names: every run of printable bytes that contains a
/// separator and a `.`, hashed like a BIN string (lowercase, `/`), from its start and from each of
/// its next three bytes (a length prefix may be printable). `None` when it names nothing path-like.
pub fn scan_fixed(data: &[u8]) -> Option<BinScan> {
    let mut exact: HashSet<u64> = HashSet::new();
    let mut implicit: HashSet<u64> = HashSet::new();
    for run in printable_runs(data) {
        if run.len() >= 5 && run.iter().any(|&b| b == b'/' || b == b'\\') && run.contains(&b'.') {
            for k in 0..run.len().min(4) {
                register_path(&run[k..], &mut exact, &mut implicit);
            }
        }
    }
    (!exact.is_empty()).then(|| BinScan::new(exact, implicit, Vec::new(), true))
}

/// Hashes a BIN may reference ([`BinScan::refs`]) and its dependency strings.
pub fn bin_reference_hashes(bin: &[u8]) -> (Vec<u64>, Vec<String>) {
    let s = scan_bin(bin);
    (s.refs, s.deps)
}

/// Every way a BIN names files ([`scan_bin`]).
#[derive(Debug, Clone, Default)]
pub struct BinScan {
    /// Hashes the BIN names exactly, sorted: every string value and dependency link that contains
    /// `/`, `\` or `.` (any length, any bytes, any case), hashed lowercase with `/` separators, and
    /// its `.dds`/`.tex` twin (the loader serves either); every `KIND_FILE` value; every 8-byte
    /// HASH or 8-byte integer value (a path hash stored as a value). A listed hash names a file
    /// when one has that path hash (other strings and integers match nothing).
    pub exact: Vec<u64>,
    /// `exact` plus the names the game derives from them without spelling them (`2x_`/`4x_` file
    /// names, `_audio.bnk`/`_audio.wpk` siblings of an `_events.bnk`), sorted.
    pub refs: Vec<u64>,
    /// Dependency (link) paths as written (empty if the BIN can't be parsed).
    pub deps: Vec<String>,
    /// False when part of the BIN could not be decoded: its strings there come from a raw scan of
    /// u16-prefixed strings and its hash-typed values are unknown.
    pub complete: bool,
}

impl BinScan {
    fn new(exact: HashSet<u64>, implicit: HashSet<u64>, deps: Vec<String>, complete: bool) -> BinScan {
        let mut refs: Vec<u64> = exact.union(&implicit).copied().collect();
        refs.sort_unstable();
        let mut exact: Vec<u64> = exact.into_iter().collect();
        exact.sort_unstable();
        BinScan { exact, refs, deps, complete }
    }
}

/// `s` lowercase (ASCII) with `/` separators: the spelling the game hashes.
pub(crate) fn path_key_bytes(s: &[u8]) -> Vec<u8> {
    s.iter().map(|&b| if b == b'\\' { b'/' } else { b.to_ascii_lowercase() }).collect()
}

/// The `.dds`/`.tex` twin of a lowercase texture path (the loader serves either).
pub(crate) fn texture_twin(path: &str) -> Option<String> {
    path.strip_suffix(".dds")
        .map(|stem| format!("{stem}.tex"))
        .or_else(|| path.strip_suffix(".tex").map(|stem| format!("{stem}.dds")))
}

/// True for a string value that may be a path (see [`BinScan::exact`]).
fn path_like(s: &[u8]) -> bool {
    !s.is_empty() && s.iter().any(|&b| b == b'/' || b == b'\\' || b == b'.')
}

/// Add the hashes of a path-like string to `exact` (itself, its texture twin) and `implicit`
/// (resolution variants, bank siblings).
fn register_path(raw: &[u8], exact: &mut HashSet<u64>, implicit: &mut HashSet<u64>) {
    let n = path_key_bytes(raw);
    exact.insert(xxh64(&n, 0));
    let Ok(s) = std::str::from_utf8(&n) else { return };
    let twin = texture_twin(s);
    for c in std::iter::once(s.to_string()).chain(twin.clone()) {
        if let Some((dir, fname)) = c.rsplit_once('/') {
            for pfx in ["2x_", "4x_"] {
                implicit.insert(xxh64(format!("{dir}/{pfx}{fname}").as_bytes(), 0));
            }
        }
    }
    if let Some(t) = twin {
        exact.insert(xxh64(t.as_bytes(), 0));
    }
    if let Some(base) = s.strip_suffix("_events.bnk") {
        for suf in ["_audio.bnk", "_audio.wpk"] {
            implicit.insert(xxh64(format!("{base}{suf}").as_bytes(), 0));
        }
    }
}

/// Every hash a path written in a file or a `game_data.yaml` edit names: its own, and those the game
/// derives from it (texture twin, `2x_`/`4x_`, bank siblings).
pub fn path_names(path: &str) -> Vec<u64> {
    let mut exact = HashSet::new();
    let mut implicit = HashSet::new();
    if path_like(path.as_bytes()) {
        register_path(path.as_bytes(), &mut exact, &mut implicit);
    }
    exact.extend(implicit);
    exact.into_iter().collect()
}

fn scan_value(v: &BinValue, exact: &mut HashSet<u64>, implicit: &mut HashSet<u64>) {
    match v {
        BinValue::String(b) if path_like(b) => register_path(b, exact, implicit),
        BinValue::Fixed(k, b) if b.len() == 8 && matches!(*k, KIND_FILE | KIND_I64 | KIND_U64) => {
            exact.insert(u64::from_le_bytes(b[..8].try_into().unwrap()));
        }
        BinValue::Hash(b) if b.len() == 8 => {
            exact.insert(u64::from_le_bytes(b[..8].try_into().unwrap()));
        }
        BinValue::List(_, _, items) => items.iter().for_each(|i| scan_value(i, exact, implicit)),
        BinValue::Option(_, Some(i)) => scan_value(i, exact, implicit),
        BinValue::Map(_, _, pairs) => pairs.iter().for_each(|(k, x)| {
            scan_value(k, exact, implicit);
            scan_value(x, exact, implicit);
        }),
        BinValue::Struct(_, Some(st)) => st.fields.iter().for_each(|f| scan_value(&f.value, exact, implicit)),
        _ => {}
    }
}

/// Raw fallback for bytes that cannot be decoded: every u16-prefixed byte string that is
/// [`path_like`] and contains a separator.
fn scan_raw_strings(data: &[u8], exact: &mut HashSet<u64>, implicit: &mut HashSet<u64>) {
    for off in 0..data.len().saturating_sub(2) {
        let len = u16::from_le_bytes([data[off], data[off + 1]]) as usize;
        if len == 0 || off + 2 + len > data.len() {
            continue;
        }
        let s = &data[off + 2..off + 2 + len];
        if s.iter().any(|&b| b == b'/' || b == b'\\') && !s.contains(&0) {
            register_path(s, exact, implicit);
        }
    }
}

/// Everything a BIN names ([`BinScan`]): decoded through `PropBin` (objects, PTCH patches,
/// dependencies), with a raw string scan for what cannot be decoded.
pub fn scan_bin(bin: &[u8]) -> BinScan {
    let mut exact: HashSet<u64> = HashSet::new();
    let mut implicit: HashSet<u64> = HashSet::new();
    let mut complete = true;
    let mut deps: Vec<String> = Vec::new();
    match PropBin::parse(bin) {
        Ok(pb) => {
            for d in &pb.dependencies {
                register_path(d, &mut exact, &mut implicit);
                deps.push(String::from_utf8_lossy(d).into_owned());
            }
            for (i, blob) in pb.objects.iter().enumerate() {
                match decode_object(pb.classes[i], blob) {
                    Ok(o) => o.fields.iter().for_each(|f| scan_value(&f.value, &mut exact, &mut implicit)),
                    Err(_) => {
                        complete = false;
                        scan_raw_strings(blob, &mut exact, &mut implicit);
                    }
                }
            }
            for p in &pb.patches {
                match p.decode() {
                    Ok((_, v)) => scan_value(&v, &mut exact, &mut implicit),
                    Err(_) => {
                        complete = false;
                        scan_raw_strings(&p.body, &mut exact, &mut implicit);
                    }
                }
            }
        }
        Err(_) => {
            complete = false;
            scan_raw_strings(bin, &mut exact, &mut implicit);
        }
    }
    BinScan::new(exact, implicit, deps, complete)
}
