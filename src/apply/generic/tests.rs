//! Tests of the file-override part on made-up installs.

use super::*;
use crate::apply::state::{ModDirectives, PartDirectives};
use crate::apply::test_support::{entry, mod_of};
use crate::formats::propbin::PropBin;
use crate::formats::wad;
use crate::game::livecheck::test_support::register_catalog;
use crate::planning::overrides::test_support::{bin_with_refs, fake_install, noise, tmp_root};
use crate::planning::stack_solver::env::StackEnv;
use crate::planning::stack_solver::pool::is_size_refusal;
use crate::planning::stack_solver::test_support::{view_of, view_where};
use crate::planning::stack_solver::view::PoolCont;

/// A mod holding `files` of `ui.wad.client`.
fn ui_mod(files: Vec<(&str, Vec<u8>)>) -> LoadedMod {
    mod_of(files.into_iter().map(|(path, data)| entry("ui.wad.client", path, data)).collect())
}

#[test]
fn two_containers_when_no_single_one_takes_the_plan() {
    // A large incompressible file needs a raw slot, a long mod BIN a large type-3 slot: no single
    // container has both, the pair does (and every reference goes through a synthesized path).
    let root = tmp_root("gen_pair");
    let tex = "assets/ux/big.dds";
    let bin = "data/ux/new.bin";
    let refs = bin_with_refs(&[tex], true);
    fake_install(
        &root,
        &[
            (
                "DATA/FINAL/UI.wad.client",
                vec![("data/ux/root.bin", 3, refs.clone()), (tex, 3, noise(b"DDS ", 2000, 1))],
            ),
            ("DATA/FINAL/Audio.wad.client", vec![]),
            ("DATA/FINAL/Maps/Shipping/Common.fr_FR.wad.client", vec![]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let slot = |p: &str, t: u8, u: u64, c: u64| ContainerSlot {
        p: p.to_string(),
        h: format!("{:016x}", wad::path_hash(p)),
        t,
        u,
        c,
    };
    let cw = |id: &str, slots: Vec<ContainerSlot>| ContainerWad {
        id: id.into(),
        patch: "1.0".into(),
        wad_path: format!("{id}.wad.client"),
        size_bytes: 1,
        slots,
        ..Default::default()
    };
    let cat = Catalog {
        wads: vec![
            cw("gen-pair-raw", vec![slot("assets/r/raw.wpk", 0, 200_000, 200_000)]),
            cw(
                "gen-pair-t3",
                vec![slot("assets/s/a.bin", 3, 40_000, 30_000), slot("assets/s/b.bin", 3, 40_000, 30_000)],
            ),
        ],
        ..Default::default()
    };
    register_catalog(&cat);
    let env = StackEnv::new(&gi, &cat, "fr_FR");
    // The mod: an oversized incompressible DDS (raw slot only) and a long new BIN that links it.
    let big = noise(b"DDS ", 150_000, 7);
    let mut pb = PropBin::parse(&bin_with_refs(&[tex], true)).unwrap();
    pb.append_dummy(20_000, 3).unwrap();
    let new_bin = pb.to_bytes();
    let mut root_bin = PropBin::parse(&refs).unwrap();
    root_bin.dependencies.push(bin.as_bytes().to_vec());
    let root_bytes = root_bin.to_bytes();
    let m = ui_mod(vec![(tex, big), (bin, new_bin), ("data/ux/root.bin", root_bytes)]);
    let part = GenericPart::new(&m, HashSet::new(), HashSet::new(), false, &gi, &env.live, &cat).unwrap();
    assert!(part.plan.unplaceable.is_empty(), "{:?}", part.plan.unplaceable);
    // One container cannot take it, whichever; the solver mounts both.
    assert!(is_size_refusal(&view_where(&part, &env, |v| v.conts.len() == 1).err().unwrap()));
    let view = view_of(&part, &env).unwrap();
    assert_eq!(view.conts.len(), 2);
    let plan = part.plan(&view).unwrap();
    assert_eq!(plan.directives.containers.len(), 2);
    let raw = plan.directives.containers.iter().find(|c| c.container == "gen-pair-raw").unwrap();
    assert_eq!(raw.slots, vec![(wad::path_hash("assets/r/raw.wpk"), part.key(0))]);
    // Every slot is named by a synthesized path that hashes to it, and the bytes fit: aligned, both
    // containers written.
    let asg = part.assign(&view).unwrap();
    assert!(asg.slots.len() >= 2);
    for s in &asg.slots {
        assert_eq!(wad::path_hash(&s.ref_path), s.slot_hash);
    }
    let ready = (plan.prepare)().unwrap();
    assert!(ready.containers.len() == 2 && ready.containers.iter().all(|c| !c.is_empty()));
    assert!(catalog_union_failure(&part.plan, &cat).is_none());
    // A file larger than every slot of every container: refused for size at once, with the sizes.
    let m = ui_mod(vec![(tex, noise(b"DDS ", 400_000, 8))]);
    let e = GenericPart::new(&m, HashSet::new(), HashSet::new(), false, &gi, &env.live, &cat).err().unwrap();
    assert!(is_size_refusal(&e), "{e:#}");
    assert!(e.to_string().contains("big.dds is 0.4 MB (0.4 MB compressed), the largest slot takes 0.2 MB"), "{e:#}");
    // One that only its compressed size keeps out of every slot: refused by the assignment itself.
    let cat = Catalog { wads: vec![cat.wads[1].clone()], ..cat.clone() };
    let env = StackEnv::new(&gi, &cat, "fr_FR");
    let m = ui_mod(vec![(tex, noise(b"DDS ", 38_000, 8))]);
    let part = GenericPart::new(&m, HashSet::new(), HashSet::new(), false, &gi, &env.live, &cat).unwrap();
    assert!(catalog_union_failure(&part.plan, &cat).is_some());
    let e = part.plan(&env.union_view(None)).err().unwrap();
    assert!(is_size_refusal(&e) && e.to_string().contains("not even every slot of every catalog container"), "{e:#}");
    std::fs::remove_dir_all(&root).ok();
}

/// Files of one size and slots of one size: which file goes where is a tie. Planned again in the
/// slots a plan recorded, in whatever order they come, every file is in the same slot.
#[test]
fn equal_slots_are_filled_the_same_way_when_planned_again() {
    let root = tmp_root("gen_replay");
    let names: Vec<String> = (0..5).map(|i| format!("assets/ux/tie_{i}.dds")).collect();
    let refs = bin_with_refs(&names.iter().map(String::as_str).collect::<Vec<_>>(), true);
    let mut stock: Vec<(&str, u8, Vec<u8>)> = names.iter().map(|n| (n.as_str(), 3, noise(b"DDS ", 900, 1))).collect();
    stock.push(("data/ux/root.bin", 3, refs));
    fake_install(
        &root,
        &[
            ("DATA/FINAL/UI.wad.client", stock),
            ("DATA/FINAL/Audio.wad.client", vec![]),
            ("DATA/FINAL/Maps/Shipping/Common.fr_FR.wad.client", vec![]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let cw = |id: &str| ContainerWad {
        id: id.into(),
        patch: "1.0".into(),
        wad_path: format!("{id}.wad.client"),
        size_bytes: 1,
        slots: (0..5)
            .map(|i| {
                let p = format!("assets/old/{id}_{i}.dds");
                ContainerSlot { h: format!("{:016x}", wad::path_hash(&p)), p, t: 3, u: 40_000, c: 41_000 }
            })
            .collect(),
        ..Default::default()
    };
    let cat = Catalog { wads: vec![cw("gen-tie-a"), cw("gen-tie-b")], ..Default::default() };
    register_catalog(&cat);
    let env = StackEnv::new(&gi, &cat, "fr_FR");
    let datas: Vec<Vec<u8>> = (0..5).map(|i| noise(b"DDS ", 30_000, 50 + 2 * i)).collect();
    let m = ui_mod(names.iter().map(String::as_str).zip(datas).collect());
    let part = GenericPart::new(&m, HashSet::new(), HashSet::new(), false, &gi, &env.live, &cat).unwrap();
    // Seven free slots in two containers, the mounts in the other order than their names; some are
    // reserved for the part, as the solver does, and are not enough.
    let conts = || {
        let at = |k: usize, m: &str| PoolCont { mount: m.into(), cw: &cat.wads[k] };
        vec![at(0, "DATA/FINAL/Maps/Shipping/Common.fr_FR.wad.client"), at(1, "DATA/FINAL/Audio.wad.client")]
    };
    for reserved in [0, 3, 6] {
        let mut slots: Vec<(usize, usize, Option<u64>)> =
            [(0, 4), (1, 3), (0, 1), (1, 0), (0, 2), (1, 4), (0, 0)].iter().map(|&(c, s)| (c, s, None)).collect();
        for (k, s) in slots.iter_mut().take(reserved).enumerate() {
            s.2 = Some(k as u64);
        }
        let first = part.plan(&PoolView::new(conts(), slots.clone())).unwrap().directives;
        assert!(first.containers.iter().map(|c| c.slots.len()).sum::<usize>() >= 5);
        slots.reverse();
        assert_eq!(part.plan(&PoolView::new(conts(), slots)).unwrap().directives, first, "{reserved} reserved");
        let recorded =
            ModDirectives { parts: vec![PartDirectives { part: "generic".into(), directives: first }] }.normalized();
        let recorded = &recorded.parts[0].directives;
        let view = PoolView::from_directives(recorded, &env.conts, |m| env.mount_rel(m)).unwrap();
        assert_eq!(part.plan(&view).unwrap().directives, *recorded, "{reserved} reserved");
    }
    std::fs::remove_dir_all(&root).ok();
}
