//! Several mods sharing the containers for real, on a fake install: applied, read back the way the
//! game reads them, removed one by one, rolled back and restored.

use super::support::*;
use crate::apply::state::container::sha256_file;
use crate::apply::state::schema::{state_file, write_state};
use crate::apply::state::*;
use crate::files::norm_path;
use crate::formats::propbin::{
    decode_object, encode_object, fnv1a_32, BinField, BinObject, BinValue, PropBin, KIND_U32,
};
use crate::formats::rst::{key_hash, tests::table, StringTable};
use crate::formats::textures::tests::tiny_tex;
use crate::formats::wad;
use crate::planning::overrides::test_support::{bin_with_refs, noise};
use crate::planning::stack_solver::pool::is_size_refusal;
use crate::planning::stack_solver::{solve_and, ModConditions, StackSolution, StockLock};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const GLOBAL: &str = "DATA/FINAL/Global.wad.client";
/// Per mod: the stock WAD its files are in.
const MODS: [(&str, &str); 5] = [
    ("a", "DATA/FINAL/UI.wad.client"),
    ("b", GLOBAL),
    ("c", "DATA/FINAL/Shaders.wad.client"),
    ("d", "DATA/FINAL/UI.wad.client"),
    ("m", "DATA/FINAL/Maps/Shipping/Map11.wad.client"),
];
/// The WADs of [`Applied::with_champion`].
const ANA: &str = "DATA/FINAL/Champions/Ana.wad.client";
const BO: &str = "DATA/FINAL/Champions/Bo.wad.client";
const TEXTS: &str = "DATA/FINAL/Localized/Global.fr_FR.wad.client";
const TABLE: &str = "data/menu/en_us/lol.stringtable";
const RECORD: &str = "data/characters/ana/ana.bin";
const ALL: [&str; 4] = ["a", "b", "c", "d"];
/// Decoded sizes of the three files every mod needs a slot for: each fits the slots of one container
/// only (once the larger ones are taken).
const SIZES: [usize; 3] = [50_000, 28_000, 15_000];

/// Path of file `i` of mod `m`: longer than any synthesized path, so that the BIN naming it still
/// fits its slot once it names a container slot instead.
fn texture(m: &str, i: usize) -> String {
    let long: String =
        noise(b"", 110, (m.as_bytes()[0] as u32) * 7 + i as u32).iter().map(|b| (b'a' + b % 26) as char).collect();
    format!("assets/ux/{long}/{m}_{i}.dds")
}

fn bin_path(m: &str) -> String {
    format!("data/ux/{m}.bin")
}

/// The icon of [`Applied::with_script_icon`].
const ICON: &str = "assets/ux/icon.tex";

/// The object of the BIN of every mod that names no file: its `mValue` is 5 in the game.
const NUMBER: u32 = 0x2fff;

/// `bin` with the object [`NUMBER`], of the value `value`.
fn numbered(bin: &[u8], value: u32) -> Vec<u8> {
    let mut pb = PropBin::parse(bin).unwrap();
    let value = BinValue::Fixed(KIND_U32, value.to_le_bytes().to_vec());
    let o =
        BinObject { path_hash: NUMBER, class_hash: 0x5555, fields: vec![BinField { name: fnv1a_32("mValue"), value }] };
    pb.classes.push(o.class_hash);
    pb.objects.push(encode_object(&o).unwrap());
    pb.to_bytes()
}

fn small(m: &str) -> String {
    format!("assets/ux/{m}_small.dds")
}

/// What the mod ships for file `i`.
fn content(m: &str, i: usize) -> Vec<u8> {
    noise(b"DDS ", SIZES[i], (m.as_bytes()[0] as u32) * 100 + 2 * i as u32)
}

/// The BIN of mod `m` with the value `value` in [`NUMBER`].
fn bin_of(m: &str, value: u32) -> Vec<u8> {
    let names: Vec<String> = (0..3).map(|i| texture(m, i)).chain([small(m)]).collect();
    numbered(&bin_with_refs(&names.iter().map(String::as_str).collect::<Vec<_>>(), true), value)
}

/// What the tests ask of the mods [`MODS`].
impl Stage {
    /// An install with three containers of `per_container` slots, one per file size, and the archives of
    /// the mods.
    pub(super) fn shared(name: &str, per_container: usize) -> Stage {
        Stage::with_tft(name, per_container, 0)
    }

    /// The same install with `tft` files of Teamfight Tactics of each kind of slot in `Global`, which
    /// nothing of League names.
    fn with_tft(name: &str, per_container: usize, tft: usize) -> Stage {
        let mut wads: BTreeMap<&str, Files> = BTreeMap::new();
        for (m, wad_rel) in MODS {
            let e = wads.entry(wad_rel).or_default();
            let names: Vec<String> = (0..3).map(|i| texture(m, i)).chain([small(m)]).collect();
            for (i, n) in names.iter().enumerate() {
                e.push((n.clone(), 3, noise(b"DDS ", 600, 40 + i as u32)));
            }
            e.push((bin_path(m), 3, bin_of(m, 5)));
        }
        // Slots: type 3 of 60 KB, raw of 30 KB, type 3 of 20 KB.
        let kinds = [("large", 3, 60_000), ("raw", 0, 30_000), ("small", 3, 20_000)];
        if tft > 0 {
            let unused: Vec<String> =
                (0..tft).flat_map(|i| kinds.map(|k| format!("assets/ux/tft/{}_{i}.dds", k.0))).collect();
            let list = bin_with_refs(&unused.iter().map(String::as_str).collect::<Vec<_>>(), true);
            let slot = |(i, p): (usize, String)| (p, kinds[i % 3].1, noise(b"DDS ", kinds[i % 3].2, 700 + i as u32));
            wads.get_mut(GLOBAL).unwrap().extend(unused.into_iter().enumerate().map(slot));
            wads.insert("DATA/FINAL/TFTSet13.wad.client", vec![("data/tft/all.bin".into(), 3, list)]);
        }
        let containers: Vec<(String, Files)> = kinds
            .iter()
            .enumerate()
            .map(|(k, &(n, t, len))| {
                let file = |i| (format!("assets/old/{n}_{i}.dds"), t, noise(b"DDS ", len, (900 + k * 50 + i) as u32));
                (format!("{n}.wad.client"), (0..per_container).map(file).collect())
            })
            .collect();
        let s = Stage::with(name, wads.into_iter().collect(), &containers);
        for (m, wad_rel) in MODS {
            let mut files: Vec<_> = (0..3).map(|i| (wad_rel, texture(m, i), content(m, i))).collect();
            // Fits its stock slot: written in place.
            files.push((wad_rel, small(m), noise(b"DDS ", 500, 77)));
            s.pack(m, None, &files);
        }
        s
    }

    /// Whether the game shows mod `m`: its BIN names a file for each texture, found in exactly one
    /// installed WAD, with the mod's content. Returns the WADs the textures are in.
    pub(super) fn shown(&self, m: &str) -> Option<Vec<String>> {
        let found = self.large(m)?;
        let own = self.read(wad_of(m), wad::path_hash(&small(m)))?;
        own.starts_with(&noise(b"DDS ", 500, 77)).then_some(found)
    }

    /// A mod that sets the [`NUMBER`] of mod `m` to `value` with a `game_data.yaml`.
    pub(super) fn pack_edit(&self, name: &str, m: &str, value: u32) {
        let edit = format!("'0x{NUMBER:08x}':\n      mValue: {value}");
        self.pack(name, Some(&format!("modules:\n- target: {}\n  edits:\n  - {edit}\n", bin_path(m))), &[]);
    }

    /// A mod that brings its own BIN of mod `m`, with the [`NUMBER`] `value`.
    pub(super) fn pack_bin(&self, name: &str, m: &str, value: u32) {
        self.pack(name, None, &[(wad_of(m), bin_path(m), bin_of(m, value))]);
    }

    /// The [`NUMBER`] of mod `m` in the game.
    pub(super) fn number(&self, m: &str) -> u32 {
        let pb = PropBin::parse(&self.read(wad_of(m), wad::path_hash(&bin_path(m))).unwrap()).unwrap();
        let object = |i: usize| decode_object(pb.classes[i], &pb.objects[i]).unwrap();
        let o = (0..pb.objects.len()).map(object).find(|o| o.path_hash == NUMBER).unwrap();
        let BinValue::Fixed(KIND_U32, v) = &o.fields[0].value else { panic!("{o:?}") };
        u32::from_le_bytes(v[..].try_into().unwrap())
    }

    /// The stock BIN of mod `m`, as a lock names it.
    pub(super) fn bin_lock<'c>(&self, m: &str, c: &'c ModConditions) -> &'c StockLock {
        let of = |l: &&StockLock| l.wad == norm_path(wad_of(m)) && l.path_hash == wad::path_hash(&bin_path(m));
        c.locks.iter().find(of).unwrap()
    }

    /// [`Stage::shown`] for the three files that need a slot.
    fn large(&self, m: &str) -> Option<Vec<String>> {
        let bin = self.read(wad_of(m), wad::path_hash(&bin_path(m)))?;
        let pb = PropBin::parse(&bin).unwrap();
        let mut found = Vec::new();
        for i in 0..3 {
            // The STRING field of object `i` (see `bin_with_refs`).
            let blob =
                pb.objects.iter().find(|o| u32::from_le_bytes(o[0..4].try_into().unwrap()) == 0x1000 + i as u32)?;
            let n = u16::from_le_bytes(blob[11..13].try_into().unwrap()) as usize;
            let hash = wad::path_hash(std::str::from_utf8(&blob[13..13 + n]).unwrap());
            let mut at = self.read_everywhere(hash);
            assert_eq!(at.len(), 1, "{m} {i}: one WAD holds the file");
            let (rel, data) = at.remove(0);
            if !data.starts_with(&content(m, i)) {
                return None;
            }
            found.push(rel);
        }
        Some(found)
    }

    pub(super) fn all_shown(&self, mods: &[&str]) -> bool {
        mods.iter().all(|m| self.shown(m).is_some())
    }
}

/// The record of a champion with the name `key`.
fn ana_record(key: &str, number: u32) -> Vec<u8> {
    let class_hash = fnv1a_32("CharacterRecord");
    let fields = vec![
        BinField { name: fnv1a_32("name"), value: BinValue::String(key.into()) },
        BinField { name: fnv1a_32("number"), value: BinValue::Fixed(KIND_U32, number.to_le_bytes().to_vec()) },
    ];
    let object = encode_object(&BinObject { path_hash: 7, class_hash, fields }).unwrap();
    PropBin { classes: vec![class_hash], objects: vec![object], ..PropBin::default() }.to_bytes()
}

/// The stock WAD of mod `m`.
fn wad_of(m: &str) -> &'static str {
    MODS.iter().find(|x| x.0 == m).unwrap().1
}

fn holders(rw: &ReplacedWadBackup) -> Vec<String> {
    let mut v: Vec<String> = rw
        .piggyback
        .iter()
        .map(|p| Path::new(&p.owner_mod).file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn three_mods_share_three_containers_and_leave_one_by_one() {
    let s = Stage::shared("shared3", 3);
    let (sol, outcomes) = s.apply(&["a", "b", "c"]).unwrap();
    // The first mod mounts all three containers, the others only fill them.
    assert_eq!(
        outcomes.iter().map(|o| (o.mounts.len(), o.shared_mounts.len())).collect::<Vec<_>>(),
        vec![(3, 0), (0, 3), (0, 3)]
    );
    let st = s.state();
    assert_eq!(st.replaced_wads.len(), 3);
    for rw in &st.replaced_wads {
        assert_eq!(holders(rw), ["a", "b", "c"], "every container holds a file of every mod");
        assert!(rw.all_slots_tagged() && rw.used_offsets.len() == 3);
        assert_eq!(rw.built_sha256, sha256_file(&s.fk.game.join(&rw.target_rel)).unwrap());
    }
    for m in ["a", "b", "c"] {
        let mut at = s.shown(m).unwrap_or_else(|| panic!("{m} is shown"));
        at.sort();
        assert_eq!(at, MOUNTS, "{m}");
        assert!(s.record(m).is_current(LOCALE, &mod_content_id(&s.mod_path(m))));
    }
    // The plan does not depend on the order the mods were enabled in.
    {
        let clean = Stage::shared("shared3_order", 3);
        let index = clean.index();
        let env = clean.env(&index);
        let other = solve_and(&clean.conditions(&["c", "a", "b"], &env).unwrap(), &env, |sol, _| Ok(sol)).unwrap();
        let directives = |s: &StackSolution, tag: &str| {
            s.plans
                .iter()
                .map(|p| {
                    (p.mod_id.clone(), serde_json::to_string(&p.directives().normalized()).unwrap().replace(tag, ""))
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(directives(&sol, "shared3-"), directives(&other, "shared3_order-"));
    }

    // The middle one leaves: its stock files are back, nothing else moves.
    let before: Vec<Vec<u8>> = MOUNTS.iter().map(|m| fs::read(s.fk.game.join(m)).unwrap()).collect();
    assert!(s.remove("b"));
    let b_wad = s.fk.game.join(MODS[1].1);
    assert!(fs::read(&b_wad).unwrap() == s.stock[&b_wad], "b's WAD is stock again");
    for (m, b) in MOUNTS.iter().zip(&before) {
        assert!(fs::read(s.fk.game.join(m)).unwrap() == *b, "the containers were not touched");
    }
    assert!(s.all_shown(&["a", "c"]) && s.shown("b").is_none());
    let st = s.state();
    assert_eq!(st.mods_list().len(), 2);
    assert!(st.replaced_wads.iter().all(|rw| holders(rw) == ["a", "c"] && rw.used_offsets.len() == 2));

    // The mod that mounted them leaves: the containers pass to the one that is left.
    assert!(s.remove("a"));
    let st = s.state();
    assert!(
        st.replaced_wads.len() == 3
            && st.replaced_wads.iter().all(|rw| rw.owner_mod == s.mod_path("c").to_string_lossy())
    );
    assert!(s.shown("c").is_some());

    // The last one leaves: byte-identical stock files.
    assert!(s.remove("c"));
    s.assert_stock();
}

/// While mods are in the game, the install without them can still be read, and planned on: what a mod
/// needs is what it needed before, and a stack planned there is applied once the files are back.
#[test]
fn a_stack_is_planned_while_its_mods_are_in_the_game() {
    let s = Stage::shared("pristine", 3);
    let needs = |index: &GameIndex| serde_json::to_string(&s.conditions(&ALL, &s.env(index)).unwrap()).unwrap();
    let before = needs(&s.index());
    s.apply(&["a", "b", "d"]).unwrap();
    let index = pristine_index(&s.fk.game, &s.fk.state).unwrap();
    assert!(needs(&index) == before, "the containers and the changed slots do not show");
    for rel in s.wads() {
        let b = &s.stock[&s.fk.game.join(&rel)];
        assert_eq!(index.wad(&rel).unwrap().size, b.len() as u64);
        let toc = wad::Toc::parse(b).unwrap();
        for e in toc.iter() {
            let stock = decoded(e, chunk_of(b, e));
            assert!(index.read_hash(&rel, e.path_hash).unwrap().unwrap() == stock, "{rel} {:016x}", e.path_hash);
        }
    }
    // Planned now, applied after the files went back: the same index is still right.
    let env = s.env(&index);
    let conditions = s.conditions(&["c", "a"], &env).unwrap();
    solve_and(&conditions, &env, |_, planned| {
        restore_all(&s.fk.state)?;
        let mut applier = s.applier(false);
        planned.iter().try_for_each(|m| applier.apply_mod(&index, m).map(|_| ()))
    })
    .unwrap();
    assert!(s.all_shown(&["a", "c"]) && s.shown("b").is_none() && s.shown("d").is_none());
    s.restore();
}

/// New mods go next to the applied ones, which stay as they are; not where a container covers what
/// they write to.
#[test]
fn new_mods_go_next_to_the_applied_ones() {
    let s = Stage::shared("on_top", 3);
    s.apply(&["a", "b", "c"]).unwrap();
    assert!(s.remove("b") && s.remove("c"));
    let (st, a) = (s.state(), s.record("a"));
    s.add(&["c", "b"]).unwrap();
    assert!(s.all_shown(&["a", "b", "c"]));
    assert_eq!(s.record("a"), a);
    let mounts = |st: &ActiveState| {
        st.replaced_wads.iter().map(|rw| (rw.target_rel.clone(), rw.container_id.clone())).collect::<Vec<_>>()
    };
    assert_eq!(mounts(&s.state()), mounts(&st));
    // The containers are full.
    assert!(s.add(&["d"]).is_err() && s.shown("d").is_none());

    let covered = s.state().replaced_wads[0].target_rel.clone();
    let i = MOUNTS.iter().position(|m| norm_path(m) == norm_path(&covered)).unwrap();
    s.pack("under", None, &[(MOUNTS[i], format!("assets/stock/{i}.bin"), noise(b"PROP", 300, 5))]);
    let e = format!("{:#}", s.add(&["under"]).unwrap_err());
    assert!(e.contains("mounted container"), "{e}");
    for m in ["b", "a", "c"] {
        assert!(s.remove(m));
    }
    s.assert_stock();
}

#[test]
fn a_mod_that_fits_the_unused_tft_slots_mounts_nothing() {
    let s = Stage::with_tft("tft_alone", 1, 1);
    let (_, outcomes) = s.apply(&["a"]).unwrap();
    assert!(outcomes[0].mounts.is_empty() && outcomes[0].shared_mounts.is_empty());
    let st = s.state();
    assert!(st.replaced_wads.is_empty());
    // Its BIN and small file in the UI WAD, its three textures in unused slots.
    assert_eq!(st.patched_slots.iter().filter(|p| p.target_rel == GLOBAL).count(), 3);
    assert_eq!(s.shown("a").unwrap(), [GLOBAL; 3]);
    assert!(s.remove("a"));
    s.assert_stock();
}

#[test]
fn tft_slots_and_containers_are_shared_and_given_back() {
    let s = Stage::with_tft("tft_shared", 1, 1);
    // Room for one mod in the containers and one in the unused slots.
    assert!(s.apply(&["a", "b", "c"]).is_err());
    let (_, outcomes) = s.apply(&["a", "b"]).unwrap();
    assert_eq!(outcomes.iter().map(|o| o.mounts.len()).sum::<usize>(), 3);
    let at: Vec<Vec<String>> = ["a", "b"].iter().map(|m| s.shown(m).unwrap()).collect();
    assert_eq!(at.iter().flatten().filter(|w| *w == GLOBAL).count(), 3, "{at:?}");
    assert_eq!(s.state().replaced_wads.iter().map(|rw| rw.used_offsets.len()).sum::<usize>(), 3);

    // One mod leaves and comes back in the slots it had, while the containers are mounted.
    for m in ["a", "b"] {
        let record = s.record(m);
        let before = files_under(&s.fk.game);
        assert!(s.remove(m));
        assert!(s.shown(m).is_none() && s.shown(if m == "a" { "b" } else { "a" }).is_some());
        // Nothing else fits: the slots of the other mod are never offered.
        s.put_back(m, &record.directives, false).unwrap();
        assert_eq!(s.record(m), record);
        assert!(s.all_shown(&["a", "b"]));
        let now = files_under(&s.fk.game);
        for (p, b) in &before {
            assert!(now[p] == *b, "{m}: {} differs", p.display());
        }
        // Planned again, in what the other mod leaves free: the same room is found.
        assert!(s.remove(m));
        s.add(&[m]).unwrap();
        assert!(s.all_shown(&["a", "b"]));
        assert!(s.add(&["c"]).is_err() && s.all_shown(&["a", "b"]));
    }
    s.restore();
}

#[test]
fn restore_gives_back_byte_identical_stock_files_and_the_recorded_slots_apply_again() {
    let s = Stage::shared("shared_restore", 3);
    s.apply(&["a", "b", "c"]).unwrap();
    let applied = files_under(&s.fk.game);
    let records: Vec<(&str, AppliedRecord)> = ["a", "b", "c"].into_iter().map(|m| (m, s.record(m))).collect();
    s.restore();
    // As after a refused sync: every mod goes back into the slots it had, bytes and all.
    for (m, r) in &records {
        s.put_back(m, &r.directives, false).unwrap();
    }
    let again = files_under(&s.fk.game);
    for (p, b) in &applied {
        assert!(again[p] == *b, "{} differs when applied again", p.display());
    }
    // Recorded slots that cannot be used any more are an error, never another choice.
    assert!(s.remove("c"));
    let mut wrong = records[2].1.directives.clone();
    let cont = &mut wrong.parts[0].directives.containers;
    let (x, y) = (cont[0].slots[0].1, cont[1].slots[0].1);
    (cont[0].slots[0].1, cont[1].slots[0].1) = (y, x);
    assert!(s.put_back("c", &wrong, false).is_err());
    let mut none = records[2].1.directives.clone();
    none.parts[0].directives.containers.clear();
    assert!(s.put_back("c", &none, false).is_err(), "no slots");
    let taken = records[0].1.directives.clone();
    assert!(s.put_back("c", &taken, false).is_err(), "slots of another mod");
    assert!(s.all_shown(&["a", "b"]));
    assert_eq!(s.state().mods_list().len(), 2);
    s.restore();
}

#[test]
fn a_mod_joins_and_updates_in_the_slots_left_free() {
    let s = Stage::shared("shared_join", 4);
    s.apply(&["a", "b", "c"]).unwrap();
    let out = s.add(&["d"]).unwrap().remove(0);
    assert_eq!((out.mounts.len(), out.shared_mounts.len()), (0, 3), "no new container");
    assert!(s.all_shown(&ALL));
    // Turned off and on again, several times: the slots it left are free, though its bytes are still
    // there (`ReplacedWadBackup::freed_offsets`).
    for _ in 0..2 {
        assert!(s.remove("d") && s.shown("d").is_none());
        s.add(&["d"]).unwrap();
        assert!(s.all_shown(&ALL));
    }
    // Bytes nobody is known to have written are left alone.
    assert!(s.remove("d"));
    let mut st = s.state();
    st.replaced_wads.iter_mut().for_each(|rw| rw.freed_offsets.clear());
    write_state(&state_file(&s.fk.state), &st).unwrap();
    let err = s.add(&["d"]).unwrap_err();
    assert!(is_size_refusal(&err), "{err:#}");
    assert!(s.all_shown(&["a", "b", "c"]));
    // The whole stack planned again from the stock files has room.
    s.restore();
    s.apply(&["d", "c", "b", "a"]).unwrap();
    assert!(s.all_shown(&ALL));
    s.restore();
}

/// A mod whose stock WAD cannot be written fails after its files went into the shared containers: it
/// is taken out again, the others stay, and the slots are recorded as nobody's.
#[test]
fn a_failing_mod_is_rolled_back_and_the_others_stay() {
    let s = Stage::shared("shared_rollback", 3);
    let c_wad = s.fk.game.join(MODS[2].1);
    let read_only = |on: bool| {
        let mut p = fs::metadata(&c_wad).unwrap().permissions();
        p.set_readonly(on);
        fs::set_permissions(&c_wad, p).unwrap();
    };
    // Alone, it would have mounted the containers: the mounts are stock again.
    read_only(true);
    let err = s.apply(&["c"]).unwrap_err();
    assert!(format!("{err:#}").contains("everything this mod had applied was rolled back"), "{err:#}");
    s.assert_stock();

    // In a stack: the two before it stay.
    let err = s.apply(&["a", "b", "c"]).unwrap_err();
    assert!(format!("{err:#}").contains("everything this mod had applied was rolled back"), "{err:#}");
    let st = s.state();
    let mut names: Vec<String> = st.mods_list().iter().map(|m| m.mod_name.clone()).collect();
    names.sort();
    assert_eq!(names, ["mod a", "mod b"]);
    assert!(st.replaced_wads.iter().all(|rw| holders(rw) == ["a", "b"]));
    assert!(st.patched_slots.iter().all(|p| p.owner_mod != s.mod_path("c").to_string_lossy()));
    assert_eq!(read_applied_records(&s.fk.state).len(), 2);
    assert!(s.all_shown(&["a", "b"]));
    assert!(fs::read(&c_wad).unwrap() == s.stock[&c_wad]);
    read_only(false);
    s.restore();
    s.apply(&["a", "b", "c"]).unwrap();
    assert!(s.shown("c").is_some());
}

/// The state file as the previous version wrote it: slots of the container's owner without a tag,
/// directives naming mounts, applier 2. It loads, its mods count as outdated, and everything it
/// describes is restored to the byte.
#[test]
fn a_state_of_the_previous_version_is_read_and_restored() {
    let s = Stage::shared("shared_v2", 5);
    s.apply(&["a", "b"]).unwrap();
    let path = s.fk.state.join("active_state.json");
    let mut st: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for rw in st["replaced_wads"].as_array_mut().unwrap() {
        let owner = rw["owner_mod"].clone();
        rw["piggyback"].as_array_mut().unwrap().retain(|p| p["owner_mod"] != owner);
    }
    for (_, r) in st["applied_records"].as_object_mut().unwrap() {
        r["applier"] = 2.into();
        r["directives"] = serde_json::json!({"parts": [{"part": "generic", "directives": {"mounts": ["data/final/audio.wad.client"], "piggyback_mount": null}}]});
    }
    fs::write(&path, serde_json::to_vec_pretty(&st).unwrap()).unwrap();

    assert!(state_problem(&s.fk.state).is_none());
    let records = read_applied_records(&s.fk.state);
    assert_eq!(records.len(), 2);
    for m in ["a", "b"] {
        assert!(
            !s.record(m).is_current(LOCALE, &mod_content_id(&s.mod_path(m))),
            "{m} is applied again by the next sync"
        );
    }
    // Which slots are taken is still known, so nothing is overwritten.
    s.add(&["c"]).unwrap();
    assert!(s.all_shown(&["a", "b", "c"]));
    // The owner of the containers cannot leave alone (whose the untagged slots are is a guess): the
    // caller syncs the whole stack. A tagged mod can.
    assert!(!s.remove("a"));
    assert!(s.remove("b"));
    assert!(s.all_shown(&["a", "c"]));
    s.restore();
    s.apply(&["a", "b", "c"]).unwrap();
}

/// A dry run writes nothing into the install, sees the containers earlier mods would have mounted,
/// and its check notices any byte that should not have changed.
#[test]
fn a_dry_run_of_a_stack_is_checked_from_scratch() {
    let s = Stage::shared("shared_dry", 3);
    let index = s.index();
    let env = s.env(&index);
    let conditions = s.conditions(&["a", "b", "c"], &env).unwrap();
    solve_and(&conditions, &env, |_, planned| {
        let mut applier = s.applier(true);
        for m in planned {
            applier.apply_mod(&index, m)?;
        }
        assert_eq!(applier.dry_mounts.len(), 3);
        assert_eq!(applier.verify_dry_run(&index)?, 9);
        // The same mod twice: its slots are taken.
        assert!(applier.apply_mod(&index, &planned[0]).is_err());
        let file = applier.dry_mounts[0].file.clone();
        let good = fs::read(&file).unwrap();
        let spoil = |at: usize| {
            let mut b = good.clone();
            b[at] ^= 1;
            fs::write(&file, b).unwrap();
            format!("{:#}", applier.verify_dry_run(&index).unwrap_err())
        };
        let e = wad::Toc::parse(&good).unwrap().iter().next().copied().unwrap();
        for (at, why) in [(e.off as usize + 9, "checksum"), (wad::V3_HEADER_LEN + 20, "table of contents changed")] {
            let e = spoil(at);
            assert!(e.contains(why), "{e}");
        }
        Ok(())
    })
    .unwrap();
    assert!(!s.fk.state.join("active_state.json").exists());
    let now = files_under(&s.fk.game);
    assert!(s.stock.iter().all(|(p, b)| now[p] == *b), "the install was not touched");
}

/// A repair by the Riot client: every changed file holds its stock bytes again, written into the same
/// file on disk (`in_place`) or as a new one renamed over it.
fn repair(s: &Stage, in_place: bool) {
    for (p, b) in s.stock.iter().filter(|(p, b)| fs::read(p).unwrap() != **b) {
        if in_place {
            OpenOptions::new().write(true).truncate(true).open(p).unwrap().write_all(b).unwrap();
        } else {
            let t = p.with_extension("repair");
            fs::write(&t, b).unwrap();
            fs::rename(&t, p).unwrap();
        }
    }
}

/// The steps the "damaged record" message gives: repair, then delete the record. A container built next
/// never goes into a game file that is still the same file on disk as an old one (hardlink).
#[test]
fn a_repair_without_the_record_then_apply_and_restore_gives_stock() {
    for in_place in [true, false] {
        let s = Stage::shared(&format!("repair_no_record_{in_place}"), 3);
        s.apply(&["a"]).unwrap();
        repair(&s, in_place);
        assert_eq!(files_under(&s.fk.game), s.stock);
        fs::remove_file(s.fk.state.join("active_state.json")).unwrap();
        s.apply(&["a"]).unwrap();
        assert!(s.shown("a").is_some());
        s.restore();
    }
}

/// A repair of the same game version is noticed; nothing else is taken for one.
#[test]
fn a_repair_of_the_same_version_is_noticed() {
    let s = Stage::shared("repair_noticed", 3);
    assert_eq!((lost_files(&s.fk.state), changed_files(&s.fk.state).len()), (0, 0), "nothing applied");
    s.apply(&["a", "b"]).unwrap();
    assert_eq!(lost_files(&s.fk.state), 0);
    let files = changed_files(&s.fk.state);
    let not_stock = |p: &&PathBuf| s.stock.get(*p).is_some_and(|b| fs::read(p).unwrap() != **b);
    assert!(files[0].ends_with("active_state.json") && files.len() > 1 && files[1..].iter().all(|p| not_stock(&p)));
    assert!(s.remove("b"));
    assert_eq!(lost_files(&s.fk.state), 0, "one mod removed");
    repair(&s, false);
    let index = GameIndex::build(&s.fk.game).unwrap();
    assert!(game_patch_notice(&s.fk.state, index.fingerprint()).is_none(), "the same version");
    assert_eq!(lost_files(&s.fk.state), changed_files(&s.fk.state).len() - 1);
}

/// The slots of a part are backed up in one file. One damaged backup in it keeps that slot (and the
/// file) for the next restore; the others are restored.
#[test]
fn one_damaged_backup_never_costs_the_others() {
    let s = Stage::with_tft("shared_backup", 1, 4);
    s.apply(&["a", "b"]).unwrap();
    let st = s.state();
    let mut files: BTreeMap<String, Vec<&PatchedSlotBackup>> = BTreeMap::new();
    st.patched_slots.iter().for_each(|p| files.entry(p.backup_chunk_path.clone()).or_default().push(p));
    let (file, slots) = files.iter().max_by_key(|(_, v)| v.len()).unwrap();
    assert!(slots.len() > 1 && slots[1].backup_offset > 0, "{slots:?}");
    let good = fs::read(file).unwrap();
    let mut bad = good.clone();
    bad[slots[1].backup_offset as usize] ^= 1;
    fs::write(file, &bad).unwrap();
    let e = restore_all(&s.fk.state).unwrap_err().to_string();
    assert!(e.starts_with("1 file(s) could not be restored") && e.contains("damaged"), "{e}");
    let left = s.state().patched_slots;
    assert!(
        left.len() == 1
            && left[0].slot_offset == slots[1].slot_offset
            && left[0].backup_offset == slots[1].backup_offset
    );
    assert_eq!(files.keys().filter(|f| Path::new(f).exists()).count(), 1);
    fs::write(file, &good).unwrap();
    s.restore();
    assert!(!Path::new(file).exists());
}

/// Another copy of the app, with its own state folder, sees the mods applied to the install.
#[test]
fn mods_of_another_copy_are_seen() {
    let s = Stage::shared("other_copy", 3);
    let mine = s.fk.root.join("state2");
    fs::create_dir_all(&mine).unwrap();
    assert!(applied_by_another_copy(&s.fk.state, &mine, &s.fk.game).is_none(), "nothing applied");
    s.apply(&["a"]).unwrap();
    assert!(applied_by_another_copy(&s.fk.state, &mine, &s.fk.game).unwrap().contains("Another copy"));
    assert!(applied_by_another_copy(&s.fk.state, &s.fk.state, &s.fk.game).is_none(), "its own mods");
    assert!(applied_by_another_copy(&s.fk.state, &mine, &s.fk.root).is_none(), "another install");
}

/// For the tests of the app: an install with mod "a" applied.
pub(crate) struct Applied {
    stage: Stage,
    pub(crate) catalog: Catalog,
    pub(crate) game: PathBuf,
    pub(crate) state_dir: PathBuf,
    pub(crate) archive: PathBuf,
}

impl Applied {
    pub(crate) fn new(name: &str) -> Applied {
        Applied::with_room(name, 3)
    }

    /// With containers of `per_container` slots: every mod needs one in each.
    pub(crate) fn with_room(name: &str, per_container: usize) -> Applied {
        let s = Stage::shared(name, per_container);
        s.apply(&["a"]).unwrap();
        Applied {
            catalog: s.cat.clone(),
            game: s.fk.game.clone(),
            state_dir: s.fk.state.clone(),
            archive: s.mod_path("a"),
            stage: s,
        }
    }

    /// With one slot of 1.5 MB and one of 400 KB in its containers. Mods "a" and "b" each have a texture that
    /// takes the large one, or at a quarter of its size the small one (quality step 6), mod "u" one without
    /// compression that takes the small one once it is compressed (step 1).
    pub(crate) fn with_textures(name: &str) -> Applied {
        let mods = ["a", "b", "u"];
        let picture = |m: &str| texture(m, 0).replace(".dds", ".tex");
        let mut stock: Files = Vec::new();
        for (i, m) in mods.iter().enumerate() {
            stock.push((picture(m), 3, noise(b"TEX\0", 600, 40 + i as u32)));
            stock.push((bin_path(m), 3, bin_with_refs(&[&picture(m)], true)));
        }
        let slot = |n: &str, len, seed| (format!("assets/old/{n}.dds"), 3, noise(b"DDS ", len, seed));
        let files = vec![slot("large", 1_500_000, 1), slot("small", 400_000, 2)];
        let ui = MODS[0].1;
        let stage = Stage::with(name, vec![(ui, stock)], &[("old.wad.client".to_string(), files)]);
        for m in ["a", "b"] {
            stage.pack(m, None, &[(ui, picture(m), tiny_tex(1024, 1024))]);
        }
        let mut plain = b"TEX\0".to_vec();
        plain.extend_from_slice(&[0, 2, 0, 2, 1, 20, 0, 0]);
        plain.extend((0..512 * 512 * 4).map(|i| (i / 4096 * 40) as u8));
        stage.pack("u", None, &[(ui, picture("u"), plain)]);
        stage.apply(&["a"]).unwrap();
        Applied {
            catalog: stage.cat.clone(),
            game: stage.fk.game.clone(),
            state_dir: stage.fk.state.clone(),
            archive: stage.mod_path("a"),
            stage,
        }
    }

    /// With mod "a": a file that fits, and an icon only a script names, too large for its place.
    pub(crate) fn with_script_icon(name: &str) -> Applied {
        let (ui, fits) = (MODS[0].1, "assets/ux/fits.dds");
        let script = [b"\x1bLuaQ\0", ICON.as_bytes(), b"\0"].concat();
        let stock: Files = vec![
            (ICON.into(), 3, tiny_tex(32, 32)),
            (fits.into(), 3, noise(b"DDS ", 600, 1)),
            ("data/ux/icon.luaobj".into(), 3, script),
        ];
        let stage = Stage::with(name, vec![(ui, stock)], &[]);
        let icon: Vec<u8> = tiny_tex(128, 128).iter().enumerate().map(|(i, b)| b ^ ((i >= 12) as u8 * 0x55)).collect();
        stage.pack("a", None, &[(ui, ICON.into(), icon), (ui, fits.into(), noise(b"DDS ", 500, 2))]);
        stage.apply(&["a"]).unwrap();
        Applied {
            catalog: stage.cat.clone(),
            game: stage.fk.game.clone(),
            state_dir: stage.fk.state.clone(),
            archive: stage.mod_path("a"),
            stage,
        }
    }

    /// With a champion, and mods "a", "b" and "m" that each change another file of it, "r" one with its own record of it,
    /// "t" with its own texts, "pack" one that changes another champion too.
    pub(crate) fn with_champion(name: &str) -> Applied {
        let shown = "game_character_displayname_Ana";
        // Texts that end longer ones: the table has room to win.
        let long: Vec<(String, String)> = (1..60).map(|n| (format!("line_{n}"), "x".repeat(n))).collect();
        let mut texts = vec![(shown, "Ana"), ("game_character_skin_displayname_Ana_2", "Ana of the Sea")];
        texts.extend(long.iter().map(|(k, t)| (k.as_str(), t.as_str())));
        let (record, file) = (RECORD, |m: &str| format!("assets/characters/ana/{m}.dds"));
        let mut champion: Files = vec![(record.into(), 3, ana_record(shown, 5))];
        champion.extend(["a", "b", "m"].map(|m| (file(m), 3, noise(b"DDS ", 600, 1))));
        let bo: Files = vec![("assets/characters/bo/x.dds".into(), 3, noise(b"DDS ", 600, 1))];
        let stage =
            Stage::with(name, vec![(ANA, champion), (BO, bo), (TEXTS, vec![(TABLE.into(), 3, table(&texts))])], &[]);
        for (i, m) in ["a", "b", "m"].iter().enumerate() {
            stage.pack(m, None, &[(ANA, file(m), noise(b"DDS ", 500, 2 + i as u32))]);
        }
        stage.pack("r", None, &[(ANA, file("m"), noise(b"DDS ", 500, 9)), (ANA, record.into(), ana_record(shown, 6))]);
        let other = (BO, "assets/characters/bo/x.dds".to_string(), noise(b"DDS ", 500, 8));
        stage.pack("pack", None, &[(ANA, file("a"), noise(b"DDS ", 500, 7)), other]);
        stage.pack("t", None, &[(TEXTS, TABLE.into(), table(&[(shown, "Annie"), ("line_1", "y")]))]);
        stage.apply(&["a"]).unwrap();
        Applied {
            catalog: stage.cat.clone(),
            game: stage.fk.game.clone(),
            state_dir: stage.fk.state.clone(),
            archive: stage.mod_path("a"),
            stage,
        }
    }

    /// The text the game has for `key`.
    pub(crate) fn text(&self, key: &str) -> String {
        let data = self.stage.read(TEXTS, wad::path_hash(TABLE)).unwrap();
        let text = StringTable::parse(&data).unwrap().get(key_hash(key)).unwrap_or(b"?").to_vec();
        String::from_utf8(text).unwrap()
    }

    /// What the chat calls the champion of [`Applied::with_champion`], and the number in its record.
    pub(crate) fn in_chat(&self) -> (String, u32) {
        let bin = PropBin::parse(&self.stage.read(ANA, wad::path_hash(RECORD)).unwrap()).unwrap();
        let o = decode_object(bin.classes[0], &bin.objects[0]).unwrap();
        let BinValue::String(key) = &o.fields[0].value else { panic!("{o:?}") };
        let BinValue::Fixed(KIND_U32, n) = &o.fields[1].value else { panic!("{o:?}") };
        (self.text(std::str::from_utf8(key).unwrap()), u32::from_le_bytes(n[..].try_into().unwrap()))
    }

    /// Whether the icon of [`Applied::with_script_icon`] is another one than the game's.
    pub(crate) fn icon_changed(&self) -> bool {
        self.stage.read(MODS[0].1, wad::path_hash(ICON)).unwrap() != tiny_tex(32, 32)
    }

    /// The quality step mod `m` was applied at.
    pub(crate) fn step(&self, m: &str) -> u8 {
        self.stage.record(m).reduction
    }

    pub(crate) fn repair(&self) {
        repair(&self.stage, false);
    }

    /// Whether the game shows the mod.
    pub(crate) fn shown(&self) -> bool {
        self.shows("a")
    }

    /// Whether the game shows mod `m` (of [`MODS`]), all of it.
    pub(crate) fn shows(&self, m: &str) -> bool {
        self.stage.shown(m).is_some()
    }

    pub(crate) fn mod_path(&self, m: &str) -> PathBuf {
        self.stage.mod_path(m)
    }

    /// A mod with other content for the small picture of mod "a", and with `more` for its large ones.
    pub(crate) fn rival(&self, name: &str, more: bool) -> PathBuf {
        let wad_rel = MODS[0].1;
        let mut files = vec![(wad_rel, small("a"), noise(b"DDS ", 480, 99))];
        if more {
            files.extend((0..3).map(|i| (wad_rel, texture("a", i), noise(b"DDS ", SIZES[i] - 100, 5000 + i as u32))));
        }
        self.stage.pack(name, None, &files)
    }

    /// A mod that changes the number in the BIN of mod "m" to `value`.
    pub(crate) fn edit(&self, name: &str, value: u32) {
        self.stage.pack_edit(name, "m", value);
    }

    /// The number in the BIN of mod "m": 5 without mods.
    pub(crate) fn number(&self) -> u32 {
        self.stage.number("m")
    }

    /// Whether the small picture of mod "a" is the one of a [`Applied::rival`].
    pub(crate) fn rival_shown(&self) -> bool {
        self.stage.read(MODS[0].1, wad::path_hash(&small("a"))).unwrap().starts_with(&noise(b"DDS ", 480, 99))
    }

    /// Whether the large pictures of mod "a" are its own.
    pub(crate) fn large_shown(&self) -> bool {
        self.stage.large("a").is_some()
    }

    /// A mod with one file no slot can take.
    pub(crate) fn giant(&self, name: &str) -> PathBuf {
        self.stage.pack(name, None, &[(MODS[1].1, texture("b", 0), noise(b"DDS ", 900_000, 1))])
    }

    pub(crate) fn assert_stock(&self) {
        self.stage.assert_stock();
    }
}
