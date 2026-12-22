//! The catalog checks on small fake installs.

use super::deep::RIOT_MANIFEST_PREFIX;
use super::evaluate::{evaluate, short_rel, Evaluation};
use super::fetch::{parse_head_toc, toc_cache_path};
use super::live::LiveSide;
use super::refresh::detect_by_header;
use super::seeds::{embedded_seeds, Seed};
use super::select::{compatible, select_versions, VersionInfo};
use super::*;
use crate::catalog::{Catalog, ContainerSlot, ContainerWad, MountVerdict};
use crate::formats::wad::{Toc, TocEntry};
use crate::game::index::GameIndex;
use crate::game::livecheck::{self, fixed_mount_order, GameMode, LiveEnv};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

const LOC: &str = "fr_FR";

fn ent(h: u64, off: u32, typ: u8, csz: u32, usz: u32, ck: u64) -> TocEntry {
    TocEntry { path_hash: h, off, csz, usz, typ, subchunk_count: 0, duplicate: false, first_subchunk: 0, checksum: ck }
}

fn toc(entries: Vec<TocEntry>) -> Toc {
    Toc::from_entries((3, 4), entries)
}

fn rel(name: &str) -> String {
    format!("DATA/FINAL/{name}")
}

/// Writes a fake install WAD (header + TOC only).
fn write_wad(path: &Path, entries: &[TocEntry], sig: u8) {
    let mut out = vec![0u8; 272];
    out[..4].copy_from_slice(&[b'R', b'W', 3, 4]);
    out[4..260].fill(sig);
    out[268..272].copy_from_slice(&(entries.len() as u32).to_le_bytes());
    for e in entries {
        out.extend_from_slice(&e.path_hash.to_le_bytes());
        out.extend_from_slice(&e.off.to_le_bytes());
        out.extend_from_slice(&e.csz.to_le_bytes());
        out.extend_from_slice(&e.usz.to_le_bytes());
        out.push(e.typ | (e.subchunk_count << 4));
        out.push(e.duplicate as u8);
        out.extend_from_slice(&e.first_subchunk.to_le_bytes());
        out.extend_from_slice(&e.checksum.to_le_bytes());
    }
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, out).unwrap();
}

/// A fake install on disk (removed on drop).
struct Install {
    root: PathBuf,
    index: GameIndex,
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A small install: the fixed mount order (some WADs with entries, the others empty), the
/// Summoner's Rift map and its locale WAD (not a replaceable mount), ARAM's map, a champion, TFT
/// WADs (a set and the TFT map: mounted in no mode), another locale's UI WAD and
/// `Online.wad.client` (empty; mode unknown, so treated as mounted). `edit` may change it before
/// it is written.
fn install(edit: impl FnOnce(&mut BTreeMap<String, Vec<TocEntry>>)) -> Install {
    static N: AtomicU32 = AtomicU32::new(0);
    let root = std::env::temp_dir().join(format!(
        "magnolia_catupd_{}_{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    let mut wads: BTreeMap<String, Vec<TocEntry>> =
        fixed_mount_order(LOC).into_iter().map(|r| (r, Vec::new())).collect();
    let mut set = |name: &str, e: Vec<TocEntry>| {
        wads.insert(rel(name), e);
    };
    set("Global.wad.client", vec![ent(0x10, 300, 4, 10, 20, 0xA0)]);
    set("UI.wad.client", vec![ent(0x11, 300, 4, 10, 20, 0xA1)]);
    set("DATA.wad.client", vec![ent(0x12, 300, 4, 10, 20, 0xA2), ent(0x13, 400, 3, 10, 20, 0xA3)]);
    set("UI.fr_FR.wad.client", vec![ent(0x14, 300, 3, 10, 20, 0xA4)]);
    set("Maps/Shipping/Map11.wad.client", vec![ent(0x1D, 300, 3, 10, 20, 0xAD)]);
    set("Maps/Shipping/Map11.fr_FR.wad.client", vec![ent(0x1C, 300, 3, 10, 20, 0xAC)]);
    set("Maps/Shipping/Map12.wad.client", vec![ent(0x15, 300, 3, 10, 20, 0xA5)]);
    set("Champions/Ahri.wad.client", vec![ent(0x16, 300, 4, 10, 20, 0xA6)]);
    set("Champions/Ahri.fr_FR.wad.client", vec![ent(0x17, 300, 3, 10, 20, 0xA7)]);
    set("TFTSet9.wad.client", vec![ent(0x18, 300, 3, 10, 20, 0xA8), ent(0x19, 400, 4, 10, 20, 0xA9)]);
    set("Maps/Shipping/Map22.fr_FR.wad.client", vec![ent(0x1A, 300, 3, 10, 20, 0xAA)]);
    set("UI.en_US.wad.client", vec![ent(0x1B, 300, 3, 10, 20, 0xAB)]);
    set("Online.wad.client", Vec::new());
    edit(&mut wads);
    for (r, e) in &wads {
        write_wad(&root.join(r), e, 0x11);
    }
    let index = GameIndex::build(&root).unwrap();
    Install { root, index }
}

fn live(i: &Install) -> LiveSide<'_> {
    LiveSide::build(&i.index, LOC, &[]).unwrap()
}

/// The same install when the user plays only `enabled`.
fn with_modes<'a>(mut l: LiveSide<'a>, enabled: &[GameMode]) -> LiveSide<'a> {
    l.enabled = enabled.to_vec();
    l.compute_roles();
    l
}

/// Why the container is not valid at each mount.
fn reasons(ev: &Evaluation) -> Vec<&str> {
    ev.per_target.iter().flat_map(|t| t.reasons.iter().map(String::as_str)).collect()
}

/// Valid mounts, short names, preference order.
fn valid(ev: &Evaluation) -> Vec<&str> {
    ev.per_target.iter().filter(|t| t.valid).map(|t| short_rel(&t.target)).collect()
}

const ALL: [&str; 3] = ["Audio.wad.client", "Maps/Shipping/Common.fr_FR.wad.client", "UI.fr_FR.wad.client"];
const ALL_MODES: [GameMode; 3] = [GameMode::SummonersRift, GameMode::Aram, GameMode::Arena];
/// ARAM unticked (the disabled mode of the tests below).
const NO_ARAM: [GameMode; 2] = [GameMode::SummonersRift, GameMode::Arena];

#[test]
fn targets_are_the_replaceable_mounts() {
    let i = install(|_| {});
    let l = live(&i);
    let t: Vec<&str> = l.targets.iter().map(|m| short_rel(&m.rel)).collect();
    assert_eq!(t, ALL, "Map11.<locale> is installed but is not a mount");
    let pos: Vec<u32> = l.targets.iter().map(|m| m.pos).collect();
    assert_eq!(pos, vec![5, 12, 10]);
    assert_eq!(l.universe, ALL_MODES.to_vec(), "the TFT map is not a mode");
    assert_eq!(l.enabled, ALL_MODES.to_vec(), "every mode is played by default");
    assert!(l.disabled().is_empty());
}

#[test]
fn clean_container_is_valid_everywhere() {
    let i = install(|_| {});
    let c = toc(vec![ent(0x100, 300, 3, 50, 90, 1), ent(0x101, 400, 0, 70, 70, 2)]);
    let ev = evaluate(&c, &live(&i));
    assert_eq!(valid(&ev), ALL);
    assert_eq!(ev.slots.len(), 2);
    assert!(ev.per_target.iter().all(|t| t.findings.is_empty() && t.breaks.is_empty()), "{:?}", ev.per_target);
    assert!(ev.breaks_at_valid().is_empty());
}

#[test]
fn consistent_shared_paths_are_fine_but_not_slots() {
    // Shares DATA's type-3 entry and ARAM's map entry (same checksum/size).
    let i = install(|_| {});
    let c = toc(vec![ent(0x13, 300, 3, 10, 20, 0xA3), ent(0x15, 310, 3, 10, 20, 0xA5), ent(0x100, 320, 3, 50, 90, 1)]);
    let ev = evaluate(&c, &live(&i));
    assert_eq!(valid(&ev), ALL);
    assert_eq!(ev.shared, 2);
    assert_eq!(ev.slots.len(), 1);
    assert_eq!(ev.skipped.in_install, 2);
}

#[test]
fn any_inconsistency_in_a_played_mode_invalidates_including_champions_and_maps() {
    let i = install(|_| {});
    for (h, what) in [
        (0x16u64, "ahri"),
        (0x17, "ahri"),
        (0x15, "Map12.wad.client"),
        (0x1C, "Map11.fr_FR.wad.client"),
        (0x10, "Global.wad.client"),
    ] {
        let c = toc(vec![ent(h, 300, 3, 10, 20, 0xFFFF), ent(0x100, 320, 3, 50, 90, 1)]);
        let ev = evaluate(&c, &live(&i));
        assert!(valid(&ev).is_empty(), "{what}: {:?}", ev.per_target);
        assert!(reasons(&ev).iter().any(|r| r.contains(what)), "{what}: {:?}", reasons(&ev));
    }
    // Same checksum but another size is inconsistent too.
    let c = toc(vec![ent(0x13, 300, 3, 10, 21, 0xA3), ent(0x100, 320, 3, 50, 90, 1)]);
    assert!(valid(&evaluate(&c, &live(&i))).is_empty());
}

#[test]
fn inconsistency_with_the_target_itself_only_allows_that_target() {
    // An old UI.fr_FR: shares 0x14 with the installed UI.fr_FR, other contents.
    let i = install(|_| {});
    let c = toc(vec![ent(0x14, 300, 3, 10, 20, 0xBEEF), ent(0x100, 320, 3, 50, 90, 1)]);
    let ev = evaluate(&c, &live(&i));
    assert_eq!(valid(&ev), ["UI.fr_FR.wad.client"]);
}

#[test]
fn type4_rule_depends_on_mount_position() {
    let i = install(|_| {});
    let l = live(&i);
    // Type 4 shared with UI.wad.client (#4): invalid at every mount (all mount later).
    let c = toc(vec![ent(0x11, 300, 4, 10, 20, 0xA1), ent(0x100, 320, 3, 50, 90, 1)]);
    assert!(valid(&evaluate(&c, &l)).is_empty());
    // Type 4 shared with DATA.wad.client (#8): fine at Audio (#5) only.
    let c = toc(vec![ent(0x12, 300, 4, 10, 20, 0xA2), ent(0x100, 320, 3, 50, 90, 1)]);
    let ev = evaluate(&c, &l);
    assert_eq!(valid(&ev), ["Audio.wad.client"]);
    assert!(ev.per_target[2].reasons[0].contains("DATA.wad.client"), "{:?}", ev.per_target[2]);
    // Type 4 shared with a champion or a mode map (mounted after every mount): fine.
    for h in [0x16u64, 0x15] {
        let ck = if h == 0x16 { 0xA6 } else { 0xA5 };
        let c = toc(vec![ent(h, 300, 4, 10, 20, ck), ent(0x100, 320, 3, 50, 90, 1)]);
        assert_eq!(valid(&evaluate(&c, &l)), ALL, "{h:x}");
    }
    // Type-3 container entry shared (consistently) with an earlier type-4 entry: the rule is
    // about the container's entry type.
    let c = toc(vec![ent(0x11, 300, 3, 10, 20, 0xA1), ent(0x100, 320, 3, 50, 90, 1)]);
    assert_eq!(valid(&evaluate(&c, &l)), ALL);
}

#[test]
fn what_breaks_only_disabled_modes_is_a_warning() {
    let i = install(|_| {});
    let l = with_modes(live(&i), &NO_ARAM);
    // Another checksum than the installed ARAM map: only ARAM breaks, ARAM is unticked -> valid
    // everywhere, recorded.
    let c = toc(vec![ent(0x15, 300, 3, 10, 20, 0xFFFF), ent(0x100, 320, 3, 50, 90, 1)]);
    let ev = evaluate(&c, &l);
    assert_eq!(valid(&ev), ALL);
    assert!(ev.per_target.iter().all(|t| t.breaks == vec![GameMode::Aram]), "{:?}", ev.per_target);
    assert_eq!(ev.breaks_at_valid().keys().copied().collect::<Vec<_>>(), vec![GameMode::Aram]);
    // Once ARAM is played, the same findings are errors.
    assert!(valid(&evaluate(&c, &live(&i))).is_empty());
}

#[test]
fn tft_wads_constrain_nothing() {
    let i = install(|_| {});
    let l = live(&i);
    // Another checksum than the installed TFT map, and a type-4 entry shared with a TFT set:
    // TFT WADs are mounted in no mode, so nothing breaks and nothing is reported.
    for c in [
        toc(vec![ent(0x1A, 300, 3, 10, 20, 0xFFFF), ent(0x100, 320, 3, 50, 90, 1)]),
        toc(vec![ent(0x19, 300, 4, 10, 20, 0xA9), ent(0x100, 320, 3, 50, 90, 1)]),
    ] {
        let ev = evaluate(&c, &l);
        assert_eq!(valid(&ev), ALL);
        assert!(ev.per_target.iter().all(|t| t.breaks.is_empty() && t.findings.is_empty()), "{:?}", ev.per_target);
        assert!(ev.slots_in_disabled.is_empty());
    }
}

#[test]
fn saved_tft_modes_are_dropped_on_load() {
    // Catalogs of older versions name TFT as a mode: they still load, without it.
    let mut w = serde_json::to_value(ContainerWad::default()).unwrap();
    w["breaks_modes"] = serde_json::json!(["Tft", "Aram"]);
    w["verdicts"] = serde_json::json!([{"mount": "x", "findings": [{"message": "m", "modes": ["Tft"]}]}]);
    let w: ContainerWad = serde_json::from_value(w).unwrap();
    assert_eq!(w.breaks_modes, vec![GameMode::Aram]);
    assert!(w.verdicts[0].findings[0].modes.is_empty());
    let c: Catalog = serde_json::from_str(
        r#"{"schema_version":1,"key_min_patch":"","verified_against_patch":"","wads":[],"universe":["SummonersRift","Tft",{"OtherMap":453}],"disabled_modes":["Tft"]}"#,
    )
    .unwrap();
    assert_eq!(c.universe, vec![GameMode::SummonersRift, GameMode::OtherMap(453)]);
    assert!(c.disabled_modes.is_empty());
}

#[test]
fn slot_rules() {
    let i = install(|_| {});
    let mut dup = ent(0x104, 600, 3, 50, 90, 5);
    dup.duplicate = true;
    let c = toc(vec![
        ent(0x100, 300, 3, 50, 90, 1), // slot
        ent(0x101, 400, 0, 70, 70, 2), // slot (type 0)
        ent(0x102, 500, 3, 40, 80, 3), // shares its chunk with 0x103
        ent(0x103, 500, 3, 40, 80, 3),
        dup,                               // duplicate flag
        ent(0x105, 700, 4, 40, 80, 6),     // type 4: never a slot
        ent(0x106, 800, 2, 40, 80, 7),     // link: never a slot
        ent(0x107, 900, 3, 0, 0, 8),       // empty
        ent(0x17, 1000, 3, 10, 20, 0xA7),  // exists (consistently) in a champion locale WAD
        ent(0x1C, 1100, 3, 10, 20, 0xAC),  // exists in the Summoner's Rift locale WAD
        ent(0x18, 1200, 3, 10, 20, 0xA8),  // exists only in a TFT WAD: mounted in no mode, usable
        ent(0x15, 1500, 3, 10, 20, 0xA5),  // exists in ARAM's map: usable only while ARAM is off
        ent(0x1B, 1300, 3, 10, 20, 0x01),  // exists only in another locale's WAD: never mounted
        ent(0x108, 1400, 3, 10, 20, 0x09), // known name the engine probes
    ]);
    let names: HashMap<u64, String> =
        [(0x108u64, "levels/map11/aipath.aimesh_ngrid".to_string())].into_iter().collect();
    let ev = evaluate(&c, &live(&i).with_names(names.clone()));
    let hs: Vec<u64> = ev.slots.iter().map(|e| e.path_hash).collect();
    assert_eq!(hs, vec![0x100, 0x101, 0x18, 0x1B]);
    assert_eq!(ev.skipped.shared_chunk, 3);
    assert_eq!(ev.skipped.empty, 1);
    assert_eq!(ev.skipped.in_install, 3);
    assert_eq!(ev.skipped.engine_probed, 1);
    assert!(ev.slots_in_disabled.is_empty());
    // ARAM unticked: its path is usable, and reported.
    let no_aram = with_modes(live(&i), &NO_ARAM).with_names(names);
    let ev = evaluate(&c, &no_aram);
    let hs: Vec<u64> = ev.slots.iter().map(|e| e.path_hash).collect();
    assert_eq!(hs, vec![0x100, 0x101, 0x18, 0x15, 0x1B]);
    assert_eq!(ev.skipped.in_install, 2);
    assert_eq!(ev.slots_in_disabled, vec![(GameMode::Aram, 1)]);
    // Champion WADs block slots even when no League mode is played.
    let none = with_modes(live(&i), &[]);
    let ev = evaluate(&c, &none);
    assert!(!ev.slots.iter().any(|e| e.path_hash == 0x17));
}

#[test]
fn no_usable_slot_is_invalid() {
    let i = install(|_| {});
    let c = toc(vec![ent(0x13, 300, 3, 10, 20, 0xA3)]);
    let ev = evaluate(&c, &live(&i));
    assert!(valid(&ev).is_empty());
    assert!(reasons(&ev)[0].contains("no usable slot"));
}

#[test]
fn excluded_and_other_locale_wads_are_not_checked() {
    let i = install(|_| {});
    // UI.fr_FR holds a mounted container: excluded, still a mount.
    let l =
        LiveSide::build(&i.index, LOC, &[(rel("UI.fr_FR.wad.client"), "holds a mounted container".into())]).unwrap();
    assert_eq!(l.targets.len(), 3);
    assert_eq!(l.excluded.len(), 1);
    assert!(l.ignored.iter().any(|(r, _)| r.ends_with("UI.en_US.wad.client")), "{:?}", l.ignored);
    // A WAD whose mode cannot be told from its name is checked like a mounted one.
    assert!(!l.ignored.iter().any(|(r, _)| r.ends_with("Online.wad.client")), "{:?}", l.ignored);
    // 0x14 lived in the excluded WAD: not seen; 0x1B lives in another locale's WAD.
    let c = toc(vec![ent(0x14, 300, 3, 10, 20, 0xBEEF), ent(0x1B, 310, 3, 10, 20, 0xBEEF)]);
    let ev = evaluate(&c, &l);
    assert_eq!(valid(&ev), ALL);
    assert_eq!(ev.slots.len(), 2);
}

#[test]
fn missing_mounts_are_not_offered() {
    let i = install(|w| {
        w.remove(&rel("Maps/Shipping/Common.fr_FR.wad.client"));
    });
    let l = live(&i);
    let t: Vec<&str> = l.targets.iter().map(|m| short_rel(&m.rel)).collect();
    assert_eq!(t, ["Audio.wad.client", "UI.fr_FR.wad.client"]);
}

#[test]
fn unreadable_installed_wad_fails_the_check() {
    let i = install(|_| {});
    std::fs::write(i.root.join(rel("Maps/Shipping/Map12.wad.client")), b"garbage").unwrap();
    let index = GameIndex::build(&i.root).unwrap();
    let e = LiveSide::build(&index, LOC, &[]).err().expect("must fail");
    assert!(format!("{e:#}").contains("Map12.wad.client"), "{e:#}");
}

#[test]
fn pair_compatibility_needs_two_valid_mounts_that_work() {
    let i = install(|_| {});
    let ix = &i.index;
    let audio = rel("Audio.wad.client");
    let ui = rel("UI.fr_FR.wad.client");
    let both = vec![audio.clone(), ui.clone()];
    let a = toc(vec![ent(0x200, 300, 3, 10, 20, 1), ent(0x201, 310, 3, 10, 20, 2)]);
    let same = toc(vec![ent(0x200, 900, 3, 10, 20, 1)]);
    let other = toc(vec![ent(0x201, 900, 3, 10, 20, 3)]);
    let t4 = toc(vec![ent(0x200, 900, 4, 10, 20, 1)]);
    let disjoint = toc(vec![ent(0x300, 900, 3, 10, 20, 1)]);
    assert!(compatible(ix, LOC, &a, &both, &same, &both).is_ok());
    let e = compatible(ix, LOC, &a, &both, &other, &both).unwrap_err();
    assert!(e.contains("checksum"), "{e}");
    // The type-4 copy must not mount later: fine when it can take Audio (#5) while `a` takes
    // UI.fr_FR (#10), not when it can only mount later.
    assert!(compatible(ix, LOC, &a, &both, &t4, &both).is_ok());
    assert!(compatible(ix, LOC, &a, std::slice::from_ref(&audio), &t4, std::slice::from_ref(&ui)).is_err());
    // Sharing paths, they need two different valid mounts; sharing none, nothing to check.
    assert!(compatible(ix, LOC, &a, std::slice::from_ref(&audio), &same, std::slice::from_ref(&audio)).is_err());
    assert!(compatible(ix, LOC, &a, &both, &disjoint, &both).is_ok());
}

#[test]
fn version_selection_prefers_safe_then_compatible_versions() {
    let v = |path: &str, mounts: usize, breaks: usize, slots: usize, patch: (u32, u32)| VersionInfo {
        path: path.into(),
        mounts,
        breaks,
        slots,
        capacity: slots as u64 * 10,
        patch,
    };
    let versions = vec![
        v("a", 3, 0, 100, (15, 8)),   // 0: more slots, incompatible with b
        v("a", 3, 0, 50, (15, 13)),   // 1: compatible with b
        v("b", 3, 0, 80, (15, 13)),   // 2
        v("c", 3, 1, 1000, (16, 16)), // 3: breaks a disabled mode
        v("c", 3, 0, 10, (14, 2)),    // 4
        v("d", 3, 0, 5, (16, 1)),     // 5: valid at more mounts, incompatible with b
        v("d", 1, 0, 500, (16, 2)),   // 6
    ];
    let bad = [(0usize, 2usize), (5, 2)];
    let compat = |x: usize, y: usize| !bad.contains(&(x.min(y), x.max(y)));
    let mut picks = select_versions(&versions, &compat);
    picks.sort();
    assert_eq!(picks, vec![1, 2, 4, 5]);
    // Without conflicts, the bigger version wins.
    let mut picks = select_versions(&versions, &|_, _| true);
    picks.sort();
    assert_eq!(picks, vec![0, 2, 4, 5]);

    // Two families released together: switching one path at a time cannot leave the mixed
    // pick (each single move trades one conflict for another), the same-patch start can.
    let versions = vec![
        v("x", 3, 0, 300, (15, 8)),  // 0
        v("x", 3, 0, 200, (15, 13)), // 1
        v("y", 3, 0, 300, (15, 8)),  // 2
        v("y", 3, 0, 200, (15, 13)), // 3
        v("z", 3, 0, 100, (15, 13)), // 4
    ];
    let bad = [(0usize, 4usize), (2, 4), (0, 3), (1, 2)];
    let compat = |x: usize, y: usize| !bad.contains(&(x.min(y), x.max(y)));
    let mut picks = select_versions(&versions, &compat);
    picks.sort();
    assert_eq!(picks, vec![1, 3, 4]);
}

#[test]
fn catalog_verdicts_are_what_the_live_check_computes() {
    let i = install(|_| {});
    let l = live(&i);
    let empty = Catalog::default();
    let env = LiveEnv::new(&i.index, LOC, &empty, &[]);
    assert_eq!(env.verdict_key(), l.verdict_key());
    // ARAM unticked on both sides (the key does not depend on the ticked modes).
    let (l, env) = (with_modes(l, &NO_ARAM), env.with_modes(NO_ARAM.to_vec()));
    let c =
        toc(vec![ent(0x15, 300, 3, 10, 20, 0xFFFF), ent(0x12, 310, 4, 10, 20, 0xA2), ent(0x100, 320, 3, 50, 90, 1)]);
    let ev = evaluate(&c, &l);
    for t in &ev.per_target {
        assert_eq!(env.check_toc(&c, &t.target).findings, t.findings, "{}", t.target);
        assert_eq!(env.check_toc(&c, &t.target).is_valid(), t.valid, "{}", t.target);
    }
    // Recorded in a catalog container, they are reused without reading the container (no
    // TOC registered, no cache dir needed) — and ignored under another key.
    let mut cw = ContainerWad {
        id: "test:verdicts".into(),
        verdicts: ev
            .per_target
            .iter()
            .map(|t| MountVerdict { mount: t.target.clone(), findings: t.findings.clone() })
            .collect(),
        verdict_key: l.verdict_key(),
        ..Default::default()
    };
    let audio = rel("Audio.wad.client");
    let v = env.validity(&cw, &audio).unwrap();
    assert!(v.is_valid());
    assert_eq!(v.disabled_only().keys().copied().collect::<Vec<_>>(), vec![GameMode::Aram]);
    assert!(!env.validity(&cw, &rel("UI.fr_FR.wad.client")).unwrap().is_valid());
    cw.verdict_key.push('x');
    assert!(env.catalog_findings(&cw, &audio).is_none());
    let busy = LiveEnv::new(&i.index, LOC, &empty, &[rel("UI.fr_FR.wad.client")]);
    cw.verdict_key = l.verdict_key();
    assert!(busy.catalog_findings(&cw, &audio).is_none(), "another set of non-stock WADs");
}

#[test]
fn key_fingerprint_needs_an_empty_v3_wad() {
    let mut w = vec![0u8; 272];
    w[..4].copy_from_slice(&[b'R', b'W', 3, 4]);
    w[10] = 0x55;
    let k = key_fingerprint(&w).unwrap();
    let mut w2 = w.clone();
    w2[10] = 0x56;
    assert_ne!(key_fingerprint(&w2).unwrap(), k);
    // Checksum field (260..268) is not part of the signature.
    let mut w3 = w.clone();
    w3[262] = 1;
    assert_eq!(key_fingerprint(&w3).unwrap(), k);
    let mut nonempty = w.clone();
    nonempty[268] = 1;
    assert!(key_fingerprint(&nonempty).is_none());
    assert!(key_fingerprint(&w[..271]).is_none());
}

#[test]
fn refresh_reasons() {
    let dir = std::env::temp_dir().join(format!("magnolia_catupd_reason_{}", std::process::id()));
    let mut cat = Catalog::default();
    assert!(refresh_reason(&cat, "16.24.1#aa", "fr_FR", &dir).unwrap().contains("not been checked"));
    cat.verified_fingerprint = "16.24.1#aa".into();
    cat.verified_locale = "fr_FR".into();
    // Checked without recording the rules: refresh.
    assert!(refresh_reason(&cat, "16.24.1#aa", "fr_FR", &dir).unwrap().contains("older validity rules"));
    cat.rules_key = "lab v1 disabled []".into();
    assert!(refresh_reason(&cat, "16.24.1#aa", "fr_FR", &dir).unwrap().contains("game modes"));
    cat.rules_key = livecheck::rules_key();
    assert!(refresh_reason(&cat, "16.24.1#aa", "fr_FR", &dir).is_none());
    assert!(refresh_reason(&cat, "16.24.1#aa", "", &dir).is_none());
    assert!(refresh_reason(&cat, "16.25.1#bb", "fr_FR", &dir).unwrap().contains("16.24.1 -> 16.25.1"));
    assert!(refresh_reason(&cat, "16.24.1#aa", "en_US", &dir).unwrap().contains("locale"));
    // An incomplete last refresh of the same install asks for another one.
    let rep = RefreshReport { game_fingerprint: "16.24.1#aa".into(), unchecked: 2, ..Default::default() };
    std::fs::create_dir_all(dir.join("catalog")).unwrap();
    std::fs::write(report_path(&dir), serde_json::to_vec(&rep).unwrap()).unwrap();
    assert!(refresh_reason(&cat, "16.24.1#aa", "fr_FR", &dir).unwrap().contains("2 container"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn embedded_seeds_parse() {
    let s = embedded_seeds();
    assert!(!s.seeds.is_empty());
    let mut ids = HashSet::new();
    for seed in &s.seeds {
        assert!(seed.full_path.to_ascii_lowercase().starts_with("data/final/"), "{}", seed.id());
        assert!(seed.manifest.starts_with(RIOT_MANIFEST_PREFIX), "{}", seed.id());
        assert!(!seed.toc.is_empty(), "{}", seed.id());
        assert!(major_minor(&seed.patch).is_some(), "{}", seed.id());
        assert!(ids.insert(seed.id().to_ascii_lowercase()), "duplicate seed {}", seed.id());
    }
}

#[test]
fn live_side_from_disk_detects_mounted_container_and_key() {
    // A container (old TFT WAD) hardlinked over UI.fr_FR.
    let container = [ent(0x300, 400, 3, 10, 20, 0x5), ent(0x301, 500, 3, 10, 20, 0x6)];
    let i = install(|w| {
        w.insert(rel("UI.fr_FR.wad.client"), container.to_vec());
    });
    let root = &i.root;
    write_wad(&root.join("seed.wad.client"), &container, 0x33);
    let seed_bytes = std::fs::read(root.join("seed.wad.client")).unwrap();
    // The installed copy was written with another signature byte: rewrite it identically.
    write_wad(&root.join(rel("UI.fr_FR.wad.client")), &container, 0x33);
    let index = GameIndex::build(root).unwrap();
    let seed = Seed {
        patch: "14.2".into(),
        wad_path: "TFT_Set10.wad.client".into(),
        full_path: "DATA/FINAL/TFT_Set10.wad.client".into(),
        manifest: String::new(),
        size_bytes: seed_bytes.len() as u64,
        key: String::new(),
        toc: Vec::new(),
        origin: "test".into(),
    };
    let found = detect_by_header(&index, [(&seed, seed_bytes.as_slice())]);
    assert_eq!(found, vec![(rel("UI.fr_FR.wad.client"), "14.2:TFT_Set10.wad.client".to_string())]);
    let ex: Vec<(String, String)> = found.into_iter().map(|(r, id)| (r, format!("mounted {id}"))).collect();
    let l = LiveSide::build(&index, LOC, &ex).unwrap();
    // Key: the empty WADs' signature.
    let mut empty = vec![0u8; 272];
    empty[..4].copy_from_slice(&[b'R', b'W', 3, 4]);
    empty[4..260].fill(0x11);
    assert_eq!(l.key, key_fingerprint(&empty));
    // UI.fr_FR (mounted) is excluded and still a mount; UI.en_US (other locale) is ignored.
    assert_eq!(l.excluded.len(), 1, "{:?}", l.excluded);
    assert!(l.ignored.iter().any(|(r, _)| r.ends_with("UI.en_US.wad.client")));
    assert_eq!(l.targets.len(), 3);
    // The container itself is then valid (its paths are not seen in the install).
    let (_, t) = parse_head_toc(&seed_bytes).unwrap();
    assert_eq!(valid(&evaluate(&t, &l)), ALL);
}

#[test]
fn toc_cache_round_trip() {
    let dir = std::env::temp_dir().join(format!("magnolia_catupd_toccache_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    write_wad(&dir.join("w.wad.client"), &[ent(0x1, 300, 3, 10, 20, 0x5)], 0x11);
    let bytes = std::fs::read(dir.join("w.wad.client")).unwrap();
    let p = toc_cache_path(&dir, "14.11", "Maps/Shipping/Map22.fr_FR.wad.client", 1234);
    assert!(p.starts_with(dir.join("tocs")));
    assert!(cached_toc(&dir, "14.11", "Maps/Shipping/Map22.fr_FR.wad.client", 1234).is_none());
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, &bytes).unwrap();
    let t = cached_toc(&dir, "14.11", "Maps/Shipping/Map22.fr_FR.wad.client", 1234).unwrap();
    assert_eq!(t.len(), 1);
    assert!(
        cached_toc(&dir, "14.11", "Maps/Shipping/Map22.fr_FR.wad.client", 1235).is_none(),
        "size is part of the name"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A whole refresh without the network: the table of contents of every candidate is in the download
/// cache, but for one that cannot be fetched.
#[test]
fn refresh_checks_every_candidate_and_saves_the_catalog() {
    let container: Vec<TocEntry> = (0x700..0x703).map(|h| ent(h, h as u32 * 100, 3, 10, 20, 7)).collect();
    // No WAD of the install is empty, so its signing key is unknown and rules nobody out.
    let mut n = 0x9000;
    let i = install(|w| {
        for e in w.values_mut().filter(|e| e.is_empty()) {
            n += 1;
            e.push(ent(n, 300, 3, 10, 20, n));
        }
        w.insert(rel("Maps/Shipping/Common.fr_FR.wad.client"), container.clone());
    });
    std::fs::write(i.root.join("content-metadata.json"), r#"{"version":"16.24.1+test"}"#).unwrap();
    let state = i.root.join("state");
    let cache = |s: &Seed, entries: &[TocEntry]| {
        write_wad(&toc_cache_path(&state.join("cache"), &s.patch, &s.wad_path, s.size_bytes), entries, 0x11)
    };
    let seeds = embedded_seeds().seeds;
    for (n, s) in (0u32..).zip(&seeds) {
        let h = 0x1_0000 + 0x100 * n as u64;
        let mut e = vec![
            ent(h, 300, 3, 50 + n, 90 + n, 1),
            ent(h + 1, 5000, 0, 70 + n, 70 + n, 2),
            ent(h + 2, 9000, 3, 40 + n % 5, 200 + n, 3),
        ];
        match n % 7 {
            1 => e.push(ent(0x16, 9900, 3, 10, 20, 0xBAD)), // conflicts with a champion
            2 => e.push(ent(0x12, 9900, 4, 10, 20, 0xA2)),  // type 4 from DATA: valid at Audio only
            3 => e.push(ent(0x5000, 9900, 3, 10, 20, n as u64)), // conflicts with others of this kind
            4 => e.push(ent(0x1D, 9900, 3, 10, 20, 0xAD)),  // same file as in the map: not a slot
            5 => e.push(ent(h + 3, 9000, 3, 40 + n % 5, 200 + n, 3)), // shares a chunk
            6 => e = vec![ent(0x13, 300, 3, 10, 20, 0xA3)], // no slot
            _ => {}
        }
        cache(s, &e);
    }
    let old = |wad_path: &str, size_bytes: u64, champion: Option<&str>| ContainerWad {
        id: format!("9.9:{wad_path}"),
        patch: "9.9".into(),
        wad_path: wad_path.into(),
        full_path: rel(wad_path),
        manifest: "no manifest".into(),
        size_bytes,
        champion: champion.map(str::to_string),
        slots: vec![ContainerSlot { p: "assets/known.tex".into(), h: format!("{:016x}", 0x700), t: 3, u: 20, c: 10 }],
        ..Default::default()
    };
    let previous = Catalog {
        wads: vec![
            old("Mounted.wad.client", 368, None),
            old("Offline.wad.client", 5, None),
            old("Champions/Ahri.wad.client", 6, Some("ahri")),
        ],
        ..Default::default()
    };
    let mounted = Seed {
        patch: "9.9".into(),
        wad_path: "Mounted.wad.client".into(),
        full_path: String::new(),
        manifest: String::new(),
        size_bytes: 368,
        key: String::new(),
        toc: Vec::new(),
        origin: String::new(),
    };
    cache(&mounted, &container);

    let steps = std::sync::Mutex::new(Vec::new());
    let opts = RefreshOptions {
        game_dir: &i.root,
        state_dir: &state,
        locale: LOC,
        previous: &previous,
        extra_excluded: vec![(rel("Maps/Shipping/Map12.wad.client"), "held by a mod".into())],
        deep: false,
    };
    let (catalog, report) = refresh(&opts, &|s| steps.lock().unwrap().push(s)).unwrap();
    assert_eq!(report.net_requests, 0);
    assert_eq!(report.candidates.len(), seeds.len() + 2);
    assert_eq!(report.unchecked, 1);
    assert_eq!(report.retired.len(), 1);
    assert_eq!(report.valid + report.dropped, seeds.len() + 1);
    let of_kind = |k: usize| seeds.iter().skip(k).step_by(7).map(Seed::id).collect::<HashSet<_>>();
    let (conflict, no_slot) = (of_kind(1), of_kind(6));
    for c in report.candidates.iter().filter(|c| c.origin != "previous-catalog") {
        let bad = conflict.contains(&c.id) || no_slot.contains(&c.id);
        assert_eq!(c.status == "dropped", bad, "{}: {}", c.id, c.reason);
    }
    // One version per WAD path, each as the catalog lists it.
    let paths: HashSet<String> = catalog.wads.iter().map(|w| w.wad_path.to_ascii_lowercase()).collect();
    assert_eq!((paths.len(), catalog.wads.len()), (report.selected, report.selected));
    assert!(catalog.wads.iter().any(|w| !w.incompatible_with.is_empty()));
    // The mounted container is recognised by its header, checked, and keeps the slot name known before.
    assert_eq!(catalog.excluded_mounted.len(), 2, "{:?}", catalog.excluded_mounted);
    assert!(catalog.excluded_mounted[0].contains("9.9:Mounted.wad.client, identical header"));
    let m = catalog.wads.iter().find(|w| w.id == "9.9:Mounted.wad.client").unwrap();
    assert_eq!((m.slots.len(), m.slots[0].p.as_str()), (3, "assets/known.tex"));
    assert_eq!(catalog.verified_against_patch, "16.24");
    // What was saved is what the next start loads; the candidate that was not checked asks for more.
    let saved = Catalog::load(&state).unwrap();
    assert_eq!(serde_json::to_string(&saved).unwrap(), serde_json::to_string(&catalog).unwrap());
    assert_eq!(last_report(&state).unwrap().selected, report.selected);
    let index = GameIndex::build(&i.root).unwrap();
    let why = refresh_reason(&saved, index.fingerprint(), LOC, &state).unwrap();
    assert!(why.contains("1 container(s) could not be checked"), "{why}");
    // A language that is not installed: checked for the one mods are planned with.
    let (other, _) = refresh(&RefreshOptions { locale: "xx_XX", ..opts }, &|_| ()).unwrap();
    assert_eq!(other.verified_locale, LOC);
}
