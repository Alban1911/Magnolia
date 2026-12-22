//! Files the game reads at startup.

use super::*;
use crate::formats::propbin::PropBin;

/// A font of `len` bytes.
fn font(len: usize, seed: u32) -> Vec<u8> {
    noise(b"\0\x01\0\0", len, seed)
}

/// An install whose startup WAD and UI WAD share a font configuration and its fonts: `small.ttf`,
/// `other.otf` (small slots), `large.ttf` and `wide.ttf` (large ones).
fn font_install(name: &str, more: Vec<FakeWad>) -> (std::path::PathBuf, GameIndex) {
    let root = tmp_root(name);
    let fonts = |v: &mut Vec<(&'static str, u8, Vec<u8>)>| {
        for (p, len, seed) in
            [("small.ttf", 600, 1), ("other.otf", 700, 2), ("large.ttf", 30_000, 3), ("wide.ttf", 30_000, 4)]
        {
            v.push((FONTS.iter().find(|f| f.ends_with(p)).unwrap(), 3, font(len, seed)));
        }
        v.push((FONT_CFG, 3, bin_with_refs(&FONTS, true)));
    };
    let (mut boot, mut ui) = (Vec::new(), Vec::new());
    fonts(&mut boot);
    fonts(&mut ui);
    let mut wads = vec![("DATA/FINAL/Bootstrap.windows.wad.client", boot), ("DATA/FINAL/UI.wad.client", ui)];
    wads.extend(more);
    fake_install(&root, &wads);
    let gi = GameIndex::build(&root).unwrap();
    (root, gi)
}

/// What the plan writes over `path` in each of the two WADs (they must agree).
fn boot_and_ui<'p>(p: &'p OverridePlan, path: &str) -> Option<&'p PlannedFile<'p>> {
    let at = |w: &str| p.files.iter().find(|f| f.path_hash == wad::path_hash(path) && wad_file_name(&f.wad_rel) == w);
    let (b, u) = (at("bootstrap.windows.wad.client"), at("ui.wad.client"));
    assert_eq!(b.map(|f| &f.data), u.map(|f| &f.data), "{path}: both copies get the same bytes");
    b
}

/// Which of [`FONTS`] the written configuration names.
fn config_names(p: &OverridePlan) -> Vec<&'static str> {
    let cfg = boot_and_ui(p, FONT_CFG).expect("the font configuration is written");
    assert!(matches!(cfg.placement, Placement::InPlace { .. }), "in place: {:?}", cfg.placement);
    let names = crate::game::index::scan_bin(&cfg.data).exact;
    FONTS.into_iter().filter(|f| names.binary_search(&wad::path_hash(f)).is_ok()).collect()
}

/// A font too large for its slot, shipped under several names: the startup configuration names the
/// one that fits, in the startup WAD and in the UI WAD, and nothing needs a container.
#[test]
fn startup_fonts_share_the_slot_that_fits() {
    let (root, gi) = font_install("boot_fonts", Vec::new());
    let env = env_of(&gi);
    let new = font(20_000, 9);
    let inputs: Vec<_> = FONTS[..3].iter().map(|f| input("bootstrap.windows.wad.client", f, &new)).collect();
    let p = plan(&inputs, &env).unwrap();
    assert!(p.unplaceable.is_empty() && p.warnings.is_empty(), "{:?} {:?}", p.unplaceable, p.warnings);
    assert!(!p.needs_container());
    assert_eq!(boot_and_ui(&p, FONTS[2]).unwrap().data.as_ref(), &new[..]);
    assert!(
        boot_and_ui(&p, FONTS[0]).is_none() && boot_and_ui(&p, FONTS[1]).is_none(),
        "not written: nothing names them"
    );
    assert_eq!(config_names(&p), FONTS[2..]);
    // The bytes for the game, checksum included.
    assert_eq!(finalize_stock(&p, None).unwrap().len(), 4);
    std::fs::remove_dir_all(&root).ok();
}

/// Two different fonts, and both large slots hold the first one: the second gets one of them, and
/// the configuration names each where it is. Not when something else names both slots.
#[test]
fn a_startup_font_gives_its_slot_to_another() {
    let (a, b) = (font(20_000, 9), font(25_000, 10));
    let inputs = [
        input("bootstrap.windows.wad.client", FONTS[0], &a),
        input("bootstrap.windows.wad.client", FONTS[1], &b),
        input("bootstrap.windows.wad.client", FONTS[2], &a),
        input("bootstrap.windows.wad.client", FONTS[3], &a),
    ];
    let (root, gi) = font_install("boot_swap", Vec::new());
    let p = plan(&inputs, &env_of(&gi)).unwrap();
    assert!(p.unplaceable.is_empty() && !p.needs_container(), "{:?}", p.unplaceable);
    let held: Vec<&[u8]> = FONTS[2..].iter().map(|f| boot_and_ui(&p, f).unwrap().data.as_ref()).collect();
    assert!(held.contains(&&a[..]) && held.contains(&&b[..]), "each font has a slot");
    let cfg = PropBin::parse(&boot_and_ui(&p, FONT_CFG).unwrap().data).unwrap();
    // Object n named FONTS[n]: it now names a slot that holds the mod's file for FONTS[n].
    for (n, want) in [&a, &b, &a, &a].into_iter().enumerate() {
        let blob = &cfg.objects[n];
        let i = FONTS[2..]
            .iter()
            .position(|f| blob.windows(f.len()).any(|w| w.eq_ignore_ascii_case(f.as_bytes())))
            .expect("names a large slot");
        assert_eq!(held[i], &want[..], "object {n}");
    }
    std::fs::remove_dir_all(&root).ok();

    // Another WAD's BIN names both large slots: neither may hold something else.
    let (root, gi) = font_install(
        "boot_named",
        vec![("DATA/FINAL/Global.wad.client", vec![("data/other.bin", 3, bin_with_refs(&FONTS[2..], true))])],
    );
    let p = plan(&inputs, &env_of(&gi)).unwrap();
    for f in &FONTS[2..] {
        assert_eq!(boot_and_ui(&p, f).unwrap().data.as_ref(), &a[..], "{f} keeps its own font");
    }
    std::fs::remove_dir_all(&root).ok();
}

/// A mod file for a path of the startup WAD goes over every copy, whichever WAD the mod names; a
/// mod with a different file for each WAD keeps both.
#[test]
fn startup_files_go_over_every_copy() {
    let (root, gi) = font_install("boot_copies", Vec::new());
    let env = env_of(&gi);
    let (a, b) = (font(20_000, 9), font(21_000, 10));
    for w in ["ui.wad.client", "bootstrap.windows.wad.client"] {
        let p = plan(&[input(w, FONTS[2], &a)], &env).unwrap();
        assert_eq!(p.files.len(), 2);
        assert_eq!(boot_and_ui(&p, FONTS[2]).unwrap().data.as_ref(), &a[..]);
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    }
    let p = plan(&[input("ui.wad.client", FONTS[2], &a), input("bootstrap.windows.wad.client", FONTS[2], &b)], &env)
        .unwrap();
    let mut held: Vec<&[u8]> = p.files.iter().map(|f| f.data.as_ref()).collect();
    held.sort_by_key(|d| d.len());
    assert_eq!(held, [&a[..], &b[..]]);
    std::fs::remove_dir_all(&root).ok();
}
