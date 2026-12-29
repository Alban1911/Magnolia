//! Tests of the map part: splitting BINs, the slots its addons get, what it claims.

use super::claim::claim_mod_files;
use super::edit_context::collect_ref_entries;
use super::part::{addon_items, map_self_check};
use super::plan::map_label_of;
use super::split::{base_fits, move_order, object_hash, partition, slot_deficit, split_bin};
use super::*;
use crate::apply::state::tests::{cache_container, state_holding};
use crate::apply::test_support::{entry, mod_of, zstd_wad};
use crate::catalog::{Catalog, ContainerSlot, ContainerWad};
use crate::formats::propbin::{encode_object, fnv1a_32, BinField, BinObject, BinValue, KIND_LINK};
use crate::formats::wad;
use crate::game::index::GameIndex;
use crate::game::livecheck::test_support::register_catalog;
use crate::packing::fit::{fit, zstd_len, PayloadSize};
use crate::packing::pathsynth::slot_ref_path;
use crate::planning::overrides::test_support::{bin_with_refs, fake_install, noise, share_chunk, tmp_root};
use crate::planning::stack_solver::env::StackEnv;
use crate::planning::stack_solver::pool::{PoolItem, PoolPart, PoolRules, PoolSolver};
use crate::planning::stack_solver::view::PoolView;
use serde_yaml::Value as YVal;
use std::collections::HashSet;

fn obj(path: u32, class: u32, fields: Vec<BinField>) -> (u32, Vec<u8>) {
    let o = BinObject { path_hash: path, class_hash: class, fields };
    (class, encode_object(&o).unwrap())
}

fn string_field(name: u32, len: usize, seed: u8) -> BinField {
    // Pseudo-random printable bytes: compress badly, so sizes matter.
    let mut x = (seed as u32).wrapping_mul(2_654_435_761).wrapping_add(1);
    let s: Vec<u8> = (0..len)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            b'a' + ((x >> 16) % 26) as u8
        })
        .collect();
    BinField { name, value: BinValue::String(s) }
}

fn link_field(name: u32, target: u32) -> BinField {
    BinField { name, value: BinValue::Fixed(KIND_LINK, target.to_le_bytes().to_vec()) }
}

fn bin(objs: &[(u32, Vec<u8>)]) -> PropBin {
    PropBin {
        classes: objs.iter().map(|o| o.0).collect(),
        objects: objs.iter().map(|o| o.1.clone()).collect(),
        ..Default::default()
    }
}

#[test]
fn ref_entries_and_hashes() {
    let y: YVal = serde_yaml::from_str(
        "- objects:\n    '0x3328d548':\n      clone: '0x2d1cd205'\n      set:\n        a:\n          ref: 0x3328d548:0x8d39bde6\n- 'X':\n    f:\n      ref: Maps/Shipping/Map11/MapSkins/Default:mGrassTintTexture\n",
    )
    .unwrap();
    let mut out = HashSet::new();
    collect_ref_entries(&y, &mut out);
    assert!(out.contains(&0x3328d548));
    assert!(out.contains(&fnv1a_32("Maps/Shipping/Map11/MapSkins/Default")));
    assert_eq!(out.len(), 2);
    // Seven digits: a name, not a hash.
    let mut out = HashSet::new();
    collect_ref_entries(&serde_yaml::from_str("ref: '0xDEADBEE:x'").unwrap(), &mut out);
    assert_eq!(out, [fnv1a_32("0xDEADBEE")].into());
}

#[test]
fn move_order_prefers_new_unreferenced_largest() {
    let a = obj(1, 10, vec![link_field(100, 5), string_field(101, 50, 1)]); // stock, links to 5
    let b = obj(2, 10, vec![string_field(101, 400, 2)]); // stock, unreferenced, large
    let c = obj(3, 10, vec![string_field(101, 100, 3)]); // stock, unreferenced, small
    let d = obj(4, 10, vec![string_field(101, 200, 4)]); // new, unreferenced
    let e = obj(5, 10, vec![string_field(101, 900, 5)]); // new but referenced by 1
    let stock = bin(&[a.clone(), b.clone(), c.clone()]).to_bytes();
    let patched = bin(&[a, b, c, d, e]);
    let order = move_order(&stock, &patched, (1, 0));
    // new+unreferenced (4), then unreferenced stock by size (2, 3, 1), then referenced (5).
    let hashes: Vec<u32> = order.iter().map(|&i| object_hash(&patched.objects[i])).collect();
    assert_eq!(hashes, vec![4, 2, 3, 1, 5]);
}

#[test]
fn move_order_keeps_map_roots_and_offloads_vfx_first() {
    let map_container = obj(1, fnv1a_32("MapContainer"), vec![link_field(100, 2), string_field(101, 300, 1)]);
    let chunk = obj(2, fnv1a_32("MapPlaceableContainer"), vec![link_field(100, 4), string_field(101, 800, 2)]);
    let material = obj(3, fnv1a_32("StaticMaterialDef"), vec![string_field(101, 500, 3)]);
    let vfx = obj(4, fnv1a_32("VfxSystemDefinitionData"), vec![string_field(101, 200, 4)]);
    let stock = bin(&[map_container.clone(), chunk.clone(), material.clone(), vfx.clone()]).to_bytes();
    let patched = bin(&[map_container, chunk, material, vfx]);
    let order = move_order(&stock, &patched, (1, 0));
    let hashes: Vec<u32> = order.iter().map(|&i| object_hash(&patched.objects[i])).collect();
    // VFX (4) moves first despite being referenced; chunk (2) & material (3) stay behind it;
    // MapContainer (1) is dead last despite being unreferenced inside the BIN.
    assert_eq!(hashes, vec![4, 2, 3, 1]);
}

#[test]
fn split_makes_the_base_fit_and_keeps_every_object() {
    let objs: Vec<(u32, Vec<u8>)> =
        (0..40u32).map(|i| obj(1000 + i, 7, vec![string_field(1, 300 + (i as usize % 7) * 50, i as u8)])).collect();
    let stock = bin(&objs[..30]).to_bytes();
    let patched = bin(&objs);
    let pbytes = patched.to_bytes();
    // A slot sized like the stock BIN: the patched one (10 more objects) is too large.
    let usz = stock.len() as u64;
    let csz = zstd_len(&stock) + 400;
    let slot = SlotDims { typ: 3, usz, csz };
    assert!(fit(&PayloadSize::measure(&pbytes), slot).is_err());
    let dep_bound = 120;
    let (base, addon, moved) = split_bin(&stock, &pbytes, slot, dep_bound).unwrap();
    assert_eq!(moved, addon.objects.len());
    assert_eq!(base.objects.len() + addon.objects.len(), 40);
    // The 10 new objects are moved first.
    let addon_hashes: HashSet<u32> = addon.objects.iter().map(|o| object_hash(o)).collect();
    for i in 30..40u32 {
        if moved >= 10 {
            assert!(addon_hashes.contains(&(1000 + i)));
        }
    }
    // The real base, linked to a slot path of up to dep_bound bytes, aligns into the slot.
    for len in [1usize, 60, dep_bound] {
        let mut linked = base.clone();
        linked.dependencies.push(vec![b'x'; len]);
        let e = TocEntry {
            path_hash: 1,
            off: 0,
            csz: csz as u32,
            usz: usz as u32,
            typ: 3,
            subchunk_count: 0,
            duplicate: false,
            first_subchunk: 0,
            checksum: 0x1234_5678_9ABC_DEF0,
        };
        let out = prepare_for_slot(&linked.to_bytes(), PayloadKind::Prop, &e, "x.bin");
        assert!(out.is_ok(), "dep len {len}: {out:?}");
    }
    // Moving one object fewer would not fit (bisection found the smallest prefix).
    let order = move_order(&stock, &patched, slot_deficit(&pbytes, slot, dep_bound));
    let fewer: HashSet<usize> = order[..moved - 1].iter().copied().collect();
    assert!(!base_fits(&partition(&patched, &fewer).0, slot, dep_bound));
}

#[test]
fn hosts_must_load_with_the_map() {
    let root = std::env::temp_dir().join(format!("magnolia_map_hosts_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let fin = root.join("DATA").join("FINAL");
    for w in [
        "UI.fr_FR.wad.client",
        "Audio.wad.client",
        "Global.wad.client",
        "Maps/Shipping/Common.fr_FR.wad.client",
        "Maps/Shipping/Map12.fr_FR.wad.client",
        "Champions/Ahri.fr_FR.wad.client",
    ] {
        std::fs::create_dir_all(fin.join(w).parent().unwrap()).unwrap();
        std::fs::write(fin.join(w), zstd_wad(&[])).unwrap();
    }
    let index = GameIndex::build(&root).unwrap();
    let catalog = Catalog::default();
    let env = StackEnv::new(&index, &catalog, "fr_FR");
    let host_ok = |rel: &str| env.mount_rel(rel).is_some();
    // Only the replaceable mounts (loaded in every game), never a map's or a champion's WAD.
    assert!(host_ok("DATA/FINAL/UI.fr_FR.wad.client"));
    assert!(host_ok("data/final/audio.wad.client"));
    assert!(host_ok("DATA/FINAL/Maps/Shipping/Common.fr_FR.wad.client"));
    assert!(!host_ok("DATA/FINAL/Maps/Shipping/Map12.fr_FR.wad.client"));
    assert!(!host_ok("DATA/FINAL/Champions/Ahri.fr_FR.wad.client"));
    assert!(!host_ok("DATA/FINAL/Global.wad.client"));
    assert_eq!(map_label_of("DATA/FINAL/Maps/Shipping/Map12.wad.client"), "Map12");
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn host_slots_follow_the_collision_policy() {
    let root = std::env::temp_dir().join(format!("magnolia_map_host_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let fin = root.join("DATA").join("FINAL");
    std::fs::create_dir_all(fin.join("Champions")).unwrap();
    // Container slots: 0 touched, 1 used, 2 in Global (forbidden), 3 in Ahri (champion), 4 free.
    let paths: Vec<String> = (0..5).map(|i| format!("assets/synth/slot{i}.bin")).collect();
    let hashes: Vec<u64> = paths.iter().map(|p| wad::path_hash(p)).collect();
    let payload = |i: usize| -> Vec<u8> {
        let mut x = 7u32 + i as u32;
        (0..60_000)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                b'a' + ((x >> 16) % 16) as u8
            })
            .collect()
    };
    let container = zstd_wad(&(0..5).map(|i| (hashes[i], payload(i))).collect::<Vec<_>>());
    let toc = wad::Toc::parse(&container).unwrap();
    // The live mount = the container, with slot 0's chunk changed by someone.
    let mut live = container.clone();
    let e0 = *toc.get(hashes[0]).unwrap();
    live[e0.off as usize] ^= 0xFF;
    std::fs::write(fin.join("UI.fr_FR.wad.client"), &live).unwrap();
    std::fs::write(fin.join("Global.wad.client"), zstd_wad(&[(hashes[2], payload(2))])).unwrap();
    std::fs::write(fin.join("Audio.wad.client"), zstd_wad(&[])).unwrap();
    std::fs::write(fin.join("Champions/Ahri.wad.client"), zstd_wad(&[(hashes[3], payload(3))])).unwrap();
    let index = GameIndex::build(&root).unwrap();
    let slots: Vec<ContainerSlot> = (0..5)
        .map(|i| {
            let e = toc.get(hashes[i]).unwrap();
            ContainerSlot {
                p: paths[i].clone(),
                h: format!("{:016x}", hashes[i]),
                t: 3,
                u: e.usz as u64,
                c: e.csz as u64,
            }
        })
        .collect();
    let cw = ContainerWad {
        id: "map-host-synth".into(),
        patch: "0.0".into(),
        wad_path: "Synth.wad.client".into(),
        size_bytes: container.len() as u64,
        slots: slots.clone(),
        ..Default::default()
    };
    cache_container(&root, &cw, &container);
    let offset = |i: usize| toc.get(hashes[i]).unwrap().off;
    let ui = "DATA/FINAL/UI.fr_FR.wad.client";
    let mut st = state_holding(&root, &[ui]);
    st.replaced_wads[0].container_id = cw.id.clone();
    st.replaced_wads[0].used_offsets.push(offset(1));
    let addon = bin(&[obj(77, 7, vec![string_field(1, 500, 3)])]).to_bytes();
    let split = SplitBin {
        target: StockTarget { wad_rel: String::new(), entry: e0, aliases: vec![] },
        label: "x".into(),
        base: PropBin::default(),
        addon,
        moved: 1,
    };
    let items: Vec<PoolItem> = addon_items(std::slice::from_ref(&split))
        .into_iter()
        .map(|(key, a)| PoolItem {
            key,
            label: "x (addon)".into(),
            size: a.size.into(),
            raw_allowed: false,
            splittable: false,
            short_link: false,
        })
        .collect();
    // The first layout, else `(slots needed, slots there are)`; and why no container can be used.
    let solve = |env: &StackEnv| {
        let rules = env.without_mounts(&HashSet::new());
        let parts = [PoolPart { items: &items, mounts: 0b111 }];
        let solver = PoolSolver::new(env.catalog, &rules, &parts);
        let mut layouts = solver.layouts();
        let first = layouts.next().ok_or_else(|| layouts.shortage().map(|s| (s.needed, s.available)));
        (first, solver.all_refused())
    };
    // The mod joins the container that is mounted already.
    let cat = Catalog { wads: vec![cw.clone()], ..Default::default() };
    let env = StackEnv::with_active(&index, &cat, "fr_FR", Some(&st), &root).unwrap();
    let l = solve(&env).0.unwrap();
    assert_eq!(l.slots, vec![vec![Some((0, 4))]], "the free, untouched, unused slot");
    assert!(l.spare[0].is_empty(), "no other slot of it is usable: {:?}", l.spare);
    let rules = env.without_mounts(&HashSet::new());
    assert_eq!(rules.mounts()[l.mounts[0].0].rel, ui);
    // The chosen slot really takes the addon.
    assert!(prepare_for_slot(&split.addon, PayloadKind::Prop, toc.get(hashes[4]).unwrap(), &paths[4]).is_ok());
    // Slots shared with a live file (Global, a champion) are never used: nothing is left.
    st.replaced_wads[0].used_offsets.push(offset(4));
    let env = StackEnv::with_active(&index, &cat, "fr_FR", Some(&st), &root).unwrap();
    assert_eq!(solve(&env).0.err().unwrap(), Some((1, 0)));

    // Fresh container choice: only containers valid at the mount (one consistent with every
    // live WAD), only free slots. UI.fr_FR back to stock first: a container mounted there (by
    // another tool, as the catalog below would detect it) is co-mounted with the new one and
    // holds every slot.
    std::fs::write(fin.join("UI.fr_FR.wad.client"), zstd_wad(&[])).unwrap();
    std::fs::write(fin.join("Global.wad.client"), zstd_wad(&[(hashes[2], b"g".to_vec())])).unwrap();
    let index = GameIndex::build(&root).unwrap();
    let clean = ContainerWad { id: "map-test-clean".into(), slots: vec![slots[4].clone()], ..cw.clone() };
    let dirty =
        ContainerWad { id: "map-test-dirty".into(), slots: vec![slots[2].clone(), slots[4].clone()], ..cw.clone() };
    let cat = Catalog { wads: vec![dirty.clone(), clean], ..Default::default() };
    // `dirty` holds a Global path with another checksum: invalid everywhere.
    register_catalog(&cat);
    let env = StackEnv::new(&index, &cat, "fr_FR");
    let l = solve(&env).0.unwrap();
    assert_eq!(cat.wads[l.mounts[0].1].id, "map-test-clean");
    // Without it: refused, and the refusal says why the other one cannot be used.
    let cat = Catalog { wads: vec![dirty], ..Default::default() };
    let env = StackEnv::new(&index, &cat, "fr_FR");
    let (layout, why) = solve(&env);
    let why = why.unwrap_or_default();
    assert!(layout.is_err());
    assert!(why.contains("Inconsistent"), "{why}");
    std::fs::remove_dir_all(&root).ok();
}

/// The map part checks what it is about to write. An edited materials
/// BIN naming a stock texture and a texture the part writes in place passes; when that
/// texture's new content is not a texture, or a split base links an addon slot the host does
/// not hold, the apply is refused before anything is written.
#[test]
fn map_self_check_runs_on_every_written_bin() {
    let root = tmp_root("map_selfcheck");
    let (stock_tex, new_tex, mat) =
        ("assets/maps/a/ground.tex", "assets/maps/a/grass.dds", "data/maps/a/materials.bin");
    let map11 = "DATA/FINAL/Maps/Shipping/Map11.wad.client";
    fake_install(
        &root,
        &[(
            map11,
            vec![
                (stock_tex, 3, noise(b"TEX\0", 500, 1)),
                (new_tex, 3, noise(b"DDS ", 500, 2)),
                (mat, 3, bin_with_refs(&[stock_tex], true)),
            ],
        )],
    );
    let index = GameIndex::build(&root).unwrap();
    let toc = index.toc(map11).unwrap();
    let target = |p: &str| StockTarget {
        wad_rel: map11.to_string(),
        entry: *toc.get(wad::path_hash(p)).unwrap(),
        aliases: vec![wad::path_hash(p)],
    };
    let edited = bin_with_refs(&[stock_tex, new_tex], true);
    let write = |p: &str, data: Vec<u8>| InPlaceWrite {
        target: target(p),
        label: p.to_string(),
        payload: Cow::Owned(data),
        aligned: None,
    };
    let plan_with = |grass: Vec<u8>| MapPlan {
        label: "Map11".into(),
        in_place: vec![write(mat, edited.clone()), write(new_tex, grass)],
        splits: Vec::new(),
        warnings: Vec::new(),
        dep_bound: 0,
    };
    let view = PoolView::new(Vec::new(), []);
    map_self_check(&plan_with(noise(b"DDS ", 400, 3)), &[], &[], &view, &index).unwrap();
    let e = map_self_check(&plan_with(noise(b"BKHD", 400, 3)), &[], &[], &view, &index).unwrap_err().to_string();
    assert!(e.contains("does not decode as .dds"), "{e}");
    // A split: the base links its addon through a synthesized path the host must hold.
    let link = slot_ref_path(0x1234_5678_9abc_def0, ".bin").unwrap();
    let mut base = PropBin::parse(&bin_with_refs(&[stock_tex], true)).unwrap();
    base.dependencies.push(link.as_bytes().to_vec());
    let split =
        |addon: Vec<u8>| SplitBin { target: target(mat), label: mat.to_string(), base: base.clone(), addon, moved: 1 };
    let plan = |addon: Vec<u8>| MapPlan {
        label: "Map11".into(),
        in_place: Vec::new(),
        splits: vec![split(addon)],
        warnings: Vec::new(),
        dep_bound: 200,
    };
    let host = [wad::path_hash(&link)];
    map_self_check(&plan(bin_with_refs(&[new_tex], true)), &[base.to_bytes()], &host, &view, &index).unwrap();
    // The host slot holds something that is not a BIN.
    let e = map_self_check(&plan(noise(b"DDS ", 300, 5)), &[base.to_bytes()], &host, &view, &index)
        .unwrap_err()
        .to_string();
    assert!(e.contains("UNHANDLED: internal self-check failed") && e.contains(".bin"), "{e}");
    // The base links a slot the addon is not in.
    let e = map_self_check(&plan(bin_with_refs(&[new_tex], true)), &[base.to_bytes()], &[host[0] ^ 1], &view, &index)
        .unwrap_err()
        .to_string();
    assert!(e.contains("UNHANDLED: internal self-check failed"), "{e}");
    std::fs::remove_dir_all(&root).ok();
}

/// Two paths of a map WAD stored in one chunk. Two different files for them cannot be placed; one that is
/// shipped as it is in the game asks for nothing, and the other is written (with a warning).
#[test]
fn a_file_shipped_as_it_is_never_conflicts_with_a_changed_one() {
    let root = tmp_root("map_same_alias");
    let (a, b) = ("assets/maps/a/one.dds", "assets/maps/a/two.dds");
    let map11 = "DATA/FINAL/Maps/Shipping/Map11.wad.client";
    let stock = noise(b"DDS ", 1000, 1);
    fake_install(&root, &[(map11, vec![(a, 3, stock.clone()), (b, 3, noise(b"DDS ", 1000, 2))])]);
    share_chunk(&root, map11, a, b);
    let index = GameIndex::build(&root).unwrap();
    let claims = |second: Vec<u8>| {
        let file = |p: &str, data: Vec<u8>| entry("map11.wad.client", p, data);
        let m = mod_of(vec![file(a, noise(b"DDS ", 900, 9)), file(b, second)]);
        let c = claim_mod_files(&m, &index, &[], &HashSet::new()).unwrap();
        (c.errors.len(), c.writes.len(), c.claimed_entries, c.warnings)
    };
    let (errors, writes, claimed, warnings) = claims(stock);
    assert_eq!((errors, writes, claimed), (0, 1, vec![0, 1]));
    assert!(warnings.len() == 1 && warnings[0].contains("changes them too"), "{warnings:?}");
    assert_eq!(claims(noise(b"DDS ", 900, 10)).0, 1);
    std::fs::remove_dir_all(&root).ok();
}
