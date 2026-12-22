//! Wwise file packages (`.wpk`): clips several records carry are stored once.
//!
//! Layout (version 1, the only one in the game): `"r3d2", u32 1, u32 count`, `count` `u32`
//! record offsets, then the records (`u32 data offset, u32 data length, u32 name length in UTF-16
//! units, name`, 8-byte aligned; the name is `<clip id>.wem`), then the clips, each at a multiple
//! of 8. A record names its clip by offset and length only, so records may name the same bytes.

use std::collections::{HashMap, HashSet};
use xxhash_rust::xxh3::xxh3_128;

/// Alignment of the clips (and records) of a WPK.
const ALIGN: usize = 8;

/// One record: where it is stored and the clip it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Record {
    /// Offset of the record (its first field is the clip's offset).
    at: usize,
    off: usize,
    len: usize,
}

/// The `u32` at offset `o`.
fn rd(d: &[u8], o: usize) -> Option<usize> {
    let b = d.get(o..o.checked_add(4)?)?;
    Some(u32::from_le_bytes(b.try_into().ok()?) as usize)
}

/// The records of a WPK and the end of its last record. `None` for anything that is not a
/// complete version 1 package with every clip inside the file and after the records.
fn records(d: &[u8]) -> Option<(Vec<Record>, usize)> {
    if d.get(..4)? != b"r3d2" || rd(d, 4)? != 1 {
        return None;
    }
    let count = rd(d, 8)?;
    let table_end = count.checked_mul(4)?.checked_add(12)?;
    if table_end > d.len() {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    let mut head_end = table_end;
    for i in 0..count {
        let at = rd(d, 12 + 4 * i)?;
        if at < table_end {
            return None;
        }
        let (off, len, name) = (rd(d, at)?, rd(d, at + 4)?, rd(d, at + 8)?);
        head_end = head_end.max(name.checked_mul(2)?.checked_add(at + 12)?);
        if off.checked_add(len)? > d.len() {
            return None;
        }
        out.push(Record { at, off, len });
    }
    (head_end <= d.len() && out.iter().all(|r| r.off >= head_end)).then_some((out, head_end))
}

/// Rewrite a WPK so that records with byte-identical clips point to one copy. The record table, the
/// records' order, names (clip IDs) and lengths stay as they are; only their data offsets change.
/// Clips stay in their order, 8-byte aligned. Bytes no record names are dropped. `None` when the
/// file is not a WPK this understands, or when nothing gets smaller.
pub fn share_duplicate_clips(d: &[u8]) -> Option<Vec<u8>> {
    let (recs, head_end) = records(d)?;
    // Clips of equal length are the only possible duplicates: nothing to hash for most packages.
    let clips: HashSet<(usize, usize)> = recs.iter().map(|r| (r.off, r.len)).collect();
    let mut lens = HashSet::new();
    if clips.iter().all(|&(_, len)| len == 0 || lens.insert(len)) {
        return None;
    }
    let mut by_offset = recs.clone();
    by_offset.sort_by_key(|r| r.off);

    let mut out = d[..head_end].to_vec();
    let mut placed: HashMap<(u128, usize), usize> = HashMap::new();
    for r in by_offset {
        let clip = &d[r.off..r.off + r.len];
        let at = *placed.entry((xxh3_128(clip), r.len)).or_insert_with(|| {
            out.resize(out.len().next_multiple_of(ALIGN), 0);
            let at = out.len();
            out.extend_from_slice(clip);
            at
        });
        out[r.at..r.at + 4].copy_from_slice(&u32::try_from(at).ok()?.to_le_bytes());
    }
    if out.len() >= d.len() {
        return None;
    }
    // Every record still names the same bytes.
    let (new, _) = records(&out)?;
    let same = new.len() == recs.len()
        && new
            .iter()
            .zip(&recs)
            .all(|(n, r)| n.at == r.at && n.len == r.len && out[n.off..n.off + n.len] == d[r.off..r.off + r.len]);
    same.then_some(out)
}

#[cfg(test)]
mod tests;
