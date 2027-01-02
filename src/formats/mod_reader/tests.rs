use super::embedded::*;
use super::limits::*;
use super::*;
use std::io::Write;

/// Stored form of one synthetic entry: (path hash, type byte, stored bytes, uncompressed size)
type RawEntry = (u64, u8, Vec<u8>, usize);

fn payload(seed: u8, n: usize) -> Vec<u8> {
    // Compressible but not trivial
    (0..n).map(|i| seed.wrapping_add((i / 7) as u8) ^ (i % 3) as u8).collect()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn zstd1(data: &[u8]) -> Vec<u8> {
    zstd::bulk::compress(data, 3).unwrap()
}

/// The four storage kinds: raw, gzip, zstd, and subchunked zstd (two zstd frames around a
/// stored raw subchunk, as Riot writes subchunks that do not compress).
fn sample_entries(with_gzip: bool, with_zstd: bool) -> (Vec<RawEntry>, Vec<(u64, Vec<u8>)>) {
    let mut raw = Vec::new();
    let mut expect = Vec::new();
    let a = payload(1, 300);
    raw.push((0x1111_0000_0000_0001, 0u8, a.clone(), a.len()));
    expect.push((0x1111_0000_0000_0001, a));
    if with_gzip {
        let b = payload(2, 5000);
        raw.push((0x2222_0000_0000_0002, 1u8, gzip(&b), b.len()));
        expect.push((0x2222_0000_0000_0002, b));
    }
    if with_zstd {
        let c = payload(3, 7000);
        raw.push((0x3333_0000_0000_0003, 3u8, zstd1(&c), c.len()));
        expect.push((0x3333_0000_0000_0003, c));

        let (p1, p2, p3) = (payload(4, 4096), vec![0xA5u8, 0x00, 0x13, 0x77, 0x28], payload(5, 3000));
        let mut stored = zstd1(&p1);
        stored.extend_from_slice(&p2); // stored (uncompressed) subchunk
        stored.extend_from_slice(&zstd1(&p3));
        let full = [p1, p2, p3].concat();
        // high nibble = subchunk count, as in v3.x type bytes
        raw.push((0x4444_0000_0000_0004, 0x34u8, stored, full.len()));
        expect.push((0x4444_0000_0000_0004, full));
    }
    (raw, expect)
}

fn build_wad(maj: u8, min: u8, entries: &[RawEntry]) -> Vec<u8> {
    let (mut out, entry_size) = match maj {
        1 => {
            let mut h = vec![b'R', b'W', 1, min];
            h.extend_from_slice(&12u16.to_le_bytes());
            h.extend_from_slice(&24u16.to_le_bytes());
            h.extend_from_slice(&(entries.len() as u32).to_le_bytes());
            (h, 24usize)
        }
        2 => {
            let mut h = vec![b'R', b'W', 2, min, 0x47];
            h.extend_from_slice(&[0xEEu8; 83]); // signature area
            h.extend_from_slice(&0xDEAD_BEEFu64.to_le_bytes()); // checksum
            h.extend_from_slice(&104u16.to_le_bytes());
            h.extend_from_slice(&32u16.to_le_bytes());
            h.extend_from_slice(&(entries.len() as u32).to_le_bytes());
            assert_eq!(h.len(), 104);
            (h, 32usize)
        }
        _ => {
            let mut h = vec![b'R', b'W', 3, min];
            h.extend_from_slice(&[0x5Au8; 256]); // signature
            h.extend_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes()); // checksum
            h.extend_from_slice(&(entries.len() as u32).to_le_bytes());
            assert_eq!(h.len(), 272);
            (h, 32usize)
        }
    };
    let mut off = out.len() + entries.len() * entry_size;
    let mut toc = Vec::new();
    for (hash, ty, stored, usz) in entries {
        toc.extend_from_slice(&hash.to_le_bytes());
        toc.extend_from_slice(&(off as u32).to_le_bytes());
        toc.extend_from_slice(&(stored.len() as u32).to_le_bytes());
        toc.extend_from_slice(&(*usz as u32).to_le_bytes());
        toc.extend_from_slice(&[*ty, 0, 0, 0]);
        if entry_size == 32 {
            toc.extend_from_slice(&0x99u64.to_le_bytes());
        }
        off += stored.len();
    }
    out.extend_from_slice(&toc);
    for (_, _, stored, _) in entries {
        out.extend_from_slice(stored);
    }
    out
}

fn unpack(wad: &[u8]) -> Result<Vec<ModEntry>> {
    let mut out = Entries::default();
    unpack_embedded_wad("test.wad.client", wad, &HashMap::new(), &mut out, &mut SizeBudget::default())?;
    Ok(out.list)
}

fn check(maj: u8, min: u8, gz: bool, zs: bool) {
    let (raw, expect) = sample_entries(gz, zs);
    let wad = build_wad(maj, min, &raw);
    let got = unpack(&wad).unwrap_or_else(|e| panic!("v{maj}.{min}: {e:#}"));
    assert_eq!(got.len(), expect.len(), "v{maj}.{min}");
    for (g, (h, d)) in got.iter().zip(&expect) {
        assert_eq!(g.path_hash, *h, "v{maj}.{min}");
        assert_eq!(&g.data, d, "v{maj}.{min} entry {h:016x}");
        assert_eq!(g.wad, "test.wad.client");
    }
}

#[test]
fn embedded_wad_v1_raw_gzip() {
    check(1, 0, true, false);
}

#[test]
fn embedded_wad_v2_all_kinds() {
    check(2, 0, true, true);
}

#[test]
fn embedded_wad_v3_0_all_kinds() {
    // v3.0 uses the same 272-byte header as later v3 minors (count at 268..272)
    check(3, 0, true, true);
}

#[test]
fn embedded_wad_v3_4_all_kinds() {
    check(3, 4, true, true);
    check(3, 1, true, true);
}

#[test]
fn subchunked_pure_concatenated_frames() {
    let (a, b) = (payload(9, 10_000), payload(10, 777));
    let stored = [zstd1(&a), zstd1(&b)].concat();
    let full = [a, b].concat();
    assert_eq!(decode_wad_entry(4, &stored, full.len() as u32).unwrap(), full);
    // wrong TOC size must be an error, not a silent truncation
    assert!(decode_wad_entry(4, &stored, full.len() as u32 + 1).is_err());
}

#[test]
fn undecodable_entries_fail_with_wad_and_hash() {
    let good = payload(1, 100);
    let mut bad_zstd = zstd1(&payload(2, 4000));
    let n = bad_zstd.len();
    bad_zstd[n / 2..].iter_mut().for_each(|b| *b ^= 0x5A);
    for (ty, stored, usz) in [
        (3u8, bad_zstd.clone(), 4000usize),
        (1u8, b"not gzip at all".to_vec(), 15),
        (2u8, [4u32.to_le_bytes().to_vec(), b"x.wad".to_vec()].concat(), 0),
        (7u8, good.clone(), good.len()),
        (0u8, good.clone(), good.len() + 5), // size mismatch
    ] {
        let wad = build_wad(3, 4, &[(0xABCD_EF01_2345_6789, ty, stored, usz)]);
        let err = format!("{:#}", unpack(&wad).unwrap_err());
        assert!(err.contains("test.wad.client"), "{err}");
        assert!(err.contains("abcdef0123456789"), "{err}");
    }
    // data outside the archive
    let mut wad = build_wad(3, 4, &[(0x77, 0, good.clone(), good.len())]);
    wad.truncate(wad.len() - 10);
    assert!(unpack(&wad).is_err());
    // unknown major version
    let mut wad = build_wad(3, 4, &[]);
    wad[2] = 9;
    assert!(format!("{:#}", unpack(&wad).unwrap_err()).contains("9."));
}

#[test]
fn fantome_case_insensitive_prefix_and_ignored_files() {
    let (raw, expect) = sample_entries(true, true);
    let wad = build_wad(3, 4, &raw);
    let path = std::env::temp_dir().join(format!("magnolia_mod_reader_test_{}.fantome", std::process::id()));
    {
        let f = File::create(&path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        z.start_file("Meta/INFO.json", opt).unwrap();
        z.write_all(br#"{"Name":"T","Author":"A","Version":"1"}"#).unwrap();
        z.start_file("Wad/Test.wad.client", opt).unwrap();
        z.write_all(&wad).unwrap();
        z.start_file("wAd/Other.wad.client/data/foo.bin", opt).unwrap();
        z.write_all(b"loose").unwrap();
        z.start_file("WAD/readme.txt", opt).unwrap();
        z.write_all(b"x").unwrap();
        z.start_file("EXTRA/recipe.json", opt).unwrap();
        z.write_all(b"{}").unwrap();
        z.finish().unwrap();
    }
    let m = load_mod(&path);
    let _ = std::fs::remove_file(&path);
    let m = m.unwrap();
    assert_eq!(m.meta.name, "T");
    assert_eq!(m.entries.len(), expect.len() + 1);
    assert!(m
        .entries
        .iter()
        .any(|e| e.wad == "other.wad.client" && e.path_hint.as_deref() == Some("data/foo.bin") && e.data == b"loose"));
    assert_eq!(m.ignored_files.len(), 2, "{:?}", m.ignored_files);
    assert!(m.ignored_files.iter().any(|s| s.starts_with("EXTRA/recipe.json")));
    assert!(m.ignored_files.iter().any(|s| s.starts_with("WAD/readme.txt")));
}

#[test]
fn fantome_meta_images_prefer_background_and_image_png() {
    let bytes = fantome(&[
        ("META/info.json", br#"{"Name":"MetaImgs"}"#),
        ("META/other.png", b"OTHER_PNG"),
        ("META/image.jpg", b"IMAGE_JPG"),
        ("META/image.png", b"IMAGE_PNG"),
        ("META/background.jpg", b"BG_JPG"),
        ("META/background.png", b"BG_PNG"),
    ]);
    let p = temp_file("meta_imgs.fantome", &bytes);
    let m = load_mod(&p);
    let _ = std::fs::remove_file(&p);
    let m = m.unwrap();
    assert_eq!(m.background, Some(("png".into(), b"BG_PNG".to_vec())));
    assert_eq!(m.thumbnail, Some(("png".into(), b"IMAGE_PNG".to_vec())));
}

fn temp_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("magnolia_mod_reader_{name}_{}", std::process::id()));
    std::fs::write(&p, bytes).unwrap();
    p
}

fn fantome(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut out);
        let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (n, d) in members {
            z.start_file(*n, opt).unwrap();
            z.write_all(d).unwrap();
        }
        z.finish().unwrap();
    }
    out.into_inner()
}

/// A .modpkg of 24 bytes can declare any number of layers, paths, WADs or chunks: counts are checked
/// against what is left of the file before memory is reserved for them.
#[test]
fn huge_modpkg_counts_are_errors() {
    let head = |layers: u32| {
        let mut d = b"_modpkg_".to_vec();
        d.extend_from_slice(&1u32.to_le_bytes()); // version
        d.extend_from_slice(&0u32.to_le_bytes()); // signature size
        d.extend_from_slice(&0u32.to_le_bytes()); // chunk count
        d.extend_from_slice(&layers.to_le_bytes());
        d
    };
    for layers in [u32::MAX, 0x1000_0000] {
        let p = temp_file("huge_layers.modpkg", &head(layers));
        let e = load_mod(&p).map(|_| ()).unwrap_err();
        let _ = std::fs::remove_file(&p);
        assert!(format!("{e:#}").contains("layer"), "{e:#}");
    }
    // Huge path / WAD / chunk counts behind one valid layer.
    let mut base = head(1);
    base.extend_from_slice(&4u32.to_le_bytes());
    base.extend_from_slice(b"base");
    base.extend_from_slice(&0i32.to_le_bytes());
    for (tail, what) in [(vec![u32::MAX], "path"), (vec![0, u32::MAX], "WAD")] {
        let mut d = base.clone();
        for v in tail {
            d.extend_from_slice(&v.to_le_bytes());
        }
        let p = temp_file("huge_tables.modpkg", &d);
        let e = load_mod(&p).map(|_| ()).unwrap_err();
        let _ = std::fs::remove_file(&p);
        assert!(format!("{e:#}").contains(what), "{e:#}");
    }
    let mut d = base.clone();
    d[16..20].copy_from_slice(&u32::MAX.to_le_bytes()); // chunk count
    d.extend_from_slice(&[0u8; 12]); // path + wad counts, alignment padding
    let p = temp_file("huge_chunks.modpkg", &d);
    let e = load_mod(&p).map(|_| ()).unwrap_err();
    let _ = std::fs::remove_file(&p);
    assert!(format!("{e:#}").contains("chunk record"), "{e:#}");
}

/// A zstd/gzip stream that inflates far past its declared size stops one byte after it (no
/// gigabytes allocated) and is an error; so do sizes past the WAD limit and the mod total.
#[test]
fn bombs_stop_at_the_declared_size() {
    let zeros = vec![0u8; 64 << 20];
    let bomb = zstd::bulk::compress(&zeros, 3).unwrap();
    assert!(bomb.len() < 64 << 10);
    for kind in [3u8, 4] {
        let e = decode_wad_entry(kind, &bomb, 1000).unwrap_err().to_string();
        assert!(e.contains("1001+ B") || e.contains("does not match"), "{e}");
    }
    let gz = gzip(&zeros);
    assert!(decode_wad_entry(1, &gz, 1000).is_err());
    let mut b = SizeBudget::default();
    assert!(read_declared(std::io::Cursor::new(&zeros), 1000, &mut b, &"m").is_err());
    assert!(read_declared(std::io::Cursor::new(&zeros[..10]), 1000, &mut b, &"m").is_err());
    let mut b = SizeBudget::default();
    assert!(b.take(MAX_ENTRY_SIZE + 1, &"one").is_err());
    let mut b = SizeBudget::default();
    for _ in 0..4 {
        b.take(1 << 30, &"part").unwrap();
    }
    assert!(format!("{:#}", b.take(1, &"last").unwrap_err()).contains("4 GiB"));
    // An embedded WAD whose entry inflates past its TOC size.
    let wad = build_wad(3, 4, &[(0x77, 3, bomb.clone(), 1000)]);
    assert!(unpack(&wad).is_err());
}

/// Two members that differ only in case name one file: identical bytes are taken once, different bytes
/// refuse the mod.
#[test]
fn case_duplicates_dedupe_or_refuse() {
    let a = [b"DDS ".as_slice(), &[1u8; 100]].concat();
    let b = [b"DDS ".as_slice(), &[2u8; 100]].concat();
    let same = fantome(&[("WAD/Zed.wad.client/ASSETS/X/A.dds", &a), ("WAD/zed.wad.client/assets/x/a.dds", &a)]);
    let p = temp_file("case_same.fantome", &same);
    let m = load_mod(&p);
    let _ = std::fs::remove_file(&p);
    let m = m.unwrap();
    assert_eq!(m.entries.len(), 1);
    assert!(m.ignored_files.is_empty(), "{:?}", m.ignored_files);
    let differ = fantome(&[("WAD/Zed.wad.client/ASSETS/X/A.dds", &a), ("WAD/zed.wad.client/assets/x/a.dds", &b)]);
    let p = temp_file("case_differ.fantome", &differ);
    let e = load_mod(&p).map(|_| ()).unwrap_err();
    let _ = std::fs::remove_file(&p);
    let e = format!("{e:#}");
    assert!(e.contains("ASSETS/X/A.dds") && e.contains("assets/x/a.dds"), "{e}");
    // Two packed WADs with the same path, different bytes: refused too.
    let packed = |data: &[u8]| build_wad(3, 4, &[(xxh64(b"assets/x/a.dds", 0), 0, data.to_vec(), data.len())]);
    let two = fantome(&[("WAD/zed.wad", &packed(&a)), ("WAD/zed.wad.client", &packed(&b))]);
    let p = temp_file("case_two_packed.fantome", &two);
    let r = load_mod(&p);
    let _ = std::fs::remove_file(&p);
    assert!(r.is_err());
}

/// Loose files next to the packed WAD of the same name (how mods are repaired): they replace its files,
/// whatever the order in the archive and however they are named; its other files stay.
#[test]
fn loose_files_replace_packed_ones() {
    let file = |n: u8| [b"DDS ".as_slice(), &[n; 100]].concat();
    let hash = |path: &str| xxh64(path.as_bytes(), 0);
    let paths = ["assets/x/a.dds", "assets/x/b.dds", "assets/x/c.dds"];
    let entries: Vec<RawEntry> = paths.iter().map(|p| (hash(p), 0, file(1), 104)).collect();
    let wad = build_wad(3, 4, &entries);
    let by_hash = format!("WAD/Zed.wad.client/{:016x}", hash(paths[1]));
    let (a, b) = (file(2), file(3));
    let mut members: Vec<(&str, &[u8])> =
        vec![("WAD/Zed.wad.client/ASSETS/X/A.dds", &a), (&by_hash, &b), ("WAD/Zed.wad.client", &wad)];
    for name in ["loose_first.fantome", "packed_first.fantome"] {
        let p = temp_file(name, &fantome(&members));
        let m = load_mod(&p);
        let _ = std::fs::remove_file(&p);
        let m = m.unwrap();
        assert_eq!(m.entries.len(), 3);
        for (path, data) in paths.iter().zip([&a, &b, &file(1)]) {
            let e = m.entries.iter().find(|e| e.path_hash == hash(path)).unwrap();
            assert_eq!(&e.data, data, "{name}: {path}");
        }
        members.reverse();
    }
}

/// Truncated, bit-flipped and random archives (zip and .modpkg), embedded WADs and entries:
/// errors, never a panic.
#[test]
fn fuzz_archive_parsers_never_panic() {
    let mut st = 0x2545_F491_4F6C_DD1Du64;
    let mut rnd = move || {
        st ^= st << 13;
        st ^= st >> 7;
        st ^= st << 17;
        st
    };
    let (raw, _) = sample_entries(true, true);
    let wad = build_wad(3, 4, &raw);
    let zip_seed = fantome(&[
        ("META/info.json", br#"{"Name":"T"}"#),
        ("WAD/Zed.wad.client/assets/a.dds", b"DDS 0123456789"),
        ("WAD/Ahri.wad.client", &wad),
    ]);
    let mut modpkg = b"_modpkg_".to_vec();
    for v in [1u32, 0, 0, 1, 4] {
        modpkg.extend_from_slice(&v.to_le_bytes());
    }
    modpkg.extend_from_slice(b"base");
    modpkg.extend_from_slice(&[0u8; 12]);
    let seeds = [zip_seed, modpkg, wad.clone()];
    let path = std::env::temp_dir().join(format!("magnolia_mod_reader_fuzz_{}", std::process::id()));
    for it in 0..600 {
        let mut d = seeds[it % seeds.len()].clone();
        match rnd() % 3 {
            0 => d.truncate((rnd() as usize) % (d.len() + 1)),
            1 => {
                for _ in 0..1 + rnd() % 6 {
                    let i = (rnd() as usize) % d.len();
                    d[i] = rnd() as u8;
                }
            }
            _ => {
                let i = (rnd() as usize) % d.len().saturating_sub(4).max(1);
                if i + 4 <= d.len() {
                    d[i..i + 4].copy_from_slice(&[u32::MAX, 0x7FFF_FFFF, 1 << 20][(rnd() % 3) as usize].to_le_bytes());
                }
            }
        }
        std::fs::write(&path, &d).unwrap();
        let (p2, d2) = (path.clone(), d.clone());
        let r = std::panic::catch_unwind(move || {
            let _ = load_mod(&p2);
            let _ = unpack(&d2);
            let _ = parse_wad_toc(&d2);
            for k in [0u8, 1, 2, 3, 4, 9] {
                let _ = decode_wad_entry(k, &d2, d2.len() as u32);
            }
            let _ = msgpack::read(&d2);
        });
        assert!(r.is_ok(), "panic on fuzz case {it}");
    }
    let _ = std::fs::remove_file(&path);
}

/// Build a minimal valid v1 `.modpkg` containing `_meta_/info.msgpack` with `info_bytes`.
fn build_modpkg_with_info(info_bytes: &[u8]) -> Vec<u8> {
    let mut out = b"_modpkg_".to_vec();
    out.extend_from_slice(&1u32.to_le_bytes()); // version
    out.extend_from_slice(&0u32.to_le_bytes()); // signature_len
    out.extend_from_slice(&1u32.to_le_bytes()); // chunk_count
    out.extend_from_slice(&1u32.to_le_bytes()); // layer_count
    out.extend_from_slice(&4u32.to_le_bytes());
    out.extend_from_slice(b"base");
    out.extend_from_slice(&0u32.to_le_bytes()); // priority
    out.extend_from_slice(&1u32.to_le_bytes()); // path_count
    out.extend_from_slice(b"_meta_/info.msgpack\0");
    out.extend_from_slice(&0u32.to_le_bytes()); // wad_count
    while !out.len().is_multiple_of(8) {
        out.push(0);
    }
    let data_offset = (out.len() + 61) as u64;
    let ck = xxhash_rust::xxh3::xxh3_64(info_bytes);
    out.extend_from_slice(&xxh64(b"_meta_/info.msgpack", 0).to_le_bytes());
    out.extend_from_slice(&data_offset.to_le_bytes());
    out.push(0); // uncompressed
    out.extend_from_slice(&(info_bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(&(info_bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(&ck.to_le_bytes());
    out.extend_from_slice(&ck.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // path_index
    out.extend_from_slice(&u32::MAX.to_le_bytes()); // layer_index = NONE
    out.extend_from_slice(&u32::MAX.to_le_bytes()); // wad_index = NONE
    out.extend_from_slice(info_bytes);
    out
}

fn mp_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    if b.len() < 32 {
        out.push(0xa0 | b.len() as u8);
    } else {
        out.push(0xd9);
        out.push(b.len() as u8);
    }
    out.extend_from_slice(b);
}

/// `.modpkg` stores compiled LTK game data declarations inside `_meta_/info.msgpack` under the
/// base layer's `game_data` key (preserving floats, ints, bools, nulls, arrays, and maps).
#[test]
fn modpkg_reads_embedded_game_data_from_info_msgpack() {
    let mut mp = Vec::new();
    mp.push(0x84); // root map (4 keys)
    mp_str(&mut mp, "display_name");
    mp_str(&mut mp, "Old Rengar");
    mp_str(&mut mp, "version");
    mp_str(&mut mp, "1.3.6");
    mp_str(&mut mp, "authors");
    mp.push(0x91); // array(1)
    mp.push(0x81); // map(1)
    mp_str(&mut mp, "name");
    mp_str(&mut mp, "Backstab");
    mp_str(&mut mp, "layers");
    mp.push(0x91); // array(1)
    mp.push(0x82); // map(2): name, game_data
    mp_str(&mut mp, "name");
    mp_str(&mut mp, "base");
    mp_str(&mut mp, "game_data");
    mp.push(0x82); // map(2): version, modules
    mp_str(&mut mp, "version");
    mp.push(0x01); // positive fixint 1
    mp_str(&mut mp, "modules");
    mp.push(0x91); // array(1)
    mp.push(0x81); // map(1): entries
    mp_str(&mut mp, "entries");
    mp.push(0x81); // map(1): entry name -> body
    mp_str(&mut mp, "Characters/Foo/Spells/Q");
    mp.push(0x85); // map(5): float, neg int, bool, null, array
    mp_str(&mut mp, "mCastTime");
    mp.push(0xcb);
    mp.extend_from_slice(&0.25f64.to_be_bytes());
    mp_str(&mut mp, "mOffset");
    mp.push(0xfd); // negative fixint -3
    mp_str(&mut mp, "mEnabled");
    mp.push(0xc3); // true
    mp_str(&mut mp, "mNull");
    mp.push(0xc0); // nil
    mp_str(&mut mp, "mArr");
    mp.push(0x92); // array(2)
    mp.push(0xcc);
    mp.push(200); // uint8 200
    mp.push(0xd1);
    mp.extend_from_slice(&(-500i16).to_be_bytes());

    let p = temp_file("with_gd.modpkg", &build_modpkg_with_info(&mp));
    let m = load_mod(&p);
    let _ = std::fs::remove_file(&p);
    let m = m.unwrap();
    assert_eq!(
        (m.meta.name.as_str(), m.meta.version.as_str(), m.meta.author.as_str()),
        ("Old Rengar", "1.3.6", "Backstab")
    );
    let yaml = m.game_data_yaml.as_deref().expect("embedded game_data extracted");
    let parsed = crate::formats::gamedata::parse_game_data_document(yaml).unwrap();
    let [crate::formats::gamedata::ParsedGameDataModule::Entries(entries)] = parsed.as_slice() else {
        panic!("unexpected parsed modules: {parsed:?}");
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, "Characters/Foo/Spells/Q");
    let body = entries[0].1.as_mapping().unwrap();
    assert_eq!(body.get("mCastTime").and_then(|v| v.as_f64()), Some(0.25));
    assert_eq!(body.get("mOffset").and_then(|v| v.as_i64()), Some(-3));
    assert_eq!(body.get("mEnabled").and_then(|v| v.as_bool()), Some(true));
    assert!(body.get("mNull").is_some_and(|v| v.is_null()));
    let arr = body.get("mArr").and_then(|v| v.as_sequence()).unwrap();
    assert_eq!((arr[0].as_u64(), arr[1].as_i64()), (Some(200), Some(-500)));

    // Empty modules list or null game_data yields None.
    let mut empty_mp = Vec::new();
    empty_mp.push(0x81);
    mp_str(&mut empty_mp, "layers");
    empty_mp.push(0x91);
    empty_mp.push(0x82);
    mp_str(&mut empty_mp, "name");
    mp_str(&mut empty_mp, "base");
    mp_str(&mut empty_mp, "game_data");
    empty_mp.push(0x82);
    mp_str(&mut empty_mp, "version");
    empty_mp.push(0x01);
    mp_str(&mut empty_mp, "modules");
    empty_mp.push(0x90); // empty array
    let p = temp_file("empty_gd.modpkg", &build_modpkg_with_info(&empty_mp));
    let m = load_mod(&p);
    let _ = std::fs::remove_file(&p);
    assert!(m.unwrap().game_data_yaml.is_none());
}

/// The metadata of a `.modpkg` may hold its `game_data`: when it cannot be read, the mod is refused rather than
/// installed without. Empty metadata, or some that is no map, just says nothing.
#[test]
fn a_modpkg_with_damaged_metadata_is_refused() {
    let mut info = vec![0x81];
    mp_str(&mut info, "name");
    mp_str(&mut info, "Some mod");
    let load = |name: &str, bytes: &[u8]| {
        let p = temp_file(name, bytes);
        let m = load_mod(&p);
        let _ = std::fs::remove_file(&p);
        m
    };
    assert_eq!(load("info_ok.modpkg", &build_modpkg_with_info(&info)).unwrap().meta.name, "Some mod");
    for fine in [&[][..], &[0xc0]] {
        assert!(load("info_empty.modpkg", &build_modpkg_with_info(fine)).unwrap().game_data_yaml.is_none());
    }
    let cut = load("info_cut.modpkg", &build_modpkg_with_info(&info[..info.len() - 3])).unwrap_err();
    let cut = format!("{cut:#}");
    assert!(cut.contains("_meta_/info.msgpack") && cut.contains("damaged"), "{cut}");
    let mut changed = build_modpkg_with_info(&info);
    *changed.last_mut().unwrap() ^= 1;
    assert!(load("info_changed.modpkg", &changed).is_err(), "the checksum does not match");
}
