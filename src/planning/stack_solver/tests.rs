//! Which stacks are solved, with which mounts and slots, and what a refusal says.

use super::pool::tests::{assert_sound, catalog, item, rules, KB};
use super::pool::{is_size_refusal, PoolItem, PoolLayout, PoolMount, PoolRules, PoolSolver};
use super::solve::{first_proven, ordered, patched_by, pool_parts};
use super::*;
use crate::catalog::Catalog;
use crate::files::norm_path;
use crate::game::index::GameIndex;
use crate::planning::overrides::test_support::{fake_install, noise, tmp_root, FakeWad};
use anyhow::bail;
use std::cell::Cell;

const UI: &str = "DATA/FINAL/UI.xx_XX.wad.client";
const AUDIO: &str = "DATA/FINAL/Audio.wad.client";
const COMMON: &str = "DATA/FINAL/Maps/Shipping/Common.xx_XX.wad.client";
const MB: u64 = 1 << 20;

/// `n` files of `len` decoded bytes (half that compressed) for type-3 slots.
fn files(n: usize, len: u64) -> Vec<PoolItem> {
    (0..n as u64).map(|i| item(i, len, len / 2, false)).collect()
}

fn part(kind: PartKind, items: Vec<PoolItem>, writes: &[(&str, u64)]) -> PartConditions {
    PartConditions {
        kind,
        requirements: PartRequirements {
            levels: None,
            items,
            stock_writes: writes.iter().map(|(w, h)| (w.to_string(), *h)).collect(),
            ..Default::default()
        },
    }
}

/// The same part when only containers at `mounts` may hold its files.
fn only(mut p: PartConditions, mounts: &[&str]) -> PartConditions {
    p.requirements.mounts = Some(mounts.iter().map(|m| m.to_string()).collect());
    p
}

fn cond(id: &str, parts: Vec<PartConditions>) -> ModConditions {
    let mut locks: Vec<StockLock> = parts
        .iter()
        .flat_map(|p| {
            p.requirements.stock_writes.iter().map(|(w, h)| StockLock {
                wad: norm_path(w),
                path_hash: *h,
                label: format!("{h:x}"),
                loose: None,
                change: Change::Replaced,
            })
        })
        .collect();
    locks.sort();
    locks.dedup_by(|a, b| a.wad == b.wad && a.path_hash == b.path_hash);
    ModConditions {
        mod_id: id.into(),
        mod_name: id.into(),
        mod_path: PathBuf::from(format!("C:/mods/{id}.fantome")),
        reduction: 0,
        lossless: false,
        quality_matters: false,
        without: Vec::new(),
        under: Vec::new(),
        named: None,
        files: (0, 0),
        parts,
        locks,
        spare_used: Vec::new(),
        repairs: Default::default(),
        warnings: Vec::new(),
    }
}

fn skin(c: &str) -> PartKind {
    PartKind::Skin { champion: c.into() }
}

/// Containers of `n` type-3 slots of 100 KB each, the smaller the cheaper.
fn plain(sizes: &[usize]) -> Catalog {
    catalog(&sizes.iter().map(|&n| (n as u64, vec![(3, 100 * KB, 100 * KB); n])).collect::<Vec<_>>())
}

/// `(mount, slot hash)` of every file of a part.
type PartSlots = Vec<(String, String)>;

/// A solved stack.
#[derive(Debug, PartialEq, Clone)]
struct Solved {
    /// `(mount, container id)`.
    containers: Vec<(String, String)>,
    /// `(mod id, its parts)`.
    parts: Vec<(String, Vec<PartSlots>)>,
}

impl Solved {
    fn mounts_of(&self, id: &str, part: usize) -> Vec<String> {
        let mut v: Vec<String> =
            self.parts.iter().find(|p| p.0 == id).unwrap().1[part].iter().map(|s| s.0.clone()).collect();
        v.sort();
        v.dedup();
        v
    }

    fn slots(&self) -> Vec<String> {
        let mut v: Vec<String> = self.parts.iter().flat_map(|p| p.1.iter().flatten().map(|s| s.1.clone())).collect();
        v.sort();
        v
    }
}

fn describe(
    cat: &Catalog,
    rules: &dyn PoolRules,
    mods: &[&ModConditions],
    at: &[(usize, usize)],
    l: &PoolLayout,
) -> Solved {
    let mount = |k: usize| rules.mounts()[l.mounts[k].0].rel.clone();
    let mut parts: Vec<(String, Vec<PartSlots>)> = mods.iter().map(|m| (m.mod_id.clone(), Vec::new())).collect();
    for (&(m, _), slots) in at.iter().zip(&l.slots) {
        parts[m].1.push(
            slots.iter().flatten().map(|&(k, s)| (mount(k), cat.wads[l.mounts[k].1].slots[s].h.clone())).collect(),
        );
    }
    Solved { containers: (0..l.mounts.len()).map(|k| (mount(k), cat.wads[l.mounts[k].1].id.clone())).collect(), parts }
}

/// The stack `conds` on a fake install with `mounts`, by size.
fn solve_on(mounts: &[&str], conds: &[ModConditions], cat: &Catalog) -> Result<Solved> {
    let mods = ordered(conds)?;
    let patched = patched_by(&mods);
    let mut r = rules(cat, 0);
    for m in mounts {
        if patched.contains(&norm_path(m)) {
            r.unusable.push(format!("a mod of the stack patches {m} in place"));
        } else {
            r.mounts.push(PoolMount { rel: m.to_string(), fixed: None });
        }
    }
    let (parts, at) = pool_parts(&mods, &r);
    first_proven(&PoolSolver::new(cat, &r, &parts), &mods, &at, |l| {
        assert_sound(cat, &parts, l);
        Ok(describe(cat, &r, &mods, &at, l))
    })
}

fn solve(conds: &[ModConditions], cat: &Catalog) -> Result<Solved> {
    solve_on(&[UI, AUDIO, COMMON], conds, cat)
}

fn refusal(conds: &[ModConditions], cat: &Catalog) -> String {
    let e = solve(conds, cat).unwrap_err();
    assert!(is_size_refusal(&e), "{e:#}");
    e.to_string()
}

fn sample() -> Vec<ModConditions> {
    vec![
        cond(
            "kassa",
            vec![part(skin("kassadin"), files(100, 90 * KB), &[("data/final/champions/kassadin.wad.client", 1)])],
        ),
        cond(
            "hud",
            vec![only(
                part(PartKind::UiGameData, files(300, 90 * KB), &[("data/final/ui.wad.client", 2)]),
                &[UI, AUDIO],
            )],
        ),
        cond("kayn", vec![part(skin("kayn"), files(850, 90 * KB), &[("data/final/champions/kayn.wad.client", 3)])]),
        cond(
            "map",
            vec![only(
                part(PartKind::MapGameData, files(2, 90 * KB), &[("data/final/maps/shipping/map11.wad.client", 4)]),
                &[UI, AUDIO],
            )],
        ),
    ]
}

/// No container is assigned to a WAD any solved mod (or another part of the same
/// mod) patches in place; with no other candidate the mod is refused with that reason.
#[test]
fn no_mount_over_a_wad_patched_in_place() {
    let cat = plain(&[500, 500]);
    let ui_patch = cond("ui", vec![part(PartKind::Generic, Vec::new(), &[("data/final/ui.xx_xx.wad.client", 7)])]);
    let hud = cond(
        "hud",
        vec![only(part(PartKind::UiGameData, files(300, 50 * KB), &[("data/final/ui.wad.client", 2)]), &[UI, AUDIO])],
    );
    let sol = solve(&[ui_patch.clone(), hud.clone()], &cat).unwrap();
    assert_eq!(sol.mounts_of("hud", 0), vec![AUDIO]);
    // Without the patching mod, UI is preferred again.
    let alone = solve(std::slice::from_ref(&hud), &cat).unwrap();
    assert_eq!(alone.mounts_of("hud", 0), vec![UI]);
    // Only the patched WAD as a candidate: refused, naming it.
    let ui_only = cond("hud2", vec![only(part(PartKind::UiGameData, files(300, 50 * KB), &[]), &[UI])]);
    let err = refusal(&[ui_patch, ui_only], &cat);
    assert!(err.contains("patches DATA/FINAL/UI.xx_XX.wad.client in place"), "{err}");
    // Another part of the same mod writing the WAD counts too.
    let both = cond(
        "both",
        vec![
            only(part(skin("kayn"), files(100, 50 * KB), &[("data/final/champions/kayn.wad.client", 3)]), &[UI, AUDIO]),
            part(PartKind::Generic, Vec::new(), &[("data/final/ui.xx_xx.wad.client", 9)]),
        ],
    );
    assert_eq!(solve(&[both], &cat).unwrap().mounts_of("both", 0), vec![AUDIO]);
}

#[test]
fn allocation_is_order_independent() {
    let cat = plain(&[60, 120, 400, 900, 1000]);
    let conds = sample();
    let sol1 = solve(&conds, &cat).unwrap();
    let mut rev = conds.clone();
    rev.reverse();
    assert_eq!(sol1, solve(&rev, &cat).unwrap());
    let rot: Vec<ModConditions> = conds[2..].iter().chain(conds[..2].iter()).cloned().collect();
    assert_eq!(sol1, solve(&rot, &cat).unwrap());
    // Every file has its own slot (the slot hashes of the catalog are all different).
    let slots = sol1.slots();
    assert_eq!(slots.len(), 100 + 300 + 850 + 2);
    assert!(slots.windows(2).all(|w| w[0] != w[1]));
    // The mods' own limits hold.
    for id in ["hud", "map"] {
        assert!(sol1.mounts_of(id, 0).iter().all(|m| m == UI || m == AUDIO), "{id}");
    }
    // Apply order: by id, whatever order they were enabled in.
    assert_eq!(sol1.parts.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), vec!["hud", "kassa", "kayn", "map"]);
}

#[test]
fn a_flexible_part_leaves_a_contested_mount() {
    // "a" may use both mounts, "b" only Audio, and no container holds both.
    let cat = plain(&[5, 5]);
    let a = cond("a", vec![part(PartKind::Generic, files(5, 50 * KB), &[])]);
    let b = cond("b", vec![only(part(PartKind::UiGameData, files(5, 50 * KB), &[]), &[AUDIO])]);
    let sol = solve(&[a, b], &cat).unwrap();
    assert_eq!(sol.mounts_of("a", 0), vec![UI]);
    assert_eq!(sol.mounts_of("b", 0), vec![AUDIO]);

    // Three parts, each limited to two of three mounts: only one arrangement works for "z" when "x"
    // and "y" move to their second choices.
    let cat = plain(&[5, 5, 5]);
    let p = |id: &str, m: &[&str]| cond(id, vec![only(part(PartKind::Generic, files(5, 50 * KB), &[]), m)]);
    let sol = solve(&[p("z", &[UI]), p("y", &[AUDIO, COMMON]), p("x", &[UI, AUDIO])], &cat).unwrap();
    assert_eq!(
        (sol.mounts_of("x", 0), sol.mounts_of("y", 0), sol.mounts_of("z", 0)),
        (vec![AUDIO.to_string()], vec![COMMON.to_string()], vec![UI.to_string()])
    );
}

/// A mod of the files `files` with a lock on each of `entries`: `(path hash, size when it is a picture, what
/// is done to it)`. The mod's own name for a picture is 100 higher.
fn locking(id: &str, files: (usize, u64), entries: &[(u64, Option<u64>, Change)]) -> ModConditions {
    let mut c = cond(id, vec![]);
    c.files = files;
    c.locks = entries
        .iter()
        .map(|&(h, bytes, change)| StockLock {
            wad: "data/final/ui.wad.client".into(),
            path_hash: h,
            label: format!("{h}"),
            loose: bytes.map(|bytes| LooseFile { path_hash: h + 100, bytes }),
            change,
        })
        .collect();
    c
}

/// Of two mods with the same files, the older one leaves a few pictures to the newer one; more than a
/// quarter of its files, or anything but a picture, and it makes way.
#[test]
fn a_few_shared_pictures_are_left_to_the_newer_mod() {
    let of = |id: &str, files: (usize, u64), entries: &[(u64, Option<u64>)]| {
        locking(id, files, &entries.iter().map(|&(h, bytes)| (h, bytes, Change::Replaced)).collect::<Vec<_>>())
    };
    let old = of("old", (8, 1000), &[(1, None), (2, Some(10)), (3, Some(20)), (4, Some(30)), (5, Some(400))]);
    let new = |entries: &[u64]| of("new", (1, 1), &entries.iter().map(|&h| (h, None)).collect::<Vec<_>>());
    let how = |entries: &[u64]| clash::beside(&old, &[&new(&[9]), &new(entries)]);
    assert_eq!(how(&[7, 8]), clash::Beside::Whole);
    assert_eq!(clash::beside(&old, &[]), clash::Beside::Whole);
    assert!(
        matches!(how(&[2, 3]), clash::Beside::Without { ref files, with: 1, .. } if *files == [102, 103]),
        "two of eight, by their own names"
    );
    assert!(matches!(how(&[2, 3, 4]), clash::Beside::Not { with: 1, .. }), "three of eight");
    assert!(matches!(how(&[5]), clash::Beside::Not { .. }), "nearly half of what it is");
    assert!(matches!(how(&[1, 2]), clash::Beside::Not { ref lock, .. } if lock.path_hash == 1), "not a picture");
}

/// Mods that change different things about a file go together as one, unless the newer one replaces what the
/// older one is about.
#[test]
fn mods_that_change_a_file_differently_are_joined() {
    use Change::{Edited, Followed, Replaced};
    let one = |change: Change| locking("one", (8, 800), &[(1, None, change)]);
    for (older, newer, joined) in [
        (Followed, Followed, true),
        (Followed, Edited, true),
        (Followed, Replaced, true),
        (Edited, Followed, true),
        (Edited, Edited, true),
        (Edited, Replaced, false),
        (Replaced, Followed, true),
        (Replaced, Edited, true),
        (Replaced, Replaced, false),
    ] {
        match clash::beside(&one(older), &[&one(newer)]) {
            clash::Beside::Joined { files, with, .. } => assert!(joined && files.is_empty() && with == [0]),
            clash::Beside::Not { with: 0, .. } => assert!(!joined, "{newer:?} over {older:?}"),
            other => panic!("{newer:?} over {older:?}: {other:?}"),
        }
    }
    // A picture is left to a mod it is not joined with; the one of a mod it is joined with is sorted out then.
    let old = locking("old", (8, 800), &[(1, None, Followed), (2, Some(10), Replaced), (3, Some(10), Replaced)]);
    let edits = locking("edits", (1, 1), &[(1, None, Edited), (3, Some(5), Replaced)]);
    let picture = locking("picture", (1, 1), &[(2, Some(5), Replaced)]);
    match clash::beside(&old, &[&picture, &edits, &one(Edited)]) {
        clash::Beside::Joined { files, with, lock } => {
            assert_eq!((files, with, lock.path_hash), (vec![102], vec![1, 2], 1));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn exact_locks_conflict_only_on_the_same_entry() {
    let cat = plain(&[10, 10]);
    let a = cond(
        "a",
        vec![part(skin("kassadin"), vec![], &[("DATA/FINAL/Champions/Kassadin.wad.client", 7), ("x.wad.client", 1)])],
    );
    let b = cond("b", vec![part(skin("kassadin"), vec![], &[("data/final/champions/kassadin.wad.client", 7)])]);
    let err = solve(&[a.clone(), b], &cat).unwrap_err();
    assert!(!is_size_refusal(&err), "smaller files would not help");
    let err = err.to_string();
    assert!(err.contains("Cannot stack 'b' with 'a': both modify"), "{err}");
    assert!(err.contains("data/final/champions/kassadin.wad.client"), "{err}");
    // Same hash in another WAD, or another hash in the same WAD: no conflict.
    let c = cond(
        "c",
        vec![part(
            skin("kassadin"),
            vec![],
            &[("data/final/champions/kassadin.fr_fr.wad.client", 7), ("data/final/champions/kassadin.wad.client", 8)],
        )],
    );
    assert!(solve(&[a.clone(), c], &cat).is_ok());
    // Two parts of the SAME mod writing the same entry never conflict with each other.
    let d = cond(
        "d",
        vec![
            part(skin("kassadin"), vec![], &[("k.wad.client", 9)]),
            part(PartKind::UiGameData, vec![], &[("k.wad.client", 9)]),
        ],
    );
    assert!(solve(&[d], &cat).is_ok());
    // Two mods with one id cannot be told apart.
    let err = solve(&[a.clone(), a], &cat).unwrap_err().to_string();
    assert!(err.contains("share the id 'a'"), "{err}");
}

/// Mods share a container up to its last slot and never beyond; the parts of one mod share too.
#[test]
fn a_shared_container_is_filled_and_never_over_committed() {
    let cat = plain(&[100, 500]);
    let host = cond("a-host", vec![part(PartKind::UiGameData, files(95, 50 * KB), &[])]);
    let with = |id: &str, n: usize| cond(id, vec![part(PartKind::MapGameData, files(n, 50 * KB), &[])]);
    // 95 + 5 fill the small container.
    let sol = solve(&[host.clone(), with("b", 5)], &cat).unwrap();
    assert_eq!(sol.containers, vec![(UI.to_string(), "c0".to_string())]);
    // 95 + 6 do not: one container of 500 holds both, still a single mount.
    let sol = solve(&[host.clone(), with("b", 6)], &cat).unwrap();
    assert_eq!(sol.containers, vec![(UI.to_string(), "c1".to_string())]);
    // Two containers for what one cannot hold, never more files than slots.
    let sol = solve(&[host.clone(), with("b", 6), with("c", 499)], &cat).unwrap();
    assert_eq!(sol.containers.len(), 2);
    assert_eq!(sol.slots().len(), 600);
    let err = refusal(&[host.clone(), with("b", 6), with("c", 500)], &cat);
    assert!(err.contains("needs 601 compressed container slots of 50 KB or more, 600 available"), "{err}");
    // Two parts of one mod share a container like two mods do.
    let m = cond(
        "m",
        vec![part(skin("kayn"), files(10, 50 * KB), &[]), part(PartKind::MapGameData, files(2, 50 * KB), &[])],
    );
    let sol = solve(&[m], &cat).unwrap();
    assert_eq!(sol.containers.len(), 1);
    assert_eq!(sol.mounts_of("m", 0), sol.mounts_of("m", 1));
}

#[test]
fn infeasible_stacks_say_what_is_short() {
    let cat = plain(&[100]);
    let gen = |id: &str, n: usize, len: u64| cond(id, vec![part(PartKind::Generic, files(n, len), &[])]);
    // Too many files, by mod.
    let err = refusal(&[gen("a", 70, 50 * KB), gen("b", 60, 50 * KB)], &cat);
    assert!(err.starts_with("These 2 mods do not fit together: the stack needs 130 compressed container slots of 50 KB or more, 100 available."), "{err}");
    assert!(err.contains("Files per mod: 'a' 70, 'b' 60."), "{err}");
    // One mod alone.
    let err = refusal(&[gen("huge", 1000, 50 * KB)], &cat);
    assert!(
        err.starts_with("'huge' does not fit the game's file containers: it needs 1000 compressed container slots"),
        "{err}"
    );
    // Files larger than every slot, named.
    let err = refusal(&[gen("big", 1, 5 * MB)], &cat);
    assert!(err.contains("5.0 MB") && err.contains("0 available") && err.contains("Left without a slot: f0"), "{err}");
    // No WAD a container may go over.
    let e = solve_on(&[], &[gen("a", 1, KB)], &cat).unwrap_err();
    assert!(is_size_refusal(&e) && e.to_string().contains("0 available"), "{e:#}");
}

#[test]
fn mods_without_container_files_mount_nothing() {
    let a = cond("a", vec![part(PartKind::Generic, vec![], &[("ui.wad.client", 5)])]);
    let sol = solve(&[a], &plain(&[])).unwrap();
    assert!(sol.containers.is_empty() && sol.slots().is_empty());
}

/// A container with enough slots is never chosen when they cannot hold the decoded sizes of the files.
#[test]
fn slot_sizes_count_not_only_their_number() {
    let sized = |v: &[u64]| v.iter().map(|&u| (3u8, u, u)).collect::<Vec<_>>();
    let small = (1, sized(&[MB, MB]));
    let large = (2, sized(&[8 * MB, 8 * MB, 9 * MB, MB, MB, MB]));
    let gen = |id: &str, sizes: &[u64]| {
        cond(
            id,
            vec![part(
                PartKind::Generic,
                sizes.iter().enumerate().map(|(i, &s)| item(i as u64, s, s / 2, false)).collect(),
                &[],
            )],
        )
    };
    // Two 5 MB files: the 2-slot container of 1 MB slots has enough slots but not big enough.
    let a = gen("a", &[5 * MB, 5 * MB]);
    let sol = solve(std::slice::from_ref(&a), &catalog(&[small.clone(), large.clone()])).unwrap();
    assert_eq!(sol.containers[0].1, "c1");
    let err = refusal(std::slice::from_ref(&a), &catalog(std::slice::from_ref(&small)));
    assert!(err.contains("5.0 MB") && err.contains("0 available"), "{err}");
    // The 5 MB files leave the 9 MB slot to the file that needs it; a 2 MB file then has none.
    let cat = catalog(&[small, large, (3, sized(&[4 * MB, 4 * MB]))]);
    let sol = solve(&[a.clone(), gen("g1", &[9 * MB])], &cat).unwrap();
    assert_eq!(sol.containers.len(), 1);
    let sol = solve(&[a, gen("g1", &[9 * MB]), gen("g2", &[2 * MB])], &cat).unwrap();
    assert_eq!(sol.containers.len(), 2, "{sol:?}");
}

/// A skin of hundreds of files and two small ones in one container: files for compressed slots never go
/// into raw ones, even when their number would do.
#[test]
fn skins_share_type3_slots_only() {
    let typed = |t3: usize, t0: usize| {
        let mut v = vec![(3u8, MB, MB); t3];
        v.extend(vec![(0u8, MB, MB); t0]);
        v
    };
    let skins = |n: usize| {
        vec![
            cond("kayn", vec![part(skin("kayn"), files(n, 900 * KB), &[("data/final/champions/kayn.wad.client", 3)])]),
            cond(
                "kassa",
                vec![part(skin("kassadin"), files(50, 900 * KB), &[("data/final/champions/kassadin.wad.client", 1)])],
            ),
            cond("ekko", vec![part(skin("ekko"), files(12, 900 * KB), &[("data/final/champions/ekko.wad.client", 2)])]),
        ]
    };
    let cat = catalog(&[(10, typed(8, 1000)), (100, typed(900, 9))]);
    let sol = solve(&skins(824), &cat).unwrap();
    assert_eq!(sol.containers, vec![(UI.to_string(), "c1".to_string())]);
    // 8 more files than that container has compressed slots go to the other one's 8; not a 9th.
    assert_eq!(solve(&skins(846), &cat).unwrap().containers.len(), 2);
    let err = refusal(&skins(847), &cat);
    assert!(err.contains("needs 909 compressed container slots") && err.contains("908 available"), "{err}");
}

/// A layout the parts' real planners refuse is not the end: the next ones are tried, a bounded
/// number of them, and the refusal shown is the best layout's.
#[test]
fn the_search_goes_on_after_a_layout_that_does_not_prove() {
    let cat = plain(&[10, 11, 12, 13]);
    let conds = [cond("a", vec![part(PartKind::Generic, files(5, 50 * KB), &[])])];
    let mods = ordered(&conds).unwrap();
    let mut r = rules(&cat, 0);
    r.mounts = [UI, AUDIO, COMMON].iter().map(|m| PoolMount { rel: m.to_string(), fixed: None }).collect();
    let (parts, at) = pool_parts(&mods, &r);
    let solver = PoolSolver::new(&cat, &r, &parts);
    let calls = Cell::new(0);
    let run = |good: usize| {
        calls.set(0);
        first_proven(&solver, &mods, &at, |l| {
            calls.set(calls.get() + 1);
            if calls.get() == good {
                return Ok(cat.wads[l.mounts[0].1].id.clone());
            }
            bail!("layout {} refused", calls.get())
        })
    };
    assert_eq!((run(1).unwrap().as_str(), calls.get()), ("c0", 1), "a layout that proves ends the search");
    assert_eq!((run(3).unwrap().as_str(), calls.get()), ("c2", 3));
    let err = run(usize::MAX).unwrap_err().to_string();
    assert_eq!(err, "layout 1 refused");
    assert_eq!(calls.get(), 8, "bounded");
}

/// Every mount is free in an install without mods; a container another tool mounted keeps its mount.
#[test]
fn mounts_another_tool_holds_are_not_free() {
    let root = tmp_root("usable");
    let p = |i: u32| format!("assets/c{i}/x.bin");
    let mounts = [AUDIO, COMMON, UI];
    let paths: Vec<String> = (0..4).map(p).collect();
    let mut wads: Vec<FakeWad> = Vec::new();
    for (i, m) in mounts.iter().enumerate() {
        wads.push((m, vec![(paths[i].as_str(), 0, noise(b"PROP", 100, i as u32 + 1))]));
    }
    wads.push(("DATA/FINAL/Global.wad.client", vec![("assets/g.bin", 0, noise(b"PROP", 50, 9))]));
    wads.push(("DATA/FINAL/Localized/Global.xx_XX.wad.client", vec![]));
    fake_install(&root, &wads);
    let mut cat = plain(&[1, 1, 1, 1]);
    for (i, w) in cat.wads.iter_mut().enumerate() {
        w.id = format!("usable_{i}");
        let h = crate::formats::wad::path_hash(&paths[i]);
        w.slots =
            vec![crate::catalog::ContainerSlot { p: paths[i].clone(), h: format!("{h:016x}"), t: 0, u: 100, c: 100 }];
        w.size_bytes = 12345;
    }
    crate::game::livecheck::test_support::register_catalog(&cat);
    let index = GameIndex::build(&root).unwrap();
    let locale = index.detect_locale().unwrap_or_else(|| "en_US".to_string());
    // Every mount is free and every container valid at some of them.
    let env = StackEnv::new(&index, &cat, &locale);
    let rules = env.without_mounts(&Default::default());
    assert_eq!(rules.mounts().len(), 3);
    assert!(rules.unusable().is_empty());
    for c in 0..4 {
        assert!((0..3).any(|m| rules.check(&[(c, m)]).is_ok()), "container {c} is valid at some replaceable mount");
    }
    // A mod of the stack patches Audio in place: no container over it.
    let rules = env.without_mounts(&[norm_path(AUDIO)].into_iter().collect());
    assert!(rules.mounts().iter().all(|m| m.rel != AUDIO) && rules.mounts().len() == 2);
    assert!(rules.unusable()[0].contains("patches DATA/FINAL/Audio.wad.client in place"), "{:?}", rules.unusable());
    // One holds a container of the catalog nobody here mounted: that one is not touched.
    cat.wads[1].size_bytes = std::fs::metadata(root.join(COMMON)).unwrap().len();
    crate::game::livecheck::test_support::register_catalog(&cat);
    assert_eq!(crate::packing::pack::detect_mounted_containers(&index, &cat).len(), 1);
    let env = StackEnv::new(&index, &cat, &locale);
    let rules = env.without_mounts(&Default::default());
    assert_eq!(rules.mounts().len(), 2);
    assert!(rules.mounts().iter().all(|m| m.rel != COMMON));
    assert!(rules.unusable()[0].contains("another tool"), "{:?}", rules.unusable());
    let _ = std::fs::remove_dir_all(&root);
}

/// Preference order Audio, Common, UI (when installed); never a WAD that only looks global. A WAD the
/// stack or an applied mod writes in place takes no container.
#[test]
fn mounts_of_an_install_without_containers() {
    let root = tmp_root("gen_mounts");
    let tex = "assets/ux/a.tex";
    fake_install(
        &root,
        &[
            ("DATA/FINAL/UI.wad.client", vec![(tex, 3, noise(b"TEX\0", 800, 1))]),
            ("DATA/FINAL/UI.fr_FR.wad.client", vec![(tex, 3, noise(b"TEX\0", 800, 2))]),
            (AUDIO, vec![("assets/sounds/x.bnk", 3, noise(b"BKHD", 800, 3))]),
            ("DATA/FINAL/Online.wad.client", vec![]),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let cat = Catalog::default();
    let rels = |r: &dyn PoolRules| r.mounts().iter().map(|m| m.rel.clone()).collect::<Vec<_>>();
    let env = StackEnv::new(&gi, &cat, "fr_FR");
    assert_eq!(rels(&env.without_mounts(&Default::default())), vec![AUDIO, "DATA/FINAL/UI.fr_FR.wad.client"]);
    // A mod writing UI.fr_FR in place: no container over it.
    let m = cond(
        "m",
        vec![part(
            PartKind::Generic,
            vec![],
            &[("data/final/ui.fr_fr.wad.client", crate::formats::wad::path_hash(tex))],
        )],
    );
    assert_eq!(rels(&env.without_mounts(&patched_by(&[&m]))), vec![AUDIO]);
    // So are WADs with slots patched in place by mods applied before.
    let st = crate::apply::state::tests::state_patching(&root, AUDIO);
    let env = StackEnv::with_active(&gi, &cat, "fr_FR", Some(&st), &root.join("cache")).unwrap();
    let rules = env.without_mounts(&Default::default());
    assert_eq!(rels(&rules), vec!["DATA/FINAL/UI.fr_FR.wad.client"]);
    assert!(rules.unusable()[0].contains("patches DATA/FINAL/Audio.wad.client in place"), "{:?}", rules.unusable());
    std::fs::remove_dir_all(&root).ok();
}
