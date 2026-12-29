//! The slot pool: layouts are sound, small and exact, and a shortage is explained.

use super::*;
use crate::catalog::{Catalog, ContainerSlot};

/// Rules of a fake install: every slot writable, every container valid, unless told otherwise.
pub(crate) struct Fake {
    pub(crate) mounts: Vec<PoolMount>,
    /// Why other mounts take no container.
    pub(crate) unusable: Vec<String>,
    paths: Vec<Arc<HashSet<u64>>>,
    slots: Vec<usize>,
    /// `(container, mount)` known invalid without reading it.
    invalid: Vec<(usize, usize)>,
    /// Container pairs that may not be mounted together (only known once read).
    apart: Vec<(usize, usize)>,
    spares: Vec<ContainerWad>,
}

impl PoolRules for Fake {
    fn mounts(&self) -> &[PoolMount] {
        &self.mounts
    }
    fn unusable(&self) -> &[String] {
        &self.unusable
    }
    fn spares(&self) -> &[ContainerWad] {
        &self.spares
    }
    fn writable(&self, container: usize, _: usize) -> Vec<bool> {
        vec![true; self.slots[container]]
    }
    fn paths(&self, container: usize) -> Arc<HashSet<u64>> {
        self.paths[container].clone()
    }
    fn known_valid(&self, container: usize, mount: usize) -> Option<bool> {
        self.invalid.contains(&(container, mount)).then_some(false)
    }
    fn check(&self, set: &[(usize, usize)]) -> Result<(), String> {
        let has = |c: usize| set.iter().any(|s| s.0 == c);
        match self.apart.iter().find(|(a, b)| has(*a) && has(*b)) {
            Some((a, b)) => Err(format!("c{a} and c{b} cannot be mounted together")),
            None => Ok(()),
        }
    }
}

/// `(type, usz, csz)` of a slot.
pub(crate) type Slot = (u8, u64, u64);

/// A catalog of containers given as `(MB, slots)`; container `c` slot `s` has
/// path hash `c * 10_000 + s`.
pub(crate) fn catalog(conts: &[(u64, Vec<Slot>)]) -> Catalog {
    let wads = conts
        .iter()
        .enumerate()
        .map(|(c, (mb, slots))| ContainerWad {
            id: format!("c{c}"),
            patch: "1.1".into(),
            wad_path: format!("c{c}.wad.client"),
            size_bytes: mb << 20,
            slots: slots
                .iter()
                .enumerate()
                .map(|(s, &(t, u, cs))| ContainerSlot {
                    p: format!("p{c}_{s}"),
                    h: format!("{:016x}", c * 10_000 + s),
                    t,
                    u,
                    c: cs,
                })
                .collect(),
            ..Default::default()
        })
        .collect();
    Catalog { wads, ..Default::default() }
}

pub(crate) fn rules(cat: &Catalog, mounts: usize) -> Fake {
    Fake {
        mounts: (0..mounts).map(|m| PoolMount { rel: format!("m{m}"), fixed: None }).collect(),
        unusable: Vec::new(),
        paths: cat.wads.iter().map(|w| Arc::new(w.slots.iter().map(|s| s.hash().unwrap()).collect())).collect(),
        slots: cat.wads.iter().map(|w| w.slots.len()).collect(),
        invalid: Vec::new(),
        apart: Vec::new(),
        spares: Vec::new(),
    }
}

pub(crate) fn item(key: u64, raw_len: u64, zstd_len: u64, raw_allowed: bool) -> PoolItem {
    let mut size = PayloadSize::estimate(PayloadKind::Dds, raw_len, zstd_len);
    size.raw_ok = raw_allowed;
    PoolItem { key, label: format!("f{key}"), size: size.into(), raw_allowed, splittable: false, short_link: false }
}

pub(crate) const ALL: u8 = 0b111;
pub(crate) const KB: u64 = 1024;

/// Every item placed once, in a slot that takes it, of a mount its part may use.
pub(crate) fn assert_sound(cat: &Catalog, parts: &[PoolPart], l: &PoolLayout) {
    let mut used = HashSet::new();
    for (p, slots) in parts.iter().zip(&l.slots) {
        for (it, at) in p.items.iter().zip(slots) {
            let Some((k, s)) = *at else {
                assert!(it.splittable, "{} has no slot", it.label);
                continue;
            };
            let (m, c) = l.mounts[k];
            assert!(p.mounts & (1 << m) != 0, "{} on a mount its part may not use", it.label);
            assert!(used.insert((k, s)), "slot used twice");
            assert!(
                takes(&it.size.into(), it.raw_allowed, SlotDims::from(&cat.wads[c].slots[s])),
                "{} does not fit its slot",
                it.label
            );
            assert!(!l.spare[k].contains(&s));
        }
    }
}

#[test]
fn item_size_round_trips() {
    for kind in KINDS {
        let mut s = PayloadSize::estimate(kind, 1000, 400);
        s.may_shrink = 7;
        s.bkhd_end = Some(40);
        let i: ItemSize = s.into();
        assert_eq!(PayloadSize::from(i), s);
        assert_eq!(serde_json::from_str::<ItemSize>(&serde_json::to_string(&i).unwrap()).unwrap(), i);
    }
}

#[test]
fn parts_share_one_container_and_the_smallest_set_wins() {
    let t3 = |n: usize| vec![(3u8, 100 * KB, 60 * KB); n];
    let cat = catalog(&[(50, t3(6)), (10, t3(6)), (1, t3(2))]);
    let r = rules(&cat, 3);
    let items: Vec<Vec<PoolItem>> =
        (0..3).map(|p| (0..2).map(|i| item(p * 10 + i, 50 * KB, 20 * KB, false)).collect()).collect();
    let parts: Vec<PoolPart> = items.iter().map(|i| PoolPart { items: i, mounts: ALL }).collect();
    let s = PoolSolver::new(&cat, &r, &parts);
    let all: Vec<PoolLayout> = s.layouts().collect();
    // One mount before two, the preferred mount first, the smaller container first.
    assert_eq!(all[0].mounts, vec![(0, 1)]);
    assert_eq!(all[1].mounts, vec![(0, 0)]);
    assert_eq!(all[2].mounts, vec![(1, 1)]);
    all.iter().for_each(|l| assert_sound(&cat, &parts, l));
    // No item: nothing is mounted.
    let none = [PoolPart { items: &[], mounts: ALL }];
    let l = PoolSolver::new(&cat, &r, &none).layouts().next().unwrap();
    assert!(l.mounts.is_empty());
}

#[test]
fn scarce_slots_go_to_the_files_that_need_them() {
    // One raw slot and one large zstd slot; small files fit everywhere.
    let cat = catalog(&[(
        1,
        vec![(0, 300 * KB, 300 * KB), (3, 400 * KB, 300 * KB), (3, 60 * KB, 50 * KB), (3, 60 * KB, 50 * KB)],
    )]);
    let r = rules(&cat, 1);
    let small = vec![item(1, 40 * KB, 20 * KB, true), item(2, 40 * KB, 20 * KB, true)];
    // Barely compressible: only the raw slot holds it. The other one only fits the large zstd slot.
    let big = vec![item(3, 280 * KB, 299 * KB, true), item(4, 390 * KB, 200 * KB, false)];
    let parts = [PoolPart { items: &small, mounts: ALL }, PoolPart { items: &big, mounts: ALL }];
    let l = PoolSolver::new(&cat, &r, &parts).layouts().next().expect("fits");
    assert_sound(&cat, &parts, &l);
    assert_eq!(l.slots[1], vec![Some((0, 0)), Some((0, 1))]);
}

#[test]
fn ambiguous_paths_and_forbidden_mounts_are_never_used() {
    let mut cat = catalog(&[(1, vec![(3, 100 * KB, 60 * KB); 2]), (1, vec![(3, 100 * KB, 60 * KB); 2])]);
    // Container 1 holds container 0's first path.
    cat.wads[1].slots[0].h = cat.wads[0].slots[0].h.clone();
    let r = rules(&cat, 2);
    let items: Vec<PoolItem> = (0..2).map(|i| item(i, 90 * KB, 20 * KB, false)).collect();
    let three: Vec<PoolItem> = (0..3).map(|i| item(i, 90 * KB, 20 * KB, false)).collect();
    // Two items fit one container; three would need the shared path.
    let parts = [PoolPart { items: &items, mounts: ALL }];
    assert_eq!(PoolSolver::new(&cat, &r, &parts).layouts().next().unwrap().mounts.len(), 1);
    let parts = [PoolPart { items: &three, mounts: ALL }];
    assert!(PoolSolver::new(&cat, &r, &parts).layouts().next().is_none());
    // A part that may only use the second mount.
    let parts = [PoolPart { items: &items, mounts: 0b10 }];
    let l = PoolSolver::new(&cat, &r, &parts).layouts().next().unwrap();
    assert_eq!(l.mounts.iter().map(|m| m.0).collect::<Vec<_>>(), vec![1]);
    assert_sound(&cat, &parts, &l);
}

#[test]
fn refused_containers_and_pairs_are_left_out() {
    let cat = catalog(&[
        (1, vec![(3, 100 * KB, 60 * KB); 2]),
        (2, vec![(3, 100 * KB, 60 * KB); 2]),
        (3, vec![(3, 100 * KB, 60 * KB); 2]),
    ]);
    let mut r = rules(&cat, 2);
    r.invalid = vec![(0, 0), (0, 1)];
    let two: Vec<PoolItem> = (0..2).map(|i| item(i, 90 * KB, 20 * KB, false)).collect();
    let parts = [PoolPart { items: &two, mounts: ALL }];
    assert_eq!(PoolSolver::new(&cat, &r, &parts).layouts().next().unwrap().mounts, vec![(0, 1)]);
    let four: Vec<PoolItem> = (0..4).map(|i| item(i, 90 * KB, 20 * KB, false)).collect();
    let parts = [PoolPart { items: &four, mounts: ALL }];
    r.apart = vec![(1, 2)];
    let s = PoolSolver::new(&cat, &r, &parts);
    let mut l = s.layouts();
    assert!(l.next().is_none());
    assert_eq!(l.refused, vec!["c1 and c2 cannot be mounted together"]);
}

#[test]
fn a_mounted_container_stays_with_its_taken_slots() {
    let cat = catalog(&[(9, vec![(3, 100 * KB, 60 * KB); 3]), (1, vec![(3, 100 * KB, 60 * KB); 3])]);
    let mut r = rules(&cat, 2);
    r.mounts[0].fixed = Some((0, HashSet::from([1])));
    let items: Vec<PoolItem> = (0..2).map(|i| item(i, 90 * KB, 20 * KB, false)).collect();
    let parts = [PoolPart { items: &items, mounts: ALL }];
    let l = PoolSolver::new(&cat, &r, &parts).layouts().next().unwrap();
    assert_eq!(l.mounts, vec![(0, 0)]);
    let slots: HashSet<usize> = l.slots[0].iter().map(|s| s.unwrap().1).collect();
    assert_eq!(slots, HashSet::from([0, 2]), "slot 1 belongs to another mod");
    // Three files do not fit the two free slots: another container goes on the free mount.
    let items: Vec<PoolItem> = (0..3).map(|i| item(i, 90 * KB, 20 * KB, false)).collect();
    let parts = [PoolPart { items: &items, mounts: ALL }];
    let l = PoolSolver::new(&cat, &r, &parts).layouts().next().unwrap();
    assert_eq!(l.mounts, vec![(0, 0), (1, 1)]);
    assert_sound(&cat, &parts, &l);
}

#[test]
fn spare_slots_take_no_mount_and_only_what_the_containers_cannot() {
    let t3 = |n: usize| vec![(3u8, 100 * KB, 60 * KB); n];
    // `all`: two containers of two slots, then a WAD of the install with two spare slots.
    let all = catalog(&[(1, t3(2)), (2, t3(2)), (0, t3(2))]);
    let mut cat = all.clone();
    let spare = cat.wads.pop().unwrap();
    let mut r = rules(&all, 2);
    r.spares = vec![ContainerWad::spare("DATA/FINAL/Global.wad.client", spare.slots)];
    r.mounts.push(PoolMount { rel: "DATA/FINAL/Global.wad.client".into(), fixed: Some((2, HashSet::new())) });
    r.invalid = vec![(2, 0), (2, 1)];
    let solve = |r: &Fake, n: u64, mounts: u8| {
        let items: Vec<PoolItem> = (0..n).map(|i| item(i, 90 * KB, 20 * KB, false)).collect();
        let parts = [PoolPart { items: &items, mounts }];
        let l = PoolSolver::new(&cat, r, &parts).layouts().next();
        l.inspect(|l| assert_sound(&all, &parts, l))
    };
    let used = |l: &PoolLayout| {
        let mut v: Vec<usize> = l.slots[0].iter().map(|s| l.mounts[s.unwrap().0].1).collect();
        v.sort_unstable();
        v
    };
    // They hold everything: nothing is mounted.
    let l = solve(&r, 2, ALL).unwrap();
    assert_eq!((l.mounts.clone(), used(&l)), (vec![(2, 2)], vec![2, 2]));
    // They do not: one container, filled first.
    let l = solve(&r, 3, ALL).unwrap();
    assert_eq!((l.mounts.clone(), used(&l)), (vec![(0, 0), (2, 2)], vec![0, 0, 2]));
    let l = solve(&r, 6, ALL).unwrap();
    assert_eq!((l.mounts.len(), used(&l)), (3, vec![0, 0, 1, 1, 2, 2]));
    assert!(solve(&r, 7, ALL).is_none());
    // A part that may not use them, and a slot a mod needs as it is.
    assert_eq!(used(&solve(&r, 2, 0b11).unwrap()), vec![0, 0]);
    r.mounts[2].fixed = Some((2, HashSet::from([20_000])));
    assert_eq!(used(&solve(&r, 2, ALL).unwrap()), vec![0, 0]);
    assert!(solve(&r, 5, ALL).is_some() && solve(&r, 6, ALL).is_none());
    // Without any container that may be mounted, the reason is still given.
    r.invalid = vec![(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 1)];
    let items = [item(1, 90 * KB, 20 * KB, false)];
    let parts = [PoolPart { items: &items, mounts: ALL }];
    let mut never = rules(&all, 2);
    never.spares = std::mem::take(&mut r.spares);
    never.mounts = r.mounts.clone();
    never.invalid = r.invalid.clone();
    never.apart = vec![(0, 0)];
    assert_eq!(PoolSolver::new(&cat, &never, &parts).all_refused().unwrap(), "c0 and c0 cannot be mounted together");
}

#[test]
fn a_shortage_says_what_is_missing_and_who_takes_it() {
    let mut slots = vec![(3u8, 60 * KB, 50 * KB); 20];
    slots.extend([(0, 2048 * KB, 2048 * KB); 3]);
    let cat = catalog(&[(1, slots)]);
    let r = rules(&cat, 1);
    let raw = |k: u64| item(k, 1500 * KB, 1500 * KB, true);
    let a: Vec<PoolItem> = (0..4).map(raw).chain([item(50, 40 * KB, 20 * KB, false)]).collect();
    let b: Vec<PoolItem> = vec![raw(10), item(51, 40 * KB, 20 * KB, false)];
    let parts = [PoolPart { items: &b, mounts: ALL }, PoolPart { items: &a, mounts: ALL }];
    let s = PoolSolver::new(&cat, &r, &parts);
    let mut l = s.layouts();
    assert!(l.next().is_none());
    let sh = l.shortage().unwrap();
    assert_eq!((sh.needed, sh.available, sh.slot_type), (5, 3, Some(0)));
    assert_eq!(sh.by_part, vec![(1, 4), (0, 1)]);
    assert_eq!(sh.to_string(), "needs 5 raw container slots of 1.5 MB or more, 3 available");
}

#[test]
fn a_bin_too_large_for_any_slot_needs_room_for_its_parts() {
    let cat = catalog(&[(1, vec![(3, 100 * KB, 60 * KB); 8])]);
    let r = rules(&cat, 1);
    let mut bin = item(1, 300 * KB, 60 * KB, false);
    bin.splittable = true;
    let few = vec![bin.clone(), item(2, 90 * KB, 20 * KB, false)];
    let parts = [PoolPart { items: &few, mounts: ALL }];
    let l = PoolSolver::new(&cat, &r, &parts).layouts().next().expect("room for the parts");
    assert_eq!(l.slots[0][0], None);
    assert!(l.slots[0][1].is_some());
    assert_eq!(l.spare[0].len(), 7);
    // Not when the other files take the room.
    let many: Vec<PoolItem> = std::iter::once(bin).chain((2..9).map(|i| item(i, 90 * KB, 20 * KB, false))).collect();
    let parts = [PoolPart { items: &many, mounts: ALL }];
    assert!(PoolSolver::new(&cat, &r, &parts).layouts().next().is_none());
}

/// Reference: maximum matching by plain augmenting paths over an explicit graph.
fn max_matching(cat: &Catalog, items: &[PoolItem]) -> usize {
    fn go(i: usize, adj: &[Vec<usize>], owner: &mut [Option<usize>], seen: &mut [bool]) -> bool {
        for &s in &adj[i] {
            if std::mem::replace(&mut seen[s], true) {
                continue;
            }
            if owner[s].is_none_or(|o| go(o, adj, owner, seen)) {
                owner[s] = Some(i);
                return true;
            }
        }
        false
    }
    let slots: Vec<&ContainerSlot> = cat.wads.iter().flat_map(|w| &w.slots).collect();
    let adj: Vec<Vec<usize>> = items
        .iter()
        .map(|it| {
            (0..slots.len()).filter(|&s| takes(&it.size.into(), it.raw_allowed, SlotDims::from(slots[s]))).collect()
        })
        .collect();
    let mut owner = vec![None; slots.len()];
    (0..items.len()).filter(|&i| go(i, &adj, &mut owner, &mut vec![false; slots.len()])).count()
}

#[test]
fn placement_is_exact() {
    // Small random instances near the limit: the solver finds a placement exactly when one exists.
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut rnd = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let (mut yes, mut no) = (0, 0);
    for _ in 0..400 {
        let conts: Vec<(u64, Vec<Slot>)> = (0..2)
            .map(|_| {
                let slots = (0..4 + rnd(5))
                    .map(|_| {
                        let u = (20 + rnd(12) * 20) * KB;
                        if rnd(3) == 0 {
                            (0u8, u, u)
                        } else {
                            (3, u, u * (4 + rnd(5)) / 10)
                        }
                    })
                    .collect();
                (1, slots)
            })
            .collect();
        let cat = catalog(&conts);
        let mut r = rules(&cat, 2);
        // Both containers are mounted already: one set to judge.
        r.mounts.iter_mut().enumerate().for_each(|(m, x)| x.fixed = Some((m, HashSet::new())));
        let items: Vec<PoolItem> = (0..6 + rnd(7))
            .map(|k| {
                let raw = (5 + rnd(230)) * KB;
                item(k, raw, raw * (2 + rnd(8)) / 10, rnd(2) == 0)
            })
            .collect();
        let (a, b) = items.split_at(items.len() / 2);
        let parts = [PoolPart { items: a, mounts: ALL }, PoolPart { items: b, mounts: ALL }];
        let got = PoolSolver::new(&cat, &r, &parts).layouts().next();
        assert_eq!(got.is_some(), max_matching(&cat, &items) == items.len());
        match got {
            Some(l) => {
                assert_sound(&cat, &parts, &l);
                yes += 1;
            }
            None => no += 1,
        }
    }
    assert!(yes > 40 && no > 40, "{yes} solvable, {no} not: the instances test nothing");
}
