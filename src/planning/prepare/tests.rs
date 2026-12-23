use super::reduce::STEPS;
use super::*;
use crate::formats::propbin::{
    encode_object, fnv1a_32, BinField, BinObject, BinStruct, BinValue, PropBin, KIND_EMBED, KIND_FILE, KIND_LIST,
    KIND_U32, KIND_VEC2, KIND_VEC4,
};
use crate::formats::textures::{tex_to_dds, texture_size};
use crate::formats::wad::path_hash;
use crate::planning::overrides::test_support::{bin_with_refs, fake_install, noise, tmp_root};
use crate::planning::test_support::{self, loaded_mod};

/// DXT5 TEX without mips; every pixel opaque, or one translucent pixel in the last block.
fn dxt5(edge: u16, opaque: bool, seed: u32) -> Vec<u8> {
    let mut t = b"TEX\0".to_vec();
    t.extend_from_slice(&edge.to_le_bytes());
    t.extend_from_slice(&edge.to_le_bytes());
    t.extend_from_slice(&[1, 12, 0, 0]);
    let blocks = (edge as usize / 4).pow(2);
    let colours = noise(b"", blocks * 8, seed);
    for (i, c) in colours.chunks_exact(8).enumerate() {
        let last = i + 1 == blocks && !opaque;
        t.extend_from_slice(&[255, 0, last as u8, 0, 0, 0, 0, 0]);
        t.extend_from_slice(c);
    }
    t
}

fn wpk(clips: &[&[u8]]) -> Vec<u8> {
    let mut d = b"r3d2\x01\0\0\0".to_vec();
    d.extend_from_slice(&(clips.len() as u32).to_le_bytes());
    let head = 12 + 4 * clips.len();
    let first = (head + 16 * clips.len()).next_multiple_of(8) + 8;
    d.resize(first, 0);
    for (i, c) in clips.iter().enumerate() {
        let rec = head.next_multiple_of(8) + 16 * i;
        let off = d.len().next_multiple_of(8);
        d.resize(off, 0);
        d.extend_from_slice(c);
        d[12 + 4 * i..16 + 4 * i].copy_from_slice(&(rec as u32).to_le_bytes());
        for (k, v) in [off as u32, c.len() as u32, 2, 0x0030_0031 + i as u32].into_iter().enumerate() {
            d[rec + 4 * k..rec + 4 * k + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    d
}

fn entry(wad: &str, path: &str, data: &[u8]) -> ModEntry {
    test_support::entry(wad, path, true, data.to_vec())
}

const AHRI: &str = "DATA/FINAL/Champions/Ahri.wad.client";
const AHRI_FR: &str = "DATA/FINAL/Champions/Ahri.fr_FR.wad.client";

/// An empty `.wpk` (a mod that mutes a voice) becomes a package without sounds, however its kind is known;
/// other empty files stay empty.
#[test]
fn an_empty_sound_package_becomes_one_without_sounds() {
    let root = tmp_root("prepare_empty");
    let clip = noise(b"RIFF", 3000, 9);
    fake_install(
        &root,
        &[(AHRI, vec![("a/stock_audio.wpk", 0, wpk(&[&clip])), ("a/stock.tex", 3, dxt5(32, true, 1))])],
    );
    let index = GameIndex::build(&root).unwrap();
    let unnamed = |path: &str, data: Vec<u8>| test_support::entry("ahri.wad.client", path, false, data);
    let skin = bin_with_refs(&["a/new_audio.wpk", "a/new_events.bnk"], true);
    let mut m = loaded_mod(vec![
        entry("ahri.wad.client", "a/named_audio.wpk", b""), // by the archive
        unnamed("a/new_audio.wpk", Vec::new()),             // by the skin BIN
        unnamed("a/stock_audio.wpk", Vec::new()),           // by the file it overrides
        unnamed("a/new_events.bnk", Vec::new()),
        unnamed("a/stock.tex", Vec::new()),
        unnamed("a/unknown", Vec::new()),
        unnamed("data/characters/ahri/skins/skin0.bin", skin),
    ]);
    prepare_mod(&mut m, &index, 0);
    let filled: Vec<bool> = m.entries.iter().take(6).map(|e| e.data == empty::NO_SOUNDS).collect();
    assert_eq!(filled, [true, true, true, false, false, false]);
    assert!(m.entries[3..6].iter().all(|e| e.data.is_empty()));
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn lossless_step_shrinks_only_what_cannot_stay_in_its_stock_slot() {
    let root = tmp_root("prepare_lossless");
    let (pic, clip) = (dxt5(64, true, 5), noise(b"RIFF", 3000, 9));
    let (sound, translucent) = (wpk(&[&clip, &clip, &clip]), dxt5(64, false, 5));
    let roomy = dxt5(128, true, 77);
    fake_install(
        &root,
        &[
            (
                AHRI,
                vec![
                    ("a/same.tex", 3, pic.clone()),
                    ("a/small.tex", 3, dxt5(32, true, 1)),
                    ("a/roomy.tex", 3, roomy),
                    ("a/t4.tex", 4, dxt5(64, true, 3)),
                    ("a/t4same.tex", 4, pic.clone()),
                ],
            ),
            (AHRI_FR, vec![("a/vo/en_us/x_audio.wpk", 0, sound.clone())]),
        ],
    );
    let index = GameIndex::build(&root).unwrap();
    let mut m = loaded_mod(vec![
        entry("ahri.wad.client", "a/new.tex", &pic),           // no stock slot
        entry("ahri.wad.client", "a/same.tex", &pic),          // the stock bytes
        entry("ahri.wad.client", "a/small.tex", &pic),         // stock slot too small
        entry("ahri.wad.client", "a/roomy.tex", &pic),         // fits its stock slot as it is
        entry("ahri.wad.client", "a/t4.tex", &pic),            // a slot nothing can be written to
        entry("ahri.wad.client", "a/t4same.tex", &pic),        // the stock bytes, in such a slot
        entry("ahri.wad.client", "a/alpha.tex", &translucent), // uses its alpha
        entry("ahri.wad.client", "a/new.dds", &tex_to_dds(&pic).unwrap()),
        entry("ahri.wad.client", "a/new_audio.wpk", &sound),
        // Another client's voice-over: compared with the installed locale's file.
        entry("ahri.ja_jp.wad.client", "a/vo/ja_jp/x_audio.wpk", &sound),
        entry("ahri.wad.client", "a/junk.tex", b"TEX\0"),
    ]);
    let before: Vec<Vec<u8>> = m.entries.iter().map(|e| e.data.clone()).collect();
    assert!(prepare_mod(&mut m, &index, 0).is_empty());
    let small = opaque_dxt5_to_dxt1(&pic).unwrap();
    let changed: Vec<bool> = m.entries.iter().zip(&before).map(|(e, b)| e.data != *b).collect();
    assert_eq!(changed, [true, false, true, false, true, false, false, true, true, false, false]);
    assert!([0, 2, 4].iter().all(|&i| m.entries[i].data == small));
    assert_eq!(m.entries[8].data, share_duplicate_clips(&sound).unwrap());
    // Preparing the prepared mod changes nothing more, and the result never depends on the run.
    let once: Vec<Vec<u8>> = m.entries.iter().map(|e| e.data.clone()).collect();
    prepare_mod(&mut m, &index, 0);
    assert!(m.entries.iter().zip(&once).all(|(e, o)| e.data == *o));
    let _ = std::fs::remove_dir_all(&root);
}

/// One path shipped for two WADs with the same bytes stays one file: when one copy equals the
/// stock file, no copy changes.
#[test]
fn identical_copies_of_a_path_stay_identical() {
    let root = tmp_root("prepare_copies");
    let pic = dxt5(64, true, 5);
    let (m11, m12) = ("DATA/FINAL/Maps/Shipping/Map11.wad.client", "DATA/FINAL/Maps/Shipping/Map12.wad.client");
    fake_install(&root, &[(m11, vec![("a/x.tex", 3, pic.clone())]), (m12, vec![("a/y.tex", 3, pic.clone())])]);
    let index = GameIndex::build(&root).unwrap();
    let mut m = loaded_mod(vec![
        entry("map11.wad.client", "a/x.tex", &pic),
        entry("map12.wad.client", "a/x.tex", &pic),
        entry("map11.wad.client", "a/z.tex", &pic),
        entry("map12.wad.client", "a/z.tex", &pic),
    ]);
    prepare_mod(&mut m, &index, 0);
    assert!(m.entries[0].data == pic && m.entries[1].data == pic);
    assert!(m.entries[2].data.len() < pic.len() && m.entries[2].data == m.entries[3].data);
    let _ = std::fs::remove_dir_all(&root);
}

/// BIN holding one object with `structs` (class, fields) in a list.
fn bin(structs: Vec<(u32, Vec<(&str, BinValue)>)>) -> Vec<u8> {
    let items = structs
        .into_iter()
        .map(|(class_hash, fields)| {
            let fields = fields.into_iter().map(|(n, value)| BinField { name: fnv1a_32(n), value }).collect();
            BinValue::Struct(KIND_EMBED, Some(BinStruct { class_hash, fields }))
        })
        .collect();
    let obj = BinObject {
        path_hash: 1,
        class_hash: fnv1a_32("UiElementEffectAnimationData"),
        fields: vec![BinField { name: 7, value: BinValue::List(KIND_LIST, KIND_EMBED, items) }],
    };
    PropBin { classes: vec![obj.class_hash], objects: vec![encode_object(&obj).unwrap()], ..Default::default() }
        .to_bytes()
}

fn link(path: &str) -> BinValue {
    BinValue::Fixed(KIND_FILE, path_hash(path).to_le_bytes().to_vec())
}

fn vector(kind: u8, v: &[f32]) -> BinValue {
    BinValue::Fixed(kind, v.iter().flat_map(|x| x.to_le_bytes()).collect())
}

/// Each step reduces the textures above its size and nothing else, never grows a file over the step
/// before, and gives the same bytes and notes at each run.
#[test]
fn lossy_steps_reduce_only_what_moves_largest_first() {
    let root = tmp_root("prepare_lossy");
    let (large, medium) = (dxt5(2048, false, 3), dxt5(1024, false, 4));
    let dds = tex_to_dds(&dxt5(2048, false, 6)).unwrap();
    fake_install(
        &root,
        &[(
            AHRI,
            vec![
                ("a/same.tex", 3, large.clone()),
                ("a/roomy.tex", 3, dxt5(2048, false, 9)),
                ("a/tight.tex", 3, dxt5(64, false, 2)),
            ],
        )],
    );
    let index = GameIndex::build(&root).unwrap();
    let raw = loaded_mod(vec![
        entry("ahri.wad.client", "a/same.tex", &large),    // the stock bytes
        entry("ahri.wad.client", "a/roomy.tex", &large),   // fits its stock slot
        entry("ahri.wad.client", "a/tight.tex", &large),   // stock slot too small
        entry("ahri.wad.client", "a/medium.tex", &medium), // new files
        entry("ahri.wad.client", "a/sheet.dds", &dds),
        entry("ahri.wad.client", "a/icon.tex", &dxt5(512, false, 5)),
        entry("ahri.wad.client", "a/broken.tex", &large[..large.len() - 1]),
        entry("ahri.wad.client", "a/blob.bin", &noise(b"", 5_000_000, 8)),
    ]);
    let sizes = |m: &LoadedMod| m.entries.iter().map(|e| e.data.len()).collect::<Vec<_>>();
    let mut before = sizes(&raw);
    let mut seen = Vec::new();
    for step in 0..=MAX_REDUCTION + 1 {
        let mut m = raw.clone();
        let notes = prepare_mod(&mut m, &index, step);
        if step == MAX_REDUCTION {
            let mut again = raw.clone();
            assert_eq!(notes, prepare_mod(&mut again, &index, step));
            assert!(m.entries.iter().zip(&again.entries).all(|(a, b)| a.data == b.data));
        }
        let now = sizes(&m);
        assert!(now.iter().zip(&before).all(|(n, b)| n <= b), "step {step}: {before:?} -> {now:?}");
        for i in [0, 1, 5, 6, 7] {
            assert!(m.entries[i].data == raw.entries[i].data, "step {step} touched file {i}");
        }
        before = now;
        seen.push(notes);
    }
    let note = |f: &str, from: u32, to: u32| {
        format!("Texture reduced to half size to fit: a/{f} ({from}x{from} -> {to}x{to})")
    };
    let two = vec![note("sheet.dds", 2048, 1024), note("tight.tex", 2048, 1024)];
    // Nothing here is uncompressed: step 1 has nothing to do.
    assert!(seen[..4].iter().all(Vec::is_empty));
    assert_eq!(seen[4], two);
    assert_eq!(seen[5], two);
    // 2048 to 1024 leaves 1.05 MB: this step halves twice, and reaches the next file.
    assert_eq!(seen[6].len(), 3);
    assert!(seen[6][0].contains("a quarter of its size to fit: a/sheet.dds (2048x2048 -> 512x512)"), "{}", seen[6][0]);
    assert_eq!(seen[6][2], note("medium.tex", 1024, 512));
    assert!(seen[7..].iter().all(|s| *s == seen[6]), "nothing is large enough for more, and there is no step 13");
    let _ = std::fs::remove_dir_all(&root);
}

/// Uncompressed textures get a compressed format at full size first, and are only halved when that is
/// still too large. One the game addresses in pixels is compressed but keeps its size.
#[test]
fn uncompressed_textures_are_compressed_before_anything_is_halved() {
    let root = tmp_root("prepare_compress");
    let ui = "DATA/FINAL/UI.wad.client";
    // Uncompressed TEX without mips; opaque, or with one translucent pixel.
    let raw = |edge: u16, opaque: bool| {
        let mut t = b"TEX\0".to_vec();
        [edge, edge].iter().for_each(|e| t.extend_from_slice(&e.to_le_bytes()));
        t.extend_from_slice(&[1, 20, 0, 0]);
        t.extend((0..edge as usize * edge as usize).flat_map(|i| [i as u8, (i >> 8) as u8, 90, 255]));
        *t.last_mut().unwrap() = if opaque { 255 } else { 128 };
        t
    };
    let stock = raw(1024, false);
    fake_install(&root, &[(ui, vec![("u/same.tex", 3, stock.clone())])]);
    let index = GameIndex::build(&root).unwrap();
    let atlas = bin(vec![(
        fnv1a_32("AtlasData"),
        vec![("mTextureName", link("u/pixels.tex")), ("mTextureUV", vector(KIND_VEC4, &[8.0, 8.0, 64.0, 64.0]))],
    )]);
    let loaded = loaded_mod(vec![
        entry("ui.wad.client", "u/same.tex", &stock),
        entry("ui.wad.client", "u/solid.tex", &raw(2048, true)),
        entry("ui.wad.client", "u/glass.tex", &raw(2048, false)),
        entry("ui.wad.client", "u/pixels.tex", &raw(2048, false)),
        entry("ui.wad.client", "u/icon.tex", &raw(256, false)),
        entry("ui.wad.client", "u/mod.bin", &atlas),
    ]);
    let run = |step: u8| {
        let mut m = loaded.clone();
        let notes = prepare_mod(&mut m, &index, step);
        for i in [0, 4, 5] {
            assert!(m.entries[i].data == loaded.entries[i].data, "step {step} touched file {i}");
        }
        let what = |i: usize| (m.entries[i].data[9], texture_size(&m.entries[i].data).unwrap().0);
        (notes, [what(1), what(2), what(3)])
    };
    assert_eq!(run(0), (Vec::new(), [(20, 2048); 3]));
    let full = |f: &str, to: &str| format!("Texture compressed at full size to fit: u/{f}.tex (16.8 MB -> {to} MB)");
    let first = run(1);
    assert_eq!(
        first,
        (vec![full("glass", "4.2"), full("pixels", "4.2"), full("solid", "2.1")], [(10, 2048), (12, 2048), (12, 2048)])
    );
    // Up to 5.6 MB nothing changes: the compressed files are what the sizes of the steps apply to.
    assert_eq!((run(2), run(3)), (first.clone(), first));
    let (notes, files) = run(4);
    assert_eq!(files, [(10, 2048), (12, 1024), (12, 2048)]);
    assert!(
        notes.contains(&"Texture reduced to half size to fit: u/glass.tex (2048x2048 -> 1024x1024)".to_string()),
        "{notes:?}"
    );
    assert!(notes.contains(&full("pixels", "4.2")) && notes.len() == 3, "{notes:?}");
    assert_eq!(run(STEPS.len() as u8).1, [(10, 1024), (12, 512), (12, 2048)]);
    assert_eq!(run(MAX_REDUCTION).1, [(10, 512), (12, 512), (12, 2048)]);
    let _ = std::fs::remove_dir_all(&root);
}

/// The last steps halve a growing part of the textures of 1024x1024, first those that lose the least detail.
/// Copies of one file count once.
#[test]
fn the_last_steps_halve_what_loses_the_least() {
    let root = tmp_root("prepare_share");
    // DXT1 of which `busy` blocks of 256 have pixels of two colours.
    let picture = |busy: usize| {
        let mut t = b"TEX\0\0\x04\0\x04\x01\x0a\0\0".to_vec();
        t.extend((0..256 * 256).flat_map(|b| {
            let bits = if b % 256 < busy { [0x11, 0x44, 0x11, 0x44] } else { [0; 4] };
            [[0xff, 0xff, 0, 0], bits].concat()
        }));
        t
    };
    // In an order that says nothing about them; the last one is a copy of the flattest.
    let busy: Vec<usize> = (0..20).map(|i| 1 + i * 7 % 20).chain([1]).collect();
    fake_install(&root, &[(AHRI, vec![("a/0.tex", 3, noise(b"TEX\0", 200, 1))]), (AHRI_FR, vec![])]);
    let index = GameIndex::build(&root).unwrap();
    let files = busy.iter().enumerate().map(|(i, &n)| {
        entry(if i < 20 { "ahri.wad.client" } else { "ahri.fr_fr.wad.client" }, &format!("a/{i}.tex"), &picture(n))
    });
    let raw = loaded_mod(files.collect());
    // The busiest texture halved at each step (all that are less busy are, too).
    for (step, busiest) in [(6, 0), (7, 1), (8, 2), (9, 3), (10, 5), (11, 10), (12, 20)] {
        let mut m = raw.clone();
        let notes = prepare_mod(&mut m, &index, step);
        for (e, &n) in m.entries.iter().zip(&busy) {
            let edge = if n <= busiest { 512 } else { 1024 };
            assert_eq!(texture_size(&e.data), Some((edge, edge)), "step {step}, {n} blocks");
        }
        assert_eq!(notes.len(), busy.iter().filter(|n| **n <= busiest).count(), "step {step}");
        assert!(m.entries[0].data == m.entries[20].data);
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Textures the game reads by pixel position keep their size, unless the BIN declares the size the
/// positions are measured against.
#[test]
fn textures_addressed_in_file_pixels_keep_their_size() {
    let root = tmp_root("prepare_pixels");
    let ui = "DATA/FINAL/UI.wad.client";
    let res = |w: u32| BinValue::Fixed(KIND_U32, w.to_le_bytes().to_vec());
    let atlas = fnv1a_32("AtlasData");
    let stock_bin = bin(vec![(
        atlas,
        vec![("mTextureName", link("u/stock_atlas.tex")), ("mTextureUV", vector(KIND_VEC4, &[0.0, 0.0, 64.0, 64.0]))],
    )]);
    fake_install(&root, &[(ui, vec![("u/ui.bin", 3, stock_bin)])]);
    let index = GameIndex::build(&root).unwrap();
    let own_bin = bin(vec![
        (
            atlas,
            vec![
                ("mTextureName", link("u/declared.tex")),
                ("mTextureSourceResolutionWidth", res(2048)),
                ("mTextureSourceResolutionHeight", res(2048)),
                ("mTextureUV", vector(KIND_VEC4, &[0.0, 0.0, 64.0, 64.0])),
            ],
        ),
        (
            atlas,
            vec![
                ("mTextureName", link("u/undeclared.tex")),
                ("mTextureUV", vector(KIND_VEC4, &[8.0, 8.0, 64.0, 64.0])),
            ],
        ),
        (
            atlas,
            vec![("mTextureName", link("u/normalised.tex")), ("mTextureUV", vector(KIND_VEC4, &[0.0, 0.0, 1.0, 1.0]))],
        ),
        (0xf008_670d, vec![("TextureName", link("u/slices.tex"))]),
        // A path in its other spelling, beside a size in pixels.
        (
            99,
            vec![
                ("TextureName", BinValue::String(b"U/Named.dds".to_vec())),
                ("Edges", vector(KIND_VEC2, &[30.0, 30.0])),
            ],
        ),
        // A map size in game units: no pixel of a 2048 file.
        (98, vec![("mTextureName", link("u/minimap.tex")), ("WorldSize", vector(KIND_VEC2, &[14850.0, 14850.0]))]),
        (
            fnv1a_32("VfxEmitterDefinitionData"),
            vec![("texture", link("u/particle.tex")), ("texDiv", vector(KIND_VEC2, &[4.0, 4.0]))],
        ),
    ]);
    let names =
        ["stock_atlas", "undeclared", "slices", "named", "declared", "normalised", "minimap", "particle", "unnamed"];
    let pic = dxt5(2048, false, 3);
    let mut entries: Vec<ModEntry> =
        names.iter().map(|n| entry("ui.wad.client", &format!("u/{n}.tex"), &pic)).collect();
    entries.push(entry("ui.wad.client", "u/mod.bin", &own_bin));
    let mut m = loaded_mod(entries);
    let notes = prepare_mod(&mut m, &index, MAX_REDUCTION);
    let reduced: Vec<&str> = names.iter().zip(&m.entries).filter(|(_, e)| e.data != pic).map(|(n, _)| *n).collect();
    assert_eq!(reduced, names[4..], "{notes:?}");
    assert!(m.entries.last().unwrap().data == own_bin && notes.len() == 5);
    let _ = std::fs::remove_dir_all(&root);
}

/// What every step does to real mods: total size, files of 1.4 MB and more, files reduced, time.
/// `MAGNOLIA_PREPARE_MODS`: a text file with one mod path per line.
#[test]
#[ignore = "reads the real League install and MAGNOLIA_PREPARE_MODS; run with --ignored --nocapture"]
fn real_mods_shrink_at_every_step() {
    let (Some(gd), Ok(list)) =
        (crate::game::index::test_support::real_game_dir(), std::env::var("MAGNOLIA_PREPARE_MODS"))
    else {
        return;
    };
    let index = GameIndex::build(&gd).unwrap();
    let mods = std::fs::read_to_string(list).unwrap();
    for path in mods.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let raw = crate::formats::mod_reader::load_mod(std::path::Path::new(path)).unwrap();
        let sum = |m: &LoadedMod| m.entries.iter().map(|e| e.data.len()).sum::<usize>() as f64 / 1e6;
        let heavy = |m: &LoadedMod| m.entries.iter().filter(|e| e.data.len() >= 1_400_000).count();
        let mut line = format!("{} | raw {:.2} MB, {} heavy", raw.meta.name, sum(&raw), heavy(&raw));
        let mut before: Vec<usize> = raw.entries.iter().map(|e| e.data.len()).collect();
        for step in 0..=MAX_REDUCTION {
            let mut m = raw.clone();
            let t = std::time::Instant::now();
            let notes = prepare_mod(&mut m, &index, step);
            line += &format!(
                " | step {step}: {:.2} MB, {} heavy, {} reduced, {} ms",
                sum(&m),
                heavy(&m),
                notes.len(),
                t.elapsed().as_millis()
            );
            for (i, e) in m.entries.iter().enumerate() {
                assert!(e.data.len() <= before[i], "{}: step {step} grew {:016x}", raw.meta.name, e.path_hash);
                before[i] = e.data.len();
            }
            if step == MAX_REDUCTION {
                let mut again = raw.clone();
                assert_eq!(prepare_mod(&mut again, &index, step), notes);
                assert!(
                    m.entries.iter().zip(&again.entries).all(|(a, b)| a.data == b.data),
                    "{}: not deterministic",
                    raw.meta.name
                );
            }
        }
        eprintln!("{line}");
    }
}
