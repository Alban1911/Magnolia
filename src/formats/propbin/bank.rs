//! Wwise sound banks (`.bnk`): padding, and the ids by which banks name each other.

use crate::formats::u32_at;
use anyhow::{bail, Result};
use std::collections::HashMap;

/// Wwise 32-bit FNV-1 hash (multiply THEN XOR) of lowercase bank stem.
pub fn wwise_hash(text: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in text.to_ascii_lowercase().as_bytes() {
        h = h.wrapping_mul(16777619) ^ (*b as u32);
    }
    h
}

/// Pad a Wwise `.bnk` (`BKHD`) to exact `target_size` bytes by extending the BKHD chunk with zeros
/// (used before compressing into a `type 3` zstd slot).
pub fn pad_bnk_exact(raw_bnk: &[u8], target_size: usize) -> Result<Vec<u8>> {
    if raw_bnk.len() == target_size {
        return Ok(raw_bnk.to_vec());
    }
    if raw_bnk.len() > target_size {
        bail!("BNK ({} B) exceeds target_size ({target_size} B)", raw_bnk.len());
    }
    if raw_bnk.len() < 8 || &raw_bnk[..4] != b"BKHD" {
        bail!("invalid Wwise .bnk header (expected BKHD)");
    }
    let bkhd_size = u32_at(raw_bnk, 4) as usize;
    let bkhd_end = 8 + bkhd_size;
    if bkhd_end > raw_bnk.len() {
        bail!("truncated BKHD chunk ({bkhd_end} > {})", raw_bnk.len());
    }
    let need = target_size - raw_bnk.len();
    let mut out = Vec::with_capacity(target_size);
    out.extend_from_slice(b"BKHD");
    out.extend_from_slice(&((bkhd_size + need) as u32).to_le_bytes());
    out.extend_from_slice(&raw_bnk[8..bkhd_end]);
    out.resize(bkhd_end + need, 0u8);
    out.extend_from_slice(&raw_bnk[bkhd_end..]);
    if out.len() != target_size {
        bail!("BKHD padding produced {} B instead of {target_size} B", out.len());
    }
    Ok(out)
}

/// Retarget a Wwise `.bnk` (`_events.bnk` or `_audio.bnk`) when moved to a new slot path:
/// sets `BKHD` `dwSoundBankID` to `wwise_hash(new_stem)` and updates every `HIRC` Play action
/// that referenced the old ID. Play actions are located structurally
/// ([`play_action_bank_id_offset`]), which reads both the v134 (bank ID last) and the v144+
/// (bank ID then bank type) layouts. A Play action whose layout cannot be read but whose body
/// holds the old ID is refused rather than left pointing at the old bank. Input that is not a
/// sane `BKHD` bank is returned unchanged.
pub fn retarget_bnk(raw_bnk: &[u8], new_path: &str) -> Result<Vec<u8>> {
    if raw_bnk.len() < 16 || &raw_bnk[..4] != b"BKHD" {
        return Ok(raw_bnk.to_vec());
    }
    let bkhd_size = u32_at(raw_bnk, 4) as usize;
    if bkhd_size < 8 || 8 + bkhd_size > raw_bnk.len() {
        return Ok(raw_bnk.to_vec());
    }
    let fname = new_path.replace('\\', "/");
    let base = fname.rsplit('/').next().unwrap_or(&fname);
    let new_stem = base.strip_suffix(".bnk").unwrap_or(base).to_ascii_lowercase();
    let new_id = wwise_hash(&new_stem);
    let old_id = u32_at(raw_bnk, 12);
    if old_id == new_id {
        return Ok(raw_bnk.to_vec());
    }
    let old_bytes = old_id.to_le_bytes();
    let mut hits = Vec::new();
    let mut unreadable = 0usize;
    for_each_play_action(raw_bnk, |body, body_sz, off| match off {
        Some(o) => hits.push(o),
        None => {
            if raw_bnk[body..body + body_sz].windows(4).any(|w| w == old_bytes) {
                unreadable += 1;
            }
        }
    });
    if unreadable > 0 {
        bail!(
            "Wwise bank (BKHD version {}) has {unreadable} Play action(s) naming its own ID {old_id:#010x} in a layout that cannot be read; its bank ID cannot be moved to {new_stem}",
            u32_at(raw_bnk, 8)
        );
    }
    let mut bnk = raw_bnk.to_vec();
    bnk[12..16].copy_from_slice(&new_id.to_le_bytes());
    for off in hits {
        if bnk[off..off + 4] == old_bytes {
            bnk[off..off + 4].copy_from_slice(&new_id.to_le_bytes());
        }
    }
    Ok(bnk)
}

/// Offset of the `bankID` field of the HIRC object whose body is `bnk[body..body + body_sz]`,
/// if it is a Play action (`ulActionType` 0x0403). Layout (Wwise bank v134 and v145, stock WADs hold
/// both):
/// `u32 id, u16 type, u32 idExt, u8 idExt_4, u8 nProps + nProps*(u8) + nProps*(u32),
///  u8 nRanged + nRanged*(u8) + nRanged*(2*f32), u8 fadeCurve, u32 bankID [, u32 bankType (v144+)]`.
/// The field is located structurally and the trailing size must be exactly 0 or 4 bytes, so an
/// unexpected layout is skipped rather than patched at a guessed offset.
fn play_action_bank_id_offset(bnk: &[u8], body: usize, body_sz: usize) -> Option<usize> {
    let end = body.checked_add(body_sz)?;
    if end > bnk.len() || body_sz < 11 + 1 + 1 + 1 + 4 || bnk[body + 4..body + 6] != [0x03, 0x04] {
        return None;
    }
    let mut p = body + 11;
    p += 1 + bnk[p] as usize * 5;
    if p >= end {
        return None;
    }
    p += 1 + bnk[p] as usize * 9;
    p += 1; // fade curve
    match end.checked_sub(p + 4)? {
        0 | 4 => Some(p),
        _ => None,
    }
}

/// Visit every HIRC Play action (type-3 object whose action type is 0x0403) of a `BKHD` bank:
/// `f(body offset, body size, bank-ID offset if the layout could be read)`.
fn for_each_play_action(bnk: &[u8], mut f: impl FnMut(usize, usize, Option<usize>)) {
    if bnk.len() < 16 || &bnk[..4] != b"BKHD" {
        return;
    }
    let mut q = 0usize;
    while q + 8 <= bnk.len() {
        let sz = u32_at(bnk, q + 4) as usize;
        let Some(chunk_end) = (q + 8).checked_add(sz).filter(|&e| e <= bnk.len()) else {
            return;
        };
        if &bnk[q..q + 4] == b"HIRC" && sz >= 4 {
            let count = u32_at(bnk, q + 8) as usize;
            let mut p = q + 12;
            for _ in 0..count {
                if p + 5 > chunk_end {
                    break;
                }
                let obj_type = bnk[p];
                let body_sz = u32_at(bnk, p + 1) as usize;
                let body = p + 5;
                if body_sz > chunk_end - body {
                    break;
                }
                if obj_type == 3 && body_sz >= 6 && bnk[body + 4..body + 6] == [0x03, 0x04] {
                    f(body, body_sz, play_action_bank_id_offset(bnk, body, body_sz));
                }
                p = body + body_sz;
            }
        }
        q = chunk_end;
    }
}

/// Offset of the bank id of every Play action whose layout could be read.
fn play_bank_refs(bnk: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    for_each_play_action(bnk, |_, _, off| out.extend(off));
    out
}

/// Bank IDs referenced by the HIRC Play actions of a Wwise `.bnk`, one per Play action, in file
/// order (a bank's own ID shows up here too).
///
/// In stock champion WADs every `_events.bnk` Play action names the bank's own ID and `_audio.bnk` has
/// no HIRC at all: no champion bank names its companion. Shared map banks (`Maps/Shipping/
/// Common.wad.client`) do name other banks.
pub fn bnk_referenced_bank_ids(raw: &[u8]) -> Vec<u32> {
    play_bank_refs(raw).into_iter().map(|off| u32_at(raw, off)).collect()
}

/// Remap the bank IDs referenced by HIRC Play actions per `id_map` (old ID -> new ID), for when
/// *other* banks were moved to new paths (a bank's ID is `wwise_hash` of its file stem). The
/// bank's own `BKHD` ID is not touched (use [`retarget_bnk`] for that). Handles both the v134
/// and the v145+ Play-action layouts. Non-bank input is returned unchanged.
pub fn retarget_bnk_refs(raw: &[u8], id_map: &HashMap<u32, u32>) -> Vec<u8> {
    let mut out = raw.to_vec();
    if id_map.is_empty() {
        return out;
    }
    for off in play_bank_refs(raw) {
        if let Some(new) = id_map.get(&u32_at(raw, off)) {
            out[off..off + 4].copy_from_slice(&new.to_le_bytes());
        }
    }
    out
}
