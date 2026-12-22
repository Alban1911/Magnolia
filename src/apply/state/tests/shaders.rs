//! Mods with custom shaders, on a fake install: skins, map and other mods, two together or one after the
//! other, put back from their record, removed and restored.

use super::support::*;
use crate::apply::shaders::NO_SLOT;
use crate::apply::state::*;
use crate::files::norm_path;
use crate::formats::propbin::{
    decode_object, encode_object, fnv1a_32, BinField, BinObject, BinValue, PropBin, KIND_LINK,
};
use crate::formats::wad;
use crate::planning::overrides::test_support::noise;
use crate::planning::own_shader::{SHADERS_DEF_WAD, SHADER_CACHE_WAD};
use crate::planning::stack_solver::pool::is_size_refusal;
use crate::planning::stack_solver::{check_sizes, ModConditions};
use crate::planning::test_support::{fake_bundle, fake_toc3};
use std::fs;

const HOST_A: &str = "Shaders/SkinnedMesh/TFT_HostA";
const HOST_B: &str = "Shaders/SkinnedMesh/TFT_HostB";
/// A shader of the game League itself uses.
const LEAGUE_SHADER: &str = "Shaders/SkinnedMesh/LeagueNormal";
const ZED: &str = "DATA/FINAL/Champions/Zed.wad.client";
const UI: &str = "DATA/FINAL/UI.wad.client";
const MAP11: &str = "DATA/FINAL/Maps/Shipping/Map11.wad.client";
/// The UI BIN the mods without a skin change.
const UI_BIN: &str = "data/ux/generic_shader.bin";

fn skin_bin(champ: &str) -> String {
    format!("data/characters/{champ}/skins/skin0.bin")
}

fn shader_def_obj(name: &str) -> BinObject {
    BinObject {
        path_hash: fnv1a_32(name),
        class_hash: fnv1a_32("CustomShaderDef"),
        fields: vec![BinField { name: fnv1a_32("objectPath"), value: BinValue::String(name.as_bytes().to_vec()) }],
    }
}

fn material_link_obj(id: u32, shader_name: &str) -> BinObject {
    BinObject {
        path_hash: id,
        class_hash: fnv1a_32("StaticMaterialDef"),
        fields: vec![BinField {
            name: fnv1a_32("shader"),
            value: BinValue::Fixed(KIND_LINK, fnv1a_32(shader_name).to_le_bytes().to_vec()),
        }],
    }
}

fn prop_bin(deps: &[&str], objects: &[BinObject], dummy_bytes: usize) -> Vec<u8> {
    let mut pb = PropBin {
        version: 3,
        dependencies: deps.iter().map(|s| s.as_bytes().to_vec()).collect(),
        classes: objects.iter().map(|o| o.class_hash).collect(),
        objects: objects.iter().map(|o| encode_object(o).unwrap()).collect(),
        ..Default::default()
    };
    if dummy_bytes > 0 {
        pb.append_dummy(dummy_bytes, 11).unwrap();
    }
    pb.to_bytes()
}

/// The files of the shader `object_path`; `include_legacy_twins`: also under the names older clients read.
fn compiled_files(object_path: &str, seed: u8, include_legacy_twins: bool) -> Vec<(String, Vec<u8>)> {
    let low = norm_path(object_path);
    let vs_toc = fake_toc3(1, 0, 0);
    let ps_toc = fake_toc3(1, 1, 0);
    let vs_bnd = fake_bundle(1800, seed);
    let ps_bnd = fake_bundle(4200, seed.wrapping_add(1));
    let mut out = vec![
        (format!("assets/shaders/generated/{low}.vs-dx11"), vs_toc.clone()),
        (format!("assets/shaders/generated/{low}.vs-dx11_0"), vs_bnd.clone()),
        (format!("assets/shaders/generated/{low}.ps-dx11"), ps_toc.clone()),
        (format!("assets/shaders/generated/{low}.ps-dx11_0"), ps_bnd.clone()),
    ];
    if include_legacy_twins {
        out.push((format!("assets/shaders/generated/{low}.vs.dx11"), vs_toc));
        out.push((format!("assets/shaders/generated/{low}.vs.dx11_0"), vs_bnd));
        out.push((format!("assets/shaders/generated/{low}.ps.dx11"), ps_toc));
        out.push((format!("assets/shaders/generated/{low}.ps.dx11_0"), ps_bnd));
    }
    out
}

/// One container of `slots` slots for the files of the mods.
fn container(slots: usize) -> [(String, Files); 1] {
    let slot = |i| (format!("assets/cont/slot_{i}.dds"), 3, noise(b"DDS ", 40_000, 500 + i as u32));
    [("cont0.wad.client".into(), (0..slots).map(slot).collect())]
}

/// What the tests ask of mods with shaders.
impl Stage {
    /// An install with two shaders only TFT uses (`HOST_A`, `HOST_B`) and one of League.
    fn with_shaders(name: &str) -> Stage {
        let shaders = [HOST_A, HOST_B, LEAGUE_SHADER];
        let mut cache: Files = Vec::new();
        for (i, sh) in shaders.iter().enumerate() {
            let low = norm_path(sh);
            // Large enough for the mods' shaders; `HOST_A` is the smaller one, so it is taken first.
            let scale = if i == 0 { 1 } else { 2 };
            let mut file = |suffix, data| cache.push((format!("assets/shaders/generated/{low}.{suffix}"), 3, data));
            file("vs-dx11", fake_toc3(1, 0, 20 * scale));
            file("vs-dx11_0", fake_bundle(8000 * scale as usize, 10 + i as u8));
            file("ps-dx11", fake_toc3(1, 1, 20 * scale));
            file("ps-dx11_0", fake_bundle(14000 * scale as usize, 30 + i as u8));
        }
        let using = |ids: &[u32], filler| {
            let objects: Vec<BinObject> = ids.iter().map(|&id| material_link_obj(id, LEAGUE_SHADER)).collect();
            prop_bin(&[], &objects, filler)
        };
        let wads: Vec<(&str, Files)> = vec![
            (
                SHADERS_DEF_WAD,
                vec![("data/shaders/shaders.bin".into(), 3, prop_bin(&[], &shaders.map(shader_def_obj), 0))],
            ),
            (SHADER_CACHE_WAD, cache),
            (ZED, vec![(skin_bin("zed"), 3, using(&[1], 600))]),
            ("DATA/FINAL/Champions/Ahri.wad.client", vec![(skin_bin("ahri"), 3, using(&[2], 600))]),
            (UI, vec![(UI_BIN.into(), 3, using(&[3], 800))]),
            (
                MAP11,
                vec![
                    ("data/maps/target.bin".into(), 3, using(&[1, 5], 3000)),
                    ("data/maps/materials.bin".into(), 3, using(&[2], 6000)),
                ],
            ),
        ];
        Stage::with(name, wads, &container(10))
    }

    /// Pack mod `m`: `files`, and the compiled files of a shader.
    fn pack_with_shader(
        &self,
        m: &str,
        game_data: Option<&str>,
        mut files: Vec<(&str, String, Vec<u8>)>,
        compiled: &[(String, Vec<u8>)],
    ) {
        files.extend(compiled.iter().map(|(p, d)| (SHADER_CACHE_WAD, p.clone(), d.clone())));
        self.pack(m, game_data, &files);
    }

    /// Pack mod `m`, a skin of `champ` with a shader of its own, which a BIN the skin's depends on
    /// defines; returns its compiled files.
    fn pack_skin(&self, m: &str, champ: &str, shader: &str, seed: u8, legacy: bool) -> Vec<(String, Vec<u8>)> {
        let wad = format!("{champ}.wad.client");
        let dep = format!("data/custom/{champ}_shader.bin");
        let skin = prop_bin(&[&dep], &[material_link_obj(0x42, shader)], 700);
        let definition = prop_bin(&[], &[shader_def_obj(shader)], 0);
        let compiled = compiled_files(shader, seed, legacy);
        self.pack_with_shader(m, None, vec![(&wad, skin_bin(champ), skin), (&wad, dep, definition)], &compiled);
        compiled
    }

    /// Pack mod `m`, a skin of `champ` whose material uses the shader `shader`, which it does not bring.
    fn pack_skin_using(&self, m: &str, champ: &str, shader: &str, define: bool) {
        let mut objects = vec![material_link_obj(0x77, shader)];
        objects.extend(define.then(|| shader_def_obj(shader)));
        let wad = format!("{champ}.wad.client");
        self.pack(m, None, &[(&wad, skin_bin(champ), prop_bin(&[], &objects, 500))]);
    }

    /// Pack mod `m`, a UI file that defines and uses the shader `shader`, and uses `others` too; returns
    /// its compiled files.
    fn pack_ui(&self, m: &str, shader: &str, others: &[&str], filler: usize) -> Vec<(String, Vec<u8>)> {
        let mut objects = vec![material_link_obj(0x99, shader), shader_def_obj(shader)];
        objects.extend(others.iter().enumerate().map(|(i, u)| material_link_obj(0xA0 + i as u32, u)));
        let compiled = compiled_files(shader, 31, false);
        self.pack_with_shader(m, None, vec![(UI, UI_BIN.into(), prop_bin(&[], &objects, filler))], &compiled);
        compiled
    }

    /// The game reads `compiled` for the shader `host`.
    fn assert_shader_installed(&self, host: &str, compiled: &[(String, Vec<u8>)]) {
        for (path, expected) in compiled {
            // The game reads the `-dx11` files only: nothing else is written.
            let Some((_, suffix)) = path.rsplit_once('.').filter(|(_, s)| s.contains("-dx11")) else { continue };
            let target = format!("assets/shaders/generated/{}.{suffix}", norm_path(host));
            let decoded = self.read(SHADER_CACHE_WAD, wad::path_hash(&target)).expect("host shader slot");
            assert!(decoded.starts_with(expected), "{target}: payload prefix mismatch");
            assert!(decoded[expected.len()..].iter().all(|&b| b == 0), "{target}: non-zero trailing padding");
        }
    }

    /// The stock shader the applied mod `m` put its own in.
    fn host(&self, m: &str) -> String {
        shader_hosts(&self.record(m).directives, "shaders")[0].1.clone()
    }

    /// The BIN `pb` depends on, wherever it was put.
    fn dependency(&self, pb: &PropBin) -> Vec<u8> {
        assert_eq!(pb.dependencies.len(), 1);
        let hash = wad::path_hash(&String::from_utf8_lossy(&pb.dependencies[0]));
        self.read_everywhere(hash).into_iter().next().expect("the BIN it depends on").1
    }

    /// The shader the installed BIN `file` of `rel` defines, itself or in the BIN it points to.
    fn shader_defined_in(&self, rel: &str, file: &str) -> Option<(u32, String)> {
        let now = self.read(rel, wad::path_hash(file)).unwrap();
        find_shader_def_in_bin(&now)
            .or_else(|| find_shader_def_in_bin(&self.dependency(&PropBin::parse(&now).unwrap())))
    }
}

/// `(shader of the mod, stock shader it goes in)` of the part `part`.
fn shader_hosts(d: &ModDirectives, part: &str) -> Vec<(String, String)> {
    d.parts.iter().find(|p| p.part == part).unwrap().directives.shaders.clone()
}

fn part_keys(c: &ModConditions) -> Vec<String> {
    c.parts.iter().map(|p| p.kind.key()).collect()
}

fn find_shader_def_in_bin(bytes: &[u8]) -> Option<(u32, String)> {
    let pb = PropBin::parse(bytes).ok()?;
    let cls = fnv1a_32("CustomShaderDef");
    let field = fnv1a_32("objectPath");
    for (c, blob) in pb.classes.iter().zip(&pb.objects) {
        if *c != cls {
            continue;
        }
        let obj = decode_object(*c, blob).ok()?;
        for f in obj.fields {
            if f.name == field {
                if let BinValue::String(s) = f.value {
                    return Some((obj.path_hash, String::from_utf8_lossy(&s).into_owned()));
                }
            }
        }
    }
    None
}

#[test]
fn skin_mod_with_custom_shader_applies_replays_and_restores() {
    let s = Stage::with_shaders("skin_shader_e2e");
    let shader = "Shaders/SkinnedMesh/AnimeShade";
    let compiled = s.pack_skin("zed", "zed", shader, 5, true);
    assert_eq!(part_keys(&s.needs("zed").unwrap()), ["skin:zed", "shaders"]);

    let (sol, _) = s.apply(&["zed"]).unwrap();
    let directives = sol.plans[0].directives();
    let hosts = shader_hosts(&directives, "shaders");
    let [(key, host)] = &hosts[..] else { panic!("one shader: {hosts:?}") };
    assert_eq!(*key, norm_path(shader));
    assert!(host.contains("TFT_Host"), "unexpected host: {host}");
    assert_eq!(shader_hosts(&directives, "skin:zed"), hosts);
    s.assert_shader_installed(host, &compiled);

    // skin0.bin -> the mod's skin0.bin -> the BIN that defines the shader, under its new name.
    let stub = PropBin::parse(&s.read(ZED, wad::path_hash(&skin_bin("zed"))).unwrap()).unwrap();
    let skin = PropBin::parse(&s.dependency(&stub)).unwrap();
    let (object, path) = find_shader_def_in_bin(&s.dependency(&skin)).expect("CustomShaderDef in the hosted BIN");
    assert_eq!(object, fnv1a_32(shader), "the object keeps its hash");
    assert_eq!(path, *host, "objectPath names the host");

    s.restore();
    // It goes back into the slots recorded for it.
    s.put_back("zed", &directives, true).unwrap();
}

#[test]
fn two_custom_shader_mods_stack_and_remove_independently() {
    let s = Stage::with_shaders("shader_stack_e2e");
    let zed = s.pack_skin("zed", "zed", "Shaders/SkinnedMesh/AnimeShade", 11, false);
    let ahri = s.pack_skin("ahri", "ahri", "Shaders/SkinnedMesh/CelShade", 23, false);

    s.apply(&["zed", "ahri"]).unwrap();
    let zed_host = s.host("zed");
    assert_ne!(zed_host, s.host("ahri"), "each mod gets a shader of its own");
    s.assert_shader_installed(&zed_host, &zed);
    s.assert_shader_installed(&s.host("ahri"), &ahri);

    // Without Zed, Ahri's shader stays, and Zed's slots hold the stock files again.
    assert!(s.remove("zed"));
    s.assert_shader_installed(&s.host("ahri"), &ahri);
    let stock = &s.stock[&s.fk.game.join(SHADER_CACHE_WAD)];
    let toc = wad::Toc::parse(stock).unwrap();
    let vs = format!("assets/shaders/generated/{}.vs-dx11", norm_path(&zed_host));
    let e = toc.get(wad::path_hash(&vs)).unwrap();
    let now = fs::read(s.fk.game.join(SHADER_CACHE_WAD)).unwrap();
    assert_eq!(chunk_of(&now, e), chunk_of(stock, e));
    s.restore();

    // One after the other.
    s.add(&["zed"]).unwrap();
    s.add(&["ahri"]).unwrap();
    assert_ne!(s.host("zed"), s.host("ahri"), "a shader an active mod holds is not free");
    s.assert_shader_installed(&s.host("zed"), &zed);
    s.assert_shader_installed(&s.host("ahri"), &ahri);
    s.restore();
}

#[test]
fn generic_mod_with_custom_shader_rewrites_and_restores() {
    let s = Stage::with_shaders("generic_shader_e2e");
    let shader = "Shaders/SkinnedMesh/GenericToon";
    let compiled = s.pack_ui("gen", shader, &[], 500);
    assert_eq!(part_keys(&s.needs("gen").unwrap()), ["shaders", "generic"]);
    s.apply(&["gen"]).unwrap();
    s.assert_shader_installed(&s.host("gen"), &compiled);
    assert_eq!(s.shader_defined_in(UI, UI_BIN), Some((fnv1a_32(shader), s.host("gen"))));
    s.restore();
}

/// Map11 holds a copy of a sub-character's skin BIN: the skin changes both, whether or not the mod ships
/// the copy too.
#[test]
fn subcharacter_skin_bin_duplicated_in_map_wad_is_patched_in_both_wads() {
    let bin = |id, filler| prop_bin(&[], &[material_link_obj(id, LEAGUE_SHADER)], filler);
    let shadow = skin_bin("zedshadow");
    let wads: Vec<(&str, Files)> = vec![
        (ZED, vec![(skin_bin("zed"), 3, bin(1, 600)), (shadow.clone(), 3, bin(2, 600))]),
        (MAP11, vec![(shadow.clone(), 3, bin(2, 600))]),
    ];
    let s = Stage::with("zedshadow_map11_mirror", wads, &container(6));
    // Larger than the stock slots: hosted, with a stub in each.
    let files = [
        (ZED, skin_bin("zed"), bin(0x11, 900)),
        (ZED, shadow.clone(), bin(0x22, 900)),
        (MAP11, shadow.clone(), bin(0x22, 900)),
    ];
    for count in [2, 3] {
        s.pack("zed", None, &files[..count]);
        let (_, outs) = s.apply(&["zed"]).unwrap();
        let hash = wad::path_hash(&shadow);
        assert!(outs[0].stock_writes.contains(&(norm_path(MAP11), hash)));
        let stub = |rel: &str| PropBin::parse(&s.read(rel, hash).unwrap()).unwrap();
        assert_eq!(stub(ZED).dependencies.len(), 1);
        assert_eq!(stub(ZED).dependencies, stub(MAP11).dependencies);
        s.restore();
    }
}

/// A TFT shader another mod's material uses keeps its files, whichever mod comes first.
#[test]
fn a_shader_another_mod_uses_is_not_overwritten() {
    let s = Stage::with_shaders("shader_in_use");
    let compiled = s.pack_skin("zed", "zed", "Shaders/SkinnedMesh/AnimeShade", 5, false);
    s.pack_skin_using("ahri", "ahri", HOST_A, false);
    assert_eq!(s.needs("ahri").unwrap().spare_used.len(), 4, "the files of the shader it uses");
    assert!(s.needs("zed").unwrap().spare_used.is_empty());

    // Together, and Zed next to Ahri: HostA would be taken first, were it free.
    s.apply(&["zed", "ahri"]).unwrap();
    assert_eq!(s.host("zed"), HOST_B);
    s.assert_shader_installed(HOST_B, &compiled);
    s.restore();
    s.add(&["ahri"]).unwrap();
    s.add(&["zed"]).unwrap();
    assert_eq!(s.host("zed"), HOST_B);
    s.restore();

    // Zed alone takes HostA. Ahri then does not go next to it as it is: the stack is planned again.
    s.add(&["zed"]).unwrap();
    assert_eq!(s.host("zed"), HOST_A);
    let err = s.add(&["ahri"]).unwrap_err().to_string();
    assert!(err.contains("the new mods use themselves"), "{err}");
    s.restore();
}

/// A mod does not put its shader in one it uses itself, and is refused when no other is left.
#[test]
fn a_mod_keeps_the_tft_shaders_it_uses_itself() {
    let s = Stage::with_shaders("shader_own_use");
    let shader = "Shaders/SkinnedMesh/AnimeShade";
    s.pack_ui("one", shader, &[HOST_A], 100);
    s.add(&["one"]).unwrap();
    assert_eq!(s.host("one"), HOST_B);
    s.restore();
    s.pack_ui("both", shader, &[HOST_A, HOST_B], 100);
    let err = format!("{:#}", s.needs("both").unwrap_err());
    assert!(err.contains(NO_SLOT), "{err}");
    s.assert_stock();
}

/// A map mod with `game_data.yaml` whose materials define the shader: they get its new name too, though
/// they would fit their own slot as they are. Not when the edits change that very BIN.
#[test]
fn map_materials_that_define_a_shader_are_rewritten() {
    let s = Stage::with_shaders("shader_map");
    let shader = "Shaders/SkinnedMesh/MapToon";
    let materials = "data/maps/materials.bin";
    let compiled = compiled_files(shader, 9, false);
    let pack = |m: &str, target: &str, object: &str| {
        let yaml =
            format!("modules:\n- target: {target}\n  edits:\n  - objects:\n      '{object}':\n        remove: true\n");
        let bin = prop_bin(&[], &[material_link_obj(2, shader), shader_def_obj(shader)], 100);
        s.pack_with_shader(m, Some(&yaml), vec![(MAP11, materials.into(), bin)], &compiled);
    };
    pack("map", "data/maps/target.bin", "0x00000005");
    assert_eq!(part_keys(&s.needs("map").unwrap()), ["game_data:map", "shaders", "generic"]);
    s.add(&["map"]).unwrap();
    s.assert_shader_installed(&s.host("map"), &compiled);
    assert_eq!(s.shader_defined_in(MAP11, materials), Some((fnv1a_32(shader), s.host("map"))));
    s.restore();

    pack("edited", materials, "0x00000002");
    let err = format!("{:#}", s.needs("edited").unwrap_err()).to_ascii_lowercase();
    let want = format!("custom shader '{shader}' is defined in map11.wad.client:{materials}").to_ascii_lowercase();
    assert!(err.contains(&want), "{err}");
}

/// A mod that uses a shader nobody has the files of is installed with a note; one more shader than there
/// are slots is a matter of room.
#[test]
fn missing_files_are_noted_and_too_many_shaders_are_a_matter_of_room() {
    let s = Stage::with_shaders("shader_notes");
    s.pack_skin_using("ghost", "zed", "Shaders/SkinnedMesh/Ghost", true);
    let c = s.needs("ghost").unwrap();
    assert!(c.warnings.iter().any(|w| w.contains("a shader it doesn't include (Ghost)")), "{:?}", c.warnings);

    s.pack_skin("zed", "zed", "Shaders/SkinnedMesh/AnimeShade", 5, false);
    s.pack_skin("ahri", "ahri", "Shaders/SkinnedMesh/AnimeShade", 7, false);
    s.pack_ui("third", "Shaders/SkinnedMesh/C", &[], 100);
    let index = s.index();
    let env = s.env(&index);
    let all = s.conditions(&["zed", "ahri", "third"], &env).unwrap();
    let err = check_sizes(&all, &env).unwrap_err();
    assert!(is_size_refusal(&err), "{err:#}");
    check_sizes(&all[..2], &env).unwrap();
}
