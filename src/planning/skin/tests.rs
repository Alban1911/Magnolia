use super::split::{split_particle_systems, with_chain_link};
use super::*;
use crate::catalog::{ContainerSlot, ContainerWad};
use crate::formats::propbin::{fnv1a_32, PropBin, KIND_LINK, KIND_LIST, KIND_STRING};
use crate::formats::wad;
use crate::planning::stack_solver::view::PoolCont;

fn slot(p: &str, t: u8, u: u64, c: u64) -> ContainerSlot {
    ContainerSlot { p: p.to_string(), h: format!("{:016x}", wad::path_hash(p)), t, u, c }
}

fn container(id: &str, slots: Vec<ContainerSlot>) -> ContainerWad {
    ContainerWad {
        id: id.into(),
        patch: "1.0".into(),
        wad_path: format!("{id}.wad.client"),
        size_bytes: 1,
        slots,
        ..Default::default()
    }
}

/// The slots `slots` (`(container, slot, key it is reserved for)`) of `conts` as a view.
fn view<'c>(conts: &[&'c ContainerWad], slots: &[(usize, usize, Option<u64>)]) -> PoolView<'c> {
    let conts =
        conts.iter().enumerate().map(|(i, cw)| PoolCont { mount: format!("DATA/FINAL/M{i}.wad.client"), cw }).collect();
    PoolView::new(conts, slots.iter().copied())
}

fn item(label: &str, data: Vec<u8>) -> Item {
    Item {
        key: wad::path_hash(label),
        path_hash: wad::path_hash(label),
        keys: vec![(wad::path_hash(label), Some(label.to_string()))],
        suffix: ref_suffix(label),
        size: PayloadSize::measure(&data),
        payload: Payload::Bytes(Arc::new(data)),
        prefer_raw: false,
        raw_allowed: false,
        label: label.into(),
        refs_rewritten: 0,
        short_link: false,
        bank_growth: None,
        stock_key: None,
    }
}

fn dds(n: usize) -> Vec<u8> {
    let mut v = b"DDS ".to_vec();
    v.resize(n, 7);
    v
}

/// Places `items` and returns the container of each (`None`: no slot), checking the reasons given.
fn place(fill: &mut Fill, items: &[Item]) -> Vec<Option<usize>> {
    let (placed, left) = fill.place(items, &|_, _| false);
    assert_eq!(left.len(), placed.iter().filter(|p| p.is_none()).count());
    placed.iter().map(|p| p.map(|p| fill.view.cont_of(fill.fills[p].slot_hash).unwrap())).collect()
}

#[test]
fn files_of_one_skin_go_to_every_container_and_no_slot_is_used_twice() {
    // Slot names do not matter (`.bin`, `.skn` slots take textures).
    let a = container("a", vec![slot("assets/a/one.bin", 3, 50_000, 30_000)]);
    let b = container(
        "b",
        vec![slot("assets/b/one.skn", 3, 50_000, 30_000), slot("assets/b/two_events.bnk", 3, 50_000, 30_000)],
    );
    let v = view(&[&a, &b], &[(0, 0, None), (1, 0, None), (1, 1, None)]);
    let mut fill = Fill::new(&v);
    let mut conts = place(&mut fill, &[item("x.dds", dds(10_000)), item("y.dds", dds(9_000))]);
    // Slots already used are not reused by a later phase.
    conts.extend(place(&mut fill, &[item("z.dds", dds(9_000))]));
    assert_eq!(conts.iter().filter(|c| **c == Some(0)).count(), 1);
    assert_eq!(conts.iter().filter(|c| **c == Some(1)).count(), 2);
    let slots: HashSet<u64> = fill.fills.iter().map(|f| f.slot_hash).collect();
    assert_eq!(slots.len(), 3);
    assert_eq!(place(&mut fill, &[item("w.dds", dds(9_000))]), vec![None]);
}

#[test]
fn reserved_slots_go_to_their_file_only() {
    let a =
        container("a", vec![slot("assets/a/one.dds", 3, 50_000, 30_000), slot("assets/a/two.dds", 3, 60_000, 30_000)]);
    let (x, y) = (item("x.dds", dds(10_000)), item("y.dds", dds(10_000)));
    // Each in the slot reserved for it, whatever the order.
    let v = view(&[&a], &[(0, 0, Some(y.key)), (0, 1, Some(x.key))]);
    let mut fill = Fill::new(&v);
    assert_eq!(place(&mut fill, &[x.clone(), y.clone()]), vec![Some(0), Some(0)]);
    assert_eq!(
        fill.fills.iter().map(|f| f.slot_path.as_str()).collect::<Vec<_>>(),
        vec!["assets/a/two.dds", "assets/a/one.dds"]
    );
    // A slot reserved for another file is never taken, a slot the view does not list neither.
    let v = view(&[&a], &[(0, 0, Some(y.key))]);
    assert_eq!(place(&mut Fill::new(&v), std::slice::from_ref(&x)), vec![None]);
    // A path present in both mounted containers is ambiguous: the solver never lists such a slot
    // (`pool::tests::ambiguous_paths_and_forbidden_mounts_are_never_used`), and a view keeps one.
    let b = container("b", vec![slot("assets/a/one.dds", 3, 50_000, 30_000)]);
    let v = view(&[&a, &b], &[(0, 0, None), (1, 0, None)]);
    assert_eq!(place(&mut Fill::new(&v), &[x, y]).iter().flatten().count(), 1);
}

/// A PROP with one object per `(class, length, links)`: object k has path hash k + 1 and, when
/// it has links, one `KIND_LINK` list field naming objects by index.
fn bin(objs: &[(&str, usize, &[usize])]) -> Vec<u8> {
    let mut pb = PropBin { version: 3, dependencies: vec![b"data/characters/x/x.bin".to_vec()], ..PropBin::default() };
    for (k, (class, len, links)) in objs.iter().enumerate() {
        let mut o = (k as u32 + 1).to_le_bytes().to_vec();
        let fields: u16 = if links.is_empty() { 1 } else { 2 };
        let mut body: Vec<u8> = fields.to_le_bytes().to_vec();
        // An opaque string field of `len` bytes.
        body.extend_from_slice(&0x1111_1111u32.to_le_bytes());
        body.push(KIND_STRING);
        body.extend_from_slice(&(*len as u16).to_le_bytes());
        body.extend((0..*len).map(|j| b'a' + ((j * 31 + k * 7) % 26) as u8));
        if !links.is_empty() {
            body.extend_from_slice(&0x2222_2222u32.to_le_bytes());
            body.push(KIND_LIST);
            body.push(KIND_LINK);
            let items: Vec<u8> = links.iter().flat_map(|&t| (t as u32 + 1).to_le_bytes()).collect();
            body.extend_from_slice(&((items.len() + 4) as u32).to_le_bytes());
            body.extend_from_slice(&(links.len() as u32).to_le_bytes());
            body.extend(items);
        }
        o.extend(body);
        pb.classes.push(fnv1a_32(class));
        pb.objects.push(o);
    }
    pb.to_bytes()
}

fn part_hashes(p: &[u8]) -> Vec<u32> {
    PropBin::parse(p).unwrap().objects.iter().map(|o| u32::from_le_bytes(o[0..4].try_into().unwrap())).collect()
}

#[test]
fn particle_systems_move_and_roots_stay() {
    let bytes = bin(&[
        ("SkinCharacterDataProperties", 2_000, &[]),
        ("VfxSystemDefinitionData", 30_000, &[]),
        ("VfxSystemDefinitionData", 25_000, &[]),
        ("ResourceResolver", 1_000, &[1, 2, 4]),
        ("VfxSystemDefinitionData", 20_000, &[]),
    ]);
    let dims = SlotDims { typ: 3, usz: 40_000, csz: 40_000 };
    let parts = split_particle_systems(&bytes, dims.usz as usize, dims).expect("splits");
    assert!(parts.len() >= 2);
    let root = fnv1a_32("SkinCharacterDataProperties");
    let base = PropBin::parse(&parts[0]).unwrap();
    assert!(base.classes.contains(&root), "the root object stays in the base");
    assert_eq!(base.dependencies.len(), 1, "the base keeps the BIN's dependencies");
    let mut total = 0;
    for p in &parts {
        total += PropBin::parse(p).unwrap().objects.len();
        assert!(p.len() as u64 <= dims.usz);
    }
    assert_eq!(total, 5, "every object is in exactly one part");
    for p in &parts[1..] {
        let pb = PropBin::parse(p).unwrap();
        assert!(pb.dependencies.is_empty(), "chain links are added once the slots are known");
        assert!(
            pb.classes.iter().all(|&c| c == fnv1a_32("VfxSystemDefinitionData")),
            "add-ons hold particle systems only"
        );
    }
    // The chain link is added after placement and fits.
    let linked = with_chain_link(&parts[0], "data/magnolia/0123456789abcdef0/abcdefghijklmnop.bin").unwrap();
    assert_eq!(PropBin::parse(&linked).unwrap().dependencies.len(), 2);
}

#[test]
fn a_particle_system_never_goes_before_one_linking_to_it() {
    // Parent 1 (small) links child 2 (large), which links child 3. Largest first would put
    // child 2 in the base and its parent in an add-on after it; the chain order keeps every
    // child at or after its parent.
    let bytes = bin(&[
        ("SkinCharacterDataProperties", 1_000, &[]),
        ("VfxSystemDefinitionData", 8_000, &[2]),
        ("VfxSystemDefinitionData", 25_000, &[3]),
        ("VfxSystemDefinitionData", 6_000, &[]),
        ("VfxSystemDefinitionData", 12_000, &[]),
        ("ResourceResolver", 500, &[1, 4]),
    ]);
    let dims = SlotDims { typ: 3, usz: 36_000, csz: 36_000 };
    let parts = split_particle_systems(&bytes, dims.usz as usize, dims).expect("splits");
    assert!(parts.len() >= 2, "{} part(s)", parts.len());
    let part_of = |h: u32| parts.iter().position(|p| part_hashes(p).contains(&h)).unwrap();
    assert!(part_of(3) >= part_of(2), "child 2 (object 3) at or after its parent 1 (object 2)");
    assert!(part_of(4) >= part_of(3), "child 3 (object 4) at or after its parent 2 (object 3)");
    assert_eq!(part_of(6), 0, "the resource table stays in the base");
    assert_eq!(parts.iter().map(|p| part_hashes(p).len()).sum::<usize>(), 6);
}

#[test]
fn refuses_without_particle_systems_or_when_the_base_is_too_large() {
    let no_vfx = bin(&[("SkinCharacterDataProperties", 50_000, &[])]);
    assert!(split_particle_systems(&no_vfx, 40_000, SlotDims { typ: 3, usz: 40_000, csz: 40_000 }).is_none());
    let big_root = bin(&[("SkinCharacterDataProperties", 50_000, &[]), ("VfxSystemDefinitionData", 1_000, &[])]);
    assert!(split_particle_systems(&big_root, 40_000, SlotDims { typ: 3, usz: 40_000, csz: 40_000 }).is_none());
}
