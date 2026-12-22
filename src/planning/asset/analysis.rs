//! The result of the skin analysis ([`analyze_skin`](super::analyze_skin)): which mod files a skin uses,
//! where they go, and what it leaves out.

use super::kind::AssetKind;
use super::refs::BinRefsInfo;
use crate::files::norm_path;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::wad::TocEntry;
use std::collections::HashMap;
use std::sync::Arc;

/// Where a claimed file comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOrigin {
    /// The champion's WAD (`<champ>.wad.client`).
    ChampionWad,
    /// The champion's locale WAD for the installed locale (or, when the mod ships voice-over
    /// only for other locales, the most complete of those, used in its place).
    LocaleWad,
    /// Another WAD, claimed because a claimed BIN references the file (always relocated).
    Foreign,
}

/// A stock entry: Game-relative WAD path + TOC entry.
#[derive(Debug, Clone)]
pub struct StockSlot {
    /// Game-relative WAD path (original case).
    pub wad_rel: String,
    /// The entry.
    pub entry: TocEntry,
}

/// One claimed mod file.
#[derive(Debug, Clone)]
pub struct SkinFile {
    /// Index into `LoadedMod::entries`.
    pub entry: usize,
    /// Path hash.
    pub path_hash: u64,
    /// Plaintext path (mod hint, else found in a BIN), lowercase.
    pub path: Option<String>,
    /// Classified kind.
    pub kind: AssetKind,
    /// PROP/PTCH BIN.
    pub is_bin: bool,
    /// Where it comes from.
    pub origin: FileOrigin,
    /// The stock entry this file overrides (written in place there if it fits), in its own WAD, or
    /// in the champion's other one (base or locale: loaded in the same games) when only that one
    /// has the path. For the chosen skin BIN: the user's stock `skin{skin_id}.bin`, whatever the
    /// mod's BIN is called.
    pub own_slot: Option<StockSlot>,
    /// BIN references naming this file through a locale-substituted spelling (old-patch layout,
    /// see the module docs): `(hash, string)` as written in the BIN.
    pub localized_refs: Vec<(u64, String)>,
}

/// Everything the planner needs about one champion's skin in a mod.
#[derive(Debug, Clone)]
pub struct SkinAnalysis {
    /// Lowercase champion name.
    pub champion: String,
    /// The user's stock skin slot that receives the mod's skin.
    pub skin_id: u32,
    /// Skin id of the mod BIN chosen for it.
    pub mod_skin_id: u32,
    /// `LoadedMod::entries` index of that BIN.
    pub chosen_entry: usize,
    /// Installed locale used (canonical `ll_CC`).
    pub locale: String,
    /// Game-relative path of `<champ>.wad.client`.
    pub champ_wad_rel: String,
    /// Game-relative path of `<champ>.<locale>.wad.client`, if installed.
    pub locale_wad_rel: Option<String>,
    /// Stock `data/characters/<champ>/skins/skin{skin_id}.bin`.
    pub stock_skin_slot: StockSlot,
    /// Claimed files, the chosen skin BIN first.
    pub files: Vec<SkinFile>,
    /// References of every claimed BIN, by entry index.
    pub bin_refs: HashMap<usize, Arc<BinRefsInfo>>,
    /// Stock BINs of the champion WAD the skin loads (reference closure of the claimed BINs,
    /// minus BINs the mod overrides and the replaced skin slot).
    pub live_stock_bins: Vec<u64>,
    /// Dependencies of the live stock skin BINs that a stale mod dependency may be matched to
    /// (stock `skin{skin_id}.bin` and stock `skin{mod_skin_id}.bin`).
    pub stock_skin_deps: Vec<String>,
    /// The mod's sub-character skin BINs applied with the skin (Zed's `zedshadow`, Annie's
    /// `annietibbers`, ...): `(character, mod skin id)`, each written into the stock
    /// `data/characters/<character>/skins/skin{skin_id}.bin` of the champion WAD (its `own_slot`).
    pub sub_characters: Vec<(String, u32)>,
    /// Skin ids of the mod's other skin BINs for this champion (not applied).
    pub alternative_skins: Vec<u32>,
    /// Entries of those other skins: their skin BINs, the files only they reference, and the files
    /// only the stock BINs they replace reference (not applied; the user picks the skin id).
    pub alternative_files: Vec<usize>,
    /// Entries nothing in the installed result loads, not applied: a texture the mod ships under
    /// both spellings (`.dds` and `.tex`) while every BIN names the other one, which is applied; a
    /// second copy of a path in another WAD (which does not have it) while the champion's WADs,
    /// mounted after it, get the first one.
    pub twin_files: Vec<usize>,
    /// Entries only the stock BINs the mod's own BINs replace name, and that do not fit a stock
    /// slot: nothing in the installed result loads them (not applied).
    pub unused_files: Vec<usize>,
    /// `wad:name` of each of [`SkinAnalysis::unused_files`].
    pub unused_names: Vec<String>,
    /// Locale-WAD entries for other locales (not applicable to this client).
    pub ignored_locale_entries: Vec<usize>,
    /// Entries this part does not handle: files of the champion's WADs no BIN of the champion
    /// references (new paths, unreferenced overrides: the shared skip rule applies to them in the
    /// file-override part), files of other WADs no claimed BIN references, other champions' files.
    /// `classify::split_mod` gives them to their own part or to the file-override part.
    pub leftover_entries: Vec<usize>,
    /// Known plaintext names (path hints and BIN strings) by hash.
    pub names: HashMap<u64, String>,
}

/// `UNHANDLED: <what>: a, b, ... (+N more)` (at most 20 names listed).
pub fn unhandled_message(what: &str, items: &[String]) -> String {
    let shown: Vec<&str> = items.iter().take(20).map(String::as_str).collect();
    let more = items.len().saturating_sub(shown.len());
    let tail = if more > 0 { format!(" (+{more} more)") } else { String::new() };
    format!("UNHANDLED: {what} ({} file(s)): {}{tail}", items.len(), shown.join(", "))
}

impl SkinAnalysis {
    /// Plaintext name of a hash, or its hex form.
    pub fn name_of(&self, h: u64) -> String {
        self.names.get(&h).cloned().unwrap_or_else(|| format!("{h:016x}"))
    }

    /// `wad:name` of a mod entry.
    pub fn entry_label(&self, loaded: &LoadedMod, i: usize) -> String {
        let e = &loaded.entries[i];
        let name = e.path_hint.as_deref().map(norm_path).unwrap_or_else(|| self.name_of(e.path_hash));
        format!("{}:{name}", e.wad)
    }

    /// Every mod entry this part takes (indices into `LoadedMod::entries`, sorted): the files it
    /// places, the other skins it deliberately does not apply and the files for other client
    /// languages. THE claim of the skin part (`classify::split_mod`).
    pub fn part_entries(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self.files.iter().map(|f| f.entry).chain(self.not_applied()).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// The entries this part takes and does not place (their references are no reason to install
    /// anything).
    pub fn not_applied(&self) -> Vec<usize> {
        [&self.alternative_files, &self.twin_files, &self.unused_files, &self.ignored_locale_entries]
            .into_iter()
            .flatten()
            .copied()
            .collect()
    }

    /// Non-fatal notes for the user (what the skin part deliberately does not apply).
    pub fn notes(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.mod_skin_id != self.skin_id {
            out.push(format!(
                "{} skin{}: the mod has no skin{}.bin, its skin{}.bin is applied to your skin {}",
                self.champion, self.skin_id, self.skin_id, self.mod_skin_id, self.skin_id
            ));
        }
        for (c, id) in self.sub_characters.iter().filter(|(_, id)| *id != self.skin_id) {
            out.push(format!(
                "{} skin{}: the mod's {c} skin{id}.bin is applied to {c} skin {}",
                self.champion, self.skin_id, self.skin_id
            ));
        }
        if !self.alternative_skins.is_empty() {
            let ids: Vec<String> = self.alternative_skins.iter().map(|i| i.to_string()).collect();
            out.push(format!(
                "{} skin{}: the mod also has skin BINs for skin(s) {} ({} file(s) with what only they use); only skin{}.bin is applied (choose another skin id to use another one)",
                self.champion,
                self.skin_id,
                ids.join(", "),
                self.alternative_files.len(),
                self.mod_skin_id
            ));
        }
        if !self.twin_files.is_empty() {
            out.push(format!(
                "{} skin{}: {} file(s) are in the mod twice (as .dds and .tex, or in two WADs); the one the mod's files load is used",
                self.champion,
                self.skin_id,
                self.twin_files.len()
            ));
        }
        if !self.unused_files.is_empty() {
            out.push(format!(
                "{} skin{}: {} file(s) not installed: only stock files this mod replaces use them, and they are too big for their stock slot: {}{}",
                self.champion,
                self.skin_id,
                self.unused_files.len(),
                self.unused_names.iter().take(5).cloned().collect::<Vec<_>>().join(", "),
                if self.unused_files.len() > 5 { format!(" (+{} more)", self.unused_files.len() - 5) } else { String::new() }
            ));
        }
        if !self.ignored_locale_entries.is_empty() {
            out.push(format!(
                "{} skin{}: {} file(s) for other client languages are not applicable to this {} client",
                self.champion,
                self.skin_id,
                self.ignored_locale_entries.len(),
                self.locale
            ));
        }
        out
    }
}
