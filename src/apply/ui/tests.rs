//! Tests of the UI part: references, claims, fonts, the stock BINs that follow.

use super::analyze::Analysis;
use super::claim::{claim, RefSets};
use super::fonts::{is_font, walk_fields, FontSlot};
use super::harvest::harvest_schema;
use super::place::place;
use super::rehost::rehost_stock_bins;
use super::*;
use crate::apply::test_support::{entry, mod_of};
use crate::catalog::{ContainerSlot, ContainerWad};
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{
    encode_object, BinField, BinObject, BinStruct, BinValue, PropBin, KIND_EMBED, KIND_FILE, KIND_LIST, KIND_STRING,
};
use crate::formats::wad::path_hash;
use crate::planning::overrides::test_support::{bin_with_refs, fake_install, noise, tmp_root};
use crate::planning::overrides::PlanEnv;
use crate::planning::stack_solver::view::{PoolCont, PoolView};
use std::collections::{HashMap, HashSet};

fn str_field(name: u32, s: &str) -> BinField {
    BinField { name, value: BinValue::String(s.as_bytes().to_vec()) }
}

fn bin_with(objects: Vec<BinObject>) -> Vec<u8> {
    let mut pb = PropBin { version: 3, ..Default::default() };
    for o in objects {
        pb.classes.push(o.class_hash);
        pb.objects.push(encode_object(&o).unwrap());
    }
    pb.to_bytes()
}

#[test]
fn ref_sets_split_direct_file_and_implicit() {
    let file_h = path_hash("assets/ux/by_hash.tex");
    let o = BinObject {
        path_hash: 1,
        class_hash: 2,
        fields: vec![
            str_field(3, "ASSETS/UX/Icons/Foo.dds"),
            BinField { name: 4, value: BinValue::Fixed(KIND_FILE, file_h.to_le_bytes().to_vec()) },
            str_field(5, "assets/sounds/x_events.bnk"),
        ],
    };
    let r = RefSets::of(&bin_with(vec![o]));
    assert!(r.direct.contains(&path_hash("assets/ux/icons/foo.dds")));
    assert!(r.direct.contains(&path_hash("assets/ux/icons/foo.tex")));
    assert!(r.implicit.contains(&path_hash("assets/ux/icons/2x_foo.tex")));
    assert!(!r.direct.contains(&path_hash("assets/ux/icons/2x_foo.tex")));
    assert!(r.implicit.contains(&path_hash("assets/sounds/x_audio.wpk")));
    assert!(r.file.contains(&file_h));
    assert!(!r.direct.contains(&file_h));
}

#[test]
fn font_scope_follows_locale_fields_and_keys() {
    // { locale: "ja_jp", font: A }, { font: B } (unscoped), map { "ko_kr": { font: C } }
    let st = |fields: Vec<BinField>| BinValue::Struct(KIND_EMBED, Some(BinStruct { class_hash: 9, fields }));
    let fields = vec![
        BinField {
            name: 1,
            value: BinValue::List(
                KIND_LIST,
                KIND_EMBED,
                vec![
                    st(vec![str_field(2, "ja_jp"), str_field(3, "ASSETS/UX/Fonts/A.ttf")]),
                    st(vec![str_field(3, "ASSETS/UX/Fonts/B.ttf")]),
                ],
            ),
        },
        BinField {
            name: 4,
            value: BinValue::Map(
                KIND_STRING,
                KIND_EMBED,
                vec![(BinValue::String(b"ko_KR".to_vec()), st(vec![str_field(3, "ASSETS/UX/Fonts/C.ttf")]))],
            ),
        },
    ];
    let locales: HashSet<String> = ["fr_fr".to_string()].into_iter().collect();
    let mut used = HashSet::new();
    let mut names = HashMap::new();
    let mut rec = |h: u64, n: Option<&str>, scope: Option<&str>| {
        if let Some(n) = n {
            names.insert(h, n.to_string());
        }
        if scope.is_none_or(|s| locales.contains(s)) {
            used.insert(h);
        }
    };
    walk_fields(&fields, None, &mut rec);
    let h = |p: &str| path_hash(p);
    assert!(!used.contains(&h("assets/ux/fonts/a.ttf")));
    assert!(used.contains(&h("assets/ux/fonts/b.ttf")));
    assert!(!used.contains(&h("assets/ux/fonts/c.ttf")));
    assert_eq!(names.get(&h("assets/ux/fonts/a.ttf")).map(String::as_str), Some("assets/ux/fonts/a.ttf"));
    // The same font scoped to the installed locale is used.
    let locales2: HashSet<String> = ["ja_jp".to_string()].into_iter().collect();
    let mut used2 = HashSet::new();
    walk_fields(&fields, None, &mut |hh, _, s: Option<&str>| {
        if s.is_none_or(|s| locales2.contains(s)) {
            used2.insert(hh);
        }
    });
    assert!(used2.contains(&h("assets/ux/fonts/a.ttf")));
}

fn loaded(files: Vec<(&str, &str, Vec<u8>)>) -> LoadedMod {
    mod_of(files.into_iter().map(|(wad, path, data)| entry(wad, path, data)).collect())
}

#[test]
fn claim_is_the_reference_closure_of_the_patched_targets() {
    let sub_h = path_hash("data/ui/sub.bin");
    let target = BinObject {
        path_hash: 1,
        class_hash: 2,
        fields: vec![
            str_field(3, "ASSETS/UX/A.dds"),
            BinField { name: 4, value: BinValue::Fixed(KIND_FILE, sub_h.to_le_bytes().to_vec()) },
        ],
    };
    let sub = bin_with(vec![BinObject { path_hash: 5, class_hash: 6, fields: vec![str_field(7, "assets/ux/b.tex")] }]);
    let units =
        vec![BinUnit { label: "t".into(), hash: 9, owners: Vec::new(), bytes: bin_with(vec![target]), stock: false }];
    let m = loaded(vec![
        ("ui.wad.client", "assets/ux/a.tex", b"TEX\0a".to_vec()),
        ("ui.wad.client", "data/ui/sub.bin", sub.clone()),
        ("ui.wad.client", "assets/ux/b.tex", b"TEX\0b".to_vec()),
        ("ui.wad.client", "assets/ux/2x_a.tex", b"TEX\0c".to_vec()),
        ("ui.wad.client", "assets/ux/unrelated.tex", b"TEX\0d".to_vec()),
        ("ui.fr_fr.wad.client", "assets/ux/a.tex", b"TEX\0a".to_vec()),
    ]);
    let c = claim(&m, &units).unwrap();
    let claimed: Vec<String> = m
        .entries
        .iter()
        .filter(|e| c.hashes.contains(&e.path_hash))
        .map(|e| format!("{}/{}", e.wad, e.path_hint.as_deref().unwrap()))
        .collect();
    assert_eq!(
        claimed,
        vec![
            "ui.wad.client/assets/ux/a.tex",
            "ui.wad.client/data/ui/sub.bin",
            "ui.wad.client/assets/ux/b.tex",
            "ui.wad.client/assets/ux/2x_a.tex",
            "ui.fr_fr.wad.client/assets/ux/a.tex",
        ]
    );
    // 2x_ variant is only an implicit reference; a.tex (via .dds twin) and sub.bin (FILE) are direct.
    assert!(c.refs.implicit.contains(&path_hash("assets/ux/2x_a.tex")));
    assert!(c.refs.direct.contains(&path_hash("assets/ux/a.tex")));
    assert!(c.refs.file.contains(&sub_h));
    // The mod's own version of a target is in the edited target already.
    let own = vec![BinUnit { hash: sub_h, ..units.into_iter().next().unwrap() }];
    let c = claim(&m, &own).unwrap();
    assert!(c.hashes.contains(&sub_h) && c.hashes.len() == 3 && c.files.iter().all(|e| e.path_hash != sub_h));
    // Same path, different bytes in two mod WADs: ambiguous.
    let bad = loaded(vec![
        ("ui.wad.client", "assets/ux/a.tex", b"TEX\0a".to_vec()),
        ("ui.fr_fr.wad.client", "assets/ux/a.tex", b"TEX\0X".to_vec()),
    ]);
    assert!(claim(&bad, &own).is_err());
}

/// A relocated file is followed by the same BINs as in a file-override part: a UI texture is rewritten
/// in every played WAD whose BINs load it (here Global.wad), the buff script naming it keeps
/// the original (warning); a champion texture another champion's BIN names (loaded with it in
/// some games only) leaves that BIN on the stock copy (warning).
#[test]
fn rehost_follows_referrers_in_every_played_wad() {
    let root = tmp_root("ui_rehost");
    let (tex, champ_tex) = ("assets/ux/a/icon.tex", "assets/characters/zed/hud/zed_q.dds");
    let mut lua = b"\x1bLuaQ\x00\x01\x04\x00\x00".to_vec();
    lua.extend_from_slice(b"ASSETS/UX/A/Icon.tex\x00");
    fake_install(
        &root,
        &[
            (
                "DATA/FINAL/UI.wad.client",
                vec![(tex, 3, noise(b"TEX\0", 500, 1)), ("data/ux/a.bin", 3, bin_with_refs(&[tex], true))],
            ),
            ("DATA/FINAL/Global.wad.client", vec![("data/g.bin", 3, bin_with_refs(&[tex], true))]),
            ("DATA/FINAL/Scripts.wad.client", vec![("data/s.luaobj", 3, lua)]),
            (
                "DATA/FINAL/Champions/Zed.wad.client",
                vec![
                    (champ_tex, 3, noise(b"DDS ", 500, 2)),
                    ("data/characters/zed/zed.bin", 3, bin_with_refs(&[champ_tex], true)),
                ],
            ),
            (
                "DATA/FINAL/Champions/Ahri.wad.client",
                vec![("data/characters/ahri/ahri.bin", 3, bin_with_refs(&[champ_tex], true))],
            ),
        ],
    );
    let index = GameIndex::build(&root).unwrap();
    let unit = |path: &str, rel: &str| {
        let data = noise(b"TEX\0", 9000, 3);
        let h = path_hash(path);
        let e = *index.toc(rel).unwrap().get(h).unwrap();
        FileUnit {
            label: path.to_string(),
            hash: h,
            kind: PayloadKind::detect(&data),
            size: PayloadSize::measure(&data),
            data,
            stock_owners: vec![(rel.to_string(), e)],
        }
    };
    let env = PlanEnv::new(&index, "fr_FR", Vec::new());
    let ui = "DATA/FINAL/UI.wad.client";
    let mut bins: Vec<BinUnit> = Vec::new();
    let kept = rehost_stock_bins(&env, &[&unit(tex, ui)], &[ui.to_string()], false, &mut bins).unwrap();
    assert_eq!(bins.len(), 2, "{:?}", bins.iter().map(|b| &b.label).collect::<Vec<_>>());
    let owners: HashSet<String> = bins.iter().flat_map(|b| b.owners.iter().map(|o| o.0.clone())).collect();
    assert!(owners.contains("DATA/FINAL/Global.wad.client") && owners.contains(ui), "{owners:?}");
    let kept = kept.expect("kept-original warning");
    assert!(
        kept.contains("icon.tex is named by scripts.wad.client:") && kept.contains("which keeps showing the original"),
        "{kept}"
    );

    let zed = "DATA/FINAL/Champions/Zed.wad.client";
    let mut bins: Vec<BinUnit> = Vec::new();
    let kept = rehost_stock_bins(&env, &[&unit(champ_tex, zed)], &[], false, &mut bins).unwrap();
    assert_eq!(bins.len(), 1, "only Zed's own BIN is rewritten");
    let kept = kept.expect("kept-original warning");
    assert!(
        kept.contains("zed_q.dds is named by ahri.wad.client:")
            && kept.contains("loaded with champion zed in some games only: not rewritten"),
        "{kept}"
    );
    std::fs::remove_dir_all(&root).ok();
}

/// What the BINs teach is kept between the steps of one plan; another install, other WADs or an
/// edit that needs the objects must never be given it.
#[test]
fn a_kept_harvest_is_only_used_for_what_it_was_read_from() {
    let (ui, hud) = ("DATA/FINAL/UI.wad.client".to_string(), "DATA/FINAL/Global.wad.client".to_string());
    let object =
        |path_hash: u32| bin_with(vec![BinObject { class_hash: 0x99, path_hash, fields: vec![str_field(7, "x")] }]);
    let install = |tag: &str, a: u32, b: u32| {
        let root = tmp_root(tag);
        fake_install(&root, &[(&ui, vec![("data/a.bin", 3, object(a))]), (&hud, vec![("data/b.bin", 3, object(b))])]);
        (GameIndex::build(&root).unwrap(), root)
    };
    let (one, root1) = install("harvest_1", 0x10, 0x20);
    let (two, root2) = install("harvest_2", 0x30, 0x40);
    let objects = |index: &GameIndex, wads: &[String]| {
        let h = harvest_schema(index, wads, true).unwrap();
        let mut o: Vec<u32> = h.refs.as_ref().unwrap().keys().copied().collect();
        o.sort();
        assert_eq!(h.bins, o.len());
        o
    };
    let both = [ui.clone(), hud.clone()];
    // Twice, so that each question is also asked right after another one was answered.
    for _ in 0..2 {
        assert_eq!(objects(&one, &both), [0x10, 0x20]);
        assert_eq!(objects(&one, &both), [0x10, 0x20]);
        assert_eq!(objects(&two, &both), [0x30, 0x40]);
        assert_eq!(objects(&two, &both[..1]), [0x30]);
        assert_eq!(objects(&one, &both[1..]), [0x20]);
        assert!(harvest_schema(&one, &both[1..], false).unwrap().refs.is_none());
        assert_eq!(objects(&one, &both[1..]), [0x20]);
    }
    std::fs::remove_dir_all(root1).ok();
    std::fs::remove_dir_all(root2).ok();
}

#[test]
fn font_magic() {
    assert!(is_font(&[0, 1, 0, 0, 9]));
    assert!(is_font(b"OTTO...."));
    assert!(is_font(b"ttcf...."));
    assert!(!is_font(b"TEX\0...."));
}

/// The game reads the startup WAD before any container is mounted: a font setting there must lead to the
/// mod's font, which is in a stock slot, also when other files of the mod are in a container.
#[test]
fn font_settings_change_in_the_startup_wad_too() {
    let (boot, ui) = ("DATA/FINAL/Bootstrap.windows.wad.client", "DATA/FINAL/UI.wad.client");
    let (font, picture, unused) = ("assets/ux/fonts/new.ttf", "assets/ux/new.tex", "assets/ux/fonts/unused.ttf");
    let owner = |rel: &str, hash: u64| {
        let entry = TocEntry {
            path_hash: hash,
            off: 0,
            csz: 50_000,
            usz: 60_000,
            typ: 3,
            subchunk_count: 0,
            duplicate: false,
            first_subchunk: 0,
            checksum: 1,
        };
        (rel.to_string(), entry)
    };
    let bin = |label: &str, names: &str, wads: &[&str]| {
        let hash = path_hash(label);
        let owners = wads.iter().map(|w| owner(w, hash)).collect();
        BinUnit { label: label.into(), hash, owners, bytes: bin_with_refs(&[names], true), stock: false }
    };
    let file = |label: &str, data: Vec<u8>| FileUnit {
        label: label.into(),
        hash: path_hash(label),
        kind: PayloadKind::detect(&data),
        size: PayloadSize::measure(&data),
        data,
        stock_owners: Vec::new(),
    };
    let analysis = Analysis {
        bins: vec![bin("ux/fonts.bin", font, &[boot, ui]), bin("ux/pictures.bin", picture, &[boot, ui])],
        new_bins: Vec::new(),
        in_place: Vec::new(),
        relocs: vec![file(picture, noise(b"DDS ", 5000, 1))],
        fonts: vec![file(font, noise(b"OTTO", 5000, 2))],
        font_slots: vec![FontSlot {
            hash: path_hash(unused),
            path: unused.into(),
            owners: vec![owner(ui, path_hash(unused))],
        }],
        warnings: Vec::new(),
        summary: Vec::new(),
        measured: Default::default(),
    };
    let slot = ContainerSlot { p: String::new(), h: format!("{:016x}", 0x77), t: 3, u: 60_000, c: 50_000 };
    let cw = ContainerWad { id: "c".into(), slots: vec![slot], ..Default::default() };
    let view = PoolView::new(vec![PoolCont { mount: "DATA/FINAL/Audio.wad.client".into(), cw: &cw }], [(0, 0, None)]);
    let plan = place(&analysis, &HashSet::new(), &view).unwrap();
    assert_eq!((plan.slots.len(), plan.slots[0].slot_hash), (1, 0x77));
    let wads_of = |label: &str| -> Vec<&str> {
        plan.stock.iter().filter(|w| w.link == label).map(|w| w.wad_rel.as_str()).collect()
    };
    assert_eq!(wads_of("ux/fonts.bin"), [boot, ui]);
    assert_eq!(wads_of("ux/pictures.bin"), [ui], "nothing is mounted yet when the startup WAD is read");
    let settings = plan.stock.iter().find(|w| w.link == "ux/fonts.bin").unwrap();
    assert!(crate::formats::propbin::path_strings(&settings.data).any(|p| p == unused));
}
