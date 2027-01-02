//! Border/letterbox trimming and VFX-resilient hero focal point detection.

use super::compose::{gaussian_blur_1ch, resize_bilinear_rgb, smoothstep};
use super::yunet::detect_faces;
use super::{FocalPoint, RgbImage};

fn percentile(vals: &[f32], pct: f32) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut s = vals.to_vec();
    s.sort_by(f32::total_cmp);
    let pos = (pct / 100.0) * (s.len() - 1) as f32;
    let lo = pos.floor() as usize;
    let hi = (lo + 1).min(s.len() - 1);
    let t = pos - lo as f32;
    s[lo] * (1.0 - t) + s[hi] * t
}

fn norm01(buf: &[f32]) -> Vec<f32> {
    let lo = percentile(buf, 5.0);
    let hi = percentile(buf, 99.5);
    if hi - lo < 1e-6 {
        return vec![0.0; buf.len()];
    }
    let inv = 1.0 / (hi - lo);
    buf.iter().map(|&v| ((v - lo) * inv).clamp(0.0, 1.0)).collect()
}

/// Two-stage border cleanup:
/// 1) Strips flat pure-black letterbox bars (e.g., HD custom loadscreens with 15-20% black bottom bar).
/// 2) Trims soft dark loading-card vignette frames around 308x560 Riot loading cards.
pub(super) fn trim_dark_border(src: &RgbImage) -> RgbImage {
    let mut img = src.clone();
    let compute_lum = |im: &RgbImage| -> Vec<f32> {
        im.data
            .as_chunks::<3>()
            .0
            .iter()
            .map(|p| 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32)
            .collect()
    };

    let mut sw = img.w as usize;
    let mut sh = img.h as usize;
    if sw < 32 || sh < 32 {
        return img;
    }
    let mut lum = compute_lum(&img);

    // Bail out on intentionally pitch-black images
    let mut core_sum = 0.0f32;
    let mut core_n = 0usize;
    for y in (sh * 12 / 100)..(sh * 88 / 100) {
        for x in (sw * 12 / 100)..(sw * 88 / 100) {
            core_sum += lum[y * sw + x];
            core_n += 1;
        }
    }
    if core_n == 0 || (core_sum / core_n as f32) < 12.0 {
        return img;
    }

    // Stage 1: Solid flat-black letterbox bars
    let row_stats = |y: usize, lum: &[f32], sw: usize| -> (f32, f32) {
        let row = &lum[y * sw..(y + 1) * sw];
        let p95 = percentile(row, 95.0);
        let mean = row.iter().sum::<f32>() / sw as f32;
        let var = row.iter().map(|&v| (v - mean) * (v - mean)).sum::<f32>() / sw as f32;
        (p95, var.sqrt())
    };
    let col_stats = |x: usize, lum: &[f32], sw: usize, sh: usize| -> (f32, f32) {
        let mut col = Vec::with_capacity(sh);
        let mut sum = 0.0f32;
        for y in 0..sh {
            let v = lum[y * sw + x];
            col.push(v);
            sum += v;
        }
        let p95 = percentile(&col, 95.0);
        let mean = sum / sh as f32;
        let var = col.iter().map(|&v| (v - mean) * (v - mean)).sum::<f32>() / sh as f32;
        (p95, var.sqrt())
    };

    let flat_run = |n: usize, max_frac: f32, stat: &dyn Fn(usize) -> (f32, f32)| -> usize {
        let lim = ((n as f32 * max_frac) as usize).max(1);
        let mut run = 0;
        for i in 0..lim {
            let (p95, std) = stat(i);
            if p95 < 14.0 && std < 9.0 {
                run = i + 1;
            } else {
                break;
            }
        }
        run
    };

    let mut lb_top = flat_run(sh, 0.25, &|i| row_stats(i, &lum, sw));
    let mut lb_bot = flat_run(sh, 0.25, &|i| row_stats(sh - 1 - i, &lum, sw));
    let mut lb_left = flat_run(sw, 0.15, &|i| col_stats(i, &lum, sw, sh));
    let mut lb_right = flat_run(sw, 0.15, &|i| col_stats(sw - 1 - i, &lum, sw, sh));

    if lb_top + lb_bot + lb_left + lb_right >= 4 {
        lb_top = if lb_top >= 2 { (lb_top + 2).min((sh as f32 * 0.26) as usize) } else { 0 };
        lb_bot = if lb_bot >= 2 { (lb_bot + 2).min((sh as f32 * 0.26) as usize) } else { 0 };
        lb_left = if lb_left >= 2 { (lb_left + 2).min((sw as f32 * 0.16) as usize) } else { 0 };
        lb_right = if lb_right >= 2 { (lb_right + 2).min((sw as f32 * 0.16) as usize) } else { 0 };
        if sw > lb_left + lb_right + 32 && sh > lb_top + lb_bot + 32 {
            img = img.crop(lb_left as u32, lb_top as u32, (sw - lb_right) as u32, (sh - lb_bot) as u32);
            sw = img.w as usize;
            sh = img.h as usize;
            lum = compute_lum(&img);
        }
    }

    // Stage 2: Soft dark card vignette inset (standard Riot 308x560 loading frame)
    let y_lo = sh / 10;
    let y_hi = (sh * 9 / 10).max(y_lo + 1);
    let x_lo = sw / 10;
    let x_hi = (sw * 9 / 10).max(x_lo + 1);

    let col_lum: Vec<f32> =
        (0..sw).map(|x| (y_lo..y_hi).map(|y| lum[y * sw + x]).sum::<f32>() / (y_hi - y_lo) as f32).collect();
    let row_lum: Vec<f32> =
        (0..sh).map(|y| (x_lo..x_hi).map(|x| lum[y * sw + x]).sum::<f32>() / (x_hi - x_lo) as f32).collect();

    let find_inset = |profile: &[f32], max_frac: f32| -> usize {
        let limit = ((profile.len() as f32 * max_frac) as usize).max(1);
        let end = (limit * 3).min(profile.len());
        if end <= limit {
            return 0;
        }
        let ref_val = profile[limit..end].iter().sum::<f32>() / (end - limit) as f32;
        if ref_val < 20.0 || (profile[0] + profile[1.min(profile.len() - 1)]) * 0.5 > ref_val * 0.48 {
            return 0;
        }
        let thresh = ref_val * 0.68;
        let mut inset = 0;
        for (i, &v) in profile[..limit].iter().enumerate() {
            if v < thresh {
                inset = i + 1;
            } else {
                break;
            }
        }
        inset
    };

    let col_rev: Vec<f32> = col_lum.iter().rev().copied().collect();
    let row_rev: Vec<f32> = row_lum.iter().rev().copied().collect();
    let mut left = find_inset(&col_lum, 0.065);
    let mut right = find_inset(&col_rev, 0.065);
    let mut top = find_inset(&row_lum, 0.045);
    let mut bottom = find_inset(&row_rev, 0.055);
    if [left, right, top, bottom].iter().filter(|&&v| v >= 3).count() < 2 {
        return img;
    }
    left = if left >= 3 { (left + 2).min((sw as f32 * 0.07) as usize) } else { 0 };
    right = if right >= 3 { (right + 2).min((sw as f32 * 0.07) as usize) } else { 0 };
    top = if top >= 3 { (top + 2).min((sh as f32 * 0.05) as usize) } else { 0 };
    bottom = if bottom >= 3 { (bottom + 2).min((sh as f32 * 0.06) as usize) } else { 0 };
    if sw > left + right + 32 && sh > top + bottom + 32 {
        img.crop(left as u32, top as u32, (sw - right) as u32, (sh - bottom) as u32)
    } else {
        img
    }
}

/// Compute VFX- and logo-resilient head/face saliency map `(w, h, values)`.
fn compute_saliency(img: &RgbImage) -> (usize, usize, Vec<f32>) {
    let aspect = img.w as f32 / img.h as f32;
    let scale = 192.0 / img.w.max(img.h) as f32;
    let w = ((img.w as f32 * scale).round() as usize).max(24);
    let h = ((img.h as f32 * scale).round() as usize).max(24);
    let small = resize_bilinear_rgb(img, w as u32, h as u32);
    let n = w * h;

    let mut y_ch = vec![0.0f32; n];
    let mut lum = vec![0.0f32; n];
    let mut cb = vec![0.0f32; n];
    let mut cr = vec![0.0f32; n];
    let mut vfx_keep = vec![1.0f32; n];

    for i in 0..n {
        let r = small.data[i * 3] as f32;
        let g = small.data[i * 3 + 1] as f32;
        let b = small.data[i * 3 + 2] as f32;
        let y = 0.299 * r + 0.587 * g + 0.114 * b;
        y_ch[i] = y;
        lum[i] = y / 255.0;
        cb[i] = (128.0 - 0.168_736 * r - 0.331_264 * g + 0.5 * b) / 255.0;
        cr[i] = (128.0 + 0.5 * r - 0.418_688 * g - 0.081_312 * b) / 255.0;

        let cmax = r.max(g).max(b);
        let cmin = r.min(g).min(b);
        let sat = (cmax - cmin) / cmax.max(1.0);
        let neon = smoothstep(0.68, 0.94, sat) * smoothstep(145.0, 235.0, cmax) * smoothstep(-10.0, 40.0, b.max(g) - r);
        vfx_keep[i] = 1.0 - 0.55 * neon;
    }

    // Harris structure response
    let mut gxx = vec![0.0f32; n];
    let mut gyy = vec![0.0f32; n];
    let mut gxy = vec![0.0f32; n];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let gx = if x > 0 { lum[i] - lum[i - 1] } else { 0.0 };
            let gy = if y > 0 { lum[i] - lum[i - w] } else { 0.0 };
            gxx[i] = gx * gx;
            gyy[i] = gy * gy;
            gxy[i] = gx * gy;
        }
    }
    let ixx = gaussian_blur_1ch(&gxx, w, h, 2.0);
    let iyy = gaussian_blur_1ch(&gyy, w, h, 2.0);
    let ixy = gaussian_blur_1ch(&gxy, w, h, 2.0);
    let raw_corner: Vec<f32> = (0..n)
        .map(|i| {
            let tr = ixx[i] + iyy[i];
            (ixx[i] * iyy[i] - ixy[i] * ixy[i] - 0.04 * tr * tr).max(0.0).sqrt()
        })
        .collect();
    let corner_norm = norm01(&raw_corner);
    let corner_map: Vec<f32> = (0..n).map(|i| corner_norm[i] * vfx_keep[i]).collect();

    // Multi-scale luminance + chroma DoG contrast
    let lum_15 = gaussian_blur_1ch(&lum, w, h, 1.5);
    let lum_80 = gaussian_blur_1ch(&lum, w, h, 8.0);
    let cb_20 = gaussian_blur_1ch(&cb, w, h, 2.0);
    let cb_100 = gaussian_blur_1ch(&cb, w, h, 10.0);
    let cr_20 = gaussian_blur_1ch(&cr, w, h, 2.0);
    let cr_100 = gaussian_blur_1ch(&cr, w, h, 10.0);
    let raw_contrast: Vec<f32> = (0..n)
        .map(|i| (lum_15[i] - lum_80[i]).abs() + 1.2 * (cb_20[i] - cb_100[i]).hypot(cr_20[i] - cr_100[i]))
        .collect();
    let contrast_norm = norm01(&raw_contrast);
    let contrast_map: Vec<f32> = (0..n).map(|i| contrast_norm[i] * vfx_keep[i]).collect();

    // Skin / warm face cue
    let raw_skin: Vec<f32> = (0..n)
        .map(|i| {
            let scr = (-0.5 * ((cr[i] * 255.0 - 146.0) / 16.0).powi(2)).exp();
            let scb = (-0.5 * ((cb[i] * 255.0 - 114.0) / 15.5).powi(2)).exp();
            let sy = ((y_ch[i] - 38.0) / 52.0).clamp(0.0, 1.0) * ((252.0 - y_ch[i]) / 22.0).clamp(0.30, 1.0);
            scr * scb * sy
        })
        .collect();
    let skin_blur = gaussian_blur_1ch(&raw_skin, w, h, 3.0);
    let skin_weighted: Vec<f32> = (0..n).map(|i| skin_blur[i] * (0.25 + 0.75 * corner_map[i])).collect();
    let skin_map = norm01(&skin_weighted);

    // Local focal glow (visiors, masks, eyes)
    let lum_75 = gaussian_blur_1ch(&lum, w, h, 7.5);
    let raw_glow: Vec<f32> =
        (0..n).map(|i| (lum_15[i] - lum_75[i]).max(0.0) * (0.35 + 0.65 * corner_map[i]) * vfx_keep[i]).collect();
    let glow_map = norm01(&gaussian_blur_1ch(&raw_glow, w, h, 2.5));

    // Spatial head-zone prior + border / bottom-banner suppression
    let mut score = vec![0.0f32; n];
    for y in 0..h {
        let yn = (y as f32 + 0.5) / h as f32;
        for x in 0..w {
            let xn = (x as f32 + 0.5) / w as f32;
            let i = y * w + x;
            let (border, spatial) = if aspect < 0.9 {
                let b = smoothstep(0.03, 0.19, xn.min(1.0 - xn)) * smoothstep(0.02, 0.10, yn.min(1.0 - yn));
                let s = (-0.5 * ((xn - 0.50) / 0.22).powi(2)).exp() * (-0.5 * ((yn - 0.24) / 0.14).powi(2)).exp();
                (b, s)
            } else {
                let b =
                    smoothstep(0.03, 0.12, xn.min(1.0 - xn)) * smoothstep(0.02, 0.10, yn) * smoothstep(0.85, 0.60, yn);
                let s = (-0.5 * ((xn - 0.52) / 0.31).powi(2)).exp() * (-0.5 * ((yn - 0.29) / 0.20).powi(2)).exp();
                (b, s)
            };
            score[i] = (0.38 * corner_map[i] + 0.22 * contrast_map[i] + 0.28 * skin_map[i] + 0.12 * glow_map[i])
                * spatial
                * border;
        }
    }
    let sigma = if aspect < 0.9 { (w as f32 * 0.065).max(2.0) } else { (h as f32 * 0.07).max(3.0) };
    let score = gaussian_blur_1ch(&score, w, h, sigma);
    (w, h, score)
}

/// Detect the hero face (via embedded YuNet) or fall back to VFX-resilient saliency.
pub(super) fn detect_hero_focal(img: &RgbImage) -> FocalPoint {
    let aspect = img.w as f32 / img.h as f32;
    let (sw, sh, sal) = compute_saliency(img);
    let sal_max = sal.iter().copied().fold(0.0f32, f32::max) + 1e-6;

    let dets = detect_faces(img, 0.42, 640);
    let mut best_rank = -1.0f32;
    let mut best_face = None;

    for d in &dets {
        if aspect < 0.9 && d.bw > 0.58 && d.score < 0.72 {
            continue;
        }
        if aspect >= 0.9 && d.bw > 0.38 && d.score < 0.72 {
            continue;
        }
        if d.cy > 0.68 && d.score < 0.75 {
            continue;
        }
        if d.cy < 0.06 || d.cx < 0.07 || d.cx > 0.93 {
            continue;
        }
        let sx = ((d.cx * sw as f32) as usize).min(sw - 1);
        let sy = ((d.cy * sh as f32) as usize).min(sh - 1);
        let sal_val = sal[sy * sw + sx] / sal_max;
        let pos_prior = if aspect < 0.9 {
            (-0.5 * ((d.cx - 0.50) / 0.26).powi(2)).exp() * (-0.5 * ((d.cy - 0.24) / 0.18).powi(2)).exp()
        } else {
            (-0.5 * ((d.cx - 0.52) / 0.34).powi(2)).exp() * (-0.5 * ((d.cy - 0.28) / 0.23).powi(2)).exp()
        };
        let size_bonus = (0.75 + 4.0 * (d.bw * d.bh).sqrt()).min(1.35);
        let rank = d.score.powf(1.3) * (0.45 + 0.55 * pos_prior) * (0.55 + 0.45 * sal_val) * size_bonus;
        if rank > best_rank {
            best_rank = rank;
            best_face = Some(d);
        }
    }

    if let Some(f) = best_face.filter(|_| best_rank > 0.26) {
        let eye_x = 0.5 * (f.lm[0].0 + f.lm[1].0);
        let eye_y = 0.5 * (f.lm[0].1 + f.lm[1].1);
        return FocalPoint {
            fx: (0.55 * f.cx + 0.45 * eye_x).clamp(0.05, 0.95),
            fy: (0.60 * f.cy + 0.40 * eye_y).clamp(0.05, 0.90),
            face_w: f.bw,
            face_h: f.bh,
            has_face: true,
            conf: f.score,
        };
    }

    let (best_idx, _) = sal.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap_or((0, &0.0));
    let ix = best_idx % sw;
    let iy = best_idx / sw;
    FocalPoint {
        fx: (ix as f32 + 0.5) / sw as f32,
        fy: (iy as f32 + 0.5) / sh as f32,
        face_w: 0.0,
        face_h: 0.0,
        has_face: false,
        conf: 0.0,
    }
}
