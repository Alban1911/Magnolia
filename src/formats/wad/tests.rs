use super::entry::{subchunk_toc_path, zstd_first_block};
use super::*;

/// A tiny v3.4 WAD with the given entries (hash, type, stored bytes).
fn v3_wad(entries: &[(u64, u8, &[u8])]) -> Vec<u8> {
    let mut out = vec![0u8; V3_HEADER_LEN];
    out[0..2].copy_from_slice(b"RW");
    out[2] = 3;
    out[3] = 4;
    out[268..272].copy_from_slice(&(entries.len() as u32).to_le_bytes());
    let toc_len = entries.len() * 32;
    let mut data_off = V3_HEADER_LEN + toc_len;
    let mut toc = Vec::new();
    let mut data = Vec::new();
    for (h, typ, stored) in entries {
        let usz = match *typ {
            TYPE_ZSTD | TYPE_ZSTD_MULTI => zstd::stream::decode_all(*stored).unwrap().len(),
            _ => stored.len(),
        };
        toc.extend_from_slice(&h.to_le_bytes());
        toc.extend_from_slice(&(data_off as u32).to_le_bytes());
        toc.extend_from_slice(&(stored.len() as u32).to_le_bytes());
        toc.extend_from_slice(&(usz as u32).to_le_bytes());
        let sub = if *typ == TYPE_ZSTD_MULTI { 2u8 } else { 0 };
        toc.push(typ | (sub << 4));
        toc.push(0);
        toc.extend_from_slice(&0u16.to_le_bytes());
        toc.extend_from_slice(&xxhash_rust::xxh3::xxh3_64(stored).to_le_bytes());
        data.extend_from_slice(stored);
        data_off += stored.len();
    }
    out.extend_from_slice(&toc);
    out.extend_from_slice(&data);
    out
}

#[test]
fn wad_name_parse() {
    let n = WadName::parse("Ahri.fr_FR.wad.client").unwrap();
    assert_eq!(n.file_lower, "ahri.fr_fr.wad.client");
    assert_eq!(n.stem, "ahri");
    assert_eq!(n.locale.as_deref(), Some("fr_FR"));
    let n = WadName::parse("DATA/FINAL/UI.ja_JP.wad.client").unwrap();
    assert_eq!(n.stem, "ui");
    assert_eq!(n.locale.as_deref(), Some("ja_JP"));
    let n = WadName::parse("map11.en_us.wad.client").unwrap();
    assert_eq!(n.locale.as_deref(), Some("en_US"));
    assert_eq!(n.locale_lower().as_deref(), Some("en_us"));
    let n = WadName::parse("ShaderCache.dx11.wad.client").unwrap();
    assert_eq!(n.stem, "shadercache.dx11");
    assert_eq!(n.locale, None);
    let n = WadName::parse("Bootstrap.windows.wad.client").unwrap();
    assert_eq!(n.locale, None);
    let n = WadName::parse("Kayn.wad").unwrap();
    assert_eq!(n.stem, "kayn");
    assert!(WadName::parse("notes.txt").is_none());
    assert!(WadName::parse(".wad.client").is_none());
    // A bare locale-looking name is a stem, not a locale.
    assert_eq!(WadName::parse("fr_FR.wad.client").unwrap().stem, "fr_fr");
}

#[test]
fn toc_and_entries_roundtrip() {
    let plain = b"hello raw entry".to_vec();
    let zdata = vec![7u8; 5000];
    let z = zstd::bulk::compress(&zdata, 3).unwrap();
    // Two concatenated frames as a type-4 entry.
    let mut multi = zstd::bulk::compress(b"first part ", 3).unwrap();
    multi.extend(zstd::bulk::compress(b"second part", 3).unwrap());
    let wad = v3_wad(&[(1, TYPE_RAW, &plain), (2, TYPE_ZSTD, &z), (3, TYPE_ZSTD_MULTI, &multi)]);

    let toc = Toc::parse(&wad).unwrap();
    assert_eq!(toc.version, (3, 4));
    assert_eq!(toc.len(), 3);
    let e1 = *toc.get(1).unwrap();
    assert_eq!(e1.typ, TYPE_RAW);
    let e3 = *toc.get(3).unwrap();
    assert_eq!(e3.subchunk_count, 2);

    let dir = std::env::temp_dir().join(format!("magnolia_wad_test_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("t.wad.client");
    std::fs::write(&p, &wad).unwrap();
    let toc2 = read_toc(&p).unwrap();
    assert_eq!(toc2.entries(), toc.entries());
    let f = File::open(&p).unwrap();
    assert_eq!(read_entry_from(&f, &e1, None).unwrap(), plain);
    assert_eq!(read_entry_from(&f, toc.get(2).unwrap(), None).unwrap(), zdata);
    assert_eq!(read_entry_from(&f, &e3, None).unwrap(), b"first part second part");
    assert_eq!(read_head_from(&f, toc.get(2).unwrap(), 4, None).unwrap(), vec![7u8; 4]);
    assert_eq!(read_head_from(&f, &e3, 5, None).unwrap(), b"first");
    assert_eq!(read_head_from(&f, &e1, 100, None).unwrap(), plain);

    // Raw subchunk inside a type-4 entry needs the subchunk table.
    let sub_a = zstd::bulk::compress(b"zstd-sub", 3).unwrap();
    let mut mixed = sub_a.clone();
    mixed.extend_from_slice(b"RAWRAW");
    let mut e = TocEntry {
        path_hash: 9,
        off: 0,
        csz: mixed.len() as u32,
        usz: 14,
        typ: TYPE_ZSTD_MULTI,
        subchunk_count: 2,
        duplicate: false,
        first_subchunk: 1,
        checksum: 0,
    };
    let table =
        vec![SubChunk { csz: 1, usz: 1 }, SubChunk { csz: sub_a.len() as u32, usz: 8 }, SubChunk { csz: 6, usz: 6 }];
    assert!(decode(&mixed, &e, None).is_err());
    assert_eq!(decode(&mixed, &e, Some(&table)).unwrap(), b"zstd-subRAWRAW");
    // Length mismatch is an error.
    e.usz = 15;
    assert!(decode(&mixed, &e, Some(&table)).is_err());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn unsupported_types_error_clearly() {
    let e = TocEntry {
        path_hash: 1,
        off: 0,
        csz: 4,
        usz: 4,
        typ: TYPE_GZIP,
        subchunk_count: 0,
        duplicate: false,
        first_subchunk: 0,
        checksum: 0,
    };
    let err = decode(b"abcd", &e, None).unwrap_err().to_string();
    assert!(err.contains("gzip"), "{err}");
    let e2 = TocEntry { typ: TYPE_LINK, ..e };
    assert!(decode(b"abcd", &e2, None).unwrap_err().to_string().contains("redirection"));
}

#[test]
fn v1_v2_headers() {
    // v1: header 12 B, entries 24 B.
    let mut v1 = vec![0u8; 12];
    v1[0..4].copy_from_slice(&[b'R', b'W', 1, 0]);
    v1[4..6].copy_from_slice(&12u16.to_le_bytes());
    v1[6..8].copy_from_slice(&24u16.to_le_bytes());
    v1[8..12].copy_from_slice(&1u32.to_le_bytes());
    let mut ent = Vec::new();
    ent.extend_from_slice(&0xABCDu64.to_le_bytes());
    ent.extend_from_slice(&36u32.to_le_bytes());
    ent.extend_from_slice(&3u32.to_le_bytes());
    ent.extend_from_slice(&3u32.to_le_bytes());
    ent.extend_from_slice(&[0, 0, 0, 0]);
    v1.extend_from_slice(&ent);
    let t = Toc::parse(&v1).unwrap();
    assert_eq!(t.version, (1, 0));
    assert_eq!(t.get(0xABCD).unwrap().off, 36);
    assert_eq!(t.get(0xABCD).unwrap().checksum, 0);

    // v2: count at 100, TOC at 104, entries 32 B.
    let mut v2 = vec![0u8; 104];
    v2[0..4].copy_from_slice(&[b'R', b'W', 2, 0]);
    v2[96..98].copy_from_slice(&104u16.to_le_bytes());
    v2[98..100].copy_from_slice(&32u16.to_le_bytes());
    v2[100..104].copy_from_slice(&1u32.to_le_bytes());
    let mut ent = Vec::new();
    ent.extend_from_slice(&0x1234u64.to_le_bytes());
    ent.extend_from_slice(&200u32.to_le_bytes());
    ent.extend_from_slice(&10u32.to_le_bytes());
    ent.extend_from_slice(&20u32.to_le_bytes());
    ent.extend_from_slice(&[3, 1, 0, 0]);
    ent.extend_from_slice(&0x55u64.to_le_bytes());
    v2.extend_from_slice(&ent);
    let t = Toc::parse(&v2).unwrap();
    let e = t.get(0x1234).unwrap();
    assert_eq!((e.typ, e.duplicate, e.checksum, e.subchunk_count), (TYPE_ZSTD, true, 0x55, 0));
    assert!(Toc::parse(b"XX\x03\x04").is_err());
}

#[test]
fn subchunk_toc_name() {
    assert_eq!(
        subchunk_toc_path("DATA/FINAL/Champions/Ahri.wad.client").as_deref(),
        Some("data/final/champions/ahri.wad.subchunktoc")
    );
    assert_eq!(subchunk_toc_path("x.bin"), None);
}

/// The start of a file is the same read alone or from the whole file, whatever its first block.
#[test]
fn heads_match_the_files() {
    let mixed: Vec<u8> = (0..700_000u32).map(|i| (i.wrapping_mul(2654435761) >> 21) as u8 & 0x3F).collect();
    let noise: Vec<u8> =
        (0..300_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8 ^ (i.wrapping_mul(i) >> 7) as u8).collect();
    let small = |n: usize| mixed[..n].to_vec();
    let mut samples: Vec<(Vec<u8>, bool)> = vec![
        (mixed.clone(), true),
        (noise, true),
        (vec![7u8; 400_000], true),
        (small(300), true),
        (small(70_000), true),
        (small(9), true),
        (vec![], false),
    ];
    samples.push(([b"PROP".to_vec(), mixed.clone()].concat(), true));
    let dir = std::env::temp_dir().join(format!("magnolia_heads_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("chunk");
    let check = |stored: &[u8], data: &[u8]| {
        std::fs::write(&path, [b"before".as_slice(), stored, b"after"].concat()).unwrap();
        let f = File::open(&path).unwrap();
        let e = TocEntry {
            path_hash: 1,
            off: 6,
            csz: stored.len() as u32,
            usz: data.len() as u32,
            typ: TYPE_ZSTD,
            subchunk_count: 0,
            duplicate: false,
            first_subchunk: 0,
            checksum: 0,
        };
        for n in [1, 8, 160, 200_000] {
            assert_eq!(
                read_head_from(&f, &e, n, None).unwrap(),
                data[..n.min(data.len())],
                "{} B, first {n}",
                data.len()
            );
        }
    };
    for (data, quick) in &samples {
        for level in [1, 3, 19] {
            let frame = zstd::bulk::compress(data, level).unwrap();
            assert_eq!(
                zstd_first_block(&frame).is_some_and(|b| b.is_ok_and(|b| !b.is_empty() && data.starts_with(&b))),
                *quick,
                "{} B at {level}",
                data.len()
            );
            check(&frame, data);
            // Without its content size, with a checksum, and with a skippable frame after or before it.
            let mut c = zstd::bulk::Compressor::new(level).unwrap();
            c.include_contentsize(false).unwrap();
            c.include_checksum(true).unwrap();
            let bare = c.compress(data).unwrap();
            check(&bare, data);
            let skip = [&[0x50, 0x2A, 0x4D, 0x18, 3, 0, 0, 0, 1, 2, 3][..]].concat();
            check(&[bare.clone(), skip.clone()].concat(), data);
            check(&[skip, bare].concat(), data);
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
