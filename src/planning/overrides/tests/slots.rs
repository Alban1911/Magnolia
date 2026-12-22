//! Container slots and the bytes written.

use super::super::slots::AssignedSlot;
use super::*;
use crate::formats::propbin::PropBin;
use crate::packing::fit::{fit, may_fit_tighter, NoFit, PayloadKind, PayloadSize, SlotDims};
use crate::packing::slotprep::prepare_for_slot;

#[test]
fn assign_and_finalize() {
    let root = tmp_root("assign");
    zed_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let big = noise(&[0x33, 0x22, 0x11, 0x00], 9000, 5);
    let ins = [input("zed.wad.client", SKN2, &big), input("zed.wad.client", SKN, &big)];
    let p = plan(&ins, &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    let cw = container(vec![
        cslot("assets/c/a_events.bnk", 3, 20_000, 12_000),
        cslot("assets/c/slot_a.skn", 3, 20_000, 12_000),
        cslot("assets/c/slot_b.bin", 3, 20_000, 12_000),
        cslot("assets/c/slot_c.bin", 3, 2_000, 1_500),
    ]);
    let asg = assign(&p, &cw, true).unwrap().unwrap();
    // Identical content shares one slot (any slot name: slots are universal).
    let reloc: Vec<&AssignedSlot> = asg.slots.iter().filter(|s| !s.hosted_bin).collect();
    assert_eq!(reloc.len(), 1, "{:#?}", asg.slots);
    assert_eq!(reloc[0].files.len(), 2);
    // Both names redirect to it through a synthesized `.skn` path hashing to the slot.
    let to = &reloc[0].ref_path;
    assert_eq!(wad::path_hash(to), reloc[0].slot_hash);
    assert!(to.ends_with(".skn") && to.starts_with("assets/magnolia/"), "{to}");
    // The skin BIN is written, in place or hosted.
    let skin_i = p.files.iter().position(|f| f.path_hash == wad::path_hash(SKIN_BIN)).unwrap();
    assert!(asg.bins.contains_key(&skin_i));
    let (rb, n) = &asg.bin_bytes[&skin_i];
    assert_eq!(*n, 2);
    let s = String::from_utf8_lossy(rb);
    assert!(s.contains(to.as_str()) && !s.contains(SKN) && !s.contains(SKN2));

    // Finalize with fake container TOC entries.
    let entries = toc_of(&cw);
    let cwr = finalize_container(&p, &asg, &|h| entries.get(&h).copied()).unwrap();
    assert_eq!(cwr.len(), asg.slots.len());
    for w in &cwr {
        assert_eq!(w.bytes.len(), w.entry.csz as usize);
        assert_eq!(xxhash_rust::xxh3::xxh3_64(&w.bytes), w.entry.checksum);
    }
    let sw = finalize_stock(&p, Some(&asg)).unwrap();
    assert_eq!(sw.len(), 1); // the skin BIN (in place or stub)
    assert_eq!(sw[0].bytes.len(), sw[0].entry.csz as usize);
    assert_eq!(xxhash_rust::xxh3::xxh3_64(&sw[0].bytes), sw[0].entry.checksum);

    // A file larger than every slot of every container is named once, with the largest slot; one
    // that some slot could hold decoded (here: refused on its compressed size only) is not.
    let catalog = |wads: Vec<ContainerWad>| crate::catalog::Catalog { wads, ..Default::default() };
    let small = || container(vec![cslot("assets/c/t.skn", 3, 500, 400), cslot("assets/c/u.skn", 0, 8_000, 8_000)]);
    let why = too_big_for_catalog(&p, &catalog(vec![small(), small()])).expect("9000 B fit no slot");
    assert_eq!(why.matches("0.0 MB compressed").count() + why.matches("the largest slot takes").count(), 2, "{why}");
    assert!(why.starts_with("UNHANDLED: 1 file(s)") && why.contains("(0.0 test.wad.client)"), "{why}");
    let tight = container(vec![cslot("assets/c/t.skn", 3, 20_000, 400)]);
    assert_eq!(too_big_for_catalog(&p, &catalog(vec![small(), tight])), None);

    // A container whose only free slot is too small reports why instead of failing hard.
    let tiny = container(vec![cslot("assets/c/t.skn", 3, 500, 400)]);
    let r = assign(&p, &tiny, false).unwrap();
    let f = r.unwrap_err();
    assert!(!f.hosting_stage);
    assert!(!f.reasons.is_empty());
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn hosted_bin_gets_stub() {
    // The synthesized path (longer than the stock one) makes the rewritten skin BIN outgrow
    // its stock slot (stored at its exact size): hosted + stub.
    let root = tmp_root("host");
    zed_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let big = noise(&[0x33, 0x22, 0x11, 0x00], 9000, 5);
    let p = plan(&[input("zed.wad.client", SKN2, &big)], &env).unwrap();
    let cw =
        container(vec![cslot("assets/c/slot.skn", 3, 20_000, 12_000), cslot("assets/c/host.tex", 3, 20_000, 12_000)]);
    let asg = assign(&p, &cw, true).unwrap().unwrap();
    let skin_i = p.files.iter().position(|f| f.path_hash == wad::path_hash(SKIN_BIN)).unwrap();
    let BinPlacement::Hosted { slot } = asg.bins[&skin_i] else { panic!("{:?}", asg.bins) };
    let link = asg.slots[slot].ref_path.clone();
    assert!(link.starts_with("data/magnolia/") && link.ends_with(".bin"), "{link}");
    assert_eq!(wad::path_hash(&link), asg.slots[slot].slot_hash);
    let sw = finalize_stock(&p, Some(&asg)).unwrap();
    assert_eq!(sw[0].link, link);
    // The stub really links to the hosted BIN.
    let dec = zstd::bulk::decompress(&sw[0].bytes, sw[0].entry.usz as usize + 64).unwrap();
    assert_eq!(PropBin::parse(&dec).unwrap().dependencies[0], link.as_bytes());
    std::fs::remove_dir_all(&root).ok();
}

/// `len` bytes after `magic` that zstd level 19 stores clearly smaller than level 3: short words of
/// a small vocabulary in random order.
fn wordy(magic: &[u8], len: usize, seed: u64) -> Vec<u8> {
    let vocab: Vec<Vec<u8>> =
        (0..400u32).map(|i| noise(&[0; 4], 9 + (i % 7) as usize, 1000 + i)[4..].to_vec()).collect();
    let mut x = seed | 1;
    let mut v = magic.to_vec();
    while v.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&vocab[(x % 400) as usize]);
    }
    v.truncate(len);
    v
}

/// A type-3 slot of `usz` bytes that takes `data` measured at level 19 but not at level 3.
fn near_miss_slot(path: &str, data: &[u8], usz: u64) -> ContainerSlot {
    use crate::packing::fit::{MEASURE_LEVEL, TIGHT_LEVEL};
    let (fast, tight) = (PayloadSize::measure_at(data, MEASURE_LEVEL), PayloadSize::measure_at(data, TIGHT_LEVEL));
    let csz = (300..usz).find(|&csz| fit(&tight, SlotDims { typ: 3, usz, csz }).is_ok()).expect("some slot takes it");
    let dims = SlotDims { typ: 3, usz, csz };
    assert!(matches!(fit(&fast, dims), Err(NoFit::CompressedTooLarge { .. })), "level 3 must refuse it");
    assert!(may_fit_tighter(&fast, dims));
    cslot(path, 3, usz, csz)
}

#[test]
fn near_misses_are_measured_again_tighter() {
    let root = tmp_root("near_miss");
    zed_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let big = wordy(&[0x33, 0x22, 0x11, 0x00], 60_000, 5);
    let p = plan(&[input("zed.wad.client", SKN2, &big)], &env).unwrap();
    let host = cslot("assets/c/host.tex", 3, 20_000, 12_000);
    let near = near_miss_slot("assets/c/near.skn", &big, 70_000);
    let cw = container(vec![near.clone(), host.clone()]);
    // The fast check refuses the relocated file and says that the tighter one may succeed.
    let f = assign(&p, &cw, false).unwrap().expect_err("level 3 is too large");
    assert!(f.hosting_stage, "{f:?}");
    // The tighter one places it, and what is written has the slot's exact sizes and checksum.
    let asg = assign(&p, &cw, true).unwrap().unwrap_or_else(|f| panic!("{f:?}"));
    let s = asg.slots.iter().find(|s| !s.hosted_bin).unwrap();
    assert_eq!(Some(s.slot_hash), near.hash());
    let e = type3_entry(s.slot_hash, near.u as u32, near.c as u32);
    let bytes = prepare_for_slot(&big, PayloadKind::detect(&big), &e, &s.ref_path).unwrap();
    assert_eq!((bytes.len(), xxhash_rust::xxh3::xxh3_64(&bytes)), (near.c as usize, e.checksum));
    let dec = zstd::bulk::decompress(&bytes, near.u as usize + 64).unwrap();
    assert_eq!((dec.len(), &dec[..big.len()]), (near.u as usize, &big[..]));
    // A slot no zstd level can reach: refused, and no second pass is asked for.
    let hopeless = container(vec![cslot("assets/c/near.skn", 3, 70_000, near.c / 4), host]);
    let f = assign(&p, &hopeless, false).unwrap().expect_err("far too small");
    assert!(!f.hosting_stage, "{f:?}");
    assert!(assign(&p, &hopeless, true).unwrap().is_err());
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn hosted_bin_may_use_a_raw_slot() {
    // Only raw (type 0) slots: the relocated SKN and the hosted skin BIN both go there.
    let root = tmp_root("host_raw");
    zed_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let big = noise(&[0x33, 0x22, 0x11, 0x00], 9000, 5);
    let p = plan(&[input("zed.wad.client", SKN2, &big)], &env).unwrap();
    let cw =
        container(vec![cslot("assets/c/raw1.wpk", 0, 30_000, 30_000), cslot("assets/c/raw2.wpk", 0, 30_000, 30_000)]);
    let asg = assign(&p, &cw, true).unwrap().unwrap();
    let skin_i = p.files.iter().position(|f| f.path_hash == wad::path_hash(SKIN_BIN)).unwrap();
    let BinPlacement::Hosted { slot } = asg.bins[&skin_i] else { panic!("{:?}", asg.bins) };
    assert_eq!((asg.slots.len(), slot), (2, 1));
    let entries = toc_of(&cw);
    for w in finalize_container(&p, &asg, &|h| entries.get(&h).copied()).unwrap() {
        assert_eq!(w.bytes.len(), w.entry.usz as usize);
        assert_eq!(xxhash_rust::xxh3::xxh3_64(&w.bytes), w.entry.checksum);
    }
    std::fs::remove_dir_all(&root).ok();
}
