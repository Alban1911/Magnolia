//! What names a file that moves, and what follows it.

use super::*;
use crate::formats::propbin::{PropBin, KIND_STRING};
use std::collections::{BTreeSet, HashSet};

#[test]
fn raw_stock_bin_referrer_is_relocated_with_its_own_referrer() {
    // A stock BIN in a raw (type 0) slot references the relocated file; it cannot hold a stub,
    // so it is relocated too and the BIN linking it (dependency) is pulled in.
    let root = tmp_root("plan_iter");
    let tex = "assets/ux/hud/big.tex";
    let raw_bin_path = "data/ux/raw_refs.bin";
    let raw_bin = bin_with_refs(&[tex], false);
    let mut root_bin = PropBin { dependencies: vec![raw_bin_path.as_bytes().to_vec()], ..Default::default() };
    root_bin.append_dummy(400, 1).unwrap();
    fake_install(
        &root,
        &[(
            "DATA/FINAL/UI.wad.client",
            vec![
                (tex, 3, noise(b"TEX\0", 1000, 4)),
                (raw_bin_path, 0, raw_bin),
                ("data/ux/root.bin", 3, root_bin.to_bytes()),
            ],
        )],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let big = noise(b"DDS ", 5000, 12);
    let p = plan(&[input("ui.wad.client", tex, &big)], &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    let rb = p.files.iter().find(|f| f.path_hash == wad::path_hash(raw_bin_path)).expect("raw BIN pulled in");
    assert!(matches!(rb.placement, Placement::Relocated { .. }), "{:?}", rb.placement);
    let root_f =
        p.files.iter().find(|f| f.path_hash == wad::path_hash("data/ux/root.bin")).expect("root BIN pulled in");
    assert!(matches!(root_f.placement, Placement::AtStockSlot { .. }));
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn referrers_are_searched_under_the_same_load_condition() {
    // A shared path shipped by two champion WADs, UI and Global; each has a BIN naming it. A
    // mod overriding UI's copy rewrites the BINs of every always-loaded WAD (UI, Global) and
    // leaves the champions alone (their own copy wins when they play). One overriding Zed's
    // copy is relocated with Zed's BIN rewritten; the Global and UI BINs load it when Zed plays
    // and their own copy otherwise, which no rewrite reproduces: they are not rewritten and
    // keep showing the original (a warning, like a non-BIN referrer).
    let root = tmp_root("plan_cond");
    let shared = "assets/shared/particles/glow.tex";
    fn b(name: &'static str, shared: &str) -> (&'static str, u8, Vec<u8>) {
        (name, 3u8, bin_with_refs(&[shared], true))
    }
    fake_install(
        &root,
        &[
            (
                "DATA/FINAL/Champions/Zed.wad.client",
                vec![(shared, 3, noise(b"TEX\0", 500, 1)), b("data/zed_refs.bin", shared)],
            ),
            (
                "DATA/FINAL/Champions/Ahri.wad.client",
                vec![(shared, 3, noise(b"TEX\0", 500, 1)), b("data/ahri_refs.bin", shared)],
            ),
            ("DATA/FINAL/UI.wad.client", vec![(shared, 3, noise(b"TEX\0", 500, 1)), b("data/ui_refs.bin", shared)]),
            (
                "DATA/FINAL/Global.wad.client",
                vec![(shared, 3, noise(b"TEX\0", 500, 1)), b("data/global_refs.bin", shared)],
            ),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let big = noise(b"DDS ", 3000, 2);
    let bins_of = |p: &OverridePlan| -> BTreeSet<u64> {
        p.files.iter().filter(|f| f.input.is_none()).map(|f| f.path_hash).collect()
    };
    let p = plan(&[input("ui.wad.client", shared, &big)], &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert_eq!(
        bins_of(&p),
        [wad::path_hash("data/ui_refs.bin"), wad::path_hash("data/global_refs.bin")].into_iter().collect()
    );
    let p = plan(&[input("zed.wad.client", shared, &big)], &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert_eq!(bins_of(&p), [wad::path_hash("data/zed_refs.bin")].into_iter().collect());
    let w =
        p.warnings.iter().find(|w| w.contains("do not follow the move")).unwrap_or_else(|| panic!("{:?}", p.warnings));
    assert!(
        w.contains("global.wad.client:")
            && w.contains("ui.wad.client:")
            && w.contains("(a BIN loaded in every game, also in games without champion zed"),
        "{w}"
    );
    // Only Zed (and every game's BINs) ship and name it: the Global BIN follows the move.
    fake_install(
        &root,
        &[
            (
                "DATA/FINAL/Champions/Zed.wad.client",
                vec![(shared, 3, noise(b"TEX\0", 500, 1)), b("data/zed_refs.bin", shared)],
            ),
            ("DATA/FINAL/Champions/Ahri.wad.client", vec![b("data/ahri_refs.bin", shared)]),
            ("DATA/FINAL/Global.wad.client", vec![b("data/global_refs.bin", shared)]),
            ("DATA/FINAL/Maps/Shipping/Map11.wad.client", vec![b("data/map11_refs.bin", shared)]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let p = plan(&[input("zed.wad.client", shared, &big)], &env).unwrap();
    // Ahri and Map11 load Zed's copy only when Zed plays too: left on the stock copy, warned.
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert_eq!(
        bins_of(&p),
        [wad::path_hash("data/zed_refs.bin"), wad::path_hash("data/global_refs.bin")].into_iter().collect()
    );
    let w =
        p.warnings.iter().find(|w| w.contains("do not follow the move")).unwrap_or_else(|| panic!("{:?}", p.warnings));
    assert!(
        w.contains("(a BIN of champion ahri, loaded with champion zed in some games only")
            && w.contains("(a BIN of map map11"),
        "{w}"
    );
    // A BIN that must be rewritten for another moved file (a UI texture) but must keep Zed's
    // original: one rewrite cannot do both, refused.
    let ui_tex = "assets/ux/only.tex";
    fake_install(
        &root,
        &[
            (
                "DATA/FINAL/Champions/Zed.wad.client",
                vec![(shared, 3, noise(b"TEX\0", 500, 1)), b("data/zed_refs.bin", shared)],
            ),
            ("DATA/FINAL/Champions/Ahri.wad.client", vec![(shared, 3, noise(b"TEX\0", 500, 1))]),
            ("DATA/FINAL/UI.wad.client", vec![(ui_tex, 3, noise(b"TEX\0", 500, 3))]),
            ("DATA/FINAL/Global.wad.client", vec![("data/global_refs.bin", 3, bin_with_refs(&[shared, ui_tex], true))]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let big_ui = noise(b"TEX\0", 3000, 4);
    let p = plan(&[input("zed.wad.client", shared, &big), input("ui.wad.client", ui_tex, &big_ui)], &env).unwrap();
    let err = p.unhandled_error().expect("refused");
    assert!(
        err.contains("glow.tex") && err.contains("rewritten for other relocated files and would follow this one too"),
        "{err}"
    );
    assert!(!err.contains("only.tex"), "{err}");
    std::fs::remove_dir_all(&root).ok();
}

/// A UI texture named only by a BIN of another always-loaded WAD (Global), too big for its slot, is
/// referenced: it is relocated and that BIN rewritten, never skipped as unreferenced.
#[test]
fn cross_wad_referrer_is_rewritten_not_skipped() {
    let root = tmp_root("plan_xwad");
    let tex = "assets/ux/a/icon.tex";
    fake_install(
        &root,
        &[
            ("DATA/FINAL/UI.wad.client", vec![(tex, 3, noise(b"TEX\0", 500, 1))]),
            ("DATA/FINAL/Global.wad.client", vec![("data/a/global.bin", 3, bin_with_refs(&[tex], true))]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let big = noise(b"TEX\0", 20000, 7);
    let p = plan(&[input("ui.wad.client", tex, &big)], &env).unwrap();
    assert!(p.unreferenced.is_empty() && p.unplaceable.is_empty(), "{:?} {:?}", p.unreferenced, p.unplaceable);
    assert!(matches!(placement_of(&p, "icon.tex"), Placement::Relocated { .. }));
    let referrer =
        p.files.iter().find(|f| f.path_hash == wad::path_hash("data/a/global.bin")).expect("Global BIN pulled in");
    assert_eq!(referrer.wad_rel, "DATA/FINAL/Global.wad.client");
    assert!(matches!(referrer.placement, Placement::AtStockSlot { .. }));
    std::fs::remove_dir_all(&root).ok();
}

/// The startup WAD (Bootstrap) is read before any container is mounted: a BIN of it never
/// follows a relocation. Named by it alone, an oversized file is refused (nothing could load it
/// from a container); named also by a later-mounted copy of the same BIN (UI), that copy follows
/// and the startup one keeps the original (a warning); a mod's own startup BIN is written as it
/// is, and refused when it does not fit its slot (a stub there would point at nothing).
#[test]
fn startup_wad_never_points_into_a_container() {
    let root = tmp_root("plan_boot");
    let tex = "assets/ux/fonts/big.tex";
    let cfg = "data/ux/fontconfig.bin";
    fake_install(
        &root,
        &[
            (
                "DATA/FINAL/UI.wad.client",
                vec![(tex, 3, noise(b"TEX\0", 500, 1)), (cfg, 3, bin_with_refs(&[tex], true))],
            ),
            (
                "DATA/FINAL/Bootstrap.windows.wad.client",
                vec![
                    (cfg, 3, bin_with_refs(&[tex], true)),
                    ("data/ux/boot_only.bin", 3, bin_with_refs(&["assets/ux/boot/logo.tex"], true)),
                    ("assets/ux/boot/logo.tex", 3, noise(b"TEX\0", 500, 2)),
                ],
            ),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let big = noise(b"TEX\0", 20000, 7);
    let boot = "DATA/FINAL/Bootstrap.windows.wad.client";

    // Named by the UI copy and the Bootstrap copy of the same BIN: only the UI copy follows.
    let p = plan(&[input("ui.wad.client", tex, &big)], &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert!(matches!(placement_of(&p, "big.tex"), Placement::Relocated { .. }));
    assert!(
        p.files.iter().any(|f| f.wad_rel == "DATA/FINAL/UI.wad.client" && f.path_hash == wad::path_hash(cfg)),
        "the UI copy follows"
    );
    assert!(
        !p.files.iter().any(|f| f.wad_rel == boot),
        "the Bootstrap copy is not rewritten: {:?}",
        p.files.iter().map(|f| &f.label).collect::<Vec<_>>()
    );
    assert!(p.warnings.iter().any(|w| w.contains("read at game startup")), "{:?}", p.warnings);

    // Named by a Bootstrap BIN alone: refused, saying why.
    let p = plan(&[input("bootstrap.windows.wad.client", "assets/ux/boot/logo.tex", &big)], &env).unwrap();
    let err = p.unhandled_error().expect("refused");
    assert!(err.contains("read at game startup"), "{err}");

    // A mod's own Bootstrap BIN naming a relocated file keeps naming the original (written as
    // it is), and the UI copy follows.
    let own = bin_with_refs(&[tex, "assets/ux/fonts/b.tex"], true);
    let p = plan(&[input("ui.wad.client", tex, &big), input("bootstrap.windows.wad.client", cfg, &own)], &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    let f = p.files.iter().find(|f| f.wad_rel == boot).expect("the mod's Bootstrap BIN");
    assert!(matches!(f.placement, Placement::AtStockSlot { .. }));
    assert!(
        p.files.iter().all(|t| !t.referrers.iter().any(|r| p.files[r.0].wad_rel == boot)),
        "never a referrer of a relocation"
    );
    let cw = container(vec![cslot("assets/c/a.tex", 3, 20_000, 30_000), cslot("assets/c/b.bin", 3, 40_000, 30_000)]);
    match assign(&p, &cw, true) {
        // Written as the mod ships it (no redirect), in place.
        Ok(Ok(asg)) => {
            let i = p.files.iter().position(|f| f.wad_rel == boot).unwrap();
            assert!(matches!(asg.bins[&i], BinPlacement::InPlace { .. }), "{:?}", asg.bins[&i]);
            assert_eq!(asg.bin_bytes[&i].0, own, "no redirect in a startup BIN");
        }
        // Too large for its stock slot as shipped: refused, never hosted behind a stub.
        Err(e) => assert!(format!("{e:#}").contains("before any container is mounted"), "{e:#}"),
        Ok(Err(f)) => panic!("no assignment: {f:?}"),
    }
    // Larger than its slot: refused, never hosted behind a stub.
    let huge = bin_with_refs(&[tex, &"assets/ux/fonts/x".repeat(40), &"assets/ux/fonts/y".repeat(40)], true);
    let p =
        plan(&[input("ui.wad.client", tex, &big), input("bootstrap.windows.wad.client", cfg, &huge)], &env).unwrap();
    let err = assign(&p, &cw, true).map(|_| ()).expect_err("refused");
    assert!(format!("{err:#}").contains("before any container is mounted"), "{err:#}");
    std::fs::remove_dir_all(&root).ok();
}

/// A PROP with one object holding one field of `kind` and `value` bytes.
fn bin_with_value(kind: u8, value: &[u8]) -> Vec<u8> {
    let mut pb = PropBin::default();
    let mut blob = Vec::new();
    blob.extend_from_slice(&0x1000u32.to_le_bytes());
    blob.extend_from_slice(&1u16.to_le_bytes());
    blob.extend_from_slice(&0xAAAAu32.to_le_bytes());
    blob.push(kind);
    blob.extend_from_slice(value);
    pb.classes.push(0x5555);
    pb.objects.push(blob);
    pb.append_dummy(600, 7).unwrap();
    pb.to_bytes()
}

/// Unusual names: a backslash path, a path longer than 260 bytes, a non-ASCII path, a path hash
/// stored as a U64 value. Each is a reference: the file is never skipped, and since none of them can
/// be rewritten, an oversized override is refused. A path in a non-BIN file is not one.
#[test]
fn every_form_of_reference_blocks_skipping() {
    let root = tmp_root("plan_forms");
    let long_dir = format!("assets/ux/{}/", "d".repeat(270));
    let paths = [
        "assets/ux/a/back.tex".to_string(),
        format!("{long_dir}long.tex"),
        "assets/ux/a/caf\u{e9}.tex".to_string(),
        "assets/ux/a/hash.tex".to_string(),
        "assets/ux/a/geo.tex".to_string(),
    ];
    let str_value = |s: &str| {
        let mut v = (s.len() as u16).to_le_bytes().to_vec();
        v.extend_from_slice(s.as_bytes());
        v
    };
    let mut geo = b"OEGM\x11\x00\x00\x00".to_vec();
    geo.extend_from_slice(&[0, 0, 7, 1]);
    geo.extend_from_slice(b"ASSETS/UX/A/GEO.TEX");
    geo.extend_from_slice(&[0, 0, 0]);
    let entries: Vec<(&str, u8, Vec<u8>)> = vec![
        (paths[0].as_str(), 3, noise(b"TEX\0", 500, 1)),
        (paths[1].as_str(), 3, noise(b"TEX\0", 500, 2)),
        (paths[2].as_str(), 3, noise(b"TEX\0", 500, 3)),
        (paths[3].as_str(), 3, noise(b"TEX\0", 500, 4)),
        (paths[4].as_str(), 3, noise(b"TEX\0", 500, 5)),
        ("data/a/back.bin", 3, bin_with_value(KIND_STRING, &str_value("ASSETS\\UX\\A\\BACK.TEX"))),
        ("data/a/long.bin", 3, bin_with_value(KIND_STRING, &str_value(&paths[1]))),
        ("data/a/cafe.bin", 3, bin_with_value(KIND_STRING, &str_value(&paths[2]))),
        (
            "data/a/hash.bin",
            3,
            bin_with_value(crate::formats::propbin::KIND_U64, &wad::path_hash(&paths[3]).to_le_bytes()),
        ),
        ("data/a/geo.mapgeo", 3, geo),
    ];
    fake_install(&root, &[("DATA/FINAL/UI.wad.client", entries)]);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let big = noise(b"TEX\0", 20000, 7);
    for path in &paths[..4] {
        let p = plan(&[input("ui.wad.client", path, &big)], &env).unwrap();
        assert!(p.unreferenced.is_empty() && p.inert.is_empty(), "{path}: skipped");
        let err = p.unhandled_error().unwrap_or_else(|| panic!("{path}: not refused"));
        assert!(err.contains("cannot change"), "{path}: {err}");
    }
    // Named by a non-BIN file only: no BIN references it, so it is skipped, and the warning names
    // that file.
    let p = plan(&[input("ui.wad.client", &paths[4], &big)], &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert_eq!(p.unreferenced.len(), 1);
    let w = p.warnings.iter().find(|w| w.contains("skipped")).expect("skip warning");
    assert!(
        w.contains("named only by ui.wad.client:") && w.contains("(a map geometry file, as ASSETS/UX/A/GEO.TEX)"),
        "{w}"
    );
    std::fs::remove_dir_all(&root).ok();
}

/// A file some BIN names is relocated; a non-BIN file that also names it cannot follow the
/// move, but the relocation leaves the stock file in place, which it keeps loading: the same
/// outcome as a skip for that referrer, so a warning naming it, not a refusal. When the
/// original path exists in no installed WAD, nothing changes for it either way: silent.
#[test]
fn non_bin_referrer_of_a_relocated_file_warns() {
    let root = tmp_root("plan_fixed_reloc");
    let (tex, new_tex) = ("assets/ux/a/geo.tex", "assets/ux/a/new.tex");
    let mut geo = b"OEGM\x11\x00\x00\x00\x00\x00".to_vec();
    geo.extend_from_slice(b"ASSETS/UX/A/GEO.TEX\x00ASSETS/UX/A/NEW.TEX\x00");
    fake_install(
        &root,
        &[(
            "DATA/FINAL/UI.wad.client",
            vec![
                (tex, 3, noise(b"TEX\0", 500, 1)),
                ("data/a/geo.mapgeo", 3, geo),
                ("data/a/ref.bin", 3, bin_with_refs(&[tex], true)),
            ],
        )],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let big = noise(b"TEX\0", 20000, 7);
    let p = plan(&[input("ui.wad.client", tex, &big)], &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert!(p.unreferenced.is_empty());
    assert!(matches!(placement_of(&p, "geo.tex"), Placement::Relocated { .. }));
    let w =
        p.warnings.iter().find(|w| w.contains("not BINs")).unwrap_or_else(|| panic!("no warning: {:?}", p.warnings));
    assert!(
        w.starts_with("1 relocated file(s)")
            && w.contains("ui.wad.client:assets/ux/a/geo.tex is named by ui.wad.client:")
            && w.contains("(a map geometry file, as ASSETS/UX/A/GEO.TEX), which keeps showing the original"),
        "{w}"
    );
    // A new path (no stock copy) the mod's BIN and the mapgeo name: relocated, no warning.
    let mod_bin = bin_with_refs(&[tex, new_tex], true);
    let small = noise(b"TEX\0", 300, 8);
    let p = plan(&[input("ui.wad.client", new_tex, &small), input("ui.wad.client", "data/a/ref.bin", &mod_bin)], &env)
        .unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert!(matches!(placement_of(&p, "new.tex"), Placement::Relocated { .. }));
    assert!(!p.warnings.iter().any(|w| w.contains("not BINs")), "{:?}", p.warnings);
    std::fs::remove_dir_all(&root).ok();
}

/// A mod BIN that names a relocated file but cannot be parsed is not silently dropped
/// (which would leave the file unreachable): the file is refused with the reason. That holds for
/// a BIN the game loads; one it cannot load (a new path nothing names) loads nothing either.
#[test]
fn unparseable_mod_bin_referrer_is_refused() {
    let root = tmp_root("plan_badbin");
    let tex = "assets/ux/a/icon.tex";
    fake_install(
        &root,
        &[(
            "DATA/FINAL/UI.wad.client",
            vec![
                (tex, 3, noise(b"TEX\0", 500, 1)),
                ("data/ux/mod.bin", 3, bin_with_refs(&["assets/ux/a/other.tex"], true)),
            ],
        )],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    // PROP v3 with an implausible dependency count, then the path as a u16-prefixed string.
    let mut bad = b"PROP".to_vec();
    bad.extend_from_slice(&3u32.to_le_bytes());
    bad.extend_from_slice(&u32::MAX.to_le_bytes());
    bad.extend_from_slice(&(tex.len() as u16).to_le_bytes());
    bad.extend_from_slice(tex.as_bytes());
    let big = noise(b"TEX\0", 20000, 7);
    let p = plan(&[input("ui.wad.client", tex, &big), input("ui.wad.client", "data/ux/mod.bin", &bad)], &env).unwrap();
    let err = p.unhandled_error().expect("refused");
    assert!(err.contains("icon.tex") && err.contains("cannot be parsed"), "{err}");
    // The same BIN under a path nothing loads: both are skipped, each with its warning.
    let p = plan(&[input("ui.wad.client", tex, &big), input("ui.wad.client", "data/ux/new.bin", &bad)], &env).unwrap();
    assert!(p.unplaceable.is_empty() && p.files.is_empty(), "{:?}", p.unplaceable);
    assert_eq!(p.inert, vec!["ui.wad.client:data/ux/new.bin".to_string()]);
    assert!(p.unreferenced.len() == 1 && p.unreferenced[0].0.ends_with("icon.tex"), "{:?}", p.unreferenced);
    // Unless something loads that BIN: another BIN of the mod written at its own stock slot.
    let loader = bin_with_refs(&["data/ux/new.bin"], true);
    let ins = [
        input("ui.wad.client", tex, &big),
        input("ui.wad.client", "data/ux/new.bin", &bad),
        input("ui.wad.client", "data/ux/mod.bin", &loader),
    ];
    let err = plan(&ins, &env).unwrap().unhandled_error().expect("refused");
    assert!(err.contains("icon.tex") && err.contains("cannot be parsed"), "{err}");
    std::fs::remove_dir_all(&root).ok();
}

/// A mod often carries files of other champions in its champion's WAD (leftovers, or packed for
/// another mod): only the other champion's BINs name them, and those load their own WAD's copy.
/// Nothing loads them from this WAD: not installed, one warning, never a refusal; and their own
/// BINs keep nothing else alive. The same files are still required when a BIN of the mod that the
/// game loads names them.
#[test]
fn files_only_other_wads_load_are_not_installed() {
    let root = tmp_root("plan_not_loaded");
    let (theirs, twin) = ("assets/characters/ahri/glow.tex", "assets/characters/ahri/orb.tex");
    let zed_bin = "data/zed.bin";
    fake_install(
        &root,
        &[
            (
                "DATA/FINAL/Champions/Ahri.wad.client",
                vec![
                    (theirs, 3, noise(b"TEX\0", 500, 1)),
                    (twin, 3, noise(b"TEX\0", 500, 2)),
                    ("data/ahri.bin", 3, bin_with_refs(&[theirs, twin], true)),
                ],
            ),
            (
                "DATA/FINAL/Champions/Zed.wad.client",
                vec![(zed_bin, 3, bin_with_refs(&["assets/characters/zed/a.tex"], true))],
            ),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let (a, b, own) = (noise(b"TEX\0", 900, 3), noise(b"DDS ", 900, 4), noise(b"TEX\0", 900, 5));
    // Ahri's BIN names orb.tex; the loader would also take an orb.dds. The mod's new BIN is
    // loaded by nothing, so the texture only it names is not needed either.
    let lost = bin_with_refs(&["assets/characters/zed/only_lost.tex", theirs], true);
    let zed = |p: &'static str, d| input("zed.wad.client", p, d);
    let ins = [
        zed(theirs, &a),
        zed("assets/characters/ahri/orb.dds", &b),
        zed("data/lost.bin", &lost),
        zed("assets/characters/zed/only_lost.tex", &own),
    ];
    let p = plan(&ins, &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert!(p.files.is_empty(), "{:?}", p.files.iter().map(|f| &f.label).collect::<Vec<_>>());
    let named: Vec<&str> = p.not_loaded.iter().map(|x| x.0.as_str()).collect();
    assert_eq!(
        named,
        ["zed.wad.client:assets/characters/ahri/glow.tex", "zed.wad.client:assets/characters/ahri/orb.dds"]
    );
    assert!(
        p.not_loaded[0].1.contains("ahri.wad.client:") && p.not_loaded[0].1.contains("the copy of its own WAD"),
        "{:?}",
        p.not_loaded
    );
    assert_eq!(p.inert.len(), 2, "{:?}", p.inert);
    assert!(
        p.warnings.iter().any(|w| w.starts_with("2 file(s) not installed: only files of other WADs")),
        "{:?}",
        p.warnings
    );
    // A BIN of the mod at its own stock slot names the same file: it must be installed.
    let uses = bin_with_refs(&[theirs], true);
    let p = plan(&[zed(theirs, &a), zed(zed_bin, &uses)], &env).unwrap();
    assert!(p.unplaceable.is_empty() && p.not_loaded.is_empty(), "{:?}", p.unplaceable);
    assert!(matches!(placement_of(&p, "glow.tex"), Placement::Relocated { .. }));
    // Another part of the mod names it, which this plan cannot rewrite: refused.
    let env = env_of(&gi).with_external_refs([wad::path_hash(theirs)].into_iter().collect());
    let p = plan(&[zed(theirs, &a)], &env).unwrap();
    assert!(p.unplaceable.len() == 1 && p.not_loaded.is_empty(), "{:?}", p.not_loaded);
    std::fs::remove_dir_all(&root).ok();
}

/// One path in two map WADs, too big for both slots, each named by its own map's BIN, which must
/// also be rewritten for a file of every game. The mod's copies are the same: one place serves
/// both maps. They differ: each map's BIN is rewritten with its own copy's place. One of them stays
/// in its slot with other content: a BIN rewritten for the other file cannot keep it, refused.
#[test]
fn same_path_in_two_maps() {
    let root = tmp_root("plan_two_maps");
    let (vo, ui) = ("assets/sounds/announcer.dat", "assets/ux/a/table.dat");
    let map_bin = |s: &str| bin_with_refs(&[vo, ui, s], true);
    fake_install(
        &root,
        &[
            (
                "DATA/FINAL/Maps/Shipping/Map11.wad.client",
                vec![(vo, 3, noise(b"LOOS", 500, 1)), ("data/m11.bin", 3, map_bin("assets/a/11.tex"))],
            ),
            (
                "DATA/FINAL/Maps/Shipping/Map12.wad.client",
                vec![(vo, 3, noise(b"LOOS", 500, 1)), ("data/m12.bin", 3, map_bin("assets/a/12.tex"))],
            ),
            ("DATA/FINAL/UI.wad.client", vec![(ui, 3, noise(b"LOOS", 500, 2))]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let (one, two, small, icon) =
        (noise(b"LOOS", 9000, 3), noise(b"LOOS", 9000, 4), noise(b"LOOS", 400, 5), noise(b"LOOS", 9000, 6));
    let cw = container(
        (0..6)
            .map(|i| {
                cslot(
                    [
                        "assets/c/a.dat",
                        "assets/c/b.dat",
                        "assets/c/c.dat",
                        "assets/c/d.dat",
                        "assets/c/e.dat",
                        "assets/c/f.dat",
                    ][i],
                    3,
                    20_000,
                    20_000,
                )
            })
            .collect(),
    );
    let run = |a: &[u8], b: &[u8]| -> std::result::Result<(usize, Vec<Vec<u64>>), String> {
        let ins =
            [input("map11.wad.client", vo, a), input("map12.wad.client", vo, b), input("ui.wad.client", ui, &icon)];
        let p = plan(&ins, &env).unwrap();
        if let Some(e) = p.unhandled_error() {
            return Err(e);
        }
        let asg = assign(&p, &cw, true).unwrap().unwrap_or_else(|f| panic!("{f:?}"));
        // What each map's BIN names now, as the content behind it.
        let shown = ["data/m11.bin", "data/m12.bin"]
            .iter()
            .map(|b| {
                let i = p.files.iter().position(|f| f.path_hash == wad::path_hash(b)).unwrap();
                let refs = crate::game::index::bin_reference_hashes(&asg.bin_bytes[&i].0).0;
                assert!(
                    !refs.contains(&wad::path_hash(vo)) && !refs.contains(&wad::path_hash(ui)),
                    "{b} still names an original"
                );
                let mut c: Vec<u64> = asg
                    .slots
                    .iter()
                    .filter(|s| refs.contains(&s.slot_hash))
                    .map(|s| p.files[s.files[0]].content)
                    .collect();
                c.sort_unstable();
                c
            })
            .collect();
        Ok((asg.slots.iter().filter(|s| !s.hosted_bin).count(), shown))
    };
    let h = xxhash_rust::xxh3::xxh3_64;
    let set = |a: &[u8]| {
        let mut v = vec![h(a), h(&icon)];
        v.sort_unstable();
        v
    };
    let (n, shown) = run(&one, &one).unwrap();
    assert_eq!((n, shown), (2, vec![set(&one), set(&one)]));
    let (n, shown) = run(&one, &two).unwrap();
    assert_eq!((n, shown), (3, vec![set(&one), set(&two)]));
    let e = run(&one, &small).unwrap_err();
    assert!(
        e.contains("map11.wad.client:assets/sounds/announcer.dat") && e.contains("loads its own copy of this one"),
        "{e}"
    );
    std::fs::remove_dir_all(&root).ok();
}

/// The referrer rule for other appliers: a HUD icon named by its champion BIN and by a
/// buff script (`.luaobj`, not a BIN) moves with a warning (the script keeps the original);
/// one named only by BINs moves when they are all rewritten.
#[test]
fn relocation_referrers_for_other_appliers() {
    let root = tmp_root("plan_blockers");
    let (icon, other) = ("assets/characters/zed/hud/icons2d/zed_e.dds", "assets/characters/zed/hud/icons2d/zed_q.dds");
    let mut lua = b"\x1bLuaQ\x00\x01\x04".to_vec();
    lua.extend_from_slice(b"\x00\x00ASSETS/Characters/Zed/HUD/Icons2D/Zed_E.dds\x00");
    fake_install(
        &root,
        &[
            (
                "DATA/FINAL/Champions/Zed.wad.client",
                vec![
                    (icon, 3, noise(b"DDS ", 500, 1)),
                    (other, 3, noise(b"DDS ", 500, 2)),
                    (SKIN_BIN, 3, bin_with_refs(&[icon, other], true)),
                ],
            ),
            ("DATA/FINAL/Scripts.wad.client", vec![("data/buffs/zed_e.luaobj", 3, lua)]),
            ("DATA/FINAL/Global.wad.client", vec![("data/items/q.bin", 3, bin_with_refs(&[other], true))]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let zed = "DATA/FINAL/Champions/Zed.wad.client";
    let global = ("data/final/global.wad.client".to_string(), wad::path_hash("data/items/q.bin"));
    let skin: HashSet<(String, u64)> = [(zed.to_ascii_lowercase(), wad::path_hash(SKIN_BIN))].into_iter().collect();
    let referrers = |path: &str| relocation_referrers_many(&env, &[(zed, &[wad::path_hash(path)])]).unwrap().remove(0);
    // The buff script keeps loading the original: a warning, never a blocker.
    let r = referrers(icon).check(&skin);
    assert!(r.blockers.is_empty(), "{:?}", r.blockers);
    assert_eq!(r.kept_original.len(), 1, "{:?}", r.kept_original);
    assert!(
        r.kept_original[0].contains("(a compiled Lua script, as ASSETS/Characters/Zed/HUD/Icons2D/Zed_E.dds)"),
        "{:?}",
        r.kept_original
    );
    let w = kept_original_warning(&[("zed_e.dds".to_string(), r.kept_original.clone())]).unwrap();
    assert!(
        w.contains("zed_e.dds is named by scripts.wad.client:") && w.ends_with("which keeps showing the original"),
        "{w}"
    );
    // The other icon is also named by an every-game BIN of Global.wad: it loads the
    // champion's copy (only the champion ships the path), so it must be rewritten too.
    let refs = referrers(other);
    assert_eq!(refs.rewrite.len(), 2, "{refs:?}");
    let r = referrers(other).check(&skin);
    assert!(
        r.blockers.len() == 1
            && r.blockers[0].starts_with("global.wad.client:")
            && r.blockers[0].contains("is not rewritten"),
        "{r:?}"
    );
    let mut both = skin.clone();
    both.insert(global);
    let r = referrers(other).check(&both);
    assert!(r.blockers.is_empty() && r.kept_original.is_empty(), "{r:?}");
    let r = referrers(other).check(&HashSet::new());
    assert_eq!(r.blockers.len(), 2, "{r:?}");
    std::fs::remove_dir_all(&root).ok();
}

/// A file overridden in every WAD that ships it (UI.wad and Map11): an every-game BIN loads
/// UI's copy (rewrite) or, for the Map11 owner alone, stays on the stock copy; merged over the
/// owners it is rewritten.
#[test]
fn merged_owners_rewrite_what_any_owner_rewrites() {
    let root = tmp_root("plan_merge");
    let tex = "assets/shared/a.tex";
    fake_install(
        &root,
        &[
            ("DATA/FINAL/UI.wad.client", vec![(tex, 3, noise(b"TEX\0", 500, 1))]),
            ("DATA/FINAL/Maps/Shipping/Map11.wad.client", vec![(tex, 3, noise(b"TEX\0", 500, 1))]),
            ("DATA/FINAL/Global.wad.client", vec![("data/g.bin", 3, bin_with_refs(&[tex], true))]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let k = [wad::path_hash(tex)];
    let per = relocation_referrers_many(
        &env,
        &[("DATA/FINAL/UI.wad.client", &k), ("DATA/FINAL/Maps/Shipping/Map11.wad.client", &k)],
    )
    .unwrap();
    assert_eq!(per[0].rewrite.len(), 1);
    assert!(per[1].rewrite.is_empty() && per[1].kept_bins.len() == 1, "{:?}", per[1]);
    let m = RelocationReferrers::merge_owners(&per);
    assert!(m.rewrite.len() == 1 && m.kept_bins.is_empty(), "{m:?}");
    let rewritten: HashSet<(String, u64)> =
        [("data/final/global.wad.client".to_string(), wad::path_hash("data/g.bin"))].into_iter().collect();
    assert!(m.check(&rewritten).blockers.is_empty());
    // For the Map11 owner alone the Global BIN stays on the stock copy (warning), unless it is
    // rewritten anyway (then it would follow: blocker).
    assert_eq!(per[1].check(&rewritten).blockers.len(), 1);
    let alone = per[1].check(&HashSet::new());
    assert!(
        alone.blockers.is_empty()
            && alone.kept_original.len() == 1
            && alone.kept_original[0].contains("(a BIN loaded in every game"),
        "{alone:?}"
    );
    std::fs::remove_dir_all(&root).ok();
}

/// Build a valid 64x64 DXT1 DDS (no mips) with deterministic block data (`period` controls
/// compressibility: smaller period -> tighter zstd slot).
fn dxt1_dds_64(seed: u32, period: usize) -> Vec<u8> {
    let mut d = vec![0u8; 128 + 2048];
    d[..4].copy_from_slice(b"DDS ");
    d[4..8].copy_from_slice(&124u32.to_le_bytes());
    d[8..12].copy_from_slice(&0x0008_1007u32.to_le_bytes());
    d[12..16].copy_from_slice(&64u32.to_le_bytes());
    d[16..20].copy_from_slice(&64u32.to_le_bytes());
    d[20..24].copy_from_slice(&2048u32.to_le_bytes());
    d[76..80].copy_from_slice(&32u32.to_le_bytes());
    d[80..84].copy_from_slice(&4u32.to_le_bytes());
    d[84..88].copy_from_slice(b"DXT1");
    d[108..112].copy_from_slice(&0x1000u32.to_le_bytes());
    for i in 0..256usize {
        let k = ((i % period) as u32).wrapping_add(seed).wrapping_mul(2_654_435_761);
        let c0 = (k as u16) | 0x8000;
        let c1 = ((k >> 16) as u16) & 0x7FFF;
        let off = 128 + i * 8;
        d[off..off + 2].copy_from_slice(&c0.to_le_bytes());
        d[off + 2..off + 4].copy_from_slice(&c1.to_le_bytes());
        d[off + 4..off + 8].copy_from_slice(&k.rotate_left(7).to_le_bytes());
    }
    d
}

/// Build a valid 64x64 DXT1 TEX (no mips) from the same block pattern.
fn dxt1_tex_64(seed: u32, period: usize) -> Vec<u8> {
    let dds = dxt1_dds_64(seed, period);
    let mut t = b"TEX\0".to_vec();
    t.extend_from_slice(&64u16.to_le_bytes());
    t.extend_from_slice(&64u16.to_le_bytes());
    t.extend_from_slice(&[1, 10, 0, 0]);
    t.extend_from_slice(&dds[128..]);
    t
}

/// Build a detailed 64x64 translucent DXT5 DDS with full mip chain (larger `usz` and harder to compress
/// than a stock DXT1 slot, and with no lossless DXT1 form).
fn detailed_dxt5_dds_64(seed: u32) -> Vec<u8> {
    let mut d = vec![0u8; 128];
    d[..4].copy_from_slice(b"DDS ");
    d[4..8].copy_from_slice(&124u32.to_le_bytes());
    d[8..12].copy_from_slice(&0x000A_1007u32.to_le_bytes());
    d[12..16].copy_from_slice(&64u32.to_le_bytes());
    d[16..20].copy_from_slice(&64u32.to_le_bytes());
    d[20..24].copy_from_slice(&4096u32.to_le_bytes());
    d[28..32].copy_from_slice(&7u32.to_le_bytes());
    d[76..80].copy_from_slice(&32u32.to_le_bytes());
    d[80..84].copy_from_slice(&4u32.to_le_bytes());
    d[84..88].copy_from_slice(b"DXT5");
    d[108..112].copy_from_slice(&0x0040_1008u32.to_le_bytes());
    let total_blocks: usize = [256, 64, 16, 4, 1, 1, 1].into_iter().sum();
    for i in 0..total_blocks {
        let k = (i as u32).wrapping_add(seed).wrapping_mul(2_654_435_761).rotate_left(11);
        let c0 = (k as u16) | 0x8000;
        let c1 = ((k >> 16) as u16) & 0x7FFF;
        let mut blk = [0u8; 16];
        blk[..2].fill(100);
        blk[8..10].copy_from_slice(&c0.to_le_bytes());
        blk[10..12].copy_from_slice(&c1.to_le_bytes());
        blk[12..16].copy_from_slice(&k.rotate_left(19).to_le_bytes());
        d.extend_from_slice(&blk);
    }
    d
}

/// A compiled Lua script that names `paths`.
fn lua_with(paths: &[&str]) -> Vec<u8> {
    let mut b = b"\x1bLuaQ\x00\x01\x04\x08\x04\x08\x00".to_vec();
    for p in paths {
        b.push(0);
        b.extend_from_slice(p.as_bytes());
        b.push(0);
    }
    b
}

/// Stock textures named only by compiled Lua scripts (`.luaobj`) — whether stock, `.dds`→`.tex`
/// twin, or mod-shipped `.luaobj` — cannot be redirected, so when they exceed their stock slot they
/// are re-encoded/resized in place into their stock slot instead of being skipped.
#[test]
fn fixed_referrer_stock_textures_are_rescued_in_place() {
    let root = tmp_root("plan_luaobj_rescue");
    let direct = "assets/characters/zed/hud/icons2d/zed_buff.dds";
    let twin_dds = "assets/characters/zed/hud/icons2d/zed_twin.dds";
    let twin_tex = "assets/characters/zed/hud/icons2d/zed_twin.tex";
    let mod_lua_icon = "assets/characters/zed/hud/icons2d/zed_modlua.dds";

    let stock_lua =
        lua_with(&["ASSETS/Characters/Zed/HUD/Icons2D/Zed_Buff.dds", "ASSETS/Characters/Zed/HUD/Icons2D/Zed_Twin.dds"]);
    let stock_slot_lua = lua_with(&["ASSETS/Characters/Zed/HUD/Icons2D/Placeholder_Long_Name_For_Space.dds"]);
    let mod_lua = lua_with(&["ASSETS/Characters/Zed/HUD/Icons2D/Zed_ModLua.dds"]);

    // Slots of 2176 and 2060 bytes: too small for a DXT5 with all its mips, which is translucent and so has
    // no smaller lossless form either.
    fake_install(
        &root,
        &[
            (
                "DATA/FINAL/Champions/Zed.wad.client",
                vec![
                    (direct, 3, dxt1_dds_64(1, 96)),
                    (twin_tex, 3, dxt1_tex_64(2, 96)),
                    (mod_lua_icon, 3, dxt1_dds_64(3, 96)),
                ],
            ),
            (
                "DATA/FINAL/Scripts.wad.client",
                vec![("data/buffs/zed_buff.luaobj", 3, stock_lua), ("data/buffs/zed_custom.luaobj", 3, stock_slot_lua)],
            ),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);

    let d1 = detailed_dxt5_dds_64(11);
    let d2 = detailed_dxt5_dds_64(22);
    let d3 = detailed_dxt5_dds_64(33);
    let inputs = [
        input("zed.wad.client", direct, &d1),
        input("zed.wad.client", twin_dds, &d2),
        input("zed.wad.client", mod_lua_icon, &d3),
        input("scripts.wad.client", "data/buffs/zed_custom.luaobj", &mod_lua),
    ];
    let p = plan(&inputs, &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert!(p.unreferenced.is_empty(), "{:?}", p.unreferenced);
    assert!(matches!(placement_of(&p, "zed_buff.dds"), Placement::InPlace { .. }));
    assert!(matches!(placement_of(&p, "zed_twin.dds"), Placement::InPlace { .. }));
    assert!(matches!(placement_of(&p, "zed_modlua.dds"), Placement::InPlace { .. }));

    // The twin `.dds` rescues into the stock `.tex` slot cleanly.
    let twin_f = p.files.iter().find(|f| f.label.ends_with("zed_twin.dds")).unwrap();
    assert_eq!(twin_f.path_hash, wad::path_hash(twin_tex));
    assert!(twin_f.data.starts_with(b"TEX\0"));

    // All rescued textures align cleanly to their exact stock slot sizes and checksums.
    let sw = finalize_stock(&p, None).unwrap();
    assert_eq!(sw.len(), 4);
    for w in &sw {
        assert_eq!(w.bytes.len(), w.entry.csz as usize);
        assert_eq!(xxhash_rust::xxh3::xxh3_64(&w.bytes), w.entry.checksum);
    }
    assert!(
        p.warnings.iter().any(|w| w.starts_with("3 texture(s)") && w.contains("re-encoded to fit")),
        "{:?}",
        p.warnings
    );
    assert!(p.quality_matters);

    // The user wants no lower quality: they are left out, the script the mod brings is not.
    let p = plan(&inputs, &env.with_lossless(true)).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert_eq!((p.files.len(), p.kept_stock.len(), p.quality_matters), (1, 3, true));
    assert!(p.unreferenced.is_empty() && p.inert.is_empty(), "{:?} {:?}", p.unreferenced, p.inert);
    assert!(p.warnings.iter().any(|w| w.starts_with("3 texture(s) only fit")), "{:?}", p.warnings);
    std::fs::remove_dir_all(&root).ok();
}

/// An icon that misses its slot, which a BIN and a script name: it moves for the BIN, as it is, and a smaller copy goes
/// to its slot for the script. Without lower quality allowed the script keeps the original, and it says so.
#[test]
fn an_icon_a_script_names_too_goes_to_both_places() {
    let root = tmp_root("plan_icon_copy");
    let (icon, bin) = ("assets/characters/zed/hud/icons2d/zed_w.dds", "data/characters/zed/zed.bin");
    let script = lua_with(&["ASSETS/Characters/Zed/HUD/Icons2D/Zed_W.dds"]);
    let champion = vec![(icon, 3, dxt1_dds_64(1, 96)), (bin, 3, bin_with_refs(&[icon], true))];
    fake_install(
        &root,
        &[
            ("DATA/FINAL/Champions/Zed.wad.client", champion),
            ("DATA/FINAL/Scripts.wad.client", vec![("data/buffs/zed_w.luaobj", 3, script)]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let new = detailed_dxt5_dds_64(11);
    let p = plan(&[input("zed.wad.client", icon, &new)], &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    let moved = p.files.iter().find(|f| f.path_hash == wad::path_hash(icon)).unwrap();
    assert!(moved.is_relocated() && *moved.data == new[..], "the BIN gets it as it is");
    let [copy] = &p.copies[..] else { panic!("{:?}", p.copies) };
    assert!(copy.path_hash == moved.path_hash && copy.data[84..88] == *b"DXT1" && copy.data.len() == 2176);
    assert!(p.stock_writes().contains(&("data/final/champions/zed.wad.client".into(), copy.path_hash)));
    let kept = |p: &OverridePlan| p.warnings.iter().any(|w| w.contains("do not follow the move"));
    assert!(!kept(&p) && p.quality_matters, "{:?}", p.warnings);
    assert!(p.warnings.iter().any(|w| w.starts_with("1 moved texture(s)")), "{:?}", p.warnings);

    let p = plan(&[input("zed.wad.client", icon, &new)], &env.with_lossless(true)).unwrap();
    assert!(p.copies.is_empty() && kept(&p) && p.quality_matters, "{:?}", p.warnings);
    std::fs::remove_dir_all(&root).ok();
}

/// Two icons the game stores as one chunk: only one of them can be shown. It says which, and installs one
/// picture for both without a word when they are the same.
#[test]
fn rescued_textures_of_one_chunk_are_not_both_installed() {
    let root = tmp_root("plan_luaobj_shared");
    let (a, b) = ("assets/ux/icon_a.dds", "assets/ux/icon_b.dds");
    let ui = "DATA/FINAL/UI.wad.client";
    let lua = lua_with(&["ASSETS/UX/Icon_A.dds", "ASSETS/UX/Icon_B.dds"]);
    fake_install(
        &root,
        &[
            (ui, vec![(a, 3, dxt1_dds_64(1, 96)), (b, 3, dxt1_dds_64(1, 96))]),
            ("DATA/FINAL/Scripts.wad.client", vec![("data/x.luaobj", 3, lua)]),
        ],
    );
    share_chunk(&root, ui, a, b);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let (one, other) = (detailed_dxt5_dds_64(11), detailed_dxt5_dds_64(22));

    // The order of the files in the mod does not matter.
    for swapped in [false, true] {
        let mut inputs = [input("ui.wad.client", a, &one), input("ui.wad.client", b, &other)];
        if swapped {
            inputs.reverse();
        }
        let p = plan(&inputs, &env).unwrap();
        assert!(p.unplaceable.is_empty() && p.unreferenced.is_empty(), "{:?} {:?}", p.unplaceable, p.unreferenced);
        assert_eq!(p.files.len(), 1);
        assert!(p.files[0].label.ends_with("icon_a.dds"), "{}", p.files[0].label);
        let [(kept, why)] = p.kept_stock.as_slice() else { panic!("{:?}", p.kept_stock) };
        assert!(kept.ends_with("icon_b.dds") && why.contains("icon_a.dds"), "{kept}: {why}");
    }

    let p = plan(&[input("ui.wad.client", a, &one), input("ui.wad.client", b, &one)], &env).unwrap();
    assert_eq!(p.files.len(), 1);
    assert!(p.unplaceable.is_empty() && p.unreferenced.is_empty() && p.kept_stock.is_empty());
    assert_eq!(p.warnings.len(), 1, "{:?}", p.warnings);
    std::fs::remove_dir_all(&root).ok();
}
