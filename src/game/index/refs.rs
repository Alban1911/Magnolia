//! What the files of each installed WAD reference: a table per WAD, computed once
//! ([`super::ref_cache`] keeps it between runs), and the queries over it.

use super::ahead::reads;
use super::reader::WadReader;
use super::scan::{names_no_paths, scan_bank, scan_bin, scan_fixed, BinScan};
use super::GameIndex;
use crate::formats::wad::{self, ReadAt, TocEntry};
use crate::log;
use crate::progress::Progress;
use anyhow::{Context, Result};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

/// Of an entry larger than this only the start is read ahead: it is most likely a picture or a sound.
const LARGE: u32 = 256 << 10;

/// The kinds of files that name others.
#[derive(Clone, Copy)]
enum RefKind {
    /// PROP/PTCH BINs ([`scan_bin`]).
    Bins,
    /// Files that are neither BINs nor of a format that never names paths ([`names_no_paths`]) and
    /// that name installed-style paths ([`scan_fixed`]): mapgeo lightmaps, `.luaobj` scripts, legacy
    /// particle files. The game loads those names as they are: such a file cannot be rewritten.
    Fixed,
    /// Wwise banks whose HIRC Play actions load other banks by ID ([`scan_bank`]).
    Banks,
}

/// What the files of one WAD name, by kind of file ([`RefKind`]).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct WadRefs {
    pub(super) bins: RefTable,
    pub(super) fixed: RefTable,
    pub(super) banks: RefTable,
}

/// What the files of one kind in one WAD reference: in flat arrays, as an install has over 10 million
/// references. Files with the same data share theirs.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RefTable {
    /// Sorted by path hash.
    pub(super) files: Vec<RefRow>,
    pub(super) refs: Vec<u64>,
    /// Bit `i` set when `refs[i]` is named exactly.
    pub(super) exact: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RefRow {
    pub(super) path_hash: u64,
    /// Its references: `refs[start..start + len]`.
    pub(super) start: u32,
    pub(super) len: u32,
    pub(super) complete: bool,
}

impl RefTable {
    /// The files `(path hashes with the same data, what it names)`.
    pub(super) fn new(files: impl IntoIterator<Item = (Vec<u64>, BinScan)>) -> RefTable {
        let mut t = RefTable::default();
        for (hashes, s) in files {
            let (start, len) = (t.refs.len() as u32, s.refs.len() as u32);
            t.exact.resize((t.refs.len() + s.refs.len()).div_ceil(64), 0);
            for (i, r) in s.refs.iter().enumerate() {
                if s.exact.binary_search(r).is_ok() {
                    let i = start as usize + i;
                    t.exact[i / 64] |= 1 << (i % 64);
                }
            }
            t.refs.extend_from_slice(&s.refs);
            t.files.extend(hashes.into_iter().map(|path_hash| RefRow { path_hash, start, len, complete: s.complete }));
        }
        t.files.sort_by_key(|f| f.path_hash);
        t.files.shrink_to_fit();
        t.refs.shrink_to_fit();
        t.exact.shrink_to_fit();
        t
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The files, by path hash.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = BinRefs<'_>> + Clone {
        self.files.iter().map(|f| BinRefs {
            bin_path_hash: f.path_hash,
            refs: &self.refs[f.start as usize..(f.start + f.len) as usize],
            complete: f.complete,
            exact: (&self.exact, f.start as usize),
        })
    }
}

/// What one stock file references.
#[derive(Debug, Clone, Copy)]
pub struct BinRefs<'a> {
    /// Path hash of the file itself.
    pub bin_path_hash: u64,
    /// Sorted hashes the file may reference ([`BinScan::refs`]): what it names exactly plus the
    /// names the game derives from those (`2x_`/`4x_`, bank siblings). A listed hash is not
    /// guaranteed to be a real reference (over-inclusion is harmless for "which BINs must be
    /// rewritten" and makes "no BIN names it" conservative).
    pub refs: &'a [u64],
    /// False when part of the file could not be decoded ([`BinScan::complete`]).
    pub complete: bool,
    /// [`RefTable::exact`] and where `refs` starts in it.
    exact: (&'a [u64], usize),
}

impl BinRefs<'_> {
    /// True when the file names `h` exactly (not only through a derived name).
    pub fn names_exactly(&self, h: u64) -> bool {
        self.refs.binary_search(&h).is_ok_and(|i| {
            let i = self.exact.1 + i;
            self.exact.0[i / 64] & (1 << (i % 64)) != 0
        })
    }
}

/// A stock BIN (or another file that names paths) that references at least one of the requested hashes.
#[derive(Debug, Clone)]
pub struct StockBinRef {
    /// Game-relative path of the WAD holding the BIN.
    pub wad_rel: String,
    /// Path hash of the BIN.
    pub bin_path_hash: u64,
    /// TOC entry of the BIN in that WAD.
    pub toc_entry: TocEntry,
    /// The requested hashes this BIN references (sorted), derived names included.
    pub matched: Vec<u64>,
    /// The subset of `matched` the BIN names exactly (see [`BinRefs::names_exactly`]).
    pub exact: Vec<u64>,
    /// False when part of the BIN could not be decoded (see [`BinScan::complete`]).
    pub complete: bool,
}

impl GameIndex {
    /// For every PROP/PTCH BIN in `wad`, what it references (computed once per WAD with rayon,
    /// then cached in memory and in the reference cache folder, see [`super::ref_cache`]). BINs are
    /// found by sniffing the first decoded bytes of every entry, so no path names are needed. An
    /// entry that cannot be read is an error (its references would be unknown).
    pub fn bin_refs(&self, wad: &str) -> Result<&RefTable> {
        Ok(&self.wad_refs(self.id_or_err(wad)?)?.bins)
    }

    pub(super) fn wad_refs(&self, id: u16) -> Result<&WadRefs> {
        let slot = &self.refs[id as usize];
        if let Some(v) = slot.get() {
            return Ok(v);
        }
        // Outside `get_or_init`, as in `GameIndex::owner_index`.
        let v = self.cached_refs(id)?;
        Ok(slot.get_or_init(|| v))
    }

    /// Read what the files of `wads` name, for the first time and after each update of the game most of an
    /// install: the page shows how far it is. A WAD that can't be read is told by who asks for it next.
    pub(crate) fn read_refs(&self, wads: &[&str]) {
        let mut todo: Vec<u16> = wads.iter().filter_map(|w| self.id_of(w)).collect();
        todo.sort_unstable();
        todo.dedup();
        todo.retain(|&id| self.refs[id as usize].get().is_none());
        let size = |id: u16| self.wads[id as usize].size;
        let progress = Progress::start("Reading the game's files", todo.iter().map(|&id| size(id)).sum());
        log::info("reading the game's files: first use, or the game was updated");
        let start = Instant::now();
        todo.par_iter().for_each(|&id| {
            let _ = self.wad_refs(id);
            progress.add(size(id));
        });
        log::info(format!("read the game's files in {:.0} s", start.elapsed().as_secs_f64()));
    }

    /// Stock BINs in `wads` that reference at least one hash of `targets` (WADs scanned in
    /// parallel; per-WAD results come from the [`GameIndex::bin_refs`] cache). Sorted by WAD
    /// path then BIN hash.
    pub fn bins_referencing(&self, wads: &[&str], targets: &HashSet<u64>) -> Result<Vec<StockBinRef>> {
        self.referencing(RefKind::Bins, wads, targets)
    }

    /// Files of `wads` other than BINs that name at least one hash of `targets` ([`RefKind::Fixed`]), in
    /// the same form as [`GameIndex::bins_referencing`].
    pub fn files_naming(&self, wads: &[&str], targets: &HashSet<u64>) -> Result<Vec<StockBinRef>> {
        self.referencing(RefKind::Fixed, wads, targets)
    }

    /// Stock banks of `wads` that load at least one of the bank `ids` by ID, in the form of
    /// [`GameIndex::bins_referencing`] (`matched` = `exact` = the IDs, as `u64`).
    pub fn banks_referencing(&self, wads: &[&str], ids: &HashSet<u32>) -> Result<Vec<StockBinRef>> {
        let targets: HashSet<u64> = ids.iter().map(|&i| i as u64).collect();
        self.referencing(RefKind::Banks, wads, &targets)
    }

    fn referencing(&self, kind: RefKind, wads: &[&str], targets: &HashSet<u64>) -> Result<Vec<StockBinRef>> {
        let ids: Vec<u16> = wads.iter().map(|w| self.id_or_err(w)).collect::<Result<_>>()?;
        let per: Vec<Result<Vec<StockBinRef>>> = ids
            .par_iter()
            .map(|&id| {
                let refs = self.wad_refs(id)?;
                let refs = match kind {
                    RefKind::Bins => &refs.bins,
                    RefKind::Fixed => &refs.fixed,
                    RefKind::Banks => &refs.banks,
                };
                let toc = self.toc_id(id)?;
                let rel = &self.wads[id as usize].rel;
                let mut out = Vec::new();
                for b in refs.iter() {
                    let matched: Vec<u64> = if targets.len() < b.refs.len() {
                        let mut m: Vec<u64> =
                            targets.iter().copied().filter(|h| b.refs.binary_search(h).is_ok()).collect();
                        m.sort_unstable();
                        m
                    } else {
                        b.refs.iter().copied().filter(|h| targets.contains(h)).collect()
                    };
                    if matched.is_empty() {
                        continue;
                    }
                    if let Some(e) = toc.get(b.bin_path_hash) {
                        let exact = matched.iter().copied().filter(|h| b.names_exactly(*h)).collect();
                        out.push(StockBinRef {
                            wad_rel: rel.clone(),
                            bin_path_hash: b.bin_path_hash,
                            toc_entry: *e,
                            matched,
                            exact,
                            complete: b.complete,
                        });
                    }
                }
                Ok(out)
            })
            .collect();
        let mut all = Vec::new();
        for r in per {
            all.extend(r?);
        }
        all.sort_by(|a, b| {
            a.wad_rel
                .to_ascii_lowercase()
                .cmp(&b.wad_rel.to_ascii_lowercase())
                .then(a.bin_path_hash.cmp(&b.bin_path_hash))
        });
        Ok(all)
    }

    pub(super) fn compute_refs(&self, id: u16) -> Result<WadRefs> {
        let toc = self.toc_id(id)?;
        let reader = self.reader_id(id)?;
        // Entries sharing one chunk (same offset) hold the same bytes: decode once.
        let mut first_at: HashMap<u32, usize> = HashMap::new();
        let mut unique: Vec<(&TocEntry, Vec<u64>)> = Vec::new();
        for e in toc.iter() {
            if !matches!(e.typ, wad::TYPE_RAW | wad::TYPE_ZSTD | wad::TYPE_ZSTD_MULTI) || e.usz < 8 {
                continue;
            }
            match first_at.get(&e.off) {
                Some(&u) => unique[u].1.push(e.path_hash),
                None => {
                    first_at.insert(e.off, unique.len());
                    unique.push((e, vec![e.path_hash]));
                }
            }
        }
        unique.sort_unstable_by_key(|(e, _)| e.off);
        let wanted = |(e, _): &(&TocEntry, Vec<u64>)| {
            let size = if e.csz > LARGE { wad::HEAD_SIZE } else { e.csz };
            e.off as u64..e.off as u64 + size as u64
        };
        let scanned: Vec<Result<Option<(RefKind, BinScan)>>> = reads(unique.iter().map(wanted))
            .into_par_iter()
            .flat_map_iter(|(read, of)| {
                let ahead = reader.ahead(read);
                unique[of].iter().map(|(e, _)| scan(&reader, &ahead, e)).collect::<Vec<_>>()
            })
            .collect();
        let mut files: [Vec<(Vec<u64>, BinScan)>; 3] = Default::default();
        for ((e, hashes), s) in unique.into_iter().zip(scanned) {
            let s = s.with_context(|| {
                format!("scanning {:016x} of {} for references", e.path_hash, self.wads[id as usize].rel)
            })?;
            if let Some((kind, s)) = s {
                files[kind as usize].push((hashes, s));
            }
        }
        let [bins, fixed, banks] = files.map(RefTable::new);
        Ok(WadRefs { bins, fixed, banks })
    }
}

/// What the entry `e` names, if it is of a kind that does.
fn scan(reader: &WadReader, file: &impl ReadAt, e: &TocEntry) -> Result<Option<(RefKind, BinScan)>> {
    let head = reader.head_from(file, e, 8)?;
    Ok(if head.starts_with(b"PROP") || head.starts_with(b"PTCH") {
        Some((RefKind::Bins, scan_bin(&reader.entry_from(file, e)?)))
    } else if head.starts_with(b"BKHD") {
        scan_bank(&reader.bank_from(file, e)?).map(|s| (RefKind::Banks, s))
    } else if names_no_paths(&head) {
        None
    } else {
        scan_fixed(&reader.entry_from(file, e)?).map(|s| (RefKind::Fixed, s))
    })
}
