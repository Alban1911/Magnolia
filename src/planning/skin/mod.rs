//! Placement planner for one champion skin (input: [`crate::planning::asset::analyze_skin`]).
//!
//! Per claimed file:
//! 1. it overrides a stock entry and fits that slot ([`fit::fit`]) -> written there in place, no
//!    container slot, no redirect (a file identical to the stock entry is left alone);
//! 2. otherwise it is relocated into a container slot ([`pack`](crate::packing::pack::pack)) and EVERY
//!    BIN that references it is rewritten: the mod's claimed BINs and the champion's stock BINs
//!    ([`GameIndex::bins_referencing`]). References become synthesized paths whose hash is the slot
//!    (`pathsynth`, keeping the extension of the name the BIN used; `KIND_FILE` fields get the slot
//!    hash), so any free slot of any valid container can hold any file, and files with the same content
//!    share one slot.
//!
//! A BIN (mod or rewritten stock) is itself written in place when it fits its own stock slot; otherwise
//! it is hosted in a container slot and its stock slot gets a one-dependency stub ([`build_stub_bin`])
//! linking a synthesized `.bin` path, so nothing that references it changes. The chosen skin BIN's own
//! slot is the user's stock `skin{skin_id}.bin`. The skin BIN of a companion whose slot has no room for
//! even a stub is loaded another way (`around`).
//!
//! Where the containers are mounted is not this module's business: [`SkinItems`] is what the skin
//! writes whatever the containers, and [`SkinItems::plan_in`] places it in the slots of a
//! [`PoolView`], which the stack solver reserved in the containers the whole stack shares.

use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{build_stub_bin, is_prop_like};
use crate::formats::wad::TocEntry;
use crate::game::index::GameIndex;
use crate::game::livecheck::LiveEnv;
use crate::packing::fit::{self, bin_growth_upper_bound, PayloadSize, SlotDims};
use crate::packing::pack::PackItem;
use crate::packing::pathsynth::{content_suffix, ref_suffix, RedirectJob, SlotRedirects, MAX_SYNTH_LEN};
use crate::packing::slotprep::{aligns, raw_slot_ok};
use crate::planning::asset::{unhandled_message, BinRefsInfo, SkinAnalysis, SkinFile, StockSlot};
use crate::planning::overrides::{kept_original_warning, relocation_referrers_many, PlanEnv, RelocationReferrers};
use crate::planning::own_shader::ShaderHosts;
use crate::planning::stack_solver::pool::{part_key, PoolItem, SizeRefusal};
use crate::planning::stack_solver::view::{BinSplit, PoolView};
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

mod around;
mod host;
mod items;
mod model;
mod place;
mod split;

pub use items::SkinItems;
use model::*;

/// Bytes to write somewhere.
#[derive(Debug, Clone)]
pub enum Payload {
    /// A mod entry's bytes (index into `LoadedMod::entries`).
    Mod(usize),
    /// Prepared bytes (rewritten BIN, stub).
    Bytes(Arc<Vec<u8>>),
}

impl Payload {
    /// The bytes.
    pub fn bytes<'a>(&'a self, loaded: &'a LoadedMod) -> &'a [u8] {
        match self {
            Payload::Mod(i) => &loaded.entries[*i].data,
            Payload::Bytes(b) => b,
        }
    }
}

/// One container slot to fill.
#[derive(Debug, Clone)]
pub struct SlotFill {
    /// Key of the payload in the pool ([`PoolItem::key`]).
    pub key: u64,
    /// Catalog slot path (logs only).
    pub slot_path: String,
    /// Slot path hash.
    pub slot_hash: u64,
    /// The synthesized path BINs use for this slot (hash = `slot_hash`); handed to slot
    /// preparation (a bank's ID comes from its stem). Set when the plan is finished.
    pub ref_path: String,
    /// What goes there.
    pub payload: Payload,
    /// Human label of the payload.
    pub label: String,
    /// BIN references rewritten in the payload (reporting).
    pub refs_rewritten: usize,
    /// Lowest zstd level it is known to fit the slot at (saves slot preparation doomed tries).
    pub min_level: i32,
}

/// What a stock write is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    /// A mod file (or mod BIN) written over the stock entry it overrides.
    InPlace,
    /// A stock BIN rewritten for relocated files, written back in place.
    RewrittenStock,
    /// A stub linking the stock BIN slot to its hosted (container) version.
    Stub,
}

/// One stock entry written.
#[derive(Debug, Clone)]
pub struct StockWrite {
    /// Game-relative WAD path.
    pub wad_rel: String,
    /// The stock entry (slot) written.
    pub entry: TocEntry,
    /// Content (before slot preparation).
    pub payload: Payload,
    /// Path handed to slot preparation (a bank keeps the ID of its own path).
    pub slot_path: String,
    /// Kind.
    pub kind: WriteKind,
    /// Human label.
    pub label: String,
    /// Recorded in the backup: the path a stub links to, else the label.
    pub link: String,
    /// zstd level the slot aligner starts at (`slotprep::prepare_for_slot_at_level`): the level
    /// the payload was found to fit at ([`fit::MEASURE_LEVEL`] when nothing tighter was needed),
    /// so the apply skips compressions already known to be too large.
    pub min_level: i32,
}

/// A complete placement of one skin.
#[derive(Debug, Clone)]
pub struct SkinPlan {
    /// Container slots filled.
    pub fills: Vec<SlotFill>,
    /// Every stock entry written (in place, rewritten stock BINs, stubs).
    pub stock_writes: Vec<StockWrite>,
    /// Every payload that needs a container slot, for the solver (a split BIN as a whole).
    pub items: Vec<PoolItem>,
    /// The BINs that were split.
    pub splits: Vec<BinSplit>,
    /// Custom shader host assignments `(orig objectPath lower, host objectPath)` rewritten in this skin's BINs.
    pub shaders_used: ShaderHosts,
    /// Notes for the user.
    pub warnings: Vec<String>,
    /// Mod files relocated into containers.
    pub relocated: usize,
    /// Every path hash a BIN may have named those by: no BIN written names them any more.
    pub moved: HashSet<u64>,
    /// Claimed files identical to the stock entry they override (nothing written).
    pub unchanged: usize,
}

/// What the planner works on.
pub struct PlanInput<'a> {
    /// The skin analysis.
    pub an: &'a SkinAnalysis,
    /// The mod (bytes).
    pub loaded: &'a LoadedMod,
    /// The install.
    pub index: &'a GameIndex,
    /// Locale and WADs without their stock content.
    pub live: &'a LiveEnv<'a>,
    /// Extra BIN redirects (remapped stale dependencies): path hash -> new path.
    pub extra_redirects: &'a HashMap<u64, String>,
}

impl PlanInput<'_> {
    fn label(&self, h: u64) -> String {
        self.an.name_of(h)
    }
}

#[cfg(test)]
mod tests;
