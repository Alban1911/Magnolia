use super::tree::MAX_NESTING;
use super::*;
use crate::formats::u32_at;
use std::collections::HashMap;
use xxhash_rust::xxh64::xxh64;

impl PropBin {
    /// A padding object, as filler for the BINs of tests in every module.
    pub(crate) fn append_dummy(&mut self, string_len: usize, index: u32) -> anyhow::Result<()> {
        self.append_dummy_keyed(string_len, 0, index)
    }
}

#[test]
fn a_stub_keeps_its_link_when_padded() {
    let stub = build_stub_bin("assets/characters/lux/skins/skin01/lux_skin01.skn");
    let padded = pad_prop_exact(&stub, 50_000, 100).unwrap();
    assert_eq!(padded.len(), 50_000);
    let parsed = PropBin::parse(&padded).unwrap();
    assert_eq!(parsed.dependencies.len(), 1);
    assert_eq!(parsed.dependencies[0], b"assets/characters/lux/skins/skin01/lux_skin01.skn");
    assert_eq!(parsed.objects.len(), 1);
}

fn string_field(name: u32, s: &str) -> Vec<u8> {
    let mut f = name.to_le_bytes().to_vec();
    f.push(KIND_STRING);
    f.extend_from_slice(&(s.len() as u16).to_le_bytes());
    f.extend_from_slice(s.as_bytes());
    f
}

fn file_list_field(name: u32, hashes: &[u64]) -> Vec<u8> {
    let mut f = name.to_le_bytes().to_vec();
    f.push(KIND_LIST);
    f.push(KIND_FILE);
    f.extend_from_slice(&((4 + 8 * hashes.len()) as u32).to_le_bytes());
    f.extend_from_slice(&(hashes.len() as u32).to_le_bytes());
    for h in hashes {
        f.extend_from_slice(&h.to_le_bytes());
    }
    f
}

fn object(path_hash: u32, fields: &[Vec<u8>]) -> Vec<u8> {
    let mut o = path_hash.to_le_bytes().to_vec();
    o.extend_from_slice(&(fields.len() as u16).to_le_bytes());
    for f in fields {
        o.extend_from_slice(f);
    }
    o
}

/// Hand-assembled container: optional PTCH header, PROP version, optional dependency list,
/// objects and optional patch section.
fn container(ptch: bool, version: u32, deps: &[&str], objs: &[(u32, Vec<u8>)], patches: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut d = Vec::new();
    if ptch {
        d.extend_from_slice(b"PTCH");
        d.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0]);
    }
    d.extend_from_slice(b"PROP");
    d.extend_from_slice(&version.to_le_bytes());
    if version >= 2 {
        d.extend_from_slice(&(deps.len() as u32).to_le_bytes());
        for dep in deps {
            d.extend_from_slice(&(dep.len() as u16).to_le_bytes());
            d.extend_from_slice(dep.as_bytes());
        }
    }
    d.extend_from_slice(&(objs.len() as u32).to_le_bytes());
    for (c, _) in objs {
        d.extend_from_slice(&c.to_le_bytes());
    }
    for (_, o) in objs {
        d.extend_from_slice(&(o.len() as u32).to_le_bytes());
        d.extend_from_slice(o);
    }
    if ptch && version >= 3 {
        d.extend_from_slice(&(patches.len() as u32).to_le_bytes());
        for (h, body) in patches {
            d.extend_from_slice(&h.to_le_bytes());
            d.extend_from_slice(&(body.len() as u32).to_le_bytes());
            d.extend_from_slice(body);
        }
    }
    d
}

fn patch_body(path: &str, field_without_name: &[u8]) -> Vec<u8> {
    // field_without_name = kind byte + value
    let mut b = vec![field_without_name[0]];
    b.extend_from_slice(&(path.len() as u16).to_le_bytes());
    b.extend_from_slice(path.as_bytes());
    b.extend_from_slice(&field_without_name[1..]);
    b
}

fn h(p: &str) -> u64 {
    xxh64(p.as_bytes(), 0)
}

#[test]
fn prop_v1_v2_v3_roundtrip() {
    let obj = object(0xAABB_CCDD, &[string_field(0x1234, "assets/a/b.dds")]);
    for (ver, deps) in [(1u32, vec![]), (2, vec!["data/x.bin"]), (3, vec!["data/x.bin", "data/y.bin"])] {
        let raw = container(false, ver, &deps, &[(0x5555, obj.clone())], &[]);
        let pb = PropBin::parse(&raw).unwrap();
        assert_eq!(pb.version, ver);
        assert_eq!(pb.dependencies.len(), deps.len());
        assert!(!pb.is_ptch());
        assert_eq!(pb.to_bytes(), raw, "v{ver}");
        assert!(is_prop_like(&raw));
    }
    assert!(PropBin::parse(&container(false, 4, &[], &[], &[])).is_err());
    // v1 cannot store dependencies: adding one writes a v2 container
    let mut pb = PropBin::parse(&container(false, 1, &[], &[(1, obj.clone())], &[])).unwrap();
    pb.dependencies.push(b"data/z.bin".to_vec());
    let re = PropBin::parse(&pb.to_bytes()).unwrap();
    assert_eq!(re.version, 2);
    assert_eq!(re.dependencies, vec![b"data/z.bin".to_vec()]);
}

#[test]
fn ptch_roundtrip_and_rewrite_patch_values() {
    let obj = object(0x0102_0304, &[string_field(0x1, "assets/keep/me.tex")]);
    let s_field = string_field(0, "assets/old/icon.dds");
    let f_field = {
        let mut f = vec![KIND_FILE];
        f.extend_from_slice(&h("assets/old/model.skn").to_le_bytes());
        f
    };
    // property path that happens to look like a path must never be rewritten
    let p1 = patch_body("assets/old/icon.dds", &s_field[4..]);
    let p2 = patch_body("mSkin.mModel", &f_field);
    let raw = container(true, 3, &["data/dep.bin"], &[(0x77, obj)], &[(0xDEAD_BEEF, p1), (0xFEED_F00D, p2)]);
    let mut pb = PropBin::parse(&raw).unwrap();
    assert!(pb.is_ptch());
    assert!(is_prop_like(&raw));
    assert_eq!(pb.ptch_header, Some([1, 0, 0, 0, 0, 0, 0, 0]));
    assert_eq!(pb.patches.len(), 2);
    assert_eq!(pb.to_bytes(), raw);
    assert_eq!(extract_all_file_hashes(&raw), vec![h("assets/old/model.skn")]);

    let mut redirects = HashMap::new();
    // the BIN names the .dds while the mod shipped the .tex
    redirects.insert(h("assets/old/icon.tex"), "assets/slot/a.tex".to_string());
    redirects.insert(h("assets/old/model.skn"), "assets/slot/b.skn".to_string());
    assert_eq!(pb.rewrite_paths(&redirects).unwrap(), 2);
    let out = pb.to_bytes();
    let re = PropBin::parse(&out).unwrap();
    let (path0, v0) = re.patches[0].decode().unwrap();
    assert_eq!(path0, b"assets/old/icon.dds");
    assert_eq!(v0, BinValue::String(b"assets/slot/a.tex".to_vec()));
    let (path1, v1) = re.patches[1].decode().unwrap();
    assert_eq!(path1, b"mSkin.mModel");
    assert_eq!(v1, BinValue::Fixed(KIND_FILE, h("assets/slot/b.skn").to_le_bytes().to_vec()));
    // PTCH v1/v2 carry no patch section
    for ver in [1u32, 2] {
        let raw = container(true, ver, &[], &[], &[]);
        let pb = PropBin::parse(&raw).unwrap();
        assert!(pb.is_ptch() && pb.patches.is_empty());
        assert_eq!(pb.to_bytes(), raw);
    }
}

#[test]
fn texture_variants_both_directions() {
    assert_eq!(texture_path_variants("A\\B.DDS"), vec!["a/b.dds".to_string(), "a/b.tex".to_string()]);
    assert_eq!(texture_path_variants("a/b.tex"), vec!["a/b.tex".to_string(), "a/b.dds".to_string()]);
    assert_eq!(texture_path_variants("a/b.skn"), vec!["a/b.skn".to_string()]);

    let mk = |s: &str| {
        let raw = container(false, 3, &[], &[(9, object(1, &[string_field(2, s)]))], &[]);
        PropBin::parse(&raw).unwrap()
    };
    // .tex reference, mod shipped .dds
    let mut r = HashMap::new();
    r.insert(h("assets/x/y.dds"), "assets/slot/s.dds".to_string());
    let mut pb = mk("ASSETS/x/y.tex");
    assert_eq!(pb.rewrite_paths(&r).unwrap(), 1);
    // .dds reference, mod shipped .tex
    let mut r = HashMap::new();
    r.insert(h("assets/x/y.tex"), "assets/slot/s.tex".to_string());
    let mut pb = mk("assets/x/y.dds");
    assert_eq!(pb.rewrite_paths(&r).unwrap(), 1);
    let obj = decode_object(9, &pb.objects[0]).unwrap();
    assert_eq!(obj.fields[0].value, BinValue::String(b"assets/slot/s.tex".to_vec()));
    // Keeping the string's own extension: the twin table spells the same target as .dds.
    let mut twins = HashMap::new();
    twins.insert(h("assets/x/y.dds"), "assets/slot/s.dds".to_string());
    let mut pb = mk("assets/x/y.dds");
    assert_eq!(pb.rewrite_paths_keep_ext(&r, &|h| twins.get(&h)).unwrap(), 1);
    let obj = decode_object(9, &pb.objects[0]).unwrap();
    assert_eq!(obj.fields[0].value, BinValue::String(b"assets/slot/s.dds".to_vec()));
    // The exact spelling still wins; a twin entry alone matches nothing.
    let mut pb = mk("assets/x/y.tex");
    pb.rewrite_paths_keep_ext(&r, &|h| twins.get(&h)).unwrap();
    assert_eq!(
        decode_object(9, &pb.objects[0]).unwrap().fields[0].value,
        BinValue::String(b"assets/slot/s.tex".to_vec())
    );
    let mut pb = mk("assets/x/y.dds");
    assert_eq!(pb.rewrite_paths_keep_ext(&HashMap::from([(1u64, "z".to_string())]), &|h| twins.get(&h)).unwrap(), 0);
}

/// Synthetic Wwise bank: BKHD(version, id) + HIRC with one Play action per `(bank_ref, props,
/// ranged)` and one non-action object. v145 Play actions end with bankID + bankType.
pub(crate) fn bank(version: u32, id: u32, plays: &[(u32, u8, u8)]) -> Vec<u8> {
    let mut objs: Vec<u8> = Vec::new();
    let mut count = 0u32;
    // a Sound object (type 2) that happens to end with the referenced id bytes: must not change
    let mut sound = 0x1234u32.to_le_bytes().to_vec();
    sound.extend_from_slice(&[0x03, 0x04]);
    sound.extend_from_slice(&[0u8; 12]);
    sound.extend_from_slice(&plays.first().map(|p| p.0).unwrap_or(0).to_le_bytes());
    objs.push(2);
    objs.extend_from_slice(&(sound.len() as u32).to_le_bytes());
    objs.extend_from_slice(&sound);
    count += 1;
    for (i, (bank_ref, n_props, n_ranged)) in plays.iter().enumerate() {
        let mut b = (100 + i as u32).to_le_bytes().to_vec();
        b.extend_from_slice(&[0x03, 0x04]); // Play
        b.extend_from_slice(&0xCAFEu32.to_le_bytes()); // idExt
        b.push(0); // idExt_4
        b.push(*n_props);
        b.extend(vec![7u8; *n_props as usize]);
        b.extend(vec![0x11u8; 4 * *n_props as usize]);
        b.push(*n_ranged);
        b.extend(vec![9u8; *n_ranged as usize]);
        b.extend(vec![0x22u8; 8 * *n_ranged as usize]);
        b.push(4); // fade curve
        b.extend_from_slice(&bank_ref.to_le_bytes());
        if version >= 144 {
            b.extend_from_slice(&0u32.to_le_bytes()); // bankType
        }
        objs.push(3);
        objs.extend_from_slice(&(b.len() as u32).to_le_bytes());
        objs.extend_from_slice(&b);
        count += 1;
    }
    let mut out = b"BKHD".to_vec();
    out.extend_from_slice(&12u32.to_le_bytes());
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(b"HIRC");
    out.extend_from_slice(&((4 + objs.len()) as u32).to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&objs);
    out
}

#[test]
fn bnk_refs_both_layouts() {
    let (own, other, third) = (0x1111_1111u32, 0x2222_2222u32, 0x3333_3333u32);
    for ver in [134u32, 145] {
        let raw = bank(ver, own, &[(other, 0, 0), (own, 2, 1), (third, 1, 0)]);
        assert_eq!(bnk_referenced_bank_ids(&raw), vec![other, own, third], "v{ver}");
        let map: HashMap<u32, BankTarget> = [
            (other, BankTarget { id: 0xAAAA_AAAA, stem: "aaa_events".into() }),
            (third, BankTarget { id: 0xBBBB_BBBB, stem: "bbb_events".into() }),
            // Own ID in the map must be ignored by retarget_bnk_refs (retarget_bnk owns it).
            (own, BankTarget { id: 0xCCCC_CCCC, stem: "ccc_events".into() }),
        ]
        .into();
        let out = retarget_bnk_refs(&raw, &map);
        assert_eq!(out.len(), raw.len());
        assert_eq!(bnk_referenced_bank_ids(&out), vec![0xAAAA_AAAA, own, 0xBBBB_BBBB], "v{ver}");
        // own BKHD id and every other byte are untouched (only 2 x 4 bytes differ)
        assert_eq!(&out[..24], &raw[..24]);
        let changed = out.iter().zip(&raw).filter(|(a, b)| a != b).count();
        assert!(changed <= 8, "v{ver}: {changed} bytes changed");
    }
    assert_eq!(retarget_bnk_refs(b"not a bank", &[(1, BankTarget { id: 2, stem: "x".into() })].into()), b"not a bank");
}

/// Helper: append a Wwise type-1 `STID` chunk listing `(id, stem)` entries.
pub(crate) fn with_stid(mut raw: Vec<u8>, entries: &[(u32, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&1u32.to_le_bytes());
    body.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (id, name) in entries {
        body.extend_from_slice(&id.to_le_bytes());
        body.push(name.len() as u8);
        body.extend_from_slice(name.as_bytes());
    }
    raw.extend_from_slice(b"STID");
    raw.extend_from_slice(&(body.len() as u32).to_le_bytes());
    raw.extend_from_slice(&body);
    raw
}

#[test]
fn bnk_refs_updates_stid_and_chunk_length() {
    let own = wwise_hash("jhin_skin04_sfx_events");
    let vo = wwise_hash("jhin_skin04_vo_events");
    let keep = wwise_hash("other_kept_events");
    let raw = with_stid(
        bank(145, own, &[(own, 0, 0), (vo, 1, 0), (keep, 0, 0)]),
        &[(vo, "Jhin_Skin04_VO_events"), (keep, "Other_Kept_events")],
    );
    assert_eq!(
        bnk_stid_entries(&raw),
        vec![(vo, "Jhin_Skin04_VO_events".to_string()), (keep, "Other_Kept_events".to_string())]
    );
    // Longer stem grows STID cleanly.
    let target = BankTarget::from_path("assets/magnolia/0123456789abcdef_events.bnk");
    let map: HashMap<u32, BankTarget> = [(vo, target.clone())].into();
    let out = retarget_bnk_refs(&raw, &map);
    assert_eq!(bnk_referenced_bank_ids(&out), vec![own, target.id, keep]);
    assert_eq!(bnk_stid_entries(&out), vec![(target.id, target.stem.clone()), (keep, "Other_Kept_events".to_string())]);
    assert_eq!(
        out.len() as isize - raw.len() as isize,
        target.stem.len() as isize - "Jhin_Skin04_VO_events".len() as isize
    );

    // Shorter stem shrinks STID cleanly.
    let short = BankTarget::from_path("assets/magnolia/short.bnk");
    let out_short = retarget_bnk_refs(&raw, &[(vo, short.clone())].into());
    assert_eq!(
        bnk_stid_entries(&out_short),
        vec![(short.id, short.stem.clone()), (keep, "Other_Kept_events".to_string())]
    );
    assert_eq!(
        out_short.len() as isize - raw.len() as isize,
        short.stem.len() as isize - "Jhin_Skin04_VO_events".len() as isize
    );
}

/// One object holding `field` (name + kind + value bytes), in a PROP v3 container.
fn bin_with_field(field: &[u8]) -> Vec<u8> {
    container(false, 3, &[], &[(0xAAAA_BBBB, object(0x1111_2222, &[field.to_vec()]))], &[])
}

/// A BIN of 35 bytes can declare any number of zero-width list items: counts are checked against the
/// bytes the list holds, or decoding them would exhaust the memory.
#[test]
fn item_counts_are_bounded_by_the_bytes_behind_them() {
    for count in [20_000_000u32, u32::MAX] {
        let mut f = 0x1234u32.to_le_bytes().to_vec();
        f.push(KIND_LIST);
        f.push(KIND_NONE);
        f.extend_from_slice(&4u32.to_le_bytes()); // size: only the count
        f.extend_from_slice(&count.to_le_bytes());
        let bin = bin_with_field(&f);
        let pb = PropBin::parse(&bin).unwrap();
        let t = std::time::Instant::now();
        assert!(decode_object(pb.classes[0], &pb.objects[0]).is_err());
        assert!(extract_all_file_hashes(&bin).is_empty());
        assert!(t.elapsed().as_secs() < 5);
    }
    // Maps too, and a list whose items cannot fit its size.
    let mut f = 0x1234u32.to_le_bytes().to_vec();
    f.push(KIND_MAP);
    f.extend_from_slice(&[KIND_NONE, KIND_NONE]);
    f.extend_from_slice(&4u32.to_le_bytes());
    f.extend_from_slice(&u32::MAX.to_le_bytes());
    let pb = PropBin::parse(&bin_with_field(&f)).unwrap();
    assert!(decode_object(pb.classes[0], &pb.objects[0]).is_err());
    let mut f = 0x1234u32.to_le_bytes().to_vec();
    f.push(KIND_LIST);
    f.push(KIND_U32);
    f.extend_from_slice(&8u32.to_le_bytes());
    f.extend_from_slice(&1000u32.to_le_bytes());
    f.extend_from_slice(&7u32.to_le_bytes());
    let pb = PropBin::parse(&bin_with_field(&f)).unwrap();
    assert!(decode_object(pb.classes[0], &pb.objects[0]).is_err());
}

/// Nesting deeper than [`MAX_NESTING`] is refused before it exhausts the stack; a BIN at the limit
/// decodes.
#[test]
fn deep_nesting_is_an_error_not_a_crash() {
    fn nested(depth: usize) -> Vec<u8> {
        // innermost: embed with a class and 0 fields
        let mut inner: Vec<u8> = Vec::new();
        inner.extend_from_slice(&0x5555u32.to_le_bytes());
        inner.extend_from_slice(&2u32.to_le_bytes());
        inner.extend_from_slice(&0u16.to_le_bytes());
        for _ in 0..depth {
            let mut field = 0x77u32.to_le_bytes().to_vec();
            field.push(KIND_EMBED);
            field.extend_from_slice(&inner);
            let mut v = 0x5555u32.to_le_bytes().to_vec();
            v.extend_from_slice(&((2 + field.len()) as u32).to_le_bytes());
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&field);
            inner = v;
        }
        let mut f = 0x1234u32.to_le_bytes().to_vec();
        f.push(KIND_EMBED);
        f.extend_from_slice(&inner);
        bin_with_field(&f)
    }
    // Run on a small stack: the decode must not depend on a big one.
    let r = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(|| {
            let deep = nested(50_000);
            let pb = PropBin::parse(&deep).unwrap();
            let e = decode_object(pb.classes[0], &pb.objects[0]).unwrap_err().to_string();
            assert!(e.contains("nested deeper"), "{e}");
            assert!(extract_all_file_hashes(&deep).is_empty());
            let ok = nested(MAX_NESTING - 1);
            let pb = PropBin::parse(&ok).unwrap();
            assert!(decode_object(pb.classes[0], &pb.objects[0]).is_ok());
        })
        .unwrap()
        .join();
    assert!(r.is_ok(), "decode panicked or overflowed");
}

/// 65,535 fields in one object: the field decoder does not recurse once per field.
#[test]
fn many_fields_decode_without_recursion() {
    let r = std::thread::Builder::new()
        .stack_size(256 << 10)
        .spawn(|| {
            let mut o = 0x1u32.to_le_bytes().to_vec();
            o.extend_from_slice(&u16::MAX.to_le_bytes());
            for i in 0..u16::MAX as u32 {
                o.extend_from_slice(&i.to_le_bytes());
                o.push(KIND_BOOL);
                o.push(1);
            }
            let obj = decode_object(9, &o).unwrap();
            assert_eq!(obj.fields.len(), u16::MAX as usize);
            assert_eq!(encode_object(&obj).unwrap(), o);
        })
        .unwrap()
        .join();
    assert!(r.is_ok());
}

/// Hash-width ambiguity nested many levels deep (maps of hash keys whose innermost value never
/// decodes) asks for exponentially many tries; the shared work budget stops them.
#[test]
fn ambiguous_nesting_is_bounded_in_time() {
    // map<hash, map<hash, ... map<hash, u32 with a wrong size>>>, 40 levels.
    let mut v: Vec<u8> = Vec::new();
    v.extend_from_slice(&[KIND_HASH, KIND_U32]);
    v.extend_from_slice(&13u32.to_le_bytes()); // count + 4-byte key + 4-byte value + 1 junk
    v.extend_from_slice(&1u32.to_le_bytes());
    v.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9]);
    for _ in 0..40 {
        let mut outer = vec![KIND_HASH, KIND_MAP];
        outer.extend_from_slice(&((4 + 8 + v.len()) as u32).to_le_bytes());
        outer.extend_from_slice(&1u32.to_le_bytes());
        outer.extend_from_slice(&[0xAB; 8]);
        outer.extend_from_slice(&v);
        v = outer;
    }
    let mut f = 0x1234u32.to_le_bytes().to_vec();
    f.push(KIND_MAP);
    f.extend_from_slice(&v);
    let bin = bin_with_field(&f);
    let pb = PropBin::parse(&bin).unwrap();
    let t = std::time::Instant::now();
    assert!(decode_object(pb.classes[0], &pb.objects[0]).is_err());
    assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
}

/// Truncated, bit-flipped and random BINs and banks: the parsers return errors, never panic or
/// hang.
#[test]
fn fuzz_prop_and_bank_parsers_never_panic() {
    let mut st = 0x9E37_79B9_7F4A_7C15u64;
    let mut rnd = move || {
        st ^= st << 13;
        st ^= st >> 7;
        st ^= st << 17;
        st
    };
    let obj = object(
        0xAABB_CCDD,
        &[string_field(0x1234, "assets/a/b.dds"), file_list_field(0x55, &[h("x.skn"), h("y.skn")])],
    );
    let mut nested = 0x99u32.to_le_bytes().to_vec();
    nested.push(KIND_EMBED);
    nested.extend_from_slice(&0x5555u32.to_le_bytes());
    nested.extend_from_slice(&((2 + 5 + 4) as u32).to_le_bytes());
    nested.extend_from_slice(&1u16.to_le_bytes());
    nested.extend_from_slice(&0x66u32.to_le_bytes());
    nested.push(KIND_HASH);
    nested.extend_from_slice(&0x1357_9BDFu32.to_le_bytes());
    let obj2 = object(0x0102_0304, &[nested]);
    let seeds = [
        container(false, 3, &["data/x.bin"], &[(0x5555, obj.clone()), (0x6666, obj2.clone())], &[]),
        container(
            true,
            3,
            &[],
            &[(0x77, obj.clone())],
            &[(0xDEAD, patch_body("mX", &string_field(0, "assets/q.tex")[4..]))],
        ),
        bank(134, 0x1111, &[(0x1111, 1, 1), (0x2222, 0, 0)]),
        bank(145, 0x1111, &[(0x1111, 2, 0)]),
    ];
    let mut redirects = HashMap::new();
    redirects.insert(h("assets/a/b.dds"), "assets/zz/c.dds".to_string());
    redirects.insert(h("x.skn"), "assets/zz/d.skn".to_string());
    for it in 0..6000 {
        let base = &seeds[it % seeds.len()];
        let mut d = base.clone();
        match rnd() % 4 {
            0 => d.truncate((rnd() as usize) % (d.len() + 1)),
            1 => {
                for _ in 0..1 + rnd() % 4 {
                    let i = (rnd() as usize) % d.len();
                    d[i] = rnd() as u8;
                }
            }
            2 => {
                // plausible-looking huge counts / sizes at a random u32 boundary
                let i = (rnd() as usize) % d.len().saturating_sub(4).max(1);
                let v = [u32::MAX, 0x7FFF_FFFF, 0x10000, 1 + rnd() as u32 % 64][(rnd() % 4) as usize];
                if i + 4 <= d.len() {
                    d[i..i + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
            _ => d = (0..(rnd() % 400) as usize).map(|_| rnd() as u8).collect(),
        }
        let dd = d.clone();
        let red = redirects.clone();
        let r = std::panic::catch_unwind(move || {
            if let Ok(mut pb) = PropBin::parse(&dd) {
                for (i, b) in pb.objects.iter().enumerate() {
                    if let Ok(o) = decode_object(pb.classes[i], b) {
                        let _ = encode_object(&o);
                    }
                }
                for p in &pb.patches {
                    let _ = p.decode();
                }
                let _ = pb.rewrite_paths(&red);
                let _ = pb.to_bytes();
            }
            let _ = extract_all_file_hashes(&dd);
            let _ = pad_prop_exact(&dd, dd.len() + 100, 7);
            let _ = retarget_bnk(&dd, "assets/x/y_events.bnk");
            let _ = bnk_referenced_bank_ids(&dd);
            let _ = retarget_bnk_refs(&dd, &[(0x1111, BankTarget { id: 0x2222, stem: "x_events".into() })].into());
            let _ = pad_bnk_exact(&dd, dd.len() + 50);
        });
        assert!(r.is_ok(), "panic on fuzz case {it} ({} B): {:02x?}", d.len(), &d[..d.len().min(64)]);
    }
}

/// A bank moved to a new path takes its new ID in its Play actions too, in both layouts: v134 ends them
/// with the bank ID, v145 with a bank type after it.
#[test]
fn a_moved_bank_moves_its_play_actions() {
    let old = wwise_hash("ahri_base_sfx_events");
    let path = "assets/sounds/zz/0123456789abcdef_events.bnk";
    let new = wwise_hash("0123456789abcdef_events");
    for ver in [134u32, 145] {
        let raw = bank(ver, old, &[(old, 0, 0), (0x3333_3333, 1, 1), (old, 2, 1)]);
        let out = retarget_bnk(&raw, path).unwrap();
        assert_eq!(u32_at(&out, 12), new, "v{ver}");
        assert_eq!(bnk_referenced_bank_ids(&out), vec![new, 0x3333_3333, new], "v{ver}");
        assert_eq!(out.len(), raw.len());
    }
    // A Play action naming the old ID in a layout that cannot be read: refused, not left stale.
    let mut raw = bank(145, old, &[(old, 0, 0)]);
    // Make the Play action's tail 2 bytes longer (neither 0 nor 4 trailing bytes).
    let hirc = raw.windows(4).position(|w| w == b"HIRC").unwrap();
    let n = raw.len();
    raw.extend_from_slice(&[0, 0]);
    let sz = u32_at(&raw, hirc + 4) + 2;
    raw[hirc + 4..hirc + 8].copy_from_slice(&sz.to_le_bytes());
    // last object is the Play action: its body size is 4 bytes before its body
    let body_len = 11 + 1 + 1 + 1 + 8;
    let len_at = n - body_len - 4;
    raw[len_at..len_at + 4].copy_from_slice(&((body_len + 2) as u32).to_le_bytes());
    let e = retarget_bnk(&raw, path).unwrap_err().to_string();
    assert!(e.contains("cannot be read"), "{e}");
    // Moving to its own stem changes nothing.
    let own = bank(145, wwise_hash("foo_events"), &[]);
    assert_eq!(retarget_bnk(&own, "a/b/foo_events.bnk").unwrap(), own);
}

/// The decoder limits (nesting, counts, work budget) reject no real BIN: every object and
/// patch of the stock BINs of the core and champion WADs decodes and re-encodes byte for byte.
#[test]
#[ignore = "reads the real League install; run with --ignored --nocapture"]
fn stock_bins_decode_and_roundtrip() {
    use crate::game::index::{test_support::real_game_dir, GameIndex};
    use rayon::prelude::*;
    let Some(gd) = real_game_dir() else {
        eprintln!("no League install found, skipping");
        return;
    };
    let gi = GameIndex::build(&gd).unwrap();
    let wads: Vec<String> = gi
        .wads()
        .iter()
        .filter(|w| {
            let l = w.rel.to_ascii_lowercase();
            w.name.locale.is_none()
                && (l.contains("/champions/") || !l.contains("/maps/") || l.ends_with("map11.wad.client"))
        })
        .map(|w| w.rel.clone())
        .collect();
    let (bins, objects, failures, max_depth) = wads
        .par_iter()
        .map(|rel| {
            let (mut b, mut o, mut f, mut d) = (0usize, 0usize, Vec::new(), 0usize);
            let Ok(toc) = gi.toc(rel) else { return (0, 0, f, 0) };
            let Ok(r) = gi.reader(rel) else { return (0, 0, f, 0) };
            for e in toc.entries() {
                let Ok(head) = r.head(e, 4) else { continue };
                if !is_prop_like(&head) {
                    continue;
                }
                let Ok(data) = r.entry(e) else { continue };
                let Ok(pb) = PropBin::parse(&data) else { continue };
                b += 1;
                for (i, blob) in pb.objects.iter().enumerate() {
                    o += 1;
                    match decode_object(pb.classes[i], blob) {
                        Ok(obj) => {
                            d = d.max(obj.fields.iter().map(|f| depth_of(&f.value)).max().unwrap_or(0));
                            if encode_object(&obj).ok().as_deref() != Some(blob.as_slice()) {
                                f.push(format!("{rel} {:016x} object {i}: re-encodes differently", e.path_hash));
                            }
                        }
                        Err(err) => f.push(format!("{rel} {:016x} object {i}: {err}", e.path_hash)),
                    }
                }
                for p in &pb.patches {
                    if let Err(err) = p.decode() {
                        f.push(format!("{rel} {:016x} patch: {err}", e.path_hash));
                    }
                }
            }
            (b, o, f, d)
        })
        .reduce(|| (0, 0, Vec::new(), 0), |a, b| (a.0 + b.0, a.1 + b.1, [a.2, b.2].concat(), a.3.max(b.3)));
    eprintln!(
        "{} WADs, {bins} BINs, {objects} objects, deepest nesting {max_depth}, {} failure(s)",
        wads.len(),
        failures.len()
    );
    for f in failures.iter().take(20) {
        eprintln!("  {f}");
    }
    assert!(failures.is_empty());
    assert!(max_depth < MAX_NESTING / 2, "stock nesting {max_depth} is close to the limit");
}

fn depth_of(v: &BinValue) -> usize {
    match v {
        BinValue::List(_, _, items) => 1 + items.iter().map(depth_of).max().unwrap_or(0),
        BinValue::Option(_, Some(x)) => 1 + depth_of(x),
        BinValue::Option(_, None) | BinValue::Struct(_, None) => 1,
        BinValue::Map(_, _, pairs) => 1 + pairs.iter().map(|(k, x)| depth_of(k).max(depth_of(x))).max().unwrap_or(0),
        BinValue::Struct(_, Some(st)) => 1 + st.fields.iter().map(|f| depth_of(&f.value)).max().unwrap_or(0),
        _ => 0,
    }
}

#[test]
fn file_hashes_inside_lists_are_rewritten() {
    let hs = [h("assets/a.skn"), h("assets/b.skn"), h("assets/c.skn")];
    let raw = container(false, 3, &[], &[(9, object(1, &[file_list_field(2, &hs)]))], &[]);
    let mut pb = PropBin::parse(&raw).unwrap();
    let mut r = HashMap::new();
    r.insert(hs[2], "assets/slot/z.skn".to_string());
    assert_eq!(pb.rewrite_paths(&r).unwrap(), 1);
    let obj = decode_object(9, &pb.objects[0]).unwrap();
    match &obj.fields[0].value {
        BinValue::List(_, KIND_FILE, items) => {
            assert_eq!(items[2], BinValue::Fixed(KIND_FILE, h("assets/slot/z.skn").to_le_bytes().to_vec()))
        }
        other => panic!("{other:?}"),
    }
}

/// An editing tool's notes after the last object (no stock BIN has any) survive every rewrite and
/// stay after the padding objects; a PTCH, whose patches end the file, is refused with any.
#[test]
fn bytes_after_the_last_object_are_kept() {
    let mut pb = PropBin { dependencies: vec![b"data/a.bin".to_vec()], ..Default::default() };
    pb.append_dummy_keyed(100, 0, 1).unwrap();
    let plain = pb.to_bytes();
    let notes = b"{\"tool\":\"notes\"}\x01\0\0\0MAP\0";
    let mut with = plain.clone();
    with.extend_from_slice(notes);
    let mut p = PropBin::parse(&with).unwrap();
    assert_eq!((p.trailing.as_slice(), p.objects.len()), (&notes[..], 1));
    assert_eq!(p.to_bytes(), with);
    let red: HashMap<u64, String> = [(xxh64(b"data/a.bin", 0), "data/longer_name.bin".to_string())].into();
    assert_eq!(p.rewrite_paths(&red).unwrap(), 1);
    assert!(p.to_bytes().ends_with(notes));
    let padded = pad_prop_exact(&with, 5000, 3).unwrap();
    assert!(padded.len() == 5000 && padded.ends_with(notes));
    assert!(PropBin::parse(&padded).unwrap().objects.len() > 1);
    let mut ptch = PropBin { ptch_header: Some([1, 0, 0, 0, 0, 0, 0, 0]), ..pb }.to_bytes();
    PropBin::parse(&ptch).unwrap();
    ptch.push(0);
    assert!(PropBin::parse(&ptch).is_err());
}
