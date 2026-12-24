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
    /// has the path. For a skin BIN: the stock one of that skin, in whatever WAD the mod has it.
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
    /// The skins the mod has a BIN for, `(character, skin id)`: those of the champion first, then those of
    /// its sub-characters (Zed's `zedshadow`, Annie's `annietibbers`, ...).
    pub skins: Vec<(String, u32)>,
    /// Installed locale used (canonical `ll_CC`).
    pub locale: String,
    /// Game-relative path of `<champ>.wad.client`.
    pub champ_wad_rel: String,
    /// Game-relative path of `<champ>.<locale>.wad.client`, if installed.
    pub locale_wad_rel: Option<String>,
    /// Claimed files, the skin BINs first.
    pub files: Vec<SkinFile>,
    /// References of every claimed BIN, by entry index.
    pub bin_refs: HashMap<usize, Arc<BinRefsInfo>>,
    /// How many skins the mod has that the game does not.
    pub absent_skins: usize,
    /// Entries only for those: their skin BINs and the files only they reference (not applied).
    pub absent_files: Vec<usize>,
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
    /// places, those of skins the game does not have and those for other client languages. THE claim of
    /// the skin part (`classify::split_mod`).
    pub fn part_entries(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self.files.iter().map(|f| f.entry).chain(self.not_applied()).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// The entries this part takes and does not place (their references are no reason to install
    /// anything).
    pub fn not_applied(&self) -> Vec<usize> {
        [&self.absent_files, &self.twin_files, &self.unused_files, &self.ignored_locale_entries]
            .into_iter()
            .flatten()
            .copied()
            .collect()
    }

    /// `<champion> skin<N>`, or `<champion> skin` for several.
    pub fn who(&self) -> String {
        let mut own = self.skins.iter().filter(|(character, _)| *character == self.champion);
        match (own.next(), own.next()) {
            (Some((_, id)), None) => format!("{} skin{id}", self.champion),
            _ => format!("{} skin", self.champion),
        }
    }

    /// Non-fatal notes for the user (what the skin part deliberately does not apply).
    pub fn notes(&self) -> Vec<String> {
        let (who, mut out) = (self.who(), Vec::new());
        if self.absent_skins > 0 {
            out.push(format!("{who}: {} of its skins are not in this game version", self.absent_skins));
        }
        if !self.twin_files.is_empty() {
            out.push(format!(
                "{who}: {} file(s) are in the mod twice (as .dds and .tex, or in two WADs); the one the mod's files load is used",
                self.twin_files.len()
            ));
        }
        if !self.unused_files.is_empty() {
            out.push(format!(
                "{who}: {} file(s) not installed: only stock files this mod replaces use them, and they are too big for their stock slot: {}{}",
                self.unused_files.len(),
                self.unused_names.iter().take(5).cloned().collect::<Vec<_>>().join(", "),
                if self.unused_files.len() > 5 { format!(" (+{} more)", self.unused_files.len() - 5) } else { String::new() }
            ));
        }
        if !self.ignored_locale_entries.is_empty() {
            out.push(format!(
                "{who}: {} file(s) for other client languages are not applicable to this {} client",
                self.ignored_locale_entries.len(),
                self.locale
            ));
        }
        out
    }
}
