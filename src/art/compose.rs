//! `v5` zero-blur background (1280x720) and Riot-calibrated tile (380x380) composer.

use super::{FocalPoint, RgbImage, BG_HD_HEIGHT, BG_HD_WIDTH, BG_HEIGHT, BG_WIDTH};
use std::f32::consts::PI;
use std::sync::OnceLock;

#[inline]
pub(super) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = if edge0 < edge1 {
        ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0)
    } else {
        ((edge0 - x) / (edge0 - edge1)).clamp(0.0, 1.0)
    };
    t * t * (3.0 - 2.0 * t)
}

fn gaussian_kernel(sigma: f32) -> Vec<f32> {
    let r = (sigma * 3.0).ceil().max(1.0) as isize;
    let mut k = Vec::with_capacity((2 * r + 1) as usize);
    let inv2s2 = 1.0 / (2.0 * sigma * sigma);
    let mut sum = 0.0f32;
    for d in -r..=r {
        let v = (-(d * d) as f32 * inv2s2).exp();
        k.push(v);
        sum += v;
    }
    for v in &mut k {
        *v /= sum;
    }
    k
}

/// Separable Gaussian blur on a single-channel `f32` grid (edge-clamped).
pub(super) fn gaussian_blur_1ch(src: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    if sigma < 0.1 || w == 0 || h == 0 {
        return src.to_vec();
    }
    let k = gaussian_kernel(sigma);
    let r = (k.len() / 2) as isize;
    let mut tmp = vec![0.0f32; w * h];
    let mut out = vec![0.0f32; w * h];

    // Horizontal
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let drow = &mut tmp[y * w..(y + 1) * w];
        for (x, out) in drow.iter_mut().enumerate() {
            let mut acc = 0.0f32;
            for (ki, &kv) in k.iter().enumerate() {
                let sx = (x as isize + ki as isize - r).clamp(0, w as isize - 1) as usize;
                acc += row[sx] * kv;
            }
            *out = acc;
        }
    }
    // Vertical
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0f32;
            for (ki, &kv) in k.iter().enumerate() {
                let sy = (y as isize + ki as isize - r).clamp(0, h as isize - 1) as usize;
                acc += tmp[sy * w + x] * kv;
            }
            out[y * w + x] = acc;
        }
    }
    out
}

/// Separable Gaussian blur on an interleaved RGB `f32` buffer (`w * h * 3`).
fn gaussian_blur_rgb_f32(src: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    if sigma < 0.1 || w == 0 || h == 0 {
        return src.to_vec();
    }
    let k = gaussian_kernel(sigma);
    let r = (k.len() / 2) as isize;
    let mut tmp = vec![0.0f32; w * h * 3];
    let mut out = vec![0.0f32; w * h * 3];

    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f32; 3];
            for (ki, &kv) in k.iter().enumerate() {
                let sx = (x as isize + ki as isize - r).clamp(0, w as isize - 1) as usize;
                let off = (y * w + sx) * 3;
                acc[0] += src[off] * kv;
                acc[1] += src[off + 1] * kv;
                acc[2] += src[off + 2] * kv;
            }
            let d = (y * w + x) * 3;
            tmp[d..d + 3].copy_from_slice(&acc);
        }
    }
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f32; 3];
            for (ki, &kv) in k.iter().enumerate() {
                let sy = (y as isize + ki as isize - r).clamp(0, h as isize - 1) as usize;
                let off = (sy * w + x) * 3;
                acc[0] += tmp[off] * kv;
                acc[1] += tmp[off + 1] * kv;
                acc[2] += tmp[off + 2] * kv;
            }
            let d = (y * w + x) * 3;
            out[d..d + 3].copy_from_slice(&acc);
        }
    }
    out
}

#[inline]
fn sinc(x: f32) -> f32 {
    if x.abs() < 1e-6 {
        1.0
    } else {
        let px = PI * x;
        px.sin() / px
    }
}

#[inline]
fn lanczos3(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 3.0 {
        sinc(ax) * sinc(ax / 3.0)
    } else {
        0.0
    }
}

#[inline]
fn catmull_rom(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1.0 {
        1.5 * ax * ax * ax - 2.5 * ax * ax + 1.0
    } else if ax < 2.0 {
        -0.5 * ax * ax * ax + 2.5 * ax * ax - 4.0 * ax + 2.0
    } else {
        0.0
    }
}

/// Precomputed 1D resampling taps `(start_idx, weights)` for every output sample.
struct Taps {
    starts: Vec<usize>,
    lens: Vec<usize>,
    weights: Vec<f32>,
}

fn build_taps(src_len: usize, dst_len: usize, radius: f32, kernel: fn(f32) -> f32) -> Taps {
    let ratio = src_len as f32 / dst_len as f32;
    let filter_scale = ratio.max(1.0);
    let support = radius * filter_scale;

    let mut starts = Vec::with_capacity(dst_len);
    let mut lens = Vec::with_capacity(dst_len);
    let mut weights = Vec::with_capacity(dst_len * (support.ceil() as usize * 2 + 2));

    for d in 0..dst_len {
        let center = (d as f32 + 0.5) * ratio - 0.5;
        let lo = (center - support).floor().max(0.0) as usize;
        let hi = (center + support).ceil().min((src_len - 1) as f32) as usize;
        let w_start = weights.len();
        let mut sum = 0.0f32;
        for s in lo..=hi {
            let w = kernel((s as f32 - center) / filter_scale);
            weights.push(w);
            sum += w;
        }
        if sum.abs() > 1e-6 {
            let inv = 1.0 / sum;
            for w in &mut weights[w_start..] {
                *w *= inv;
            }
        }
        starts.push(lo);
        lens.push(hi - lo + 1);
    }
    Taps { starts, lens, weights }
}

fn resample_rgb_f32(
    src: &[f32],
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    radius: f32,
    kernel: fn(f32) -> f32,
) -> Vec<f32> {
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    let tx = build_taps(sw, dw, radius, kernel);
    let ty = build_taps(sh, dh, radius, kernel);

    // Horizontal pass: (sw, sh) -> (dw, sh)
    let mut tmp = vec![0.0f32; dw * sh * 3];
    for y in 0..sh {
        let srow = &src[y * sw * 3..(y + 1) * sw * 3];
        let drow = &mut tmp[y * dw * 3..(y + 1) * dw * 3];
        let mut wi = 0usize;
        for dx in 0..dw {
            let s0 = tx.starts[dx];
            let len = tx.lens[dx];
            let mut acc = [0.0f32; 3];
            for k in 0..len {
                let w = tx.weights[wi + k];
                let off = (s0 + k) * 3;
                acc[0] += srow[off] * w;
                acc[1] += srow[off + 1] * w;
                acc[2] += srow[off + 2] * w;
            }
            wi += len;
            let d = dx * 3;
            drow[d..d + 3].copy_from_slice(&acc);
        }
    }

    // Vertical pass: (dw, sh) -> (dw, dh)
    let mut out = vec![0.0f32; dw * dh * 3];
    let mut wi = 0usize;
    for dy in 0..dh {
        let s0 = ty.starts[dy];
        let len = ty.lens[dy];
        let drow = &mut out[dy * dw * 3..(dy + 1) * dw * 3];
        for dx in 0..dw {
            let mut acc = [0.0f32; 3];
            for k in 0..len {
                let w = ty.weights[wi + k];
                let off = ((s0 + k) * dw + dx) * 3;
                acc[0] += tmp[off] * w;
                acc[1] += tmp[off + 1] * w;
                acc[2] += tmp[off + 2] * w;
            }
            let d = dx * 3;
            drow[d] = acc[0].clamp(0.0, 255.0);
            drow[d + 1] = acc[1].clamp(0.0, 255.0);
            drow[d + 2] = acc[2].clamp(0.0, 255.0);
        }
        wi += len;
    }
    out
}

pub(super) fn resize_bilinear_rgb(src: &RgbImage, dw: u32, dh: u32) -> RgbImage {
    let f: Vec<f32> = src.data.iter().map(|&v| v as f32).collect();
    let res = resample_rgb_f32(&f, src.w as usize, src.h as usize, dw as usize, dh as usize, 1.0, |x| {
        (1.0 - x.abs()).max(0.0)
    });
    RgbImage { w: dw, h: dh, data: res.into_iter().map(|v| (v + 0.5).clamp(0.0, 255.0) as u8).collect() }
}

fn crop_and_resize_lanczos3_f32(
    src: &RgbImage,
    sx0: f32,
    sy0: f32,
    sx1: f32,
    sy1: f32,
    dw: usize,
    dh: usize,
) -> Vec<f32> {
    let x0 = sx0.floor().clamp(0.0, (src.w - 1) as f32) as u32;
    let y0 = sy0.floor().clamp(0.0, (src.h - 1) as f32) as u32;
    let x1 = sx1.ceil().clamp((x0 + 1) as f32, src.w as f32) as u32;
    let y1 = sy1.ceil().clamp((y0 + 1) as f32, src.h as f32) as u32;
    let cropped = src.crop(x0, y0, x1, y1);
    let cw = cropped.w as usize;
    let ch = cropped.h as usize;
    let f: Vec<f32> = cropped.data.iter().map(|&v| v as f32).collect();

    // Two-stage Lanczos when upscaling significantly (>1.6x) for smoother painted contours
    if dw as f32 > cw as f32 * 1.6 {
        let mw = ((cw as f32 * dw as f32).sqrt().round() as usize).max(1);
        let mh = ((ch as f32 * dh as f32).sqrt().round() as usize).max(1);
        let mid = resample_rgb_f32(&f, cw, ch, mw, mh, 3.0, lanczos3);
        resample_rgb_f32(&mid, mw, mh, dw, dh, 3.0, lanczos3)
    } else {
        resample_rgb_f32(&f, cw, ch, dw, dh, 3.0, lanczos3)
    }
}

/// Contrast-Adaptive Sharpening (AMD FidelityFX CAS) on an interleaved RGB `f32` buffer in `[0, 255]`.
fn cas_sharpen(rgb: &[f32], w: usize, h: usize, strength: f32) -> Vec<f32> {
    if strength <= 0.0 || w < 3 || h < 3 {
        return rgb.to_vec();
    }
    let peak = -1.0 / (8.0 - 3.0 * strength.clamp(0.0, 1.0));
    let mut out = vec![0.0f32; rgb.len()];
    for y in 0..h {
        let ym = y.saturating_sub(1);
        let yp = (y + 1).min(h - 1);
        for x in 0..w {
            let xm = x.saturating_sub(1);
            let xp = (x + 1).min(w - 1);
            let ic = (y * w + x) * 3;
            let in_ = (ym * w + x) * 3;
            let is_ = (yp * w + x) * 3;
            let iw = (y * w + xm) * 3;
            let ie = (y * w + xp) * 3;
            for ch in 0..3 {
                let c = rgb[ic + ch] / 255.0;
                let n = rgb[in_ + ch] / 255.0;
                let s = rgb[is_ + ch] / 255.0;
                let wl = rgb[iw + ch] / 255.0;
                let e = rgb[ie + ch] / 255.0;
                let mn = n.min(s).min(wl).min(e).min(c);
                let mx = n.max(s).max(wl).max(e).max(c);
                let amp = ((mn.min(1.0 - mx) / mx.max(1e-4)).clamp(0.0, 1.0)).sqrt();
                let wt = amp * peak;
                let v =
                    ((c + wt * (n + s + wl + e)) / (1.0 + 4.0 * wt)).clamp((mn - 0.03).max(0.0), (mx + 0.03).min(1.0));
                out[ic + ch] = (v * 255.0).clamp(0.0, 255.0);
            }
        }
    }
    out
}

/// Deterministic multi-scale film/canvas grain (`fine`, `coarse_cloud`) for 1280x720 atmospheric canvas.
fn painterly_grain() -> &'static (Vec<f32>, Vec<f32>) {
    static GRAIN: OnceLock<(Vec<f32>, Vec<f32>)> = OnceLock::new();
    GRAIN.get_or_init(|| {
        let (w, h) = (BG_WIDTH as usize, BG_HEIGHT as usize);
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next_f32 = || -> f32 {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            ((z >> 40) as f32 + 0.5) / ((1u32 << 24) as f32)
        };
        let mut next_norm = || -> f32 {
            let u1 = next_f32().max(1e-7);
            let u2 = next_f32();
            (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
        };

        let fine: Vec<f32> = (0..w * h).map(|_| next_norm()).collect();

        let (cw, ch) = (w / 16, h / 16);
        let coarse_raw: Vec<f32> = (0..cw * ch).map(|_| next_norm()).collect();
        let coarse_blur = gaussian_blur_1ch(&coarse_raw, cw, ch, 2.2);
        let mn = coarse_blur.iter().copied().fold(f32::INFINITY, f32::min);
        let mx = coarse_blur.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let span = (mx - mn).max(1e-6);
        let mut coarse_rgb = Vec::with_capacity(cw * ch * 3);
        for &v in &coarse_blur {
            let n = (v - mn) / span * 255.0;
            coarse_rgb.extend_from_slice(&[n, n, n]);
        }
        let up = resample_rgb_f32(&coarse_rgb, cw, ch, w, h, 2.0, catmull_rom);
        let cloud: Vec<f32> = (0..w * h).map(|i| up[i * 3] / 255.0 - 0.5).collect();
        (fine, cloud)
    })
}

fn median_f32(vals: &mut [f32]) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(f32::total_cmp);
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        vals[mid]
    } else {
        0.5 * (vals[mid - 1] + vals[mid])
    }
}

fn extract_palette(hero: &[f32], hw: usize, hh: usize) -> ([f32; 3], f32) {
    let bx = ((hw as f32 * 0.18) as usize).max(4);
    let by = ((hh as f32 * 0.15) as usize).max(4);
    let mut peri = Vec::new();
    let mut lums = Vec::new();
    for y in 0..hh {
        for x in 0..hw {
            if x < bx || x >= hw.saturating_sub(bx) || y < by {
                let off = (y * hw + x) * 3;
                let (r, g, b) = (hero[off], hero[off + 1], hero[off + 2]);
                peri.push([r, g, b]);
                lums.push(0.299 * r + 0.587 * g + 0.114 * b);
            }
        }
    }
    if lums.is_empty() {
        return ([12.0, 16.0, 24.0], 30.0);
    }
    let mut sorted = lums.clone();
    sorted.sort_by(f32::total_cmp);
    let pct = |p: f32| sorted[((p / 100.0) * (sorted.len() - 1) as f32).round() as usize];
    let med_peri_lum = pct(50.0);
    let lo_cut = pct(10.0);
    let hi_cut = pct(45.0).max(lo_cut + 2.0);

    let (mut rs, mut gs, mut bs) = (Vec::new(), Vec::new(), Vec::new());
    for (px, &l) in peri.iter().zip(&lums) {
        if l >= lo_cut && l <= hi_cut {
            rs.push(px[0]);
            gs.push(px[1]);
            bs.push(px[2]);
        }
    }
    if rs.len() <= 10 {
        rs = peri.iter().map(|p| p[0]).collect();
        gs = peri.iter().map(|p| p[1]).collect();
        bs = peri.iter().map(|p| p[2]).collect();
    }
    let base = [median_f32(&mut rs), median_f32(&mut gs), median_f32(&mut bs)];
    let b_lum = 0.299 * base[0] + 0.587 * base[1] + 0.114 * base[2] + 1e-4;
    let target_dark = (med_peri_lum * 0.24).clamp(10.0, 38.0);
    let scale = target_dark / b_lum;
    let deep_shadow =
        [(base[0] * scale).clamp(4.0, 65.0), (base[1] * scale).clamp(4.0, 65.0), (base[2] * scale).clamp(4.0, 65.0)];
    (deep_shadow, med_peri_lum)
}

/// Generate the `v5` Champ Select background (1280x720, or 1600x900 for high-res landscape art)
/// from an already-trimmed source image.
pub(super) fn generate_background(src: &RgbImage, focal: FocalPoint) -> RgbImage {
    let (w, h) = (BG_WIDTH as usize, BG_HEIGHT as usize);
    let (wf, hf) = (w as f32, h as f32);
    let (sw, sh) = (src.w as f32, src.h as f32);
    let aspect = sw / sh;

    // ── LANDSCAPE SPLASH ART: 100% REAL PIXELS, ZERO BLUR ───────────────────
    if aspect >= 1.05 {
        let cover_w = if aspect > wf / hf { sh * (wf / hf) } else { sw };
        let mut desired_zoom =
            if focal.has_face && focal.face_h > 0.03 { (0.195 / focal.face_h).clamp(1.0, 2.02) } else { 1.50 };
        let edge_dist = focal.fx.min(1.0 - focal.fx);
        if edge_dist < 0.32 {
            let needed = cover_w / (2.0 * edge_dist * sw * 1.12).max(1.0);
            desired_zoom = desired_zoom.max(needed).clamp(1.0, 2.08);
        }
        let mut crop_w = (cover_w / desired_zoom).min(sw);
        let mut crop_h = crop_w * (hf / wf);
        if crop_h > sh {
            crop_h = sh;
            crop_w = crop_h * (wf / hf);
        }
        let crop_x0 = (focal.fx * sw - 0.50 * crop_w).clamp(0.0, (sw - crop_w).max(0.0));
        let crop_y0 = (focal.fy * sh - 0.315 * crop_h).clamp(0.0, (sh - crop_h).max(0.0));

        // Preserve extra sharpness on high-resolution splashes (1080p/1440p/4K) for 1600x900 clients.
        let (out_w_u32, out_h_u32) = if crop_w > wf { (BG_HD_WIDTH, BG_HD_HEIGHT) } else { (BG_WIDTH, BG_HEIGHT) };
        let (ow, oh) = (out_w_u32 as usize, out_h_u32 as usize);
        let (owf, ohf) = (ow as f32, oh as f32);

        let arr = crop_and_resize_lanczos3_f32(src, crop_x0, crop_y0, crop_x0 + crop_w, crop_y0 + crop_h, ow, oh);
        let upscale = owf / crop_w.max(1.0);
        let sharp = cas_sharpen(&arr, ow, oh, (0.24 + 0.20 * (upscale - 1.0).max(0.0)).clamp(0.24, 0.52));

        let mut out = vec![0u8; ow * oh * 3];
        for y in 0..oh {
            let yn = y as f32 / ohf;
            let bot = 1.0 - 0.22 * smoothstep(500.0 / 720.0, 718.0 / 720.0, yn);
            let top = 1.0 - 0.14 * smoothstep(70.0 / 720.0, 0.0, yn);
            for x in 0..ow {
                let xn = x as f32 / owf;
                let r_vig = ((xn - 0.5) / 0.5).hypot((yn - 310.0 / 720.0) / (435.0 / 720.0));
                let vig = 1.0 - 0.35 * smoothstep(0.46, 0.98, r_vig);
                let shade = vig * bot * top;
                let sat_boost = 1.0 + 0.12 * (1.0 - shade);
                let off = (y * ow + x) * 3;
                let r = sharp[off] * shade;
                let g = sharp[off + 1] * shade;
                let b = sharp[off + 2] * shade;
                let lum = 0.299 * r + 0.587 * g + 0.114 * b;
                out[off] = (lum + (r - lum) * sat_boost + 0.5).clamp(0.0, 255.0) as u8;
                out[off + 1] = (lum + (g - lum) * sat_boost + 0.5).clamp(0.0, 255.0) as u8;
                out[off + 2] = (lum + (b - lum) * sat_boost + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
        return RgbImage { w: out_w_u32, h: out_h_u32, data: out };
    }

    // ── PORTRAIT / SQUARE: ZERO-BLUR SHARP HERO + VOLUMETRIC LIGHT FIELD ────
    let mut target_hero_w = if aspect < 0.85 {
        let mut tw = 690.0f32;
        if focal.has_face && focal.face_w > 0.05 {
            let ideal = (142.0 / focal.face_w).clamp(655.0, 735.0);
            tw = 0.40 * tw + 0.60 * ideal;
        }
        tw
    } else {
        (720.0 * aspect).min(960.0)
    };
    let mut crop_w = sw * (wf / target_hero_w);
    let mut crop_h = crop_w * (hf / wf);
    if crop_h > sh * 1.05 {
        crop_h = sh * 1.05;
        crop_w = crop_h * (wf / hf);
        target_hero_w = sw * (wf / crop_w);
    }
    let half_margin = ((target_hero_w - 590.0) / (2.0 * target_hero_w)).max(0.04);
    let fx_clamped = focal.fx.clamp(0.50 - half_margin, 0.50 + half_margin);
    let crop_x0 = fx_clamped * sw - 0.50 * crop_w;
    let crop_y0 = (focal.fy * sh - 0.345 * crop_h).clamp(-0.055 * crop_h, (sh - crop_h).max(0.0));

    let scale_x = wf / crop_w;
    let scale_y = hf / crop_h;
    let sx0 = crop_x0.max(0.0);
    let sx1 = (crop_x0 + crop_w).min(sw);
    let sy0 = crop_y0.max(0.0);
    let sy1 = (crop_y0 + crop_h).min(sh);
    let dx0 = ((sx0 - crop_x0) * scale_x).round().clamp(0.0, (w - 1) as f32) as usize;
    let dx1 = ((sx1 - crop_x0) * scale_x).round().clamp((dx0 + 1) as f32, wf) as usize;
    let dy0 = ((sy0 - crop_y0) * scale_y).round().clamp(0.0, (h - 1) as f32) as usize;
    let dy1 = ((sy1 - crop_y0) * scale_y).round().clamp((dy0 + 1) as f32, hf) as usize;
    let (hw, hh) = (dx1 - dx0, dy1 - dy0);

    let hero_raw = crop_and_resize_lanczos3_f32(src, sx0, sy0, sx1, sy1, hw, hh);
    let upscale = hw as f32 / (sx1 - sx0).max(1.0);
    let hero_arr = cas_sharpen(&hero_raw, hw, hh, (0.32 + 0.24 * (upscale - 1.0).max(0.0)).clamp(0.32, 0.60));

    let (deep_shadow, med_peri_lum) = extract_palette(&hero_arr, hw, hh);
    let bright_skin = smoothstep(55.0, 145.0, med_peri_lum);

    // Layer 1: Ultra-smooth far-field mood color wash (32x18 -> blur -> bicubic 1280x720)
    let tiny_far = resample_rgb_f32(&hero_raw, hw, hh, 32, 18, 1.0, |x| (1.0 - x.abs()).max(0.0));
    let tiny_far_blur = gaussian_blur_rgb_f32(&tiny_far, 32, 18, 3.5);
    let far_field = resample_rgb_f32(&tiny_far_blur, 32, 18, w, h, 2.0, catmull_rom);

    // Layer 2: Volumetric isotropic light spill from the portrait placed on 160x90 canvas
    let (sm_w, sm_h) = (160usize, 90usize);
    let s_dx0 = ((dx0 * sm_w) as f32 / wf).round() as usize;
    let s_dx1 = (((dx1 * sm_w) as f32 / wf).round() as usize).clamp(s_dx0 + 1, sm_w);
    let s_dy0 = ((dy0 * sm_h) as f32 / hf).round() as usize;
    let s_dy1 = (((dy1 * sm_h) as f32 / hf).round() as usize).clamp(s_dy0 + 1, sm_h);
    let mut spill_canvas = vec![0.0f32; sm_w * sm_h * 3];
    spill_canvas.as_chunks_mut().0.fill(deep_shadow);
    let hero_sm = resample_rgb_f32(&hero_raw, hw, hh, s_dx1 - s_dx0, s_dy1 - s_dy0, 1.0, |x| (1.0 - x.abs()).max(0.0));
    let shw = s_dx1 - s_dx0;
    for y in 0..(s_dy1 - s_dy0) {
        let src_row = &hero_sm[y * shw * 3..(y + 1) * shw * 3];
        let dst_off = ((s_dy0 + y) * sm_w + s_dx0) * 3;
        spill_canvas[dst_off..dst_off + shw * 3].copy_from_slice(src_row);
    }
    let spill_blur = gaussian_blur_rgb_f32(&spill_canvas, sm_w, sm_h, 14.0);
    let spill_field = resample_rgb_f32(&spill_blur, sm_w, sm_h, w, h, 2.0, catmull_rom);

    let (fine_grain, coarse_cloud) = painterly_grain();
    let far_gain = 0.28 + 0.20 * bright_skin;
    let spill_gain = 0.52 + 0.26 * bright_skin;
    let feather_frac = 0.21 + 0.07 * bright_skin;
    let rx_hero = (hw as f32 * 0.51).max(335.0);

    let mut out = vec![0u8; w * h * 3];
    for y in 0..h {
        let yf = y as f32;
        let bot = 1.0 - 0.26 * smoothstep(490.0, 718.0, yf);
        let top = 1.0 - 0.15 * smoothstep(74.0, 0.0, yf);
        let y_bend = ((yf - 305.0) / 360.0).powi(2);
        let feather_x = (hw as f32 * (feather_frac + 0.10 * y_bend)).clamp(100.0, 235.0);
        let mut alpha_y = 1.0f32;
        if dy0 > 0 && y >= dy0 {
            alpha_y *= smoothstep(0.0, (dy0 as f32 * 1.2 + 24.0).max(28.0), (y - dy0) as f32);
        }
        if dy1 < h && y < dy1 {
            alpha_y *= smoothstep(0.0, ((h - dy1) as f32 * 1.2 + 24.0).max(28.0), (dy1 - 1 - y) as f32);
        }

        for x in 0..w {
            let xf = x as f32;
            let idx = y * w + x;
            let off = idx * 3;

            // Ambient backdrop pixel
            let r_bg = ((xf - 640.0) / 600.0).hypot((yf - 305.0) / 425.0);
            let fr = far_field[off];
            let fg = far_field[off + 1];
            let fb = far_field[off + 2];
            let f_lum = (0.299 * fr + 0.587 * fg + 0.114 * fb) / 255.0;
            let f_scale = far_gain / (1.0 + (1.25 - 0.35 * bright_skin) * f_lum);
            let s_fall = (-0.95 * (r_bg - 0.35).max(0.0).powi(2)).exp();
            let s_scale = spill_gain * 0.52 * s_fall;

            let mut ar = fr * f_scale * 0.48 + spill_field[off] * s_scale;
            let mut ag = fg * f_scale * 0.48 + spill_field[off + 1] * s_scale;
            let mut ab = fb * f_scale * 0.48 + spill_field[off + 2] * s_scale;
            let al = 0.299 * ar + 0.587 * ag + 0.114 * ab;
            let cloud_vig = (1.0 + 0.18 * coarse_cloud[idx]) * (1.0 - 0.52 * smoothstep(0.46, 1.12, r_bg));
            let ds_w = 0.18 * (1.0 - 0.45 * smoothstep(0.5, 1.2, r_bg));
            let grain = fine_grain[idx] * 1.4;
            ar = (al + (ar - al) * 1.24) * cloud_vig * 0.82 + deep_shadow[0] * ds_w + grain;
            ag = (al + (ag - al) * 1.24) * cloud_vig * 0.82 + deep_shadow[1] * ds_w + grain;
            ab = (al + (ab - al) * 1.24) * cloud_vig * 0.82 + deep_shadow[2] * ds_w + grain;

            let (mut cr, mut cg, mut cb) = (ar, ag, ab);

            // Composite razor-sharp hero (0% blur!)
            if x >= dx0 && x < dx1 && y >= dy0 && y < dy1 {
                let d_edge_x = (x - dx0).min(dx1 - 1 - x) as f32;
                let alpha_x = smoothstep(0.0, 1.0, d_edge_x / feather_x);
                let r_hero = ((xf - 640.0) / rx_hero).hypot((yf - 305.0) / 445.0);
                let alpha_rad = 1.0 - 0.84 * smoothstep(0.82, 1.16, r_hero);
                let a = alpha_x * alpha_y * alpha_rad;
                let edge_tone = if bright_skin > 0.35 { 0.68 + 0.32 * a } else { 0.60 + 0.40 * a };
                let hoff = ((y - dy0) * hw + (x - dx0)) * 3;
                cr = hero_arr[hoff] * edge_tone * a + ar * (1.0 - a);
                cg = hero_arr[hoff + 1] * edge_tone * a + ag * (1.0 - a);
                cb = hero_arr[hoff + 2] * edge_tone * a + ab * (1.0 - a);
            }

            let r_vig = ((xf - 640.0) / 640.0).hypot((yf - 305.0) / 430.0);
            let outer_vig = 1.0 - (0.30 - 0.06 * bright_skin) * smoothstep(0.56, 1.04, r_vig);
            let shade = bot * top * outer_vig;
            let pop = 1.0 - smoothstep(0.45, 0.72, r_vig);

            for (ch_idx, val) in [cr, cg, cb].into_iter().enumerate() {
                let s = (val * shade / 255.0).clamp(0.0, 1.0);
                let s_curve = (s - 0.028 * (2.0 * PI * (s - 0.5)).sin()).clamp(0.0, 1.0);
                let fin = s * (1.0 - pop) + s_curve * pop;
                out[off + ch_idx] = (fin * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    }
    RgbImage { w: BG_WIDTH, h: BG_HEIGHT, data: out }
}

/// Generate the Riot-calibrated square carousel tile (`size x size`) from an already-trimmed source.
pub(super) fn generate_tile(src: &RgbImage, focal: FocalPoint, size: u32) -> RgbImage {
    let (sw, sh) = (src.w as f32, src.h as f32);
    let aspect = sw / sh;
    let cx = focal.fx * sw;
    let mut cy = focal.fy * sh;

    let mut side = if focal.has_face && focal.face_w > 0.02 {
        let fw_px = focal.face_w * sw;
        let fh_px = focal.face_h * sh;
        let raw = (fw_px * 3.40).max(fh_px * 2.75);
        cy += 0.14 * fh_px;
        if aspect < 0.9 {
            raw.clamp(sw * 0.64, sw * 0.96)
        } else {
            raw.clamp(sh * 0.32, sh * 0.64)
        }
    } else if aspect < 0.9 {
        let s = sw * 0.84;
        cy += s * 0.04;
        s
    } else {
        let s = sw.min(sh) * 0.46;
        cy += s * 0.04;
        s
    };

    side = side.min(sw.min(sh));
    let x0 = (cx - side * 0.5).clamp(0.0, (sw - side).max(0.0));
    let y0 = (cy - side * 0.5).clamp(0.0, (sh - side).max(0.0));

    let sz = size as usize;
    let arr = crop_and_resize_lanczos3_f32(src, x0, y0, x0 + side, y0 + side, sz, sz);
    let upscale = size as f32 / side.max(1.0);
    let sharp = cas_sharpen(&arr, sz, sz, (0.30 + 0.20 * (upscale - 1.0).max(0.0)).clamp(0.30, 0.56));

    let half = size as f32 * 0.5;
    let mut out = vec![0u8; sz * sz * 3];
    for y in 0..sz {
        for x in 0..sz {
            let r = ((x as f32 - half) / half).hypot((y as f32 - half) / half);
            let vig = 1.0 - 0.10 * smoothstep(0.65, 1.35, r);
            let off = (y * sz + x) * 3;
            out[off] = (sharp[off] * vig + 0.5).clamp(0.0, 255.0) as u8;
            out[off + 1] = (sharp[off + 1] * vig + 0.5).clamp(0.0, 255.0) as u8;
            out[off + 2] = (sharp[off + 2] * vig + 0.5).clamp(0.0, 255.0) as u8;
        }
    }
    RgbImage { w: size, h: size, data: out }
}

/// Center-cover and sharpen a dedicated square/icon texture cleanly to `size x size`.
pub(super) fn format_icon_tile(src: &RgbImage, size: u32) -> RgbImage {
    let side = src.w.min(src.h) as f32;
    let x0 = (src.w as f32 - side) * 0.5;
    let y0 = (src.h as f32 - side) * 0.5;
    let sz = size as usize;
    let arr = crop_and_resize_lanczos3_f32(src, x0, y0, x0 + side, y0 + side, sz, sz);
    let sharp = cas_sharpen(&arr, sz, sz, 0.25);
    RgbImage { w: size, h: size, data: sharp.into_iter().map(|v| (v + 0.5).clamp(0.0, 255.0) as u8).collect() }
}
