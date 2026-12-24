use super::refs::bin_path_strings;
use super::*;
use crate::formats::mod_reader::ModEntry;
use crate::formats::propbin::PropBin;
use crate::formats::wad;
use crate::game::index::GameIndex;
use crate::planning::test_support::{entry, loaded_mod};

fn bin(deps: &[&str]) -> Vec<u8> {
    PropBin { dependencies: deps.iter().map(|d| d.as_bytes().to_vec()).collect(), ..Default::default() }.to_bytes()
}

#[test]
fn skin_bins_are_found_by_name_and_by_hash() {
    // Hashed (no hint) and named bins, two champions, any skin id.
    let m = loaded_mod(vec![
        entry("ahri.wad.client", "data/characters/ahri/skins/skin7.bin", false, bin(&[])),
        entry("ahri.wad.client", "data/characters/ahri/skins/skin3.bin", true, bin(&[])),
        entry("zed.wad.client", "data/characters/zed/skins/skin0.bin", false, bin(&[])),
        entry("ahri.wad.client", "assets/x.tex", true, b"TEX\0....".to_vec()),
    ]);
    let bins = detect_skin_bins(&m);
    let found: Vec<_> = bins.iter().map(|b| (b.champion.as_str(), b.skin_id, b.entry_index)).collect();
    assert_eq!(found, [("ahri", 3, 1), ("ahri", 7, 0), ("zed", 0, 2)]);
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

/// Which entries of a mod the skin part installs, and why it leaves the others out: a mod with skins 0 and
/// 7, one the game does not have (9), and files in the champion's two WADs and in a core WAD.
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
                    // Only skin BINs the mod replaces name REPLACED and ONLY7; a stock BIN the mod leaves
                    // alone names NEW, which no WAD has.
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
        /* 16 */
        e(zed, "data/characters/zed/skins/skin9.bin", bin_with_refs(&["assets/characters/zed/nine.tex"], true)),
        /* 17 */ e(zed, "assets/characters/zed/nine.tex", tex(400, 23)),
    ]);
    let an = analyze_skin(&m, "zed", "fr_FR", &gi).unwrap();
    let mut files: Vec<usize> = an.files.iter().map(|f| f.entry).collect();
    files.sort_unstable();
    assert_eq!(files, vec![0, 1, 2, 4, 6, 7, 8, 9, 11, 13], "{:?}", an.notes());
    assert_eq!((an.absent_files, an.absent_skins), (vec![16, 17], 1));
    assert_eq!(an.twin_files, vec![10, 12]);
    assert_eq!(an.unused_files, vec![3, 5]);
    assert_eq!(an.leftover_entries, vec![14, 15]);
    // Voice packed in the base WAD goes over the file of the locale WAD.
    let voice = an.files.iter().find(|f| f.entry == 6).unwrap();
    assert_eq!(voice.own_slot.as_ref().map(|s| s.wad_rel.as_str()), Some(ZED_FR));
    assert!(an.files.iter().find(|f| f.entry == 7).unwrap().own_slot.is_none());
    // The claim and what it leaves out agree with the analysis.
    let (claim, unused) = skin_claim(&m, "zed", "fr_FR", &gi).unwrap();
    assert_eq!(claim, (0..14).chain(16..18).collect::<Vec<_>>());
    let mut unused = unused;
    unused.sort_unstable();
    assert_eq!(unused, vec![3, 5, 10, 12, 16, 17]);
    // A replaced file that fits its slot is still written.
    let mut small = m.clone();
    small.entries[5].data = noise(&[0x33, 0x22, 0x11, 0x00], 400, 13);
    let an = analyze_skin(&small, "zed", "fr_FR", &gi).unwrap();
    assert!(an.unused_files == [3] && an.files.iter().any(|f| f.entry == 5));
    // Two BINs of one path are one file only when they are the same.
    let mut bins = m.clone();
    bins.entries[11] = e(zed, "assets/ux/new.tex", bin_with_refs(&[MAIN], true));
    bins.entries[12] = e(ui, "assets/ux/new.tex", bin_with_refs(&[SHARED], true));
    assert!(analyze_skin(&bins, "zed", "fr_FR", &gi).unwrap().files.iter().any(|f| f.entry == 12));
    std::fs::remove_dir_all(&root).ok();
}
