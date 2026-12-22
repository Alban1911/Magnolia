use super::refs::bin_path_strings;
use super::*;
use crate::formats::mod_reader::ModEntry;
use crate::formats::propbin::{is_prop_like, PropBin};
use crate::formats::wad;
use crate::game::index::GameIndex;
use crate::planning::test_support::{entry, loaded_mod};
use anyhow::Result;
use std::collections::HashSet;

fn bin(deps: &[&str]) -> Vec<u8> {
    PropBin { dependencies: deps.iter().map(|d| d.as_bytes().to_vec()).collect(), ..Default::default() }.to_bytes()
}

#[test]
fn skin_bin_choice() {
    // Hashed (no hint) and named bins, two champions, any skin id.
    let m = loaded_mod(vec![
        entry("ahri.wad.client", "data/characters/ahri/skins/skin7.bin", false, bin(&[])),
        entry("ahri.wad.client", "data/characters/ahri/skins/skin3.bin", true, bin(&[])),
        entry("zed.wad.client", "data/characters/zed/skins/skin0.bin", false, bin(&[])),
        entry("ahri.wad.client", "assets/x.tex", true, b"TEX\0....".to_vec()),
    ]);
    let bins = detect_skin_bins(&m);
    assert_eq!(bins.len(), 3);
    let choose =
        |champion: &str, id: u32| chosen_skin_bins(&bins, champion, id).first().map(|b| (b.skin_id, b.entry_index));
    // The user's slot exists in the mod: that one.
    assert_eq!(choose("ahri", 7), Some((7, 0)));
    // Not in the mod: the lowest skin id the mod has, whatever the user's slot.
    assert_eq!(choose("ahri", 0), Some((3, 1)));
    assert_eq!(choose("ahri", 42), Some((3, 1)));
    assert_eq!(choose("zed", 5), Some((0, 2)));
    assert!(choose("kayn", 0).is_none());
}

#[test]
fn locale_segments() {
    let p = "assets/sounds/wwise2016/vo/en_us/characters/kayn/skins/base/kayn_base_vo_events.bnk";
    assert_eq!(
        with_path_locale(p, "fr_fr").as_deref(),
        Some("assets/sounds/wwise2016/vo/fr_fr/characters/kayn/skins/base/kayn_base_vo_events.bnk")
    );
    // Only whole path segments count.
    assert_eq!(with_path_locale("assets/x/xen_usx/y.bnk", "fr_fr"), None);
    assert_eq!(with_path_locale("assets/sfx/a.bnk", "fr_fr"), None);
}

#[test]
fn exact_strings_have_no_guessed_variants() {
    let mut pb = PropBin::default();
    let path = b"assets/sounds/x/foo_events.bnk";
    let mut blob = Vec::new();
    blob.extend_from_slice(&1u32.to_le_bytes());
    blob.extend_from_slice(&1u16.to_le_bytes());
    blob.extend_from_slice(&2u32.to_le_bytes());
    blob.push(crate::formats::propbin::KIND_STRING);
    blob.extend_from_slice(&(path.len() as u16).to_le_bytes());
    blob.extend_from_slice(path);
    pb.classes.push(3);
    pb.objects.push(blob);
    let bytes = pb.to_bytes();
    let exact = bin_path_strings(&bytes);
    assert_eq!(exact.len(), 1);
    // extract_bin_references guesses the audio siblings and 2x_/4x_ names; they are not in the BIN.
    assert!(extract_bin_references(&bytes).len() > 1);
    let info = BinRefsInfo::of(&bytes);
    assert!(info.hashes().contains(&wad::path_hash("assets/sounds/x/foo_events.bnk")));
    assert!(!info.hashes().contains(&wad::path_hash("assets/sounds/x/foo_audio.bnk")));
}

/// A skin BIN like the stock ones: `<base>` (skin data, links its resolver and a material of
/// another BIN), `<base>/resources` (maps an effect key to a particle), a particle named by
/// its own `particlePath` string, and an object only known by hash.
pub(crate) fn skin_bin(champion: &str, id: u32) -> Vec<u8> {
    use crate::formats::propbin::{encode_object, fnv1a_32, BinField, BinObject, BinValue, KIND_HASH, KIND_LINK};
    let base = format!("Characters/{champion}/Skins/Skin{id}");
    let link = |h: u32| BinValue::Fixed(KIND_LINK, h.to_le_bytes().to_vec());
    let particle = format!("{base}/Particles/{champion}_Skin{id:02}_Q");
    let objects = [
        BinObject {
            path_hash: fnv1a_32(&base),
            class_hash: 0x9b67_e9f6,
            fields: vec![
                BinField { name: 1, value: link(fnv1a_32(&format!("{base}/Resources"))) },
                BinField { name: 2, value: link(0x1234_5678) },
            ],
        },
        BinObject {
            path_hash: fnv1a_32(&format!("{base}/Resources")),
            class_hash: 0xef3a_0f33,
            fields: vec![BinField {
                name: 3,
                value: BinValue::Map(
                    KIND_HASH,
                    KIND_LINK,
                    vec![(BinValue::Hash(fnv1a_32("q_cas").to_le_bytes().to_vec()), link(fnv1a_32(&particle)))],
                ),
            }],
        },
        BinObject {
            path_hash: fnv1a_32(&particle),
            class_hash: 7,
            fields: vec![BinField { name: 4, value: BinValue::String(particle.into_bytes()) }],
        },
        BinObject {
            path_hash: 0xdead_beef,
            class_hash: 8,
            fields: vec![BinField { name: 5, value: link(fnv1a_32(&base)) }],
        },
    ];
    let mut pb = PropBin {
        dependencies: vec![format!("DATA/Characters/{champion}/{champion}.bin").into_bytes()],
        ..Default::default()
    };
    for o in &objects {
        pb.classes.push(o.class_hash);
        pb.objects.push(encode_object(o).unwrap());
    }
    pb.to_bytes()
}

#[test]
fn skin_objects_follow_the_slot() {
    use crate::formats::propbin::{decode_object, fnv1a_32, BinValue, KIND_LINK};
    let bin = skin_bin("Kayn", 3);
    let r = skin_renames(&bin, "kayn", 3, 12).unwrap();
    // The skin data, its resolver and the particle named by a string; not the hash-only object.
    assert_eq!(r.objects.len(), 3, "{:?}", r.names);
    assert_eq!(r.objects[&fnv1a_32("characters/kayn/skins/skin3")], fnv1a_32("characters/kayn/skins/skin12"));
    let (out, n) = rename_skin_objects(&bin, &r).unwrap();
    assert!(n >= 6, "{n}");
    let pb = PropBin::parse(&out).unwrap();
    let objs: Vec<_> = pb.objects.iter().enumerate().map(|(i, b)| decode_object(pb.classes[i], b).unwrap()).collect();
    let names: Vec<u32> = objs.iter().map(|o| o.path_hash).collect();
    for p in [
        "characters/kayn/skins/skin12",
        "characters/kayn/skins/skin12/resources",
        "characters/kayn/skins/skin12/particles/kayn_skin03_q",
    ] {
        assert!(names.contains(&fnv1a_32(p)), "{p}");
    }
    assert!(names.contains(&0xdead_beef));
    let link_of = |v: &BinValue| match v {
        BinValue::Fixed(KIND_LINK, b) => u32::from_le_bytes(b[..4].try_into().unwrap()),
        _ => panic!("{v:?}"),
    };
    // Links to renamed objects follow; links to objects of other BINs do not.
    assert_eq!(link_of(&objs[0].fields[0].value), fnv1a_32("characters/kayn/skins/skin12/resources"));
    assert_eq!(link_of(&objs[0].fields[1].value), 0x1234_5678);
    assert_eq!(link_of(&objs[3].fields[0].value), fnv1a_32("characters/kayn/skins/skin12"));
    match &objs[1].fields[0].value {
        BinValue::Map(_, _, pairs) => {
            assert_eq!(pairs[0].0, BinValue::Hash(fnv1a_32("q_cas").to_le_bytes().to_vec()), "effect keys stay");
            assert_eq!(link_of(&pairs[0].1), fnv1a_32("characters/kayn/skins/skin12/particles/kayn_skin03_q"));
        }
        v => panic!("{v:?}"),
    }
    // The particle path keeps its spelling; only the skin number changes.
    assert_eq!(
        objs[2].fields[0].value,
        BinValue::String(b"Characters/Kayn/Skins/Skin12/Particles/Kayn_Skin03_Q".to_vec())
    );
    // Dependencies (file paths) are untouched.
    assert_eq!(pb.dependencies, vec![b"DATA/Characters/Kayn/Kayn.bin".to_vec()]);
    // Same slot: nothing to do. A BIN already holding the target names: refused.
    assert!(skin_renames(&bin, "kayn", 3, 3).unwrap().is_empty());
    let mut both = PropBin::parse(&bin).unwrap();
    let other = PropBin::parse(&skin_bin("Kayn", 0)).unwrap();
    both.objects.extend(other.objects);
    both.classes.extend(other.classes);
    let err = skin_renames(&both.to_bytes(), "kayn", 3, 0).unwrap_err().to_string();
    assert!(err.contains("already defines an object named characters/kayn/skins/skin0"), "{err}");
    // Other BINs of the part: only their links to renamed objects change.
    let (_, n) = rename_skin_objects(&skin_bin("Kayn", 5), &r).unwrap();
    assert_eq!(n, 0);
}

/// Number of links and 4-byte hashes in `bin` that name one of `objects`.
fn object_refs_to(bin: &[u8], objects: &HashSet<u32>) -> usize {
    use crate::formats::propbin::{decode_object, BinValue};
    let pb = PropBin::parse(bin).unwrap();
    let mut n = 0;
    let mut count = |v: &BinValue| n += usize::from(v.object_ref().is_some_and(|h| objects.contains(&h)));
    for (class, blob) in pb.classes.iter().zip(&pb.objects) {
        decode_object(*class, blob).unwrap().visit(&mut count);
    }
    pb.patches.iter().for_each(|p| p.decode().unwrap().1.visit(&mut count));
    n
}

/// Stock skin BINs name their VFX systems by hash fields as well as links: every 4-byte hash of a
/// renamed object follows, wherever it sits; other values and 8-byte hashes stay.
#[test]
fn hash_references_follow_a_renamed_object() {
    use crate::formats::propbin::{
        decode_object, encode_object, fnv1a_32, BinField, BinObject, BinStruct, BinValue, KIND_EMBED, KIND_HASH,
        KIND_LINK, KIND_U32,
    };
    let base = "Characters/Zeri/Skins/Skin11";
    let particle = format!("{base}/Particles/Zeri_Skin11_Q");
    let (hp, hbase) = (fnv1a_32(&particle), fnv1a_32(base));
    let hash = |h: u32| BinValue::Hash(h.to_le_bytes().to_vec());
    let skin = BinObject {
        path_hash: hbase,
        class_hash: 1,
        fields: vec![
            BinField { name: 1, value: hash(hp) },
            BinField { name: 2, value: BinValue::List(128, KIND_HASH, vec![hash(hp), hash(0x1234)]) },
            BinField {
                name: 3,
                value: BinValue::Map(
                    KIND_HASH,
                    KIND_LINK,
                    vec![(hash(hp), BinValue::Fixed(KIND_LINK, hp.to_le_bytes().to_vec()))],
                ),
            },
            BinField {
                name: 4,
                value: BinValue::Struct(
                    KIND_EMBED,
                    Some(BinStruct {
                        class_hash: 9,
                        fields: vec![BinField {
                            name: 5,
                            value: BinValue::Option(KIND_HASH, Some(Box::new(hash(hp)))),
                        }],
                    }),
                ),
            },
            // Same bits, other types: untouched.
            BinField { name: 6, value: BinValue::Fixed(KIND_U32, hp.to_le_bytes().to_vec()) },
            BinField { name: 7, value: BinValue::Hash((hp as u64).to_le_bytes().to_vec()) },
        ],
    };
    let vfx = BinObject {
        path_hash: hp,
        class_hash: 2,
        fields: vec![BinField { name: 8, value: BinValue::String(particle.clone().into_bytes()) }],
    };
    let mut pb = PropBin::default();
    for o in [&skin, &vfx] {
        pb.classes.push(o.class_hash);
        pb.objects.push(encode_object(o).unwrap());
    }
    let bin = pb.to_bytes();
    let r = skin_renames(&bin, "zeri", 11, 0).unwrap();
    let olds: HashSet<u32> = r.objects.keys().copied().collect();
    // field 1, one list item, a map key and its link, the option inside the embedded struct
    assert_eq!(object_refs_to(&bin, &olds), 5);
    let (out, _) = rename_skin_objects(&bin, &r).unwrap();
    assert_eq!(object_refs_to(&out, &olds), 0, "stale references to old object names remain");
    let new_p = fnv1a_32("characters/zeri/skins/skin0/particles/zeri_skin11_q");
    assert_eq!(object_refs_to(&out, &HashSet::from([new_p])), 5);
    let o = PropBin::parse(&out).unwrap();
    let s0 = decode_object(o.classes[0], &o.objects[0]).unwrap();
    assert_eq!(s0.fields[1].value, BinValue::List(128, KIND_HASH, vec![hash(new_p), hash(0x1234)]));
    assert_eq!(s0.fields[4].value, BinValue::Fixed(KIND_U32, hp.to_le_bytes().to_vec()));
    assert_eq!(s0.fields[5].value, BinValue::Hash((hp as u64).to_le_bytes().to_vec()));
}

/// No BIN of a real mod still names an object under its old name once its skin is renamed for skin 0.
#[test]
#[ignore = "reads a mod with skins other than 0; set MAGNOLIA_SKIN_MOD to its file"]
fn a_renamed_mod_has_no_stale_reference() -> Result<()> {
    let mut m = crate::formats::mod_reader::load_mod(std::env::var("MAGNOLIA_SKIN_MOD")?.as_ref())?;
    let bins: Vec<_> = detect_skin_bins(&m).into_iter().filter(|b| b.skin_id != 0).collect();
    assert!(!bins.is_empty(), "every skin BIN of the mod is for skin 0");
    for b in bins {
        let r = skin_renames(&m.entries[b.entry_index].data, &b.character, b.skin_id, 0)?;
        let old: HashSet<u32> = r.objects.keys().copied().collect();
        assert!(!old.is_empty(), "{} skin {}: nothing renamed", b.character, b.skin_id);
        for e in m.entries.iter_mut().filter(|e| is_prop_like(&e.data)) {
            e.data = rename_skin_objects(&e.data, &r)?.0;
            assert_eq!(object_refs_to(&e.data, &old), 0, "{:?}", e.path_hint);
        }
    }
    Ok(())
}

/// Which entries of a mod the skin part installs, and why it leaves the others out: a mod with an
/// applied skin 0, another skin (7) and files in the champion's two WADs and in a core WAD.
#[test]
fn what_the_skin_part_installs() {
    use crate::planning::overrides::test_support::{bin_with_refs, fake_install, noise, tmp_root};
    const ZED: &str = "DATA/FINAL/Champions/Zed.wad.client";
    const ZED_FR: &str = "DATA/FINAL/Champions/Zed.fr_FR.wad.client";
    const S0: &str = "data/characters/zed/skins/skin0.bin";
    const S1: &str = "data/characters/zed/skins/skin1.bin";
    const S7: &str = "data/characters/zed/skins/skin7.bin";
    const MAIN: &str = "assets/characters/zed/base.tex";
    const ONLY7: &str = "assets/characters/zed/only7.tex";
    const SHARED: &str = "assets/characters/zed/shared.tex";
    const REPLACED: &str = "assets/characters/zed/replaced.skn";
    const VOICE: &str = "assets/sounds/wwise2016/vo/fr_fr/characters/zed/zed_vo.wpk";
    const NEW: &str = "assets/characters/zed/new.tex";
    let root = tmp_root("skin_claim");
    let tex = |n: usize, s: u32| noise(b"TEX\0", n, s);
    fake_install(
        &root,
        &[
            (
                ZED,
                vec![
                    // The skin BIN the mod replaces alone names REPLACED; skin 7's alone ONLY7; a
                    // stock BIN the mod leaves alone names NEW, which no WAD has.
                    (S0, 3, bin_with_refs(&[MAIN, REPLACED], true)),
                    (S1, 3, bin_with_refs(&[SHARED, NEW, VOICE], true)),
                    (S7, 3, bin_with_refs(&[ONLY7, SHARED], true)),
                    (MAIN, 3, tex(500, 1)),
                    (ONLY7, 3, tex(500, 2)),
                    (SHARED, 3, tex(500, 3)),
                    (REPLACED, 3, noise(&[0x33, 0x22, 0x11, 0x00], 500, 4)),
                ],
            ),
            (ZED_FR, vec![(VOICE, 3, noise(b"r3d2", 500, 5))]),
            (
                "DATA/FINAL/UI.wad.client",
                vec![("assets/ux/hud.tex", 3, tex(500, 6)), ("assets/ux/both.tex", 3, tex(500, 7))],
            ),
        ],
    );
    let gi = GameIndex::build(&root).unwrap();
    let e = |wad: &str, path: &str, data: Vec<u8>| -> ModEntry { entry(wad, path, true, data) };
    let (zed, ui) = ("zed.wad.client", "ui.wad.client");
    let m = loaded_mod(vec![
        /* 0 */
        e(
            zed,
            S0,
            bin_with_refs(&[MAIN, "assets/characters/zed/glow.dds", "assets/ux/new.tex", "assets/ux/both.tex"], true),
        ),
        /* 1 */ e(zed, S7, bin_with_refs(&["assets/characters/zed/seven.tex"], true)),
        /* 2 */ e(zed, MAIN, tex(400, 10)),
        /* 3 */ e(zed, ONLY7, tex(900, 11)),
        /* 4 */ e(zed, SHARED, tex(900, 12)),
        /* 5 */ e(zed, REPLACED, noise(&[0x33, 0x22, 0x11, 0x00], 9000, 13)),
        /* 6 */ e(zed, VOICE, noise(b"r3d2", 400, 14)),
        /* 7 */ e(zed, NEW, tex(400, 15)),
        /* 8 */ e(zed, "assets/characters/zed/seven.tex", tex(400, 16)),
        // The BIN names the `.dds`, which the mod has: its `.tex` twin is never loaded.
        /* 9 */
        e(zed, "assets/characters/zed/glow.dds", noise(b"DDS ", 400, 17)),
        /* 10 */ e(zed, "assets/characters/zed/glow.tex", tex(400, 18)),
        // The same new path in two WADs, then one the core WAD has.
        /* 11 */
        e(zed, "assets/ux/new.tex", tex(400, 19)),
        /* 12 */ e(ui, "assets/ux/new.tex", tex(400, 19)),
        /* 13 */ e(zed, "assets/ux/both.tex", tex(400, 20)),
        /* 14 */ e(ui, "assets/ux/both.tex", tex(400, 21)),
        // Nothing names it.
        /* 15 */ e(zed, "assets/characters/zed/lost.tex", tex(400, 22)),
    ]);
    let an = analyze_skin(&m, "zed", 0, "fr_FR", &gi).unwrap();
    let mut files: Vec<usize> = an.files.iter().map(|f| f.entry).collect();
    files.sort_unstable();
    assert_eq!(files, vec![0, 2, 4, 6, 7, 9, 11, 13], "{:?}", an.notes());
    let mut alt = an.alternative_files.clone();
    alt.sort_unstable();
    assert_eq!((alt, an.alternative_skins.clone()), (vec![1, 3, 8], vec![7]));
    assert_eq!(an.twin_files, vec![10, 12]);
    assert_eq!(an.unused_files, vec![5]);
    assert_eq!(an.leftover_entries, vec![14, 15]);
    // Voice packed in the base WAD goes over the file of the locale WAD.
    let voice = an.files.iter().find(|f| f.entry == 6).unwrap();
    assert_eq!(voice.own_slot.as_ref().map(|s| s.wad_rel.as_str()), Some(ZED_FR));
    assert!(an.files.iter().find(|f| f.entry == 7).unwrap().own_slot.is_none());
    // The claim and what it leaves out agree with the analysis.
    let (claim, unused) = skin_claim(&m, "zed", 0, "fr_FR", &gi).unwrap();
    assert_eq!(claim, (0..14).collect::<Vec<_>>());
    let mut unused = unused;
    unused.sort_unstable();
    assert_eq!(unused, vec![1, 3, 5, 8, 10, 12]);
    // A replaced file that fits its slot is still written.
    let mut small = m.clone();
    small.entries[5].data = noise(&[0x33, 0x22, 0x11, 0x00], 400, 13);
    let an = analyze_skin(&small, "zed", 0, "fr_FR", &gi).unwrap();
    assert!(an.unused_files.is_empty() && an.files.iter().any(|f| f.entry == 5));
    // Two BINs of one path are one file only when they are the same.
    let mut bins = m.clone();
    bins.entries[11] = e(zed, "assets/ux/new.tex", bin_with_refs(&[MAIN], true));
    bins.entries[12] = e(ui, "assets/ux/new.tex", bin_with_refs(&[SHARED], true));
    assert!(analyze_skin(&bins, "zed", 0, "fr_FR", &gi).unwrap().files.iter().any(|f| f.entry == 12));
    std::fs::remove_dir_all(&root).ok();
}
