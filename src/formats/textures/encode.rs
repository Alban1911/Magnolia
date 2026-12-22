//! Block encoders. Pixels are BGRA, 16 per block.
//!
//! There are two colour encoders: [`encode_colour_fast`] (the bounding box of the colours) for the
//! fallback that resizes a texture to its slot, [`encode_colour`] (a fitted line) for textures that
//! are reduced or compressed. Their bytes differ: one cannot stand in for the other.

use super::decode::{dxt1_colours, dxt5_alphas};

fn to_565(r: u8, g: u8, b: u8) -> u16 {
    let r5 = ((r as u16) * 31 + 127) / 255;
    let g6 = ((g as u16) * 63 + 127) / 255;
    let b5 = ((b as u16) * 31 + 127) / 255;
    (r5 << 11) | (g6 << 5) | b5
}

/// Colour block from the corners of the box around the block's colours, always in the four-colour mode
/// (or flat, `c0 == c1`).
pub(super) fn encode_colour_fast(block: &[[u8; 4]; 16]) -> [u8; 8] {
    let (mut min_r, mut min_g, mut min_b) = (255u8, 255u8, 255u8);
    let (mut max_r, mut max_g, mut max_b) = (0u8, 0u8, 0u8);
    for px in block {
        min_b = min_b.min(px[0]);
        min_g = min_g.min(px[1]);
        min_r = min_r.min(px[2]);
        max_b = max_b.max(px[0]);
        max_g = max_g.max(px[1]);
        max_r = max_r.max(px[2]);
    }
    // Corners moved in by 1/16 of the box: a lower error for most blocks.
    let inset_r = (max_r - min_r) >> 4;
    let inset_g = (max_g - min_g) >> 4;
    let inset_b = (max_b - min_b) >> 4;
    min_r = min_r.saturating_add(inset_r);
    min_g = min_g.saturating_add(inset_g);
    min_b = min_b.saturating_add(inset_b);
    max_r = max_r.saturating_sub(inset_r);
    max_g = max_g.saturating_sub(inset_g);
    max_b = max_b.saturating_sub(inset_b);

    let mut c0 = to_565(max_r, max_g, max_b);
    let mut c1 = to_565(min_r, min_g, min_b);
    if c0 < c1 {
        std::mem::swap(&mut c0, &mut c1);
    }

    let mut out = [0u8; 8];
    out[0..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    if c0 == c1 {
        // All indices 0.
        return out;
    }

    let colours = dxt1_colours(c0, c1);
    let mut bits = 0u32;
    for (i, px) in block.iter().enumerate() {
        let (r, g, b) = (px[2] as i32, px[1] as i32, px[0] as i32);
        let mut best_i = 0u32;
        let mut best_d = i32::MAX;
        for (pi, c) in colours.iter().flatten().enumerate() {
            let dr = r - c[0] as i32;
            let dg = g - c[1] as i32;
            let db = b - c[2] as i32;
            let d = dr * dr + dg * dg + db * db;
            if d < best_d {
                best_d = d;
                best_i = pi as u32;
            }
        }
        bits |= best_i << (2 * i);
    }
    out[4..8].copy_from_slice(&bits.to_le_bytes());
    out
}

/// Alpha half of a DXT5 block.
pub(super) fn encode_dxt5_alpha(block: &[[u8; 4]; 16]) -> [u8; 8] {
    let (mut min_a, mut max_a) = (255u8, 0u8);
    let (mut min_mid, mut max_mid) = (255u8, 0u8);
    let mut has_extreme = false;
    for px in block {
        let a = px[3];
        min_a = min_a.min(a);
        max_a = max_a.max(a);
        if a == 0 || a == 255 {
            has_extreme = true;
        } else {
            min_mid = min_mid.min(a);
            max_mid = max_mid.max(a);
        }
    }
    let mut out = [0u8; 8];
    if min_a == max_a {
        out[0] = max_a;
        out[1] = min_a;
        return out;
    }

    // Six steps with an exact 0 and 255 when there are alphas at and between the extremes, otherwise
    // eight steps. The order of the end points chooses the mode.
    let (a0, a1) = if has_extreme && min_mid <= max_mid { (min_mid, max_mid) } else { (max_a, min_a) };
    let alphas = dxt5_alphas(a0, a1);

    out[0] = a0;
    out[1] = a1;
    let mut abits = 0u64;
    for (i, px) in block.iter().enumerate() {
        let a = px[3] as i32;
        let mut best_i = 0u64;
        let mut best_d = i32::MAX;
        for (pi, &c) in alphas.iter().enumerate() {
            let d = (a - c as i32).abs();
            if d < best_d {
                best_d = d;
                best_i = pi as u64;
            }
        }
        abits |= best_i << (3 * i);
    }
    out[2..].copy_from_slice(&abits.to_le_bytes()[..6]);
    out
}

/// Colour block along the line the colours spread on. With `punch`, a block holding transparent pixels (alpha
/// below half) uses the three-colour mode whose 4th entry is transparent black, as only DXT1 has it.
pub(super) fn encode_colour(blk: &[[u8; 4]; 16], punch: bool) -> [u8; 8] {
    let hidden: [bool; 16] = std::array::from_fn(|i| punch && blk[i][3] < 128);
    let shown: Vec<[f32; 3]> =
        blk.iter().zip(&hidden).filter(|(_, h)| !**h).map(|(p, _)| [p[2] as f32, p[1] as f32, p[0] as f32]).collect();
    if shown.is_empty() {
        return [0, 0, 0, 0, 255, 255, 255, 255];
    }
    let three = shown.len() < 16;
    let n = shown.len() as f32;
    let mean: [f32; 3] = std::array::from_fn(|c| shown.iter().map(|p| p[c]).sum::<f32>() / n);
    // Axis the colours spread along: a few power iterations on their covariance.
    let mut cov = [[0f32; 3]; 3];
    for p in &shown {
        for a in 0..3 {
            for b in 0..3 {
                cov[a][b] += (p[a] - mean[a]) * (p[b] - mean[b]);
            }
        }
    }
    let widest = (0..3).max_by(|&a, &b| cov[a][a].total_cmp(&cov[b][b])).unwrap_or(0);
    let mut axis = cov[widest];
    for _ in 0..4 {
        let next: [f32; 3] = std::array::from_fn(|a| (0..3).map(|b| cov[a][b] * axis[b]).sum());
        let len = next.iter().map(|v| v * v).sum::<f32>().sqrt();
        if len < 1e-6 {
            break;
        }
        axis = next.map(|v| v / len);
    }
    let len = axis.iter().map(|v| v * v).sum::<f32>().sqrt();
    if len < 1e-6 {
        return pick(&[mean, mean], blk, &hidden, three).0;
    }
    let axis = axis.map(|v| v / len);
    let along = shown.iter().map(|p| (0..3).map(|c| (p[c] - mean[c]) * axis[c]).sum::<f32>());
    let (lo, hi) = along.fold((f32::MAX, f32::MIN), |(l, h), t| (l.min(t), h.max(t)));
    let ends: [[f32; 3]; 2] = [hi, lo].map(|t| std::array::from_fn(|c| mean[c] + axis[c] * t));
    let (first, error) = pick(&ends, blk, &hidden, three);
    // The end points that suit the chosen indices best (least squares), kept when they are better.
    match refit(&first, blk, &hidden) {
        Some(better) if error > 0 => {
            let (second, e) = pick(&better, blk, &hidden, three);
            if e < error {
                second
            } else {
                first
            }
        }
        _ => first,
    }
}

/// Nearest 5:6:5 value of an RGB colour.
fn quantise(c: &[f32; 3]) -> u16 {
    let q = |v: f32, max: f32| (v.clamp(0.0, 255.0) * max / 255.0).round() as u16;
    q(c[0], 31.0) << 11 | q(c[1], 63.0) << 5 | q(c[2], 31.0)
}

/// The block with these end points, and its squared error. `three` asks for the three-colour mode.
fn pick(ends: &[[f32; 3]; 2], blk: &[[u8; 4]; 16], hidden: &[bool; 16], three: bool) -> ([u8; 8], i64) {
    let (mut c0, mut c1) = (quantise(&ends[0]), quantise(&ends[1]));
    // The order of the end points chooses the mode.
    if (c0 < c1) != three {
        std::mem::swap(&mut c0, &mut c1);
    }
    let colours = dxt1_colours(c0, c1);
    let (mut bits, mut error) = (0u32, 0i64);
    for (i, p) in blk.iter().enumerate() {
        let (k, d) = if hidden[i] {
            (3, 0)
        } else {
            let off = |c: &[u8; 3]| (0..3).map(|i| (p[2 - i] as i32 - c[i] as i32).pow(2)).sum::<i32>();
            colours
                .iter()
                .enumerate()
                .filter_map(|(k, c)| Some((k, off(c.as_ref()?))))
                .min_by_key(|(k, d)| (*d, *k))
                .unwrap_or((0, 0))
        };
        bits |= (k as u32) << (2 * i);
        error += d as i64;
    }
    let mut out = [0u8; 8];
    out[..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    out[4..].copy_from_slice(&bits.to_le_bytes());
    (out, error)
}

/// The end points that fit the block best (least squares) with the indices `b` holds.
fn refit(b: &[u8; 8], blk: &[[u8; 4]; 16], hidden: &[bool; 16]) -> Option<[[f32; 3]; 2]> {
    let four = u16::from_le_bytes([b[0], b[1]]) > u16::from_le_bytes([b[2], b[3]]);
    let share = if four { [1.0, 0.0, 2.0 / 3.0, 1.0 / 3.0] } else { [1.0, 0.0, 0.5, 0.0f32] };
    let bits = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    let (mut aa, mut ab, mut bb, mut ax, mut bx) = (0f32, 0f32, 0f32, [0f32; 3], [0f32; 3]);
    for (i, p) in blk.iter().enumerate().filter(|(i, _)| !hidden[*i]) {
        let s = share[(bits >> (2 * i) & 3) as usize];
        let t = 1.0 - s;
        aa += s * s;
        ab += s * t;
        bb += t * t;
        for c in 0..3 {
            ax[c] += s * p[2 - c] as f32;
            bx[c] += t * p[2 - c] as f32;
        }
    }
    let det = aa * bb - ab * ab;
    (det.abs() > 1e-4).then(|| {
        [
            std::array::from_fn(|c| (ax[c] * bb - bx[c] * ab) / det),
            std::array::from_fn(|c| (bx[c] * aa - ax[c] * ab) / det),
        ]
    })
}
