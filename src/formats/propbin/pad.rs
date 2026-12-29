//! Bringing a BIN to an exact size with padding objects.

use super::*;
use crate::formats::u32_at;
use anyhow::{bail, Result};
use std::collections::HashSet;
use xxhash_rust::xxh64::xxh64;

/// Class and property of a padding object. The game knows neither, and ignores the object.
pub(super) const DUMMY_CLASS_HASH: u32 = 0x45CD_899F;
const DUMMY_FIELD_HASH: u32 = 0xECF1_C6BC;
/// Longest string one padding object holds.
pub const DUMMY_STRING_MAX: usize = 65_500;
/// Bytes of a padding object with an empty string: 4 (class table) + 4 (object length) + 4 (path hash)
/// + 2 (property count) + 4 (property hash) + 1 (kind) + 2 (string length).
pub const DUMMY_OVERHEAD: usize = 21;

/// Path hash of padding object `salt` of the BIN padded with `key`.
fn dummy_path_hash(key: u64, salt: u64) -> u32 {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&key.to_le_bytes());
    b[8..].copy_from_slice(&salt.to_le_bytes());
    xxh64(&b, 0x7F9A_0001) as u32
}

impl PropBin {
    /// Append a padding object with a string of `string_len` bytes. Its path hash comes from `key` and
    /// `index` and is never that of an object of the BIN. BINs that may be loaded together get different
    /// keys (`slotprep::prop_pad_key` of the slot), so that their padding objects do not share names.
    pub(super) fn append_dummy_keyed(&mut self, string_len: usize, key: u64, index: u32) -> Result<()> {
        if string_len > DUMMY_STRING_MAX {
            bail!("dummy string_len {string_len} > {DUMMY_STRING_MAX}");
        }
        let existing: HashSet<u32> = self.objects.iter().map(|b| u32_at(b, 0)).collect();
        let mut salt = index as u64;
        let mut ph = dummy_path_hash(key, salt);
        while existing.contains(&ph) || ph == 0 {
            salt += 1 << 32;
            ph = dummy_path_hash(key, salt);
        }
        let mut blob = Vec::with_capacity(13 + string_len);
        blob.extend_from_slice(&ph.to_le_bytes());
        blob.extend_from_slice(&1u16.to_le_bytes());
        blob.extend_from_slice(&DUMMY_FIELD_HASH.to_le_bytes());
        blob.push(KIND_STRING);
        blob.extend_from_slice(&(string_len as u16).to_le_bytes());
        blob.resize(blob.len() + string_len, b'a');

        self.objects.push(blob);
        self.classes.push(DUMMY_CLASS_HASH);
        Ok(())
    }
}

/// `raw_bin` with padding objects named from `key` (see [`PropBin::append_dummy_keyed`]), `target_size`
/// bytes in all.
pub fn pad_prop_exact(raw_bin: &[u8], target_size: usize, key: u64) -> Result<Vec<u8>> {
    if raw_bin.len() == target_size {
        return Ok(raw_bin.to_vec());
    }
    if raw_bin.len() > target_size {
        bail!("PROP ({} B) exceeds slot target_size ({target_size} B)", raw_bin.len());
    }
    let mut pb = PropBin::parse(raw_bin)?;
    let cur_len = pb.to_bytes().len();
    if cur_len > target_size {
        bail!("re-serialized PROP ({cur_len} B) > target_size ({target_size} B)");
    }
    let need = target_size - cur_len;
    if need == 0 {
        return Ok(pb.to_bytes());
    }
    if need < DUMMY_OVERHEAD {
        bail!("PROP gap ({need} B) is smaller than 1 dummy object overhead ({DUMMY_OVERHEAD} B)");
    }

    let max_per = DUMMY_OVERHEAD + DUMMY_STRING_MAX;
    let k = need.div_ceil(max_per);
    if need < k * DUMMY_OVERHEAD {
        bail!("cannot partition PROP padding gap ({need} B)");
    }
    let mut rem = need - k * DUMMY_OVERHEAD;
    for i in 0..k {
        let slen = rem.min(DUMMY_STRING_MAX);
        rem -= slen;
        pb.append_dummy_keyed(slen, key, i as u32)?;
    }

    let out = pb.to_bytes();
    if out.len() != target_size {
        bail!("pad_prop_exact size mismatch: got {}, want {target_size}", out.len());
    }
    PropBin::parse(&out)?;
    Ok(out)
}
