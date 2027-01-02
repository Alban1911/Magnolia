//! Building the final container and stock writes of a plan.

use super::banks::with_bank_refs;
use super::{BinPlacement, OverridePlan, Placement, PlannedFile, SlotAssignment};
use crate::formats::wad::{self, TocEntry};
use crate::packing::fit::PayloadKind;
use crate::packing::slotprep::{pad_to_size, prepare_for_slot, prepare_for_slot_at_level, prop_pad_key};
use crate::packing::stub::stub_for;
use crate::packing::xxh3_align::{align_raw_slot, align_zstd_slot};
use anyhow::{anyhow, bail, Context, Result};
use rayon::prelude::*;
use std::borrow::Cow;

/// One aligned chunk for a container slot.
#[derive(Debug, Clone)]
pub struct ContainerWrite {
    /// Index into [`SlotAssignment::slots`].
    pub slot: usize,
    /// Slot TOC entry in the container (offset, sizes, checksum).
    pub entry: TocEntry,
    /// Exact stored bytes (`entry.csz` long, slot checksum).
    pub bytes: Vec<u8>,
}

/// One aligned chunk for a stock slot.
#[derive(Debug, Clone)]
pub struct StockWrite {
    /// Game-relative WAD path.
    pub wad_rel: String,
    /// Stock slot.
    pub entry: TocEntry,
    /// Exact stored bytes (`entry.csz` long, slot checksum).
    pub bytes: Vec<u8>,
    /// What the slot now holds (`in-place: <label>`, or the hosted path for a stub).
    pub link: String,
}

/// `prepare_for_slot` for a file kept in its own slot: a bank whose path is unknown keeps its own
/// bank ID (slotprep would retarget it to the slot path's stem, which we cannot name). The zstd
/// aligner starts at `min_level`, the level the fit was measured at (`prepare_for_slot_at_level`).
fn prepare_own_slot(
    data: &[u8],
    kind: PayloadKind,
    entry: &TocEntry,
    path: Option<&str>,
    min_level: i32,
) -> Result<Vec<u8>> {
    if kind != PayloadKind::Bank || path.is_some() {
        return prepare_for_slot_at_level(data, kind, entry, path.unwrap_or(""), min_level);
    }
    match entry.typ {
        wad::TYPE_ZSTD => {
            let padded = pad_to_size(data, kind, entry.usz as usize, prop_pad_key(entry.path_hash))?;
            align_zstd_slot(&padded, entry.csz as usize, entry.checksum)
        }
        wad::TYPE_RAW => align_raw_slot(data, entry.usz as usize, entry.checksum),
        t => bail!("unsupported slot storage type {t}"),
    }
}

/// Exact aligned bytes for every container slot of `asg`. `slot_entry(slot_hash)` returns the
/// slot's TOC entry in the (downloaded) container.
pub fn finalize_container(
    plan: &OverridePlan,
    asg: &SlotAssignment,
    slot_entry: &(dyn Fn(u64) -> Option<TocEntry> + Sync),
) -> Result<Vec<ContainerWrite>> {
    asg.slots
        .par_iter()
        .enumerate()
        .map(|(si, s)| {
            let entry = slot_entry(s.slot_hash)
                .ok_or_else(|| anyhow!("slot {} missing from container {}", s.slot_path, asg.container_id))?;
            let first = s.files[0];
            let f = &plan.files[first];
            let payload: &[u8] = if f.is_bin() {
                &asg.bin_bytes.get(&first).ok_or_else(|| anyhow!("no rewritten bytes for {}", f.label))?.0
            } else {
                &f.data
            };
            let kind = PayloadKind::detect(payload);
            let payload = with_bank_refs(payload, &asg.bank_ids);
            // The synthesized name: a bank's ID comes from the stem BINs use for it.
            let bytes = prepare_for_slot(&payload, kind, &entry, &s.ref_path).with_context(|| {
                format!("preparing {} for container slot {} ({})", f.label, s.slot_path, s.ref_path)
            })?;
            Ok(ContainerWrite { slot: si, entry, bytes })
        })
        .collect()
}

/// Exact aligned bytes for every stock slot the plan writes: in-place files, in-place BINs and
/// stubs of hosted BINs.
pub fn finalize_stock(plan: &OverridePlan, asg: Option<&SlotAssignment>) -> Result<Vec<StockWrite>> {
    let in_stock = plan.files.iter().enumerate().filter(|(_, f)| !f.is_relocated());
    // A copy is never a BIN, the only kind looked up by its index.
    let jobs: Vec<(usize, &PlannedFile)> = in_stock.chain(plan.copies.iter().map(|f| (usize::MAX, f))).collect();
    jobs.par_iter()
        .map(|&(i, f)| {
            let write = |entry: &TocEntry, bytes: Vec<u8>, link: String| StockWrite {
                wad_rel: f.wad_rel.clone(),
                entry: *entry,
                bytes,
                link,
            };
            let entry = match &f.placement {
                Placement::InPlace { entry, level } => {
                    let data = match asg {
                        Some(a) => with_bank_refs(&f.data, &a.bank_ids),
                        None => Cow::Borrowed(f.data.as_ref()),
                    };
                    let bytes = prepare_own_slot(&data, f.kind, entry, f.path.as_deref(), *level)
                        .with_context(|| format!("writing {} in place", f.label))?;
                    return Ok(write(entry, bytes, format!("in-place: {}", f.label)));
                }
                Placement::AtStockSlot { entry } => entry,
                Placement::Relocated { .. } => unreachable!(),
            };
            let asg = asg.ok_or_else(|| anyhow!("{} needs a slot assignment", f.label))?;
            let path = f.path.as_deref().unwrap_or("");
            match asg.bins.get(&i) {
                Some(BinPlacement::InPlace { stored: Some(bytes), .. }) => {
                    Ok(write(entry, bytes.to_vec(), format!("in-place: {}", f.label)))
                }
                Some(BinPlacement::InPlace { level, .. }) => {
                    let bin = &asg.bin_bytes[&i].0;
                    let bytes = prepare_for_slot_at_level(bin, PayloadKind::Prop, entry, path, *level)
                        .with_context(|| format!("writing rewritten BIN {} in place", f.label))?;
                    Ok(write(entry, bytes, format!("in-place: {}", f.label)))
                }
                Some(BinPlacement::Hosted { slot }) => {
                    let host = &asg.slots[*slot].ref_path;
                    let stub = stub_for(host, entry, &f.data);
                    let bytes = prepare_for_slot(&stub, PayloadKind::Prop, entry, path)
                        .with_context(|| format!("writing the stub of {} -> {host}", f.label))?;
                    Ok(write(entry, bytes, host.clone()))
                }
                None => bail!("no placement decided for BIN {}", f.label),
            }
        })
        .collect()
}
