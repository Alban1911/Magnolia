//! Which files of a mod belong to the skin of a champion.
//!
//! [`analyze_skin`] decides, from WAD/BIN data only, which files of a mod belong to the skin of one
//! champion (the *claimed* set) and gathers what the planner needs to place them:
//! - the mod skin BIN that goes into the user's stock `skin{skin_id}.bin` slot, and those of the
//!   sub-characters ([`chosen_skin_bins`]);
//! - every file of the champion's WADs (`<champ>.wad.client`, `<champ>.<locale>.wad.client`) that
//!   overrides an entry some stock BIN of the champion references (any entry of the locale WAD; any
//!   stock BIN), or that a claimed BIN references (transitively); files outside the champion's WADs
//!   that a claimed BIN references;
//! - the mod's other skin BINs of the champion and the files only they reference (not applied) and
//!   files for other client languages (not applicable): taken by this part, not installed;
//! - everything else is left to the other parts of the mod ([`SkinAnalysis::leftover_entries`]);
//! - the stock entry each file overrides (its own slot, where it is written in place if it fits);
//! - the stock BINs the skin loads (dependency closure).
//!
//! Containers are never mounted over the champion's WADs (only over the replaceable global mounts,
//! `livecheck`), so the stock voice-over stays where it is; mod files overriding it are written in
//! place or relocated like any other file.
//!
//! Locale handling is data-derived: the live client stores voice-over under the same `vo/en_us/`
//! paths in every `<champ>.<locale>.wad.client`, so BIN references resolve directly. Older
//! patches used the client locale in the path (`vo/fr_fr/`); a reference is matched that way
//! (locale segment replaced by the installed locale) only when the direct path does not exist.

mod analysis;
mod claim;
mod detect;
mod kind;
mod refs;
mod rename;

pub use analysis::{unhandled_message, FileOrigin, SkinAnalysis, SkinFile, StockSlot};
pub use claim::{analyze_skin, skin_claim};
pub use detect::{
    characters_in, chosen_skin_bins, detect_skin_bins, detect_skin_bins_with, skin_bin_path, DetectedSkinBin,
    MAX_PROBED_SKIN_ID,
};
pub use kind::{classify_asset, AssetKind};
pub(crate) use refs::forget_scanned;
pub use refs::{extract_bin_references, BinRefsInfo};
pub use rename::{rename_skin_objects, skin_object_base, skin_renames};

/// `path` with every locale-looking segment (`ll_cc`) replaced by `locale` (spelled as given); `None`
/// if the path has no such segment.
pub fn with_path_locale(path: &str, locale: &str) -> Option<String> {
    let is_locale = crate::formats::wad::is_locale_segment;
    if !path.split('/').any(is_locale) {
        return None;
    }
    let parts: Vec<&str> = path.split('/').map(|s| if is_locale(s) { locale } else { s }).collect();
    Some(parts.join("/"))
}

#[cfg(test)]
pub(crate) mod tests;
