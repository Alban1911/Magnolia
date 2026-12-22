//! What stays in place, moves or is left out.

use super::super::fits::in_place_fit;
use super::*;
use crate::packing::fit::{fit_slot, NoFit, PayloadKind, SlotDims};
use crate::packing::slotprep::{pad_to_size, prepare_for_slot_at_level};

#[test]
fn in_place_relocation_and_unreachable() {
    let root = tmp_root("plan1");
    zed_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    // Same-size SKN (fits), oversized SKN (relocated, referenced by the stock skin BIN by
    // string), oversized unreferenced file (unplaceable), new unreferenced file (unplaceable).
    let same = noise(&[0x33, 0x22, 0x11, 0x00], 3000, 21);
    let big = noise(&[0x33, 0x22, 0x11, 0x00], 9000, 5);
    let big_loose = noise(b"LOOS", 9000, 6);
    let new_file = noise(b"NEW!", 100, 7);
    let ins = [
        input("zed.wad.client", SKN, &same),
        input("zed.wad.client", SKN2, &big),
        input("zed.wad.client", LOOSE, &big_loose),
        input("zed.wad.client", "assets/characters/zed/new.dat", &new_file),
    ];
    let p = plan(&ins, &env).unwrap();
    assert!(matches!(placement_of(&p, "zed.skn"), Placement::InPlace { .. }));
    match placement_of(&p, "zed_alt.skn") {
        Placement::Relocated { raw_allowed, keys, suffix, .. } => {
            assert!(*raw_allowed, "SKN may use raw slots");
            assert_eq!(keys[0], (wad::path_hash(SKN2), Some(SKN2.to_string())));
            assert_eq!(suffix, ".skn");
        }
        other => panic!("{other:?}"),
    }
    // The stock skin BIN is pulled in, at its stock slot.
    let skin = p.files.iter().find(|f| f.path_hash == wad::path_hash(SKIN_BIN)).expect("skin bin pulled in");
    assert!(skin.input.is_none());
    assert!(matches!(skin.placement, Placement::AtStockSlot { .. }));
    let reloc = p.files.iter().find(|f| f.label.ends_with("zed_alt.skn")).unwrap();
    assert_eq!(reloc.referrers.len(), 1);
    assert_eq!(reloc.referrers[0].1, 1, "one string reference");
    // Files nothing names that cannot stay in their own slot are skipped, each kind with its own
    // warning: a new path is inert; a file of the install too big for its slot would leave the
    // original in the game.
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert_eq!(p.inert, vec!["zed.wad.client:assets/characters/zed/new.dat".to_string()]);
    assert!(
        p.warnings.iter().any(|w| w.starts_with("1 file(s) target paths that don't exist") && w.contains("new.dat")),
        "{:?}",
        p.warnings
    );
    assert_eq!(p.unreferenced.len(), 1);
    assert_eq!(p.unreferenced[0].0, "zed.wad.client:assets/characters/zed/loose.dat");
    assert!(p.unreferenced[0].1.contains("does not fit its stock slot"), "{:?}", p.unreferenced);
    assert!(
        p.warnings
            .iter()
            .any(|w| w.starts_with("1 file(s) skipped: not referenced by any BIN") && w.contains("loose.dat")),
        "{:?}",
        p.warnings
    );
    assert!(p.files.iter().all(|f| !f.label.ends_with("new.dat") && !f.label.ends_with("loose.dat")));
    // The same file when it fits its slot is still written in place.
    let small_loose = noise(b"LOOS", 1500, 6);
    let p2 = plan(&[input("zed.wad.client", LOOSE, &small_loose)], &env).unwrap();
    assert!(matches!(placement_of(&p2, "loose.dat"), Placement::InPlace { .. }));
    assert!(p2.unreferenced.is_empty());
    assert!(p.needs_container());
    let w = p.stock_writes();
    assert!(w.contains(&("data/final/champions/zed.wad.client".to_string(), wad::path_hash(SKN))));
    assert!(w.contains(&("data/final/champions/zed.wad.client".to_string(), wad::path_hash(SKIN_BIN))));
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn stacked_mods_plan_from_the_original_stock_bytes() {
    // Another mod replaced the stock skin BIN (raw type-0 slot, same size) by its own bytes:
    // reads and references must come from the original bytes (its backup), not from disk.
    let root = tmp_root("plan_orig");
    let stock = bin_with_refs(&[SKN], true);
    let theirs = bin_with_refs(&["assets/characters/zed/skins/base/zzz.skn"], true);
    assert_eq!(stock.len(), theirs.len());
    let skin = |b: Vec<u8>| {
        vec![(
            "DATA/FINAL/Champions/Zed.wad.client",
            vec![(SKIN_BIN, 0u8, b), (SKN, 3u8, noise(&[0x33, 0x22, 0x11, 0x00], 3000, 1))],
        )]
    };
    fake_install(&root, &skin(stock.clone()));
    let off =
        GameIndex::build(&root).unwrap().toc("zed.wad.client").unwrap().get(wad::path_hash(SKIN_BIN)).unwrap().off;
    fake_install(&root, &skin(theirs.clone()));
    let on_disk = GameIndex::build(&root).unwrap();
    assert_eq!(on_disk.read_hash("zed.wad.client", wad::path_hash(SKIN_BIN)).unwrap().unwrap(), theirs);
    let gi = GameIndex::build(&root).unwrap().with_original_chunks(vec![(
        "DATA/FINAL/Champions/Zed.wad.client".into(),
        off,
        stock.clone(),
    )]);
    assert_eq!(gi.read_hash("zed.wad.client", wad::path_hash(SKIN_BIN)).unwrap().unwrap(), stock);
    // An oversized SKN must be relocated: the stock BIN (original bytes) names it, so it is
    // found as the referrer (here itself unplaceable: a raw slot cannot hold a rewritten BIN);
    // read from disk, the other mod's bytes name nothing.
    let big = noise(&[0x33, 0x22, 0x11, 0x00], 9000, 5);
    let p = plan(&[input("zed.wad.client", SKN, &big)], &env_of(&gi)).unwrap();
    let reason = p.unplaceable.iter().find(|u| u.label.ends_with("zed.skn")).map(|u| u.reason.clone()).unwrap();
    assert!(reason.contains("every BIN that references it is itself unplaceable"), "{reason}");
    // Read from disk nothing names it: it would be skipped as unreferenced (wrongly).
    let p = plan(&[input("zed.wad.client", SKN, &big)], &PlanEnv::new(&on_disk, "fr_FR", Vec::new())).unwrap();
    assert!(p.unreferenced.iter().any(|u| u.0.ends_with("zed.skn")), "{:?}", p.unreferenced);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn inert_only_when_nothing_names_the_path() {
    let root = tmp_root("plan_inert");
    zed_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    let new_path = "assets/characters/zed/skins/base/zed_glow.dds";
    let data = noise(b"DDS ", 500, 8);
    let ins = [input("zed.wad.client", new_path, &data)];
    // Nothing names it: inert.
    let p = plan(&ins, &env_of(&gi)).unwrap();
    assert_eq!(p.inert.len(), 1);
    assert!(p.unplaceable.is_empty() && p.files.is_empty());
    // Named by a BIN of another part of the mod (that this plan cannot rewrite): refused.
    let env = env_of(&gi).with_external_refs([wad::path_hash(new_path)].into_iter().collect());
    let p = plan(&ins, &env).unwrap();
    assert!(p.inert.is_empty());
    assert_eq!(p.unplaceable.len(), 1, "{:?}", p.unplaceable);
    // A path the install has is never inert, unless the only WAD holding it is not stock (a mounted
    // container).
    let holds = |env: &PlanEnv, path: &str| env.installed(&[wad::path_hash(path)]);
    assert!(holds(&env, LOOSE) && !holds(&env, new_path));
    assert!(!holds(&PlanEnv::new(&gi, "fr_FR", vec!["DATA/FINAL/Champions/Zed.wad.client".into()]), LOOSE));
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn type4_stock_entry_is_relocated() {
    let root = tmp_root("plan_t4");
    zed_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    // Same size as the stock type-4 entry: still cannot be written in place.
    let same_size = noise(&[0x33, 0x22, 0x11, 0x00], 3000, 11);
    let p = plan(&[input("zed.wad.client", SKN2, &same_size)], &env).unwrap();
    match placement_of(&p, "zed_alt.skn") {
        Placement::Relocated { why, .. } => assert!(why.contains("type 4"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(p.unplaceable.is_empty());
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn mod_bins_and_new_files() {
    let root = tmp_root("plan_modbin");
    zed_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    // A mod skin BIN naming a new texture by FILE hash: the texture is relocated and
    // the mod BIN is its referrer.
    let tex_path = "assets/characters/zed/skins/base/new_tex.dds";
    let tex = noise(b"DDS ", 4000, 8);
    let bin = bin_with_refs(&[SKN, tex_path], false);
    let p = plan(&[input("zed.wad.client", SKIN_BIN, &bin), input("zed.wad.client", tex_path, &tex)], &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    match placement_of(&p, "new_tex.dds") {
        Placement::Relocated { raw_allowed, suffix, .. } => {
            assert!(*raw_allowed, "DDS may use raw slots");
            assert_eq!(suffix, ".dds");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(placement_of(&p, "skin0.bin"), Placement::AtStockSlot { .. }));
    // Only a (smaller) mod BIN: nothing relocated, decided in place right away.
    let stock_like = bin_with_refs(&[SKN], true);
    let p2 = plan(&[input("zed.wad.client", SKIN_BIN, &stock_like)], &env).unwrap();
    assert!(matches!(placement_of(&p2, "skin0.bin"), Placement::InPlace { .. }));
    assert!(!p2.needs_container());
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn excluded_wads_are_never_targets_or_referrers() {
    let root = tmp_root("plan_excl");
    zed_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    let env = PlanEnv::new(&gi, "fr_FR", vec!["DATA/FINAL/Champions/Zed.wad.client".into()]);
    let same = noise(&[0x33, 0x22, 0x11, 0x00], 3000, 1);
    let p = plan(&[input("zed.wad.client", SKN, &same)], &env).unwrap();
    assert_eq!(p.unplaceable.len(), 1);
    assert!(p.unplaceable[0].reason.contains("mounted container"), "{:?}", p.unplaceable);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn identical_override_writes_nothing() {
    let root = tmp_root("plan_same");
    zed_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    // Byte-identical to the stock type-4 entry: would otherwise need a relocation.
    let stock = noise(&[0x33, 0x22, 0x11, 0x00], 3000, 9);
    let p = plan(&[input("zed.wad.client", SKN2, &stock)], &env).unwrap();
    assert!(p.files.is_empty(), "{:?}", p.files.iter().map(|f| &f.label).collect::<Vec<_>>());
    assert!(p.unplaceable.is_empty());
    assert!(!p.needs_container());
    std::fs::remove_dir_all(&root).ok();
}

/// HUD icons shipped as 100%-opaque DXT5 + mips over Riot's DXT1 no-mip stock icon: too big
/// for the stock slot as shipped, and named by no BIN (only the stock slot can hold them). The
/// lossless shrink for the slot (DXT1, mip 0 only, same pixels) goes in place and aligns; a
/// texture with one non-opaque pixel is not shrunk (skipped as before).
#[test]
fn opaque_dxt5_icon_is_shrunk_losslessly_in_place() {
    const ICON: &str = "assets/ux/hud/icons/circle.tex";
    // 64x64 TEX: DXT1 (10) / DXT5 (12), 2D, mips flag.
    let header = |fmt: u8, mips: bool| -> Vec<u8> {
        let mut t = b"TEX\0".to_vec();
        t.extend_from_slice(&64u16.to_le_bytes());
        t.extend_from_slice(&64u16.to_le_bytes());
        t.extend_from_slice(&[1, fmt, 0, mips as u8]);
        t
    };
    // Stock: DXT1, no mips, incompressible pixels (12 + 2048 B).
    let stock = noise(&header(10, false), 12 + 2048, 77);
    assert_eq!(stock.len(), 2060);
    // Mod: DXT5 with the full mip chain, stored smallest -> largest (mip 0 = 256 blocks last).
    let icon = |alpha0: u8| -> Vec<u8> {
        let mut t = header(12, true);
        for n in [16usize, 16, 16, 64, 256, 1024] {
            t.extend((0..n).map(|k| (k * 37 % 251) as u8));
        }
        for k in 0..256u32 {
            // alpha: a0 = `alpha0`, a1 = 0, every index 0; colors c0 > c1, varied indices.
            let mut blk = [alpha0, 0, 0, 0, 0, 0, 0, 0, 0x00, 0xF8, 0x1F, 0x00, 0, 0, 0, 0];
            blk[12..16].copy_from_slice(&(k % 4).wrapping_mul(0x1B1B_1B1B).to_le_bytes());
            t.extend_from_slice(&blk);
        }
        t
    };
    let opaque = icon(255);
    let translucent = icon(254);
    assert_eq!(opaque.len(), 12 + 5488);

    let root = tmp_root("plan_shrink_icon");
    fake_install(&root, &[("DATA/FINAL/UI.wad.client", vec![(ICON, 3, stock.clone())])]);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);

    let p = plan(&[input("ui.wad.client", ICON, &opaque)], &env).unwrap();
    let f = p.files.iter().find(|f| f.label.ends_with("circle.tex")).expect("planned");
    let Placement::InPlace { entry, level } = f.placement else { panic!("{:?}", f.placement) };
    assert!([crate::packing::fit::MEASURE_LEVEL, crate::packing::fit::TIGHT_LEVEL, crate::packing::fit::MAX_LEVEL]
        .contains(&level));
    // The bytes written are the shrink: DXT1, no mips, exactly the stock size, same mip 0 pixels.
    assert_eq!(f.data.len(), stock.len());
    assert_eq!((f.data[9], f.data[11]), (10, 0));
    assert_eq!(
        f.data.as_ref(),
        crate::formats::textures::lossless_shrink_for_slot(&opaque, &stock).unwrap().as_slice()
    );
    assert_eq!(f.content, xxhash_rust::xxh3::xxh3_64(&f.data));
    assert!(!p.warnings.iter().any(|w| w.contains("circle")), "{:?}", p.warnings);
    assert!(p.unreferenced.is_empty(), "{:?}", p.unreferenced);
    // Aligned for its slot at the level found (`prepare_for_slot_at_level`): exact csz, slot checksum.
    let sw = finalize_stock(&p, None).unwrap();
    assert_eq!(sw.len(), 1);
    assert_eq!(sw[0].entry.path_hash, entry.path_hash);
    assert_eq!(sw[0].bytes.len(), entry.csz as usize);
    assert_eq!(xxhash_rust::xxh3::xxh3_64(&sw[0].bytes), entry.checksum);
    let direct = prepare_for_slot_at_level(&f.data, PayloadKind::Tex, &entry, ICON, level).unwrap();
    assert_eq!(xxhash_rust::xxh3::xxh3_64(&direct), entry.checksum);

    // One pixel short of opaque everywhere: no lossless shrink, never written in place.
    assert!(crate::formats::textures::lossless_shrink_for_slot(&translucent, &stock).is_none());
    let p2 = plan(&[input("ui.wad.client", ICON, &translucent)], &env).unwrap();
    assert!(!p2
        .files
        .iter()
        .any(|f| f.label.ends_with("circle.tex") && matches!(f.placement, Placement::InPlace { .. })));
    std::fs::remove_dir_all(&root).ok();
}

/// A BIN the estimate refuses by less than its margin for padding is measured as it is written.
#[test]
fn a_bin_near_the_limit_is_measured_exactly() {
    let data = bin_with_refs(&FONTS, true);
    let usz = data.len() as u32 + 300;
    let hash = wad::path_hash(FONT_CFG);
    let padded =
        pad_to_size(&data, PayloadKind::Prop, usz as usize, crate::packing::slotprep::prop_pad_key(hash)).unwrap();
    let frame = crate::packing::fit::memo::frame_len(&padded, crate::packing::fit::TIGHT_LEVEL).unwrap();
    let mut e = type3_entry(hash, usz, 0);
    let least = frame + crate::packing::fit::SKIPPABLE_HEADER;
    e.csz = (0..4096)
        .find(|&c| crate::packing::fit::t3_frame_budget(c as u64) + crate::packing::fit::SKIPPABLE_HEADER >= least + 4)
        .unwrap();
    assert!(
        matches!(fit_slot(&data, SlotDims::from(&e)), Err(NoFit::CompressedTooLarge { .. })),
        "the estimate refuses it"
    );
    let level = in_place_fit(&data, &e, true).expect("it fits");
    let bytes = prepare_for_slot_at_level(&data, PayloadKind::Prop, &e, FONT_CFG, level).unwrap();
    assert_eq!((bytes.len() as u32, xxhash_rust::xxh3::xxh3_64(&bytes)), (e.csz, e.checksum));
    e.csz = (e.csz as u64 - 64) as u32;
    assert!(in_place_fit(&data, &e, true).is_err(), "too small for the real frame");
}
