//! Per-file override engine.
//!
//! A mod is a set of overrides `(wad, path_hash) -> bytes`. Each one is placed on its own merits:
//!
//! 1. **Resolve** the stock WAD through `GameIndex` (never a WAD listed in
//!    [`PlanEnv::excluded_wads`], i.e. a WAD whose on-disk content is a mounted container). A mod
//!    may target another locale's WAD (`ahri.en_us.wad.client` on a `fr_FR` client): it is mapped
//!    to the installed locale's WAD. Current clients store localized files under the same paths in
//!    every locale WAD (VO lives under `/vo/en_us/` inside `Ahri.fr_FR.wad.client`), so the path hash
//!    is tried as-is first; only when it is absent and the path is known are its locale directory
//!    segments swapped (`/en_us/` <-> installed locale). Files mapped this way are counted in a warning.
//! 2. **In place**: an override of an existing stock entry that fits its own slot (`fit::fit_slot`,
//!    measured at zstd level 3, retried at higher levels when only the compressed size is short) is
//!    written over that slot.
//! 3. **Relocate**: anything else (too big, slot type the aligner cannot rewrite such as
//!    subchunked type-4 entries, or a path the stock WAD does not have) goes into a container slot
//!    (any free slot: slots are universal, see `pack`), and EVERY BIN that references it is rewritten
//!    to a synthesized path whose hash is the slot (`pathsynth`, keeping the extension of the name
//!    the BIN used; `KIND_FILE` references get the slot hash): what names it is searched in every
//!    BIN and every path-naming file of every WAD mounted in a played game mode
//!    ([`PlanEnv::searched`], `GameIndex::bins_referencing` / `files_naming`), and which of those
//!    must follow the move is the rule of [`roles`] (load conditions and mount order); the
//!    mod's own BINs always do. A reference only counts when `PropBin::rewrite_paths` really
//!    rewrites it (checked with a trial rewrite), so implicit references (`2x_` variants, sibling
//!    banks) never count. A BIN that must follow but cannot (one that cannot be parsed, a reference
//!    in a form the rewriter does not change) makes the relocation impossible: refused with the
//!    reason. A file that is relocated but named by no BIN that could load it is skipped with a
//!    warning (see [`OverridePlan::inert`], [`OverridePlan::unreferenced`] and
//!    [`OverridePlan::not_loaded`]). Files that fit their slot are written in place, referenced or
//!    not. A relocated Wwise bank gets the ID of its new name: the mod's banks that load it by ID are
//!    remapped when written ([`bank_id_map`]); a stock bank that does makes the relocation impossible
//!    (refused).
//! 4. **BINs with a stock slot** (mod BINs overriding stock BINs, and stock BINs pulled in because
//!    they reference relocated files) are rewritten with the final redirect table, then written in
//!    place when they fit, else hosted in a container slot with a PROP stub (one dependency link) in
//!    their stock slot, so whatever references them by path keeps working. A BIN whose stock slot
//!    cannot hold any PROP (type 0 or type 4) is relocated like any other file, which pulls in its
//!    own referrers; [`plan`] iterates until no new file needs relocating.
//! 5. **Startup files** (`boot`): the startup WAD is read before any container is mounted, so a file it
//!    shares with the UI WAD goes over both copies, and one too large for its slot goes to the slot of
//!    another file the mod replaces there, which the startup BINs then name.
//! 6. **Strict**: nothing is dropped silently or transformed lossily, except by the resize fallback
//!    the caller asks for ([`PlanEnv::allow_resize`]). Files the engine cannot place are listed in
//!    [`OverridePlan::unplaceable`] with the reason.
//!
//! # API (three steps, usable by any applier)
//! - [`plan`]: pure planning from the stock game (reads WADs, writes nothing): what goes in place,
//!   what needs container slots, which stock BINs get rewritten.
//! - [`assign_with_shaders`]: slot assignment in ONE container, restricted to the slots a caller
//!   allows (so a caller can share its container: mark its own slots unusable). Computes the final
//!   redirect table, the exact rewritten BIN bytes and decides in place vs hosted for BINs.
//! - [`finalize_container`] / [`finalize_stock`]: exact aligned bytes for every container slot and
//!   every stock slot written (in-place files, in-place BINs, stubs).
//!
//! The rules other appliers share are here too: [`relocation_referrers_many`], [`shared_chunks`],
//! [`bank_id_blockers`].

use crate::files::norm_path;
use crate::formats::wad::is_locale_segment;

mod banks;
mod boot;
mod chunks;
mod env;
mod files;
mod finalize;
mod fits;
mod given;
mod planner;
mod referrers;
mod resolve;
mod roles;
mod slots;
mod warnings;

pub use banks::{bank_id, bank_id_blockers, bank_id_map, referencing_banks, with_bank_refs, BankReferrers};
pub use chunks::{shared_chunks, ChunkWrite, SharedChunks};
pub use env::{OverrideInput, PlanEnv};
pub use files::{OverridePlan, Placement, PlannedFile};
pub use finalize::{finalize_container, finalize_stock};
pub use fits::{copy_in_place, in_place_fit_grown};
pub use given::{Given, Stored};
pub use planner::plan;
pub use referrers::{relocation_referrers_many, RelocationReferrers};
pub use slots::{assign_with_shaders, AssignFailure, AssignOptions, AssignedSlot, BinPlacement, SlotAssignment};
pub use warnings::{copies_warning, kept_original_warning, too_big_for_catalog};

/// A file of the install: the Game-relative path of its WAD ([`norm_path`]) and its path hash.
type FileKey = (String, u64);

/// Riot's reference locale: BIN strings and current localized WADs name localized files with an
/// `en_us` directory segment whatever the client locale.
const REFERENCE_LOCALE: &str = "en_us";

fn wad_file_name(rel: &str) -> String {
    let n = norm_path(rel);
    n.rsplit('/').next().unwrap_or(&n).to_string()
}

/// How messages name a file: `<wad file>:<path or hash>`.
fn label_of(wad_rel: &str, path: Option<&str>, hash: u64) -> String {
    match path {
        Some(p) => format!("{}:{p}", wad_file_name(wad_rel)),
        None => format!("{}:{hash:016x}", wad_file_name(wad_rel)),
    }
}

/// `v` sorted, each value once.
fn unique<T: Ord>(mut v: Vec<T>) -> Vec<T> {
    v.sort_unstable();
    v.dedup();
    v
}

/// The first `n` of `items`, and how many more there are.
fn shown<S: AsRef<str>>(items: &[S], n: usize, separator: &str) -> String {
    let mut s = items.iter().take(n).map(AsRef::as_ref).collect::<Vec<_>>().join(separator);
    if items.len() > n {
        s.push_str(&format!(" (+{} more)", items.len() - n));
    }
    s
}

/// Every variant of `path` with each `ll_cc` directory segment replaced by one of `locales`
/// (lowercase), excluding `path` itself.
fn locale_variants(path: &str, locales: &[&str]) -> Vec<String> {
    let segs: Vec<&str> = path.split('/').collect();
    let mut out: Vec<String> = Vec::new();
    for (i, s) in segs.iter().enumerate() {
        if i + 1 == segs.len() || !is_locale_segment(s) {
            continue;
        }
        for l in locales.iter().filter(|l| !l.eq_ignore_ascii_case(s)) {
            let low = l.to_ascii_lowercase();
            let mut v = segs.clone();
            v[i] = &low;
            let v = v.join("/");
            if !out.contains(&v) {
                out.push(v);
            }
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
