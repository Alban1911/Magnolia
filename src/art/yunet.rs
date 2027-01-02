//! Embedded pure-Rust YuNet face detector (104 KB f16 weights, 4 op kinds, zero runtime deps).

use super::RgbImage;
use std::sync::OnceLock;

const WEIGHTS: &[u8] = include_bytes!("../../assets/yunet.bin");

#[derive(Debug, Clone)]
pub(super) struct FaceDet {
    pub score: f32,
    pub cx: f32,
    pub cy: f32,
    pub bw: f32,
    pub bh: f32,
    /// 5 facial landmarks (right eye, left eye, nose, right mouth, left mouth) in normalized `[0, 1]`.
    pub lm: [(f32, f32); 5],
}

enum Op {
    Conv {
        in_slot: usize,
        out_slot: usize,
        out_c: usize,
        in_c_per_g: usize,
        k: usize,
        stride: usize,
        pad: usize,
        groups: usize,
        weight: Vec<f32>,
        bias: Vec<f32>,
    },
    Relu {
        in_slot: usize,
        out_slot: usize,
    },
    MaxPool2x2 {
        in_slot: usize,
        out_slot: usize,
    },
    UpsampleAdd {
        base_slot: usize,
        up_slot: usize,
        out_slot: usize,
    },
}

struct Tensor {
    c: usize,
    h: usize,
    w: usize,
    data: Vec<f32>,
}

struct Model {
    num_slots: usize,
    /// `[cls_8, cls_16, cls_32, obj_8, obj_16, obj_32, bbox_8, bbox_16, bbox_32, kps_8, kps_16, kps_32]`
    out_slots: [usize; 12],
    ops: Vec<Op>,
}

/// Convert IEEE 754 binary16 bits to `f32`.
fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let frac = (bits & 0x03FF) as u32;
    let f_bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            // Subnormal f16 -> normalized f32
            let mut f = frac;
            let mut e = 127 - 14;
            while (f & 0x0400) == 0 {
                f <<= 1;
                e -= 1;
            }
            f &= 0x03FF;
            sign | (e << 23) | (f << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (frac << 13)
    } else {
        sign | ((exp + (127 - 15)) << 23) | (frac << 13)
    };
    f32::from_bits(f_bits)
}

fn load_model() -> Model {
    let mut i = 0usize;
    let take = |i: &mut usize, n: usize| -> &[u8] {
        let s = &WEIGHTS[*i..*i + n];
        *i += n;
        s
    };
    let read_u8 = |i: &mut usize| -> u8 { take(i, 1)[0] };
    let read_u16 = |i: &mut usize| -> u16 { u16::from_le_bytes(take(i, 2).try_into().unwrap()) };
    let read_f16_vec = |i: &mut usize, count: usize| -> Vec<f32> {
        let raw = take(i, count * 2);
        raw.as_chunks().0.iter().map(|&b| f16_to_f32(u16::from_le_bytes(b))).collect()
    };

    assert_eq!(take(&mut i, 4), b"YNET", "invalid yunet.bin magic");
    assert_eq!(read_u16(&mut i), 1, "unsupported yunet.bin version");
    let num_slots = read_u16(&mut i) as usize;
    let num_ops = read_u16(&mut i) as usize;
    let mut out_slots = [0usize; 12];
    for slot in &mut out_slots {
        *slot = read_u16(&mut i) as usize;
    }

    let mut ops = Vec::with_capacity(num_ops);
    for _ in 0..num_ops {
        match read_u8(&mut i) {
            0 => {
                let in_slot = read_u16(&mut i) as usize;
                let out_slot = read_u16(&mut i) as usize;
                let out_c = read_u16(&mut i) as usize;
                let in_c_per_g = read_u16(&mut i) as usize;
                let k = read_u8(&mut i) as usize;
                let stride = read_u8(&mut i) as usize;
                let pad = read_u8(&mut i) as usize;
                let groups = read_u16(&mut i) as usize;
                let weight = read_f16_vec(&mut i, out_c * in_c_per_g * k * k);
                let bias = read_f16_vec(&mut i, out_c);
                ops.push(Op::Conv { in_slot, out_slot, out_c, in_c_per_g, k, stride, pad, groups, weight, bias });
            }
            1 => {
                let in_slot = read_u16(&mut i) as usize;
                let out_slot = read_u16(&mut i) as usize;
                ops.push(Op::Relu { in_slot, out_slot });
            }
            2 => {
                let in_slot = read_u16(&mut i) as usize;
                let out_slot = read_u16(&mut i) as usize;
                ops.push(Op::MaxPool2x2 { in_slot, out_slot });
            }
            3 => {
                let base_slot = read_u16(&mut i) as usize;
                let up_slot = read_u16(&mut i) as usize;
                let out_slot = read_u16(&mut i) as usize;
                ops.push(Op::UpsampleAdd { base_slot, up_slot, out_slot });
            }
            other => panic!("unknown yunet op {other}"),
        }
    }
    Model { num_slots, out_slots, ops }
}

fn model() -> &'static Model {
    static MODEL: OnceLock<Model> = OnceLock::new();
    MODEL.get_or_init(load_model)
}

#[inline]
fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

#[allow(clippy::too_many_arguments)]
fn conv2d(
    inp: &Tensor,
    out_c: usize,
    in_c_per_g: usize,
    k: usize,
    stride: usize,
    pad: usize,
    groups: usize,
    weight: &[f32],
    bias: &[f32],
) -> Tensor {
    let ih = inp.h;
    let iw = inp.w;
    let oh = (ih + 2 * pad - k) / stride + 1;
    let ow = (iw + 2 * pad - k) / stride + 1;
    let out_hw = oh * ow;
    let in_hw = ih * iw;
    let mut out = vec![0.0f32; out_c * out_hw];

    // Fast path 1: 1x1 pointwise conv (stride=1, pad=0, groups=1)
    if k == 1 && stride == 1 && pad == 0 && groups == 1 {
        let in_c = inp.c;
        for oc in 0..out_c {
            let b = bias[oc];
            let dst = &mut out[oc * out_hw..(oc + 1) * out_hw];
            dst.fill(b);
            let w_row = &weight[oc * in_c..(oc + 1) * in_c];
            for ic in 0..in_c {
                let w = w_row[ic];
                let src = &inp.data[ic * in_hw..(ic + 1) * in_hw];
                for p in 0..out_hw {
                    dst[p] += w * src[p];
                }
            }
        }
        return Tensor { c: out_c, h: oh, w: ow, data: out };
    }

    // Fast path 2: 3x3 depthwise conv (stride=1, pad=1, groups==out_c, in_c_per_g==1)
    if k == 3 && stride == 1 && pad == 1 && groups == out_c && in_c_per_g == 1 {
        for c in 0..out_c {
            let b = bias[c];
            let w = &weight[c * 9..(c + 1) * 9];
            let src = &inp.data[c * in_hw..(c + 1) * in_hw];
            let dst = &mut out[c * out_hw..(c + 1) * out_hw];
            for y in 0..oh {
                let y0 = y as isize - 1;
                for x in 0..ow {
                    let x0 = x as isize - 1;
                    let mut sum = b;
                    for ky in 0..3isize {
                        let sy = y0 + ky;
                        if sy < 0 || sy >= ih as isize {
                            continue;
                        }
                        let row = sy as usize * iw;
                        let wk = ky as usize * 3;
                        for kx in 0..3isize {
                            let sx = x0 + kx;
                            if sx >= 0 && sx < iw as isize {
                                sum += src[row + sx as usize] * w[wk + kx as usize];
                            }
                        }
                    }
                    dst[y * ow + x] = sum;
                }
            }
        }
        return Tensor { c: out_c, h: oh, w: ow, data: out };
    }

    // General path (3x3 standard conv, stride 1 or 2, pad 1, groups=1)
    let out_c_per_g = out_c / groups;
    for g in 0..groups {
        for oc_local in 0..out_c_per_g {
            let oc = g * out_c_per_g + oc_local;
            let b = bias[oc];
            let dst = &mut out[oc * out_hw..(oc + 1) * out_hw];
            dst.fill(b);
            let w_oc = &weight[oc * in_c_per_g * k * k..(oc + 1) * in_c_per_g * k * k];
            for ic_local in 0..in_c_per_g {
                let ic = g * in_c_per_g + ic_local;
                let src = &inp.data[ic * in_hw..(ic + 1) * in_hw];
                let w_k = &w_oc[ic_local * k * k..(ic_local + 1) * k * k];
                for oy in 0..oh {
                    let base_y = (oy * stride) as isize - pad as isize;
                    for ky in 0..k {
                        let sy = base_y + ky as isize;
                        if sy < 0 || sy >= ih as isize {
                            continue;
                        }
                        let srow = &src[sy as usize * iw..(sy as usize + 1) * iw];
                        let drow = &mut dst[oy * ow..(oy + 1) * ow];
                        for kx in 0..k {
                            let wv = w_k[ky * k + kx];
                            let off_x = kx as isize - pad as isize;
                            for (ox, d) in drow.iter_mut().enumerate() {
                                let sx = (ox * stride) as isize + off_x;
                                if sx >= 0 && sx < iw as isize {
                                    *d += srow[sx as usize] * wv;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Tensor { c: out_c, h: oh, w: ow, data: out }
}

fn relu(inp: &Tensor) -> Tensor {
    let data = inp.data.iter().map(|&v| v.max(0.0)).collect();
    Tensor { c: inp.c, h: inp.h, w: inp.w, data }
}

fn maxpool2x2(inp: &Tensor) -> Tensor {
    let oh = inp.h / 2;
    let ow = inp.w / 2;
    let in_hw = inp.h * inp.w;
    let out_hw = oh * ow;
    let mut out = vec![0.0f32; inp.c * out_hw];
    for c in 0..inp.c {
        let src = &inp.data[c * in_hw..(c + 1) * in_hw];
        let dst = &mut out[c * out_hw..(c + 1) * out_hw];
        for oy in 0..oh {
            let r0 = (oy * 2) * inp.w;
            let r1 = r0 + inp.w;
            for ox in 0..ow {
                let x = ox * 2;
                let a = src[r0 + x].max(src[r0 + x + 1]);
                let b = src[r1 + x].max(src[r1 + x + 1]);
                dst[oy * ow + ox] = a.max(b);
            }
        }
    }
    Tensor { c: inp.c, h: oh, w: ow, data: out }
}

fn upsample_add(base: &Tensor, up: &Tensor) -> Tensor {
    let (c, h, w) = (base.c, base.h, base.w);
    let b_hw = h * w;
    let u_hw = up.h * up.w;
    let mut out = vec![0.0f32; c * b_hw];
    for ch in 0..c {
        let b_src = &base.data[ch * b_hw..(ch + 1) * b_hw];
        let u_src = &up.data[ch * u_hw..(ch + 1) * u_hw];
        let dst = &mut out[ch * b_hw..(ch + 1) * b_hw];
        for y in 0..h {
            let sy = (y * up.h) / h;
            for x in 0..w {
                let sx = (x * up.w) / w;
                dst[y * w + x] = b_src[y * w + x] + u_src[sy * up.w + sx];
            }
        }
    }
    Tensor { c, h, w, data: out }
}

/// Bilinear resize into a `[3, nh, nw]` BGR `f32` tensor (matching YuNet's training input).
fn prepare_bgr_tensor(img: &RgbImage, nw: usize, nh: usize, flipped: bool) -> Tensor {
    let sw = img.w as usize;
    let sh = img.h as usize;
    let hw = nh * nw;
    let mut data = vec![0.0f32; 3 * hw];
    let sx_scale = sw as f32 / nw as f32;
    let sy_scale = sh as f32 / nh as f32;

    for dy in 0..nh {
        let fy = (dy as f32 + 0.5) * sy_scale - 0.5;
        let y0 = fy.floor().clamp(0.0, (sh - 1) as f32) as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = (fy - y0 as f32).clamp(0.0, 1.0);
        let iy = 1.0 - wy;
        for dx in 0..nw {
            let dst_x = if flipped { nw - 1 - dx } else { dx };
            let fx = (dx as f32 + 0.5) * sx_scale - 0.5;
            let x0 = fx.floor().clamp(0.0, (sw - 1) as f32) as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = (fx - x0 as f32).clamp(0.0, 1.0);
            let ix = 1.0 - wx;

            let p00 = (y0 * sw + x0) * 3;
            let p01 = (y0 * sw + x1) * 3;
            let p10 = (y1 * sw + x0) * 3;
            let p11 = (y1 * sw + x1) * 3;
            let d_idx = dy * nw + dst_x;
            for c_rgb in 0..3 {
                let v = iy * (ix * img.data[p00 + c_rgb] as f32 + wx * img.data[p01 + c_rgb] as f32)
                    + wy * (ix * img.data[p10 + c_rgb] as f32 + wx * img.data[p11 + c_rgb] as f32);
                // RGB -> BGR
                let c_bgr = 2 - c_rgb;
                data[c_bgr * hw + d_idx] = v;
            }
        }
    }
    Tensor { c: 3, h: nh, w: nw, data }
}

fn detect_single(img: &RgbImage, score_thresh: f32, max_side: u32, flipped: bool) -> Vec<FaceDet> {
    let m = model();
    let (sw, sh) = (img.w as f32, img.h as f32);
    let max_dim = sw.max(sh);
    let mut scale = (max_side as f32 / max_dim).min(1.0);
    if max_dim < 352.0 {
        scale = 352.0 / max_dim;
    }
    let nw = (((sw * scale / 32.0).round() as usize) * 32).max(32);
    let nh = (((sh * scale / 32.0).round() as usize) * 32).max(32);

    let mut slots: Vec<Option<Tensor>> = (0..m.num_slots).map(|_| None).collect();
    slots[0] = Some(prepare_bgr_tensor(img, nw, nh, flipped));

    for op in &m.ops {
        match op {
            Op::Conv { in_slot, out_slot, out_c, in_c_per_g, k, stride, pad, groups, weight, bias } => {
                let res = conv2d(
                    slots[*in_slot].as_ref().unwrap(),
                    *out_c,
                    *in_c_per_g,
                    *k,
                    *stride,
                    *pad,
                    *groups,
                    weight,
                    bias,
                );
                slots[*out_slot] = Some(res);
            }
            Op::Relu { in_slot, out_slot } => {
                let res = relu(slots[*in_slot].as_ref().unwrap());
                slots[*out_slot] = Some(res);
            }
            Op::MaxPool2x2 { in_slot, out_slot } => {
                let res = maxpool2x2(slots[*in_slot].as_ref().unwrap());
                slots[*out_slot] = Some(res);
            }
            Op::UpsampleAdd { base_slot, up_slot, out_slot } => {
                let res = upsample_add(slots[*base_slot].as_ref().unwrap(), slots[*up_slot].as_ref().unwrap());
                slots[*out_slot] = Some(res);
            }
        }
    }

    let mut dets = Vec::new();
    let strides = [8usize, 16, 32];
    for (si, &stride) in strides.iter().enumerate() {
        let cls = slots[m.out_slots[si]].as_ref().unwrap();
        let obj = slots[m.out_slots[3 + si]].as_ref().unwrap();
        let bbox = slots[m.out_slots[6 + si]].as_ref().unwrap();
        let kps = slots[m.out_slots[9 + si]].as_ref().unwrap();

        let rows = cls.h;
        let cols = cls.w;
        let hw = rows * cols;
        let sf = stride as f32;
        let nwf = nw as f32;
        let nhf = nh as f32;

        for r in 0..rows {
            for c in 0..cols {
                let p = r * cols + c;
                let s_cls = sigmoid(cls.data[p]).clamp(0.0, 1.0);
                let s_obj = sigmoid(obj.data[p]).clamp(0.0, 1.0);
                let score = (s_cls * s_obj).sqrt();
                if score < score_thresh {
                    continue;
                }
                let bx = bbox.data[p];
                let by = bbox.data[hw + p];
                let bw_raw = bbox.data[2 * hw + p];
                let bh_raw = bbox.data[3 * hw + p];

                let mut cx = (c as f32 + bx) * sf / nwf;
                let cy = (r as f32 + by) * sf / nhf;
                let bw = bw_raw.exp() * sf / nwf;
                let bh = bh_raw.exp() * sf / nhf;
                if !(0.025..=0.75).contains(&bw) || !(0.03..=0.75).contains(&bh) {
                    continue;
                }
                let mut lm = [(0.0f32, 0.0f32); 5];
                for k in 0..5 {
                    let lx = (c as f32 + kps.data[(2 * k) * hw + p]) * sf / nwf;
                    let ly = (r as f32 + kps.data[(2 * k + 1) * hw + p]) * sf / nhf;
                    lm[k] = (lx, ly);
                }
                if flipped {
                    cx = 1.0 - cx;
                    for pt in &mut lm {
                        pt.0 = 1.0 - pt.0;
                    }
                    lm = [lm[1], lm[0], lm[2], lm[4], lm[3]];
                }
                dets.push(FaceDet { score, cx, cy, bw, bh, lm });
            }
        }
    }
    dets
}

/// Detect faces using normal + horizontally-flipped passes with IoU NMS.
pub(super) fn detect_faces(img: &RgbImage, score_thresh: f32, max_side: u32) -> Vec<FaceDet> {
    let mut dets = detect_single(img, score_thresh, max_side, false);
    dets.extend(detect_single(img, score_thresh.max(0.48), max_side, true));
    dets.sort_by(|a, b| b.score.total_cmp(&a.score));

    let mut kept: Vec<FaceDet> = Vec::new();
    for d in dets {
        let (x1, y1, x2, y2) = (d.cx - d.bw * 0.5, d.cy - d.bh * 0.5, d.cx + d.bw * 0.5, d.cy + d.bh * 0.5);
        let overlaps = kept.iter().any(|k| {
            let iw = (x2.min(k.cx + k.bw * 0.5) - x1.max(k.cx - k.bw * 0.5)).max(0.0);
            let ih = (y2.min(k.cy + k.bh * 0.5) - y1.max(k.cy - k.bh * 0.5)).max(0.0);
            let inter = iw * ih;
            inter / (d.bw * d.bh + k.bw * k.bh + 1e-6) > 0.28
        });
        if !overlaps {
            kept.push(d);
        }
    }
    kept
}
