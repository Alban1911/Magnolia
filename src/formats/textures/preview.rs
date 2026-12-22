//! PNG previews of textures.

use super::*;

/// Half of each edge, 2x2 pixels averaged into one.
fn downsample_2x(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
    let nw = w / 2;
    let nh = h / 2;
    let mut out = vec![0u8; nw * nh * 4];
    for y in 0..nh {
        for x in 0..nw {
            let mut sum = [0u32; 4];
            for dy in 0..2 {
                for dx in 0..2 {
                    let s = ((y * 2 + dy) * w + (x * 2 + dx)) * 4;
                    for c in 0..4 {
                        sum[c] += bgra[s + c] as u32;
                    }
                }
            }
            let d = (y * nw + x) * 4;
            for c in 0..4 {
                out[d + c] = ((sum[c] + 2) / 4) as u8;
            }
        }
    }
    out
}

/// The largest level of a `TEX\0` or `DDS ` texture as an RGBA PNG for the page, halved until no
/// edge is over 768 pixels.
pub fn tex_or_dds_to_png(data: &[u8]) -> Result<Vec<u8>> {
    let (mut w, mut h, mut pixels) = decode::decode_top_level(data)?;
    while (w > 768 || h > 768) && w >= 4 && h >= 4 {
        pixels = downsample_2x(&pixels, w, h);
        w /= 2;
        h /= 2;
    }
    // BGRA to the RGBA of a PNG.
    for px in pixels.chunks_exact_mut(4) {
        px.swap(0, 2);
    }

    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.write_header()?.write_image_data(&pixels)?;
    Ok(out)
}
