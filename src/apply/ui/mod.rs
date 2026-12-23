//! The UI / HUD `game_data.yaml` part of a mod ([`UiPart`]): any target WAD, any locale, all of it or a
//! refusal. [`analyze`] decides everything that does not depend on the containers, [`place`] puts it in
//! the container slots the part is given:
//! 1. **Targets** (`targets`). Each `game_data.yaml` target BIN is edited in every installed WAD that
//!    holds it (WADs whose content is a mounted container are not stock and are skipped). A target
//!    found nowhere, or an edit that cannot be applied, is an error.
//! 2. **Mod files** (`claim`): those the edited targets reference, transitively through mod BINs. Every
//!    other mod file belongs to another part of the mod (`classify::split_mod`).
//! 3. **Placement, per file** (`analyze`, `place`):
//!    - a file overriding a stock path that fits its stock slots is written in place;
//!    - a BIN at a stock path (edited target, mod override) is written in place when it fits, else
//!      hosted in a container slot with a one-link stub in every WAD that holds it;
//!    - other files go to container slots, and every BIN that references them is rewritten. One that
//!      overrides a stock path also brings in the stock BINs referencing it (`rehost`), so that the
//!      override shows everywhere;
//!    - fonts that do not fit in place are hosted in a stock font slot nothing uses (`fonts`).
//! 4. **Containers**: a part that edits a BIN the client reads before the gameplay stage uses only
//!    containers mounted by then ([`part::needs_startup_mounts`]). Nothing is ever downscaled or
//!    dropped.

use crate::catalog::Catalog;
use crate::formats::mod_reader::ModEntry;
use crate::formats::wad::TocEntry;
use crate::game::index::GameIndex;
use crate::packing::fit::{PayloadKind, PayloadSize};
use anyhow::{Context, Result};

mod analyze;
mod claim;
mod fonts;
mod harvest;
mod part;
mod place;
mod rehost;
mod targets;

pub(crate) use harvest::forget_harvest;
pub(crate) use part::UiPart;
pub(crate) use targets::ui_claim;

/// What [`analyze::analyze`] needs besides the mod.
struct UiEnv<'a> {
    locale: &'a str,
    catalog: &'a Catalog,
    index: &'a GameIndex,
    /// Mounts other active mods replace: their content is not stock.
    other_mounts: &'a [String],
}

/// A stock WAD (Game-relative) that holds a file, with its entry there.
type Owner = (String, TocEntry);

/// The stock WADs that hold `hash`; `not_stock`: WADs left out.
fn stock_owners(index: &GameIndex, hash: u64, not_stock: &[&str]) -> Vec<Owner> {
    index
        .owners_of_excluding(hash, not_stock)
        .into_iter()
        .filter_map(|rel| Some((rel.to_string(), *index.toc(rel).ok()?.get(hash)?)))
        .collect()
}

/// The contents those WADs hold for `hash`, each with its owners. `what` names the file in errors.
fn stock_contents(index: &GameIndex, hash: u64, not_stock: &[&str], what: &str) -> Result<Vec<(Vec<u8>, Vec<Owner>)>> {
    let mut out: Vec<(Vec<u8>, Vec<Owner>)> = Vec::new();
    for (rel, e) in stock_owners(index, hash, not_stock) {
        let data = index.read_entry(&rel, &e).with_context(|| format!("reading {what} from {rel}"))?;
        match out.iter_mut().find(|(d, _)| *d == data) {
            Some((_, owners)) => owners.push((rel, e)),
            None => out.push((data, vec![(rel, e)])),
        }
    }
    Ok(out)
}

/// The WADs of `owners` in one line.
fn owner_list(owners: &[Owner], separator: &str) -> String {
    owners.iter().map(|(rel, _)| rel.as_str()).collect::<Vec<_>>().join(separator)
}

fn entry_label(e: &ModEntry) -> String {
    e.path_hint.clone().unwrap_or_else(|| format!("{:016x}", e.path_hash))
}

/// A BIN that keeps its stock path: written in place, or hosted in a container with a stub.
struct BinUnit {
    label: String,
    hash: u64,
    /// The stock WADs that hold this content.
    owners: Vec<Owner>,
    /// Content before path redirects (edited target, mod override or stock BIN).
    bytes: Vec<u8>,
    /// A stock BIN, only rewritten for the files that move.
    stock: bool,
}

/// A file whose final location the part decides.
struct FileUnit {
    label: String,
    hash: u64,
    data: Vec<u8>,
    kind: PayloadKind,
    size: PayloadSize,
    /// The stock WADs that hold the path this file overrides (none for a new path).
    stock_owners: Vec<Owner>,
}

#[cfg(test)]
mod tests;
