//! Tests of the skin part on a made-up install.

use super::SkinPart;
use crate::apply::state::{PartPlanner, PlannedPart};
use crate::apply::test_support::{entry, mod_of, zstd_wad};
use crate::catalog::{Catalog, ContainerSlot, ContainerWad};
use crate::files::norm_path;
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::formats::propbin::{fnv1a_32, is_prop_like, object_hash, PropBin, KIND_STRING, KIND_U64};
use crate::formats::textures::tests::tiny_tex;
use crate::formats::wad;
use crate::game::index::GameIndex;
use crate::game::livecheck::{test_support::register_catalog, ContainerStore};
use crate::packing::pathsynth::has_short_link;
use crate::packing::stub::needs_short_link;
use crate::planning::asset::{detect_skin_bins_with, skin_claim, tests::skin_bin, BinRefsInfo};
use crate::planning::classify::{classify_mod, split_mod, ClaimEnv, PartKind};
use crate::planning::overrides::test_support::noise;
use crate::planning::skin::{SkinPlan, StockWrite, WriteKind};
use crate::planning::stack_solver::env::StackEnv;
use crate::planning::stack_solver::pool::is_size_refusal;
use crate::planning::stack_solver::test_support::view_of;
use crate::planning::stack_solver::view::{PoolCont, PoolSlots, PoolView};
use anyhow::Result;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const CHAMP_WAD: &str = "DATA/FINAL/Champions/Testchamp.wad.client";
const LOC_WAD: &str = "DATA/FINAL/Champions/Testchamp.fr_FR.wad.client";
const AUDIO_WAD: &str = "DATA/FINAL/Audio.wad.client";
const SKIN0: &str = "data/characters/testchamp/skins/skin0.bin";
const ROOT_BIN: &str = "data/characters/testchamp/testchamp.bin";
const BODY: &str = "assets/characters/testchamp/skins/base/body.tex";
const SMALL: &str = "assets/characters/testchamp/skins/base/small.tex";
const NEWFILE: &str = "assets/characters/testchamp/skins/base/new_glow.dds";
const VO: &str = "assets/sounds/wwise2016/vo/en_us/characters/testchamp/skins/base/testchamp_base_vo_events.bnk";

/// PROP with `deps`, one object holding a STRING field per path in `strings`, and one object
/// with ~3 KB of incompressible text (real BINs are kilobytes: a stub must be alignable).
fn prop(deps: &[&str], strings: &[&str]) -> Vec<u8> {
    let mut pb = PropBin { dependencies: deps.iter().map(|d| d.as_bytes().to_vec()).collect(), ..Default::default() };
    let filler: String = noise(b"", 3_000, strings.len() as u32 + 11).iter().map(|b| (b'a' + b % 26) as char).collect();
    for (i, s) in strings.iter().copied().chain(std::iter::once(filler.as_str())).enumerate() {
        let mut blob = Vec::new();
        blob.extend_from_slice(&(0x1000 + i as u32).to_le_bytes());
        blob.extend_from_slice(&1u16.to_le_bytes());
        blob.extend_from_slice(&0xAAu32.to_le_bytes());
        blob.push(KIND_STRING);
        blob.extend_from_slice(&(s.len() as u16).to_le_bytes());
        blob.extend_from_slice(s.as_bytes());
        pb.classes.push(0x77);
        pb.objects.push(blob);
    }
    pb.to_bytes()
}

/// `bytes` (a PROP) plus the skin objects of `skin{id}` of character `name`, named as in stock skin BINs.
fn rooted(bytes: Vec<u8>, name: &str, id: u32) -> Vec<u8> {
    let mut pb = PropBin::parse(&bytes).unwrap();
    let skin = PropBin::parse(&skin_bin(name, id)).unwrap();
    pb.objects.extend(skin.objects);
    pb.classes.extend(skin.classes);
    pb.to_bytes()
}

fn dds(n: usize, fill: u8) -> Vec<u8> {
    let mut v = b"DDS ".to_vec();
    v.resize(n, fill);
    v
}

fn bank(n: usize) -> Vec<u8> {
    let mut v = b"BKHD".to_vec();
    v.extend_from_slice(&8u32.to_le_bytes());
    v.extend_from_slice(&[0u8; 8]);
    v.extend_from_slice(b"HIRC");
    v.extend_from_slice(&((n - 24) as u32).to_le_bytes());
    v.extend(noise(b"", n - 24, 9));
    v
}

fn write_wad(path: &Path, files: &[(&str, Vec<u8>)]) {
    let files: Vec<(u64, Vec<u8>)> = files.iter().map(|(p, bytes)| (wad::path_hash(p), bytes.clone())).collect();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, zstd_wad(&files)).unwrap();
}

fn fake_install(tag: &str) -> PathBuf {
    fake_install_with(tag, Vec::new())
}

/// [`fake_install`] with `extra` files in the champion WAD.
fn fake_install_with(tag: &str, extra: Vec<(&str, Vec<u8>)>) -> PathBuf {
    let root = std::env::temp_dir().join(format!("magnolia_skin_test_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mut champ = vec![
        (SKIN0, rooted(prop(&["DATA/Characters/Testchamp/Testchamp.bin"], &[BODY, SMALL, VO]), "Testchamp", 0)),
        (
            "data/characters/testchamp/skins/skin1.bin",
            rooted(prop(&["DATA/Characters/Testchamp/Testchamp.bin"], &[SMALL]), "Testchamp", 1),
        ),
        (ROOT_BIN, prop(&[], &[BODY, "assets/characters/testchamp/hud/icon.dds"])),
        (BODY, dds(4_000, 1)),
        // Incompressible stock data: its slot has room for a compressible replacement.
        (SMALL, noise(b"", 6_000, 3)),
    ];
    champ.extend(extra);
    write_wad(&root.join(CHAMP_WAD), &champ);
    write_wad(&root.join(LOC_WAD), &[(VO, bank(3_000))]);
    write_wad(&root.join(AUDIO_WAD), &[("assets/sounds/shared/x.bnk", bank(500))]);
    write_wad(
        &root.join("DATA/FINAL/Champions/Otherchamp.wad.client"),
        &[("data/characters/otherchamp/skins/skin0.bin", prop(&[], &["assets/characters/otherchamp/body.tex"]))],
    );
    root
}

#[test]
fn split_gives_every_entry_to_exactly_one_part() {
    let root = fake_install("split");
    let index = GameIndex::build(&root).unwrap();
    let catalog = test_catalog();
    let env = ClaimEnv { index: &index, catalog: &catalog, locale: "fr_FR", not_stock: &[] };
    let mut m = test_mod(SKIN0);
    // A bank of a shared WAD no skin BIN references.
    let shared = "assets/sounds/shared/x.bnk";
    m.entries.push(ModEntry { path_hint: None, ..entry("audio.wad.client", shared, bank(600)) });
    let split = split_mod(&m, &env).unwrap();
    assert_eq!(split.parts.parts, vec![PartKind::Skin { champion: "testchamp".into() }, PartKind::Generic]);
    // Skin: its BIN, body.tex, small.tex, new_glow.dds; file overrides: the unused new file, the bank.
    assert_eq!(split.entries, vec![vec![0, 1, 2, 3], vec![4, 5]]);
    // The skin BIN names new_glow.dds: a file the override part would get with that name is not inert.
    assert!(split.external_refs(&m, 1).contains(&wad::path_hash(NEWFILE)));

    // Two skins of one mod naming the same file of another WAD: refused, never placed twice.
    let glow = "assets/shared/glow.dds";
    let two = mod_of(vec![
        entry("testchamp.wad.client", SKIN0, prop(&[], &[glow])),
        entry("otherchamp.wad.client", "data/characters/otherchamp/skins/skin0.bin", prop(&[], &[glow])),
        entry("audio.wad.client", glow, dds(900, 3)),
    ]);
    let err = split_mod(&two, &env).unwrap_err().to_string();
    assert!(err.contains("used by two parts") && err.contains("glow.dds"), "{err}");
    std::fs::remove_dir_all(&root).ok();
}

fn test_catalog() -> Catalog {
    let slot = |p: &str, t: u8, u: u64, c: u64| ContainerSlot {
        p: p.to_string(),
        h: format!("{:016x}", wad::path_hash(p)),
        t,
        u,
        c,
    };
    let mut slots = Vec::new();
    for i in 0..6 {
        slots.push(slot(&format!("assets/old/tex_{i}.dds"), 3, 200_000, 150_000));
        slots.push(slot(&format!("data/old/bin_{i}.bin"), 3, 100_000, 60_000));
    }
    slots.push(slot("assets/sounds/old/old_vo_events.bnk", 3, 60_000, 40_000));
    Catalog {
        schema_version: 1,
        key_min_patch: String::new(),
        verified_against_patch: String::new(),
        wads: vec![ContainerWad {
            id: "skin-test-c1".into(),
            patch: "1.0".into(),
            wad_path: "Test.wad.client".into(),
            full_path: String::new(),
            manifest: String::new(),
            size_bytes: 1_000_000,
            ver: String::new(),
            champion: None,
            is_locale_vo: false,
            total_entries: slots.len(),
            total_t3: slots.len(),
            total_t0: 0,
            usable_t3: slots.len(),
            usable_t0: 0,
            max_t3_usz: 200_000,
            max_t3_csz: 150_000,
            max_t0_usz: 0,
            slots,
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn skin_id_of(skin_bin_path: &str) -> u32 {
    skin_bin_path.rsplit("skin").next().unwrap().trim_end_matches(".bin").parse().unwrap()
}

/// A mod of `testchamp` with its skin BIN at `skin_bin_path`.
fn test_mod(skin_bin_path: &str) -> LoadedMod {
    let skin = prop(&["DATA/Characters/Testchamp/Testchamp.bin"], &[BODY, SMALL, NEWFILE, VO]);
    mod_of(vec![
        own(skin_bin_path, rooted(skin, "Testchamp", skin_id_of(skin_bin_path))),
        // Bigger than its stock slot: relocated, and every BIN referencing it rewritten.
        own(BODY, dds(9_000, 2)),
        // Fits its stock slot: written in place.
        own(SMALL, dds(3_000, 0)),
        // New path, referenced by the mod's skin BIN: relocated.
        own(NEWFILE, dds(2_000, 4)),
        // New path nothing references: no effect, not installed.
        own("assets/characters/testchamp/unused.dds", dds(1_000, 5)),
    ])
}

/// A mod file of the champion's WAD.
fn own(path: &str, data: Vec<u8>) -> ModEntry {
    entry("testchamp.wad.client", path, data)
}

/// What the skin part of `m` gets.
fn skin_of(m: &LoadedMod, index: &GameIndex) -> LoadedMod {
    m.subset(&skin_claim(m, "testchamp", "fr_FR", index).unwrap().0)
}

/// The path hashes of the objects of a BIN.
fn objects_of(bin: &[u8]) -> HashSet<u32> {
    PropBin::parse(bin).unwrap().objects.iter().filter_map(|o| object_hash(o)).collect()
}

fn write_of<'p>(w: &'p [StockWrite], path: &str) -> Option<&'p StockWrite> {
    w.iter().find(|x| x.entry.path_hash == wad::path_hash(path))
}

/// The skin placed where the solver puts it alone.
fn placed(part: &SkinPart, env: &StackEnv) -> Result<SkinPlan> {
    part.place(&view_of(part, env)?)
}

#[test]
fn placement_decisions_on_synthetic_install() {
    let root = fake_install("place");
    let index = GameIndex::build(&root).unwrap();
    let catalog = test_catalog();
    register_catalog(&catalog);
    let env = StackEnv::new(&index, &catalog, "fr_FR");
    let full = test_mod(SKIN0);
    // The new file nothing references is not the skin's: it is left to the file-override part.
    let claim = skin_claim(&full, "testchamp", "fr_FR", &index).unwrap().0;
    assert_eq!(claim, vec![0, 1, 2, 3]);
    let err = SkinPart::new(&full, "testchamp", &index, &env.live, false).err().unwrap();
    assert!(format!("{err:#}").contains("internal partition error"), "{err:#}");
    let loaded = full.subset(&claim);
    let part = SkinPart::new(&loaded, "testchamp", &index, &env.live, false).unwrap();
    assert!(part.an.leftover_entries.is_empty());
    let view = view_of(&part, &env).unwrap();
    let plan = part.place(&view).unwrap();
    // One container over the replaceable global mount; the champion's voice-over WAD stays.
    let planned = part.plan(&view).unwrap();
    let mounts: Vec<String> = planned.directives.containers.iter().map(|c| norm_path(&c.mount)).collect();
    assert_eq!(mounts, [norm_path(AUDIO_WAD)]);
    assert_eq!(plan.relocated, 2, "body.tex, new_glow.dds");
    // Relocated files are referenced through synthesized paths that hash to their slots,
    // keeping the extension the BINs used.
    for f in &plan.fills {
        assert_eq!(wad::path_hash(&f.ref_path), f.slot_hash, "{}", f.ref_path);
        assert!(
            f.ref_path.starts_with("assets/magnolia/") || f.ref_path.starts_with("data/magnolia/"),
            "{}",
            f.ref_path
        );
    }
    let body = plan.fills.iter().find(|f| f.label.ends_with("body.tex")).expect("body relocated");
    assert!(body.ref_path.ends_with(".tex"), "{}", body.ref_path);
    let w = &plan.stock_writes;
    assert_eq!(write_of(w, SMALL).map(|x| x.kind), Some(WriteKind::InPlace));
    assert!(write_of(w, BODY).is_none(), "relocated, not written in place");
    assert!(write_of(w, SKIN0).is_some(), "the skin slot is written (in place or stub)");
    // The stock root BIN references the relocated body texture: rewritten (in place or hosted + stub).
    let root_w = write_of(w, ROOT_BIN).expect("stock BIN referencing a relocated file is rewritten");
    assert!(matches!(root_w.kind, WriteKind::RewrittenStock | WriteKind::Stub), "{:?}", root_w.kind);
    // skin1.bin only references small.tex, which stays in place: untouched.
    assert!(write_of(w, "data/characters/testchamp/skins/skin1.bin").is_none());

    // A champion's voice-over WAD is never a mount.
    assert!(env.mount_rel(AUDIO_WAD).is_some());
    assert!(env.mount_rel(LOC_WAD).is_none());
    let mut forced = planned.directives.clone();
    forced.containers[0].mount = norm_path(LOC_WAD);
    let err = PoolView::from_directives(&forced, &env.conts, |m| env.mount_rel(m)).unwrap_err();
    assert!(
        err.to_string().contains("no container may be mounted over data/final/champions/testchamp.fr_fr.wad.client"),
        "{err:#}"
    );

    // No container slot: impossible (files must be relocated), with a reason, for size.
    let err = part.plan(&PoolView::new(Vec::new(), [])).err().unwrap();
    assert!(
        is_size_refusal(&err) && format!("{err:#}").contains("do not fit") && format!("{err:#}").contains("body.tex"),
        "{err:#}"
    );

    // What the solver is told agrees with the plan: every file that got a slot, every stock write.
    let need = part.plan(&env.union_view(None)).unwrap();
    let keys = |p: &PlannedPart| p.items.iter().map(|i| i.key).collect::<HashSet<u64>>();
    let used: HashSet<u64> = planned.directives.containers.iter().flat_map(|c| c.slots.iter().map(|s| s.1)).collect();
    assert_eq!(keys(&need), used);
    assert_eq!(keys(&need), keys(&planned));
    assert_eq!(need.stock_writes, planned.stock_writes);
    let written: Vec<u64> = need.stock_writes.iter().map(|(_, h)| *h).collect();
    for p in [SKIN0, SMALL, ROOT_BIN] {
        assert!(written.contains(&wad::path_hash(p)), "{p}");
    }
    assert!(need.stock_writes.iter().all(|(w, _)| w == &CHAMP_WAD.to_ascii_lowercase()));

    // The slots it recorded give the same plan again.
    let again = PoolView::from_directives(&planned.directives, &env.conts, |m| env.mount_rel(m)).unwrap();
    assert_eq!(part.plan(&again).unwrap().directives, planned.directives);
    std::fs::remove_dir_all(&root).ok();
}

/// Files with the same content take one container slot, and every BIN names that slot for each of
/// them. Banks keep a slot each (their ID comes from their path).
#[test]
fn identical_files_share_one_slot() {
    let root = fake_install("identical");
    let index = GameIndex::build(&root).unwrap();
    let catalog = test_catalog();
    register_catalog(&catalog);
    let env = StackEnv::new(&index, &catalog, "fr_FR");
    let (twin, other, tex) = (
        NEWFILE.replace("new_glow", "new_glow_2"),
        NEWFILE.replace("new_glow", "other"),
        NEWFILE.replace("new_glow.dds", "third.tex"),
    );
    let banks = ["sfx_a_events.bnk", "sfx_b_events.bnk"]
        .map(|b| format!("assets/sounds/wwise2016/sfx/characters/testchamp/skins/base/{b}"));
    let mut full = test_mod(SKIN0);
    let names = [BODY, SMALL, NEWFILE, VO, &twin, &other, &tex, &banks[0], &banks[1]];
    full.entries[0].data = rooted(prop(&["DATA/Characters/Testchamp/Testchamp.bin"], &names), "Testchamp", 0);
    full.entries.push(own(&twin, dds(2_000, 4)));
    full.entries.push(own(&other, dds(2_000, 6)));
    // The same bytes under another extension: a slot of its own.
    full.entries.push(own(&tex, dds(2_000, 4)));
    full.entries.extend(banks.iter().map(|b| own(b, bank(700))));
    let loaded = skin_of(&full, &index);
    let part = SkinPart::new(&loaded, "testchamp", &index, &env.live, false).unwrap();
    let view = view_of(&part, &env).unwrap();
    let plan = part.place(&view).unwrap();
    assert_eq!(plan.relocated, 7, "body, new_glow twice, other, third.tex, two banks");
    let files: Vec<&str> =
        plan.fills.iter().filter(|f| f.label.starts_with("assets/")).map(|f| f.label.as_str()).collect();
    assert_eq!(files.len(), 6, "{files:?}");
    let slot_of = |name: &str| plan.fills.iter().find(|f| f.label.ends_with(name)).unwrap_or_else(|| panic!("{name}"));
    let shared = slot_of("new_glow.dds");
    // The BIN the game loads for the skin (hosted or in place) names the shared slot twice, and no
    // relocated file by its own path.
    let bin = plan
        .fills
        .iter()
        .map(|f| f.payload.bytes(&loaded))
        .chain(plan.stock_writes.iter().map(|w| w.payload.bytes(&loaded)))
        .find(|b| is_prop_like(b) && BinRefsInfo::of(b).hashes().contains(&slot_of("other.dds").slot_hash))
        .expect("the skin BIN");
    let text = String::from_utf8_lossy(bin);
    assert_eq!(text.matches(shared.ref_path.as_str()).count(), 2, "{}", shared.ref_path);
    for gone in [NEWFILE, &twin, &other, &tex, BODY] {
        assert!(plan.moved.contains(&wad::path_hash(gone)) && !text.contains(gone), "{gone}");
    }
    // Planned for real (self-check included).
    assert!(part.plan(&view).is_ok());
    std::fs::remove_dir_all(&root).ok();
}

/// A container shared with other mods: the skin plans in the slots they left, in the same container,
/// never in a slot they hold, and fails cleanly when the slots left are not enough.
#[test]
fn a_shared_container_is_used_around_the_slots_already_held() {
    let root = fake_install("shared");
    let index = GameIndex::build(&root).unwrap();
    let catalog = test_catalog();
    register_catalog(&catalog);
    let cw = &catalog.wads[0];
    let env = StackEnv::new(&index, &catalog, "fr_FR");
    let full = test_mod(SKIN0);
    let loaded = skin_of(&full, &index);
    let part = SkinPart::new(&loaded, "testchamp", &index, &env.live, false).unwrap();

    // Nothing mounted: the plan the others are compared with.
    let first: HashSet<u64> = placed(&part, &env).unwrap().fills.iter().map(|f| f.slot_hash).collect();
    assert!(!first.is_empty());

    // The slots of that plan are held by another mod: the same container, other slots.
    let without = |held: &HashSet<u64>| {
        let free =
            (0..cw.slots.len()).filter(|&i| !held.contains(&wad::path_hash(&cw.slots[i].p))).map(|i| (0, i, None));
        PoolView::new(vec![PoolCont { mount: AUDIO_WAD.into(), cw }], free)
    };
    let plan = part.plan(&without(&first)).unwrap();
    assert_eq!(plan.directives.containers.len(), 1);
    let PoolSlots { mount, container, slots } = &plan.directives.containers[0];
    assert_eq!((mount.as_str(), container), (norm_path(AUDIO_WAD).as_str(), &cw.id));
    assert!(!slots.is_empty());
    for (h, _) in slots {
        assert!(!first.contains(h), "{h:016x} reuses a written slot");
    }

    // Every slot written already: no plan, a clean failure (no panic, no reuse).
    let all: HashSet<u64> = ContainerStore::global().toc(cw).unwrap().iter().map(|e| e.path_hash).collect();
    assert!(is_size_refusal(&part.plan(&without(&all)).err().unwrap()));
    std::fs::remove_dir_all(&root).ok();
}

/// A texture that moves for the BINs of the champion and that a script names too: its slot gets a smaller copy, and
/// nothing keeps the original. Not when no lower quality is allowed.
#[test]
fn a_moved_texture_goes_to_its_slot_too_for_scripts() {
    let catalog = test_catalog();
    register_catalog(&catalog);
    let icon = "assets/characters/testchamp/hud/icon.dds";
    // A picture that is not all one colour: its slot has room for another one.
    let header = tiny_tex(32, 32)[..12].to_vec();
    let stock = [header, noise(b"", tiny_tex(32, 32).len() - 12, 5)].concat();
    let root = fake_install_with("script_copy", vec![(icon, stock)]);
    let mut lua = b"\x1bLuaQ\x00\x01\x04\x00\x00".to_vec();
    lua.extend_from_slice(b"ASSETS/Characters/Testchamp/HUD/Icon.dds\x00");
    write_wad(&root.join("DATA/FINAL/Scripts.wad.client"), &[("data/buffs/testchamp_buff.luaobj", lua)]);
    let index = GameIndex::build(&root).unwrap();
    let env = StackEnv::new(&index, &catalog, "fr_FR");
    let mut full = test_mod(SKIN0);
    // Smooth, as an icon is next to noise: it fits at the size of the game's.
    let mut big = tiny_tex(128, 128);
    big[12..].fill(0);
    full.entries.push(own(icon, big.clone()));
    let loaded = skin_of(&full, &index);
    let plan = |lossless| {
        let part = SkinPart::new(&loaded, "testchamp", &index, &env.live, lossless).unwrap();
        assert!(part.quality_matters());
        // Made to the last byte.
        part.plan(&view_of(&part, &env).unwrap()).unwrap().made().unwrap();
        placed(&part, &env).unwrap()
    };
    let with = plan(false);
    assert!(with.fills.iter().any(|f| f.payload.bytes(&loaded) == big), "the BINs get it as it is");
    let copy = write_of(&with.stock_writes, icon).expect("the script gets a smaller one");
    assert_eq!((copy.kind, copy.payload.bytes(&loaded).len()), (WriteKind::InPlace, tiny_tex(32, 32).len()));
    let kept = |p: &SkinPlan| p.warnings.iter().any(|w| w.contains("do not follow the move"));
    assert!(!kept(&with) && with.warnings.iter().any(|w| w.contains("1 moved texture(s)")), "{:?}", with.warnings);
    let without = plan(true);
    assert!(write_of(&without.stock_writes, icon).is_none() && kept(&without), "{:?}", without.warnings);
    std::fs::remove_dir_all(&root).ok();
}

/// The referrers of a relocated file are searched in every WAD of the played modes
/// (`overrides::relocation_referrers_many`): an every-game BIN that names the champion's body
/// texture is rewritten with the champion's BINs; a buff script (compiled Lua, not a BIN)
/// keeps the original (warning); another champion's BIN (loaded with it in some games only)
/// is not rewritten and keeps the original (warning); an every-game BIN that must follow but
/// names it in a form the rewriter cannot change refuses the mod.
#[test]
fn skin_relocation_follows_referrers_in_every_played_wad() {
    let catalog = test_catalog();
    register_catalog(&catalog);
    let full = test_mod(SKIN0);
    let mut lua = b"\x1bLuaQ\x00\x01\x04\x00\x00".to_vec();
    lua.extend_from_slice(b"ASSETS/Characters/Testchamp/Skins/Base/Body.tex\x00");
    let global_bin = "data/items/testchamp_item.bin";
    let plan_with = |tag: &str, extra: Vec<(&str, &str, Vec<u8>)>| {
        let root = fake_install(tag);
        for (wad_rel, path, bytes) in extra {
            write_wad(&root.join(wad_rel), &[(path, bytes)]);
        }
        let index = GameIndex::build(&root).unwrap();
        let env = StackEnv::new(&index, &catalog, "fr_FR");
        let loaded = skin_of(&full, &index);
        let plan = SkinPart::new(&loaded, "testchamp", &index, &env.live, false).and_then(|part| placed(&part, &env));
        std::fs::remove_dir_all(&root).ok();
        plan
    };
    let plan = plan_with(
        "xrefs_ok",
        vec![
            ("DATA/FINAL/Global.wad.client", global_bin, prop(&[], &[BODY])),
            ("DATA/FINAL/Scripts.wad.client", "data/buffs/testchamp_buff.luaobj", lua.clone()),
        ],
    )
    .unwrap();
    let g = write_of(&plan.stock_writes, global_bin).expect("the Global BIN naming the relocated texture is rewritten");
    assert_eq!(g.wad_rel, "DATA/FINAL/Global.wad.client");
    assert!(matches!(g.kind, WriteKind::RewrittenStock | WriteKind::Stub), "{:?}", g.kind);
    let w = plan
        .warnings
        .iter()
        .find(|w| w.contains("do not follow the move"))
        .unwrap_or_else(|| panic!("{:?}", plan.warnings));
    assert!(w.contains("body.tex is named by scripts.wad.client:") && w.contains("(a compiled Lua script, as ASSETS/Characters/Testchamp/Skins/Base/Body.tex), which keeps showing the original"), "{w}");

    // Another champion's BIN loads it with Testchamp in some games only: not rewritten, it
    // keeps the original and the skin is placed with a warning.
    let plan = plan_with(
        "xrefs_other",
        vec![(
            "DATA/FINAL/Champions/Otherchamp.wad.client",
            "data/characters/otherchamp/skins/skin0.bin",
            prop(&[], &[BODY]),
        )],
    )
    .unwrap();
    assert!(write_of(&plan.stock_writes, "data/characters/otherchamp/skins/skin0.bin").is_none());
    let w = plan
        .warnings
        .iter()
        .find(|w| w.contains("do not follow the move"))
        .unwrap_or_else(|| panic!("{:?}", plan.warnings));
    assert!(
        w.contains("body.tex is named by otherchamp.wad.client:")
            && w.contains(
                "(a BIN of champion otherchamp, loaded with champion testchamp in some games only: not rewritten)"
            ),
        "{w}"
    );

    let mut u64_bin = PropBin::default();
    let mut blob = Vec::new();
    blob.extend_from_slice(&0x1000u32.to_le_bytes());
    blob.extend_from_slice(&1u16.to_le_bytes());
    blob.extend_from_slice(&0xAAu32.to_le_bytes());
    blob.push(KIND_U64);
    blob.extend_from_slice(&wad::path_hash(BODY).to_le_bytes());
    u64_bin.classes.push(0x77);
    u64_bin.objects.push(blob);
    let err =
        plan_with("xrefs_u64", vec![("DATA/FINAL/Global.wad.client", global_bin, u64_bin.to_bytes())]).unwrap_err();
    assert!(is_size_refusal(&err), "a smaller file would fit its stock slot");
    let err = format!("{err:#}");
    assert!(err.contains("global.wad.client:") && err.contains("is not rewritten"), "{err}");
}

/// Every skin BIN of the mod goes to the stock slot of its skin. Those for skins the game does not have, and
/// what only they name, are left out.
#[test]
fn every_skin_goes_to_its_own_slot() {
    const SKIN1: &str = "data/characters/testchamp/skins/skin1.bin";
    const SKIN9: &str = "data/characters/testchamp/skins/skin9.bin";
    const NINE: &str = "assets/characters/testchamp/skins/skin09/nine.tex";
    let root = fake_install("slot");
    let index = GameIndex::build(&root).unwrap();
    let catalog = test_catalog();
    register_catalog(&catalog);
    let env = StackEnv::new(&index, &catalog, "fr_FR");
    let mut full = test_mod(SKIN0);
    let nine = full.entries.len() + 1;
    full.entries.extend([
        own(SKIN1, rooted(prop(&[], &[BODY, NEWFILE]), "Testchamp", 1)),
        own(SKIN9, rooted(prop(&[], &[SMALL, NINE]), "Testchamp", 9)),
        own(NINE, dds(2_000, 6)),
    ]);
    let (claim, unused) = skin_claim(&full, "testchamp", "fr_FR", &index).unwrap();
    assert_eq!((claim, unused), (vec![0, 1, 2, 3, 5, 6, 7], vec![nine, nine + 1]));
    let loaded = skin_of(&full, &index);
    let part = SkinPart::new(&loaded, "testchamp", &index, &env.live, false).unwrap();
    assert_eq!(part.an.skins, [("testchamp".to_string(), 0), ("testchamp".to_string(), 1)]);
    assert!(part.notes.iter().any(|n| n.contains("1 of its skins are not in this game version")), "{:?}", part.notes);
    let plan = placed(&part, &env).expect("a plan");
    for (id, path) in [SKIN0, SKIN1].into_iter().enumerate() {
        let w = write_of(&plan.stock_writes, path).expect("a write into the slot of the skin");
        let bin = match w.kind {
            WriteKind::Stub => {
                let hosted = plan.fills.iter().find(|f| w.link.split(" > ").next() == Some(f.ref_path.as_str()));
                hosted.expect("a hosted BIN").payload.bytes(&loaded).to_vec()
            }
            _ => w.payload.bytes(&loaded).to_vec(),
        };
        assert!(objects_of(&bin).contains(&fnv1a_32(&format!("characters/testchamp/skins/skin{id}"))), "{path}");
    }
    assert!(write_of(&plan.stock_writes, SKIN9).is_none());

    // Only a skin the game does not have: refused, with those it has.
    let only = full.subset(&[nine, nine + 1]);
    let err = skin_claim(&only, "testchamp", "fr_FR", &index).unwrap_err().to_string();
    assert_eq!(err, "this game has no testchamp skin 9 (it has: 0, 1)");
    std::fs::remove_dir_all(&root).ok();
}

/// A skin BIN of character `name` (sub-character or not) for skin `id`, as stock ones are.
fn char_bin(name: &str, id: u32) -> Vec<u8> {
    rooted(prop(&[], &[]), name, id)
}

/// The skin BIN of a sub-character (as Zed's `zedshadow`, shipped in `Zed.wad.client`) belongs to the skin
/// part of its champion, the one whose WAD ships the character's skin BINs. It goes into the
/// sub-character's own stock slot.
#[test]
fn sub_character_skin_bins_join_their_champion() {
    const PET1: &str = "data/characters/testchamppet/skins/skin1.bin";
    const PET3: &str = "data/characters/testchamppet/skins/skin3.bin";
    let root = fake_install_with("subchar", vec![(PET1, char_bin("Testchamppet", 1))]);
    let index = GameIndex::build(&root).unwrap();
    let catalog = test_catalog();
    register_catalog(&catalog);
    let stack = StackEnv::new(&index, &catalog, "fr_FR");
    let mut full = test_mod("data/characters/testchamp/skins/skin1.bin");
    full.entries.push(own(PET1, rooted(prop(&[], &[NEWFILE]), "Testchamppet", 1)));
    full.entries.push(own(PET3, char_bin("Testchamppet", 3)));
    let pet = full.entries.len() - 1;

    // Detection: one owner, two characters (also without an install, from the mod's WAD).
    for ix in [Some(&index), None] {
        let bins = detect_skin_bins_with(&full, ix);
        let b = bins.iter().find(|b| b.entry_index == pet).unwrap();
        assert_eq!((b.champion.as_str(), b.character.as_str(), b.skin_id), ("testchamp", "testchamppet", 3));
    }
    // One skin part; the sub-character's BIN is the skin part's.
    let env = ClaimEnv { index: &index, catalog: &catalog, locale: "fr_FR", not_stock: &[] };
    let split = split_mod(&full, &env).unwrap();
    assert_eq!(split.parts.parts[0], PartKind::Skin { champion: "testchamp".into() });
    assert!(!split.parts.parts.iter().any(|p| matches!(p, PartKind::Skin { champion } if champion != "testchamp")));
    assert!(split.entries[0].contains(&pet));

    // The pet's BIN goes into its stock slot; the game has no skin 3 of the pet.
    let loaded = full.subset(&split.entries[0]);
    let part = SkinPart::new(&loaded, "testchamp", &index, &stack.live, false).unwrap();
    assert_eq!(part.an.skins, [("testchamp".to_string(), 1), ("testchamppet".to_string(), 1)]);
    let plan = placed(&part, &stack).expect("a plan");
    let w = write_of(&plan.stock_writes, PET1).expect("a write into the stock pet skin1 slot");
    assert!(write_of(&plan.stock_writes, PET3).is_none());
    let bytes = match w.kind {
        WriteKind::Stub => plan
            .fills
            .iter()
            .find(|f| f.label.contains("testchamppet"))
            .map(|f| f.payload.bytes(part.loaded).to_vec())
            .expect("hosted pet BIN"),
        _ => w.payload.bytes(part.loaded).to_vec(),
    };
    assert!(objects_of(&bytes).contains(&fnv1a_32("characters/testchamppet/skins/skin1")));

    // Known only by hash: found through the character folders the mod's BINs name.
    let mut hashed = full.clone();
    hashed.entries[pet].path_hint = None;
    let bins = detect_skin_bins_with(&hashed, Some(&index));
    assert!(bins.iter().any(|b| b.entry_index == pet && b.character == "testchamppet" && b.skin_id == 3));

    // A character no installed champion WAD ships: not a skin BIN (the file rules apply).
    let mut ghost = test_mod("data/characters/testchamp/skins/skin3.bin");
    let gp = "data/characters/ghostpet/skins/skin3.bin";
    ghost.entries.push(own(gp, char_bin("Ghostpet", 3)));
    let bins = detect_skin_bins_with(&ghost, Some(&index));
    assert!(!bins.iter().any(|b| b.character == "ghostpet"));
    let parts = classify_mod(&ghost, Some(&index), &[]).unwrap();
    assert_eq!(parts.parts, vec![PartKind::Skin { champion: "testchamp".into() }]);
    std::fs::remove_dir_all(&root).ok();
}

/// The skin BIN of a companion whose stock slot has no room for a stub stays stock: the champion's skin BIN
/// of the same skin loads the new version before and after it.
#[test]
fn a_companion_without_room_for_a_stub_is_loaded_around_its_stock_bin() {
    const PET_ROOT: &str = "DATA/Characters/Testchamppet/Testchamppet.bin";
    const PETS: [&str; 2] =
        ["data/characters/testchamppet/skins/skin0.bin", "data/characters/testchamppet/skins/skin1.bin"];
    const OWNERS: [&str; 2] = [SKIN0, "data/characters/testchamp/skins/skin1.bin"];
    let tiny = |deps: &[&str], id: u32| {
        PropBin {
            dependencies: deps.iter().map(|d| d.as_bytes().to_vec()).collect(),
            classes: vec![0x77],
            objects: vec![[&id.to_le_bytes()[..], &0u16.to_le_bytes()].concat()],
            ..Default::default()
        }
        .to_bytes()
    };
    // The new version of the pet the skin BIN of each skin loads, if any.
    let loaded_pets = |tag: &str, stock: [Vec<u8>; 2], m: LoadedMod| -> [Option<Vec<u8>>; 2] {
        let root = fake_install_with(tag, PETS.into_iter().zip(stock).collect());
        let index = GameIndex::build(&root).unwrap();
        let catalog = test_catalog();
        register_catalog(&catalog);
        let env = StackEnv::new(&index, &catalog, "fr_FR");
        let loaded = skin_of(&m, &index);
        let part = SkinPart::new(&loaded, "testchamp", &index, &env.live, false).unwrap();
        let view = view_of(&part, &env).unwrap();
        part.plan(&view).expect("passes the checks before a write");
        let plan = part.place(&view).unwrap();
        let hosted = |path: &str| {
            let f = plan.fills.iter().find(|f| f.ref_path == path).expect("a hosted BIN");
            f.payload.bytes(part.loaded).to_vec()
        };
        let out = [0, 1].map(|i| {
            assert!(write_of(&plan.stock_writes, PETS[i]).is_none(), "{} stays stock", PETS[i]);
            let w = write_of(&plan.stock_writes, OWNERS[i])?;
            let owner = match w.kind {
                WriteKind::Stub => hosted(w.link.split(" > ").next().unwrap()),
                _ => w.payload.bytes(part.loaded).to_vec(),
            };
            let links = PropBin::parse(&owner).unwrap().dependencies;
            let links: Vec<String> = links.into_iter().map(|d| String::from_utf8(d).unwrap()).collect();
            if !links.iter().any(|l| l == PETS[i]) {
                return None;
            }
            let [.., first, stock, last] = &links[..] else { panic!("{links:?}") };
            assert_eq!(stock, PETS[i], "{links:?}");
            assert_ne!(first, last);
            assert_eq!(hosted(first), hosted(last));
            Some(hosted(first))
        });
        std::fs::remove_dir_all(&root).ok();
        out
    };

    // The mod ships the pet's BIN, known by its hash only.
    let stock = [tiny(&[PET_ROOT], 1), tiny(&[PET_ROOT], 2)];
    let mut m = test_mod(SKIN0);
    m.entries.push(ModEntry { path_hint: None, ..own(PETS[0], char_bin("Testchamppet", 0)) });
    let [pet, other] = loaded_pets("around_mod", stock.clone(), m);
    let pet = objects_of(&pet.expect("the skin BIN loads the pet's"));
    assert!(pet.contains(&fnv1a_32("characters/testchamppet/skins/skin0")));
    assert!(other.is_none(), "skin 1 is not touched");
    // One that is the stock one needs nothing.
    let mut m = test_mod(SKIN0);
    m.entries.push(own(PETS[0], stock[0].clone()));
    assert_eq!(loaded_pets("around_same", stock, m), [None, None]);

    // The stock BINs of the pet name a file that moves: each follows in the skin that loads it, one the mod
    // does not ship too.
    let stock = [tiny(&[PET_ROOT, BODY], 1), tiny(&[PET_ROOT, BODY], 2)];
    let pets = loaded_pets("around_stock", stock, test_mod(SKIN0));
    for pet in pets {
        let links = PropBin::parse(&pet.expect("the pet's BIN follows")).unwrap().dependencies;
        assert_eq!(links[0], PET_ROOT.as_bytes());
        assert!(links[1].starts_with(b"assets/magnolia/"), "names the new place of the file");
    }
}

/// The skin BIN of a companion whose stock slot only has room for the small stub (365 bytes, 262
/// compressed) goes to a slot with a short link, and the stub in its place links there.
#[test]
fn a_companion_with_little_room_gets_a_small_stub() {
    const PET: &str = "data/characters/testchamppet/skins/skin0.bin";
    const SHORT: &str = "abcdefghij.bin";
    // One object with a string that hardly compresses, for the size of the slot.
    let text = [noise(b"", 175, 5), vec![b' '; 100]].concat();
    let object = [&7u32.to_le_bytes()[..], &[1, 0], &[0xAA; 4], &[KIND_STRING], &[19, 1], &text].concat();
    let stock = PropBin {
        dependencies: vec![b"DATA/Characters/Testchamppet/Testchamppet.bin".to_vec()],
        classes: vec![0x77],
        objects: vec![object],
        ..Default::default()
    }
    .to_bytes();
    let root = fake_install_with("small_stub", vec![(PET, stock.clone())]);
    let index = GameIndex::build(&root).unwrap();
    let mut m = test_mod(SKIN0);
    m.entries.push(own(PET, char_bin("Testchamppet", 0)));
    // Only one slot has a short link, and it is a worse fit than others: it is taken for its name.
    let mut without = test_catalog();
    without.wads[0].slots.retain(|s| !has_short_link(s.hash().unwrap()));
    without.wads[0].id = "skin-test-no-short".into();
    let mut catalog = without.clone();
    catalog.wads[0].id = "skin-test-short".into();
    let slot = ContainerSlot { h: format!("{:016x}", wad::path_hash(SHORT)), ..catalog.wads[0].slots[0].clone() };
    catalog.wads[0].slots.push(ContainerSlot { p: SHORT.into(), ..slot });
    register_catalog(&catalog);
    let env = StackEnv::new(&index, &catalog, "fr_FR");
    let loaded = skin_of(&m, &index);
    let part = SkinPart::new(&loaded, "testchamp", &index, &env.live, false).unwrap();
    let view = view_of(&part, &env).unwrap();
    part.plan(&view).expect("passes the checks before a write");
    let plan = part.place(&view).unwrap();
    let w = write_of(&plan.stock_writes, PET).expect("a stub in the pet's slot");
    assert!(needs_short_link(&w.entry, &stock, PET).unwrap(), "{:?}", w.entry);
    let (kind, stub) = (w.kind, w.payload.bytes(part.loaded).to_vec());
    assert_eq!((kind, stub.len()), (WriteKind::Stub, w.entry.usz as usize));
    let fill = plan.fills.iter().find(|f| f.slot_hash == wad::path_hash(SHORT)).expect("the slot with a short link");
    assert_eq!(PropBin::parse(&stub).unwrap().dependencies, [fill.ref_path.as_bytes()]);
    assert_eq!((fill.ref_path.len(), wad::path_hash(&fill.ref_path)), (SHORT.len(), fill.slot_hash));
    let pet = fnv1a_32("characters/testchamppet/skins/skin0");
    assert!(objects_of(fill.payload.bytes(part.loaded)).contains(&pet));
    // The champion's own skin BIN needs no trick.
    let owner = write_of(&plan.stock_writes, SKIN0).unwrap().payload.bytes(part.loaded);
    assert!(PropBin::parse(owner).unwrap().dependencies.iter().all(|d| d != PET.as_bytes()));

    // Without such a slot the mod is refused, before anything is written.
    register_catalog(&without);
    let env = StackEnv::new(&index, &without, "fr_FR");
    assert!(view_of(&part, &env).is_err());
    std::fs::remove_dir_all(&root).ok();
}

/// A skin mod relocating a VO bank whose ID an untouched stock SFX bank references pulls in that
/// stock bank, relocates it (since its STID outgrows its stock slot), rewrites the BIN naming it,
/// and remaps both HIRC Play actions and STID in the prepared container payload.
#[test]
fn skin_pulls_referencing_stock_bank() {
    use crate::formats::propbin::{
        bnk_referenced_bank_ids, bnk_stid_entries,
        tests::{bank as wwise_bank, with_stid},
        wwise_hash,
    };
    const SFX_EV: &str = "assets/sounds/wwise2016/sfx/characters/testchamp/skins/base/testchamp_base_sfx_events.bnk";
    const VO_EV: &str = "assets/sounds/wwise2016/vo/en_us/characters/testchamp/skins/base/testchamp_base_vo_events.bnk";
    const SKIN2: &str = "data/characters/testchamp/skins/skin2.bin";
    let vo_id = wwise_hash("testchamp_base_vo_events");
    let sfx_id = wwise_hash("testchamp_base_sfx_events");
    let stock_sfx =
        with_stid(wwise_bank(145, sfx_id, &[(sfx_id, 0, 0), (vo_id, 0, 0)]), &[(vo_id, "testchamp_base_vo_events")]);
    let root = fake_install_with(
        "skin_stock_bank",
        vec![(SFX_EV, stock_sfx), (SKIN2, rooted(prop(&[], &[SFX_EV, VO_EV]), "Testchamp", 2))],
    );
    let index = GameIndex::build(&root).unwrap();
    let catalog = test_catalog();
    register_catalog(&catalog);
    let env = StackEnv::new(&index, &catalog, "fr_FR");

    let mut big_vo = wwise_bank(145, vo_id, &[(vo_id, 0, 0)]);
    big_vo.extend(noise(b"PAD!", 20_000, 17));
    let mut m = mod_of(vec![
        own(SKIN2, rooted(prop(&[], &[SFX_EV, VO_EV]), "Testchamp", 2)),
        entry("Testchamp.fr_FR.wad.client", VO_EV, big_vo),
    ]);
    let loaded = skin_of(&m, &index);
    let part = SkinPart::new(&loaded, "testchamp", &index, &env.live, false).unwrap();
    let view = view_of(&part, &env).unwrap();
    let planned = part.plan(&view).expect("referencing stock bank is pulled in cleanly");
    let plan = part.place(&view).unwrap();
    let vo_fill = plan.fills.iter().find(|f| f.label.contains("vo_events")).expect("relocated VO bank");
    let sfx_fill = plan.fills.iter().find(|f| f.label.contains("sfx_events")).expect("pulled-in stock SFX bank");
    let prepared = (planned.prepare)().expect("container & stock writes align");
    let tocs = crate::apply::state::view_tocs(&index, &view).unwrap();
    let sfx_slot_off = tocs
        .iter()
        .find_map(|toc| toc.get(sfx_fill.slot_hash).map(|e| (e.off, e.usz)))
        .expect("slot in test container");
    let sfx_write =
        prepared.containers.iter().flatten().find(|w| w.off == sfx_slot_off.0).expect("prepared SFX container write");
    let dec = zstd::bulk::decompress(&sfx_write.bytes, sfx_slot_off.1 as usize + 64).unwrap();
    let expected_vo = crate::formats::propbin::BankTarget::from_path(&vo_fill.ref_path);
    let expected_sfx = crate::formats::propbin::BankTarget::from_path(&sfx_fill.ref_path);
    assert_eq!(crate::planning::overrides::bank_id(&dec), Some(expected_sfx.id));
    assert_eq!(bnk_referenced_bank_ids(&dec), vec![expected_sfx.id, expected_vo.id]);
    assert_eq!(bnk_stid_entries(&dec), vec![(expected_vo.id, expected_vo.stem)]);
    let _ = &mut m;
    std::fs::remove_dir_all(&root).ok();
}
