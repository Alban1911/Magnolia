//! XXH64 inversion: synthesizing a path whose hash equals a given slot hash.

use super::*;

pub(super) const P1: u64 = 0x9E37_79B1_85EB_CA87;

pub(super) const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;

pub(super) const P3: u64 = 0x1656_67B1_9E37_79F9;

const P4: u64 = 0x85EB_CA77_C2B2_AE63;

pub(super) const P5: u64 = 0x27D4_EB2F_1656_67C5;

/// Free-chunk alphabet: lowercase-invariant, path-safe.
pub(super) const CHARSET: &[u8; 37] = b"abcdefghijklmnopqrstuvwxyz0123456789_";

const fn mod_inv(a: u64) -> u64 {
    // Newton iteration for the inverse of an odd number mod 2^64.
    let mut x = a;
    let mut i = 0;
    while i < 6 {
        x = x.wrapping_mul(2u64.wrapping_sub(a.wrapping_mul(x)));
        i += 1;
    }
    x
}

pub(super) const P1_INV: u64 = mod_inv(P1);

pub(super) const P2_INV: u64 = mod_inv(P2);

pub(super) const P3_INV: u64 = mod_inv(P3);

#[inline]
fn round(acc: u64, input: u64) -> u64 {
    acc.wrapping_add(input.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1)
}

#[inline]
fn merge_round(acc: u64, v: u64) -> u64 {
    (acc ^ round(0, v)).wrapping_mul(P1).wrapping_add(P4)
}

#[inline]
fn step8(h: u64, k: u64) -> u64 {
    (h ^ round(0, k)).rotate_left(27).wrapping_mul(P1).wrapping_add(P4)
}

#[inline]
fn unstep8(h: u64, k: u64) -> u64 {
    h.wrapping_sub(P4).wrapping_mul(P1_INV).rotate_right(27) ^ round(0, k)
}

#[inline]
fn unstep4(h: u64, k: u32) -> u64 {
    h.wrapping_sub(P3).wrapping_mul(P2_INV).rotate_right(23) ^ (k as u64).wrapping_mul(P1)
}

#[inline]
fn unstep1(h: u64, b: u8) -> u64 {
    h.wrapping_mul(P1_INV).rotate_right(11) ^ (b as u64).wrapping_mul(P5)
}

fn unavalanche(mut h: u64) -> u64 {
    h ^= h >> 32;
    h = h.wrapping_mul(P3_INV);
    h ^= (h >> 29) ^ (h >> 58);
    h = h.wrapping_mul(P2_INV);
    h ^= h >> 33;
    h
}

#[inline]
fn le64(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap())
}

/// xxh64 state right before the tail of a `total_len`-byte input, given its leading
/// stripes (`stripes.len()` must be `(total_len / 32) * 32`).
fn state_before_tail(stripes: &[u8], total_len: usize) -> u64 {
    let mut h = if total_len >= 32 {
        let mut v = [P1.wrapping_add(P2), P2, 0u64, 0u64.wrapping_sub(P1)];
        for s in stripes.chunks_exact(32) {
            for (i, lane) in v.iter_mut().enumerate() {
                *lane = round(*lane, le64(&s[i * 8..]));
            }
        }
        let mut h = v[0]
            .rotate_left(1)
            .wrapping_add(v[1].rotate_left(7))
            .wrapping_add(v[2].rotate_left(12))
            .wrapping_add(v[3].rotate_left(18));
        for lane in v {
            h = merge_round(h, lane);
        }
        h
    } else {
        P5
    };
    h = h.wrapping_add(total_len as u64);
    h
}

/// The xxh64 state required right before the last bytes `tail` of an input (at most 31, all after its
/// last 32-byte stripe) for its hash to be `target`: the hash run backwards.
pub(super) fn need_before(target: u64, tail: &[u8]) -> u64 {
    let n8 = tail.len() / 8;
    let rem = &tail[n8 * 8..];
    let n4 = rem.len() / 4;
    let mut need = unavalanche(target);
    for &b in rem[n4 * 4..].iter().rev() {
        need = unstep1(need, b);
    }
    if n4 == 1 {
        need = unstep4(need, u32::from_le_bytes(rem[..4].try_into().unwrap()));
    }
    for i in (0..n8).rev() {
        need = unstep8(need, le64(&tail[i * 8..]));
    }
    need
}

/// The 8-byte chunk that takes the state `h` to `need` (`step8(h, k) == need`).
#[inline(always)]
pub(super) fn step8_input(h: u64, need: u64) -> u64 {
    let r = need.wrapping_sub(P4).wrapping_mul(P1_INV).rotate_right(27) ^ h;
    r.wrapping_mul(P1_INV).rotate_right(31).wrapping_mul(P2_INV)
}

/// `CHARSET` membership by byte.
pub(super) const CHARSET_OK: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0;
    while i < CHARSET.len() {
        t[CHARSET[i] as usize] = true;
        i += 1;
    }
    t
};

/// Every `CHARSET` byte is ASCII: a candidate with any high bit set is rejected at once.
const HIGH_BITS: u64 = 0x8080_8080_8080_8080;

/// The fixed part of a synthesis: the padded prefix (ending on a 32-byte boundary), the xxh64
/// state before the tail, and the state required right after the second free chunk with the
/// final step's `+P4`, `*P1` and rotation already undone.
pub(super) struct SynthSetup {
    pub(super) prefix: String,
    pub(super) h0: u64,
    pub(super) need_base: u64,
}

/// `dir_prefix` padded with the target's hex digits so it ends on a 32-byte boundary: the two free
/// chunks and the suffix then all sit in the invertible tail.
pub(super) fn padded_prefix(target: u64, dir_prefix: &str) -> String {
    let hex = format!("{target:016x}");
    let mut prefix = dir_prefix.to_string();
    let mut hi = 0usize;
    while (prefix.len() + 1) % 32 != 0 {
        prefix.push(hex.as_bytes()[hi % 16] as char);
        hi += 1;
    }
    prefix.push('/');
    prefix
}

pub(super) fn synth_setup(target: u64, dir_prefix: &str, suffix: &str) -> Result<SynthSetup> {
    if suffix.len() > 15 {
        bail!("suffix '{suffix}' is longer than 15 bytes");
    }
    if dir_prefix.bytes().any(|b| b.is_ascii_uppercase()) || suffix.bytes().any(|b| b.is_ascii_uppercase()) {
        bail!("prefix and suffix must be lowercase (the engine lowercases before hashing)");
    }

    let prefix = padded_prefix(target, dir_prefix);
    let total_len = prefix.len() + 16 + suffix.len();
    debug_assert_eq!(prefix.len() % 32, 0);
    debug_assert_eq!(total_len / 32 * 32, prefix.len());

    let h0 = state_before_tail(prefix.as_bytes(), total_len);

    let need = need_before(target, suffix.as_bytes());
    // `need` is now the state required right after the second free chunk.
    let need_base = need.wrapping_sub(P4).wrapping_mul(P1_INV).rotate_right(27);
    Ok(SynthSetup { prefix, h0, need_base })
}

/// The second free chunk that completes `first` (`step8(step8(h0, first), k2) == need`).
#[inline(always)]
pub(super) fn solve_second(h0: u64, need_base: u64, first: u64) -> u64 {
    let h1 = step8(h0, first);
    // step8(h1, k2) == need  <=>  round(0, k2) == need_base ^ h1
    (need_base ^ h1).wrapping_mul(P1_INV).rotate_right(31).wrapping_mul(P2_INV)
}

/// Assemble the path and check it (the hash assertion is kept as a safety net).
pub(super) fn finish(prefix: String, first: &[u8; 8], second: &[u8; 8], suffix: &str, target: u64) -> Result<String> {
    let mut out = prefix;
    out.reserve(16 + suffix.len());
    out.push_str(std::str::from_utf8(first).unwrap());
    out.push_str(std::str::from_utf8(second).unwrap());
    out.push_str(suffix);
    if xxh64(out.as_bytes(), 0) != target {
        bail!("internal error: synthesized path does not hash to {target:016x}");
    }
    Ok(out)
}

/// Build `<dir_prefix><hex>/<16 solved chars><suffix>` with `xxh64 == target`.
///
/// `dir_prefix` and `suffix` must already be lowercase; `suffix` is at most 15 bytes
/// (e.g. `.tex`, `.dds`). The result is deterministic for a given input.
pub fn synthesize_path(target: u64, dir_prefix: &str, suffix: &str) -> Result<String> {
    let SynthSetup { prefix, h0, need_base } = synth_setup(target, dir_prefix, suffix)?;

    // First chunks are visited in counter order 0, 1, 2, ... with the counter's base-37 digits,
    // least significant first (byte i of the chunk is CHARSET[digit i]). The chunk stays in a
    // register (`hi | byte 0`): byte 0 runs through CHARSET in the inner loop, whose tries are
    // independent; bytes 1..8 are an odometer bumped once per 37 tries. No division, and no
    // byte store reloaded as a u64 (a store-forwarding stall on every try).
    let mut digits = [0u8; 8]; // digits[1..8]; digit 0 is the inner loop
    let mut hi = u64::from_le_bytes([CHARSET[0]; 8]) & !0xff;
    loop {
        for &c0 in CHARSET {
            let k1 = hi | c0 as u64;
            let k2 = solve_second(h0, need_base, k1);
            // 255 random candidates in 256 have a non-ASCII byte: one AND rejects them.
            if k2 & HIGH_BITS == 0 {
                let second = k2.to_le_bytes();
                if second.iter().all(|&b| CHARSET_OK[b as usize]) {
                    return finish(prefix, &k1.to_le_bytes(), &second, suffix, target);
                }
            }
        }
        let mut i = 1;
        loop {
            let shift = 8 * i as u32;
            let d = digits[i] + 1;
            let (d, carry) = if (d as usize) < CHARSET.len() { (d, false) } else { (0, true) };
            digits[i] = d;
            hi = (hi & !(0xff << shift)) | (CHARSET[d as usize] as u64) << shift;
            if !carry {
                break;
            }
            i += 1;
            if i == digits.len() {
                // All 37^8 first chunks tried (never happens in practice).
                bail!("no path found for {target:016x}");
            }
        }
    }
}
