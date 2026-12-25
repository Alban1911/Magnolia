//! The index on small fake installs, and on the real one (ignored tests).

use super::ref_cache::{decode_refs, encode_refs};
use super::refs::{BinRefs, WadRefs};
use super::scan::{scan_bank, BinScan};
use super::test_support::real_game_dir;
use super::*;
use crate::formats::propbin::{PropBin, KIND_U64};
use std::time::Instant;
use xxhash_rust::xxh64::xxh64;

fn fake_install(root: &Path) {
    let fin = root.join("DATA").join("FINAL");
    for d in ["Champions", "Maps/Shipping", "Localized"] {
        std::fs::create_dir_all(fin.join(d)).unwrap();
    }
    // Minimal valid v3.4 WADs, each with one entry whose hash encodes the file.
    let mk = |p: PathBuf, hashes: &[u64]| {
        let mut out = vec![0u8; wad::V3_HEADER_LEN];
        out[0..4].copy_from_slice(&[b'R', b'W', 3, 4]);
        out[268..272].copy_from_slice(&(hashes.len() as u32).to_le_bytes());
        for h in hashes {
            let mut e = [0u8; 32];
            e[0..8].copy_from_slice(&h.to_le_bytes());
            out.extend_from_slice(&e);
        }
        std::fs::write(p, out).unwrap();
    };
    mk(fin.join("UI.wad.client"), &[1, 2]);
    mk(fin.join("UI.fr_FR.wad.client"), &[3]);
    mk(fin.join("Champions/Ahri.wad.client"), &[2, 10]);
    mk(fin.join("Champions/Ahri.fr_FR.wad.client"), &[11]);
    mk(fin.join("Champions/Zed.wad.client"), &[10, 12]);
    mk(fin.join("Champions/Zed.fr_FR.wad.client"), &[13]);
    mk(fin.join("Maps/Shipping/Map11.wad.client"), &[20]);
    mk(fin.join("Maps/Shipping/Map11.en_US.wad.client"), &[21]);
    mk(fin.join("Localized/Global.fr_FR.wad.client"), &[22]);
    std::fs::write(root.join("content-metadata.json"), br#"{"version": "99.1.2+test"}"#).unwrap();
}

#[test]
fn index_fake_install() {
    let root = std::env::temp_dir().join(format!("magnolia_gi_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    fake_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    assert_eq!(gi.wads().len(), 9);
    assert_eq!(gi.rel("ahri.FR_fr.wad.client"), Some("DATA/FINAL/Champions/Ahri.fr_FR.wad.client"));
    assert_eq!(
        gi.rel("DATA\\FINAL\\maps\\shipping\\map11.wad.client"),
        Some("DATA/FINAL/Maps/Shipping/Map11.wad.client")
    );
    assert!(gi.abs(gi.rel("zed.wad.client").unwrap()).is_file());
    assert!(gi.is_champion_wad("Ahri.wad.client"));
    assert!(!gi.is_champion_wad("Ahri.fr_FR.wad.client"));
    assert!(!gi.is_champion_wad("UI.wad.client"));
    assert_eq!(gi.champion_of("Ahri.fr_FR.wad.client"), Some("ahri"));
    assert_eq!(gi.champion_names(), vec!["ahri".to_string(), "zed".to_string()]);
    assert_eq!(gi.installed_locales(), vec!["en_US".to_string(), "fr_FR".to_string()]);
    assert_eq!(gi.detect_locale().as_deref(), Some("fr_FR"));
    assert!(gi.fingerprint().starts_with("99.1.2+test#"), "{}", gi.fingerprint());

    assert_eq!(gi.owners_of(10), vec!["DATA/FINAL/Champions/Ahri.wad.client", "DATA/FINAL/Champions/Zed.wad.client"]);
    assert_eq!(gi.owners_of(2), vec!["DATA/FINAL/Champions/Ahri.wad.client", "DATA/FINAL/UI.wad.client"]);
    assert_eq!(gi.owners_of_excluding(2, &["ui.wad.client"]), vec!["DATA/FINAL/Champions/Ahri.wad.client"]);
    assert!(gi.owners_of(999).is_empty());
    let owned: Vec<usize> = [1, 2, 3, 10, 11, 12, 13, 20, 21, 22].iter().map(|&h| gi.owners_of(h).len()).collect();
    assert_eq!(owned, [1, 2, 1, 2, 1, 1, 1, 1, 1, 1]);
    assert!(gi.unreadable_wads().is_empty());
    assert_eq!(gi.toc("Zed.wad.client").unwrap().len(), 2);

    // Fingerprint is stable when a WAD's bytes change (e.g. a Magnolia mount) ...
    let fp = gi.fingerprint().to_string();
    std::fs::write(root.join("DATA/FINAL/UI.fr_FR.wad.client"), {
        let mut v = std::fs::read(root.join("DATA/FINAL/UI.wad.client")).unwrap();
        v.extend_from_slice(&[0u8; 100]);
        v
    })
    .unwrap();
    assert_eq!(GameIndex::build(&root).unwrap().fingerprint(), fp);
    // ... and changes when Riot's version metadata changes.
    std::fs::write(root.join("content-metadata.json"), br#"{"version": "99.2.0+test"}"#).unwrap();
    assert_ne!(GameIndex::build(&root).unwrap().fingerprint(), fp);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn bin_reference_hashes_variants() {
    let mut pb = PropBin {
        version: 3,
        dependencies: vec![b"Data/Linked.bin".to_vec()],
        classes: vec![],
        objects: vec![],
        ..Default::default()
    };
    // One object with a STRING field holding a .tex path.
    let path = b"assets/foo/bar.tex";
    let mut blob = Vec::new();
    blob.extend_from_slice(&0x1111u32.to_le_bytes());
    blob.extend_from_slice(&1u16.to_le_bytes());
    blob.extend_from_slice(&0x2222u32.to_le_bytes());
    blob.push(crate::formats::propbin::KIND_STRING);
    blob.extend_from_slice(&(path.len() as u16).to_le_bytes());
    blob.extend_from_slice(path);
    pb.classes.push(0x3333);
    pb.objects.push(blob);
    let (refs, deps) = bin_reference_hashes(&pb.to_bytes());
    assert_eq!(deps, vec!["Data/Linked.bin".to_string()]);
    for p in ["assets/foo/bar.tex", "assets/foo/bar.dds", "data/linked.bin", "assets/foo/2x_bar.tex"] {
        assert!(refs.binary_search(&xxh64(p.as_bytes(), 0)).is_ok(), "{p}");
    }
}

#[test]
fn scanner_sees_every_form_and_cache_round_trips() {
    // Backslashes, mixed case, > 260 bytes, non-ASCII, 8-byte HASH / U64 values, links.
    let long = format!("ASSETS\\{}\\X.TEX", "d".repeat(300));
    let str_obj = |s: &[u8]| {
        let mut blob = Vec::new();
        blob.extend_from_slice(&0x1111u32.to_le_bytes());
        blob.extend_from_slice(&1u16.to_le_bytes());
        blob.extend_from_slice(&0x2222u32.to_le_bytes());
        blob.push(crate::formats::propbin::KIND_STRING);
        blob.extend_from_slice(&(s.len() as u16).to_le_bytes());
        blob.extend_from_slice(s);
        blob
    };
    let u64_obj = {
        let mut blob = Vec::new();
        blob.extend_from_slice(&0x1112u32.to_le_bytes());
        blob.extend_from_slice(&1u16.to_le_bytes());
        blob.extend_from_slice(&0x2223u32.to_le_bytes());
        blob.push(KIND_U64);
        blob.extend_from_slice(&xxh64(b"assets/by/hash.dds", 0).to_le_bytes());
        blob
    };
    let pb = PropBin {
        dependencies: vec![b"DATA/Linked.bin".to_vec()],
        classes: vec![1, 2, 3, 4],
        objects: vec![
            str_obj(long.as_bytes()),
            str_obj("assets/caf\u{e9}/y.dds".as_bytes()),
            str_obj(b"ASSETS\\UX\\Z.tex"),
            u64_obj,
        ],
        ..Default::default()
    };
    let s = scan_bin(&pb.to_bytes());
    assert!(s.complete);
    let long_norm = long.replace('\\', "/").to_ascii_lowercase();
    for p in [
        long_norm.as_str(),
        "assets/caf\u{e9}/y.dds",
        "assets/caf\u{e9}/y.tex",
        "assets/ux/z.tex",
        "assets/ux/z.dds",
        "data/linked.bin",
        "assets/by/hash.dds",
    ] {
        assert!(s.exact.binary_search(&xxh64(p.as_bytes(), 0)).is_ok(), "{p}");
    }
    assert!(s.exact.binary_search(&xxh64(b"assets/ux/2x_z.tex", 0)).is_err());
    assert!(s.refs.binary_search(&xxh64(b"assets/ux/2x_z.tex", 0)).is_ok());
    // Cache file round trip; a damaged file is ignored.
    let other = BinScan { exact: vec![5], refs: vec![4, 5], ..Default::default() };
    let refs = RefTable::new([(vec![9], other), (vec![12, 7], s.clone()), (vec![8], BinScan::default())]);
    let rows: Vec<BinRefs> = refs.iter().collect();
    assert_eq!(rows.iter().map(|r| r.bin_path_hash).collect::<Vec<_>>(), [7, 8, 9, 12]);
    for r in [&rows[0], &rows[3]] {
        assert!(r.refs == s.refs && r.complete);
        assert!(r.refs.iter().all(|h| r.names_exactly(*h) == s.exact.contains(h)));
        assert!(r.names_exactly(xxh64(b"assets/ux/z.tex", 0)) && !r.names_exactly(xxh64(b"assets/ux/2x_z.tex", 0)));
    }
    assert!(rows[1].refs.is_empty() && !rows[1].complete);
    assert!(rows[2].refs == [4, 5] && !rows[2].names_exactly(4) && rows[2].names_exactly(5));
    let refs = WadRefs {
        bins: refs,
        fixed: RefTable::default(),
        banks: RefTable::new([(vec![3], BinScan { refs: vec![1], ..Default::default() })]),
    };
    let enc = encode_refs(&refs);
    assert_eq!(decode_refs(&enc).unwrap(), refs);
    let mut bad = enc.clone();
    bad[20] ^= 1;
    assert!(decode_refs(&bad).is_none());
    // Non-BIN files: path strings in printable runs (a length prefix may be printable).
    let mut geo = b"OEGM\x11\x00\x00\x00".to_vec();
    geo.extend_from_slice(b"\x00\x1dASSETS/Maps/Lightmaps/A/1.tex\x00");
    let f = scan_fixed(&geo).unwrap();
    assert!(f.exact.binary_search(&xxh64(b"assets/maps/lightmaps/a/1.tex", 0)).is_ok());
    assert!(names_no_paths(b"TEX\0....") && names_no_paths(b"r3d2Mesh") && !names_no_paths(b"OEGM\x11\x00\x00\x00"));
}

/// What a WAD's files name is the same read ahead in large blocks as file by file, for every kind of file,
/// small and large, whatever they lie between.
#[test]
fn files_read_ahead_name_the_same() {
    use crate::planning::overrides::test_support::{bin_with_refs, fake_install, noise, tmp_root};
    let part = |id: &[u8], data: &[u8]| [id, &(data.len() as u32).to_le_bytes(), data].concat();
    // A bank whose one Play action names the bank 77, after the sounds.
    let bank = |sounds: usize| {
        let mut action = [1u32.to_le_bytes().as_slice(), &[3, 4], &9u32.to_le_bytes(), &[0, 0, 0, 4]].concat();
        action.extend_from_slice(&77u32.to_le_bytes());
        let hirc = [&1u32.to_le_bytes(), &[3][..], &(action.len() as u32).to_le_bytes(), &action].concat();
        let head = [134u32.to_le_bytes(), 5u32.to_le_bytes()].concat();
        [part(b"BKHD", &head), part(b"DATA", &noise(b"", sounds, 3)), part(b"HIRC", &hirc)].concat()
    };
    let map = |size: usize| {
        let mut geo = noise(b"OEGM", size, 5);
        geo.extend_from_slice(b"\x00\x1dASSETS/Maps/Lightmaps/A/1.tex\x00");
        geo
    };
    let (small, large) = (3000, 700_000);
    let files = vec![
        ("a.dds", 0, noise(b"DDS ", 2 << 20, 1)),
        ("a.bin", 3, bin_with_refs(&["assets/x.tex"], true)),
        ("small.bnk", 0, bank(small)),
        ("small.mapgeo", 3, map(small)),
        ("large.bnk", 0, bank(large)),
        ("packed.bnk", 3, bank(large)),
        ("large.mapgeo", 0, map(large)),
        ("b.dds", 0, noise(b"DDS ", 9 << 20, 2)),
        ("b.bin", 0, bin_with_refs(&["assets/y.tex"], false)),
    ];
    let root = tmp_root("read_ahead");
    let wad = "DATA/FINAL/Maps/Shipping/Map11.wad.client";
    fake_install(&root, &[(wad, files.clone())]);
    let gi = GameIndex::build(&root).unwrap();

    let refs = gi.wad_refs(gi.id_of(wad).unwrap()).unwrap();
    let names = |table: &RefTable, scan: &dyn Fn(&[u8]) -> Option<BinScan>, paths: &[&str]| {
        assert_eq!(table.iter().len(), paths.len());
        for path in paths {
            let data = &files.iter().find(|(p, ..)| p == path).unwrap().2;
            let row = table.iter().find(|r| r.bin_path_hash == wad::path_hash(path)).unwrap();
            assert!(!row.refs.is_empty() && row.refs == scan(data).unwrap().refs, "{path}");
        }
    };
    names(&refs.bins, &|d| Some(scan_bin(d)), &["a.bin", "b.bin"]);
    names(&refs.fixed, &scan_fixed, &["small.mapgeo", "large.mapgeo"]);
    names(&refs.banks, &scan_bank, &["small.bnk", "large.bnk", "packed.bnk"]);

    // The entries themselves, in the order asked for.
    let toc = gi.toc(wad).unwrap();
    let entries: Vec<TocEntry> = files.iter().rev().map(|(p, ..)| *toc.get(wad::path_hash(p)).unwrap()).collect();
    let read = gi.read_all(wad, &entries, |e, data| (e.path_hash, data.unwrap())).unwrap();
    assert!(read.into_iter().eq(files.into_iter().rev().map(|(p, _, data)| (wad::path_hash(p), data))));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "reads the real League install; run with --ignored --nocapture"]
fn real_install_index_and_owners() {
    let Some(gd) = real_game_dir() else {
        eprintln!("no League install found, skipping");
        return;
    };
    let t = Instant::now();
    let gi = GameIndex::build(&gd).unwrap();
    eprintln!("build: {} WADs in {:.1} ms", gi.wads().len(), t.elapsed().as_secs_f64() * 1e3);
    eprintln!("fingerprint: {}", gi.fingerprint());
    eprintln!("locales: {:?}, detected {:?}", gi.installed_locales(), gi.detect_locale());
    eprintln!("champions: {}", gi.champion_names().len());
    let t = Instant::now();
    let unreadable = gi.unreadable_wads();
    eprintln!("owner index: {} unreadable, built in {:.1} ms", unreadable.len(), t.elapsed().as_secs_f64() * 1e3);
    let t = Instant::now();
    let mut multi = 0usize;
    let toc = gi.toc("UI.wad.client").unwrap();
    for e in toc.iter() {
        if gi.owners_of(e.path_hash).len() > 1 {
            multi += 1;
        }
    }
    eprintln!(
        "{} owners_of lookups in {:.1} ms; {} UI.wad.client hashes also exist elsewhere",
        toc.len(),
        t.elapsed().as_secs_f64() * 1e3,
        multi
    );
    assert!(toc.iter().all(|e| !gi.owners_of(e.path_hash).is_empty()));
}

#[test]
#[ignore = "reads the real League install; run with --ignored --nocapture"]
fn real_install_bin_refs_timings() {
    let Some(gd) = real_game_dir() else {
        eprintln!("no League install found, skipping");
        return;
    };
    let gi = GameIndex::build(&gd).unwrap();
    let wads = std::env::var("MAGNOLIA_BINREF_WADS")
        .unwrap_or_else(|_| "Ahri.wad.client,UI.wad.client,Map11.wad.client".to_string());
    for w in wads.split(',') {
        let Some(rel) = gi.rel(w).map(str::to_string) else {
            eprintln!("{w}: not installed");
            continue;
        };
        let t = Instant::now();
        let toc = gi.toc(&rel).unwrap();
        let t_toc = t.elapsed();
        let t = Instant::now();
        let br = gi.bin_refs(&rel).unwrap();
        let el = t.elapsed();
        let nrefs: usize = br.iter().map(|b| b.refs.len()).sum();
        eprintln!(
            "{rel}: {} entries (TOC {:.1} ms), {} BINs, {} refs, bin_refs in {:.2} s",
            toc.len(),
            t_toc.as_secs_f64() * 1e3,
            br.iter().len(),
            nrefs,
            el.as_secs_f64()
        );
        let t = Instant::now();
        let _ = gi.bin_refs(&rel).unwrap();
        eprintln!("  cached call: {:.3} ms", t.elapsed().as_secs_f64() * 1e3);
        // Every BIN referenced by a dependency of another BIN in the same WAD is found.
        let targets: HashSet<u64> = br.iter().take(50).map(|b| b.bin_path_hash).collect();
        let t = Instant::now();
        let hits = gi.bins_referencing(&[rel.as_str()], &targets).unwrap();
        eprintln!(
            "  bins_referencing({} targets) -> {} BINs in {:.1} ms",
            targets.len(),
            hits.len(),
            t.elapsed().as_secs_f64() * 1e3
        );
    }
}
