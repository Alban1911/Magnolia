use super::reduce::STEPS;
use super::*;
use crate::formats::propbin::*;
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

/// The skin BINs of a champion share what is the same in all of them, and name no object twice.
#[test]
fn skins_share_what_they_have_in_common() {
    let skin_path = |id: u32| format!("data/characters/ahri/skins/skin{id}.bin");
    let object = |name: &str, links: &[&str], text: usize| -> (u32, Vec<u8>) {
        let link = |n: &&str| BinValue::Fixed(KIND_LINK, fnv1a_32(n).to_le_bytes().to_vec());
        let text = noise(b"", text, fnv1a_32(name)).iter().map(|b| b'a' + b % 26).collect();
        let mut fields = vec![BinField { name: 1, value: BinValue::String(text) }];
        fields.extend(links.iter().map(|n| BinField { name: 2, value: link(n) }));
        (7, encode_object(&BinObject { path_hash: fnv1a_32(name), class_hash: 7, fields }).unwrap())
    };
    let bin = |dependencies: &[&str], objects: Vec<(u32, Vec<u8>)>| {
        let (classes, objects) = objects.into_iter().unzip();
        let dependencies = dependencies.iter().map(|d| d.as_bytes().to_vec()).collect();
        PropBin { dependencies, classes, objects, ..Default::default() }.to_bytes()
    };
    let names = |bin: &PropBin| -> HashSet<u32> { bin.objects.iter().filter_map(|b| object_hash(b)).collect() };
    let hashes = |names: &[&str]| -> HashSet<u32> { names.iter().map(|n| fnv1a_32(n)).collect() };
    const ROOT: &str = "data/characters/ahri/ahri.bin";
    // Each skin: its own object, one that names it, one the BIN of the champion defines too, and the others.
    let skin = |id: u32, link: &str| {
        let own = format!("skin{id}");
        let common = [("model", 3000), ("effect", 3000), ("defined twice", 500)];
        let mut objects = vec![object(&own, &["model"], 100), object("material", &["own"], 100)];
        objects.push(object("own", &[], 50 + id as usize));
        objects.extend(common.map(|(n, size)| object(n, &["effect", "elsewhere"], size)));
        bin(&[link], objects)
    };
    let root = tmp_root("prepare_shared_skins");
    let small = bin(&[ROOT], vec![object("stock", &[], 1500)]);
    let stock = [0, 1, 2].map(skin_path);
    let mut files: Vec<(&str, u8, Vec<u8>)> = stock.iter().map(|p| (p.as_str(), 3, small.clone())).collect();
    files.push((ROOT, 3, bin(&[], vec![object("defined twice", &[], 10)])));
    fake_install(&root, &[(AHRI, files)]);
    let index = GameIndex::build(&root).unwrap();
    let skins = |link: &dyn Fn(u32) -> &'static str| {
        // The game has no skin 9.
        let of = |id: u32| entry("ahri.wad.client", &skin_path(id), &skin(id, link(id)));
        loaded_mod([0, 1, 2, 9].map(of).to_vec())
    };

    let whole = skins(&|_| ROOT);
    let mut m = whole.clone();
    share::share_objects(&mut m, &index);
    let [.., nine, shared] = &m.entries[..] else { panic!() };
    assert_eq!(m.entries.len(), 5);
    assert_eq!(nine.data, whole.entries[3].data, "nothing loads it");
    let path = shared.path_hint.clone().unwrap();
    assert_eq!((shared.wad.as_str(), shared.path_hash), ("ahri.wad.client", path_hash(&path)));
    let shared = PropBin::parse(&shared.data).unwrap();
    assert_eq!(names(&shared), hashes(&["model", "effect"]));
    assert_eq!(shared.dependencies, [ROOT.as_bytes()]);
    for (id, e) in m.entries[..3].iter().enumerate() {
        let left = PropBin::parse(&e.data).unwrap();
        assert_eq!(left.dependencies, [ROOT.as_bytes(), path.as_bytes()]);
        assert_eq!(names(&left), hashes(&[&format!("skin{id}"), "own", "material", "defined twice"]));
    }

    // Skins that link other BINs share nothing, and neither do those that fit their slots, or one skin the
    // mod has in two WADs.
    let apart = skins(&|id| ["data/a.bin", "data/b.bin", "data/c.bin"][id as usize % 3]);
    let mut m = apart.clone();
    m.entries.remove(3);
    share::share_objects(&mut m, &index);
    assert_eq!(m.entries.len(), 3);
    let mut m = loaded_mod(stock.iter().map(|p| entry("ahri.wad.client", p, &small)).collect());
    share::share_objects(&mut m, &index);
    assert_eq!(m.entries.len(), 3);
    let twice = ["ahri.wad.client", "ahri.fr_fr.wad.client"].map(|wad| entry(wad, &skin_path(0), &skin(0, ROOT)));
    let mut m = loaded_mod(twice.to_vec());
    share::share_objects(&mut m, &index);
    assert_eq!(m.entries.len(), 2);
    std::fs::remove_dir_all(&root).ok();
}

/// The values of a mod made for an older game get the types the installed one has, found in its first skins,
/// their animations and the BINs the mod replaces. What the game does not tell, or cannot be converted, stays.
#[test]
fn old_types_become_those_of_the_game() {
    let object = |fields: Vec<(&str, BinValue)>| {
        let fields = fields.into_iter().map(|(n, value)| BinField { name: fnv1a_32(n), value }).collect();
        let inner = BinStruct { class_hash: 0xC1A5, fields };
        let fields = vec![BinField { name: 7, value: BinValue::Struct(KIND_EMBED, Some(inner)) }];
        let object = BinObject { path_hash: 1, class_hash: 0x0B1E, fields };
        PropBin { classes: vec![0x0B1E], objects: vec![encode_object(&object).unwrap()], ..Default::default() }
            .to_bytes()
    };
    let text = |t: &str| BinValue::String(t.into());
    let file = |p: &str| BinValue::Fixed(KIND_FILE, path_hash(p).to_le_bytes().to_vec());
    let fixed = |kind: u8, bytes: &[u8]| BinValue::Fixed(kind, bytes.to_vec());
    let hash = |b: &[u8]| BinValue::Hash(b.to_vec());
    let some = |v: BinValue| BinValue::Option(v.kind(), Some(Box::new(v)));
    let list = |kind: u8, v: BinValue| BinValue::List(kind, v.kind(), vec![v.clone(), v]);
    let map = |k: BinValue, v: BinValue| BinValue::Map(k.kind(), v.kind(), vec![(k, v)]);
    let structure = |kind: u8| BinValue::Struct(kind, Some(BinStruct { class_hash: 0xF00, fields: Vec::new() }));
    let material = xxhash_rust::xxh3::xxh3_64(b"a/material").to_le_bytes();

    // Property, its value in an old mod, and in the game now.
    let mut values = vec![
        ("texture", text("A/New.tex"), file("a/new.tex")),
        ("renamed", text("a\\stock.dds"), file("a/stock.tex")),
        ("missing", text("a/nowhere.dds"), file("a/nowhere.dds")),
        ("none", text(""), fixed(KIND_FILE, &[0; 8])),
        ("material", text("A/Material"), hash(&material)),
        ("icon", some(text("a/new.tex")), some(file("a/new.tex"))),
        ("icons", list(KIND_LIST2, text("a/new.tex")), list(KIND_LIST, file("a/new.tex"))),
        ("textures", map(hash(&[1; 4]), text("a/new.tex")), map(hash(&[1; 4]), file("a/new.tex"))),
        ("flag", fixed(KIND_BOOL, &[1]), fixed(KIND_FLAG, &[1])),
        ("kind", fixed(KIND_U32, &[200, 0, 0, 0]), fixed(KIND_U8, &[200])),
        ("offset", fixed(KIND_I32, &[0xFE, 0xFF, 0xFF, 0xFF]), fixed(KIND_I8, &[0xFE])),
        ("queue", fixed(KIND_LINK, &[1, 2, 3, 4]), hash(&[1, 2, 3, 4])),
        ("struct", structure(KIND_EMBED), structure(KIND_POINTER)),
        ("animation", text("a/new.anm"), file("a/new.anm")),
        ("own", text("a/new.tex"), file("a/new.tex")),
    ];
    let of_game = |from: usize, to: usize| object(values[from..to].iter().map(|v| (v.0, v.2.clone())).collect());
    let root = tmp_root("prepare_outdated");
    let (skin0, animations) = ("data/characters/ahri/skins/skin0.bin", "data/characters/ahri/animations/skin0.bin");
    let n = values.len();
    let (first, second, third) = (of_game(0, n - 2), of_game(n - 2, n - 1), of_game(n - 1, n));
    let stock = [(skin0, first), (animations, second), ("a/effects.bin", third), ("a/stock.tex", dxt5(32, true, 1))];
    fake_install(&root, &[(AHRI, stock.map(|(path, data)| (path, 3, data)).to_vec())]);
    let index = GameIndex::build(&root).unwrap();

    // Not in the game, too big for its type, and a hash whose name is not known.
    let kept = [("unknown", text("a/new.tex")), ("kind", fixed(KIND_U32, &[0, 1, 0, 0])), ("texture", hash(&[1; 4]))];
    values.extend(kept.map(|(name, v)| (name, v.clone(), v)));
    let skin = |now: bool| object(values.iter().map(|v| (v.0, if now { v.2.clone() } else { v.1.clone() })).collect());
    let mut m = loaded_mod(vec![
        entry("ahri.wad.client", "data/characters/ahri/skins/skin5.bin", &skin(false)),
        entry("ahri.wad.client", "a/effects.bin", &skin(true)),
        entry("ahri.wad.client", "a/new.tex", &dxt5(32, true, 2)),
    ]);
    // What is left is in both.
    assert_eq!(outdated::update_types(&mut m, &index, &Default::default()), (n, 2 * 2));
    assert!(m.entries[0].data == skin(true));
    assert!(m.entries[1].data == skin(true), "nothing to do");
    std::fs::remove_dir_all(&root).ok();
}

/// Links to BINs that are gone are taken out, and a skin gets links to the BINs that have what it lacks now.
#[test]
fn skins_link_the_shared_bins_the_game_has_now() {
    let bin = |links: &[&str], objects: &[(u32, &[u32])]| {
        let links = links.iter().map(|l| l.as_bytes().to_vec()).collect();
        let object = |&(path_hash, asks): &(u32, &[u32])| {
            let link = |&o: &u32| BinValue::Fixed(KIND_LINK, o.to_le_bytes().to_vec());
            let fields = vec![BinField {
                name: 7,
                value: BinValue::List(KIND_LIST, KIND_LINK, asks.iter().map(link).collect()),
            }];
            encode_object(&BinObject { path_hash, class_hash: 0x0B1E, fields }).unwrap()
        };
        let objects: Vec<Vec<u8>> = objects.iter().map(object).collect();
        PropBin { dependencies: links, classes: vec![0x0B1E; objects.len()], objects, ..Default::default() }.to_bytes()
    };
    let links = |e: &ModEntry| -> HashSet<String> {
        let links = PropBin::parse(&e.data).unwrap().dependencies;
        links.into_iter().map(|l| String::from_utf8(l).unwrap()).collect()
    };
    let set = |of: &[&str]| -> HashSet<String> { of.iter().map(|l| l.to_string()).collect() };
    let skin = |character: &str, id: u32| format!("data/characters/{character}/skins/skin{id}.bin");
    let (skin0, skin1, fox0) = (skin("ahri", 0), skin("ahri", 1), skin("ahrifox", 0));
    let root = tmp_root("prepare_links");
    let stock: Vec<(&str, u8, Vec<u8>)> = vec![
        // The game has a link that leads nowhere as well.
        (&skin0, 3, bin(&["Data/Ahri_Skin0_Skin1_Skin2.bin", "Data/Twice.bin", "Data/Never.bin"], &[(1, &[10])])),
        (&skin1, 3, bin(&["Data/Second.bin", "Data/Fox.bin"], &[(2, &[])])),
        (&fox0, 3, bin(&[], &[(3, &[])])),
        ("data/ahri_skin0_skin1_skin2.bin", 3, bin(&[], &[(10, &[11])])),
        ("data/second.bin", 3, bin(&[], &[(11, &[99])])),
        ("data/fox.bin", 3, bin(&[], &[(12, &[])])),
        // One object the mod's skin has too, one nothing in the game links.
        ("data/twice.bin", 3, bin(&[], &[(13, &[]), (1, &[])])),
        ("data/unnamed.bin", 3, bin(&[], &[(14, &[])])),
    ];
    fake_install(&root, &[(AHRI, stock)]);
    let index = GameIndex::build(&root).unwrap();

    let old = ["Data/Ahri_Skin0_Skin1.bin", "Data/Never.bin", "Data/Own.bin"];
    let whole = bin(&["Data/Second.bin"], &[(1, &[11])]);
    let mut m = loaded_mod(vec![
        entry("ahri.wad.client", &skin0, &bin(&old, &[(1, &[10, 13, 14, 15, 0])])),
        entry("ahri.wad.client", "data/own.bin", &bin(&["Data/Ahri_Skin0_Skin1.bin"], &[(15, &[])])),
        // What its champion loads is there for a companion.
        entry("ahri.wad.client", &fox0, &bin(&[], &[(3, &[10, 12])])),
        entry("ahri.wad.client", &skin1, &whole),
    ]);
    assert_eq!(links::update_links(&mut m, &index), 2 + 3);
    let present = ["Data/Ahri_Skin0_Skin1_Skin2.bin", "Data/Second.bin"];
    assert_eq!(links(&m.entries[0]), set(&[&old[1..], &present].concat()));
    assert_eq!(links(&m.entries[1]), set(&[]));
    assert_eq!(links(&m.entries[2]), set(&["Data/Fox.bin"]));
    assert!(m.entries[3].data == whole, "nothing to do");
    std::fs::remove_dir_all(&root).ok();
}

/// Files the mod names that are nowhere are counted once, whichever way they are named.
#[test]
fn missing_files_are_counted() {
    let root = tmp_root("prepare_missing");
    fake_install(&root, &[(AHRI, vec![("a/stock.tex", 3, dxt5(32, true, 1))])]);
    let index = GameIndex::build(&root).unwrap();
    // A texture may have the other extension; the name of an object is no file.
    let named = ["a/stock.dds", "a/own.skn", "a/gone.skn", "Characters/Ahri/Skins/Skin0"];
    let m = loaded_mod(vec![
        entry("ahri.wad.client", "a/strings.bin", &bin_with_refs(&named, true)),
        entry("ahri.wad.client", "a/hashes.bin", &bin_with_refs(&["a/stock.tex", "a/gone.skn", "a/gone.anm"], false)),
        entry("ahri.wad.client", "a/own.skn", b"skn"),
    ]);
    assert_eq!(missing::missing_files(&m, &index, &Default::default()), 2);
    std::fs::remove_dir_all(&root).ok();
}

/// `2x_`/`4x_` copies the game does not have are left out when a name in the mod's BINs or edits only implies them.
#[test]
fn small_copies_the_game_does_not_have_are_left_out() {
    let root = tmp_root("prepare_small_copies");
    let pic = |seed: u32| dxt5(32, true, seed);
    fake_install(&root, &[(AHRI, vec![("a/old.dds", 3, pic(1)), ("a/2x_old.dds", 3, pic(2))])]);
    let index = GameIndex::build(&root).unwrap();
    let skin =
        bin_with_refs(&["a/old.dds", "a/new.tex", "a/spelled.dds", "a/2x_spelled.dds", "a/new_events.bnk"], true);
    let files = |skin: &[u8]| {
        vec![
            entry("ahri.wad.client", "a/2x_new.dds", &pic(3)), // the BIN names a/new.tex
            entry("ahri.wad.client", "a/4x_new.tex", &pic(4)),
            entry("ahri.wad.client", "a/4x_edit.tex", &pic(5)), // game_data.yaml names a/edit.tex
            entry("ahri.wad.client", "a/new.tex", &pic(6)),
            entry("ahri.wad.client", "a/2x_old.dds", &pic(7)), // the game has it
            entry("ahri.wad.client", "a/2x_spelled.tex", &pic(8)), // named itself
            entry("ahri.wad.client", "a/2x_other.dds", &pic(9)), // nothing says what it is
            entry("ahri.wad.client", "a/new_audio.bnk", &noise(b"BKHD", 200, 1)),
            entry("ahri.wad.client", "data/characters/ahri/skins/skin0.bin", skin),
        ]
    };
    let mut m = loaded_mod(files(&skin));
    m.game_data_yaml = Some("modules:\n- target: data/a.bin\n  Obj: {mIcon: a/edit.tex}\n".into());
    let note = leave_out_small_copies(&mut m, &index).unwrap();
    assert!(note.starts_with("3 smaller texture copies"), "{note}");
    let left: Vec<_> = m.entries.iter().map(|e| e.path_hint.clone().unwrap()).collect();
    let all: Vec<_> = files(&skin).iter().map(|e| e.path_hint.clone().unwrap()).collect();
    assert_eq!(left, all[3..]);
    assert_eq!(leave_out_small_copies(&mut m, &index), None);
    std::fs::remove_dir_all(&root).ok();
}

/// The paths a BIN of [`bin_with_refs`] names.
fn paths_in(e: &ModEntry) -> Vec<String> {
    let names = crate::game::selfcheck::names(&e.data).unwrap();
    names.into_iter().filter_map(|(_, path)| path).collect()
}

/// A path that leads nowhere becomes that of the same file: without its tag in the same folder, whatever it is,
/// or a texture of that name elsewhere when there is only one picture to choose from. The mod gets a copy of one
/// that is not loaded with it.
#[test]
fn files_under_another_name_are_found_again() {
    let root = tmp_root("prepare_renamed");
    let (pic, mask) = (dxt5(32, true, 1), dxt5(32, true, 2));
    let stock = vec![
        ("assets/characters/ahri/smoke.tex", 3, dxt5(32, true, 3)),
        ("assets/characters/ahri/orb.scb", 3, noise(b"r3d2", 300, 1)),
        ("assets/characters/ahri/hold.tex", 3, pic.clone()),
        ("assets/characters/ahri/mask.tex", 3, mask),
        ("assets/shared/particles/fox.skn", 3, noise(b"\x33\x22\x11\x00", 300, 2)),
    ];
    let (white, tft) = (dxt5(32, true, 4), dxt5(32, true, 7));
    let companions = vec![
        ("assets/shared/particles/white.tex", 3, white.clone()),
        ("assets/shared/particles/tft.tex", 3, tft.clone()),
    ];
    let voice = vec![("assets/sounds/vo/en_us/laugh.wpk", 3, wpk(&[&noise(b"RIFF", 300, 3)]))];
    let global = vec![("assets/shared/particles/white.tex", 3, white)];
    fake_install(
        &root,
        &[
            (AHRI, stock),
            (AHRI_FR, voice),
            ("DATA/FINAL/Companions.wad.client", companions),
            ("DATA/FINAL/Global.wad.client", global),
        ],
    );
    let index = GameIndex::build(&root).unwrap();
    // What the mod names, and what it becomes.
    let renamed = [
        ("ASSETS\\Characters/Ahri/smoke.skins_ahri_hol.dds", "assets/characters/ahri/smoke.tex"),
        ("assets/characters/ahri/orb.skins_ahri_hol.scb", "assets/characters/ahri/orb.scb"),
        ("assets/mine/hold.tft_set12.dds", "assets/mine/fx/hold.dds"),
        ("assets/mine/white.dds", "assets/shared/particles/white.tex"),
        ("assets/sounds/vo/en_us/laugh.skins_ahri_hol.wpk", "assets/sounds/vo/en_us/laugh.wpk"),
    ];
    let same = [
        "assets/characters/ahri/hold.dds",
        "assets/characters/ahri/mask.dds",
        "assets/mine/fx/hold.dds",
        "assets/mine/fx/mask.dds",
        "assets/mine/tagged.skins_ahri.dds",
        "assets/mine/tft.pie_c_13.dds",
        // Not there: a number is no tag, two pictures have the name, and a mesh is only looked for in its folder.
        "assets/characters/ahri/orb.2.scb",
        "assets/mine/mask.tft_set12.dds",
        "assets/mine/fox.skn",
    ];
    let named: Vec<&str> = renamed.iter().map(|r| r.0).chain(same).collect();
    let mut m = loaded_mod(vec![
        entry("ahri.wad.client", "a/effects.bin", &bin_with_refs(&named, true)),
        entry("ahri.wad.client", "a/other.bin", &bin_with_refs(&[renamed[1].0], true)),
        entry("ahri.wad.client", "assets/mine/fx/hold.dds", &tex_to_dds(&pic).unwrap()),
        entry("ahri.wad.client", "assets/mine/fx/mask.dds", &dxt5(32, true, 5)),
        entry("ahri.wad.client", "assets/mine/tagged.skins_ahri.dds", &dxt5(32, true, 6)),
    ]);
    let repairs = repair_mod(&mut m, &index, &[]);
    assert_eq!(repairs, Repairs { done: 6, left: 0, missing: 1, never_there: 2 });
    let copy = &m.entries[5];
    assert_eq!(
        (copy.wad.as_str(), copy.path_hint.as_deref()),
        ("ahri.wad.client", Some("assets/mine/tft.pie_c_13.dds"))
    );
    assert!(copy.path_hash == path_hash("assets/mine/tft.pie_c_13.dds") && copy.data == tft && m.entries.len() == 6);
    let now: Vec<&str> = renamed.iter().map(|r| r.1).chain(same).collect();
    assert_eq!(paths_in(&m.entries[0]), now);
    assert_eq!(paths_in(&m.entries[1]), [renamed[1].1]);
    assert_eq!(repair_mod(&mut m, &index, &[]), Repairs { done: 0, ..repairs });
    std::fs::remove_dir_all(&root).ok();
}

/// What an effect swaps was named by a 4-byte hash: it is one of its own textures, which the mod may have moved
/// to another folder, or which the game has under another name now. One it does not have is no loss.
#[test]
fn swaps_name_a_texture_of_their_effect() {
    const GREEN: &str = "assets/characters/ahri/green.skins_ahri_hol.dds";
    let file = |p: &str| BinValue::Fixed(KIND_FILE, path_hash(p).to_le_bytes().to_vec());
    let hash = |p: &str| BinValue::Hash(fnv1a_32(p).to_le_bytes().to_vec());
    let effect = |swap: &str, texture: BinValue, swapped: BinValue| {
        let field = |n: &str, value: BinValue| BinField { name: fnv1a_32(n), value };
        let swap = BinStruct { class_hash: fnv1a_32(swap), fields: vec![field("oldAsset", swapped)] };
        let fields = vec![field("texture", texture), field("swap", BinValue::Struct(KIND_EMBED, Some(swap)))];
        encode_object(&BinObject { path_hash: 1, class_hash: 0x0B1E, fields }).unwrap()
    };
    let bin = |objects: Vec<Vec<u8>>| {
        PropBin { classes: vec![0x0B1E; objects.len()], objects, ..Default::default() }.to_bytes()
    };
    let text = |p: &str| BinValue::String(p.into());
    let root = tmp_root("prepare_swaps");
    let types = ["VfxAssetRemap", "Other"].map(|class| effect(class, file("a"), file("b"))).to_vec();
    let (green, blue) = ("assets/characters/ahri/green.tex", "assets/characters/ahri/blue.tex");
    let stock = vec![
        ("data/characters/ahri/skins/skin0.bin", 3, bin(types)),
        (green, 3, dxt5(32, true, 1)),
        (blue, 3, dxt5(32, true, 2)),
    ];
    fake_install(&root, &[(AHRI, stock)]);
    let index = GameIndex::build(&root).unwrap();
    let moved = "assets/mine/characters/ahri/blue.dds";
    let old = vec![
        effect("VfxAssetRemap", text(blue), hash("assets/characters/ahri/blue.dds")),
        effect("VfxAssetRemap", text(moved), hash("assets/characters/ahri/blue.dds")),
        effect("VfxAssetRemap", text(GREEN), hash(GREEN)),
        effect("VfxAssetRemap", text(blue), hash(GREEN)),
        effect("Other", text(blue), hash(GREEN)),
    ];
    let new = vec![
        effect("VfxAssetRemap", file(blue), file(blue)),
        effect("VfxAssetRemap", file(moved), file(moved)),
        effect("VfxAssetRemap", file(green), file(green)),
        effect("VfxAssetRemap", file(blue), hash(GREEN)),
        effect("Other", file(blue), hash(GREEN)),
    ];
    let mut m = loaded_mod(vec![
        entry("ahri.wad.client", "a/effects.bin", &bin(old)),
        entry("ahri.wad.client", moved, &dxt5(32, true, 3)),
    ]);
    // The renamed file, 5 textures and 3 swaps; what is no swap counts as left.
    assert_eq!(repair_mod(&mut m, &index, &[]), Repairs { done: 1 + 5 + 3, left: 1, missing: 0, never_there: 0 });
    assert!(m.entries[0].data == bin(new));
    std::fs::remove_dir_all(&root).ok();
}

/// A spell that has another name now is found by what the scripts of the game call it, in its own champion. A mod
/// loses the edits of one that is gone, unless it is nothing else.
#[test]
fn entries_find_the_spells_that_moved() {
    let spells = |of: &[(&str, &str)]| {
        let spell = |(name, script): &(&str, &str)| {
            let fields = vec![BinField { name: fnv1a_32("mScriptName"), value: BinValue::String((*script).into()) }];
            encode_object(&BinObject { path_hash: fnv1a_32(name), class_hash: 7, fields }).unwrap()
        };
        let objects: Vec<Vec<u8>> = of.iter().map(spell).collect();
        PropBin { classes: vec![7; objects.len()], objects, ..Default::default() }.to_bytes()
    };
    let ahri = [
        ("Characters/Ahri/Spells/AhriQ/AhriQ", "AhriQ"),
        ("Characters/Ahri/Spells/AhriWAbility/AhriW", "AhriW"),
        ("Characters/Ahri/Spells/One", "AhriTwice"),
        ("Characters/Ahri/Spells/Two", "AhriTwice"),
    ];
    let root = tmp_root("prepare_entries");
    let zed = ("DATA/FINAL/Champions/Zed.wad.client", spells(&[("Characters/Zed/Spells/AhriE", "AhriE")]));
    fake_install(
        &root,
        &[
            (AHRI, vec![("data/characters/ahri/ahri.bin", 3, spells(&ahri))]),
            (zed.0, vec![("data/characters/zed/zed.bin", 3, zed.1)]),
        ],
    );
    let index = GameIndex::build(&root).unwrap();
    let document = |entries: &[&str]| {
        let entries: String =
            entries.iter().map(|e| format!("    Characters/Ahri/Spells/{e}: {{mValue: 1}}\n")).collect();
        format!("modules:\n- entries:\n{entries}")
    };
    let of = |yaml: &str, entries: Vec<ModEntry>| {
        let mut m = loaded_mod(entries);
        m.game_data_yaml = Some(yaml.to_string());
        m
    };
    let edited = |m: &LoadedMod| -> Vec<u32> {
        let yaml = m.game_data_yaml.as_deref().unwrap_or("modules: []");
        let doc = crate::formats::gamedata::read_document(yaml).unwrap();
        let names = crate::formats::gamedata::entry_names(&doc);
        names.iter().map(|n| crate::formats::gamedata::entry_hash(n)).collect()
    };
    let picture = || vec![entry("ahri.wad.client", "a/new.tex", &dxt5(32, true, 1))];

    let mut m = of(&document(&["AhriQ/AhriQ", "AhriW/ahriw", "AhriE/AhriE", "AhriTwice"]), Vec::new());
    let repairs = repair_mod(&mut m, &index, &[]);
    assert_eq!((repairs.done, repairs.left), (1, 2), "one of another champion, one of two");
    let mut now = [ahri[0].0, ahri[1].0].map(fnv1a_32);
    now.sort_unstable();
    let mut found = edited(&m);
    found.sort_unstable();
    assert_eq!(found, now);

    // Nothing to do: the text stays as the author wrote it.
    let present = document(&["AhriQ/AhriQ"]);
    let mut m = of(&present, Vec::new());
    assert_eq!(repair_mod(&mut m, &index, &[]), Repairs::default());
    assert_eq!(m.game_data_yaml, Some(present));

    let gone = document(&["AhriE/AhriE"]);
    let mut m = of(&gone, picture());
    assert_eq!(repair_mod(&mut m, &index, &[]).left, 1);
    assert_eq!(m.game_data_yaml, None);
    let mut m = of(&gone, Vec::new());
    assert_eq!(repair_mod(&mut m, &index, &[]), Repairs::default());
    assert_eq!(m.game_data_yaml, Some(gone), "refused when it is read");
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn rebase_unknown_wads_maps_custom_and_vo_wads_and_respects_exclusions() {
    let root = tmp_root("prepare_rebase");
    let dat = |s: u32| noise(b"LOOS", 256, s);
    let vo_en = "assets/sounds/wwise2016/vo/en_us/characters/ahri/skins/base/ahri_base_vo_audio.wpk";
    let vo_ko = "assets/sounds/wwise2016/vo/ko_kr/characters/ahri/skins/base/ahri_base_vo_audio.wpk";
    fake_install(
        &root,
        &[
            (AHRI, vec![("a/skin.tex", 3, dat(1)), ("a/shared.tex", 3, dat(2))]),
            (AHRI_FR, vec![(vo_en, 0, dat(3))]),
            ("DATA/FINAL/Maps/Shipping/Map11.wad.client", vec![("levels/map11/rock.dat", 3, dat(4))]),
            ("DATA/FINAL/Maps/Shipping/Map22.wad.client", vec![("a/shared.tex", 3, dat(2))]),
            ("DATA/FINAL/UI.wad.client", vec![("assets/ux/icon.tex", 3, dat(5))]),
            ("DATA/FINAL/Champions/Zed.wad.client", vec![("z/a.tex", 3, dat(6)), ("z/b.tex", 3, dat(7))]),
        ],
    );
    let index = GameIndex::build(&root).unwrap();

    // Custom champion WAD + custom VO WAD (using foreign locale path) + junk files.
    let mut m = loaded_mod(vec![
        entry("ahri_2018_by_author.wad.client", "a/skin.tex", &dat(10)),
        entry("ahri_2018_by_author.wad.client", "a/new_custom.tex", &dat(11)),
        entry("vo.wad.client", vo_ko, &dat(12)),
        // Must NOT be rebased: foreign locale of installed UI WAD.
        entry("ui.ja_jp.wad.client", "a/skin.tex", &dat(13)),
        // Must NOT be rebased: numbered map WAD from another/removed map.
        entry("map21levels.wad.client", "levels/map11/rock.dat", &dat(14)),
        // Must NOT be rebased: 0 stock overlap.
        entry("brand_new_stuff.wad.client", "custom/only.tex", &dat(15)),
    ]);
    rebase_unknown_wads(&mut m, &index, &[]);
    let wads: Vec<&str> = m.entries.iter().map(|e| e.wad.as_str()).collect();
    assert_eq!(
        wads,
        [
            "ahri.wad.client",
            "ahri.wad.client",
            "ahri.fr_fr.wad.client",
            "ui.ja_jp.wad.client",
            "map21levels.wad.client",
            "brand_new_stuff.wad.client",
        ]
    );

    // Non-TFT tie-break: a file shared between Ahri and Map22 (TFT) rebases to Ahri.
    let mut tie = loaded_mod(vec![entry("my_pack.wad.client", "a/shared.tex", &dat(20))]);
    rebase_unknown_wads(&mut tie, &index, &[]);
    assert_eq!(tie.entries[0].wad, "ahri.wad.client");

    // Excluded WAD is skipped during voting.
    let mut ex = loaded_mod(vec![entry("my_pack.wad.client", "a/skin.tex", &dat(21))]);
    rebase_unknown_wads(&mut ex, &index, &[AHRI]);
    assert_eq!(ex.entries[0].wad, "my_pack.wad.client");

    // Multi-WAD mega folder (< 50% dominance across 3 WADs) is NOT collapsed into one WAD.
    let mut mega = loaded_mod(vec![
        entry("_raw.wad.client", "a/skin.tex", &dat(30)),
        entry("_raw.wad.client", "z/a.tex", &dat(31)),
        entry("_raw.wad.client", "assets/ux/icon.tex", &dat(32)),
    ]);
    rebase_unknown_wads(&mut mega, &index, &[]);
    assert!(mega.entries.iter().all(|e| e.wad == "_raw.wad.client"));

    // Collision safety with an explicit target WAD: identical bytes deduplicate; differing bytes
    // keep the explicit entry and do not create a duplicate `(wad, path_hash)`.
    let same = dat(41);
    let diff = dat(43);
    assert_ne!(same, diff);
    let mut col = loaded_mod(vec![
        entry("ahri.wad.client", "a/skin.tex", &same),
        entry("ahri.wad.client", "a/shared.tex", &same),
        entry("ahri_extra.wad.client", "a/skin.tex", &same),
        entry("ahri_extra.wad.client", "a/shared.tex", &diff),
        entry("ahri_extra.wad.client", "a/brand_new.tex", &same),
    ]);
    rebase_unknown_wads(&mut col, &index, &[]);
    assert_eq!(col.entries.len(), 4, "identical duplicate dropped");
    let keys: HashSet<(&str, u64)> = col.entries.iter().map(|e| (e.wad.as_str(), e.path_hash)).collect();
    assert_eq!(keys.len(), col.entries.len(), "no duplicate (wad, path_hash) keys");
    assert!(col.entries.iter().any(|e| e.wad == "ahri.wad.client" && e.path_hash == path_hash("a/brand_new.tex")));
    assert!(col.entries.iter().any(|e| e.wad == "ahri_extra.wad.client" && e.path_hash == path_hash("a/shared.tex")));

    std::fs::remove_dir_all(&root).ok();
}
