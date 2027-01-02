use super::*;

#[test]
fn f16_and_synthetic_pipeline_work() {
    // Verify synthetic portrait + landscape images produce valid PNGs of exact target dimensions.
    let mut portrait = RgbImage::new(308, 560);
    for y in 0..560u32 {
        for x in 0..308u32 {
            let off = (y as usize * 308 + x as usize) * 3;
            portrait.data[off] = (x * 255 / 308) as u8;
            portrait.data[off + 1] = (y * 255 / 560) as u8;
            portrait.data[off + 2] = 120;
        }
    }
    let (bg_png, tile_png) = generate_champ_select_assets(&portrait).unwrap();
    let bg = decode_to_rgb(&bg_png).unwrap();
    let tile = decode_to_rgb(&tile_png).unwrap();
    assert_eq!((bg.w, bg.h), (BG_WIDTH, BG_HEIGHT));
    assert_eq!((tile.w, tile.h), (TILE_SIZE, TILE_SIZE));

    let mut landscape = RgbImage::new(1215, 717);
    for (i, b) in landscape.data.iter_mut().enumerate() {
        *b = ((i * 37) % 251) as u8;
    }
    let (bg2, tile2) = generate_champ_select_assets(&landscape).unwrap();
    let bg2 = decode_to_rgb(&bg2).unwrap();
    let tile2 = decode_to_rgb(&tile2).unwrap();
    assert_eq!((bg2.w, bg2.h), (BG_WIDTH, BG_HEIGHT));
    assert_eq!((tile2.w, tile2.h), (TILE_SIZE, TILE_SIZE));

    // High-resolution landscape splash (>1280px cropped width) emits crisp 1600x900 output.
    let mut hd_landscape = RgbImage::new(2560, 1440);
    for (i, b) in hd_landscape.data.iter_mut().enumerate() {
        *b = ((i * 53) % 251) as u8;
    }
    let bg_hd = decode_to_rgb(&generate_background_png(&hd_landscape).unwrap()).unwrap();
    assert_eq!((bg_hd.w, bg_hd.h), (BG_HD_WIDTH, BG_HD_HEIGHT));
}

/// A few bytes that say they are a picture of a million by a million pixels.
#[test]
fn a_huge_picture_is_refused() {
    let side = 1_000_000u32;
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, side, side);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().unwrap();
    writer.write_chunk(png::chunk::IDAT, &[0x78, 0x9C, 3, 0, 0, 0, 0, 1]).unwrap();
    drop(writer);
    assert!(png.len() < 100);
    assert!(decode_to_rgb(&png).unwrap_err().to_string().contains("1000000x1000000"));

    // The size of a JPEG is in its frame header.
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8, 0xFF, 0xFF, 0xFF, 0xFF, 1, 1, 0x11, 0];
    jpeg.extend([0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0, 0xFF, 0xD9]);
    assert!(decode_to_rgb(&jpeg).unwrap_err().to_string().contains("65535x65535"));
}

#[test]
fn trims_black_letterbox_bars() {
    let mut img = RgbImage::new(200, 400);
    // Top 300 rows bright, bottom 100 rows pure black letterbox (25%)
    for y in 0..300usize {
        for x in 0..200usize {
            let off = (y * 200 + x) * 3;
            img.data[off] = 180;
            img.data[off + 1] = 120;
            img.data[off + 2] = 90;
        }
    }
    let trimmed = focal::trim_dark_border(&img);
    assert!(trimmed.h <= 305 && trimmed.h >= 290, "expected ~300, got {}", trimmed.h);
}

/// The face detector runs, and sees none where there is none.
#[test]
fn no_face_is_found_in_a_plain_picture() {
    let mut img = RgbImage::new(320, 320);
    img.data.iter_mut().enumerate().for_each(|(i, b)| *b = (i / 960 % 200) as u8);
    assert!(!focal::detect_hero_focal(&img).has_face);
}

/// Prints where it sees the face in each picture of the folder `MAGNOLIA_PICTURES`.
#[test]
#[ignore = "needs a folder of pictures"]
fn says_where_the_faces_are() {
    let dir = std::env::var("MAGNOLIA_PICTURES").expect("MAGNOLIA_PICTURES: a folder of pictures");
    for path in std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_file()) {
        let Ok(picture) = decode_to_rgb(&std::fs::read(&path).unwrap()) else { continue };
        let found = focal::detect_hero_focal(&focal::trim_dark_border(&picture));
        println!("{}: {found:?}", path.file_name().unwrap().to_string_lossy());
    }
}
