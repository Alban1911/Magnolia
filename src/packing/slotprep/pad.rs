//! What is stored for a payload in a slot, and exact-size padding by payload kind.

use super::mapgeo::pad_mapgeo_exact;
use crate::formats::propbin::{pad_bnk_exact, pad_prop_exact, retarget_bnk};
use crate::formats::textures::tex_to_dds;
use crate::packing::fit::{is_counted_anm, size_field_rule, PayloadKind};
use anyhow::{anyhow, bail, Context, Result};
use std::borrow::Cow;
use xxhash_rust::xxh64::xxh64;

/// The bytes that will actually be padded/stored for a slot of `usz` bytes at `slot_path`, and
/// their kind: banks are retargeted to the slot's file stem (`slot_path` is the name BINs use for
/// the slot: a synthesized path for relocated files), and a TEX that needs padding becomes DDS
/// (kind `Dds`). Everything else is returned unchanged.
pub fn slot_form<'a>(
    data: &'a [u8],
    kind: PayloadKind,
    usz: usize,
    slot_path: &str,
) -> Result<(Cow<'a, [u8]>, PayloadKind)> {
    match kind {
        PayloadKind::Bank => Ok((Cow::Owned(retarget_bnk(data, slot_path)?), kind)),
        PayloadKind::Tex if data.len() != usz => {
            let dds = tex_to_dds(data).with_context(|| {
                format!(
                    "TEX ({} B) needs padding to slot usz {usz} B, but cannot be converted to DDS \
                     (a padded TEX would be misread by the game)",
                    data.len()
                )
            })?;
            Ok((Cow::Owned(dds), PayloadKind::Dds))
        }
        _ => Ok((Cow::Borrowed(data), kind)),
    }
}

/// Key of the PROP padding objects written into the slot with path hash `slot_path_hash`
/// (see [`pad_prop_exact`]). BINs loaded together have different paths (a path
/// served by two mounted WADs loads from one of them only), so their padding objects get
/// different names whatever mod, part or caller wrote them; the same slot always gets the same
/// bytes, so a probe ([`super::aligns`]) and the real write agree.
pub fn prop_pad_key(slot_path_hash: u64) -> u64 {
    xxh64(&slot_path_hash.to_le_bytes(), 0x4D41_474E_5041_4421)
}

/// Pad an already slot-formed payload (see [`slot_form`]) to exactly `usz` bytes with the
/// kind's padding rule. `pad_key` names the PROP dummy objects ([`prop_pad_key`] of the slot).
pub fn pad_to_size(data: &[u8], kind: PayloadKind, usz: usize, pad_key: u64) -> Result<Vec<u8>> {
    if data.len() > usz {
        bail!("payload ({} B) exceeds slot usz ({usz} B)", data.len());
    }
    match kind {
        PayloadKind::Prop => pad_prop_exact(data, usz, pad_key),
        PayloadKind::Bank => pad_bnk_exact(data, usz),
        PayloadKind::MapGeo => pad_mapgeo_exact(data, usz),
        PayloadKind::Tex => {
            if data.len() == usz {
                Ok(data.to_vec())
            } else {
                bail!("refusing to pad a TEX ({} B -> {usz} B); convert it to DDS first", data.len())
            }
        }
        PayloadKind::Skl | PayloadKind::Anm => {
            let mut out = with_size_field(data, kind, usz)?;
            out.resize(usz, 0);
            Ok(out)
        }
        PayloadKind::Dds | PayloadKind::Generic => {
            let mut out = Vec::with_capacity(usz);
            out.extend_from_slice(data);
            out.resize(usz, 0);
            Ok(out)
        }
    }
}

/// `data` (an SKL or ANM) with its size field set for a padded length of `usz` (see
/// [`size_field_rule`]); unchanged when `usz` is its own length or it has no such field
/// ([`is_counted_anm`]). Refuses versions whose size rule is unknown.
pub(super) fn with_size_field(data: &[u8], kind: PayloadKind, usz: usize) -> Result<Vec<u8>> {
    if data.len() == usz || is_counted_anm(data) {
        return Ok(data.to_vec());
    }
    let Some((off, uncounted)) = size_field_rule(data) else {
        bail!("refusing to pad this {kind:?} version ({} B -> {usz} B): its size field rule is not known", data.len());
    };
    let v = u32::try_from(usz as u64 - uncounted)
        .map_err(|_| anyhow!("{kind:?} padded size {usz} does not fit a u32 size field"))?;
    let mut out = Vec::with_capacity(usz);
    out.extend_from_slice(data);
    out[off..off + 4].copy_from_slice(&v.to_le_bytes());
    Ok(out)
}
