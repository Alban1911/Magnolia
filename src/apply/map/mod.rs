//! The map `game_data.yaml` part of a mod ([`MapPart`]), for any game-mode map WAD
//! (`Maps/Shipping/Map<N>…`).
//!
//! What the part places (`claim`, which `classify::split_mod` splits the mod with):
//! - every `game_data.yaml` target BIN, wherever the install holds it (located through
//!   the game index, mounted containers excluded). The edited BIN is written in place into its own
//!   stock slot when it fits. Otherwise it is split into an in-place *base* (the BIN
//!   minus some objects, plus one dependency link) and an *addon* BIN holding the moved objects,
//!   hosted in a container slot (replaceable mounts are loaded in every game, so whenever the map
//!   is) linked through a synthesized `.bin` path (see [`split::split_bin`] for why the moved objects
//!   still resolve);
//! - mod files overriding existing entries of map WADs (mapgeo, textures, …): written in place when
//!   they fit their own slot.
//!
//! Files of non-map WADs, new files and overrides too large for their slot belong to the mod's
//! file-override part (`classify::split_mod`), which relocates them. Edits that cannot be applied
//! fail the part (`GameDataReport::ensure_complete`).

use crate::files::norm_path;
use crate::formats::propbin::PropBin;
use crate::formats::wad::TocEntry;
use crate::packing::fit::{PayloadKind, SlotDims};
use crate::packing::slotprep::prepare_for_slot;
use anyhow::{Context, Result};
use std::borrow::Cow;

mod bake;
mod claim;
mod edit_context;
mod part;
mod plan;
mod split;

pub(crate) use bake::{bake, targets_name};
pub(crate) use claim::map_claim;
pub(crate) use part::MapPart;

/// A stock WAD entry the part overwrites: its WAD, TOC entry, and every path hash of that WAD whose
/// stored data is the same chunk (same offset), all of which the write changes.
#[derive(Debug, Clone)]
struct StockTarget {
    /// Game-relative path, original case.
    wad_rel: String,
    entry: TocEntry,
    /// Path hashes sharing the chunk (includes `entry.path_hash`), sorted.
    aliases: Vec<u64>,
}

impl StockTarget {
    fn key(&self) -> (String, u32) {
        (norm_path(&self.wad_rel), self.entry.off)
    }

    fn slot_dims(&self) -> SlotDims {
        SlotDims::from(&self.entry)
    }
}

/// A payload written in place into its own stock slot.
struct InPlaceWrite<'a> {
    target: StockTarget,
    label: String,
    payload: Cow<'a, [u8]>,
    /// The slot bytes, when the plan already had to align them to prove the fit.
    aligned: Option<Vec<u8>>,
}

impl InPlaceWrite<'_> {
    /// Exact slot bytes (`target.entry.csz` long, slot checksum kept).
    fn slot_bytes(&self) -> Result<Vec<u8>> {
        match &self.aligned {
            Some(b) => Ok(b.clone()),
            None => {
                prepare_for_slot(&self.payload, PayloadKind::detect(&self.payload), &self.target.entry, &self.label)
                    .with_context(|| format!("aligning {} in place", self.label))
            }
        }
    }
}

/// An edited BIN too large for its slot: `base` stays in place (plus one dependency link to the
/// addon's host slot path), `addon` holds the moved objects.
struct SplitBin {
    target: StockTarget,
    label: String,
    base: PropBin,
    addon: Vec<u8>,
    moved: usize,
}

/// Everything the map part decides before its addons get slots.
struct MapPlan<'a> {
    /// Map label(s) of the WADs written, e.g. `Map11` or `Map11+Map12`.
    label: String,
    in_place: Vec<InPlaceWrite<'a>>,
    splits: Vec<SplitBin>,
    warnings: Vec<String>,
    /// Longest addon link the split bases were sized for (see [`split::addon_link_len`]).
    dep_bound: usize,
}

impl MapPlan<'_> {
    /// Every stock entry written in place (a split's base included), with its chunk aliases.
    fn stock_writes(&self) -> Vec<(String, u64)> {
        let mut out: Vec<(String, u64)> = self
            .in_place
            .iter()
            .map(|w| &w.target)
            .chain(self.splits.iter().map(|s| &s.target))
            .flat_map(|t| t.aliases.iter().map(move |&h| (norm_path(&t.wad_rel), h)))
            .collect();
        out.sort();
        out.dedup();
        out
    }
}

#[cfg(test)]
mod tests;
