//! The stock file an input goes over: locales, WADs this patch does not have.

use super::*;

#[test]
fn locale_mapping() {
    let root = tmp_root("plan_loc");
    zed_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    let env = PlanEnv::new(&gi, "fr_fr", Vec::new());
    let wpk = noise(b"r3d2\x01\x00\x00\x00", 4000, 3);
    let p_en = "assets/sounds/wwise2016/vo/en_us/characters/zed/skins/base/zed_base_vo_audio.wpk";
    let p_fr = "assets/sounds/wwise2016/vo/fr_fr/characters/zed/skins/base/zed_base_vo_audio.wpk";
    // en_US WAD, en_us path: mapped to the fr_FR WAD, same path (current clients use en_us
    // paths in every locale WAD).
    let p = plan(&[input("zed.en_us.wad.client", p_en, &wpk)], &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert_eq!(p.files[0].wad_rel, "DATA/FINAL/Champions/Zed.fr_FR.wad.client");
    assert_eq!(p.files[0].path_hash, wad::path_hash(p_en));
    assert!(matches!(p.files[0].placement, Placement::InPlace { .. }), "{:?}", p.files[0].placement);
    assert!(p.warnings.iter().any(|w| w.contains("locale en_US") && w.contains("fr_FR")), "{:?}", p.warnings);
    // fr_fr path that the WAD does not hold: mapped to the en_us path it does hold.
    let p2 = plan(&[input("zed.fr_FR.wad.client", p_fr, &wpk)], &env).unwrap();
    assert_eq!(p2.files[0].path_hash, wad::path_hash(p_en));
    // An exact-locale copy wins over another locale's copy of the same entry.
    let other = noise(b"r3d2\x01\x00\x00\x00", 4000, 4);
    let p3 =
        plan(&[input("zed.en_us.wad.client", p_en, &other), input("zed.fr_fr.wad.client", p_en, &wpk)], &env).unwrap();
    assert_eq!(p3.files.len(), 1);
    assert_eq!(p3.files[0].input, Some(1));
    // A locale that maps to no installed WAD: a path no installed WAD has and nothing names
    // is inert; a path the install has elsewhere is unplaceable.
    let p4 = plan(&[input("ui.ja_jp.wad.client", "assets/ux/y.tex", &wpk)], &env).unwrap();
    assert!(p4.unplaceable.is_empty(), "{:?}", p4.unplaceable);
    assert_eq!(p4.inert.len(), 1);
    let p5 = plan(&[input("ui.ja_jp.wad.client", SKN, &wpk)], &env).unwrap();
    assert_eq!(p5.unplaceable.len(), 1);
    assert!(p5.unplaceable[0].reason.contains("not installed"), "{:?}", p5.unplaceable);
    assert!(p5.inert.is_empty());
    std::fs::remove_dir_all(&root).ok();
}

/// A file for a WAD this patch does not have, whose path some BIN of another WAD names but no WAD
/// holds, is refused, not skipped. When an installed WAD holds that path, the file goes over it there.
#[test]
fn missing_wad_file_named_elsewhere_is_refused() {
    let root = tmp_root("plan_missing");
    let (held, tex) = ("assets/ux/a/icon.tex", "assets/ux/a/gone.tex");
    fake_install(
        &root,
        &[
            ("DATA/FINAL/UI.wad.client", vec![(held, 3, noise(b"TEX\0", 500, 1))]),
            ("DATA/FINAL/Global.wad.client", vec![("data/g.bin", 3, bin_with_refs(&[held, tex], true))]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let data = noise(b"TEX\0", 500, 7);
    let p = plan(&[input("ui.ja_jp.wad.client", tex, &data)], &env).unwrap();
    let err = p.unhandled_error().expect("refused");
    assert!(err.contains("not installed") && err.contains("names it"), "{err}");
    assert!(p.unreferenced.is_empty());
    let p = plan(&[input("ui.ja_jp.wad.client", held, &data)], &env).unwrap();
    assert!(p.unplaceable.is_empty() && p.unreferenced.is_empty(), "{:?}", p.unplaceable);
    assert_eq!(p.files.len(), 1);
    assert!(p.files[0].wad_rel.ends_with("UI.wad.client") && matches!(p.files[0].placement, Placement::InPlace { .. }));
    std::fs::remove_dir_all(&root).ok();
}

/// Files for a map WAD this patch merged into another go where their path is now, in that map
/// only; one the mod also made for the WAD itself wins. Voices in several foreign languages: one
/// language is used, never a mix, instead of a refusal.
#[test]
fn files_of_merged_wads_and_several_languages() {
    let root = tmp_root("plan_merged");
    let (rock, tree, vo, vo2) =
        ("levels/map11/rock.dat", "levels/map11/tree.dat", "assets/vo/a.wpk", "assets/vo/b.wpk");
    let dat = |s: u32| noise(b"LOOS", 500, s);
    fake_install(
        &root,
        &[
            ("DATA/FINAL/Maps/Shipping/Map11.wad.client", vec![(rock, 3, dat(1)), (tree, 3, dat(2))]),
            ("DATA/FINAL/Maps/Shipping/Map12.wad.client", vec![(rock, 3, dat(1))]),
            ("DATA/FINAL/Global.fr_FR.wad.client", vec![(vo, 3, dat(3)), (vo2, 3, dat(4))]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let (a, b, c) = (dat(11), dat(12), dat(13));
    let p = plan(
        &[
            input("map11levels.wad.client", rock, &a),
            input("map11levels.wad.client", tree, &b),
            input("map11.wad.client", tree, &c),
        ],
        &env,
    )
    .unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    let at: Vec<(String, &[u8])> = p.files.iter().map(|f| (f.label.clone(), f.data.as_ref())).collect();
    assert_eq!(at.len(), 2, "{at:?}");
    assert!(
        at.contains(&(format!("map11.wad.client:{rock}"), &a[..]))
            && at.contains(&(format!("map11.wad.client:{tree}"), &c[..])),
        "{at:?}"
    );
    assert!(
        p.warnings
            .iter()
            .any(|w| w.starts_with("1 file(s) made for map11levels.wad.client") && w.ends_with("map11.wad.client")),
        "{:?}",
        p.warnings
    );
    // A map this patch does not have, and a path only other maps have: not theirs.
    let p = plan(&[input("map21levels.wad.client", rock, &a)], &env).unwrap();
    assert!(p.files.is_empty() && p.unreferenced.len() == 1, "{:?}", p.unplaceable);

    let ins = [
        input("global.en_us.wad.client", vo, &a),
        input("global.ja_jp.wad.client", vo, &b),
        input("global.ja_jp.wad.client", vo2, &b),
    ];
    let p = plan(&ins, &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert!(p.files.len() == 2 && p.files.iter().all(|f| f.data.as_ref() == &b[..]));
    assert!(
        p.warnings.iter().any(|w| w.starts_with("1 file(s) for other client languages (en_US)")),
        "{:?}",
        p.warnings
    );
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn base_and_locale_twin_wad_fallback() {
    let root = tmp_root("plan_twin");
    zed_install(&root);
    let gi = GameIndex::build(&root).unwrap();
    let env = PlanEnv::new(&gi, "fr_FR", Vec::new());
    let p_en = "assets/sounds/wwise2016/vo/en_us/characters/zed/skins/base/zed_base_vo_audio.wpk";
    let wpk = noise(b"r3d2\x01\x00\x00\x00", 4000, 9);

    // VO file packed in base `zed.wad.client`: falls back to `Zed.fr_FR.wad.client` and fits in place.
    let p = plan(&[input("zed.wad.client", p_en, &wpk)], &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert_eq!(p.files.len(), 1);
    assert_eq!(p.files[0].wad_rel, "DATA/FINAL/Champions/Zed.fr_FR.wad.client");
    assert!(matches!(p.files[0].placement, Placement::InPlace { .. }), "{:?}", p.files[0].placement);
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);

    // Same bytes as stock `Zed.fr_FR.wad.client`: recognized as unchanged (nothing written).
    let stock_wpk = noise(b"r3d2\x01\x00\x00\x00", 5000, 3);
    let p_same = plan(&[input("zed.wad.client", p_en, &stock_wpk)], &env).unwrap();
    assert!(p_same.unplaceable.is_empty() && p_same.files.is_empty(), "{:?}", p_same.files.len());

    // When the mod also ships an explicit locale-WAD copy, that copy owns the locale WAD slot and
    // the base-WAD entry does not collide with it.
    let other = noise(b"r3d2\x01\x00\x00\x00", 4000, 12);
    let p_both =
        plan(&[input("zed.wad.client", p_en, &other), input("zed.fr_FR.wad.client", p_en, &wpk)], &env).unwrap();
    assert!(p_both.unplaceable.is_empty(), "{:?}", p_both.unplaceable);
    assert!(
        p_both.files.iter().any(|f| f.wad_rel.ends_with("Zed.fr_FR.wad.client") && f.data.as_ref() == &wpk[..]),
        "explicit locale copy should win the stock slot"
    );

    // Excluded twin WAD (e.g. holding a mounted container): fallback skips it rather than erroring.
    let env_ex = PlanEnv::new(&gi, "fr_FR", vec!["DATA/FINAL/Champions/Zed.fr_FR.wad.client".into()]);
    let p_ex = plan(&[input("zed.wad.client", p_en, &wpk)], &env_ex).unwrap();
    assert!(p_ex.unplaceable.is_empty(), "{:?}", p_ex.unplaceable);
    assert!(p_ex.files.is_empty() && p_ex.inert.len() == 1, "{:?}", p_ex.inert);

    // Reverse direction: a non-VO file packed in `zed.fr_FR.wad.client` falls back to `Zed.wad.client`.
    let skn = noise(&[0x33, 0x22, 0x11, 0x00], 2500, 5);
    let p_rev = plan(&[input("zed.fr_FR.wad.client", SKN, &skn)], &env).unwrap();
    assert!(p_rev.unplaceable.is_empty(), "{:?}", p_rev.unplaceable);
    assert_eq!(p_rev.files[0].wad_rel, "DATA/FINAL/Champions/Zed.wad.client");
    assert!(matches!(p_rev.files[0].placement, Placement::InPlace { .. }));
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn locale_variant_helper() {
    let v = locale_variants("assets/sounds/vo/en_us/x/y.wpk", &["fr_fr", "en_us"]);
    assert_eq!(v, vec!["assets/sounds/vo/fr_fr/x/y.wpk".to_string()]);
    assert!(locale_variants("assets/a/b.tex", &["fr_fr"]).is_empty());
    // The file name itself is never treated as a locale segment.
    assert!(locale_variants("a/en_us", &["fr_fr"]).is_empty());
}
