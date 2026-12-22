//! Taking mods off: restoring records, removing one mod, the swap of a mount.

use super::support::*;
use crate::apply::state::backup::swap_in_built_wads;
use crate::apply::state::container::{sha256_bytes, sha256_file};
use crate::apply::state::restore::restore_records;
use crate::apply::state::*;
use crate::formats::wad::V3_HEADER_LEN;
use std::fs;
use std::path::{Path, PathBuf};

/// [`restore_records`] that must not fail; drops the handled backups, returns the warnings.
fn restore_ok(game: &Path, wads: &[ReplacedWadBackup], slots: &[PatchedSlotBackup]) -> Vec<String> {
    let run = restore_records(game, wads, slots);
    assert!(run.failures.is_empty(), "{:?}", run.failures);
    run.drop_obsolete();
    run.warnings
}

#[test]
fn restore_writes_back_only_what_magnolia_wrote() {
    let fk = Fake::new("restore_slots");
    // Ours -> restored.
    let (ours, p_ours, orig, _) = fk.patched("A.wad.client", "m", true);
    // Already stock -> untouched.
    let (stock, p_stock, orig_s, _) = fk.patched("B.wad.client", "m", true);
    write_at(&p_stock, stock.slot_offset, &orig_s);
    // Game updated the slot (new bytes, new checksum in the TOC) -> skipped, left alone, backup dropped.
    let (changed, p_changed, _, _) = fk.patched("C.wad.client", "m", true);
    write_at(&p_changed, changed.slot_offset, b"NEW-PATCH-BYTES17");
    write_at(&p_changed, (V3_HEADER_LEN + 32 + 24) as u64, &0xdead_beefu64.to_le_bytes());
    // File got shorter than the slot -> skipped.
    let (short, p_short, _, _) = fk.patched("D.wad.client", "m", true);
    fs::write(&p_short, b"RW").unwrap();
    // Legacy record (no written hash): restored when the TOC still has the slot ...
    let (legacy_ok, p_legacy_ok, orig_l, _) = fk.patched("E.wad.client", "m", false);
    // ... skipped when the WAD layout changed.
    let (legacy_moved, p_legacy_moved, _, _) = fk.patched("F.wad.client", "m", false);
    let (relaid, _) = fake_wad(&[(9, b"x".repeat(60))]);
    fs::write(&p_legacy_moved, relaid).unwrap();

    let all = vec![ours.clone(), stock.clone(), changed.clone(), short, legacy_ok.clone(), legacy_moved];
    let warnings = restore_ok(&fk.game, &[], &all);
    assert_eq!(slot_now(&p_ours, &ours), orig);
    assert_eq!(slot_now(&p_stock, &stock), orig_s);
    assert_eq!(slot_now(&p_changed, &changed), b"NEW-PATCH-BYTES17");
    assert_eq!(fs::read(&p_short).unwrap(), b"RW");
    assert_eq!(slot_now(&p_legacy_ok, &legacy_ok), orig_l);
    assert_eq!(fs::read(&p_legacy_moved).unwrap().len(), V3_HEADER_LEN + 32 + 60);
    assert_eq!(warnings.len(), 3, "{warnings:#?}");
    assert!(warnings.iter().any(|w| w.contains("C.wad.client")));
    assert!(warnings.iter().any(|w| w.contains("D.wad.client")));
    assert!(warnings.iter().any(|w| w.contains("F.wad.client")));
    // Every backup was handled and dropped.
    assert_eq!(fs::read_dir(&fk.backups).unwrap().count(), 0);
}

#[test]
fn overlapping_slot_patches_unwind_latest_first() {
    let fk = Fake::new("restore_overlap");
    let (first, path, orig, written1) = fk.patched("A.wad.client", "m1", true);
    // A second patch of the same slot, made later: its "original" is the first patch's bytes.
    let written2 = b"SECOND-PATCH-0017".to_vec();
    write_at(&path, first.slot_offset, &written2);
    let bak2 = fk.backups.join("second.chunk");
    fs::write(&bak2, &written1).unwrap();
    let second = PatchedSlotBackup {
        backup_chunk_path: bak2.to_string_lossy().into_owned(),
        orig_chunk_sha256: sha256_bytes(&written1),
        written_sha256: sha256_bytes(&written2),
        owner_mod: "m2".into(),
        ..first.clone()
    };
    let warnings = restore_ok(&fk.game, &[], &[first.clone(), second]);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(slot_now(&path, &first), orig);
}

#[test]
fn restore_replaced_wads_checks_the_container_is_still_mounted() {
    let fk = Fake::new("restore_wads");
    let (ours, t_ours) = fk.replaced("Audio.wad.client", "m");
    let (stock, t_stock) = fk.replaced("UI.xx_XX.wad.client", "m");
    fs::copy(&stock.backup_path, &t_stock).unwrap();
    let (changed, t_changed) = fk.replaced("Common.wad.client", "m");
    let (patched, _) = fake_wad(&[(12, b"new-patch-content".to_vec())]);
    fs::write(&t_changed, &patched).unwrap();
    // Legacy record without built hash, built file still present -> verified through it.
    let (mut legacy, t_legacy) = fk.replaced("Global.wad.client", "m");
    legacy.built_sha256.clear();

    let warnings = restore_ok(&fk.game, &[ours.clone(), stock.clone(), changed.clone(), legacy.clone()], &[]);
    assert_eq!(sha256_file(&t_ours).unwrap(), ours.orig_sha256);
    assert_eq!(sha256_file(&t_stock).unwrap(), stock.orig_sha256);
    assert_eq!(fs::read(&t_changed).unwrap(), patched, "a WAD the game replaced must be left alone");
    assert_eq!(sha256_file(&t_legacy).unwrap(), legacy.orig_sha256);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("Common.wad.client") && warnings[0].contains("backup was dropped"));
    assert_eq!(fs::read_dir(&fk.backups).unwrap().count(), 0);
    assert_eq!(fs::read_dir(fk.state.join("built")).unwrap().count(), 0);

    // Legacy record whose built file is gone: cannot verify -> skipped.
    let (mut lost, t_lost) = fk.replaced("Shaders.wad.client", "m");
    lost.built_sha256.clear();
    fs::remove_file(&lost.built_wad_path).unwrap();
    let before = fs::read(&t_lost).unwrap();
    let w = restore_ok(&fk.game, &[lost], &[]);
    assert_eq!(w.len(), 1);
    assert_eq!(fs::read(&t_lost).unwrap(), before);
}

#[test]
fn restore_and_remove_end_to_end_on_a_fake_install() {
    let fk = Fake::new("restore_e2e");
    let (slot_a, p_a, orig_a, _) = fk.patched("A.wad.client", "C:/mods/a.fantome", true);
    let (wad_a, t_a) = fk.replaced("Audio.wad.client", "C:/mods/a.fantome");
    let (slot_b, p_b, _, written_b) = fk.patched("B.wad.client", "C:/mods/b.fantome", true);
    let mut st = fk.state_of(&["a", "b"]);
    for m in &mut st.applied_mods {
        m.mod_name = "Same Name".into();
    }
    st.replaced_wads = vec![wad_a.clone()];
    st.patched_slots = vec![slot_a.clone(), slot_b.clone()];
    st.game_fingerprint = "1.2.3#abc".into();
    st.applied_records.insert("c:/mods/a.fantome".into(), AppliedRecord::default());
    let sd = fk.write_state(&st);

    assert!(game_patch_notice(&sd, "1.2.3#abc").is_none());
    let note = game_patch_notice(&sd, "1.3.0#def").unwrap();
    assert!(note.contains("1.2.3 -> 1.3.0"), "{note}");

    // Removing by an unknown path with a shared name removes nothing (names only match legacy entries).
    let (clean, _) = remove_mod(&sd, "C:/mods/other.fantome", "Same Name").unwrap();
    assert!(clean);
    assert_eq!(read_active_mods(&sd).len(), 2);

    // Remove "a" by path: its slot and WAD are restored, "b" is untouched.
    let (clean, warnings) = remove_mod(&sd, "c:\\mods\\A.fantome", "").unwrap();
    assert!(clean && warnings.is_empty(), "{warnings:?}");
    assert_eq!(slot_now(&p_a, &slot_a), orig_a);
    assert_eq!(sha256_file(&t_a).unwrap(), wad_a.orig_sha256);
    assert_eq!(slot_now(&p_b, &slot_b), written_b);
    let left = read_active_mods(&sd);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].mod_path, "C:/mods/b.fantome");
    assert!(read_applied_records(&sd).is_empty());

    // The game updates B's slot (bytes and TOC checksum), then a full restore: skipped with a
    // warning, state removed.
    write_at(&p_b, slot_b.slot_offset, b"GAME-UPDATE-BYTES");
    write_at(&p_b, (V3_HEADER_LEN + 32 + 24) as u64, &0xdead_beefu64.to_le_bytes());
    let warnings = restore_all(&sd).unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(slot_now(&p_b, &slot_b), b"GAME-UPDATE-BYTES");
    assert!(!sd.join("active_state.json").exists());
}

#[test]
fn remove_resyncs_only_when_another_mod_piggybacks() {
    let case = |name: &str, edit: &dyn Fn(&mut ReplacedWadBackup)| -> bool {
        let fk = Fake::new(name);
        let (mut wad_a, _) = fk.replaced("Audio.wad.client", "C:/mods/a.fantome");
        edit(&mut wad_a);
        let (slot_b, _, _, _) = fk.patched("B.wad.client", "C:/mods/b.fantome", true);
        let mut st = fk.state_of(&["a", "b"]);
        st.replaced_wads = vec![wad_a];
        st.patched_slots = vec![slot_b];
        for m in ["a", "b"] {
            st.skipped_files.insert(format!("c:/mods/{m}.fantome"), vec![format!("{m}.wad.client:x: skipped")]);
        }
        let sd = fk.write_state(&st);
        assert_eq!(read_skipped_files(&sd).len(), 2);
        let (clean, _) = remove_mod(&sd, "C:/mods/a.fantome", "").unwrap();
        assert_eq!(read_active_mods(&sd).len(), if clean { 1 } else { 2 }, "{name}");
        // A removed mod's skipped-file record goes with it.
        assert_eq!(read_skipped_files(&sd).contains_key("c:/mods/a.fantome"), !clean, "{name}");
        clean
    };
    // The mod's own offsets (a map part's addons in its own container): removed in place.
    assert!(case("rm_own", &|rw| rw.used_offsets = vec![300]));
    // A state of the previous version (only guests are tagged) with another mod in its container:
    // re-sync.
    assert!(!case("rm_guest", &|rw| {
        rw.used_offsets = vec![300, 400];
        rw.piggyback = vec![PiggybackSlot { off: 400, owner_mod: "C:/mods/b.fantome".into() }];
    }));
    // Every slot tagged: removed on its own, the container stays for the other mod.
    assert!(case("rm_tagged", &|rw| {
        rw.used_offsets = vec![300, 400];
        rw.piggyback = ["a", "b"]
            .iter()
            .zip([300, 400])
            .map(|(m, off)| PiggybackSlot { off, owner_mod: format!("C:/mods/{m}.fantome") })
            .collect();
    }));
    // Legacy state (no ownership tags): any used offset re-syncs.
    assert!(!case("rm_legacy", &|rw| {
        rw.used_offsets = vec![300];
        rw.built_sha256.clear();
    }));
}

/// Removing a mod from a container the previous version recorded (its owner's slots have no tag): the
/// guest leaves, the owner keeps its container and its slots.
#[test]
fn removing_a_guest_keeps_the_untagged_owner_mounted() {
    let fk = Fake::new("rm_guest_of_untagged");
    let (mut wad, target) = fk.replaced("Audio.wad.client", "C:/mods/owner.fantome");
    wad.used_offsets = vec![300, 400];
    wad.piggyback = vec![PiggybackSlot { off: 400, owner_mod: "C:/mods/guest.fantome".into() }];
    let mounted = fs::read(&target).unwrap();
    let mut st = fk.state_of(&["owner", "guest"]);
    st.replaced_wads = vec![wad];
    let sd = fk.write_state(&st);
    assert!(remove_mod(&sd, "C:/mods/guest.fantome", "").unwrap().0);
    assert_eq!(fs::read(&target).unwrap(), mounted, "the owner's container stays");
    let st = load_state(&sd).unwrap().unwrap();
    assert_eq!(st.replaced_wads[0].used_offsets, vec![300]);
    assert_eq!(st.replaced_wads[0].owner_mod, "C:/mods/owner.fantome");
}

#[test]
fn legacy_entries_without_a_path_are_removed_by_name() {
    let fk = Fake::new("remove_legacy");
    let (slot, p, orig, _) = fk.patched("A.wad.client", "legacy-owner", true);
    let mut st = fk.state_of(&["other"]);
    st.applied_mods.push(entry("Old Mod", ""));
    st.patched_slots = vec![slot.clone()];
    let sd = fk.write_state(&st);
    let (clean, _) = remove_mod(&sd, "", "old mod").unwrap();
    assert!(clean);
    assert_eq!(read_active_mods(&sd).len(), 1);
    // The legacy entry owned nothing by path, so its slot stays (a full restore handles it).
    assert_ne!(slot_now(&p, &slot), orig);
}

/// The swap never removes the mount before the container is in place.
#[test]
fn swap_never_leaves_the_mount_missing() {
    let fk = Fake::new("swap_atomic");
    let (mut rw, target) = fk.replaced("Audio.wad.client", "m");
    fs::copy(&rw.backup_path, &target).unwrap(); // stock again
    let stock = fs::read(&target).unwrap();
    // The container cannot be linked or copied (e.g. a full disk): the target is untouched.
    rw.built_wad_path = fk.root.join("state/built/gone").to_string_lossy().into_owned();
    assert!(swap_in_built_wads(&fk.game, std::slice::from_ref(&rw)).is_err());
    assert_eq!(fs::read(&target).unwrap(), stock);
    assert_eq!(
        fs::read_dir(target.parent().unwrap()).unwrap().count(),
        2,
        "no temporary file left (Champions + Audio)"
    );
    // A good container replaces it.
    let (good, _) = fk.replaced("Audio.wad.client", "m");
    fs::copy(&good.backup_path, &target).unwrap();
    swap_in_built_wads(&fk.game, std::slice::from_ref(&good)).unwrap();
    assert_eq!(sha256_file(&target).unwrap(), good.built_sha256);
}

/// A missing mount with a valid backup is restored, never dropped as "changed"; with a damaged backup it
/// stays recorded.
#[test]
fn missing_mount_with_a_valid_backup_is_restored() {
    let fk = Fake::new("missing_mount");
    let (rw, target) = fk.replaced("Audio.wad.client", "m");
    fs::remove_file(&target).unwrap();
    let w = restore_ok(&fk.game, std::slice::from_ref(&rw), &[]);
    assert!(w.is_empty(), "{w:?}");
    assert_eq!(sha256_file(&target).unwrap(), rw.orig_sha256);
    assert!(!Path::new(&rw.backup_path).exists());

    let (rw, target) = fk.replaced("UI.xx_XX.wad.client", "m");
    fs::remove_file(&target).unwrap();
    fs::write(&rw.backup_path, b"damaged").unwrap();
    let run = restore_records(&fk.game, std::slice::from_ref(&rw), &[]);
    assert_eq!(run.failures.len(), 1, "{:?}", run.warnings);
    assert!(run.keep_wads[0]);
    run.drop_obsolete();
    assert!(Path::new(&rw.backup_path).exists() && Path::new(&rw.built_wad_path).exists());
    assert!(!target.exists());
}

/// Mod A patched a slot of `UI.xx_XX` in place, then mod B mounted a container over the same
/// WAD (its backup is A's patched file). Returns the WAD, its stock bytes and the state folder.
fn patched_then_replaced(fk: &Fake, with_seq: bool) -> (PathBuf, Vec<u8>, PathBuf) {
    let rel = "DATA/FINAL/UI.xx_XX.wad.client";
    let chunks = [(1, b"aaaa".to_vec()), (2, ORIGINAL.to_vec())];
    let mut slot = fk.patch(rel, &chunks, "s0_slot.chunk", "C:/mods/a.fantome");
    let patched = fs::read(fk.game.join(rel)).unwrap();
    let (mut wad, target) = fk.replace(rel, &patched, "s1_replaced.wad.bak", "s1_c", "C:/mods/b.fantome");
    if with_seq {
        (slot.seq, wad.seq) = (1, 2);
    }
    let mut st = fk.state_of(&["a", "b"]);
    st.patched_slots = vec![slot];
    st.replaced_wads = vec![wad];
    (target, fake_wad(&chunks).0, fk.write_state(&st))
}

/// Patched slots and replaced WADs unwind together, latest first, so the WAD ends up stock and no backup
/// is dropped as "changed".
#[test]
fn container_over_a_patched_wad_restores_to_stock() {
    for with_seq in [true, false] {
        let fk = Fake::new(&format!("patched_then_replaced_{with_seq}"));
        let (target, stock, sd) = patched_then_replaced(&fk, with_seq);
        // Removing A alone would restore its slot under B's container: a full re-sync instead.
        let before = fs::read(&target).unwrap();
        assert!(!remove_mod(&sd, "C:/mods/a.fantome", "").unwrap().0);
        assert_eq!(fs::read(&target).unwrap(), before);
        assert_eq!(read_active_mods(&sd).len(), 2);
        let w = restore_all(&sd).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(fs::read(&target).unwrap(), stock, "seq={with_seq}");
        assert_eq!(fs::read_dir(&fk.backups).unwrap().count(), 0);
        assert!(!sd.join("active_state.json").exists());
    }
}

/// A piggyback recorded in the state whose write failed, never happened or was interrupted keeps the
/// mount restorable.
#[test]
fn piggyback_recorded_but_not_written_stays_restorable() {
    let fk = Fake::new("piggyback_unwritten");
    let (mut rw, target) = fk.replaced("Audio.wad.client", "m");
    rw.expect_rewrite("f".repeat(64)); // the hash after a write that did not happen
    assert_eq!(rw.prior_built_sha256.len(), 1);
    let w = restore_ok(&fk.game, std::slice::from_ref(&rw), &[]);
    assert!(w.is_empty(), "{w:?}");
    assert_eq!(sha256_file(&target).unwrap(), rw.orig_sha256);

    // Interrupted piggyback write: chunk bytes half written, layout unchanged.
    let (mut rw, target) = fk.replaced("UI.xx_XX.wad.client", "m");
    let len = fs::metadata(&target).unwrap().len();
    rw.expect_rewrite("e".repeat(64));
    write_at(&target, len - 4, b"TORN");
    let w = restore_ok(&fk.game, std::slice::from_ref(&rw), &[]);
    assert!(w.is_empty(), "{w:?}");
    assert_eq!(sha256_file(&target).unwrap(), rw.orig_sha256);
}

/// A half-written slot in a WAD whose layout is unchanged is restored from its backup.
#[test]
fn torn_slot_write_is_restored() {
    let fk = Fake::new("torn_slot");
    let (ps, path, orig, written) = fk.patched("T.wad.client", "m", true);
    let mut torn = orig.clone();
    torn[..8].copy_from_slice(&written[..8]);
    write_at(&path, ps.slot_offset, &torn);
    let w = restore_ok(&fk.game, &[], std::slice::from_ref(&ps));
    assert!(w.is_empty(), "{w:?}");
    assert_eq!(slot_now(&path, &ps), orig);
    assert!(!Path::new(&ps.backup_chunk_path).exists());
    // A state that did not record the layout cannot tell: left alone.
    let (mut ps, path, _, _) = fk.patched("U.wad.client", "m", true);
    ps.wad_layout.clear();
    write_at(&path, ps.slot_offset, &torn);
    assert_eq!(restore_ok(&fk.game, &[], std::slice::from_ref(&ps)).len(), 1);
}

/// One bad backup does not stop the restore: the others are restored, the bad one
/// stays recorded (with its owner) and is reported; once the game is repaired it clears.
#[test]
fn one_bad_backup_does_not_stop_the_restore() {
    let fk = Fake::new("bad_backup");
    let (slot_a, p_a, orig_a, _) = fk.patched("A.wad.client", "C:/mods/a.fantome", true);
    let (slot_b, p_b, orig_b, _) = fk.patched("B.wad.client", "C:/mods/b.fantome", true);
    let (wad_a, t_a) = fk.replaced("Audio.wad.client", "C:/mods/a.fantome");
    fs::remove_file(&slot_b.backup_chunk_path).unwrap();
    let mut st = fk.state_of(&["a", "b"]);
    st.applied_records.insert("c:/mods/b.fantome".into(), AppliedRecord::default());
    st.patched_slots = vec![slot_b.clone(), slot_a.clone()];
    st.replaced_wads = vec![wad_a.clone()];
    let sd = fk.write_state(&st);
    let err = format!("{:#}", restore_all(&sd).unwrap_err());
    assert!(err.contains("B.wad.client") && err.contains("could not be restored"), "{err}");
    assert_eq!(slot_now(&p_a, &slot_a), orig_a);
    assert_eq!(sha256_file(&t_a).unwrap(), wad_a.orig_sha256);
    let left = load_state(&sd).unwrap().unwrap();
    assert_eq!(left.patched_slots.len(), 1);
    assert!(left.replaced_wads.is_empty());
    assert_eq!(left.mods_list().len(), 1);
    assert_eq!(left.mods_list()[0].mod_path, "C:/mods/b.fantome");
    assert!(left.applied_records.is_empty(), "a partly restored mod is never taken as applied");
    // The game is repaired (stock bytes back): the next restore clears it.
    write_at(&p_b, slot_b.slot_offset, &orig_b);
    assert!(restore_all(&sd).unwrap().is_empty());
    assert!(!sd.join("active_state.json").exists());
}
