use super::raw::is_raw_tga;
use super::*;
use crate::formats::propbin::{build_stub_bin, wwise_hash, KIND_STRING};
use crate::formats::textures::{tests::tiny_tex, tex_to_dds};
use crate::packing::fit::{fit, fit_t0, is_counted_anm, size_field_rule, PayloadSize};
use xxhash_rust::xxh3::xxh3_64;

fn slot(typ: u8, usz: u32, csz: u32) -> TocEntry {
    TocEntry {
        path_hash: 1,
        off: 0,
        csz,
        usz,
        typ,
        subchunk_count: 0,
        duplicate: false,
        first_subchunk: 0,
        checksum: 0x0123_4567_89AB_CDEF,
    }
}

/// The decoded bytes of a stored chunk (the solver's skippable frame decodes to nothing).
fn unzstd(b: &[u8]) -> Vec<u8> {
    zstd::stream::decode_all(b).unwrap()
}

#[test]
fn prop_into_t3_slot() {
    let stub = build_stub_bin("assets/x/y.bin");
    let s = slot(3, 5000, 1100);
    let out = prepare_for_slot(&stub, PayloadKind::Prop, &s, "data/x.bin").unwrap();
    assert_eq!(out.len(), 1100);
    assert_eq!(xxh3_64(&out), s.checksum);
    let dec = unzstd(&out);
    assert_eq!(dec.len(), 5000);
    assert_eq!(PropBin::parse(&dec).unwrap().dependencies[0], b"assets/x/y.bin");
    // Gap 1..20 is impossible for PROP.
    let s2 = slot(3, stub.len() as u32 + 10, 1100);
    assert!(prepare_for_slot(&stub, PayloadKind::Prop, &s2, "data/x.bin").is_err());
}

#[test]
fn kind_must_match_bytes() {
    let stub = build_stub_bin("assets/x/y.bin");
    let s = slot(3, 5000, 1100);
    assert!(prepare_for_slot(&stub, PayloadKind::Generic, &s, "x").is_err());
    assert!(prepare_for_slot(b"plain bytes", PayloadKind::Prop, &s, "x").is_err());
}

#[test]
fn tex_rule() {
    let tex = tiny_tex(64, 64);
    // Exact size: stored as TEX.
    let s = slot(3, tex.len() as u32, 4000);
    let out = prepare_for_slot(&tex, PayloadKind::Tex, &s, "a.tex").unwrap();
    assert!(unzstd(&out).starts_with(b"TEX\0"));
    // Needs padding: becomes DDS, zero padded.
    let s = slot(3, tex.len() as u32 + 1000, 4000);
    let out = prepare_for_slot(&tex, PayloadKind::Tex, &s, "a.tex").unwrap();
    let dec = unzstd(&out);
    assert!(dec.starts_with(b"DDS "));
    assert_eq!(dec.len(), tex.len() + 1000);
    // Room for padding but not for the DDS header growth: refused.
    let s = slot(3, tex.len() as u32 + 50, 4000);
    assert!(prepare_for_slot(&tex, PayloadKind::Tex, &s, "a.tex").is_err());
    // Unconvertible TEX (unknown format code) only fits exactly.
    let mut odd = tex.clone();
    odd[9] = 99;
    let s = slot(3, odd.len() as u32 + 1000, 4000);
    assert!(prepare_for_slot(&odd, PayloadKind::Tex, &s, "a.tex").is_err());
    let s = slot(3, odd.len() as u32, 4000);
    assert!(prepare_for_slot(&odd, PayloadKind::Tex, &s, "a.tex").is_ok());
    // A raw slot gets the DDS conversion (a TEX breaks on trailing bytes).
    let s = slot(0, tex.len() as u32 + 4000, tex.len() as u32 + 4000);
    let out = prepare_for_slot(&tex, PayloadKind::Tex, &s, "a.tex").unwrap();
    assert!(out.starts_with(b"DDS "));
    assert_eq!(xxh3_64(&out), s.checksum);
    // An unconvertible TEX never goes raw.
    assert!(prepare_for_slot(&odd, PayloadKind::Tex, &s, "a.tex").is_err());
    assert!(!raw_slot_ok(&odd, Some("a.tex")) && raw_slot_ok(&tex, Some("a.tex")));
}

fn skl(len: usize) -> Vec<u8> {
    let mut v = (len as u32).to_le_bytes().to_vec();
    v.extend_from_slice(&0x22FD_4FC3u32.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.resize(len, 0x5A);
    v
}

/// A complete SKL with bones of these names, whose size field counts all but the names.
fn skl_with_bones(names: &[&str]) -> Vec<u8> {
    let n = names.len();
    let (list, used) = (64 + n * 100, 64 + n * 108);
    let names_at = used + n * 2;
    let mut v = skl(names_at);
    v[12..64].fill(0);
    v[14..16].copy_from_slice(&(n as u16).to_le_bytes());
    for (at, x) in [(16, n), (20, 64), (24, list), (28, used), (40, names_at)] {
        v[at..at + 4].copy_from_slice(&(x as u32).to_le_bytes());
    }
    for (i, name) in names.iter().enumerate() {
        let field = 64 + i * 100 + 96;
        let distance = (v.len() - field) as u32;
        v[field..field + 4].copy_from_slice(&distance.to_le_bytes());
        v.extend_from_slice(name.as_bytes());
        v.push(0);
    }
    v
}

/// An ANM whose size field at 12 counts the bytes after the first 12 (`r3d2anmd` v5, `r3d2canm` v1).
fn anm(magic: &[u8; 8], ver: u32, len: usize) -> Vec<u8> {
    anm_counting(magic, ver, len, len - 12)
}

/// An ANM whose size field at 12 holds `field`.
fn anm_counting(magic: &[u8; 8], ver: u32, len: usize, field: usize) -> Vec<u8> {
    let mut v = magic.to_vec();
    v.extend_from_slice(&ver.to_le_bytes());
    v.extend_from_slice(&(field as u32).to_le_bytes());
    v.resize(len, 0x3C);
    v
}

#[test]
fn skl_anm_size_fields() {
    let data = skl(3000);
    assert_eq!(PayloadKind::detect(&data), PayloadKind::Skl);
    // Type 3: the decoded SKL states the padded size.
    let s3 = slot(3, 5000, 2000);
    let dec = unzstd(&prepare_for_slot(&data, PayloadKind::Skl, &s3, "x.skl").unwrap());
    assert_eq!(dec.len(), 5000);
    assert_eq!(u32::from_le_bytes(dec[0..4].try_into().unwrap()), 5000);
    assert!(dec[3000..].iter().all(|&b| b == 0));
    // Type 0: the size covers the whole slot, solver bytes included.
    let s0 = slot(0, 6000, 6000);
    let out = prepare_for_slot(&data, PayloadKind::Skl, &s0, "x.skl").unwrap();
    assert_eq!(u32::from_le_bytes(out[0..4].try_into().unwrap()), 6000);
    assert_eq!(xxh3_64(&out), s0.checksum);
    // Exact fit: untouched.
    let s = slot(3, 3000, 2000);
    assert_eq!(unzstd(&prepare_for_slot(&data, PayloadKind::Skl, &s, "x.skl").unwrap()), data);
    for (m, v) in [(b"r3d2anmd", 5u32), (b"r3d2canm", 1), (b"r3d2anmd", 4)] {
        let a = anm(m, v, 4000);
        assert_eq!(PayloadKind::detect(&a), PayloadKind::Anm);
        let dec = unzstd(&prepare_for_slot(&a, PayloadKind::Anm, &slot(3, 7000, 3000), "x.anm").unwrap());
        assert_eq!(u32::from_le_bytes(dec[12..16].try_into().unwrap()), 7000 - 12);
        let out = prepare_for_slot(&a, PayloadKind::Anm, &slot(0, 9000, 9000), "x.anm").unwrap();
        assert_eq!(u32::from_le_bytes(out[12..16].try_into().unwrap()), 9000 - 12);
        assert!(raw_slot_ok(&a, None));
    }
    assert_eq!(size_field_rule(&anm(b"r3d2anmd", 5, 4000)), Some((12, 12)));
    // An `r3d2anmd` v4 or v5 whose field counts the whole file (what modding tools export) is padded
    // too, and then holds the stock relation (padded length - 12), in type-3 and type-0 slots. Only
    // the field changes. Stored at its own size it is not touched: those are the bytes the mod's
    // author tested.
    for ver in [4, 5] {
        let full = anm_counting(b"r3d2anmd", ver, 4000, 4000);
        assert_eq!(size_field_rule(&full), Some((12, 12)));
        assert!(PayloadSize::measure(&full).padded.is_some());
        assert!(raw_slot_ok(&full, None));
        let same_but_size = |out: &[u8]| out[..12] == full[..12] && out[16..4000] == full[16..];
        let dec = unzstd(&prepare_for_slot(&full, PayloadKind::Anm, &slot(3, 7000, 3000), "x.anm").unwrap());
        assert_eq!(dec.len(), 7000);
        assert_eq!(u32::from_le_bytes(dec[12..16].try_into().unwrap()), 7000 - 12);
        assert!(same_but_size(&dec) && dec[4000..].iter().all(|&b| b == 0));
        let out = prepare_for_slot(&full, PayloadKind::Anm, &slot(0, 9000, 9000), "x.anm").unwrap();
        assert_eq!(u32::from_le_bytes(out[12..16].try_into().unwrap()), 9000 - 12);
        assert!(same_but_size(&out));
        let exact = prepare_for_slot(&full, PayloadKind::Anm, &slot(3, 4000, 3000), "x.anm").unwrap();
        assert_eq!(unzstd(&exact), full);
    }
    // Only the known relations are padded. Another gap (an SKL field 3 bytes short, an ANM 7 bytes),
    // another version (`r3d2anmd` v3), a v4 or v5 field one byte off or a field that is not a size:
    // exact size only.
    for odd in [
        anm_counting(b"r3d2anmd", 4, 4000, 3999),
        anm_counting(b"r3d2anmd", 4, 4000, 4001),
        anm_counting(b"r3d2anmd", 4, 4000, 4000 - 7),
        anm_counting(b"r3d2canm", 1, 4000, 4000),
        anm_counting(b"r3d2anmd", 3, 4000, 4000 - 12),
        anm_counting(b"r3d2anmd", 5, 4000, 4000 - 7),
        anm_counting(b"r3d2anmd", 5, 4000, 3999),
        anm_counting(b"r3d2canm", 1, 4000, 4000 - 8),
        anm_counting(b"r3d2anmd", 5, 4000, 4001),
    ] {
        assert_eq!(size_field_rule(&odd), None);
        assert!(PayloadSize::measure(&odd).padded.is_none());
        assert!(!raw_slot_ok(&odd, None));
        assert!(prepare_for_slot(&odd, PayloadKind::Anm, &slot(3, 7000, 3000), "x.anm").is_err());
        assert!(prepare_for_slot(&odd, PayloadKind::Anm, &slot(3, 4000, 3000), "x.anm").is_ok());
    }
    let mut skl_v1 = skl(3000);
    skl_v1[8..12].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(size_field_rule(&skl_v1), None);
    let mut skl_short = skl(3000);
    skl_short[0..4].copy_from_slice(&2997u32.to_le_bytes());
    assert_eq!(size_field_rule(&skl_short), None);
    // The same SKL when what its field leaves out is zeros (padded by a tool): padded further,
    // the field counts the whole slot; at its own size it is not touched.
    let mut skl_zeros = skl(3000);
    skl_zeros.resize(3016, 0);
    assert_eq!(size_field_rule(&skl_zeros), Some((0, 0)));
    let dec = unzstd(&prepare_for_slot(&skl_zeros, PayloadKind::Skl, &slot(3, 5000, 2000), "x.skl").unwrap());
    assert_eq!(u32::from_le_bytes(dec[0..4].try_into().unwrap()), 5000);
    assert!(dec[4..3000] == skl_zeros[4..3000] && dec[3000..].iter().all(|&b| b == 0));
    assert_eq!(
        unzstd(&prepare_for_slot(&skl_zeros, PayloadKind::Skl, &slot(3, 3016, 2000), "x.skl").unwrap()),
        skl_zeros
    );
    skl_zeros[3015] = 1;
    assert_eq!(size_field_rule(&skl_zeros), None);
    // A complete SKL whose field leaves out the bone names, as some tools write it: padded, the field
    // counts the whole slot; at its own size it is not touched.
    let named = skl_with_bones(&["Root", "Spine", "L_Hand"]);
    let len = named.len();
    assert!(u32::from_le_bytes(named[..4].try_into().unwrap()) < len as u32);
    assert_eq!(size_field_rule(&named), Some((0, 0)));
    let dec = unzstd(&prepare_for_slot(&named, PayloadKind::Skl, &slot(3, 5000, 2000), "x.skl").unwrap());
    assert_eq!(u32::from_le_bytes(dec[0..4].try_into().unwrap()), 5000);
    assert!(dec[4..len] == named[4..] && dec[len..].iter().all(|&b| b == 0));
    let exact = prepare_for_slot(&named, PayloadKind::Skl, &slot(3, len as u32, 2000), "x.skl").unwrap();
    assert_eq!(unzstd(&exact), named);
    assert_eq!(size_field_rule(&[&named[..], &[0; 3]].concat()), Some((0, 0)));
    // Not when a part of it is missing, or when something follows the names.
    assert_eq!(size_field_rule(&named[..len - 1]), None);
    assert_eq!(size_field_rule(&named[..len - 9]), None);
    assert_eq!(size_field_rule(&[&named[..], b"more"].concat()), None);
    let mut far = named.clone();
    far[28..32].copy_from_slice(&(len as u32).to_le_bytes());
    assert_eq!(size_field_rule(&far), None);
    // A layout whose field does not hold the size relation: exact fit only.
    let mut old = anm(b"r3d2anmd", 3, 4000);
    old[12..16].copy_from_slice(&77u32.to_le_bytes());
    assert!(prepare_for_slot(&old, PayloadKind::Anm, &slot(3, 7000, 3000), "x.anm").is_err());
    assert!(prepare_for_slot(&old, PayloadKind::Anm, &slot(3, 4000, 3000), "x.anm").is_ok());
    assert!(!raw_slot_ok(&old, None));
    let p = PayloadSize::measure(&old);
    assert!(p.padded.is_none());
    assert!(fit(&p, SlotDims { typ: 3, usz: 7000, csz: 3000 }).is_err());
    assert!(fit_t0(&p, 9000).is_err());
    let p = PayloadSize::measure(&data);
    assert!(fit_t0(&p, 6000).is_ok());
}

#[test]
fn prop_in_a_raw_slot() {
    let mut pb = PropBin::default();
    for i in 0..40u32 {
        let s = format!("assets/characters/x/skins/base/file_{i}.tex");
        let mut blob = Vec::new();
        blob.extend_from_slice(&(0x100 + i).to_le_bytes());
        blob.extend_from_slice(&1u16.to_le_bytes());
        blob.extend_from_slice(&0x55u32.to_le_bytes());
        blob.push(KIND_STRING);
        blob.extend_from_slice(&(s.len() as u16).to_le_bytes());
        blob.extend_from_slice(s.as_bytes());
        pb.classes.push(0x77);
        pb.objects.push(blob);
    }
    let bin = pb.to_bytes();
    assert!(raw_slot_ok(&bin, None));
    let len = bin.len() as u64;
    let p = PayloadSize::measure(&bin);
    let smallest = (len + 1..len + 5000).find(|&usz| fit_t0(&p, usz).is_ok()).expect("no raw slot size accepted");
    for usz in [smallest, len + 70_000] {
        assert!(fit_t0(&p, usz).is_ok(), "usz {usz}");
        let s0 = slot(0, usz as u32, usz as u32);
        let out = prepare_for_slot(&bin, PayloadKind::Prop, &s0, "x.bin").unwrap();
        assert_eq!(out.len() as u64, usz);
        assert_eq!(xxh3_64(&out), s0.checksum);
        // Still a PROP holding the original objects first (the solved bytes sit in a dummy string).
        let back = PropBin::parse(&out).unwrap();
        assert_eq!(&back.objects[..pb.objects.len()], &pb.objects[..]);
    }
    // One byte less: the aligner refuses as well.
    let short = slot(0, smallest as u32 - 1, smallest as u32 - 1);
    assert!(prepare_for_slot(&bin, PayloadKind::Prop, &short, "x.bin").is_err());
    // PTCH BINs never go raw.
    let ptch = PropBin { ptch_header: Some([1, 0, 0, 0, 0, 0, 0, 0]), ..pb }.to_bytes();
    assert!(!raw_slot_ok(&ptch, None));
}

#[test]
fn bank_retarget_and_raw() {
    let mut bnk = Vec::new();
    bnk.extend_from_slice(b"BKHD");
    bnk.extend_from_slice(&16u32.to_le_bytes());
    bnk.extend_from_slice(&[0x11u8; 16]);
    bnk.extend_from_slice(b"HIRC");
    bnk.extend_from_slice(&100u32.to_le_bytes());
    bnk.extend_from_slice(&[0x22u8; 100]);
    let s = slot(0, 8192, 8192);
    let out = prepare_for_slot(&bnk, PayloadKind::Bank, &s, "assets/sounds/x/foo_events.bnk").unwrap();
    assert_eq!(out.len(), 8192);
    assert_eq!(xxh3_64(&out), s.checksum);
    let id = u32::from_le_bytes(out[12..16].try_into().unwrap());
    assert_eq!(id, wwise_hash("foo_events"));
    let s3 = slot(3, 4000, 600);
    let out3 = prepare_for_slot(&bnk, PayloadKind::Bank, &s3, "assets/sounds/x/foo_events.bnk").unwrap();
    let dec = unzstd(&out3);
    assert_eq!(dec.len(), 4000);
    assert_eq!(&dec[dec.len() - 108..dec.len() - 104], b"HIRC");
}

#[test]
fn mapgeo_padding() {
    // OEGM v17: 0 sampler defs, 0 vertex element groups, 1 vertex buffer of 3 bytes, tail.
    let mut m = Vec::new();
    m.extend_from_slice(b"OEGM");
    m.extend_from_slice(&17u32.to_le_bytes());
    m.extend_from_slice(&0u32.to_le_bytes());
    m.extend_from_slice(&0u32.to_le_bytes());
    m.extend_from_slice(&1u32.to_le_bytes());
    m.push(1);
    m.extend_from_slice(&3u32.to_le_bytes());
    m.extend_from_slice(&[9, 9, 9]);
    m.extend_from_slice(b"TAIL-DATA");
    assert!(pad_mapgeo_exact(&m, m.len() + 4).is_err());
    let p = pad_mapgeo_exact(&m, m.len() + 2_100_000).unwrap();
    assert_eq!(p.len(), m.len() + 2_100_000);
    assert_eq!(u32::from_le_bytes(p[16..20].try_into().unwrap()), 4);
    assert!(p.ends_with(b"TAIL-DATA"));
    let s = slot(3, m.len() as u32 + 64, 600);
    assert!(prepare_for_slot(&m, PayloadKind::MapGeo, &s, "x.mapgeo").is_ok());
}

/// OEGM vertex buffer table after a header of `version`, with `samplers` names (v13-15) or
/// sampler definitions (v17+), one declaration and one 3-byte vertex buffer, then a tail.
fn mapgeo(version: u32, samplers: &[&str]) -> Vec<u8> {
    let mut m = b"OEGM".to_vec();
    m.extend_from_slice(&version.to_le_bytes());
    if version >= 17 {
        m.extend_from_slice(&(samplers.len() as u32).to_le_bytes());
    }
    for (i, s) in samplers.iter().enumerate() {
        if version >= 17 {
            m.extend_from_slice(&(i as u32).to_le_bytes());
        }
        m.extend_from_slice(&(s.len() as u32).to_le_bytes());
        m.extend_from_slice(s.as_bytes());
    }
    m.extend_from_slice(&1u32.to_le_bytes());
    m.extend_from_slice(&[0x11; 128]);
    m.extend_from_slice(&1u32.to_le_bytes());
    m.push(1);
    m.extend_from_slice(&3u32.to_le_bytes());
    m.extend_from_slice(&[9, 9, 9]);
    m.extend_from_slice(b"TAIL-DATA");
    m
}

/// v13-15 hold two sampler names and no separate-point-lights byte (only v5/v6 have it): read
/// otherwise, the dummy buffers go to a wrong offset. v16 (no known layout) and versions outside
/// 13-18 are refused.
#[test]
fn mapgeo_headers_by_version() {
    for v in [13u32, 14, 15, 17, 18] {
        let m = mapgeo(v, &["BAKED_DIFFUSE_TEXTURE", "BAKED_SHADOW"]);
        let vb_count_at = m.len() - 9 - 3 - 4 - 1 - 4;
        let p = pad_mapgeo_exact(&m, m.len() + 700).unwrap_or_else(|e| panic!("v{v}: {e:#}"));
        assert_eq!(p.len(), m.len() + 700);
        assert_eq!(u32::from_le_bytes(p[vb_count_at..vb_count_at + 4].try_into().unwrap()), 2, "v{v}");
        assert_eq!(&p[..vb_count_at], &m[..vb_count_at], "v{v}: header untouched");
        assert!(p.ends_with(b"TAIL-DATA"));
        // The original buffer is still first, the dummy (visibility 128) right after it.
        let first = vb_count_at + 4;
        assert_eq!(&p[first..first + 8], &m[first..first + 8]);
        assert_eq!(p[first + 8], 128);
    }
    for v in [12u32, 16, 19] {
        let m = mapgeo(v, &["A", "B"]);
        assert!(pad_mapgeo_exact(&m, m.len() + 700).is_err(), "v{v}");
    }
}

/// Path hashes of the objects a padded PROP holds beyond `before` objects.
fn dummy_names(bytes: &[u8], before: usize) -> Vec<u32> {
    PropBin::parse(bytes).unwrap().objects[before..]
        .iter()
        .map(|b| u32::from_le_bytes(b[0..4].try_into().unwrap()))
        .collect()
}

/// PROP padding objects are named after the slot, so BINs loaded together never carry objects with the
/// same names.
#[test]
fn prop_padding_is_named_after_the_slot() {
    let stub = build_stub_bin("assets/x/y.bin");
    let mut a = slot(3, 200_000, 1500);
    let mut b = a;
    a.path_hash = 0x1111;
    b.path_hash = 0x2222;
    let unz = |t: &TocEntry| unzstd(&prepare_for_slot(&stub, PayloadKind::Prop, t, "x.bin").unwrap());
    let (pa, pb) = (unz(&a), unz(&b));
    let (na, nb) = (dummy_names(&pa, 0), dummy_names(&pb, 0));
    assert!(na.len() >= 2 && nb.len() >= 2);
    assert!(na.iter().all(|h| !nb.contains(h)), "{na:x?} {nb:x?}");
    // Raw slots too.
    let (ra, rb) = (slot(0, 9000, 9000), TocEntry { path_hash: 0x3333, ..slot(0, 9000, 9000) });
    let xa = prepare_for_slot(&stub, PayloadKind::Prop, &ra, "x.bin").unwrap();
    let xb = prepare_for_slot(&stub, PayloadKind::Prop, &rb, "x.bin").unwrap();
    assert!(dummy_names(&xa, 0).iter().all(|h| !dummy_names(&xb, 0).contains(h)));
    // A dummy never takes the name of one of the BIN's own objects.
    let mut own = PropBin::parse(&stub).unwrap();
    let taken = PropBin::parse(&pa).unwrap().objects[0][0..4].to_vec();
    let mut o = taken.clone();
    o.extend_from_slice(&0u16.to_le_bytes());
    own.objects.push(o);
    own.classes.push(5);
    let with_obj = own.to_bytes();
    let pc = unzstd(&prepare_for_slot(&with_obj, PayloadKind::Prop, &a, "x.bin").unwrap());
    let names = dummy_names(&pc, 1);
    assert!(!names.contains(&u32::from_le_bytes(taken[..4].try_into().unwrap())));
}

/// `aligns` gives the verdict of `prepare_for_slot` at every slot size around the limit (PROP and a
/// bank, whose ID comes from the slot path).
#[test]
fn aligns_matches_the_real_write() {
    let stub = build_stub_bin("assets/characters/x/skins/skin0/some_hosted_bin_path.bin");
    let bank = crate::formats::propbin::tests::bank(145, 0x1234_5678, &[(0x1234_5678, 1, 0)]);
    for (data, kind, path) in
        [(&stub, PayloadKind::Prop, "a/b.bin"), (&bank, PayloadKind::Bank, "assets/sounds/q/zz_events.bnk")]
    {
        for csz in 60u32..200 {
            for usz in [data.len() as u32, data.len() as u32 + 30, 3000] {
                let e = TocEntry { path_hash: 0xABCD, ..slot(3, usz, csz) };
                let real = prepare_for_slot(data, kind, &e, path).is_ok();
                let probe = aligns(data, SlotDims::from(&e), e.path_hash, path);
                assert_eq!(real, probe, "{kind:?} usz {usz} csz {csz}");
            }
        }
    }
}

/// Random, truncated and corrupted payloads never make a format parser of slot preparation panic.
#[test]
fn fuzz_slot_formats_never_panic() {
    let mut st = 0x9E37_79B9u64;
    let mut rnd = move || {
        st ^= st << 13;
        st ^= st >> 7;
        st ^= st << 17;
        st
    };
    let magics: [&[u8]; 11] = [
        b"PROP",
        b"TEX\0",
        b"DDS ",
        b"BKHD",
        b"OEGM",
        b"r3d2anmd",
        b"r3d2canm",
        b"PTCH",
        b"\x00\x00\x00\x00\xC3\x4F\xFD\x22",
        b"\x00\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        b"\x00\x00\x0a\x00\x00\x00\x00\x00\x00\x00\x00\x00",
    ];
    for it in 0..3000 {
        let m = magics[(rnd() % magics.len() as u64) as usize];
        let len = (rnd() % 2000) as usize;
        let mut d = m.to_vec();
        for _ in 0..len {
            d.push(if rnd() % 3 == 0 { 0 } else { rnd() as u8 });
        }
        if d.len() >= 20 && rnd() % 2 == 0 {
            let v = [(rnd() % (d.len() as u64 + 64)) as u32, u32::MAX, 13, 17][(rnd() % 4) as usize];
            let o = [4usize, 8, 12, 16][(rnd() % 4) as usize];
            d[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        let typ = if rnd() % 2 == 0 { 0 } else { 3 };
        let usz = d.len() as u64 + 241 + rnd() % 3000;
        let csz = if typ == 0 { usz } else { 1 + rnd() % 3000 };
        let dd = d.clone();
        let r = std::panic::catch_unwind(move || {
            let kind = PayloadKind::detect(&dd);
            let p = PayloadSize::measure(&dd);
            let _ = fit(&p, SlotDims { typ, usz, csz });
            let _ = raw_slot_ok(&dd, Some("a.tga"));
            let _ = is_raw_tga(&dd);
            let _ = size_field_rule(&dd);
            let _ = pad_mapgeo_exact(&dd, dd.len() + 5);
            let _ = tex_to_dds(&dd);
            let _ = prepare_for_slot(
                &dd,
                kind,
                &TocEntry { path_hash: 9, ..slot(typ, usz as u32, csz as u32) },
                "a/b_events.bnk",
            );
        });
        assert!(r.is_ok(), "panic on fuzz case {it} ({} B): {:02x?}", d.len(), &d[..d.len().min(32)]);
    }
}

#[test]
fn generic_zero_padding_and_raw() {
    // An SKN (a generic format raw slots accept).
    let mut data: Vec<u8> = (0..3000u32).map(|i| (i * 7 % 256) as u8).collect();
    data[..4].copy_from_slice(&[0x33, 0x22, 0x11, 0x00]);
    let s = slot(3, 10_000, 3500);
    let out = prepare_for_slot(&data, PayloadKind::Generic, &s, "x.skn").unwrap();
    let dec = unzstd(&out);
    assert_eq!(&dec[..3000], &data[..]);
    assert!(dec[3000..].iter().all(|&b| b == 0));
    let s0 = slot(0, 4000, 4000);
    let out0 = prepare_for_slot(&data, PayloadKind::Generic, &s0, "x.skn").unwrap();
    assert_eq!(&out0[..3000], &data[..]);
    assert_eq!(xxh3_64(&out0), s0.checksum);
    // PROP goes raw when the dummy string can hold an aligned solve block that is not the
    // slot's last block (see `prop_in_a_raw_slot`).
    let stub = build_stub_bin("a/b.bin");
    assert!(prepare_for_slot(&stub, PayloadKind::Prop, &s0, "x.bin").is_ok());
    assert!(prepare_for_slot(&stub, PayloadKind::Prop, &slot(0, 1500, 1500), "x.bin").is_err());
}

/// An `r3d2anmd` v3 states how many tracks and frames it holds, not its size: padded with zeros in
/// compressed slots when its length is exactly what they add up to, else stored at its own size only.
#[test]
fn a_v3_animation_is_padded_after_its_last_track() {
    let v3 = |tracks: u32, frames: u32, len: usize| {
        let mut v = b"r3d2anmd".to_vec();
        for x in [3, 0x0033_5893, tracks, frames, 30] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.resize(len, 0x3C);
        v
    };
    let good = v3(4, 30, 28 + 4 * (36 + 30 * 28));
    let n = good.len();
    let fits = |d: &[u8]| PayloadSize::measure(d).padded.is_some();
    assert!(is_counted_anm(&good) && fits(&good));
    let dec = unzstd(&prepare_for_slot(&good, PayloadKind::Anm, &slot(3, 7000, 3000), "x.anm").unwrap());
    assert!(dec.len() == 7000 && dec[..n] == good[..] && dec[n..].iter().all(|&b| b == 0));
    assert_eq!(unzstd(&prepare_for_slot(&good, PayloadKind::Anm, &slot(3, n as u32, 3000), "x.anm").unwrap()), good);
    // Never in a raw slot, and both sides agree on it.
    assert!(
        !raw_slot_ok(&good, None) && prepare_for_slot(&good, PayloadKind::Anm, &slot(0, 9000, 9000), "x.anm").is_err()
    );
    assert!(fit_t0(&PayloadSize::measure(&good), 9000).is_err());
    for odd in [
        v3(4, 30, n + 1),
        v3(4, 30, n - 1),
        v3(5, 30, n),
        v3(0, 30, 28),
        v3(4, 0, 28 + 4 * 36),
        v3(u32::MAX, u32::MAX, n),
        good[..20].to_vec(),
    ] {
        assert!(!is_counted_anm(&odd) && !fits(&odd));
        assert!(prepare_for_slot(&odd, PayloadKind::Anm, &slot(3, 7000, 3000), "x.anm").is_err());
    }
}

/// Every stock mapgeo pads (a 5-byte and a 2 MB gap) and keeps its bytes after the vertex
/// buffer table: the header layout `pad_mapgeo_exact` reads is the one the files have.
#[test]
#[ignore = "reads the real League install; run with --ignored --nocapture"]
fn stock_mapgeo_padding() {
    use crate::game::index::{test_support::real_game_dir, GameIndex};
    use rayon::prelude::*;
    let Some(gd) = real_game_dir() else {
        eprintln!("no League install found, skipping");
        return;
    };
    let gi = GameIndex::build(&gd).unwrap();
    let maps: Vec<&str> =
        gi.wads().iter().map(|w| w.rel.as_str()).filter(|r| r.to_ascii_lowercase().contains("/maps/")).collect();
    // One line per mapgeo of a known version that does not pad as it should.
    let failed: Vec<String> = maps
        .par_iter()
        .flat_map_iter(|rel| {
            let mut out = Vec::new();
            let (Ok(toc), Ok(r)) = (gi.toc(rel), gi.reader(rel)) else { return out };
            for e in toc.entries() {
                let Ok(h) = r.head(e, 8) else { continue };
                if !h.starts_with(b"OEGM") || !matches!(h[4], 13 | 14 | 15 | 17 | 18) {
                    continue;
                }
                let Ok(d) = r.entry(e) else { continue };
                for gap in [MAPGEO_MIN_GAP, 2_000_000] {
                    let why = match pad_mapgeo_exact(&d, d.len() + gap) {
                        // Only the buffer count changes and one block of `gap` bytes is inserted.
                        Ok(p) => {
                            let common = |a: &[u8], b: &[u8]| a.iter().zip(b).take_while(|(x, y)| x == y).count();
                            let i = (common(&p, &d) + 4).min(d.len());
                            let j = i + common(&p[i..], &d[i..]);
                            if p.len() == d.len() + gap && p[j + gap..] == d[j..] {
                                continue;
                            }
                            "bytes outside the vertex buffer table changed".to_string()
                        }
                        Err(e) => format!("{e:#}"),
                    };
                    out.push(format!("{rel} {:016x} gap {gap}: {why}", e.path_hash));
                }
            }
            out
        })
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");
}
