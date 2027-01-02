//! Tests of the apply state. Those with whole mods on made-up installs are in `shared` (containers) and
//! `shaders` (custom shaders); those of mods installed as one in `joined`, of taking mods off in `restore`.

use super::applier::merge_outcomes;
use super::backup::commit_state;
use super::container::{sha256_bytes, sha256_file, sha256_file_patched, wad_layout};
use super::directives::APPLIER_VERSION;
use super::index::stock_index_with;
use super::schema::stack_prefix_of;
use super::write_part::{check_mounts_and_patches, Target};
use super::*;
use crate::files::{norm_path, temp_sibling, write_atomic};
use crate::formats::wad;
use crate::planning::stack_solver::view::PoolSlots;
use std::fs;
use std::path::{Path, PathBuf};
use support::*;

mod joined;
mod restore;
mod shaders;
pub(crate) mod shared;
mod support;

pub(crate) use support::{cache_container, state_holding, state_patching};

#[test]
fn old_state_without_sha_fields_still_loads() {
    let old = r#"{
            "applied_at_unix": 1, "mod_name": "m", "mod_path": "C:/m.fantome", "champion": "kassadin",
            "skin_id": 0, "game_dir": "C:/Game",
            "replaced_wads": [{"target_rel": "DATA/FINAL/Audio.wad.client", "backup_path": "b",
                "orig_sha256": "aa", "built_wad_path": "w", "container_id": "c"}],
            "patched_slots": [{"target_rel": "DATA/FINAL/Champions/Kassadin.wad.client", "slot_offset": 7,
                "slot_csz": 9, "backup_chunk_path": "k", "orig_chunk_sha256": "bb", "stub_link_path": "s"}]
        }"#;
    let st: ActiveState = serde_json::from_str(old).expect("old state must load");
    assert_eq!(st.replaced_wads[0].built_sha256, "");
    assert_eq!(st.patched_slots[0].written_sha256, "");
    assert_eq!(st.mods_list().len(), 1);
    // And the new fields round-trip.
    let mut st2 = st.clone();
    st2.replaced_wads[0].built_sha256 = "cc".into();
    st2.patched_slots[0].written_sha256 = "dd".into();
    let back: ActiveState = serde_json::from_str(&serde_json::to_string(&st2).unwrap()).unwrap();
    assert_eq!(back.replaced_wads[0].built_sha256, "cc");
    assert_eq!(back.patched_slots[0].written_sha256, "dd");
}

#[test]
fn piggyback_ownership_is_per_mod_and_old_state_loads() {
    let old = r#"{"target_rel": "DATA/FINAL/UI.fr_FR.wad.client", "backup_path": "b", "orig_sha256": "a",
            "built_wad_path": "w", "container_id": "c", "used_offsets": [10, 20, 30], "owner_mod": "hud"}"#;
    let mut rw: ReplacedWadBackup = serde_json::from_str(old).unwrap();
    assert!(rw.piggyback.is_empty());
    // Legacy untagged offsets are kept (conservative).
    rw.forget_piggyback_of(|o| o == "map");
    assert_eq!(rw.used_offsets, vec![10, 20, 30]);
    rw.used_offsets.extend([40, 50]);
    rw.piggyback.push(PiggybackSlot { off: 40, owner_mod: "map".into() });
    rw.piggyback.push(PiggybackSlot { off: 50, owner_mod: "other".into() });
    let back: ReplacedWadBackup = serde_json::from_str(&serde_json::to_string(&rw).unwrap()).unwrap();
    assert_eq!(back.piggyback, rw.piggyback);
    rw.forget_piggyback_of(|o| o == "map");
    assert_eq!(rw.used_offsets, vec![10, 20, 30, 50]);
    assert_eq!(rw.piggyback, vec![PiggybackSlot { off: 50, owner_mod: "other".into() }]);
}

#[test]
fn sha256_of_patched_file_matches_patched_bytes() {
    let dir = std::env::temp_dir().join(format!("magnolia_sha_test_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let p = dir.join("f.bin");
    // > 1 MiB so a patch straddles the internal read-buffer boundary.
    let mut data: Vec<u8> = (0..(1024 * 1024 + 4096)).map(|i| (i % 251) as u8).collect();
    fs::write(&p, &data).unwrap();
    assert_eq!(sha256_file(&p).unwrap(), sha256_bytes(&data));

    let a = vec![0xAAu8; 100];
    let b = vec![0xBBu8; 3000];
    let off_b = 1024 * 1024 - 1000;
    let got = sha256_file_patched(&p, &[(10, &a), (off_b as u64, &b)]).unwrap();
    data[10..110].copy_from_slice(&a);
    data[off_b..off_b + 3000].copy_from_slice(&b);
    assert_eq!(got, sha256_bytes(&data));
    let _ = fs::remove_dir_all(&dir);
}

fn slots(mount: &str, container: &str, slots: &[(u64, u64)]) -> PoolSlots {
    PoolSlots { mount: mount.into(), container: container.into(), slots: slots.to_vec() }
}

fn pd(part: &str, containers: Vec<PoolSlots>) -> PartDirectives {
    PartDirectives {
        part: part.into(),
        directives: ApplyDirectives { containers, splits: Vec::new(), shaders: Vec::new() },
    }
}

#[test]
fn directives_compare_in_canonical_form() {
    let (audio, ui) = ("DATA\\FINAL\\Audio.wad.client", "DATA/FINAL/UI.fr_FR.wad.client");
    let a = ModDirectives {
        parts: vec![
            pd("skin:kayn", vec![slots(ui, "c2", &[(9, 90)]), slots(audio, "c1", &[(2, 20), (1, 10)])]),
            pd("game_data:map", vec![slots(audio, "c1", &[(3, 30)])]),
        ],
    };
    // Spelling and order do not matter.
    let same = ModDirectives {
        parts: vec![
            pd(
                "skin:kayn",
                vec![
                    slots("data/final/AUDIO.wad.client", "c1", &[(1, 10), (2, 20)]),
                    slots("data/final/ui.fr_fr.wad.client", "c2", &[(9, 90)]),
                ],
            ),
            pd("game_data:map", vec![slots("data/final/audio.wad.client", "c1", &[(3, 30)])]),
        ],
    };
    assert_eq!(a.normalized(), same.normalized());
    // Another slot, another payload in a slot, another container, another part: other directives.
    let with = |c: Vec<PoolSlots>| ModDirectives { parts: vec![pd("skin:kayn", c), a.parts[1].clone()] };
    let kept = slots(ui, "c2", &[(9, 90)]);
    for other in [
        with(vec![kept.clone(), slots(audio, "c1", &[(2, 20), (4, 10)])]),
        with(vec![kept.clone(), slots(audio, "c1", &[(2, 10), (1, 20)])]),
        with(vec![kept.clone(), slots(audio, "c3", &[(2, 20), (1, 10)])]),
        ModDirectives { parts: vec![pd("skin:zed", a.parts[0].directives.containers.clone()), a.parts[1].clone()] },
    ] {
        assert_ne!(a.normalized(), other.normalized());
    }
    let rec = AppliedRecord {
        skin_id: 0,
        locale: "fr_FR".into(),
        directives: a.normalized(),
        content: String::new(),
        applier: APPLIER_VERSION,
        reduction: 0,
        lossless: false,
        spare_used: Vec::new(),
        without: Vec::new(),
        under: Vec::new(),
        named: None,
    };
    let back: AppliedRecord = serde_json::from_str(&serde_json::to_string(&rec).unwrap()).unwrap();
    assert_eq!(back, rec);
    // One written by a version that no longer has the skin.
    let mut json = serde_json::to_value(&rec).unwrap();
    json.as_object_mut().unwrap().remove("skin_id");
    assert_eq!(serde_json::from_value::<AppliedRecord>(json).unwrap(), rec);
}

#[test]
fn outcomes_merge_across_parts() {
    let a = ApplyOutcome { mounts: vec!["b".into(), "a".into()], warnings: vec!["w1".into()], ..Default::default() };
    let b =
        ApplyOutcome { shared_mounts: vec!["a".into(), "p".into()], warnings: vec!["w1".into()], ..Default::default() };
    let m = merge_outcomes(vec![("kayn skin".into(), a.clone()), ("UI game_data".into(), b)]);
    assert_eq!(m.mounts, vec!["a".to_string(), "b".to_string()]);
    // Mounted by the mod itself, then used by its next part: only "p" is shared with other mods.
    assert_eq!(m.shared_mounts, vec!["p".to_string()]);
    assert_eq!(m.warnings, vec!["kayn skin: w1".to_string(), "UI game_data: w1".to_string()]);
    let single = merge_outcomes(vec![("x".into(), a)]);
    assert_eq!(single.warnings, vec!["w1".to_string()]);
}

#[test]
fn stack_index_never_reuses_a_live_prefix() {
    // Mods s0 and s1 applied, s0 removed: one mod left, but s1_* files are still live.
    let st = state_with(&["s1_replaced_0.wad.bak"], 1);
    assert_eq!(st.next_stack_idx(), 2);
    let st = state_with(&["s7_ui_slot_000.chunk", "s2_replaced_0.wad.bak", "notastack.bak"], 3);
    assert_eq!(st.next_stack_idx(), 8);
    assert_eq!(state_with(&[], 2).next_stack_idx(), 2);
    assert_eq!(stack_prefix_of("C:\\x\\s12_mount0_15.1_a.wad.client"), Some(12));
    assert_eq!(stack_prefix_of("C:/x/sx_mount0"), None);
}

#[test]
fn commit_state_keeps_one_entry_per_mod() {
    let dir = crate::planning::test_support::fresh_dir("commit");
    let p = dir.join("active_state.json");
    let e = |label: &str| AppliedModEntry {
        mod_name: "M".into(),
        mod_path: "C:\\mods\\m.fantome".into(),
        champion: label.into(),
        skin_id: 0,
    };
    let st = commit_state(&p, None, e("kayn"), Path::new("C:/G"), &[], &[]).unwrap();
    let st = commit_state(&p, Some(st), e("UI/HUD"), Path::new("C:/G"), &[], &[]).unwrap();
    let st = commit_state(&p, Some(st), e("UI/HUD"), Path::new("C:/G"), &[], &[]).unwrap();
    assert_eq!(st.mods_list().len(), 1);
    assert_eq!(st.mods_list()[0].champion, "kayn + UI/HUD");
    assert!(st.has_mod_path("c:/mods/M.fantome"));
    let other = AppliedModEntry { mod_path: "C:/mods/other.fantome".into(), ..e("zed") };
    let st = commit_state(&p, Some(st), other, Path::new("C:/G"), &[], &[]).unwrap();
    assert_eq!(st.mods_list().len(), 2);
    std::fs::remove_dir_all(&dir).ok();
}

/// A part is refused before anything is written when a container would go over a WAD with slots patched
/// in place, or when it patches a WAD a container replaces.
#[test]
fn a_wad_is_never_both_mounted_over_and_patched() {
    let (zed, audio) = ("DATA/FINAL/Champions/Zed.wad.client", "DATA/FINAL/Audio.wad.client");
    let cw = ContainerWad::default();
    let slot = wad::Toc::parse(&fake_wad(&[(1, b"aaaa".to_vec())]).0).unwrap().iter().next().copied().unwrap();
    // `mounts`: the part's new containers; `used`: mounted before it; `patched`: patched before it.
    let check = |mounts: &[&str], patches: &[&str], used: &[&str], patched: &[&str]| {
        let target = |m: &&str| Target {
            mount: m.to_string(),
            cw: &cw,
            joined: false,
            file: PathBuf::from("built"),
            identity: None,
        };
        let targets: Vec<Target> = mounts.iter().map(target).collect();
        let patches: Vec<StockSlotPatch> =
            patches.iter().map(|p| StockSlotPatch::new(p, &slot, b"bbbb".to_vec(), String::new())).collect();
        let set = |v: &[&str]| v.iter().map(|w| norm_path(w)).collect::<HashSet<String>>();
        check_mounts_and_patches(&targets, &patches, &set(used), &set(patched)).map_err(|e| e.to_string())
    };
    assert_eq!(check(&[audio], &[zed], &[], &[zed]), Ok(()));
    let err = check(&[zed], &[], &[], &[zed]).unwrap_err();
    assert!(err.contains("UNHANDLED: refusing to mount a container over") && err.contains(zed), "{err}");
    for (mounts, used) in [(vec![audio], vec![]), (vec![], vec![audio])] {
        let err = check(&mounts, &[audio], &used, &[]).unwrap_err();
        assert!(err.contains("a container is mounted over it"), "{err}");
    }
}

/// A commit numbers its records in the order they were made (mounts before slots) and keeps the layout of
/// the patched WADs; one that fails leaves no state and no backup of its own.
#[test]
fn a_commit_orders_its_records_or_leaves_nothing() {
    let fk = Fake::new("commit_order");
    let (mut before, _, _, _) = fk.patched("Zed.wad.client", "C:/mods/a.fantome", true);
    before.seq = 4;
    let mut st = fk.state_of(&["a"]);
    st.patched_slots = vec![before];
    let p = fk.state.join("active_state.json");
    let commit = |wad: &ReplacedWadBackup, slot: &PatchedSlotBackup| {
        let b = entry("b", "C:/mods/b.fantome");
        commit_state(&p, Some(st.clone()), b, &fk.game, std::slice::from_ref(wad), std::slice::from_ref(slot))
    };
    let (wad, _) = fk.replaced("Audio.wad.client", "C:/mods/b.fantome");
    let (slot, _, _, _) = fk.patched("Ahri.wad.client", "C:/mods/b.fantome", true);
    let gone = PatchedSlotBackup { target_rel: "DATA/FINAL/Champions/Gone.wad.client".into(), ..slot.clone() };
    assert!(commit(&wad, &gone).is_err());
    assert!(!p.exists() && !Path::new(&wad.backup_path).exists() && !Path::new(&slot.backup_chunk_path).exists());

    let (wad, _) = fk.replaced("Audio.wad.client", "C:/mods/b.fantome");
    let (slot, _, _, _) = fk.patched("Ahri.wad.client", "C:/mods/b.fantome", true);
    let got = commit(&wad, &slot).unwrap();
    assert_eq!(got.replaced_wads[0].seq, 5);
    assert_eq!(got.patched_slots[1].seq, 6);
    assert_eq!(got.patched_slots[1].wad_layout, wad_layout(&fk.game.join(&slot.target_rel)).unwrap());
    assert_eq!(load_state(&fk.state).unwrap().unwrap().patched_slots.len(), 2);
}

/// A damaged state is reported (never read as "no mods") and its backups are kept;
/// state and backups are written through a flushed temporary file.
#[test]
fn damaged_state_is_reported_and_backups_kept() {
    let fk = Fake::new("damaged_state");
    let (slot, _, _, _) = fk.patched("A.wad.client", "C:/mods/a.fantome", true);
    let mut st = state_with(&[], 1);
    st.game_dir = fk.game.to_string_lossy().into_owned();
    st.patched_slots = vec![slot.clone()];
    let sd = fk.write_state(&st);
    let full = fs::read(sd.join("active_state.json")).unwrap();
    fs::write(sd.join("active_state.json"), &full[..full.len() / 2]).unwrap();
    let err = format!("{:#}", load_state(&sd).unwrap_err());
    assert!(err.contains("damaged") && err.contains("Nothing was changed"), "{err}");
    assert!(state_problem(&sd).is_some());
    assert!(restore_all(&sd).is_err());
    assert!(remove_mod(&sd, "C:/mods/m0.fantome", "").is_err());
    assert!(stock_index(&fk.game, &sd).is_err());
    assert!(Path::new(&slot.backup_chunk_path).exists(), "backups are kept");
    // Atomic writes leave no temporary file and replace the content whole.
    write_atomic(&sd.join("active_state.json"), &full).unwrap();
    assert!(state_problem(&sd).is_none());
    assert!(!temp_sibling(&sd.join("active_state.json")).exists());
}

/// Mods applied to one League folder are never mixed with another one.
#[test]
fn apply_refuses_another_game_folder() {
    let fk = Fake::new("other_game_dir");
    let other = fk.root.join("OtherGame");
    fs::create_dir_all(other.join("DATA/FINAL")).unwrap();
    let mut st = state_with(&[], 1);
    st.game_dir = other.to_string_lossy().into_owned();
    let sd = fk.write_state(&st);
    let catalog = Catalog::default();
    let applier = Applier::new(&catalog, &fk.game, &sd, "en_US", true).unwrap();
    let err = applier.check_ready(Some(&st), Path::new("C:/mods/none.fantome")).unwrap_err().to_string();
    assert!(err.contains("another League folder"), "{err}");
    assert!(stock_index(&fk.game, &sd).is_err());
    assert!(applied_to_other_game_dir(&sd, &fk.game).is_some());
    // The same folder spelled differently is the same folder.
    let spelled = PathBuf::from(format!("{}/", other.to_string_lossy().to_uppercase()));
    assert!(applied_to_other_game_dir(&sd, &spelled).is_none());
}

/// A missing or damaged slot backup is an error for planning, never a silent fallback to the
/// on-disk (patched) bytes.
#[test]
fn missing_slot_backup_blocks_planning() {
    let fk = Fake::new("orig_chunks");
    let (slot, _, orig, _) = fk.patched("A.wad.client", "m", true);
    let mut st = state_with(&[], 1);
    st.patched_slots = vec![slot.clone()];
    assert_eq!(st.original_chunks().unwrap()[0].2, orig);
    fs::write(&slot.backup_chunk_path, b"x").unwrap();
    let err = st.original_chunks().unwrap_err().to_string();
    assert!(err.contains("damaged") && err.contains(&slot.backup_chunk_path), "{err}");
    fs::remove_file(&slot.backup_chunk_path).unwrap();
    assert!(st.original_chunks().unwrap_err().to_string().contains("cannot be read"));
    assert!(stock_index_with(&fk.game, Some(&st)).is_err());
}

/// A mod archive replaced at the same path is re-applied (its record no longer matches);
/// records from before content identities match any content.
#[test]
fn applied_record_tracks_the_archive_content() {
    let fk = Fake::new("content_id");
    let m = fk.root.join("m.fantome");
    fs::write(&m, b"one").unwrap();
    let rec = AppliedRecord {
        content: mod_content_id(&m),
        applier: APPLIER_VERSION,
        locale: "fr_FR".into(),
        ..AppliedRecord::default()
    };
    let current = |r: &AppliedRecord| r.is_current("fr_FR", &mod_content_id(&m));
    assert!(current(&rec));
    fs::write(&m, b"other content").unwrap();
    assert!(!current(&rec));
    assert!(current(&AppliedRecord { content: String::new(), ..rec.clone() }), "older records have no identity");
    let now = AppliedRecord { content: mod_content_id(&m), ..rec };
    assert!(current(&now));
    assert!(!current(&AppliedRecord { locale: "en_US".into(), ..now.clone() }));
    // A mod applied by an older applier (or before versions: 0) is applied again.
    assert!(!current(&AppliedRecord { applier: 0, ..now.clone() }), "a record from before applier versions");
    assert!(!current(&AppliedRecord { applier: APPLIER_VERSION - 1, ..now }));
    assert_eq!(mod_content_id(&fk.root.join("missing")), "");
}

/// Earlier parts' in-place writes and the state's patched slots are never free mounts.
#[test]
fn patched_wads_come_from_the_state_and_earlier_parts() {
    let fk = Fake::new("patched_wads");
    let (slot, _, _, _) = fk.patched("A.wad.client", "m", true);
    let mut st = state_with(&[], 1);
    st.patched_slots = vec![slot];
    let got = wads_with_patched_slots(Some(&st), ["DATA/FINAL/UI.fr_FR.wad.client"]);
    let want: HashSet<String> =
        ["data/final/champions/a.wad.client", "data/final/ui.fr_fr.wad.client"].iter().map(|s| s.to_string()).collect();
    assert_eq!(got, want);
    assert!(wads_with_patched_slots(None, Vec::<String>::new()).is_empty());
}
