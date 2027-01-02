//! Closed-form O(1) suffix & interior-block solver for XXH3_64 (unseeded, length > 240 bytes,
//! plus closed-form 129..=240 byte suffix solver for 97/112 lengths).
//! Direct Rust port of Rose WadAlign's `xxh3_align.py` with native wrapping u64 arithmetic.

use anyhow::{bail, Result};
use std::cell::RefCell;
use std::io::{Cursor, Read};
use xxhash_rust::xxh3::xxh3_64;

const PRIME32_1: u64 = 0x9E37_79B1;
const PRIME32_2: u64 = 0x85EB_CA77;
const PRIME32_3: u64 = 0xC2B2_AE3D;
const PRIME64_1: u64 = 0x9E37_79B1_85EB_CA87;
const PRIME64_2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const PRIME64_3: u64 = 0x1656_67B1_9E37_79F9;
const PRIME64_4: u64 = 0x85EB_CA77_C2B2_AE63;
const PRIME64_5: u64 = 0x27D4_EB2F_1656_67C5;

const AVALANCHE_PRIME: u64 = 0x1656_6791_9E37_79F9;
/// Modular inverse of AVALANCHE_PRIME mod 2^64
const INV_AVALANCHE_PRIME: u64 = mod_inv_u64(AVALANCHE_PRIME);
/// Modular inverse of PRIME32_1 mod 2^64
const INV_PRIME32_1: u64 = mod_inv_u64(PRIME32_1);

const SKIP_MAGIC: u32 = 0x184D_2A50;

const XXH3_K_SECRET: [u8; 192] = [
    0xB8, 0xFE, 0x6C, 0x39, 0x23, 0xA4, 0x4B, 0xBE, 0x7C, 0x01, 0x81, 0x2C, 0xF7, 0x21, 0xAD, 0x1C, 0xDE, 0xD4, 0x6D,
    0xE9, 0x83, 0x90, 0x97, 0xDB, 0x72, 0x40, 0xA4, 0xA4, 0xB7, 0xB3, 0x67, 0x1F, 0xCB, 0x79, 0xE6, 0x4E, 0xCC, 0xC0,
    0xE5, 0x78, 0x82, 0x5A, 0xD0, 0x7D, 0xCC, 0xFF, 0x72, 0x21, 0xB8, 0x08, 0x46, 0x74, 0xF7, 0x43, 0x24, 0x8E, 0xE0,
    0x35, 0x90, 0xE6, 0x81, 0x3A, 0x26, 0x4C, 0x3C, 0x28, 0x52, 0xBB, 0x91, 0xC3, 0x00, 0xCB, 0x88, 0xD0, 0x65, 0x8B,
    0x1B, 0x53, 0x2E, 0xA3, 0x71, 0x64, 0x48, 0x97, 0xA2, 0x0D, 0xF9, 0x4E, 0x38, 0x19, 0xEF, 0x46, 0xA9, 0xDE, 0xAC,
    0xD8, 0xA8, 0xFA, 0x76, 0x3F, 0xE3, 0x9C, 0x34, 0x3F, 0xF9, 0xDC, 0xBB, 0xC7, 0xC7, 0x0B, 0x4F, 0x1D, 0x8A, 0x51,
    0xE0, 0x4B, 0xCD, 0xB4, 0x59, 0x31, 0xC8, 0x9F, 0x7E, 0xC9, 0xD9, 0x78, 0x73, 0x64, 0xEA, 0xC5, 0xAC, 0x83, 0x34,
    0xD3, 0xEB, 0xC3, 0xC5, 0x81, 0xA0, 0xFF, 0xFA, 0x13, 0x63, 0xEB, 0x17, 0x0D, 0xDD, 0x51, 0xB7, 0xF0, 0xDA, 0x49,
    0xD3, 0x16, 0x55, 0x26, 0x29, 0xD4, 0x68, 0x9E, 0x2B, 0x16, 0xBE, 0x58, 0x7D, 0x47, 0xA1, 0xFC, 0x8F, 0xF8, 0xB8,
    0xD1, 0x7A, 0xD0, 0x31, 0xCE, 0x45, 0xCB, 0x3A, 0x8F, 0x95, 0x16, 0x04, 0x28, 0xAF, 0xD7, 0xFB, 0xCA, 0xBB, 0x4B,
    0x40, 0x7E,
];

/// Const Newton-Raphson inverse mod 2^64 for odd integers.
const fn mod_inv_u64(a: u64) -> u64 {
    let mut x = a;
    let mut i = 0;
    while i < 6 {
        x = x.wrapping_mul(2u64.wrapping_sub(a.wrapping_mul(x)));
        i += 1;
    }
    x
}

#[inline(always)]
fn read_u64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

#[inline(always)]
fn write_u64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

#[inline(always)]
fn acc_init() -> [u64; 8] {
    [PRIME32_3, PRIME64_1, PRIME64_2, PRIME64_3, PRIME64_4, PRIME32_2, PRIME64_5, PRIME32_1]
}

#[inline(always)]
fn acc_512(acc: &mut [u64; 8], data: &[u8], sec: &[u8], start_lane: usize) {
    for i in start_lane..8 {
        let dv = read_u64(data, i * 8);
        let sk = read_u64(sec, i * 8);
        let dk = dv ^ sk;
        acc[i ^ 1] = acc[i ^ 1].wrapping_add(dv);
        acc[i] = acc[i].wrapping_add((dk & 0xFFFF_FFFF).wrapping_mul(dk >> 32));
    }
}

#[inline(always)]
fn scramble(acc: &mut [u64; 8], sec: &[u8]) {
    for i in 0..8 {
        let sk = read_u64(sec, i * 8);
        acc[i] ^= acc[i] >> 47;
        acc[i] ^= sk;
        acc[i] = acc[i].wrapping_mul(PRIME32_1);
    }
}

#[inline(always)]
fn scramble_lane(mut x: u64, sk: u64) -> u64 {
    x ^= x >> 47;
    x ^= sk;
    x.wrapping_mul(PRIME32_1)
}

#[inline(always)]
fn inv_scramble_lane(mut x: u64, sk: u64) -> u64 {
    x = x.wrapping_mul(INV_PRIME32_1);
    x ^= sk;
    x ^ (x >> 47)
}

#[inline(always)]
fn avalanche(mut h: u64) -> u64 {
    h ^= h >> 37;
    h = h.wrapping_mul(AVALANCHE_PRIME);
    h ^ (h >> 32)
}

#[inline(always)]
fn inv_avalanche(out: u64) -> u64 {
    let h2 = out ^ (out >> 32);
    let h1 = h2.wrapping_mul(INV_AVALANCHE_PRIME);
    h1 ^ (h1 >> 37)
}

#[inline(always)]
fn mul128_fold64(a: u64, b: u64) -> u64 {
    let p = (a as u128) * (b as u128);
    (p as u64) ^ ((p >> 64) as u64)
}

#[inline(always)]
fn mix16b(buf: &[u8], data_off: usize, sec_off: usize) -> u64 {
    let d0 = read_u64(buf, data_off);
    let d1 = read_u64(buf, data_off + 8);
    let s0 = read_u64(&XXH3_K_SECRET, sec_off);
    let s1 = read_u64(&XXH3_K_SECRET, sec_off + 8);
    mul128_fold64(d0 ^ s0, d1 ^ s1)
}

fn accumulate_blocks(acc: &mut [u64; 8], buf: &[u8], first: usize, last: usize) {
    for b in first..last {
        let base = b * 1024;
        for s in 0..16 {
            acc_512(acc, &buf[base + s * 64..base + (s + 1) * 64], &XXH3_K_SECRET[s * 8..s * 8 + 64], 0);
        }
        scramble(acc, &XXH3_K_SECRET[128..192]);
    }
}

fn block_sum(buf: &[u8], b: usize) -> [u64; 8] {
    let mut d = [0u64; 8];
    let base = b * 1024;
    for s in 0..16 {
        acc_512(&mut d, &buf[base + s * 64..base + (s + 1) * 64], &XXH3_K_SECRET[s * 8..s * 8 + 64], 0);
    }
    d
}

fn target_mix(target_hash: u64, total_len: usize, acc: &[u64; 8]) -> u64 {
    let target_res = inv_avalanche(target_hash);
    let mut other_mix = (total_len as u64).wrapping_mul(PRIME64_1);
    for i in 1..4 {
        let s0 = read_u64(&XXH3_K_SECRET, 11 + i * 16);
        let s1 = read_u64(&XXH3_K_SECRET, 11 + i * 16 + 8);
        other_mix = other_mix.wrapping_add(mul128_fold64(acc[2 * i] ^ s0, acc[2 * i + 1] ^ s1));
    }
    target_res.wrapping_sub(other_mix)
}

#[allow(clippy::too_many_arguments)]
fn write_window(
    buf: &mut [u8],
    off_a: usize,
    off_b: usize,
    delta0: u64,
    delta1: u64,
    k0_a: u64,
    k1_a: u64,
    k0_b: u64,
    k1_b: u64,
) {
    let t0 = delta0.wrapping_sub(k1_a & 0xFFFF_FFFF).wrapping_sub((k1_b >> 32) << 32);
    let d1_a = ((t0 >> 32) << 32) | (k1_a & 0xFFFF_FFFF);
    let d1_b = (k1_b & 0xFFFF_FFFF_0000_0000) | (t0 & 0xFFFF_FFFF);

    let t1 = delta1.wrapping_sub(k0_a & 0xFFFF_FFFF).wrapping_sub((k0_b >> 32) << 32);
    let d0_a = ((t1 >> 32) << 32) | (k0_a & 0xFFFF_FFFF);
    let d0_b = (k0_b & 0xFFFF_FFFF_0000_0000) | (t1 & 0xFFFF_FFFF);

    write_u64(buf, off_a, d0_a);
    write_u64(buf, off_a + 8, d1_a);
    write_u64(buf, off_b, d0_b);
    write_u64(buf, off_b + 8, d1_b);
}

fn tail_plan(total_len: usize, last_start: usize, prefix_len: usize) -> Option<(usize, usize)> {
    let nb_stripes = (total_len - 1 - last_start) / 64;
    let s0 = if prefix_len <= last_start { 0 } else { (prefix_len - last_start + 63) / 64 };
    let s1 = s0 + 1;
    if s1 >= nb_stripes {
        return None;
    }
    if last_start + s1 * 64 + 16 > total_len - 64 {
        return None;
    }
    Some((s0, s1))
}

fn block_ok(total_len: usize, nb_blocks: usize, prefix_len: usize) -> bool {
    if nb_blocks < 1 {
        return false;
    }
    let base = (nb_blocks - 1) * 1024;
    let mut s0 = 0usize;
    while base + s0 * 64 < prefix_len {
        s0 += 2;
    }
    s0 + 1 < 16 && base + (s0 + 1) * 64 + 16 <= total_len - 64
}

fn last32_ok(total_len: usize, prefix_len: usize) -> bool {
    (total_len - 1) % 64 >= 31 && prefix_len <= total_len - 32
}

/// Maximum prefix length for the XXH3_64 129..=240 byte closed-form solver (0 if unsupported).
///
/// - Case A (`csz >= 136`, `csz % 16 >= 8`): final 16-byte mix has its second 8 bytes strictly
///   past all `nb_rounds` rounds, so fixing `[csz-16..csz-8]` first and solving `[csz-8..csz]`
///   yields `prefix_budget = csz - 16`.
/// - Case B (`csz >= 160`, `csz % 16 < 8`): round `k = csz / 16 - 2 >= 8` is after the mid
///   avalanche and strictly disjoint from the final 16-byte mix (`16*(k+1) <= csz - 16`), so
///   solving `[16*k..16*k+16]` yields `prefix_budget = 16 * k`.
fn prefix_budget_mid(csz: usize) -> usize {
    if (136..=240).contains(&csz) && csz % 16 >= 8 {
        csz - 16
    } else if (160..=240).contains(&csz) {
        (csz / 16 - 2) * 16
    } else {
        0
    }
}

/// Maximum prefix length (zstd frame + 8-byte skippable header) that can be aligned into `csz`.
pub fn prefix_budget(csz: usize) -> usize {
    if csz <= 240 {
        return prefix_budget_mid(csz);
    }
    let nb_blocks = (csz - 1) / 1024;
    let last_start = nb_blocks * 1024;
    let mut tail = 0usize;
    if tail_plan(csz, last_start, 1).is_some() {
        let mut lo = 1usize;
        let mut hi = csz;
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            if tail_plan(csz, last_start, mid).is_some() {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        tail = lo;
    }
    let mut block = 0usize;
    if nb_blocks >= 1 {
        let base = (nb_blocks - 1) * 1024;
        if csz >= base + 80 + 64 {
            let mut s0 = ((csz - base - 80) / 64 - 1).min(14);
            s0 -= s0 % 2;
            block = base + s0 * 64;
        }
    }
    let last32 = if (csz - 1) % 64 >= 31 { csz - 32 } else { 0 };
    tail.max(block).max(last32)
}

fn solve_tail(
    acc: &mut [u64; 8],
    buf: &mut [u8],
    total_len: usize,
    target_hash: u64,
    nb_blocks: usize,
    last_start: usize,
    plan: (usize, usize),
) {
    let (s0, s1) = plan;
    accumulate_blocks(acc, buf, 0, nb_blocks);
    let nb_stripes = (total_len - 1 - last_start) / 64;
    for s in 0..nb_stripes {
        let start_lane = if s == s0 || s == s1 { 2 } else { 0 };
        acc_512(
            acc,
            &buf[last_start + s * 64..last_start + (s + 1) * 64],
            &XXH3_K_SECRET[s * 8..s * 8 + 64],
            start_lane,
        );
    }
    acc_512(acc, &buf[total_len - 64..total_len], &XXH3_K_SECRET[121..185], 0);

    let target_mix0 = target_mix(target_hash, total_len, acc);
    let k0 = read_u64(&XXH3_K_SECRET, 11);
    let k1 = read_u64(&XXH3_K_SECRET, 19);
    let want_d0 = (target_mix0 ^ k0).wrapping_sub(acc[0]);
    let want_d1 = (1u64 ^ k1).wrapping_sub(acc[1]);

    let k0_a = read_u64(&XXH3_K_SECRET, 8 * s0);
    let k1_a = read_u64(&XXH3_K_SECRET, 8 * s0 + 8);
    let k0_b = read_u64(&XXH3_K_SECRET, 8 * s1);
    let k1_b = read_u64(&XXH3_K_SECRET, 8 * s1 + 8);
    write_window(buf, last_start + s0 * 64, last_start + s1 * 64, want_d0, want_d1, k0_a, k1_a, k0_b, k1_b);
}

fn solve_block(
    acc: &mut [u64; 8],
    buf: &mut [u8],
    total_len: usize,
    target_hash: u64,
    nb_blocks: usize,
    last_start: usize,
    prefix_len: usize,
) -> Result<()> {
    let base = (nb_blocks - 1) * 1024;
    let mut s0 = 0usize;
    while base + s0 * 64 < prefix_len {
        s0 += 2;
    }
    if s0 + 1 >= 16 {
        bail!("prefix reaches too far into last full block to solve");
    }
    let s1 = s0 + 1;

    accumulate_blocks(acc, buf, 0, nb_blocks - 1);
    for s in 0..16 {
        let start_lane = if s == s0 || s == s1 { 2 } else { 0 };
        acc_512(acc, &buf[base + s * 64..base + (s + 1) * 64], &XXH3_K_SECRET[s * 8..s * 8 + 64], start_lane);
    }
    let pre = *acc;
    scramble(acc, &XXH3_K_SECRET[128..192]);

    let nb_stripes = (total_len - 1 - last_start) / 64;
    for s in 0..nb_stripes {
        acc_512(acc, &buf[last_start + s * 64..last_start + (s + 1) * 64], &XXH3_K_SECRET[s * 8..s * 8 + 64], 0);
    }
    acc_512(acc, &buf[total_len - 64..total_len], &XXH3_K_SECRET[121..185], 0);

    let target_mix0 = target_mix(target_hash, total_len, acc);
    let k0 = read_u64(&XXH3_K_SECRET, 11);
    let k1 = read_u64(&XXH3_K_SECRET, 19);
    let want_acc0 = target_mix0 ^ k0;
    let want_acc1 = 1u64 ^ k1;

    let sk0 = read_u64(&XXH3_K_SECRET, 128);
    let sk1 = read_u64(&XXH3_K_SECRET, 136);
    let d0 = want_acc0.wrapping_sub(acc[0]);
    let d1 = want_acc1.wrapping_sub(acc[1]);
    let pre0 = inv_scramble_lane(scramble_lane(pre[0], sk0).wrapping_add(d0), sk0);
    let pre1 = inv_scramble_lane(scramble_lane(pre[1], sk1).wrapping_add(d1), sk1);
    let delta0 = pre0.wrapping_sub(pre[0]);
    let delta1 = pre1.wrapping_sub(pre[1]);

    let k0_a = read_u64(&XXH3_K_SECRET, 8 * s0);
    let k1_a = read_u64(&XXH3_K_SECRET, 8 * s0 + 8);
    let k0_b = read_u64(&XXH3_K_SECRET, 8 * s1);
    let k1_b = read_u64(&XXH3_K_SECRET, 8 * s1 + 8);
    write_window(buf, base + s0 * 64, base + s1 * 64, delta0, delta1, k0_a, k1_a, k0_b, k1_b);
    Ok(())
}

fn solve_last32(
    acc: &mut [u64; 8],
    buf: &mut [u8],
    total_len: usize,
    target_hash: u64,
    nb_blocks: usize,
    last_start: usize,
) {
    accumulate_blocks(acc, buf, 0, nb_blocks);
    let nb_stripes = (total_len - 1 - last_start) / 64;
    for s in 0..nb_stripes {
        acc_512(acc, &buf[last_start + s * 64..last_start + (s + 1) * 64], &XXH3_K_SECRET[s * 8..s * 8 + 64], 0);
    }

    let off = total_len - 64;
    let sec = &XXH3_K_SECRET[121..185];
    for i in 0..4 {
        let dv = read_u64(buf, off + i * 8);
        let sk = read_u64(sec, i * 8);
        let dk = dv ^ sk;
        acc[i ^ 1] = acc[i ^ 1].wrapping_add(dv);
        acc[i] = acc[i].wrapping_add((dk & 0xFFFF_FFFF).wrapping_mul(dk >> 32));
    }

    let k0 = read_u64(&XXH3_K_SECRET, 11);
    let k1 = read_u64(&XXH3_K_SECRET, 19);
    let k2 = read_u64(&XXH3_K_SECRET, 27);
    let k3 = read_u64(&XXH3_K_SECRET, 35);
    let k4 = read_u64(&XXH3_K_SECRET, 43);
    let k5 = read_u64(&XXH3_K_SECRET, 51);
    let k6 = read_u64(&XXH3_K_SECRET, 59);
    let k7 = read_u64(&XXH3_K_SECRET, 67);

    let head_mix = mul128_fold64(acc[0] ^ k0, acc[1] ^ k1).wrapping_add(mul128_fold64(acc[2] ^ k2, acc[3] ^ k3));
    let want_sum = inv_avalanche(target_hash).wrapping_sub((total_len as u64).wrapping_mul(PRIME64_1));
    let want_45_67 = want_sum.wrapping_sub(head_mix);

    let sk4 = read_u64(sec, 32);
    let sk5 = read_u64(sec, 40);
    let sk6 = read_u64(sec, 48);
    let sk7 = read_u64(sec, 56);

    let dv4 = (1u64 ^ k5).wrapping_sub(acc[5]);
    let dv6 = ((1u64 << 32) ^ k7).wrapping_sub(acc[7]);

    let d4 = dv4 ^ sk4;
    let d6 = dv6 ^ sk6;
    let sk5_lo = sk5 & 0xFFFF_FFFF;
    let sk7_lo = sk7 & 0xFFFF_FFFF;
    let acc4_base = acc[4].wrapping_add(sk5_lo).wrapping_add((d4 & 0xFFFF_FFFF).wrapping_mul(d4 >> 32));
    let acc6_base = acc[6].wrapping_add(sk7_lo).wrapping_add((d6 & 0xFFFF_FFFF).wrapping_mul(d6 >> 32));

    let x6_lo = (acc6_base ^ k6) & 0xFFFF_FFFF;
    let m45_lo = (acc4_base ^ k4) & 0xFFFF_FFFF;
    let want_m67_lo = want_45_67.wrapping_sub(m45_lo) & 0xFFFF_FFFF;
    let dv7_hi = ((want_m67_lo ^ (k6 >> 32)).wrapping_sub(acc6_base >> 32)) & 0xFFFF_FFFF;
    let mix67 = (x6_lo << 32) | want_m67_lo;

    let want_m45 = want_45_67.wrapping_sub(mix67);
    let want_acc4_hi = (want_m45 ^ k4) >> 32;
    let dv5_hi = want_acc4_hi.wrapping_sub(acc4_base >> 32) & 0xFFFF_FFFF;

    let dv5 = (dv5_hi << 32) | sk5_lo;
    let dv7 = (dv7_hi << 32) | sk7_lo;

    write_u64(buf, off + 32, dv4);
    write_u64(buf, off + 40, dv5);
    write_u64(buf, off + 48, dv6);
    write_u64(buf, off + 56, dv7);
}

/// Closed-form O(1) solver for XXH3_64 (`129..=240` bytes, unseeded).
fn solve_mid(buf: &mut [u8], total_len: usize, target_hash: u64, prefix_len: usize) -> Result<()> {
    let budget = prefix_budget_mid(total_len);
    if budget == 0 {
        bail!("XXH3 mid-length suffix alignment does not support total_len={total_len}");
    }
    if prefix_len > budget {
        bail!("prefix ({prefix_len}) exceeds mid-length XXH3 budget ({budget}) for total_len={total_len}");
    }
    let nb_rounds = total_len / 16;
    if total_len % 16 >= 8 {
        // Case A: fix [len-16..len-8] first so round nb_rounds-1 sees it, then solve [len-8..len]
        // (which starts at len-8 >= 16*nb_rounds, strictly after all rounds).
        let s_last0 = read_u64(&XXH3_K_SECRET, 119);
        let s_last1 = read_u64(&XXH3_K_SECRET, 127);
        write_u64(buf, total_len - 16, 1u64 ^ s_last0);

        let mut acc = (total_len as u64).wrapping_mul(PRIME64_1);
        for i in 0..8 {
            acc = acc.wrapping_add(mix16b(buf, 16 * i, 16 * i));
        }
        acc = avalanche(acc);
        for i in 8..nb_rounds {
            acc = acc.wrapping_add(mix16b(buf, 16 * i, 16 * (i - 8) + 3));
        }
        let want = inv_avalanche(target_hash).wrapping_sub(acc);
        write_u64(buf, total_len - 8, want ^ s_last1);
    } else {
        // Case B: solve round k = nb_rounds - 2 (>= 8), disjoint from [len-16..len].
        let k = nb_rounds - 2;
        let mut acc = (total_len as u64).wrapping_mul(PRIME64_1);
        for i in 0..8 {
            acc = acc.wrapping_add(mix16b(buf, 16 * i, 16 * i));
        }
        acc = avalanche(acc);
        for i in 8..nb_rounds {
            if i == k {
                continue;
            }
            acc = acc.wrapping_add(mix16b(buf, 16 * i, 16 * (i - 8) + 3));
        }
        acc = acc.wrapping_add(mix16b(buf, total_len - 16, 119));

        let sec_k = 16 * (k - 8) + 3;
        let s0 = read_u64(&XXH3_K_SECRET, sec_k);
        let s1 = read_u64(&XXH3_K_SECRET, sec_k + 8);
        let want = inv_avalanche(target_hash).wrapping_sub(acc);
        write_u64(buf, 16 * k, 1u64 ^ s0);
        write_u64(buf, 16 * k + 8, want ^ s1);
    }
    Ok(())
}

/// Return a `total_len`-byte buffer starting with `prefix` (zero-filled after) whose `xxh3_64 == target_hash`.
pub fn solve_xxh3_64_suffix(prefix: &[u8], total_len: usize, target_hash: u64) -> Result<Vec<u8>> {
    if prefix.len() > total_len {
        bail!("prefix ({}) exceeds total_len ({total_len})", prefix.len());
    }
    let mut buf = vec![0u8; total_len];
    buf[..prefix.len()].copy_from_slice(prefix);

    if total_len <= 240 {
        solve_mid(&mut buf, total_len, target_hash, prefix.len())?;
    } else {
        let nb_blocks = (total_len - 1) / 1024;
        let last_start = nb_blocks * 1024;
        let mut acc = acc_init();

        if let Some(plan) = tail_plan(total_len, last_start, prefix.len()) {
            solve_tail(&mut acc, &mut buf, total_len, target_hash, nb_blocks, last_start, plan);
        } else if block_ok(total_len, nb_blocks, prefix.len()) {
            solve_block(&mut acc, &mut buf, total_len, target_hash, nb_blocks, last_start, prefix.len())?;
        } else if last32_ok(total_len, prefix.len()) {
            solve_last32(&mut acc, &mut buf, total_len, target_hash, nb_blocks, last_start);
        } else {
            bail!("no closed-form XXH3 window fits total_len={total_len} with prefix_len={}", prefix.len());
        }
    }

    let got = xxh3_64(&buf);
    if got != target_hash {
        bail!("XXH3 suffix verification mismatch: got {got:#018x}, want {target_hash:#018x}");
    }
    Ok(buf)
}

/// Solve 32 bytes at stripes (0, 1) of full 1024-byte block `solve_block` inside `buf`
/// (used for interior padding such as Wwise BKHD extended header).
pub fn solve_xxh3_64_at_block(buf: &[u8], target_hash: u64, solve_block: usize) -> Result<Vec<u8>> {
    let mut out = buf.to_vec();
    let total_len = out.len();
    if total_len <= 240 {
        bail!("total_len must be > 240");
    }
    let nb_blocks = (total_len - 1) / 1024;
    let last_start = nb_blocks * 1024;
    if solve_block >= nb_blocks {
        bail!("solve_block {solve_block} out of range (nb_blocks={nb_blocks})");
    }

    let mut acc = acc_init();
    accumulate_blocks(&mut acc, &out, 0, solve_block);

    let base = solve_block * 1024;
    for s in 0..16 {
        let start_lane = if s == 0 || s == 1 { 2 } else { 0 };
        acc_512(&mut acc, &out[base + s * 64..base + (s + 1) * 64], &XXH3_K_SECRET[s * 8..s * 8 + 64], start_lane);
    }
    let pre_solve = acc;
    scramble(&mut acc, &XXH3_K_SECRET[128..192]);

    let mut block_deltas: Vec<(u64, u64)> = Vec::with_capacity(nb_blocks - solve_block - 1);
    for b in (solve_block + 1)..nb_blocks {
        let d = block_sum(&out, b);
        for i in 0..8 {
            acc[i] = acc[i].wrapping_add(d[i]);
        }
        block_deltas.push((d[0], d[1]));
        scramble(&mut acc, &XXH3_K_SECRET[128..192]);
    }

    let mut tail_d = [0u64; 8];
    let nb_stripes = (total_len - 1 - last_start) / 64;
    for s in 0..nb_stripes {
        acc_512(
            &mut tail_d,
            &out[last_start + s * 64..last_start + (s + 1) * 64],
            &XXH3_K_SECRET[s * 8..s * 8 + 64],
            0,
        );
    }
    acc_512(&mut tail_d, &out[total_len - 64..total_len], &XXH3_K_SECRET[121..185], 0);
    for i in 0..8 {
        acc[i] = acc[i].wrapping_add(tail_d[i]);
    }

    let target_mix0 = target_mix(target_hash, total_len, &acc);
    let k0 = read_u64(&XXH3_K_SECRET, 11);
    let k1 = read_u64(&XXH3_K_SECRET, 19);
    let mut w0 = (target_mix0 ^ k0).wrapping_sub(tail_d[0]);
    let mut w1 = (1u64 ^ k1).wrapping_sub(tail_d[1]);

    let sk0 = read_u64(&XXH3_K_SECRET, 128);
    let sk1 = read_u64(&XXH3_K_SECRET, 136);
    for &(d0, d1) in block_deltas.iter().rev() {
        w0 = inv_scramble_lane(w0, sk0).wrapping_sub(d0);
        w1 = inv_scramble_lane(w1, sk1).wrapping_sub(d1);
    }
    w0 = inv_scramble_lane(w0, sk0);
    w1 = inv_scramble_lane(w1, sk1);

    let delta0 = w0.wrapping_sub(pre_solve[0]);
    let delta1 = w1.wrapping_sub(pre_solve[1]);
    let k0_a = read_u64(&XXH3_K_SECRET, 0);
    let k1_a = read_u64(&XXH3_K_SECRET, 8);
    let k0_b = read_u64(&XXH3_K_SECRET, 8);
    let k1_b = read_u64(&XXH3_K_SECRET, 16);
    write_window(&mut out, base, base + 64, delta0, delta1, k0_a, k1_a, k0_b, k1_b);

    let got = xxh3_64(&out);
    if got != target_hash {
        bail!("XXH3 interior block verification mismatch: got {got:#018x}, want {target_hash:#018x}");
    }
    Ok(out)
}

/// zstd levels [`align_zstd_slot`] tries, in order (mirrored by `fit::ALIGN_LEVELS`).
const ZSTD_ALIGN_LEVELS: [i32; 5] = [3, 9, 15, 19, 22];

/// Largest source a cached compressor above level 3 may see (the smallest size of zstd's last
/// parameter tier, so `fit::zstd_tiers_at`'s padded probes all stay cached). A `ZSTD_CCtx` keeps
/// its workspace (sized for the largest source it compressed) between frames: at levels 9+ that
/// is ~4 MiB per level for sources up to this size, but tens of MiB for multi-MiB sources, which
/// therefore get a one-off compressor (their compression time dwarfs the context setup anyway).
/// Level-3 workspaces stay small (< 1 MiB of tables) at any source size.
const CACHED_SRC_MAX: usize = 256 * 1024 + 1;
/// Largest output scratch buffer kept per thread between [`zstd_frame_len`] calls.
const SCRATCH_KEEP_MAX: usize = 4 << 20;

thread_local! {
    /// This thread's reusable zstd compressor and the level it is set to (avoids `ZSTD_CCtx` churn;
    /// one for all levels: its workspace is that of the slowest one used).
    static ZSTD_COMPRESSOR: RefCell<Option<(i32, zstd::bulk::Compressor<'static>)>> = const { RefCell::new(None) };
    /// Output scratch for [`zstd_frame_len`] (only the length is wanted).
    static ZSTD_OUT_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Free this thread's compressor and scratch buffer (tens of MB over all threads).
pub(super) fn release_thread_buffers() {
    let _ = ZSTD_COMPRESSOR.try_with(|c| c.try_borrow_mut().map(|mut c| *c = None));
    let _ = ZSTD_OUT_SCRATCH.try_with(|c| c.try_borrow_mut().map(|mut b| *b = Vec::new()));
}

/// Run `f` with this thread's cached zstd compressor set to `level`.
///
/// A `zstd::bulk::Compressor` only carries its level between jobs, and every job runs through
/// `ZSTD_compress2`, which starts by resetting the session: a reused compressor produces the very
/// same frame as `zstd::bulk::compress(src, level)` (content size recorded, single-threaded, no
/// dictionary). Falls back to a one-off compressor for large sources above level 3 (see
/// [`CACHED_SRC_MAX`]), on re-entrant use and during thread teardown. A compressor whose job
/// failed is dropped from the cache.
pub(crate) fn with_zstd_compressor<R>(
    level: i32,
    src_len: usize,
    f: impl FnOnce(&mut zstd::bulk::Compressor<'static>) -> std::io::Result<R>,
) -> std::io::Result<R> {
    let mut f = Some(f);
    if src_len <= CACHED_SRC_MAX || level <= 3 {
        let cached = ZSTD_COMPRESSOR.try_with(|cell| {
            let Ok(mut kept) = cell.try_borrow_mut() else { return None };
            // Out of the cell while it works: put back only when all went well.
            let ready = match kept.take() {
                Some((l, c)) if l == level => Ok(c),
                Some((_, mut c)) => c.set_compression_level(level).map(|()| c),
                None => zstd::bulk::Compressor::new(level),
            };
            let mut c = match ready {
                Ok(c) => c,
                Err(e) => return Some(Err(e)),
            };
            let r = (f.take().expect("compressor job runs once"))(&mut c);
            if r.is_ok() {
                *kept = Some((level, c));
            }
            Some(r)
        });
        if let Ok(Some(r)) = cached {
            return r;
        }
    }
    let mut c = zstd::bulk::Compressor::new(level)?;
    (f.take().expect("compressor job runs once"))(&mut c)
}

/// The zstd frame of `data` at `level`, byte-identical to `zstd::bulk::compress(data, level)`,
/// through this thread's cached compressor.
pub(crate) fn zstd_compress_cached(data: &[u8], level: i32) -> std::io::Result<Vec<u8>> {
    with_zstd_compressor(level, data.len(), |c| c.compress(data))
}

/// Length of [`zstd_compress_cached`]`(data, level)` without allocating the frame (reuses a
/// thread-local output buffer).
pub(crate) fn zstd_frame_len(data: &[u8], level: i32) -> std::io::Result<usize> {
    let bound = zstd::zstd_safe::compress_bound(data.len());
    let with_scratch = |buf: &mut Vec<u8>| {
        buf.clear();
        buf.reserve(bound);
        let r = with_zstd_compressor(level, data.len(), |c| c.compress_to_buffer(data, &mut *buf));
        if buf.capacity() > SCRATCH_KEEP_MAX {
            *buf = Vec::new();
        }
        r
    };
    let scratch = ZSTD_OUT_SCRATCH.try_with(|cell| cell.try_borrow_mut().ok().map(|mut b| with_scratch(&mut *b)));
    match scratch {
        Ok(Some(r)) => r,
        _ => with_scratch(&mut Vec::new()),
    }
}

/// Compress `payload` into a zstd frame + skippable frame matching exact `(slot_csz, slot_ck)`.
/// Note: callers must ensure `payload` is already padded if the game requires exact `slot_usz`
/// (e.g. PROP `.bin` via `pad_prop_exact`, or `TEX`/`SKN` where `payload.len() <= slot_usz`).
pub fn align_zstd_slot(payload: &[u8], slot_csz: usize, slot_ck: u64) -> Result<Vec<u8>> {
    align_zstd_slot_from(payload, slot_csz, slot_ck, ZSTD_ALIGN_LEVELS[0])
}

/// [`align_zstd_slot`], skipping the levels below `min_level`: tries 3, 9, 15, 19, 22 from the
/// first one `>= min_level` (22 alone when `min_level > 22`, all of them when `min_level <= 3`).
/// Use it when a cheaper level is already known not to fit (e.g. the planner measured the payload
/// at a higher level), to save the doomed compressions. The chunk is the same as
/// [`align_zstd_slot`]'s whenever both succeed at the same level.
pub fn align_zstd_slot_from(payload: &[u8], slot_csz: usize, slot_ck: u64, min_level: i32) -> Result<Vec<u8>> {
    let first = ZSTD_ALIGN_LEVELS.iter().position(|&l| l >= min_level).unwrap_or(ZSTD_ALIGN_LEVELS.len() - 1);
    let budget = prefix_budget(slot_csz);
    if budget < 16 {
        bail!("slot csz={slot_csz} is too small for XXH3 suffix alignment (budget={budget})");
    }

    let mut chosen_frame: Option<Vec<u8>> = None;
    // Level 22 is the last retry: Riot stores BINs at level 19, sometimes filling csz exactly, so a
    // rewritten BIN often needs the strongest standard level (single-threaded, no long-distance
    // matching: deterministic and decodable by any standard zstd decoder; the frame records the
    // content size, so the decoder's window is bounded by the payload).
    // A level already known to give too long a frame for these bytes is not run again (frame
    // lengths are deterministic per content and level).
    use crate::packing::fit::memo;
    let key = memo::content_key(payload);
    for &level in &ZSTD_ALIGN_LEVELS[first..] {
        if memo::known_frame_len(key, level).is_some_and(|n| n as usize + 8 > budget) {
            continue;
        }
        let frame = zstd_compress_cached(payload, level)?;
        memo::note_frame_len(key, level, frame.len() as u64);
        if frame.len() + 8 <= budget {
            chosen_frame = Some(frame);
            break;
        }
    }
    let frame = chosen_frame.ok_or_else(|| {
        anyhow::anyhow!(
            "payload ({} B raw) does not compress inside slot csz={slot_csz} (budget={budget})",
            payload.len()
        )
    })?;

    let aligned = align_zstd_frame(&frame, slot_csz, slot_ck)?;

    // Roundtrip check: zstd multi-frame decode must yield exact payload
    let mut dec = zstd::stream::read::Decoder::new(Cursor::new(&aligned))?;
    let mut check = Vec::with_capacity(payload.len());
    dec.read_to_end(&mut check)?;
    if check != payload {
        bail!("aligned zstd chunk failed decompression roundtrip check");
    }
    Ok(aligned)
}

/// The zstd frame `frame`, filled up with a skippable one to exactly `(slot_csz, slot_ck)`.
pub(crate) fn align_zstd_frame(frame: &[u8], slot_csz: usize, slot_ck: u64) -> Result<Vec<u8>> {
    let budget = prefix_budget(slot_csz);
    if frame.len() + 8 > budget {
        bail!("a frame of {} B does not fit slot csz={slot_csz} (budget={budget})", frame.len());
    }
    let skip_payload_len = (slot_csz - frame.len() - 8) as u32;
    let mut prefix = Vec::with_capacity(frame.len() + 8);
    prefix.extend_from_slice(frame);
    prefix.extend_from_slice(&SKIP_MAGIC.to_le_bytes());
    prefix.extend_from_slice(&skip_payload_len.to_le_bytes());

    solve_xxh3_64_suffix(&prefix, slot_csz, slot_ck)
}

/// Align an uncompressed payload into a `type 0` (raw) WAD slot of exact `(slot_usz, slot_ck)`.
/// For Wwise `.bnk` (`BKHD`), pads inside the BKHD header chunk and solves an interior 1024-byte block
/// so Wwise's `ProcessBankHeader` skips the padding cleanly.
pub fn align_raw_slot(payload: &[u8], slot_usz: usize, slot_ck: u64) -> Result<Vec<u8>> {
    if payload.len() > slot_usz {
        bail!("raw payload ({} B) exceeds slot usz ({slot_usz} B)", payload.len());
    }
    if payload.len() == slot_usz {
        if xxh3_64(payload) == slot_ck {
            return Ok(payload.to_vec());
        }
        bail!("raw payload equals slot_usz ({slot_usz}) with no room for XXH3 alignment");
    }

    if payload.len() >= 8 && &payload[..4] == b"BKHD" {
        let bkhd_size = u32::from_le_bytes(payload[4..8].try_into().unwrap()) as usize;
        let bkhd_end = 8 + bkhd_size;
        if bkhd_end > payload.len() {
            bail!("truncated BKHD chunk in .bnk");
        }
        let need = slot_usz - payload.len();
        // Find a 1024-byte block whose [base..base+80] lies strictly inside the inserted BKHD padding [bkhd_end .. bkhd_end+need)
        let pad_start = bkhd_end;
        let pad_end = bkhd_end + need;
        let first_block = (pad_start + 1023) / 1024;
        let block_off = first_block * 1024;
        if block_off + 80 <= pad_end && first_block < (slot_usz - 1) / 1024 {
            let mut padded = Vec::with_capacity(slot_usz);
            padded.extend_from_slice(b"BKHD");
            padded.extend_from_slice(&((bkhd_size + need) as u32).to_le_bytes());
            padded.extend_from_slice(&payload[8..bkhd_end]);
            padded.resize(pad_end, 0u8);
            padded.extend_from_slice(&payload[bkhd_end..]);
            if padded.len() != slot_usz {
                bail!("BKHD padding produced {} B instead of {slot_usz} B", padded.len());
            }
            return solve_xxh3_64_at_block(&padded, slot_ck, first_block);
        }
        bail!("BKHD padding ({need} B at offset {bkhd_end}) too narrow for an aligned 1024-byte XXH3 solve block");
    }

    // Standard raw-safe assets (WPK, SKN, SKL, ANM, MESH): trailing zeros + XXH3 suffix
    solve_xxh3_64_suffix(payload, slot_usz, slot_ck)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_suffix_all_modes() {
        let target: u64 = 0xDEAD_BEEF_CAFE_BABEu64;
        // tail mode (total_len=2500 -> tail=452 >= 192)
        let a = solve_xxh3_64_suffix(b"hello world tail test", 2500, target).unwrap();
        assert_eq!(a.len(), 2500);
        assert_eq!(xxh3_64(&a), target);

        // block mode (total_len=2100 -> tail=52 < 192, nb_blocks=2)
        let b = solve_xxh3_64_suffix(b"hello world block test", 2100, target).unwrap();
        assert_eq!(b.len(), 2100);
        assert_eq!(xxh3_64(&b), target);

        // last32 mode (prefix reaches close to end, (total_len-1)%64 >= 31)
        let pfx = vec![0x42u8; 2050];
        let c = solve_xxh3_64_suffix(&pfx, 2096, target).unwrap();
        assert_eq!(c.len(), 2096);
        assert_eq!(xxh3_64(&c), target);
    }

    #[test]
    fn test_zstd_align_roundtrip() {
        let payload = b"PROP\x03\x00\x00\x00sample data repeated repeated repeated repeated!";
        let target: u64 = 0x1234_5678_9ABC_DEF0u64;
        let aligned = align_zstd_slot(payload, 2048, target).unwrap();
        assert_eq!(aligned.len(), 2048);
        assert_eq!(xxh3_64(&aligned), target);
    }

    fn decode_all(chunk: &[u8]) -> Vec<u8> {
        let mut dec = zstd::stream::read::Decoder::new(Cursor::new(chunk)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn test_zstd_align_from_level_roundtrip() {
        let payload: Vec<u8> = (0..6000u32).map(|i| ((i * 7) % 251) as u8 ^ (i >> 9) as u8).collect();
        let target: u64 = 0x0BAD_F00D_1234_5678u64;
        let csz = 4096;

        // min_level 19: the frame is the level-19 one (levels 3..15 skipped).
        let aligned = align_zstd_slot_from(&payload, csz, target, 19).unwrap();
        assert_eq!(aligned.len(), csz);
        assert_eq!(xxh3_64(&aligned), target);
        assert_eq!(decode_all(&aligned), payload);
        let f19 = zstd::bulk::compress(&payload, 19).unwrap();
        assert_eq!(&aligned[..f19.len()], &f19[..]);
        assert_eq!(&aligned[f19.len()..f19.len() + 4], &SKIP_MAGIC.to_le_bytes());

        // min_level above 22: level 22 only.
        let aligned = align_zstd_slot_from(&payload, csz, target, 40).unwrap();
        let f22 = zstd::bulk::compress(&payload, 22).unwrap();
        assert_eq!(&aligned[..f22.len()], &f22[..]);
        assert_eq!(decode_all(&aligned), payload);

        // min_level <= 3 is exactly `align_zstd_slot`.
        assert_eq!(
            align_zstd_slot_from(&payload, csz, target, 0).unwrap(),
            align_zstd_slot(&payload, csz, target).unwrap()
        );
        assert_eq!(
            align_zstd_slot_from(&payload, csz, target, 3).unwrap(),
            align_zstd_slot(&payload, csz, target).unwrap()
        );
        // Between levels: the next one up (10 -> 15).
        let aligned = align_zstd_slot_from(&payload, csz, target, 10).unwrap();
        let f15 = zstd::bulk::compress(&payload, 15).unwrap();
        assert_eq!(&aligned[..f15.len()], &f15[..]);
    }

    #[test]
    fn test_cached_compressor_matches_bulk() {
        // Interleave levels and sizes so every cached compressor is reused across sources,
        // including one above `CACHED_SRC_MAX` (one-off compressor above level 3).
        let big: Vec<u8> =
            (0..CACHED_SRC_MAX as u32 + 5000).map(|i| (i.wrapping_mul(2654435761) >> 21) as u8).collect();
        let sizes = [0usize, 1, 100, 5000, 16 * 1024 + 1, 70_000, big.len()];
        for _ in 0..2 {
            for &n in &sizes {
                for level in [3, 9, 19] {
                    if n == big.len() && level == 19 {
                        continue; // slow in debug builds; the one-off path is covered at level 9
                    }
                    let src = &big[..n];
                    let want = zstd::bulk::compress(src, level).unwrap();
                    assert_eq!(zstd_compress_cached(src, level).unwrap(), want, "n={n} level={level}");
                    assert_eq!(zstd_frame_len(src, level).unwrap(), want.len(), "n={n} level={level}");
                }
            }
        }
    }

    #[test]
    fn test_bkhd_interior_align() {
        // Fake BKHD chunk (size=16) + HIRC chunk (size=100)
        let mut bnk = Vec::new();
        bnk.extend_from_slice(b"BKHD");
        bnk.extend_from_slice(&16u32.to_le_bytes());
        bnk.extend_from_slice(&[0x11u8; 16]);
        bnk.extend_from_slice(b"HIRC");
        bnk.extend_from_slice(&100u32.to_le_bytes());
        bnk.extend_from_slice(&[0x22u8; 100]);

        let target: u64 = 0xFEDC_BA98_7654_3210u64;
        let aligned = align_raw_slot(&bnk, 8192, target).unwrap();
        assert_eq!(aligned.len(), 8192);
        assert_eq!(xxh3_64(&aligned), target);
        // Verify HIRC chunk still intact at the end
        assert_eq!(&aligned[8192 - 108..8192 - 104], b"HIRC");
    }

    #[test]
    fn test_suffix_mid_lengths_129_to_240() {
        let mut supported = 0usize;
        for len in 129..=240usize {
            let budget = prefix_budget(len);
            if budget == 0 {
                assert!(solve_xxh3_64_suffix(b"abc", len, 0x1234_5678).is_err());
                continue;
            }
            supported += 1;
            let target = 0x9E37_79B9_7F4A_7C15u64.wrapping_mul(len as u64 ^ 0x55AA);
            // Empty prefix and full-budget prefix must both match target_hash and preserve prefix bytes.
            for pfx_len in [0usize, 13, budget] {
                let pfx: Vec<u8> = (0..pfx_len).map(|i| ((i * 37 + len) & 0xFF) as u8).collect();
                let out = solve_xxh3_64_suffix(&pfx, len, target).unwrap();
                assert_eq!(out.len(), len);
                assert_eq!(&out[..pfx_len], &pfx[..]);
                assert_eq!(xxh3_64(&out), target, "len={len} pfx_len={pfx_len}");
            }
            // One byte over budget must fail cleanly.
            let over = vec![0xAAu8; budget + 1];
            assert!(solve_xxh3_64_suffix(&over, len, target).is_err(), "len={len} should reject over-budget");
        }
        assert_eq!(supported, 97);

        // Verify real small PTCH stub sizes from Action Hud (UI.wad.client): 158, 167, 180, 228.
        let stub = crate::formats::propbin::build_ptch_stub_bin("data/magnolia/0123456789abcdef/abcdefghijklmnop.bin");
        assert!(crate::formats::propbin::PropBin::parse(&stub).unwrap().is_ptch());
        for &(usz, csz) in &[(315usize, 158usize), (188, 167), (377, 180), (349, 228)] {
            let padded = crate::formats::propbin::pad_prop_exact(&stub, usz, csz as u64).unwrap();
            let target = 0xCAFE_BABE_0000_0000u64 | (csz as u64);
            let aligned = align_zstd_slot(&padded, csz, target).unwrap();
            assert_eq!(aligned.len(), csz);
            assert_eq!(xxh3_64(&aligned), target);
            assert_eq!(decode_all(&aligned), padded);
        }
    }
}
