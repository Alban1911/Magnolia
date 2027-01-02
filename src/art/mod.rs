//! Champ Select background (1280x720) and carousel tile (380x380) synthesis.
//!
//! Pure-Rust port of the `v5` zero-blur art engine:
//! - [`yunet`]: embedded 104 KB f16 YuNet face detector (normal + flipped pass);
//! - [`focal`]: border/letterbox trimming and VFX-resilient hero focal detection;
//! - [`compose`]: Lanczos3 + CAS resampling, 0%-blur hero framing with adaptive
//!   isotropic atmospheric light-spill (portraits), 100%-real-pixel sharp framing
//!   (landscape splashes), and Riot-calibrated 380x380 carousel tiles.

mod compose;
mod focal;
mod yunet;

#[cfg(test)]
mod tests;

use anyhow::{bail, Context, Result};
use std::io::Cursor;

pub const BG_WIDTH: u32 = 1280;
pub const BG_HEIGHT: u32 = 720;
/// Output size for high-resolution landscape splashes (>1280px cropped width) so the League
/// client stays crisp even at its largest 1600x900 window size.
pub const BG_HD_WIDTH: u32 = 1600;
pub const BG_HD_HEIGHT: u32 = 900;
pub const TILE_SIZE: u32 = 380;

/// Packed 8-bit RGB image (`w * h * 3` bytes, row-major).
#[derive(Debug, Clone)]
pub struct RgbImage {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

impl RgbImage {
    pub fn new(w: u32, h: u32) -> Self {
        Self { w, h, data: vec![0u8; w as usize * h as usize * 3] }
    }

    pub fn from_rgba(w: u32, h: u32, rgba: &[u8]) -> Result<Self> {
        let pixels = w as usize * h as usize;
        if w == 0 || h == 0 || rgba.len() < pixels * 4 {
            bail!("invalid RGBA buffer ({w}x{h}, {} bytes)", rgba.len());
        }
        let mut data = Vec::with_capacity(pixels * 3);
        for px in rgba[..pixels * 4].as_chunks::<4>().0 {
            data.extend_from_slice(&px[..3]);
        }
        Ok(Self { w, h, data })
    }

    pub fn from_bgra(w: u32, h: u32, bgra: &[u8]) -> Result<Self> {
        let pixels = w as usize * h as usize;
        if w == 0 || h == 0 || bgra.len() < pixels * 4 {
            bail!("invalid BGRA buffer ({w}x{h}, {} bytes)", bgra.len());
        }
        let mut data = Vec::with_capacity(pixels * 3);
        for px in bgra[..pixels * 4].as_chunks::<4>().0 {
            data.push(px[2]);
            data.push(px[1]);
            data.push(px[0]);
        }
        Ok(Self { w, h, data })
    }

    /// Crop the integer rectangle `[x0..x1, y0..y1]` (clamped to bounds).
    pub fn crop(&self, x0: u32, y0: u32, x1: u32, y1: u32) -> Self {
        let x0 = x0.min(self.w);
        let x1 = x1.clamp(x0, self.w);
        let y0 = y0.min(self.h);
        let y1 = y1.clamp(y0, self.h);
        let nw = (x1 - x0).max(1);
        let nh = (y1 - y0).max(1);
        let mut out = vec![0u8; nw as usize * nh as usize * 3];
        let src_stride = self.w as usize * 3;
        let dst_stride = nw as usize * 3;
        for y in 0..nh as usize {
            let sy = (y0 as usize + y).min(self.h as usize - 1);
            let s_off = sy * src_stride + (x0 as usize).min(self.w as usize - 1) * 3;
            let copy_len = ((self.w as usize - (x0 as usize).min(self.w as usize - 1)) * 3).min(dst_stride);
            out[y * dst_stride..y * dst_stride + copy_len].copy_from_slice(&self.data[s_off..s_off + copy_len]);
        }
        Self { w: nw, h: nh, data: out }
    }

    /// Encode as a fast-compressed 8-bit RGB PNG.
    pub fn encode_png(&self) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(self.data.len() / 2);
        let mut enc = png::Encoder::new(&mut out, self.w, self.h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        enc.write_header().context("write PNG header")?.write_image_data(&self.data).context("write PNG data")?;
        Ok(out)
    }
}

/// Detected champion focal point (normalized `[0, 1]` on the trimmed source image).
#[derive(Debug, Clone, Copy)]
pub struct FocalPoint {
    pub fx: f32,
    pub fy: f32,
    pub face_w: f32,
    pub face_h: f32,
    pub has_face: bool,
    pub conf: f32,
}

/// Pictures come from mods: a small file can say that it is large enough to fill the memory.
const LONGEST_EDGE: u32 = 8192;

fn check_size(w: u32, h: u32) -> Result<()> {
    if w == 0 || h == 0 || w > LONGEST_EDGE || h > LONGEST_EDGE {
        bail!("a picture of {w}x{h} is not supported");
    }
    Ok(())
}

/// Decode a PNG, JPEG, TEX, or DDS byte buffer into an [`RgbImage`].
pub fn decode_to_rgb(bytes: &[u8]) -> Result<RgbImage> {
    if bytes.starts_with(b"TEX\0") || bytes.starts_with(b"DDS ") {
        let (w, h, bgra) = crate::formats::textures::decode_top_level(bytes).context("decode TEX/DDS")?;
        return RgbImage::from_bgra(w as u32, h as u32, &bgra);
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return decode_png_to_rgb(bytes);
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        return decode_jpeg_to_rgb(bytes);
    }
    bail!("unsupported image format (expected PNG, JPEG, TEX, or DDS)")
}

fn decode_png_to_rgb(bytes: &[u8]) -> Result<RgbImage> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().context("read PNG info")?;
    check_size(reader.info().width, reader.info().height)?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).context("decode PNG frame")?;
    let raw = &buf[..info.buffer_size()];
    let (w, h) = (info.width, info.height);
    let pixels = w as usize * h as usize;
    let mut data = Vec::with_capacity(pixels * 3);
    match info.color_type {
        png::ColorType::Rgb => data.extend_from_slice(&raw[..pixels * 3]),
        png::ColorType::Rgba => {
            for px in raw[..pixels * 4].as_chunks::<4>().0 {
                data.extend_from_slice(&px[..3]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in &raw[..pixels] {
                data.extend_from_slice(&[g, g, g]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw[..pixels * 2].as_chunks::<2>().0 {
                data.extend_from_slice(&[px[0], px[0], px[0]]);
            }
        }
        other => bail!("unsupported PNG color type {other:?}"),
    }
    Ok(RgbImage { w, h, data })
}

fn decode_jpeg_to_rgb(bytes: &[u8]) -> Result<RgbImage> {
    let mut dec = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    dec.read_info().context("read JPEG info")?;
    let info = dec.info().context("JPEG info missing")?;
    check_size(info.width.into(), info.height.into())?;
    let pixels = dec.decode().context("decode JPEG")?;
    let (w, h) = (info.width as u32, info.height as u32);
    let count = w as usize * h as usize;
    let data = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => pixels[..count * 3].to_vec(),
        jpeg_decoder::PixelFormat::L8 => {
            let mut out = Vec::with_capacity(count * 3);
            for &g in &pixels[..count] {
                out.extend_from_slice(&[g, g, g]);
            }
            out
        }
        jpeg_decoder::PixelFormat::CMYK32 => {
            let mut out = Vec::with_capacity(count * 3);
            for px in pixels[..count * 4].as_chunks::<4>().0 {
                let k = px[3] as u32;
                out.push(((px[0] as u32 * k) / 255) as u8);
                out.push(((px[1] as u32 * k) / 255) as u8);
                out.push(((px[2] as u32 * k) / 255) as u8);
            }
            out
        }
        other => bail!("unsupported JPEG pixel format {other:?}"),
    };
    Ok(RgbImage { w, h, data })
}

/// Trim borders, detect the hero focal point once, and generate both the 1280x720 Champ Select
/// background PNG and the 380x380 carousel tile PNG.
pub fn generate_champ_select_assets(src: &RgbImage) -> Result<(Vec<u8>, Vec<u8>)> {
    let trimmed = focal::trim_dark_border(src);
    let fp = focal::detect_hero_focal(&trimmed);
    let bg = compose::generate_background(&trimmed, fp).encode_png()?;
    let tile = compose::generate_tile(&trimmed, fp, TILE_SIZE).encode_png()?;
    Ok((bg, tile))
}

/// Generate a 1280x720 Champ Select background PNG from `src`.
pub fn generate_background_png(src: &RgbImage) -> Result<Vec<u8>> {
    let trimmed = focal::trim_dark_border(src);
    let fp = focal::detect_hero_focal(&trimmed);
    compose::generate_background(&trimmed, fp).encode_png()
}

/// Generate a 380x380 carousel tile PNG from `src`.
pub fn generate_tile_png(src: &RgbImage) -> Result<Vec<u8>> {
    let trimmed = focal::trim_dark_border(src);
    let fp = focal::detect_hero_focal(&trimmed);
    compose::generate_tile(&trimmed, fp, TILE_SIZE).encode_png()
}

/// Resize an already-square/icon source (such as a skin's dedicated HUD square icon) cleanly to
/// 380x380 PNG without re-cropping.
pub fn format_icon_tile_png(src: &RgbImage) -> Result<Vec<u8>> {
    compose::format_icon_tile(src, TILE_SIZE).encode_png()
}
