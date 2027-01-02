//! The texts about files that are left out or keep showing the original: one per kind.

use super::{shown, wad_file_name, OverridePlan, Placement};
use crate::catalog::Catalog;
use crate::formats::wad;
use crate::packing::fit::{fit, NoFit, SlotDims};
use std::collections::HashSet;

/// The files of [`OverridePlan::inert`]; `None` when there are none.
pub(super) fn inert_warning(labels: &[String]) -> Option<String> {
    (!labels.is_empty()).then(|| {
        format!(
            "{} file(s) target paths that don't exist in this patch and nothing references them; they would have no effect and are not installed: {}",
            labels.len(),
            shown(labels, 10, ", ")
        )
    })
}

fn with_reasons(items: &[(String, String)]) -> Vec<String> {
    items.iter().map(|(label, why)| format!("{label} ({why})")).collect()
}

/// The files of [`OverridePlan::unreferenced`]; `None` when there are none.
pub(super) fn unreferenced_warning(items: &[(String, String)]) -> Option<String> {
    (!items.is_empty()).then(|| {
        format!(
            "{} file(s) skipped: not referenced by any BIN that could load them from another place and too big for (or not in) their stock slot, so the game would keep the original: {}",
            items.len(),
            shown(&with_reasons(items), 10, ", ")
        )
    })
}

/// The files of [`OverridePlan::not_loaded`]; `None` when there are none.
pub(super) fn not_loaded_warning(items: &[(String, String)]) -> Option<String> {
    (!items.is_empty()).then(|| {
        format!(
            "{} file(s) not installed: only files of other WADs (other champions, other maps) name them, and those keep using the original: {}",
            items.len(),
            shown(&with_reasons(items), 5, ", ")
        )
    })
}

/// The one warning for relocated files that files which do not follow the move also name: `(file
/// label, those files)`: non-BIN files, which cannot be rewritten, and BINs that load the file in
/// some games only, which are not. The relocation leaves the stock file in place, so they keep
/// showing the original (the same outcome as a skip, for them only).
pub fn kept_original_warning(items: &[(String, Vec<String>)]) -> Option<String> {
    let lines: Vec<String> = items
        .iter()
        .map(|(l, by)| format!("{l} is named by {}, which keeps showing the original", shown(by, 3, ", ")))
        .collect();
    (!items.is_empty()).then(|| {
        format!(
            "{} relocated file(s) are also named by files that do not follow the move (not BINs, BINs also loaded in games without this file, or BINs read at game startup): {}",
            items.len(),
            shown(&lines, 10, "; ")
        )
    })
}

/// The one warning for the `n` moved textures that are also in their own slot ([`copy_in_place`](super::copy_in_place)).
pub fn copies_warning(n: usize) -> Option<String> {
    (n > 0).then(|| {
        format!(
            "{n} moved texture(s) were also written to their own stock slot, encoded to fit it, for the files that are not BINs and name them there (such as compiled Lua scripts)"
        )
    })
}

/// The one warning for files written in place whose chunk other paths share too (`<label> (<n> other
/// path(s))` each); `None` when there are none.
pub(super) fn shared_data_warning(files: &[String]) -> Option<String> {
    (!files.is_empty()).then(|| {
        format!(
            "{} file(s) written in place share their stored data with other paths of the same WAD (Riot stores identical files once), which change too: {}",
            files.len(),
            shown(files, 10, ", ")
        )
    })
}

/// The one warning for the `slots` of the game that different textures of the mod would share.
pub(super) fn shared_slots_warning(slots: usize) -> String {
    format!("{slots} shared stock texture slot(s) had conflicting mod variants (kept one variant in place)")
}

/// What is said of a file only the non-BIN files `fixed` name: they do not count as references.
pub(super) fn named_only_by(fixed: &[String]) -> String {
    format!("named only by {}, not a BIN, which reads that name as it is", shown(fixed, 3, ", "))
}

/// `UNHANDLED: ...` text naming, once each, the relocated files whose decoded size is above every
/// slot of every catalog container: no container, pair of containers or mount can ever take them,
/// so callers can refuse with this instead of trying them all. `None` when there are none (files
/// refused on their compressed size only are not listed: a stronger zstd level may fit them).
pub fn too_big_for_catalog(plan: &OverridePlan, catalog: &Catalog) -> Option<String> {
    let mb = |n: u64| format!("{:.1} MB", n as f64 / 1e6);
    let mut lines: Vec<String> = Vec::new();
    let mut seen: HashSet<(u64, usize)> = HashSet::new();
    for f in &plan.files {
        let Placement::Relocated { raw_allowed, .. } = f.placement else { continue };
        let size = f.size();
        let slots = || {
            catalog
                .wads
                .iter()
                .flat_map(|w| w.slots.iter().map(move |s| (w, s)))
                .filter(move |(_, s)| s.t == wad::TYPE_ZSTD || (s.t == wad::TYPE_RAW && raw_allowed))
        };
        if slots().any(|(_, s)| !matches!(fit(&size, SlotDims::from(s)), Err(NoFit::TooLarge { .. }))) {
            continue;
        }
        // The first of the largest slots.
        let Some((w, s)) = slots().reduce(|a, b| if b.1.u > a.1.u { b } else { a }) else { continue };
        if seen.insert((f.content, f.data.len())) {
            lines.push(format!(
                "{} is {} ({} compressed), the largest slot takes {} ({} {})",
                f.label,
                mb(size.exact.raw_len),
                mb(size.exact.zstd_len),
                mb(s.u),
                w.patch,
                wad_file_name(&w.wad_path)
            ));
        }
    }
    if lines.is_empty() {
        return None;
    }
    let n = lines.len();
    lines.truncate(10);
    Some(format!(
        "UNHANDLED: {n} file(s) of this mod do not fit their stock slot and are larger than every slot of every container:\n  - {}{}",
        lines.join("\n  - "),
        if n > 10 { format!("\n  ... and {} more", n - 10) } else { String::new() }
    ))
}
