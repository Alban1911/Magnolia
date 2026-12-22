use super::compiled::{ShaderFileKey, ShaderStage, COMPILED_PREFIX};
use super::spare::{find_spare_shaders, KNOWN};
use super::*;
use crate::files::norm_path;
use crate::formats::mod_reader::ModEntry;
use crate::formats::propbin::{
    decode_object, encode_object, fnv1a_32, BinField, BinObject, BinValue, PropBin, KIND_LINK,
};
use crate::formats::wad::TocEntry;
use crate::game::index::GameIndex;
use crate::packing::fit::{self, PayloadSize, SlotDims};
use crate::planning::overrides::test_support::{fake_install, share_chunk, tmp_root};
use crate::planning::stack_solver::pool::{is_size_refusal, ItemSize};
use crate::planning::test_support::{entry, fake_bundle, fake_toc3, loaded_mod};
use anyhow::Result;
use std::collections::{BTreeMap, HashSet};

const NAME: &str = "Shaders/SkinnedMesh/Toon";

fn object(path_hash: u32, class: &str, field: &str, value: BinValue) -> BinObject {
    BinObject { path_hash, class_hash: fnv1a_32(class), fields: vec![BinField { name: fnv1a_32(field), value }] }
}

fn bin(objects: &[BinObject]) -> Vec<u8> {
    PropBin {
        classes: objects.iter().map(|o| o.class_hash).collect(),
        objects: objects.iter().map(|o| encode_object(o).unwrap()).collect(),
        ..Default::default()
    }
    .to_bytes()
}

#[test]
fn a_mod_with_a_shader_of_its_own_is_told_apart() {
    let root = tmp_root("own_shader");
    let compiled = "assets/shaders/generated/shaders/skinnedmesh/toon.ps-dx11";
    let stock = "assets/shaders/generated/shaders/skinnedmesh/stock.ps-dx11";
    fake_install(&root, &[("DATA/FINAL/ShaderCache.dx11.wad.client", vec![(stock, 3, vec![1; 64])])]);
    let index = GameIndex::build(&root).unwrap();
    let definition = |name: &str| {
        object(fnv1a_32(name), "CustomShaderDef", "objectPath", BinValue::String(name.as_bytes().to_vec()))
    };
    let material = |name: &str| {
        object(7, "StaticMaterialDef", "shader", BinValue::Fixed(KIND_LINK, fnv1a_32(name).to_le_bytes().to_vec()))
    };
    let run = |bins: &[Vec<u8>], file: &str, hint: bool, skip: &[usize]| {
        let mut entries: Vec<ModEntry> = bins
            .iter()
            .enumerate()
            .map(|(i, b)| entry("zed.wad.client", &format!("data/{i}.bin"), true, b.clone()))
            .collect();
        entries.push(entry("shadercache.dx11.wad.client", file, hint, fake_toc3(0, 1, 0)));
        let found = extract_custom_shaders(&loaded_mod(entries), &skip.iter().copied().collect(), &index)?;
        Ok::<_, anyhow::Error>((
            found.shaders.into_iter().map(|s| s.object_path).collect::<Vec<_>>(),
            found.without_files,
        ))
    };
    let nothing = |r: Result<(Vec<String>, Vec<String>)>| r.is_ok_and(|(a, b)| a.is_empty() && b.is_empty());
    let both = [bin(&[material(NAME)]), bin(&[definition(NAME)])];
    assert_eq!(run(&both, compiled, true, &[]).unwrap().0, [NAME]);
    assert_eq!(run(&both, compiled, false, &[]).unwrap().0, [NAME]);
    let err =
        run(&both, "assets/shaders/generated/shaders/skinnedmesh/toon.vs.dx11_0", true, &[]).unwrap_err().to_string();
    assert!(err.contains("custom shader 'Shaders/SkinnedMesh/Toon' is missing its VS index file"), "{err}");
    // Used by nothing, or used only by a BIN that is not installed.
    assert!(nothing(run(&both[1..], compiled, true, &[])));
    assert!(nothing(run(&both, compiled, true, &[0])));
    // Its files are nowhere: not in the mod (another shader's are), not in the game.
    let (found, missing) =
        run(&both, "assets/shaders/generated/shaders/skinnedmesh/toonish.ps-dx11", true, &[]).unwrap();
    assert!(found.is_empty() && missing == [NAME], "{found:?} {missing:?}");
    // A new version of a shader the game has, and its definition alone.
    let name = "Shaders/SkinnedMesh/Stock";
    assert!(nothing(run(&[bin(&[material(name), definition(name)])], stock, true, &[])));
    assert!(nothing(run(&[bin(&[material(name), definition(name)])], compiled, true, &[])));
    // A mod without BINs, or with one that cannot be read.
    assert!(nothing(run(&[], compiled, true, &[])));
    assert!(nothing(run(&[b"PROP\x03\0\0\0junk".to_vec()], compiled, true, &[])));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn extract_custom_shaders_handles_hints_hash_only_legacy_twins_and_missing_bundles() {
    let root = tmp_root("extract_custom_shaders");
    let stock_def = bin(&[object(
        fnv1a_32("Shaders/SkinnedMesh/Stock"),
        "CustomShaderDef",
        "objectPath",
        BinValue::String(b"Shaders/SkinnedMesh/Stock".to_vec()),
    )]);
    fake_install(
        &root,
        &[
            ("DATA/FINAL/Shaders/Shaders.wad.client", vec![("data/shaders/shaders.bin", 3, stock_def)]),
            (
                "DATA/FINAL/ShaderCache.dx11.wad.client",
                vec![
                    ("assets/shaders/generated/shaders/skinnedmesh/stock.vs-dx11", 3, fake_toc3(1, 0, 0)),
                    ("assets/shaders/generated/shaders/skinnedmesh/stock.vs-dx11_0", 3, fake_bundle(256, 1)),
                ],
            ),
        ],
    );
    let index = GameIndex::build(&root).unwrap();
    let def_bin =
        bin(&[object(fnv1a_32(NAME), "CustomShaderDef", "objectPath", BinValue::String(NAME.as_bytes().to_vec()))]);
    let mat_bin = bin(&[object(
        7,
        "StaticMaterialDef",
        "shader",
        BinValue::Fixed(KIND_LINK, fnv1a_32(NAME).to_le_bytes().to_vec()),
    )]);

    // Complete shader with BOTH `-dx11` and legacy `.dx11` twins (as real mods ship them).
    for hinted in [true, false] {
        let entries = vec![
            entry("zed.wad.client", "data/mat.bin", true, mat_bin.clone()),
            entry("zed.wad.client", "data/def.bin", true, def_bin.clone()),
            entry(
                "shadercache.dx11.wad.client",
                "assets/shaders/generated/shaders/skinnedmesh/toon.vs-dx11",
                hinted,
                fake_toc3(1, 0, 0),
            ),
            entry(
                "shadercache.dx11.wad.client",
                "assets/shaders/generated/shaders/skinnedmesh/toon.vs-dx11_0",
                hinted,
                fake_bundle(128, 2),
            ),
            entry(
                "shadercache.dx11.wad.client",
                "assets/shaders/generated/shaders/skinnedmesh/toon.ps-dx11",
                hinted,
                fake_toc3(1, 1, 0),
            ),
            entry(
                "shadercache.dx11.wad.client",
                "assets/shaders/generated/shaders/skinnedmesh/toon.ps-dx11_0",
                hinted,
                fake_bundle(256, 3),
            ),
            // Legacy `.dx11` duplicates
            entry(
                "shadercache.dx11.wad.client",
                "assets/shaders/generated/shaders/skinnedmesh/toon.vs.dx11",
                hinted,
                fake_toc3(1, 0, 0),
            ),
            entry(
                "shadercache.dx11.wad.client",
                "assets/shaders/generated/shaders/skinnedmesh/toon.vs.dx11_0",
                hinted,
                fake_bundle(128, 2),
            ),
            entry(
                "shadercache.dx11.wad.client",
                "assets/shaders/generated/shaders/skinnedmesh/toon.ps.dx11",
                hinted,
                fake_toc3(1, 1, 0),
            ),
            entry(
                "shadercache.dx11.wad.client",
                "assets/shaders/generated/shaders/skinnedmesh/toon.ps.dx11_0",
                hinted,
                fake_bundle(256, 3),
            ),
        ];
        let found = extract_custom_shaders(&loaded_mod(entries), &HashSet::new(), &index).unwrap().shaders;
        assert_eq!(found.len(), 1, "hinted={hinted}");
        assert_eq!(found[0].object_path, NAME);
        assert_eq!(found[0].files.len(), 4);
        assert_eq!(found[0].claimed_entries.len(), 8, "the legacy copies too");
    }

    // Legacy-only `.dx11` mod on a `-dx11` install still works.
    let legacy_only = loaded_mod(vec![
        entry("zed.wad.client", "data/mat.bin", true, mat_bin.clone()),
        entry("zed.wad.client", "data/def.bin", true, def_bin.clone()),
        entry(
            "shadercache.dx11.wad.client",
            "assets/shaders/generated/shaders/skinnedmesh/toon.vs.dx11",
            true,
            fake_toc3(1, 0, 0),
        ),
        entry(
            "shadercache.dx11.wad.client",
            "assets/shaders/generated/shaders/skinnedmesh/toon.vs.dx11_0",
            true,
            fake_bundle(128, 2),
        ),
    ]);
    let found = extract_custom_shaders(&legacy_only, &HashSet::new(), &index).unwrap().shaders;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].files.len(), 2);
    assert_eq!(found[0].claimed_entries, [2, 3]);

    // Missing bundle `_100` when TOC declares 120 bundled shaders -> refused cleanly.
    let missing_bundle = loaded_mod(vec![
        entry("zed.wad.client", "data/mat.bin", true, mat_bin),
        entry("zed.wad.client", "data/def.bin", true, def_bin),
        entry(
            "shadercache.dx11.wad.client",
            "assets/shaders/generated/shaders/skinnedmesh/toon.ps-dx11",
            true,
            fake_toc3(120, 1, 0),
        ),
        entry(
            "shadercache.dx11.wad.client",
            "assets/shaders/generated/shaders/skinnedmesh/toon.ps-dx11_0",
            true,
            fake_bundle(256, 3),
        ),
    ]);
    let err = extract_custom_shaders(&missing_bundle, &HashSet::new(), &index).unwrap_err().to_string();
    assert!(err.contains("missing") && err.contains("_100"), "{err}");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn shared_league_and_used_shaders_are_not_spare() {
    let root = tmp_root("spare_shaders_rules");
    let def = |name: &str| {
        object(fnv1a_32(name), "CustomShaderDef", "objectPath", BinValue::String(name.as_bytes().to_vec()))
    };
    let shaders_bin = bin(&[
        def("Shaders/SkinnedMesh/TFT_Free"),
        def("Shaders/SkinnedMesh/TFT_UsedByMap"),
        def("Shaders/SkinnedMesh/TFT_UsedByChamp"),
        def("Shaders/SkinnedMesh/TFT_SharedVs"),
        def("Shaders/SkinnedMesh/League_Normal"),
    ]);
    let map_bin = bin(&[object(
        10,
        "StaticMaterialDef",
        "shader",
        BinValue::Fixed(KIND_LINK, fnv1a_32("Shaders/SkinnedMesh/TFT_UsedByMap").to_le_bytes().to_vec()),
    )]);
    let champ_bin = bin(&[object(
        11,
        "StaticMaterialDef",
        "shader",
        BinValue::Fixed(KIND_LINK, fnv1a_32("Shaders/SkinnedMesh/TFT_UsedByChamp").to_le_bytes().to_vec()),
    )]);
    let mut sc_entries: Vec<(String, u8, Vec<u8>)> = Vec::new();
    for (idx, low) in [
        "shaders/skinnedmesh/tft_free",
        "shaders/skinnedmesh/tft_usedbymap",
        "shaders/skinnedmesh/tft_usedbychamp",
        "shaders/skinnedmesh/tft_sharedvs",
        "shaders/skinnedmesh/league_normal",
    ]
    .iter()
    .enumerate()
    {
        sc_entries.push((format!("{COMPILED_PREFIX}{low}.vs-dx11"), 3, fake_toc3(1, 0, idx as u32 + 10)));
        sc_entries.push((format!("{COMPILED_PREFIX}{low}.vs-dx11_0"), 3, fake_bundle(4096, idx as u8 + 1)));
        sc_entries.push((format!("{COMPILED_PREFIX}{low}.ps-dx11"), 3, fake_toc3(1, 1, idx as u32 + 20)));
        sc_entries.push((format!("{COMPILED_PREFIX}{low}.ps-dx11_0"), 3, fake_bundle(16384, idx as u8 + 50)));
    }
    let sc_refs: Vec<(&str, u8, Vec<u8>)> = sc_entries.iter().map(|(p, t, d)| (p.as_str(), *t, d.clone())).collect();
    fake_install(
        &root,
        &[
            (SHADERS_DEF_WAD, vec![("data/shaders/shaders.bin", 3, shaders_bin.clone())]),
            // Global.wad.client mirrors `data/shaders/shaders.bin` in live League installs: a
            // catalog of `CustomShaderDef` declarations must not falsely count as a League user.
            ("DATA/FINAL/Global.wad.client", vec![("data/shaders/shaders.bin", 3, shaders_bin)]),
            (SHADER_CACHE_WAD, sc_refs),
            ("DATA/FINAL/Maps/Shipping/Map11.wad.client", vec![("data/map11.bin", 3, map_bin)]),
            ("DATA/FINAL/Champions/Ahri.wad.client", vec![("data/ahri.bin", 3, champ_bin)]),
        ],
    );
    // A chunk a League shader shares cannot be written to.
    share_chunk(
        &root,
        SHADER_CACHE_WAD,
        "assets/shaders/generated/shaders/skinnedmesh/tft_sharedvs.vs-dx11",
        "assets/shaders/generated/shaders/skinnedmesh/league_normal.vs-dx11",
    );

    let index = GameIndex::build(&root).unwrap();
    let found = find_spare_shaders(&index, "fr_FR", &[]).unwrap();
    let names: Vec<&str> = found.iter().map(|s| s.object_path.as_str()).collect();
    assert_eq!(names, ["Shaders/SkinnedMesh/TFT_Free"]);
    assert_eq!(found[0].slots.len(), 4);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rewrite_shader_object_path_preserves_object_hash_and_bipartite_assigns_distinct_hosts() {
    let orig = "Shaders/SkinnedMesh/AnimeShade";
    let host = "Shaders/SkinnedMesh/TFT_DistanceFade";
    let raw =
        bin(&[object(fnv1a_32(orig), "CustomShaderDef", "objectPath", BinValue::String(orig.as_bytes().to_vec()))]);
    let mut map = BTreeMap::new();
    map.insert(norm_path(orig), host.to_string());
    let (rewritten, count, used) = rewrite_shader_object_paths(&raw, &map).unwrap();
    assert_eq!(count, 1);
    assert_eq!(used, vec![(norm_path(orig), host.to_string())]);
    let pb = PropBin::parse(&rewritten).unwrap();
    let obj = decode_object(pb.classes[0], &pb.objects[0]).unwrap();
    // Object path_hash stays original so material links resolve unchanged.
    assert_eq!(obj.path_hash, fnv1a_32(orig));
    assert_eq!(obj.fields[0].value, BinValue::String(host.as_bytes().to_vec()));

    // Bipartite matching: small host (1 bundle) vs big host (2 bundles), two needs -> augmenting path succeeds.
    let mk_slot = |h: u64, usz: u32, csz: u32| TocEntry {
        path_hash: h,
        off: h as u32,
        csz,
        usz,
        typ: 3,
        subchunk_count: 0,
        duplicate: false,
        first_subchunk: 0,
        checksum: 1,
    };
    let k_vs = ShaderFileKey { stage: ShaderStage::Vs, bundle: None };
    let k_vs0 = ShaderFileKey { stage: ShaderStage::Vs, bundle: Some(0) };
    let k_vs100 = ShaderFileKey { stage: ShaderStage::Vs, bundle: Some(100) };
    let small_host = SpareShader {
        object_path: "Shaders/SkinnedMesh/TFT_Small".into(),
        def_hash: 1,
        separator: "-dx11".into(),
        wad_rel: SHADER_CACHE_WAD.into(),
        slots: [(k_vs, mk_slot(1, 512, 512)), (k_vs0, mk_slot(2, 8192, 4000))].into_iter().collect(),
    };
    let big_host = SpareShader {
        object_path: "Shaders/SkinnedMesh/TFT_Big".into(),
        def_hash: 2,
        separator: "-dx11".into(),
        wad_rel: SHADER_CACHE_WAD.into(),
        slots: [(k_vs, mk_slot(3, 1024, 600)), (k_vs0, mk_slot(4, 16384, 8000)), (k_vs100, mk_slot(5, 16384, 8000))]
            .into_iter()
            .collect(),
    };
    let small_toc = fake_toc3(1, 0, 0);
    let small_sz: ItemSize = PayloadSize::measure(&small_toc).into();
    let bnd_sz: ItemSize = PayloadSize::measure(&fake_bundle(256, 7)).into();
    let need_a = ShaderNeed {
        object_path: "Shaders/SkinnedMesh/A".into(),
        key: "shaders/skinnedmesh/a".into(),
        files: vec![(k_vs, small_sz), (k_vs0, bnd_sz)],
        verified_hosts: None,
    };
    let need_b = ShaderNeed {
        object_path: "Shaders/SkinnedMesh/B".into(),
        key: "shaders/skinnedmesh/b".into(),
        files: vec![(k_vs, small_sz), (k_vs0, bnd_sz), (k_vs100, bnd_sz)],
        verified_hosts: None,
    };
    let spares = [small_host.clone(), big_host.clone()];
    let assigned = solve_shader_hosts(&[("modA", &need_a), ("modB", &need_b)], &spares, &HashSet::new()).unwrap();
    assert_eq!(assigned, vec![0, 1]);
    // Same-folder host is preferred over a smaller different-folder host.
    let static_smaller = SpareShader {
        object_path: "Shaders/StaticMesh/TFT_Tiny".into(),
        def_hash: 3,
        separator: "-dx11".into(),
        wad_rel: SHADER_CACHE_WAD.into(),
        slots: [(k_vs, mk_slot(10, 512, 512)), (k_vs0, mk_slot(11, 4096, 2000))].into_iter().collect(),
    };
    let mixed_spares = [static_smaller, small_host.clone()];
    assert_eq!(solve_shader_hosts(&[("modA", &need_a)], &mixed_spares, &HashSet::new()).unwrap(), vec![1]);
    // Blocking host 0 leaves only host 1 -> two needs cannot both fit.
    let blocked: HashSet<u64> = [1].into_iter().collect();
    let none_left = solve_shader_hosts(&[("modA", &need_a), ("modB", &need_b)], &spares, &blocked).unwrap_err();
    assert!(is_size_refusal(&none_left), "fewer mods may fit: {none_left:#}");

    // Small real-world TOC3.0 slot (TFT_DistanceFade's .vs-dx11: usz=450, csz=312) fails
    // conservative fit::fit (296 B padding margin) yet fits exact fit_shader_slot_bytes + aligner.
    let tiny_slot = mk_slot(99, 450, 312);
    assert!(fit::fit(&PayloadSize::measure(&small_toc), SlotDims::from(&tiny_slot)).is_err());
    let lvl = fit_shader_slot_bytes(&small_toc, &tiny_slot).unwrap();
    let aligned =
        crate::packing::slotprep::prepare_for_slot_at_level(&small_toc, fit::PayloadKind::Generic, &tiny_slot, "", lvl)
            .unwrap();
    assert_eq!(aligned.len(), 312);
    assert_eq!(xxhash_rust::xxh3::xxh3_64(&aligned), tiny_slot.checksum);

    // Cache encode/decode round-trip.
    let encoded = KNOWN.text(&spares, "1|fp|fr_fr");
    assert_eq!(KNOWN.read(&encoded, "1|fp|fr_fr"), Some(spares.to_vec()));
    assert_eq!(KNOWN.read(&encoded, "1|other|fr_fr"), None);
}

/// A TFT shader a mod uses is not free for another mod's: used by a material's link, by a definition of
/// another object that names it, or by an edit. A list of shaders uses none of them.
#[test]
fn the_tft_shaders_a_mod_uses_are_told() {
    let slot = |h: u64| TocEntry {
        path_hash: h,
        off: h as u32,
        csz: 1,
        usz: 1,
        typ: 3,
        subchunk_count: 0,
        duplicate: false,
        first_subchunk: 0,
        checksum: 1,
    };
    let spare = |name: &str, h: u64| SpareShader {
        object_path: name.into(),
        def_hash: fnv1a_32(name),
        separator: "-dx11".into(),
        wad_rel: SHADER_CACHE_WAD.into(),
        slots: [
            (ShaderFileKey { stage: ShaderStage::Vs, bundle: None }, slot(h)),
            (ShaderFileKey { stage: ShaderStage::Vs, bundle: Some(0) }, slot(h + 1)),
        ]
        .into_iter()
        .collect(),
    };
    let (a, b) = ("Shaders/SkinnedMesh/TFT_A", "Shaders/SkinnedMesh/TFT_B");
    let spares = [spare(a, 10), spare(b, 20)];
    let def = |hash: u32, name: &str| {
        object(hash, "CustomShaderDef", "objectPath", BinValue::String(name.as_bytes().to_vec()))
    };
    let link = |name: &str| {
        object(7, "StaticMaterialDef", "shader", BinValue::Fixed(KIND_LINK, fnv1a_32(name).to_le_bytes().to_vec()))
    };
    let used = |bins: &[Vec<u8>], yaml: &str| {
        let entries = bins
            .iter()
            .enumerate()
            .map(|(i, b)| entry("zed.wad.client", &format!("data/{i}.bin"), true, b.clone()))
            .collect();
        let modules =
            if yaml.is_empty() { Vec::new() } else { crate::formats::gamedata::parse_game_data_yaml(yaml).unwrap() };
        used_by(&loaded_mod(entries), &modules, &spares)
    };
    assert_eq!(used(&[bin(&[link(a)])], ""), [10, 11]);
    assert_eq!(used(&[bin(&[link(NAME), def(5, &b.to_uppercase())])], ""), [20, 21]);
    assert_eq!(used(&[bin(&[link(b)]), bin(&[link(a)])], ""), [10, 11, 20, 21]);
    assert!(used(&[bin(&[def(fnv1a_32(a), a), def(fnv1a_32(b), b)])], "").is_empty(), "a list of shaders");
    assert!(used(&[bin(&[link(NAME)]), b"PROP\x03\0\0\0junk".to_vec()], "").is_empty());
    let edit =
        |v: &str| format!("modules:\n- target: data/a.bin\n  edits:\n  - Obj:\n      shader:\n        ref: {v}\n");
    assert_eq!(used(&[], &edit(a)), [10, 11]);
    assert_eq!(used(&[], &edit(&format!("'0x{:08x}'", fnv1a_32(b)))), [20, 21]);
    assert!(used(&[], &edit("Shaders/SkinnedMesh/Stock")).is_empty());
}
