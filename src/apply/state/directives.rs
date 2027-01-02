//! What the stack solver decided for a mod, and the record of how each mod was applied.

use crate::files::norm_path;
use crate::planning::stack_solver::view::{BinSplit, PoolSlots};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// What the stack solver decided for one part of a mod: the container slots it uses, with the
/// payload of each. The part planned again with these slots alone gives the same plan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyDirectives {
    /// Per container the part has files in, by mount, and per WAD of the install whose spare slots it
    /// uses. Empty: neither needed.
    #[serde(default)]
    pub containers: Vec<PoolSlots>,
    /// How the BINs no slot takes whole are split.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub splits: Vec<BinSplit>,
    /// Custom shader host assignments `(orig objectPath lower, host TFT shader objectPath)` used
    /// by this part (rewritten in BINs or placed in `ShaderCache.dx11.wad.client`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shaders: Vec<(String, String)>,
}

impl ApplyDirectives {
    /// Canonical form (see [`ModDirectives::normalized`]).
    pub(crate) fn normalized(&self) -> ApplyDirectives {
        let mut d = self.clone();
        d.containers.iter_mut().for_each(|c| {
            c.mount = norm_path(&c.mount);
            c.slots.sort_unstable();
        });
        d.containers.sort_by(|a, b| a.mount.cmp(&b.mount));
        d.splits.sort_by_key(|s| s.key);
        d.shaders.sort();
        d.shaders.dedup();
        d
    }
}

/// The directives of one part, tagged with the part key (`classify::PartKind::key`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartDirectives {
    /// e.g. `skin:kayn`, `game_data:ui`, `game_data:map`, `generic`.
    pub part: String,
    pub directives: ApplyDirectives,
}

/// What the stack solver decided for a whole mod: one entry per part, in the order the parts are applied.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModDirectives {
    pub parts: Vec<PartDirectives>,
}

impl ModDirectives {
    /// Canonical form (mount paths with `/` and lowercase, containers and slots sorted; part order
    /// kept).
    pub fn normalized(&self) -> ModDirectives {
        ModDirectives {
            parts: self
                .parts
                .iter()
                .map(|p| PartDirectives { part: p.part.clone(), directives: p.directives.normalized() })
                .collect(),
        }
    }
}

/// Version of what is written for given directives, part of every [`AppliedRecord`]: a mod applied
/// by another version is applied again at the next sync. Bump it when the files written for the same
/// mod and directives change.
pub(super) const APPLIER_VERSION: u32 = 13;

/// How one mod was applied, recorded per mod in the state. The GUI re-applies a mod only when the
/// record is not current any more ([`AppliedRecord::is_current`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AppliedRecord {
    /// Not used any more: versions up to 1.1 cannot read a state without it.
    #[serde(default)]
    pub skin_id: u32,
    pub locale: String,
    /// Normalized directives of the parts as they were applied.
    pub directives: ModDirectives,
    /// `ModDescriptor::content_id` when it was applied. Empty in older states.
    #[serde(default)]
    pub content: String,
    /// [`APPLIER_VERSION`] of the version that applied it; 0 in older states.
    #[serde(default)]
    pub applier: u32,
    /// Quality-reduction step it was applied with (`ModDescriptor::reduction`).
    #[serde(default)]
    pub reduction: u8,
    /// `ModDescriptor::lossless` when it was applied.
    #[serde(default)]
    pub lossless: bool,
    /// Spare slots and shaders the mod writes or uses itself (`ModConditions::spare_used`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spare_used: Vec<u64>,
    /// Files the mod was applied without (`ModDescriptor::without`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<u64>,
    /// The files of the mods it was installed on top of, as one mod with it (`ModDescriptor::under`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub under: Vec<PathBuf>,
    /// `ModDescriptor::named` when it was applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub named: Option<String>,
}

impl AppliedRecord {
    /// Whether the mod may stay as it is: applied by this version, for the same locale, from the archive as
    /// it is now (records from before content identities were recorded match any content). Which slots it
    /// holds does not matter: they are as good as any.
    pub fn is_current(&self, locale: &str, content: &str) -> bool {
        self.applier == APPLIER_VERSION && self.locale == locale && (self.content.is_empty() || self.content == content)
    }
}

/// Identity of a mod archive's content: its size and modification time (`<len>:<mtime ns>`), empty
/// when the file cannot be read. A file replaced at the same path gets another identity.
pub(crate) fn mod_content_id(path: &Path) -> String {
    let Ok(md) = fs::metadata(path) else { return String::new() };
    let mtime = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{}:{mtime}", md.len())
}
