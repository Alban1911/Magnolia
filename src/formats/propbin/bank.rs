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

/// Lowercase bank stem (`assets/x/Foo_events.bnk` -> `"foo_events"`): what Wwise hashes for
/// `dwSoundBankID` and stores in `STID` chunks.
pub fn bank_stem(path: &str) -> String {
    let fname = path.replace('\\', "/");
    let base = fname.rsplit('/').next().unwrap_or(&fname);
    base.strip_suffix(".bnk").unwrap_or(base).to_ascii_lowercase()
}

/// The new identity of a relocated Wwise sound bank: its bank ID (`wwise_hash(&stem)`) and its
/// lowercase file stem (written into `STID` chunks when present).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BankTarget {
    /// New `BKHD` `dwSoundBankID`.
    pub id: u32,
    /// Lowercase stem without `.bnk` (empty leaves existing `STID` string bytes untouched).
    pub stem: String,
}

impl BankTarget {
    /// Target implied by a relocated bank's reference path.
    pub fn from_path(path: &str) -> BankTarget {
        let stem = bank_stem(path);
        let id = wwise_hash(&stem);
        BankTarget { id, stem }
    }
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
    let new_stem = bank_stem(new_path);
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
/// `_audio.bnk` has no HIRC at all; most `_events.bnk` Play actions name the bank's own ID, while
/// some champion SFX event banks and shared map event banks play events from other banks by ID
/// (and list those external banks in their `STID` chunk).
pub fn bnk_referenced_bank_ids(raw: &[u8]) -> Vec<u32> {
    play_bank_refs(raw).into_iter().map(|off| u32_at(raw, off)).collect()
}

/// Parse a Wwise `STID` chunk body (`AKBKStringType_Bank`, type 1) into `(bank_id, name_bytes)`
/// entries. Returns `None` if the layout is not type 1 or does not end cleanly at `body.len()`.
fn parse_stid_body(body: &[u8]) -> Option<Vec<(u32, &[u8])>> {
    if body.len() < 8 || u32_at(body, 0) != 1 {
        return None;
    }
    let count = u32_at(body, 4) as usize;
    let mut p = 8usize;
    let mut entries = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        if p + 5 > body.len() {
            return None;
        }
        let sid = u32_at(body, p);
        let slen = body[p + 4] as usize;
        p += 5;
        let end = p.checked_add(slen)?;
        if end > body.len() {
            return None;
        }
        entries.push((sid, &body[p..end]));
        p = end;
    }
    (p == body.len()).then_some(entries)
}

/// `(bank_id, stem)` entries stored in the `STID` (string table ID) chunk(s) of a Wwise `.bnk`.
pub fn bnk_stid_entries(raw: &[u8]) -> Vec<(u32, String)> {
    if raw.len() < 16 || &raw[..4] != b"BKHD" {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut q = 0usize;
    while q + 8 <= raw.len() {
        let sz = u32_at(raw, q + 4) as usize;
        let Some(chunk_end) = (q + 8).checked_add(sz).filter(|&e| e <= raw.len()) else {
            break;
        };
        if &raw[q..q + 4] == b"STID" {
            if let Some(entries) = parse_stid_body(&raw[q + 8..chunk_end]) {
                out.extend(entries.into_iter().map(|(id, name)| (id, String::from_utf8_lossy(name).into_owned())));
            }
        }
        q = chunk_end;
    }
    out
}

/// Remap references to *other* banks moved to new paths (`old_id -> BankTarget`):
/// - updates every HIRC Play action whose bank ID is in `id_map` (excluding the bank's own `BKHD`
///   ID, which [`retarget_bnk`] updates), handling both the v134 and v145+ layouts;
/// - updates any matching `STID` (type-1 bank string table) entries with the new ID and stem name
///   (adjusting the `STID` chunk length when the stem length changes).
///
/// The bank's own `BKHD` ID and self-references are never touched. Non-bank input is returned
/// unchanged.
pub fn retarget_bnk_refs(raw: &[u8], id_map: &HashMap<u32, BankTarget>) -> Vec<u8> {
    if id_map.is_empty() || raw.len() < 16 || &raw[..4] != b"BKHD" {
        return raw.to_vec();
    }
    let own = u32_at(raw, 12);
    let mut out = raw.to_vec();
    for off in play_bank_refs(raw) {
        let old = u32_at(raw, off);
        if old != own {
            if let Some(target) = id_map.get(&old) {
                out[off..off + 4].copy_from_slice(&target.id.to_le_bytes());
            }
        }
    }
    // Check whether any STID chunk needs rewriting before rebuilding the chunk stream.
    let mut stid_changes = false;
    let mut q = 0usize;
    while q + 8 <= out.len() {
        let sz = u32_at(&out, q + 4) as usize;
        let Some(chunk_end) = (q + 8).checked_add(sz).filter(|&e| e <= out.len()) else {
            return out;
        };
        if &out[q..q + 4] == b"STID" {
            if let Some(entries) = parse_stid_body(&out[q + 8..chunk_end]) {
                if entries.iter().any(|(sid, _)| *sid != own && id_map.contains_key(sid)) {
                    stid_changes = true;
                    break;
                }
            }
        }
        q = chunk_end;
    }
    if !stid_changes {
        return out;
    }
    let mut rebuilt = Vec::with_capacity(out.len() + 32);
    let mut q = 0usize;
    while q + 8 <= out.len() {
        let sz = u32_at(&out, q + 4) as usize;
        let Some(chunk_end) = (q + 8).checked_add(sz).filter(|&e| e <= out.len()) else {
            rebuilt.extend_from_slice(&out[q..]);
            return rebuilt;
        };
        if &out[q..q + 4] == b"STID" {
            if let Some(entries) = parse_stid_body(&out[q + 8..chunk_end]) {
                if entries.iter().any(|(sid, _)| *sid != own && id_map.contains_key(sid)) {
                    let mut body = Vec::with_capacity(sz + 32);
                    body.extend_from_slice(&1u32.to_le_bytes());
                    body.extend_from_slice(&(entries.len() as u32).to_le_bytes());
                    for (sid, name) in entries {
                        let (new_id, new_name) = match id_map.get(&sid).filter(|_| sid != own) {
                            Some(t) if !t.stem.is_empty() && t.stem.len() <= u8::MAX as usize => {
                                (t.id, t.stem.as_bytes())
                            }
                            Some(t) => (t.id, name),
                            None => (sid, name),
                        };
                        body.extend_from_slice(&new_id.to_le_bytes());
                        body.push(new_name.len() as u8);
                        body.extend_from_slice(new_name);
                    }
                    rebuilt.extend_from_slice(b"STID");
                    rebuilt.extend_from_slice(&(body.len() as u32).to_le_bytes());
                    rebuilt.extend_from_slice(&body);
                    q = chunk_end;
                    continue;
                }
            }
        }
        rebuilt.extend_from_slice(&out[q..chunk_end]);
        q = chunk_end;
    }
    if q < out.len() {
        rebuilt.extend_from_slice(&out[q..]);
    }
    rebuilt
}
