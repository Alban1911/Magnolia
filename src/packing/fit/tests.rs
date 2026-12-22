use super::measure::{padded_form, zstd_len_at, zstd_tier, zstd_tiers_at, ZSTD_TIER_STARTS};
use super::rules::{fit_t3, prop_t0_min_gap, zstd_padding_overhead};
use super::*;
use crate::formats::propbin::{build_stub_bin, pad_prop_exact, PropBin, KIND_STRING};
use crate::formats::textures::tests::tiny_tex;
use crate::formats::wad::TocEntry;
use crate::packing::slotprep::{prepare_for_slot, raw_format_ok, raw_slot_ok};
use std::collections::{HashMap, HashSet};
use xxhash_rust::xxh64::xxh64;

impl PayloadSize {
    /// A size without the bytes, for tests that only need numbers: a paddable payload of `raw_len`
    /// bytes whose frame is `zstd_len` as-is, with the margins padding a small one may need (another
    /// zstd table) and a TEX growing by the DDS header. A bank's BKHD chunk ends before offset 1024;
    /// everything but an OEGM may go raw.
    pub(crate) fn estimate(kind: PayloadKind, raw_len: u64, zstd_len: u64) -> PayloadSize {
        let tiered = if raw_len < ZSTD_TIER_STARTS[2] { zstd_len + zstd_len / 3 + 64 } else { zstd_len };
        let padded = match kind {
            PayloadKind::Tex => Form::new(raw_len + DDS_HEADER_GROWTH, tiered + DDS_HEADER_GROWTH + zstd_len / 100),
            _ => Form::new(raw_len, tiered),
        };
        PayloadSize {
            kind,
            level: MEASURE_LEVEL,
            exact: Form::new(raw_len, zstd_len),
            padded: Some(padded),
            bkhd_end: (kind == PayloadKind::Bank).then_some(1024),
            raw_ok: kind != PayloadKind::MapGeo,
            may_shrink: 0,
        }
    }
}

/// `TEX` (12-byte header) -> `DDS` (128-byte header) growth.
const DDS_HEADER_GROWTH: u64 = 116;

fn entry(typ: u8, usz: u64, csz: u64) -> TocEntry {
    TocEntry {
        path_hash: 7,
        off: 0,
        csz: csz as u32,
        usz: usz as u32,
        typ,
        subchunk_count: 0,
        duplicate: false,
        first_subchunk: 0,
        checksum: 0xFEED_FACE_DEAD_BEEF,
    }
}

/// What `zstd_tiers_at` stands for, from fresh `zstd::bulk::compress` calls.
fn plain_tiers(data: &[u8], level: i32) -> [u64; 4] {
    let own = zstd_tier(data.len() as u64);
    let mut out = [0u64; 4];
    out[own] = zstd::bulk::compress(data, level).unwrap().len() as u64;
    for t in own + 1..4 {
        let mut buf = data.to_vec();
        buf.resize(ZSTD_TIER_STARTS[t - 1] as usize, 0);
        out[t] = zstd::bulk::compress(&buf, level).unwrap().len() as u64;
    }
    out
}

/// `got` is what `zstd_tiers_at` gives for the measured `want`: equal below the slow levels; there
/// the tiers it does not measure get a bound a little above.
fn same_tiers(got: [u64; 4], want: [u64; 4], level: i32) -> bool {
    got.iter().zip(want).all(|(&g, w)| g == w || (level >= TIGHT_LEVEL && g > w && g <= w + w / 40 + 80))
}

#[test]
fn slow_levels_bound_the_tiers_they_skip() {
    // A BIN of `n` bytes that starts with path-like strings.
    let bin = |n: usize| {
        let paths: Vec<String> = (0..n.min(60_000) / 60)
            .map(|i| format!("assets/characters/x/skins/skin{:02}/particles/x_{:06}.tex", i % 60, i * 7919 % 1_000_003))
            .collect();
        let one = build_stub_bin(&paths.join("/"));
        pad_prop_exact(&one, n + 200, 1).unwrap()
    };
    for (n, measured) in [(3_000, 3), (40_000, 1), (150_000, 1)] {
        let data = bin(n);
        assert_eq!(PayloadKind::detect(&data), PayloadKind::Prop);
        let (got, want) = (zstd_tiers_at(&data, TIGHT_LEVEL), plain_tiers(&data, TIGHT_LEVEL));
        assert!(same_tiers(got, want, TIGHT_LEVEL), "{n}: {got:?} {want:?}");
        let own = zstd_tier(data.len() as u64);
        assert_eq!(got[own..own + measured], want[own..own + measured], "{n}: the measured tiers");
    }
}

#[test]
fn a_tex_is_measured_as_is_and_as_its_dds() {
    // Its own frame as-is, then every tier of its DDS conversion.
    for (w, h) in [(64u16, 64u16), (128, 128), (256, 128)] {
        let tex = tiny_tex(w, h);
        let dds = tex_to_dds(&tex).unwrap();
        for level in [MEASURE_LEVEL, TIGHT_LEVEL] {
            let p = PayloadSize::measure_at(&tex, level);
            let tiers = plain_tiers(&tex, level);
            assert_eq!(p.kind, PayloadKind::Tex);
            assert_eq!(p.level, level);
            assert_eq!(p.exact, Form::new(tex.len() as u64, tiers[zstd_tier(tex.len() as u64)]));
            let padded = p.padded.unwrap();
            assert!(
                padded.raw_len == dds.len() as u64 && same_tiers(padded.zstd_by_tier, plain_tiers(&dds, level), level)
            );
            assert!(p.raw_ok);
        }
    }
    // An unconvertible TEX still measures its exact form and has no padded one.
    let mut bad = b"TEX\0".to_vec();
    bad.extend_from_slice(&[0xAB; 40]);
    let p = PayloadSize::measure(&bad);
    assert_eq!(p.kind, PayloadKind::Tex);
    assert_eq!(p.exact.zstd_len, zstd::bulk::compress(&bad, MEASURE_LEVEL).unwrap().len() as u64);
    assert_eq!(p.padded, None);
}

#[test]
fn cached_zstd_measures_match_plain_zstd() {
    let data: Vec<u8> = (0..40_000u32).map(|i| ((i.wrapping_mul(2654435761) >> 22) as u8) & 0x3F).collect();
    // Repeated and interleaved levels reuse the thread's compressors and scratch buffers.
    for _ in 0..2 {
        for level in [MEASURE_LEVEL, TIGHT_LEVEL, 9] {
            for n in [0usize, 10, 3000, 16 * 1024 + 1, 40_000] {
                let src = &data[..n];
                let want = plain_tiers(src, level);
                let got = zstd_tiers_at(src, level);
                assert!(same_tiers(got, want, level), "n={n} level={level}: {got:?} {want:?}");
                assert_eq!(zstd_len_at(src, level), zstd::bulk::compress(src, level).unwrap().len() as u64);
            }
        }
    }
    // A non-TEX payload's forms are unchanged too.
    let p = PayloadSize::measure_at(&data, TIGHT_LEVEL);
    let tiers = plain_tiers(&data, TIGHT_LEVEL);
    assert_eq!(p.exact, Form::new(data.len() as u64, tiers[zstd_tier(data.len() as u64)]));
    assert!(same_tiers(p.padded.unwrap().zstd_by_tier, tiers, TIGHT_LEVEL));
}

/// A tighter measurement is only worth its time for a slot that compresses, and that the payload could
/// fit once smaller.
#[test]
fn only_a_compressed_slot_is_worth_a_tighter_measurement() {
    let mut data = b"r3d2".to_vec();
    data.resize(100_000, 7);
    let len = data.len() as u64;
    let slot = |typ, usz, csz| SlotDims { typ, usz, csz };
    let p = PayloadSize { exact: Form::new(len, 50_000), ..PayloadSize::measure(&data) };
    assert!(may_fit_tighter(&p, slot(3, len, 49_000)));
    assert!(!may_fit_tighter(&p, slot(3, len, 5_000)), "too far off");
    assert!(!may_fit_tighter(&p, slot(3, len - 1, 90_000)), "too large decoded");
    assert!(!may_fit_tighter(&p, slot(0, 4 * len, 4 * len)), "a raw slot");
}

/// A payload of several MB is measured at the last level only, a smaller one at both slow ones.
#[test]
fn a_large_payload_skips_a_slow_level() {
    assert_eq!(slow_levels(1 << 20), [TIGHT_LEVEL, MAX_LEVEL]);
    assert_eq!(slow_levels(8 << 20), [MAX_LEVEL]);
}

#[test]
fn detect_kinds() {
    assert_eq!(PayloadKind::detect(b"PROP...."), PayloadKind::Prop);
    assert_eq!(PayloadKind::detect(b"PTCH...."), PayloadKind::Prop);
    assert_eq!(PayloadKind::detect(b"TEX\0...."), PayloadKind::Tex);
    assert_eq!(PayloadKind::detect(b"DDS ...."), PayloadKind::Dds);
    assert_eq!(PayloadKind::detect(b"BKHD...."), PayloadKind::Bank);
    assert_eq!(PayloadKind::detect(b"OEGM...."), PayloadKind::MapGeo);
    assert_eq!(PayloadKind::detect(b"r3d2"), PayloadKind::Generic);
    assert_eq!(PayloadKind::detect(b"ab"), PayloadKind::Generic);
}

#[test]
fn prop_gap_rule() {
    let stub = build_stub_bin("assets/a/b.bin");
    let p = PayloadSize::measure(&stub);
    assert!(p.padded.is_some());
    let n = stub.len() as u64;
    assert!(fit_t3(&p, n, 2000).is_ok());
    assert_eq!(fit_t3(&p, n + 5, 2000), Err(NoFit::GapTooSmall { gap: 5, min: 21 }));
    assert!(fit_t3(&p, n + 21, 2000).is_ok());
    assert!(matches!(fit_t3(&p, n - 1, 2000), Err(NoFit::TooLarge { .. })));
    // Raw slots: room for an aligned interior solve block inside the dummy string, not the last block.
    assert!(fit_t0(&p, 5000).is_ok());
    assert!(matches!(fit_t0(&p, 2048), Err(NoFit::BankNoRoom { .. })));
    assert_eq!(prop_t0_min_gap(n, 5000), 2049 - n);
    // Unparseable PROP: only exact slots.
    let bad = b"PROPgarbage-garbage".to_vec();
    let pb = PayloadSize::measure(&bad);
    assert!(pb.padded.is_none());
    assert_eq!(fit_t3(&pb, bad.len() as u64 + 100, 2000), Err(NoFit::NotPaddable(PayloadKind::Prop)));
}

#[test]
fn t3_budget_matches_aligner() {
    // A slot whose budget is just enough must align; one byte less must be refused.
    let data: Vec<u8> = (0..20_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    let p = PayloadSize::measure(&data);
    let usz = data.len() as u64 + 1000;
    // Find the smallest csz fit accepts.
    let mut csz = 300u64;
    while fit_t3(&p, usz, csz).is_err() {
        csz += 1;
    }
    let f = fit_t3(&p, usz, csz).unwrap();
    assert!(f.need <= f.limit);
    let out = prepare_for_slot(&data, PayloadKind::Generic, &entry(3, usz, csz), "x.skn").unwrap();
    assert_eq!(out.len() as u64, csz);
    assert!(fit_t3(&p, usz, csz - 1).is_err());
}

#[test]
fn tex_forms() {
    let tex = tiny_tex(128, 128);
    let p = PayloadSize::measure(&tex);
    let n = tex.len() as u64;
    let dds = p.padded.unwrap();
    assert_eq!(dds.raw_len, n + DDS_HEADER_GROWTH);
    // Exact TEX.
    let f = fit_t3(&p, n, 20_000).unwrap();
    assert_eq!((f.pad_bytes, f.need), (0, p.exact.zstd_len + SKIPPABLE_HEADER));
    // Gap smaller than the DDS growth: no.
    assert!(matches!(fit_t3(&p, n + 50, 20_000), Err(NoFit::TooLarge { .. })));
    // Enough room: DDS form.
    let f = fit_t3(&p, n + 500, 20_000).unwrap();
    assert_eq!(f.pad_bytes, 500 - DDS_HEADER_GROWTH);
    assert!(prepare_for_slot(&tex, PayloadKind::Tex, &entry(3, n + 500, 20_000), "a.tex").is_ok());
}

#[test]
fn t0_rules() {
    // An SKN (a generic format raw slots accept).
    let mut data = vec![5u8; 10_000];
    data[..4].copy_from_slice(&[0x33, 0x22, 0x11, 0x00]);
    let p = PayloadSize::measure(&data);
    // Room rule equals the aligner's.
    let mut usz = 10_001u64;
    while fit_t0(&p, usz).is_err() {
        usz += 1;
        assert!(usz < 12_000, "no raw slot size accepted");
    }
    assert!(prepare_for_slot(&data, PayloadKind::Generic, &entry(0, usz, usz), "x.wpk").is_ok());
    assert!(prepare_for_slot(&data, PayloadKind::Generic, &entry(0, usz - 1, usz - 1), "x.wpk").is_err());

    let mut bnk = Vec::new();
    bnk.extend_from_slice(b"BKHD");
    bnk.extend_from_slice(&24u32.to_le_bytes());
    bnk.extend_from_slice(&[1u8; 24]);
    bnk.extend_from_slice(b"DIDX");
    bnk.extend_from_slice(&3000u32.to_le_bytes());
    bnk.extend_from_slice(&[2u8; 3000]);
    let pb = PayloadSize::measure(&bnk);
    assert_eq!(pb.bkhd_end, Some(32));
    let mut usz = bnk.len() as u64 + 1;
    while fit_t0(&pb, usz).is_err() {
        usz += 1;
        assert!(usz < bnk.len() as u64 + 3000, "no raw slot size accepted");
    }
    let ok = prepare_for_slot(&bnk, PayloadKind::Bank, &entry(0, usz, usz), "a_events.bnk");
    assert!(ok.is_ok(), "{ok:?}");
    let bad = prepare_for_slot(&bnk, PayloadKind::Bank, &entry(0, usz - 1, usz - 1), "a_events.bnk");
    assert!(bad.is_err());
}

/// Raw (type 0) slots take only formats known to ignore the zeros and solver bytes behind them, never
/// a JSON, PNG, WebM or unknown blob; `fit` and `prepare_for_slot` agree.
#[test]
fn raw_slots_refuse_unknown_formats() {
    let json = br#"{"a": 1, "b": [1,2,3], "c": "some text that is long enough to matter"}"#.repeat(8);
    let png = [b"\x89PNG\r\n\x1a\n".as_slice(), &[7u8; 3000]].concat();
    let webm = [b"\x1a\x45\xdf\xa3".as_slice(), &[9u8; 3000]].concat();
    let gmsh = [b"GMSH".as_slice(), &[1u8; 3000]].concat();
    for d in [json.clone(), png, webm, gmsh] {
        let p = PayloadSize::measure(&d);
        assert!(!p.raw_ok);
        let usz = d.len() as u64 + 4096;
        let e = fit_t0(&p, usz).unwrap_err();
        assert!(matches!(e, NoFit::NotRawSafe(PayloadKind::Generic)));
        assert!(e.to_string().contains("raw (type 0)"), "{e}");
        assert!(prepare_for_slot(&d, PayloadKind::Generic, &entry(0, usz, usz), "x.bin").is_err());
        // Zstd slots are not concerned: the solver bytes sit in a skippable frame the game
        // never decodes.
        assert!(fit_t3(&p, usz, 4000).is_ok());
    }
    // Vouched generic formats: SKN, SCB, WPK, fonts, TGA (true-color raw or RLE).
    let mut tga = vec![0u8, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 2, 0, 32, 8];
    tga.extend_from_slice(&[0x40; 4 * 4 * 2]);
    let mut rle = vec![0u8, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 2, 0, 24, 0];
    rle.extend_from_slice(&[0x87, 1, 2, 3]); // 8 pixels of one color
    for d in [
        [&[0x33u8, 0x22, 0x11, 0][..], &[1u8; 500]].concat(),
        [b"r3d2Mesh".as_slice(), &[1u8; 500]].concat(),
        [b"r3d2\x01\x00\x00\x00".as_slice(), &[1u8; 500]].concat(),
        [&[0u8, 1, 0, 0][..], &[1u8; 500]].concat(),
        [b"OTTO".as_slice(), &[1u8; 500]].concat(),
        tga.clone(),
        rle.clone(),
    ] {
        assert!(raw_format_ok(&d), "{:02x?}", &d[..8]);
        let p = PayloadSize::measure(&d);
        let usz = d.len() as u64 + 2000;
        assert!(fit_t0(&p, usz).is_ok());
        assert!(prepare_for_slot(&d, PayloadKind::Generic, &entry(0, usz, usz), "x.tga").is_ok());
    }
    // Other TGA kinds (color-mapped type 1, grayscale 3, their RLE forms) and truncated pixel
    // data: refused.
    for ty in [1u8, 3, 9, 11] {
        let mut t = tga.clone();
        t[2] = ty;
        assert!(!raw_format_ok(&t), "type {ty}");
    }
    assert!(!raw_format_ok(&tga[..tga.len() - 1]));
    assert!(!raw_format_ok(&rle[..rle.len() - 1]));
    // A TGA by structure named as something else is not relocated raw by name either.
    assert!(raw_slot_ok(&tga, Some("assets/ux/cursor.tga")));
    assert!(!raw_slot_ok(&tga, Some("assets/ux/cursor.dds")));
    assert!(raw_slot_ok(&tga, None));
}

#[test]
fn growth_bound() {
    let mut pb = PropBin {
        version: 3,
        dependencies: vec![b"data/dep.bin".to_vec()],
        classes: vec![],
        objects: vec![],
        ..Default::default()
    };
    let paths: [&[u8]; 3] = [b"assets/a/one.dds", b"assets/a/two.tex", b"assets/a/keep.tex"];
    for (i, p) in paths.iter().enumerate() {
        let mut blob = Vec::new();
        blob.extend_from_slice(&(i as u32 + 1).to_le_bytes());
        blob.extend_from_slice(&1u16.to_le_bytes());
        blob.extend_from_slice(&0xAAu32.to_le_bytes());
        blob.push(KIND_STRING);
        blob.extend_from_slice(&(p.len() as u16).to_le_bytes());
        blob.extend_from_slice(p);
        pb.classes.push(0x1234);
        pb.objects.push(blob);
    }
    let bin = pb.to_bytes();
    let red: HashSet<u64> =
        ["assets/a/one.tex", "assets/a/two.tex", "data/dep.bin"].iter().map(|p| xxh64(p.as_bytes(), 0)).collect();
    let g = bin_growth_upper_bound(&bin, &red, 60);
    assert_eq!(g.occurrences, 3);
    // Real rewrite stays within the bound.
    let new = "assets/characters/zz/skins/skin99/particles/zz_some_long_path_name.tex";
    let new = &new[..new.len().min(60)];
    let mut redirects = HashMap::new();
    for h in &red {
        redirects.insert(*h, new.to_string());
    }
    let mut pb2 = PropBin::parse(&bin).unwrap();
    let n = pb2.rewrite_paths(&redirects).unwrap();
    assert!(n >= 2);
    let after = pb2.to_bytes();
    assert!(after.len() as u64 <= bin.len() as u64 + g.raw);
    assert!(zstd_len(&after) <= zstd_len(&bin) + g.zstd);

    // A grown PROP never takes an "exact" or small-gap slot: the real length is uncertain.
    let p = PayloadSize::measure(&bin).grown(g);
    assert_eq!(p.may_shrink, g.raw);
    let n = p.exact.raw_len;
    assert!(matches!(fit_t3(&p, n, 10_000), Err(NoFit::GapTooSmall { .. })));
    assert!(matches!(fit_t3(&p, n + 20, 10_000), Err(NoFit::GapTooSmall { .. })));
    let f = fit_t3(&p, n + 21, 10_000).unwrap();
    // The rewritten BIN really fits that slot.
    let real = prepare_for_slot(&after, PayloadKind::Prop, &entry(3, n + 21, 10_000), "x.bin");
    assert!(real.is_ok(), "{real:?} {f:?}");
}

/// The padding overhead model on real game files: pads sampled payloads by a range of gaps; the real
/// frame never grows more than [`zstd_padding_overhead`] says.
#[test]
#[ignore = "reads the real League install; run with --ignored --nocapture"]
fn calibrate_padding_overhead() {
    use crate::game::index::{test_support::*, GameIndex};
    use crate::packing::slotprep::{pad_to_size, slot_form};
    use rayon::prelude::*;
    let Some(gd) = real_game_dir() else {
        eprintln!("no League install found, skipping");
        return;
    };
    let gi = GameIndex::build(&gd).unwrap();
    let wads = ["Ahri.wad.client", "Ahri.fr_FR.wad.client", "UI.wad.client", "Map11.wad.client", "Common.wad.client"];
    let mut samples = sample_payloads(&gi, &wads, 40, 24 * 1024 * 1024, &ALL_KINDS);
    samples.extend(sample_payloads(&gi, &wads, 6, 128 * 1024 * 1024, &[PayloadKind::MapGeo]));
    let gaps: [usize; 9] = [21, 100, 1_000, 10_000, 100_000, 300_000, 1_000_000, 4_000_000, 20_000_000];
    // (kind, real growth, bound)
    let rows: Vec<(PayloadKind, i64, i64)> = samples
        .par_iter()
        .flat_map_iter(|(kind, _, data)| {
            let mut out = Vec::new();
            let Ok((form, fk)) = slot_form(data, *kind, data.len() + 21 + 116, "x/y_events.bnk") else { return out };
            let f = padded_form(form.len() as u64, zstd_tiers_at(&form, MEASURE_LEVEL));
            for gap in gaps {
                if gap > 4 * 1024 * 1024 && form.len() > 8 * 1024 * 1024 {
                    continue;
                }
                let usz = form.len() + gap;
                let Ok(p) = pad_to_size(&form, fk, usz, 77) else { continue };
                let grown = zstd_len(&p) as i64 - f.zstd_for_usz(usz as u64) as i64;
                out.push((*kind, grown, zstd_padding_overhead(fk, f, gap as u64) as i64));
            }
            out
        })
        .collect();
    for kind in ALL_KINDS {
        let of_kind = rows.iter().filter(|r| r.0 == kind);
        let worst = of_kind.clone().map(|r| r.1 as f64 / r.2 as f64).fold(0.0, f64::max);
        eprintln!("{kind:?}: {} cases, at most {worst:.2} of the bound", of_kind.count());
    }
    assert!(rows.iter().all(|r| r.1 <= r.2), "padding overhead bound violated");
}

/// Fit vs reality on real container slots: real payloads, slots of the cached container WADs (folder
/// in MAGNOLIA_CONTAINER_WADS) around the fit boundary, and the real `prepare_for_slot` (padding, zstd
/// and XXH3 alignment with the slot's checksum).
#[test]
#[ignore = "needs the real install and cached container WADs (MAGNOLIA_CONTAINER_WADS)"]
fn fit_vs_real_container_slots() {
    use crate::game::index::{test_support::*, GameIndex};
    use rayon::prelude::*;
    let (Some(gd), Ok(cdir)) = (real_game_dir(), std::env::var("MAGNOLIA_CONTAINER_WADS")) else {
        eprintln!("no League install found or MAGNOLIA_CONTAINER_WADS not set, skipping");
        return;
    };
    let (mut t3, mut t0) = (Vec::new(), Vec::new());
    for ent in std::fs::read_dir(&cdir).unwrap().flatten() {
        let Ok(toc) = crate::formats::wad::read_toc(&ent.path()) else { continue };
        for e in toc.iter().filter(|e| !e.duplicate) {
            match e.typ {
                3 => t3.push(*e),
                0 => t0.push(*e),
                _ => {}
            }
        }
    }
    t3.sort_by_key(|e| (e.csz, e.usz));
    t0.sort_by_key(|e| e.usz);

    let gi = GameIndex::build(&gd).unwrap();
    let wads = ["Ahri.wad.client", "Ahri.fr_FR.wad.client", "UI.wad.client", "Map11.wad.client"];
    let samples = sample_payloads(&gi, &wads, 25, 1_500_000, &ALL_KINDS);
    // For each payload: t3 slots whose usz admits it, with csz around the fit threshold.
    let cases: Vec<(usize, TocEntry)> = samples
        .iter()
        .enumerate()
        .flat_map(|(i, (_, _, d))| {
            let p = PayloadSize::measure(d);
            let admits = |e: &&TocEntry| fit_t3(&p, e.usz as u64, u32::MAX as u64).is_ok();
            let cands: Vec<TocEntry> = t3.iter().filter(admits).copied().collect();
            let k = cands.partition_point(|e| fit_t3(&p, e.usz as u64, e.csz as u64).is_err());
            let mut picks = cands[k.saturating_sub(4)..(k + 3).min(cands.len())].to_vec();
            if p.raw_ok {
                let k = t0.partition_point(|e| (e.usz as u64) <= p.exact.raw_len);
                picks.extend(&t0[k..(k + 6).min(t0.len())]);
            }
            picks.into_iter().map(move |e| (i, e))
        })
        .collect();
    // (kind, slot type, fit says yes, really fits)
    let res: Vec<(PayloadKind, u8, bool, bool)> = cases
        .par_iter()
        .map(|(i, e)| {
            let (kind, _, d) = &samples[*i];
            let yes = fit(&PayloadSize::measure(d), SlotDims::from(e)).is_ok();
            (*kind, e.typ, yes, prepare_for_slot(d, *kind, e, "test/slot/x_events.bnk").is_ok())
        })
        .collect();
    for typ in [3, 0] {
        for kind in ALL_KINDS {
            let count = |yes, real| res.iter().filter(|r| **r == (kind, typ, yes, real)).count();
            eprintln!(
                "t{typ} {kind:?}: fit yes: {} ok, {} FAILED; fit no: {} would have worked, {} impossible",
                count(true, true),
                count(true, false),
                count(false, true),
                count(false, false)
            );
        }
    }
    assert!(res.iter().all(|r| !r.2 || r.3), "fit said yes but prepare_for_slot failed");
}

/// `bin_growth_upper_bound` vs a real `PropBin::rewrite_paths` on real BINs, redirecting
/// every other referenced path to real catalog slot paths.
#[test]
#[ignore = "reads the real League install; run with --ignored --nocapture"]
fn growth_bound_on_real_bins() {
    use crate::game::index::{test_support::*, GameIndex};
    use rayon::prelude::*;
    let Some(gd) = real_game_dir() else {
        eprintln!("no League install found, skipping");
        return;
    };
    let gi = GameIndex::build(&gd).unwrap();
    let cat = crate::catalog::Catalog::embedded().unwrap();
    let new_paths: Vec<String> = cat.wads.iter().flat_map(|w| w.slots.iter().map(|s| s.p.clone())).take(5000).collect();
    let max_new = new_paths.iter().map(|p| p.len()).max().unwrap();
    let bins = sample_payloads(
        &gi,
        &["Ahri.wad.client", "UI.wad.client", "Map11.wad.client"],
        60,
        8 << 20,
        &[PayloadKind::Prop],
    );
    let rows: Vec<(u64, u64, u64, u64, u64)> = bins
        .par_iter()
        .filter_map(|(_, _, bin)| {
            let refs = crate::planning::asset::extract_bin_references(bin);
            let mut strs: Vec<&String> = refs.values().collect();
            strs.sort();
            let red: HashSet<u64> = strs.iter().step_by(2).map(|p| xxh64(p.as_bytes(), 0)).collect();
            let mut redirects = HashMap::new();
            for (i, h) in red.iter().enumerate() {
                redirects.insert(*h, new_paths[i % new_paths.len()].clone());
            }
            let g = bin_growth_upper_bound(bin, &red, max_new);
            let mut pb = PropBin::parse(bin).ok()?;
            let n = pb.rewrite_paths(&redirects).ok()?;
            let after = pb.to_bytes();
            let raw_growth = after.len() as u64 - bin.len().min(after.len()) as u64;
            let z_growth = zstd_len(&after).saturating_sub(zstd_len(bin));
            Some((n as u64, raw_growth, g.raw, z_growth, g.zstd))
        })
        .collect();
    let bad = rows.iter().filter(|r| r.1 > r.2 || r.3 > r.4).count();
    let worst_raw = rows.iter().filter(|r| r.2 > 0).map(|r| r.1 as f64 / r.2 as f64).fold(0.0, f64::max);
    let worst_z = rows.iter().filter(|r| r.4 > 0).map(|r| r.3 as f64 / r.4 as f64).fold(0.0, f64::max);
    let rewrites: u64 = rows.iter().map(|r| r.0).sum();
    eprintln!(
        "{} BINs, {rewrites} rewritten refs, max new path {max_new} B: worst actual/bound raw {worst_raw:.2}, zstd {worst_z:.2}, violations {bad}",
        rows.len()
    );
    assert_eq!(bad, 0);
}
