use super::*;
use crate::formats::propbin::PropBin;
use crate::formats::wad::path_hash;
use crate::planning::overrides::test_support::{fake_install, noise, share_chunk, tmp_root};
use crate::planning::test_support::{entry, loaded_mod};

const GLOBAL: &str = "DATA/FINAL/Global.wad.client";
const UI: &str = "DATA/FINAL/UI.wad.client";
const UI_FR: &str = "DATA/FINAL/UI.fr_FR.wad.client";
const BOOT: &str = "DATA/FINAL/Bootstrap.windows.wad.client";
const MAP: &str = "DATA/FINAL/Maps/Shipping/Map11.wad.client";
const AHRI: &str = "DATA/FINAL/Champions/Ahri.wad.client";
const TFT: &str = "DATA/FINAL/TFTSet13.wad.client";

/// A BIN that names `paths`.
fn naming(paths: &[&str]) -> Vec<u8> {
    PropBin { dependencies: paths.iter().map(|p| p.as_bytes().to_vec()).collect(), ..Default::default() }.to_bytes()
}

fn found(root: &std::path::Path) -> Vec<String> {
    let index = GameIndex::build(root).unwrap();
    spare_slots(&index, "fr_FR").unwrap().into_iter().map(|s| s.path).collect()
}

#[test]
fn tft_paths_are_told_by_whole_words() {
    for p in [
        "assets/ux/tft/a.tex",
        "ASSETS/Loot/Companions/x.tex",
        "assets/characters/tft13_akali/a.skn",
        "data/set_tftmobile.bin",
        "maps/map22/x.tex",
    ] {
        assert!(is_tft_path(p), "{p}");
    }
    for p in [
        "assets/ux/shifted/a.tex",
        "assets/characters/ahri/swiftftail.tex",
        "assets/maps/map220/x.tex",
        "assets/companion/x.tex",
    ] {
        assert!(!is_tft_path(p), "{p}");
    }
}

/// One slot per rule; only the ones that pass every rule are listed.
#[test]
fn only_named_tft_files_no_league_file_names_are_spare() {
    let root = tmp_root("spare_rules");
    let pic = |seed: u32| noise(b"TEX\0", 3000, seed);
    let all = [
        "a/tft/free.tex",
        "a/tft/raw.bnk",
        "a/tft/by_map.tex",
        "a/tft/by_champion.tex",
        "a/tft/by_core.tex",
        "a/tft/type4.tex",
        "a/tft/shared.tex",
        "a/tft/in_map.tex",
        "a/tft/list.preload",
        "assets/shaders/tft/x.tex",
        "a/league.tex",
        "a/tft/mount.tex",
        "a/tft/boot.tex",
        "a/tft/by_double.tex",
    ];
    fake_install(
        &root,
        &[
            (BOOT, vec![("a/tft/boot.tex", 3, pic(1))]),
            (
                GLOBAL,
                vec![
                    ("a/tft/free.tex", 3, pic(2)),
                    ("a/tft/raw.bnk", 0, pic(3)),
                    ("a/tft/by_map.tex", 3, pic(4)),
                    ("a/tft/by_champion.tex", 3, pic(5)),
                    ("a/tft/by_core.tex", 3, pic(6)),
                    ("a/tft/type4.tex", 4, pic(7)),
                    ("a/tft/shared.tex", 3, pic(8)),
                    ("a/tft/twin.tex", 3, pic(9)),
                    ("a/tft/in_map.tex", 3, pic(10)),
                    ("a/tft/list.preload", 3, pic(11)),
                    ("assets/shaders/tft/x.tex", 3, pic(12)),
                    ("a/league.tex", 3, pic(13)),
                    ("a/tft/nobody_spells_this.tex", 3, pic(14)),
                    ("a/tft/2x_by_double.tex", 3, pic(15)),
                    ("a/tft/by_double.tex", 3, pic(16)),
                    // Names one TFT file beside League's: League's own.
                    ("data/mixed.bin", 3, naming(&["a/tft/by_core.tex", "a/x1.tex", "a/x2.tex", "a/x3.tex"])),
                ],
            ),
            (
                UI,
                vec![
                    ("uiautoatlas/screens/tft/shop/atlas_1.tex", 3, pic(17)),
                    ("uiautoatlas/screens/shop/atlas_1.tex", 3, pic(18)),
                ],
            ),
            (UI_FR, vec![("a/tft/mount.tex", 3, pic(19))]),
            (
                MAP,
                vec![
                    ("a/tft/in_map.tex", 3, pic(20)),
                    ("data/map.bin", 3, naming(&["a/tft/by_map.tex", "a/tft/by_double.tex"])),
                ],
            ),
            // Few paths, all TFT's, but in a champion's WAD.
            (AHRI, vec![("data/ahri.bin", 3, naming(&["A/TFT\\By_Champion.dds"]))]),
            (
                TFT,
                vec![
                    ("data/tft/all.bin", 3, naming(&all)),
                    (
                        "data/tft/ui.bin",
                        3,
                        naming(&["Screens/TFT/Shop/UIBase/Button.x", "screens/shop/uibase/button.x"]),
                    ),
                ],
            ),
        ],
    );
    share_chunk(&root, GLOBAL, "a/tft/twin.tex", "a/tft/shared.tex");
    assert_eq!(found(&root), ["a/tft/free.tex", "a/tft/raw.bnk", "uiautoatlas/screens/tft/shop/atlas_1.tex"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// A core file counts as TFT's by its own path, or when it names enough paths and nearly all are
/// TFT's; otherwise what it names is in use.
#[test]
fn files_of_tft_do_not_keep_a_slot() {
    let root = tmp_root("spare_referrers");
    let pic = |seed: u32| noise(b"TEX\0", 3000, seed);
    let many: Vec<String> = (0..20).map(|i| format!("a/tft/file{i}.tex")).collect();
    let mut mostly: Vec<&str> = many.iter().map(String::as_str).collect();
    mostly.push("a/other.tex");
    fake_install(
        &root,
        &[
            (
                GLOBAL,
                vec![
                    ("a/tft/file3.tex", 3, pic(1)),
                    ("a/tft/pet.tex", 3, pic(2)),
                    ("a/tft/few.tex", 3, pic(3)),
                    ("a/tft/own.tex", 3, pic(4)),
                    ("data/list.bin", 3, naming(&mostly)),
                    ("loadouts/companions", 3, naming(&["a/tft/pet.tex", "a/petcat/x1.tex", "a/petcat/x2.tex"])),
                    ("data/few.bin", 3, naming(&["a/tft/few.tex"])),
                    ("data/tft_shop.bin", 3, naming(&["a/tft/own.tex", "a/gold.tex"])),
                ],
            ),
            (MAP, vec![("data/map.bin", 3, naming(&["a/ground.tex"]))]),
            (TFT, vec![("data/tft/all.bin", 3, naming(&["a/tft/few.tex", "data/tft_shop.bin"]))]),
        ],
    );
    let v = found(&root);
    assert!(["a/tft/file3.tex", "a/tft/pet.tex", "a/tft/own.tex"].iter().all(|p| v.iter().any(|x| x == p)), "{v:?}");
    assert!(!v.iter().any(|x| x == "a/tft/few.tex"), "{v:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// What a mod writes or names itself is found in its files and its edits, derived names included.
#[test]
fn slots_the_mod_uses_are_found() {
    let paths = [
        "a/tft/file.tex",
        "a/tft/2x_named.tex",
        "a/tft/edited.dds",
        "a/tft/target.bin",
        "a/tft/free.tex",
        "a/tft/listed.tex",
    ];
    let slots = paths
        .iter()
        .map(|p| ContainerSlot { p: String::new(), h: format!("{:016x}", path_hash(p)), t: 3, u: 9, c: 9 })
        .collect();
    let wads = [ContainerWad::spare(GLOBAL, slots)];
    let file = |p: &str, data: Vec<u8>| entry("x.wad.client", p, false, data);
    let loaded = loaded_mod(vec![
        file("a/tft/file.tex", noise(b"TEX\0", 100, 1)),
        file("data/x.bin", naming(&["A/TFT/Named.tex"])),
        file("data/list.txt", b"\x01see a/tft/listed.tex\x01a/tft/listed.tex\0".to_vec()),
    ]);
    let module = GameDataModule {
        target: "a/tft/target.bin".into(),
        target_hash: path_hash("a/tft/target.bin"),
        edits: vec![serde_yaml::from_str("{set: [{icon: 'A/tft/edited.tex'}, 4]}").unwrap()],
    };
    let mut want: Vec<u64> = paths.iter().filter(|p| **p != "a/tft/free.tex").map(|p| path_hash(p)).collect();
    want.sort_unstable();
    assert_eq!(used_by(&loaded, &[module], &wads), want);
    assert!(used_by(&loaded, &[], &[]).is_empty());
}

#[test]
fn the_remembered_list_is_read_back_whole_or_not_at_all() {
    let slot = |h: u64, t: u8| ContainerSlot { p: String::new(), h: format!("{h:016x}"), t, u: 900 + h, c: 800 + h };
    let wads =
        vec![ContainerWad::spare(GLOBAL, vec![slot(1, 3), slot(2, 0)]), ContainerWad::spare(UI, vec![slot(3, 3)])];
    let text = KNOWN.text(&wads, "1|15.1#ab|fr_fr");
    let back = KNOWN.read(&text, "1|15.1#ab|fr_fr").unwrap();
    assert_eq!(encode(&back), encode(&wads));
    assert_eq!(
        (back[0].id.as_str(), back[0].is_spare(), back[0].usable_t0),
        ("stock:data/final/global.wad.client", true, 1)
    );
    assert!(KNOWN.read(&text, "1|15.2#ab|fr_fr").is_none());
    assert!(KNOWN.read(&text[..text.len() - 3], "1|15.1#ab|fr_fr").is_none());
    assert!(KNOWN.read(&text.replace(" 3 ", " x "), "1|15.1#ab|fr_fr").is_none());
}

/// Without a readable list of what a champion names, nothing can be called unused.
#[test]
fn an_unreadable_league_file_lists_nothing() {
    let root = tmp_root("spare_unreadable");
    let pic = noise(b"TEX\0", 3000, 1);
    fake_install(
        &root,
        &[
            (GLOBAL, vec![("a/tft/free.tex", 3, pic.clone())]),
            (MAP, vec![("data/map.bin", 3, naming(&["a/ground.tex"]))]),
            (AHRI, vec![("data/ahri.bin", 3, naming(&["a/ahri.tex"]))]),
            (TFT, vec![("data/tft/all.bin", 3, naming(&["a/tft/free.tex"]))]),
        ],
    );
    assert_eq!(found(&root), ["a/tft/free.tex"]);
    let p = root.join(AHRI);
    let mut d = std::fs::read(&p).unwrap();
    let at = 272 + 32;
    d[at..at + 4].fill(0xAA);
    std::fs::write(&p, d).unwrap();
    let index = GameIndex::build(&root).unwrap();
    assert!(spare_slots(&index, "fr_FR").is_err());
    let _ = std::fs::remove_dir_all(&root);
}
