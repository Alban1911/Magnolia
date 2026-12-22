//! The live checks on small fake installs.

use super::mounts::mounted_before;
use super::store::prune_validity;
use super::*;
use crate::catalog::{Catalog, ContainerSlot, ContainerWad};
use crate::formats::wad::{self, Toc};
use crate::game::index::GameIndex;
use crate::packing::pack::SlotUse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The header and TOC of a WAD with `entries` (path hash, type, size, checksum); `declared`: the entry
/// count its header gives, when not the real one.
fn wad_bytes(entries: &[(u64, u8, u32, u64)], declared: Option<u32>) -> Vec<u8> {
    let mut out = vec![0u8; wad::V3_HEADER_LEN];
    out[0..4].copy_from_slice(&[b'R', b'W', 3, 4]);
    out[268..272].copy_from_slice(&declared.unwrap_or(entries.len() as u32).to_le_bytes());
    for (h, typ, usz, ck) in entries {
        let mut e = [0u8; 32];
        e[0..8].copy_from_slice(&h.to_le_bytes());
        e[12..16].copy_from_slice(&1u32.to_le_bytes());
        e[16..20].copy_from_slice(&usz.to_le_bytes());
        e[20] = *typ;
        e[24..32].copy_from_slice(&ck.to_le_bytes());
        out.extend_from_slice(&e);
    }
    out
}

fn mk_wad(p: &Path, entries: &[(u64, u8, u32, u64)]) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, wad_bytes(entries, None)).unwrap();
}

fn toc(entries: &[(u64, u8, u32, u64)]) -> Toc {
    Toc::from_entries(
        (3, 4),
        entries
            .iter()
            .map(|&(h, typ, usz, ck)| wad::TocEntry {
                path_hash: h,
                off: 0,
                csz: 1,
                usz,
                typ,
                subchunk_count: 0,
                duplicate: false,
                first_subchunk: 0,
                checksum: ck,
            })
            .collect(),
    )
}

#[test]
fn mounts_positions_and_rules() {
    let root = std::env::temp_dir().join(format!("magnolia_live_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let f = root.join("DATA/FINAL");
    mk_wad(&f.join("Global.wad.client"), &[(1, 4, 10, 100), (2, 3, 10, 200)]);
    mk_wad(&f.join("UI.wad.client"), &[(3, 3, 10, 300)]);
    mk_wad(&f.join("Audio.wad.client"), &[]);
    mk_wad(&f.join("UI.fr_FR.wad.client"), &[(9, 3, 10, 900)]);
    mk_wad(&f.join("UI.en_US.wad.client"), &[(5, 3, 10, 1)]);
    mk_wad(&f.join("Maps/Shipping/Common.fr_FR.wad.client"), &[]);
    mk_wad(&f.join("Maps/Shipping/Map11.wad.client"), &[(4, 4, 10, 400)]);
    mk_wad(&f.join("Champions/Ahri.wad.client"), &[(6, 3, 10, 600)]);
    mk_wad(&f.join("TFTSet9.wad.client"), &[(7, 3, 10, 700)]);
    mk_wad(&f.join("Maps/Shipping/Map22.fr_FR.wad.client"), &[(8, 3, 10, 800)]);
    mk_wad(&f.join("Maps/Shipping/Map12.wad.client"), &[(10, 3, 10, 1000)]);
    mk_wad(&f.join("Maps/Shipping/Map453.fr_FR.wad.client"), &[(12, 3, 10, 1200)]);
    mk_wad(&f.join("ChampionSplashes.wad.client"), &[(11, 3, 10, 1100)]);
    mk_wad(&f.join("Online.wad.client"), &[]);
    let gi = GameIndex::build(&root).unwrap();

    let ms = replaceable_mounts(&gi, "fr_FR");
    let rels: Vec<&str> = ms.iter().map(|m| m.rel.as_str()).collect();
    assert_eq!(
        rels,
        vec![
            "DATA/FINAL/Audio.wad.client",
            "DATA/FINAL/Maps/Shipping/Common.fr_FR.wad.client",
            "DATA/FINAL/UI.fr_FR.wad.client"
        ]
    );
    assert!(ms[0].warning.is_none() && ms[1].warning.is_none());
    assert!(ms[2].warning.as_deref().unwrap().contains("1 stock file(s)"));
    assert_eq!(mount_position(&gi, "DATA/FINAL/UI.wad.client", "fr_FR"), MountPos::At(4));
    assert_eq!(mount_position(&gi, "DATA/FINAL/Maps/Shipping/Map11.wad.client", "fr_FR"), MountPos::At(13));
    assert_eq!(mount_position(&gi, "DATA/FINAL/Champions/Ahri.wad.client", "fr_FR"), MountPos::At(15));
    assert_eq!(mount_position(&gi, "DATA/FINAL/TFTSet9.wad.client", "fr_FR"), MountPos::Unknown);

    // Modes: core WADs in every mode, map WADs in theirs, champions everywhere, TFT WADs (map and
    // sets) and other locales in none; a WAD of unknown mode in every one.
    let universe = vec![GameMode::SummonersRift, GameMode::Aram, GameMode::Arena, GameMode::OtherMap(453)];
    assert_eq!(mode_universe(&gi), universe, "Arena is a mode of every install, even without its map WAD");
    let all = [GameMode::SummonersRift, GameMode::Aram, GameMode::Arena];
    assert_eq!(modes_of(&gi, "DATA/FINAL/UI.wad.client", "fr_FR", &all), all.to_vec());
    assert_eq!(modes_of(&gi, "DATA/FINAL/Maps/Shipping/Map12.wad.client", "fr_FR", &all), vec![GameMode::Aram]);
    assert!(modes_of(&gi, "DATA/FINAL/Maps/Shipping/Map22.fr_FR.wad.client", "fr_FR", &all).is_empty());
    assert!(modes_of(&gi, "DATA/FINAL/TFTSet9.wad.client", "fr_FR", &all).is_empty());
    assert_eq!(modes_of(&gi, "DATA/FINAL/Champions/Ahri.wad.client", "fr_FR", &all).len(), 3);
    // A WAD whose mode cannot be told from its name: every mode (conservative).
    assert_eq!(modes_of(&gi, "DATA/FINAL/ChampionSplashes.wad.client", "fr_FR", &all), all.to_vec());
    assert!(modes_of(&gi, "DATA/FINAL/UI.en_US.wad.client", "fr_FR", &all).is_empty());
    let sr = comounted_wads(&gi, &[GameMode::SummonersRift], "fr_FR");
    assert!(
        sr.iter().any(|w| w.ends_with("Map11.wad.client"))
            && !sr.iter().any(|w| w.contains("Map12") || w.contains("TFT"))
    );
    assert_eq!(mounted_before(&gi, "DATA/FINAL/Global.wad.client", "fr_FR", 5), Some(true));
    assert_eq!(mounted_before(&gi, "DATA/FINAL/TFTSet9.wad.client", "fr_FR", 5), None);

    let empty = Catalog {
        schema_version: 1,
        key_min_patch: String::new(),
        verified_against_patch: String::new(),
        wads: Vec::new(),
        ..Default::default()
    };
    let env = LiveEnv::new(&gi, "fr_FR", &empty, &[]);
    assert_eq!(env.enabled, universe);
    let audio = "DATA/FINAL/Audio.wad.client";
    // Consistent copies of live entries, type 3: valid.
    assert!(env.check_toc(&toc(&[(2, 3, 10, 200), (3, 3, 10, 300), (99, 3, 5, 5)]), audio).is_valid());
    // Another checksum than Global: invalid.
    let v = env.check_toc(&toc(&[(2, 3, 10, 201)]), audio);
    assert!(v.errors()[0].contains("Global.wad.client") && v.errors()[0].contains("Inconsistent"), "{v:?}");
    // Champion conflicts are errors, never warnings.
    let v = env.check_toc(&toc(&[(6, 3, 11, 600)]), audio);
    assert!(v.errors()[0].contains("ahri (1)"), "{v:?}");
    // Type 4 shared with an earlier WAD (Global #2): invalid at Audio; with a later one (Map11 #13): fine.
    let v = env.check_toc(&toc(&[(1, 4, 10, 100)]), audio);
    assert!(v.errors().iter().any(|e| e.contains("type-4") && e.contains("Global")), "{v:?}");
    assert!(env.check_toc(&toc(&[(4, 4, 10, 400)]), audio).is_valid());
    // TFT WADs are mounted in no mode: nothing about them breaks or is reported.
    let v = env.check_toc(&toc(&[(7, 4, 10, 701), (8, 3, 10, 801)]), audio);
    assert!(v.is_valid() && v.findings.is_empty(), "{v:?}");
    // An ARAM conflict breaks an enabled mode; with ARAM unticked it is only reported for ARAM.
    assert!(!env.check_toc(&toc(&[(10, 3, 10, 1)]), audio).is_valid());
    let no_aram = LiveEnv::new(&gi, "fr_FR", &empty, &[]).with_modes(vec![
        GameMode::SummonersRift,
        GameMode::Arena,
        GameMode::OtherMap(453),
    ]);
    let v = no_aram.check_toc(&toc(&[(10, 3, 10, 1)]), audio);
    assert!(v.is_valid(), "{v:?}");
    assert_eq!(v.disabled_only().keys().copied().collect::<Vec<_>>(), vec![GameMode::Aram]);
    // A WAD of unknown mode is compared like a mounted one; an unknown map family is a League mode.
    assert!(!env.check_toc(&toc(&[(11, 3, 10, 1)]), audio).is_valid());
    assert!(!env.check_toc(&toc(&[(12, 3, 10, 1)]), audio).is_valid());
    // Other locales are never co-mounted; the replaced mount itself is not compared.
    assert!(env.check_toc(&toc(&[(5, 3, 10, 2)]), audio).is_valid());
    assert!(env.check_toc(&toc(&[(9, 3, 10, 1)]), "DATA/FINAL/UI.fr_FR.wad.client").is_valid());
    assert!(!env.check_toc(&toc(&[(9, 3, 10, 1)]), audio).is_valid());
    // Not a replaceable mount.
    assert!(!env.check_toc(&toc(&[]), "DATA/FINAL/Online.wad.client").is_valid());
    assert!(!env.check_toc(&toc(&[]), "DATA/FINAL/Champions/Ahri.wad.client").is_valid());

    // Slots: free only when no installed WAD holds the path and it is not engine-probed.
    let slot = |p: &str, h: u64| ContainerSlot { p: p.into(), h: format!("{h:016x}"), t: 3, u: 10, c: 10 };
    assert_eq!(env.slot_use(&slot("x", 99), audio), SlotUse::Free);
    assert!(matches!(env.slot_use(&slot("x", 6), audio), SlotUse::Forbidden(_)));
    assert_eq!(env.slot_use(&slot("x", 5), audio), SlotUse::Free, "other locales are never mounted");
    // A slot only TFT WADs hold is usable, with no warning.
    assert_eq!(env.slot_use(&slot("x", 8), audio), SlotUse::Free);
    assert!(env.mode_warning("test", &[], &[(8, audio)]).is_none());
    // A slot only ARAM's map holds: forbidden while ARAM is played; usable and reported when not.
    assert!(matches!(env.slot_use(&slot("x", 10), audio), SlotUse::Forbidden(_)));
    assert_eq!(no_aram.slot_use(&slot("x", 10), audio), SlotUse::Free);
    let w = no_aram.mode_warning("test", &[], &[(10, audio)]).unwrap();
    assert!(w.contains("ARAM") && w.contains("turn the patcher off before playing ARAM"), "{w}");
    assert!(env.mode_warning("test", &[], &[(99, audio)]).is_none());
    let h = wad::path_hash("levels/map11/aipath.aimesh_ngrid");
    assert!(matches!(env.slot_use(&slot("levels/map11/aipath.aimesh_ngrid", h), audio), SlotUse::Forbidden(_)));

    // Pairs: inconsistent shared path, and a type-4 entry in the later-mounted container.
    let a = toc(&[(50, 3, 10, 1), (51, 3, 10, 1)]);
    let b = toc(&[(50, 3, 10, 2), (51, 4, 10, 1)]);
    let e = env.pair_errors(&a, audio, &b, "DATA/FINAL/UI.fr_FR.wad.client");
    assert_eq!(e.len(), 2, "{e:?}");
    std::fs::remove_dir_all(&root).ok();
}

/// Cached findings that can never match again are pruned from validity.json.
#[test]
fn validity_cache_prunes_dead_keys() {
    let k = |r: &str, dir: &str, fp: &str| format!("{r}|{dir}|{fp}|fr_FR|c|m|sig|[]");
    let mut map: BTreeMap<String, Vec<Finding>> = BTreeMap::new();
    for key in [
        k("v1", "c:/game", "16.23#a"),
        k(RULES_VERSION, "c:/game", "16.23#a"),
        k(RULES_VERSION, "c:/game", "16.24#b"),
        k(RULES_VERSION, "d:/other", "16.23#a"),
        "garbage".to_string(),
    ] {
        map.insert(key, Vec::new());
    }
    let current = k(RULES_VERSION, "c:/game", "16.24#b");
    prune_validity(&mut map, &current);
    let left: Vec<&String> = map.keys().collect();
    assert_eq!(left, vec![&k(RULES_VERSION, "c:/game", "16.24#b"), &k(RULES_VERSION, "d:/other", "16.23#a")]);
}

/// A fr_FR install: the 12 fixed WADs, Summoner's Rift and one champion (base + locale).
fn fr_install(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("magnolia_live_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let f = root.join("DATA/FINAL");
    mk_wad(&f.join("Bootstrap.windows.wad.client"), &[]);
    mk_wad(&f.join("Global.wad.client"), &[(1, 4, 10, 100)]);
    mk_wad(&f.join("Scripts.wad.client"), &[]);
    mk_wad(&f.join("UI.wad.client"), &[(3, 3, 10, 300)]);
    mk_wad(&f.join("Audio.wad.client"), &[]);
    mk_wad(&f.join("Shaders/Shaders.wad.client"), &[]);
    mk_wad(&f.join("ShaderCache.dx11.wad.client"), &[]);
    mk_wad(&f.join("DATA.wad.client"), &[]);
    mk_wad(&f.join("Localized/Global.fr_FR.wad.client"), &[(22, 3, 10, 2200)]);
    mk_wad(&f.join("UI.fr_FR.wad.client"), &[(9, 3, 10, 900)]);
    mk_wad(&f.join("Maps/Shipping/Common.wad.client"), &[]);
    mk_wad(&f.join("Maps/Shipping/Common.fr_FR.wad.client"), &[]);
    mk_wad(&f.join("Maps/Shipping/Map11.wad.client"), &[(4, 3, 10, 400)]);
    mk_wad(&f.join("Maps/Shipping/Map11.fr_FR.wad.client"), &[(21, 3, 10, 2100)]);
    mk_wad(&f.join("Champions/Ahri.wad.client"), &[(6, 3, 10, 600)]);
    mk_wad(&f.join("Champions/Ahri.fr_FR.wad.client"), &[(7, 3, 10, 700)]);
    root
}

fn no_catalog() -> Catalog {
    Catalog { schema_version: 1, ..Default::default() }
}

const AUDIO: &str = "DATA/FINAL/Audio.wad.client";
const UIFR: &str = "DATA/FINAL/UI.fr_FR.wad.client";

/// A live WAD whose TOC cannot be read is never treated as consistent or slot-free.
#[test]
fn unreadable_live_wad_refuses() {
    let root = fr_install("unreadable");
    // Ahri.fr_FR declares 2 entries but holds 1: its TOC cannot be read.
    std::fs::write(root.join("DATA/FINAL/Champions/Ahri.fr_FR.wad.client"), wad_bytes(&[(7, 3, 10, 700)], Some(2)))
        .unwrap();
    let gi = GameIndex::build(&root).unwrap();
    assert_eq!(gi.unreadable_wads().len(), 1);
    let env = LiveEnv::new(&gi, "fr_FR", &no_catalog(), &[]);
    let v = env.check_toc(&toc(&[(99, 3, 10, 1)]), AUDIO);
    assert!(!v.is_valid() && v.errors()[0].contains("cannot be read"), "{v:?}");
    let cpath = root.join("c.wad.client");
    std::fs::write(&cpath, wad_bytes(&[(7, 3, 10, 999)], None)).unwrap();
    let err = env.recheck_file("test", &cpath, AUDIO, &[]).unwrap_err().to_string();
    assert!(err.contains("Ahri.fr_FR") && err.contains("cannot be read"), "{err}");
    let slot = ContainerSlot { p: String::new(), h: format!("{:016x}", 7u64), t: 3, u: 10, c: 10 };
    assert!(matches!(env.slot_use(&slot, AUDIO), SlotUse::Forbidden(w) if w.contains("cannot be read")));
    let _ = std::fs::remove_dir_all(&root);
}

/// A locale setting the install does not have is corrected to the installed one.
#[test]
fn uninstalled_locale_is_corrected() {
    let root = fr_install("locale");
    let gi = GameIndex::build(&root).unwrap();
    assert_eq!(client_locale(&gi, "en_US"), "fr_FR");
    assert_eq!(client_locale(&gi, "FR_fr"), "fr_FR");
    let env = LiveEnv::new(&gi, "en_US", &no_catalog(), &[]);
    assert_eq!(env.locale, "fr_FR");
    // Every *.fr_FR WAD is checked: the champion's, Global.fr_FR, Map11.fr_FR.
    for h in [7u64, 22, 21] {
        assert!(!env.check_toc(&toc(&[(h, 3, 10, 1)]), AUDIO).is_valid(), "{h}");
    }
    let mounts: Vec<String> = env.free_mounts().into_iter().map(|m| m.rel).collect();
    assert!(mounts.iter().any(|m| m == UIFR), "{mounts:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A WAD whose mode cannot be told from its name is checked like a mounted one.
#[test]
fn unknown_wad_is_treated_as_comounted() {
    let root = fr_install("unknown");
    mk_wad(&root.join("DATA/FINAL/NewCore.wad.client"), &[(30, 3, 10, 3000)]);
    mk_wad(&root.join("DATA/FINAL/TFTSet99.wad.client"), &[(31, 3, 10, 3100)]);
    let gi = GameIndex::build(&root).unwrap();
    let env = LiveEnv::new(&gi, "fr_FR", &no_catalog(), &[]);
    assert!(!env.check_toc(&toc(&[(30, 3, 10, 1)]), AUDIO).is_valid());
    let slot = |h: u64| ContainerSlot { p: String::new(), h: format!("{h:016x}"), t: 3, u: 10, c: 10 };
    assert!(matches!(env.slot_use(&slot(30), AUDIO), SlotUse::Forbidden(_)));
    // A TFT set is mounted in no mode: no conflict, its slots are free.
    assert!(env.check_toc(&toc(&[(31, 3, 10, 1)]), AUDIO).is_valid());
    assert_eq!(env.slot_use(&slot(31), AUDIO), SlotUse::Free);
    let _ = std::fs::remove_dir_all(&root);
}

/// `slot_use` answers from a per-mount table of WADs: the verdict and the WAD it names must be
/// the ones the owner lookup gives, for every mount, and follow the enabled modes.
#[test]
fn slot_table_gives_the_owner_verdicts() {
    let root = fr_install("slot_table");
    // One path held by several WADs, one by a mode-specific WAD, one by a mount itself.
    mk_wad(&root.join("DATA/FINAL/Maps/Shipping/Map11.wad.client"), &[(4, 3, 10, 400), (40, 3, 10, 1), (41, 3, 10, 1)]);
    mk_wad(&root.join("DATA/FINAL/Maps/Shipping/Map12.wad.client"), &[(12, 3, 10, 1), (40, 3, 10, 1)]);
    mk_wad(&root.join("DATA/FINAL/Audio.wad.client"), &[(8, 3, 10, 800), (41, 3, 10, 1)]);
    let gi = GameIndex::build(&root).unwrap();
    let slot = |h: u64| ContainerSlot { p: String::new(), h: format!("{h:016x}"), t: 3, u: 10, c: 10 };
    let mut free = 0;
    let mut forbidden = 0;
    let mut check = |env: &LiveEnv| {
        for mount in [AUDIO, UIFR, "data/final/maps/shipping/common.fr_fr.wad.client"] {
            for h in 0..64u64 {
                let expected = env
                    .slot_owner_modes(h, mount)
                    .into_iter()
                    .find(|(_, ms)| ms.iter().any(|m| env.enabled.contains(m)))
                    .map_or(SlotUse::Free, |(o, _)| SlotUse::Forbidden(o));
                assert_eq!(env.slot_use(&slot(h), mount), expected, "slot {h} at {mount}, modes {:?}", env.enabled);
                if expected == SlotUse::Free {
                    free += 1
                } else {
                    forbidden += 1
                }
            }
        }
    };
    let env = LiveEnv::new(&gi, "fr_FR", &no_catalog(), &[]);
    check(&env);
    // The same environment asked again for other modes must not answer from the old table.
    let env = env.with_modes(vec![GameMode::Aram]);
    check(&env);
    assert_eq!(env.slot_use(&slot(4), AUDIO), SlotUse::Free, "Map11 is not mounted in ARAM");
    let env = env.with_modes(vec![GameMode::SummonersRift]);
    check(&env);
    assert_eq!(env.slot_use(&slot(12), AUDIO), SlotUse::Free, "Map12 is not mounted in Summoner's Rift");
    // Nor when a WAD stops counting as stock (its content is another mod's).
    assert_eq!(env.slot_use(&slot(6), AUDIO), SlotUse::Forbidden("DATA/FINAL/Champions/Ahri.wad.client".into()));
    let env = env.with_not_stock("DATA/FINAL/Champions/Ahri.wad.client");
    check(&env);
    assert_eq!(env.slot_use(&slot(6), AUDIO), SlotUse::Free);
    assert!(free > 0 && forbidden > 0);
    let _ = std::fs::remove_dir_all(&root);
}

/// A catalog container another tool mounted (detected on disk, in no Magnolia
/// state) is co-mounted with ours in every mode: it is checked as a pair, like another mod's,
/// not only left out of the stock comparison. A path it holds with another checksum is
/// Inconsistent; one with the same entry is fine; its slots are not free for ours.
#[test]
fn container_mounted_by_another_tool_is_pair_checked() {
    let root = fr_install("other_tool");
    mk_wad(&root.join(UIFR), &[(80, 3, 10, 8000), (81, 3, 10, 8100)]);
    let gi = GameIndex::build(&root).unwrap();
    let size = std::fs::metadata(root.join(UIFR)).unwrap().len();
    let mut cat = no_catalog();
    cat.wads.push(ContainerWad {
        id: "1.1:Other.wad.client".into(),
        patch: "1.1".into(),
        wad_path: "Other.wad.client".into(),
        size_bytes: size,
        slots: vec![ContainerSlot { p: String::new(), h: format!("{:016x}", 80u64), t: 3, u: 10, c: 1 }],
        ..Default::default()
    });
    let env = LiveEnv::new(&gi, "fr_FR", &cat, &[]);
    assert!(env.not_stock.contains(&UIFR.to_ascii_lowercase()), "{:?}", env.not_stock);
    assert!(env.co_mounted.iter().any(|c| c.rel == UIFR));
    let v = env.check_toc(&toc(&[(80, 3, 10, 1)]), AUDIO);
    assert!(!v.is_valid(), "{v:?}");
    assert!(v.errors().iter().any(|e| e.contains("UI.fr_FR")), "{:?}", v.errors());
    assert!(env.check_toc(&toc(&[(80, 3, 10, 8000)]), AUDIO).is_valid());
    let slot = ContainerSlot { p: String::new(), h: format!("{:016x}", 81u64), t: 3, u: 10, c: 1 };
    match env.slot_use(&slot, AUDIO) {
        SlotUse::Forbidden(why) => assert!(why.contains("another tool's container"), "{why}"),
        other => panic!("{other:?}"),
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A container X (catalog id `id`) written at `mount` of `root`: its original file is
/// registered in the store; the mounted copy has the stored bytes of `written` changed (TOC
/// unchanged, as a real slot write keeps the entry's checksum). Returns the catalog entry.
fn mounted_container(root: &Path, id: &str, mount: &str, paths: &[&str], written: &[&str]) -> ContainerWad {
    use crate::planning::overrides::test_support::{fake_install, noise};
    let orig_root = root.join(format!("orig_{id}"));
    let entries: Vec<(&str, u8, Vec<u8>)> =
        paths.iter().enumerate().map(|(i, p)| (*p, 0u8, noise(b"PROP", 64, i as u32 + 3))).collect();
    fake_install(&orig_root, &[("x.wad.client", entries)]);
    let orig = orig_root.join("x.wad.client");
    let mut bytes = std::fs::read(&orig).unwrap();
    let t = wad::read_toc(&orig).unwrap();
    for p in written {
        let e = t.get(wad::path_hash(p)).unwrap();
        bytes[e.off as usize] ^= 0xFF;
    }
    std::fs::write(root.join(mount), &bytes).unwrap();
    ContainerStore::global().insert_file(id, &orig);
    ContainerWad {
        id: id.into(),
        patch: "1.0".into(),
        wad_path: "X.wad.client".into(),
        size_bytes: bytes.len() as u64,
        slots: paths
            .iter()
            .map(|p| ContainerSlot { p: p.to_string(), h: format!("{:016x}", wad::path_hash(p)), t: 0, u: 64, c: 64 })
            .collect(),
        ..Default::default()
    }
}

/// A later-mounted container must not hold a path whose file another mod wrote into an
/// earlier-mounted container (it would serve its original bytes in their place).
#[test]
fn later_container_cannot_hide_an_earlier_written_slot() {
    let root = fr_install("hide");
    let x = mounted_container(&root, "hide_x", AUDIO, &["assets/s.bin", "assets/t.bin"], &["assets/s.bin"]);
    let cat = Catalog { schema_version: 1, wads: vec![x], ..Default::default() };
    let gi = GameIndex::build(&root).unwrap();
    let env = LiveEnv::new(&gi, "fr_FR", &cat, &[AUDIO.to_string()]);
    let xt = gi.toc(AUDIO).unwrap();
    let (s, t) = (*xt.get(wad::path_hash("assets/s.bin")).unwrap(), *xt.get(wad::path_hash("assets/t.bin")).unwrap());
    // Y at UI.fr_FR (#10, after Audio #5) holds S with the same (checksum, size): consistent,
    // but it would serve S's original bytes over the mod's file.
    let y = Toc::from_entries((3, 4), vec![s, wad::TocEntry { path_hash: 50, ..s }]);
    let v = env.check_toc(&y, UIFR);
    assert!(!v.is_valid() && v.errors()[0].contains("wrote"), "{v:?}");
    let ypath = root.join("y.wad.client");
    std::fs::write(&ypath, wad_bytes(&[(s.path_hash, s.typ, s.usz, s.checksum), (50, 3, 10, 5000)], None)).unwrap();
    assert!(env.recheck_file("Y", &ypath, UIFR, &[]).is_err());
    // Sharing only an unwritten path is fine.
    assert!(env.check_toc(&Toc::from_entries((3, 4), vec![t]), UIFR).is_valid());
    // A co-mounted container that is no catalog container: whether a path was written cannot
    // be told, so a later container sharing any path with it is refused.
    let unknown = LiveEnv::new(&gi, "fr_FR", &no_catalog(), &[AUDIO.to_string()]);
    let v = unknown.check_toc(&Toc::from_entries((3, 4), vec![t]), UIFR);
    assert!(!v.is_valid() && v.errors()[0].contains("may hold files"), "{v:?}");
    let _ = std::fs::remove_dir_all(&root);

    // X at UI.fr_FR (#10): Y at Audio (#5) mounts earlier, X serves S: fine.
    let root = fr_install("hide2");
    let x = mounted_container(&root, "hide_x2", UIFR, &["assets/s.bin", "assets/t.bin"], &["assets/s.bin"]);
    let cat = Catalog { schema_version: 1, wads: vec![x], ..Default::default() };
    let gi = GameIndex::build(&root).unwrap();
    let env = LiveEnv::new(&gi, "fr_FR", &cat, &[UIFR.to_string()]);
    let s = *gi.toc(UIFR).unwrap().get(wad::path_hash("assets/s.bin")).unwrap();
    assert!(env.check_toc(&Toc::from_entries((3, 4), vec![s]), AUDIO).is_valid());
    let env = LiveEnv::new(&gi, "fr_FR", &no_catalog(), &[UIFR.to_string()]);
    assert!(env.check_toc(&Toc::from_entries((3, 4), vec![s]), AUDIO).is_valid(), "earlier: never a conflict");
    let _ = std::fs::remove_dir_all(&root);
}

static PLAN_MOUNTS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Dry runs: a container an earlier part planned at a mount is checked like a mounted one.
#[test]
fn planned_mounts_are_read_from_the_built_file() {
    let _lock = PLAN_MOUNTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = fr_install("planned");
    let x = mounted_container(&root, "planned_x", "built.wad.client", &["assets/s.bin"], &["assets/s.bin"]);
    let cat = Catalog { schema_version: 1, wads: vec![x], ..Default::default() };
    let gi = GameIndex::build(&root).unwrap();
    let slot =
        ContainerSlot { p: String::new(), h: format!("{:016x}", wad::path_hash("assets/s.bin")), t: 0, u: 64, c: 64 };
    let env = LiveEnv::new(&gi, "fr_FR", &cat, &[AUDIO.to_string()]);
    assert_eq!(env.slot_use(&slot, UIFR), SlotUse::Free, "the stock Audio WAD is empty");
    let _g = plan_mounts(vec![(gi.abs(AUDIO), root.join("built.wad.client"))]);
    let env = LiveEnv::new(&gi, "fr_FR", &cat, &[AUDIO.to_string()]);
    assert!(matches!(env.slot_use(&slot, UIFR), SlotUse::Forbidden(_)));
    let s = *wad::read_toc(&root.join("built.wad.client")).unwrap().get(wad::path_hash("assets/s.bin")).unwrap();
    assert!(!env.check_toc(&Toc::from_entries((3, 4), vec![s]), UIFR).is_valid());
    drop(_g);
    let _ = std::fs::remove_dir_all(&root);
}

/// Removing a mod restores the stock WAD it held; a container that stays mounted was checked
/// without that WAD (it was not stock then) and must be checked again.
#[test]
fn remaining_container_is_rechecked_after_a_restore() {
    let _lock = PLAN_MOUNTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    use crate::planning::overrides::test_support::noise;
    let root = fr_install("recheck");
    // Stock UI.fr_FR holds W (restored after the other mod's removal); X at Audio wrote W.
    let x = mounted_container(&root, "recheck_x", AUDIO, &["assets/w.bin", "assets/z.bin"], &["assets/w.bin"]);
    crate::planning::overrides::test_support::fake_install(
        &root.join("ui"),
        &[("u.wad.client", vec![("assets/w.bin", 0u8, noise(b"PROP", 64, 3))])],
    );
    std::fs::copy(root.join("ui/u.wad.client"), root.join(UIFR)).unwrap();
    let cat = Catalog { schema_version: 1, wads: vec![x], ..Default::default() };
    let gi = GameIndex::build(&root).unwrap();
    let w =
        ContainerSlot { p: String::new(), h: format!("{:016x}", wad::path_hash("assets/w.bin")), t: 0, u: 64, c: 64 };
    // While UI.fr_FR held the other mod's container (without W), W was a free slot at Audio.
    std::fs::write(root.join("other.wad.client"), wad_bytes(&[(77, 3, 10, 7700)], None)).unwrap();
    let held = plan_mounts(vec![(gi.abs(UIFR), root.join("other.wad.client"))]);
    let then = LiveEnv::new(&gi, "fr_FR", &cat, &[UIFR.to_string()]);
    assert_eq!(then.slot_use(&w, AUDIO), SlotUse::Free);
    drop(held);
    // Now UI.fr_FR is stock (mounted later) and shadows the mod's file in W.
    let errs = recheck_mounted(&gi, "fr_FR", &cat, &[AUDIO.to_string()]);
    assert!(errs.len() == 1 && errs[0].contains("UI.fr_FR"), "{errs:?}");
    // Nothing written there: still fine.
    let _ = std::fs::remove_dir_all(&root);
    let root = fr_install("recheck2");
    let x = mounted_container(&root, "recheck_x2", AUDIO, &["assets/w.bin"], &[]);
    crate::planning::overrides::test_support::fake_install(
        &root.join("ui"),
        &[("u.wad.client", vec![("assets/w.bin", 0u8, noise(b"PROP", 64, 3))])],
    );
    std::fs::copy(root.join("ui/u.wad.client"), root.join(UIFR)).unwrap();
    let cat = Catalog { schema_version: 1, wads: vec![x], ..Default::default() };
    let gi = GameIndex::build(&root).unwrap();
    assert!(recheck_mounted(&gi, "fr_FR", &cat, &[AUDIO.to_string()]).is_empty());
    let _ = std::fs::remove_dir_all(&root);
}
