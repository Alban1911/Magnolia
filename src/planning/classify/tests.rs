use super::*;
use crate::formats::gamedata::parse_game_data_yaml;
use crate::formats::mod_reader::ModEntry;
use crate::formats::propbin::{encode_object, fnv1a_32, BinObject, PropBin};
use crate::planning::overrides::test_support::{fake_install, tmp_root};
use crate::planning::test_support::{entry, loaded_mod};
use std::collections::HashSet;
use xxhash_rust::xxh64::xxh64;

fn prop() -> Vec<u8> {
    PropBin { version: 3, ..Default::default() }.to_bytes()
}

fn loaded(entries: Vec<ModEntry>, yaml: Option<&str>) -> LoadedMod {
    LoadedMod { game_data_yaml: yaml.map(str::to_string), ..loaded_mod(entries) }
}

fn yaml(targets: &[&str]) -> String {
    let mut s = String::from("modules:\n");
    for t in targets {
        s.push_str(&format!("  - target: {t}\n    edits: []\n"));
    }
    s
}

#[test]
fn skin_parts_one_per_champion_in_order() {
    let m = loaded(
        vec![
            entry("zed.wad.client", "data/characters/zed/skins/skin3.bin", false, prop()),
            entry("ahri.wad.client", "data/characters/ahri/skins/skin0.bin", true, prop()),
            entry("ahri.wad.client", "data/characters/ahri/skins/skin7.bin", false, prop()),
            entry("ahri.wad.client", "assets/x.tex", true, b"TEX\0....".to_vec()),
        ],
        None,
    );
    let p = classify_mod(&m, None, &[]).unwrap();
    assert_eq!(p.parts, vec![PartKind::Skin { champion: "ahri".into() }, PartKind::Skin { champion: "zed".into() }]);
    assert_eq!(p.champions(), vec!["ahri", "zed"]);
    assert_eq!(category(&m, &p, None), "skin");
    let keys: Vec<String> = p.parts.iter().map(PartKind::key).collect();
    assert_eq!(keys, vec!["skin:ahri", "skin:zed"]);
}

/// Tibbers' skin BIN belongs to Annie's part: there is no WAD of its own. Without an install the owner
/// is the mod's WAD; with one, the champion WAD that ships the character.
#[test]
fn a_sub_characters_skin_bin_is_no_part_of_its_own() {
    let m = loaded(
        vec![
            entry("annie.wad.client", "data/characters/annie/skins/skin0.bin", true, prop()),
            entry("annie.wad.client", "data/characters/annietibbers/skins/skin0.bin", true, prop()),
            entry("zed.wad.client", "data/characters/zedshadow/skins/skin1.bin", true, prop()),
        ],
        None,
    );
    let p = classify_mod(&m, None, &[]).unwrap();
    assert_eq!(p.parts, vec![PartKind::Skin { champion: "annie".into() }, PartKind::Skin { champion: "zed".into() }]);
    let tib = p.skin_bins.iter().find(|b| b.character == "annietibbers").unwrap();
    assert_eq!(tib.champion, "annie");
}

#[test]
fn plain_overrides_are_generic() {
    let m = loaded(vec![entry("ui.wad.client", "assets/ux/hud/x.tex", true, b"TEX\0....".to_vec())], None);
    let p = classify_mod(&m, None, &[]).unwrap();
    assert_eq!(p.parts, vec![PartKind::Generic]);
    assert_eq!(category(&m, &p, None), "ui");

    let font = loaded(vec![entry("bootstrap.windows.wad.client", "fonts/x.ttf", true, vec![0, 1, 0, 0, 0, 9])], None);
    let pf = classify_mod(&font, None, &[]).unwrap();
    assert_eq!(pf.parts, vec![PartKind::Generic]);
    assert_eq!(category(&font, &pf, None), "font");

    let map = loaded(vec![entry("map22.wad.client", "data/maps/x.bin", true, prop())], None);
    let pm = classify_mod(&map, None, &[]).unwrap();
    assert_eq!(pm.parts, vec![PartKind::Generic]);
    assert_eq!(category(&map, &pm, None), "map");

    let other = loaded(vec![entry("global.wad.client", "data/x.bin", true, prop())], None);
    let po = classify_mod(&other, None, &[]).unwrap();
    assert_eq!(category(&other, &po, None), "misc");
}

#[test]
fn guessed_categories() {
    let guess = |name: &str, entries: Vec<ModEntry>| {
        let mut m = loaded(entries, None);
        m.meta.name = name.into();
        category(&m, &classify_mod(&m, None, &[]).unwrap(), None)
    };
    let bank = |wad: &str, path: &str, hinted: bool| entry(wad, path, hinted, b"BKHD....".to_vec());
    let tex = |wad: &str, path: &str| entry(wad, path, true, b"TEX\0....".to_vec());
    let skin = || entry("zed.wad.client", "data/characters/zed/skins/skin0.bin", true, prop());
    assert_eq!(guess("Old Zed VFX", vec![skin()]), "vfx");
    assert_eq!(guess("Zed", vec![skin(), bank("zed.en_us.wad.client", "x", false)]), "skin");
    assert_eq!(
        guess(
            "a",
            vec![
                bank("map11.ja_jp.wad.client", "x", false),
                entry("map12.ja_jp.wad.client", "y", false, b"r3d2\x01\0\0\0".to_vec())
            ]
        ),
        "announcer"
    );
    assert_eq!(guess("a", vec![bank("zed.ja_jp.wad.client", "x", false)]), "voiceover");
    assert_eq!(
        guess("a", vec![bank("zed.wad.client", "assets/sounds/wwise2016/vo/en_us/characters/zed/x.bnk", true)]),
        "voiceover"
    );
    assert_eq!(guess("a", vec![bank("zed.wad.client", "x", false)]), "sfx");
    assert_eq!(guess("a", vec![bank("map11.wad.client", "x", false)]), "sfx");
    let loading = || tex("ui.wad.client", "assets/animatedloadscreen/a.tex");
    assert_eq!(
        guess("a", vec![loading(), entry("ui.wad.client", "clientstates/loadingscreen/ux/uibase", true, prop())]),
        "loading_screen"
    );
    assert_eq!(guess("a", vec![loading(), tex("ui.wad.client", "assets/ux/hud/x.tex")]), "ui");
    // An interface that comes with its font.
    assert_eq!(
        guess(
            "a",
            vec![tex("ui.wad.client", "assets/ux/hud/x.tex"), entry("ui.wad.client", "x.ttf", true, vec![0, 1, 0, 0])]
        ),
        "ui"
    );
    assert_eq!(guess("a", vec![]), "misc");
    for key in ["skin", "map", "ui", "font", "misc"] {
        assert_eq!(known_category(key), key);
    }
    assert_eq!(["hud", "other", "?"].map(known_category), ["ui", "misc", "misc"]);
}

#[test]
fn game_data_routes_by_target_location_not_name() {
    let modules = parse_game_data_yaml(&yaml(&["data/a.bin", "data/b.bin", "data/missing.bin"])).unwrap();
    let ha = xxh64(b"data/a.bin", 0);
    let hb = xxh64(b"data/b.bin", 0);
    // Both found targets in map-mode WADs (any map, not only Map11) -> map, whatever their names.
    let in_maps = |h: u64| -> Vec<String> {
        if h == ha {
            vec!["DATA/FINAL/Maps/Shipping/Map30.wad.client".into()]
        } else if h == hb {
            vec!["DATA/FINAL/Maps/Shipping/Map12.wad.client".into(), "DATA/FINAL/Maps/Shipping/Map11.wad.client".into()]
        } else {
            vec![]
        }
    };
    assert_eq!(route_game_data(&modules, in_maps), PartKind::MapGameData);
    // One target in a non-map WAD -> UI.
    let mixed = |h: u64| -> Vec<String> {
        if h == ha {
            vec!["DATA/FINAL/Maps/Shipping/Map11.wad.client".into()]
        } else if h == hb {
            vec!["DATA/FINAL/UI.wad.client".into()]
        } else {
            vec![]
        }
    };
    assert_eq!(route_game_data(&modules, mixed), PartKind::UiGameData);
    // A target path under data/maps/ that lives in a non-map WAD is NOT routed to the map applier.
    let named = parse_game_data_yaml(&yaml(&["data/maps/shipping/common/x.bin"])).unwrap();
    assert_eq!(route_game_data(&named, |_| vec!["DATA/FINAL/Global.wad.client".into()]), PartKind::UiGameData);
    // Nothing found -> UI (the applier reports the missing targets).
    assert_eq!(route_game_data(&modules, |_| vec![]), PartKind::UiGameData);
    // Map-like files outside Maps/Shipping are not mode maps.
    assert_eq!(route_game_data(&named, |_| vec!["DATA/FINAL/Map11.wad.client".into()]), PartKind::UiGameData);
}

#[test]
fn skin_plus_game_data_gives_both_parts_and_game_data_needs_an_index() {
    let m = loaded(
        vec![entry("kayn.wad.client", "data/characters/kayn/skins/skin0.bin", true, prop())],
        Some(&yaml(&["data/menu/hud.bin"])),
    );
    let err = classify_mod(&m, None, &[]).unwrap_err().to_string();
    assert!(err.contains("could not be indexed"), "{err}");
    let empty = loaded(vec![], Some("modules: []\n"));
    assert!(classify_mod(&empty, None, &[]).unwrap_err().to_string().contains("no target modules"));
}

#[test]
fn classify_with_a_fake_install() {
    let root = tmp_root("classify");
    fake_install(
        &root,
        &[
            ("DATA/FINAL/UI.wad.client", vec![("data/menu/hud.bin", 0, prop())]),
            ("DATA/FINAL/Maps/Shipping/Map30.wad.client", vec![("data/maps/shipping/map30/map30.bin", 0, prop())]),
            ("DATA/FINAL/Champions/Kayn.wad.client", vec![("assets/y.tex", 0, b"TEX\0....".to_vec())]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();

    let both = loaded(
        vec![entry("kayn.wad.client", "data/characters/kayn/skins/skin0.bin", true, prop())],
        Some(&yaml(&["data/menu/hud.bin"])),
    );
    let p = classify_mod(&both, Some(&gi), &[]).unwrap();
    assert_eq!(p.parts, vec![PartKind::Skin { champion: "kayn".into() }, PartKind::UiGameData]);

    let map = loaded(vec![], Some(&yaml(&["data/maps/shipping/map30/map30.bin"])));
    let pm = classify_mod(&map, Some(&gi), &[]).unwrap();
    assert_eq!(pm.parts, vec![PartKind::MapGameData]);
    assert_eq!(category(&map, &pm, Some(&gi)), "map");
    // Excluding the map WAD (e.g. a mounted container) leaves the target unfound -> UI.
    let pm2 = classify_mod(&map, Some(&gi), &["DATA/FINAL/Maps/Shipping/Map30.wad.client"]).unwrap();
    assert_eq!(pm2.parts, vec![PartKind::UiGameData]);

    // Champion WAD content without a skin bin -> generic part, "skin" category.
    let vfx = loaded(vec![entry("kayn.wad.client", "assets/x.tex", true, b"TEX\0....".to_vec())], None);
    let pv = classify_mod(&vfx, Some(&gi), &[]).unwrap();
    assert_eq!(pv.parts, vec![PartKind::Generic]);
    assert_eq!(category(&vfx, &pv, Some(&gi)), "skin");
    std::fs::remove_dir_all(&root).ok();
}

/// Archive members that are not loaded are reported once: by the split when no file-override part
/// exists, else by that part.
#[test]
fn ignored_members_are_reported_once() {
    let mut m = loaded(vec![entry("zed.wad.client", "data/characters/zed/skins/skin1.bin", true, prop())], None);
    m.ignored_files = vec!["RAW/assets/x.dds (outside META/ and WAD/)".into()];
    let parts = classify_mod(&m, None, &[]).unwrap();
    let skin_only = ModSplit {
        parts: parts.clone(),
        entries: vec![vec![0]],
        not_applied: HashSet::new(),
        custom_shaders: Vec::new(),
        missing_shaders: Vec::new(),
    };
    let w = skin_only.mod_warnings(&m);
    assert_eq!(w.len(), 1);
    assert!(w[0].contains("not mod content") && w[0].contains("RAW/assets/x.dds"), "{w:?}");
    let mut with_generic = ModSplit {
        parts,
        entries: vec![vec![0], vec![]],
        not_applied: HashSet::new(),
        custom_shaders: Vec::new(),
        missing_shaders: Vec::new(),
    };
    with_generic.parts.parts.push(PartKind::Generic);
    assert!(with_generic.mod_warnings(&m).is_empty());
    m.ignored_files.clear();
    assert!(skin_only.mod_warnings(&m).is_empty());
}

/// An `entries:` game_data module resolves each object name against the install's stock BINs via
/// `GameIndex::bins_declaring` and routes by the declaring BIN's owner WAD (map vs UI).
#[test]
fn entries_module_resolves_via_game_index_and_routes_by_owner() {
    let bin_declaring = |obj_name: &str| {
        let obj = BinObject { path_hash: fnv1a_32(obj_name), class_hash: fnv1a_32("SpellObject"), fields: Vec::new() };
        PropBin {
            version: 3,
            classes: vec![obj.class_hash],
            objects: vec![encode_object(&obj).unwrap()],
            ..Default::default()
        }
        .to_bytes()
    };
    let root = tmp_root("classify_entries");
    let champ_bin = "data/characters/kayn/kayn.bin";
    let map_bin = "data/maps/shipping/map30/map30.bin";
    fake_install(
        &root,
        &[
            ("DATA/FINAL/Champions/Kayn.wad.client", vec![(champ_bin, 3, bin_declaring("Characters/Kayn/Spells/Q"))]),
            ("DATA/FINAL/Maps/Shipping/Map30.wad.client", vec![(map_bin, 3, bin_declaring("Maps/Map30/Root"))]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();

    let champ_gd = "version: 1\nmodules:\n- entries:\n    Characters/Kayn/Spells/Q:\n      mCastTime: 0.25\n";
    let p = classify_mod(&loaded(vec![], Some(champ_gd)), Some(&gi), &[]).unwrap();
    assert_eq!(p.parts, vec![PartKind::UiGameData]);
    assert_eq!(p.modules.len(), 1);
    assert_eq!(p.modules[0].target_hash, xxh64(champ_bin.as_bytes(), 0));

    let map_gd = "version: 1\nmodules:\n- entries:\n    Maps/Map30/Root:\n      mValue: 1\n";
    let pm = classify_mod(&loaded(vec![], Some(map_gd)), Some(&gi), &[]).unwrap();
    assert_eq!(pm.parts, vec![PartKind::MapGameData]);
    assert_eq!(pm.modules[0].target_hash, xxh64(map_bin.as_bytes(), 0));

    // Excluded WADs are not searched by `bins_declaring`.
    let err = classify_mod(&loaded(vec![], Some(map_gd)), Some(&gi), &["DATA/FINAL/Maps/Shipping/Map30.wad.client"])
        .unwrap_err()
        .to_string();
    assert!(err.contains("declared by no installed BIN"), "{err}");

    // For the library only the name of the entry counts: nothing looks for it (this one does not exist).
    let show = |entry: &str| {
        let gd = format!("modules:\n- entries:\n    {entry}: {{mValue: 1}}\n");
        let m = loaded(vec![], Some(&gd));
        (parts_to_show(&m, Some(&gi)).parts, parts_to_show(&m, None).parts)
    };
    assert_eq!(show("Characters/Kayn/Spells/Gone"), (vec![PartKind::UiGameData], vec![]));
    assert_eq!(show("Maps/Shipping/Map30/Gone").0, vec![PartKind::MapGameData]);
    assert_eq!(show("Something/Else").0, vec![PartKind::Generic]);
    std::fs::remove_dir_all(&root).ok();
}
