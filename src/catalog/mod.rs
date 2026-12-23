//! The container catalog: old-patch Riot-signed WADs that can be hardlinked over a mount target,
//! with the slots Magnolia may write mod data into.
//!
//! Two sources: the catalog embedded in the binary (offline fallback until the first check), and the
//! catalog [`update::refresh`] writes to the state folder after checking the candidates against the
//! installed game (preferred when present, see [`Catalog::load`]).

use crate::game::livecheck::{Finding, GameMode};
use crate::log;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub mod update;

/// See the module docs. Fields added after schema 1 all have serde defaults, so older files and the
/// embedded catalog still load; empty values mean "not recorded".
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Catalog {
    pub schema_version: u32,
    pub key_min_patch: String,
    pub verified_against_patch: String,
    pub wads: Vec<ContainerWad>,
    /// `GameIndex::fingerprint()` of the install this catalog was verified against (empty for the
    /// embedded catalog). A different fingerprint at startup triggers a refresh.
    #[serde(default)]
    pub verified_fingerprint: String,
    /// Client locale used for the verification (mount target names depend on it).
    #[serde(default)]
    pub verified_locale: String,
    /// Unix time of the verification.
    #[serde(default)]
    pub verified_at_unix: u64,
    /// What produced this file (`catalog_update <version>`); empty for the embedded catalog.
    #[serde(default)]
    pub generator: String,
    /// Installed WADs left out of the live-side checks because a container was mounted over them
    /// during the verification (their TOC was not the stock one), as `<rel> (<why>)`.
    #[serde(default)]
    pub excluded_mounted: Vec<String>,
    /// Newest patch (`major.minor`) whose manifest a deep rescan has looked at; empty = none.
    #[serde(default)]
    pub deep_scanned_through: String,
    /// `livecheck::rules_key()` when the refresh ran (validity rules version + the game modes the
    /// user does not play). Another key at startup (rules or mode setting changed) triggers a
    /// refresh. Empty for the embedded catalog.
    #[serde(default)]
    pub rules_key: String,
    /// Every game mode of the install the refresh judged the containers for.
    #[serde(default, deserialize_with = "crate::game::livecheck::known_modes")]
    pub universe: Vec<GameMode>,
    /// The modes of `universe` that were disabled (not played) during the refresh.
    #[serde(default, deserialize_with = "crate::game::livecheck::known_modes")]
    pub disabled_modes: Vec<GameMode>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ContainerWad {
    pub id: String,
    pub patch: String,
    pub wad_path: String,
    pub full_path: String,
    pub manifest: String,
    pub size_bytes: u64,
    pub ver: String,
    pub champion: Option<String>,
    pub is_locale_vo: bool,
    pub total_entries: usize,
    pub total_t3: usize,
    pub total_t0: usize,
    pub usable_t3: usize,
    pub usable_t0: usize,
    pub max_t3_usz: u64,
    pub max_t3_csz: u64,
    pub max_t0_usz: u64,
    pub slots: Vec<ContainerSlot>,
    /// Replaceable mounts (Game-relative, `livecheck::replaceable_mounts`) where this container
    /// breaks nothing in the game modes the user plays (`livecheck` rules: consistency with every
    /// WAD mounted with it, type-4 rule for that mount position) and has a usable slot. Empty = not
    /// verified (embedded catalog).
    #[serde(default)]
    pub valid_mounts: Vec<String>,
    /// Ids of other catalog containers that cannot be mounted in the same game as this one at any
    /// pair of their valid mounts (`livecheck::pair_findings`: a shared path with another
    /// (checksum, size), or a shared path the later-mounted one serves as type 4).
    #[serde(default)]
    pub incompatible_with: Vec<String>,
    /// Sum of the compressed sizes of the usable type-3 slots (bytes).
    #[serde(default)]
    pub total_t3_csz: u64,
    /// Sum of the sizes of the usable type-0 slots (bytes).
    #[serde(default)]
    pub total_t0_usz: u64,
    /// Everything that breaks this container at each replaceable mount, with the game modes it
    /// breaks (`livecheck::container_findings`), recorded by the refresh. Empty = not recorded.
    #[serde(default)]
    pub verdicts: Vec<MountVerdict>,
    /// `livecheck::verdict_key` the verdicts were recorded under (install, locale, rules and mode
    /// setting, non-stock WADs): `LiveEnv::validity` reuses them only under the same key.
    #[serde(default)]
    pub verdict_key: String,
    /// Disabled game modes this container breaks at one of its valid mounts: usable, with the
    /// warning "turn the patcher off before playing" them.
    #[serde(default, deserialize_with = "crate::game::livecheck::known_modes")]
    pub breaks_modes: Vec<GameMode>,
}

/// The findings of one container at one replaceable mount.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct MountVerdict {
    /// Game-relative mount (`DATA/FINAL/Audio.wad.client`, ...).
    pub mount: String,
    /// What breaks there, with the modes it breaks (empty: nothing).
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ContainerSlot {
    /// Plaintext asset path (lowercased or canonical CDragon path). Informational: the engine only
    /// sees path hashes, and any slot can host any asset through a synthesized path
    /// (`pathsynth`). A refreshed catalog keeps the names it already knew (embedded catalog) and
    /// leaves this EMPTY for slots whose name is unknown.
    pub p: String,
    /// 16-char lowercase hex xxh64 path hash
    pub h: String,
    /// WAD entry compression type: 0 = uncompressed raw, 3 = zstd
    pub t: u8,
    /// Uncompressed slot byte size (exact for type 0, upper bound for type 3)
    pub u: u64,
    /// Compressed slot byte size (exact target for type 3 with suffix align)
    pub c: u64,
}

impl ContainerSlot {
    /// The path hash ([`ContainerSlot::h`]) as a number.
    pub fn hash(&self) -> Option<u64> {
        u64::from_str_radix(&self.h, 16).ok()
    }
}

/// Start of the ids of the WADs of the install whose spare slots mods use in place
/// (`planning::spare_slots`), as if each were a container mounted over itself.
const SPARE_ID: &str = "stock:";

/// Whether `id` names a WAD of the install ([`ContainerWad::is_spare`]), not a container.
pub fn is_spare_id(id: &str) -> bool {
    id.starts_with(SPARE_ID)
}

impl ContainerWad {
    /// The spare slots `slots` of the installed WAD `rel`: written in place, nothing is mounted.
    pub fn spare(rel: &str, slots: Vec<ContainerSlot>) -> ContainerWad {
        let mut w = ContainerWad {
            id: format!("{SPARE_ID}{}", rel.to_ascii_lowercase()),
            patch: "installed".into(),
            wad_path: rel.to_string(),
            slots,
            ..Default::default()
        };
        w.recount_slots();
        w
    }

    /// See [`ContainerWad::spare`].
    pub fn is_spare(&self) -> bool {
        is_spare_id(&self.id)
    }

    /// Recompute the usable slot counts, largest slots and capacity totals from `slots`.
    pub(crate) fn recount_slots(&mut self) {
        let t3 = self.slots.iter().filter(|s| s.t == 3);
        self.usable_t3 = t3.clone().count();
        self.max_t3_usz = t3.clone().map(|s| s.u).max().unwrap_or(0);
        self.max_t3_csz = t3.clone().map(|s| s.c).max().unwrap_or(0);
        self.total_t3_csz = t3.map(|s| s.c).sum();
        let t0 = self.slots.iter().filter(|s| s.t == 0);
        self.usable_t0 = t0.clone().count();
        self.max_t0_usz = t0.clone().map(|s| s.u).max().unwrap_or(0);
        self.total_t0_usz = t0.map(|s| s.u).sum();
    }
}

const EMBEDDED_CATALOG_ZST: &[u8] = include_bytes!("../../catalog.json.zst");

impl Catalog {
    /// The catalog the program carries.
    pub(crate) fn embedded() -> Result<Catalog> {
        let json = zstd::decode_all(EMBEDDED_CATALOG_ZST).context("failed to decompress the embedded catalog")?;
        serde_json::from_slice(&json).context("failed to parse the embedded catalog")
    }

    /// Path of the refreshed catalog inside a state dir.
    fn refreshed_path(state_dir: &Path) -> PathBuf {
        state_dir.join("catalog").join("active.json")
    }

    /// The catalog to use with `state_dir`: the one `catalog::update` saved there when it can be read, else
    /// the embedded one.
    pub fn load(state_dir: &Path) -> Result<Catalog> {
        let saved = Self::refreshed_path(state_dir);
        let read = || Ok::<Catalog, anyhow::Error>(serde_json::from_slice(&std::fs::read(&saved)?)?);
        match read() {
            Ok(cat) if !cat.wads.is_empty() => return Ok(cat),
            Err(e) if saved.is_file() => log::warn(format!("the container list {} is ignored: {e:#}", saved.display())),
            _ => {}
        }
        Self::embedded()
    }

    /// True when this catalog was verified against exactly this install (`GameIndex::fingerprint()`).
    fn is_verified_for(&self, game_fingerprint: &str) -> bool {
        !self.verified_fingerprint.is_empty() && self.verified_fingerprint == game_fingerprint
    }

    /// Key identifying this catalog's content for caches: `<schema>/<verified patch>`, plus a hash
    /// of the containers for refreshed catalogs (each refresh may change slots and validity).
    pub fn cache_key(&self) -> String {
        if self.verified_fingerprint.is_empty() {
            return format!("{}/{}", self.schema_version, self.verified_against_patch);
        }
        let mut h = xxhash_rust::xxh3::Xxh3::new();
        h.update(self.verified_fingerprint.as_bytes());
        h.update(self.rules_key.as_bytes());
        for w in &self.wads {
            h.update(w.id.as_bytes());
            h.update(&(w.slots.len() as u64).to_le_bytes());
            for m in &w.valid_mounts {
                h.update(m.as_bytes());
            }
            h.update(format!("{:?}", w.breaks_modes).as_bytes());
        }
        format!("{}/{}/{:016x}", self.schema_version, self.verified_against_patch, h.digest())
    }

    /// A warning when the installed game (`GameIndex::fingerprint()`, `<version>#<hash>`) is on another
    /// `major.minor` patch than the one this catalog was verified against. `None` when they match or
    /// either version cannot be read.
    pub fn game_patch_warning(&self, game_fingerprint: &str) -> Option<String> {
        let game = fingerprint_patch(game_fingerprint)?;
        let verified = major_minor(&self.verified_against_patch)?;
        (game != verified).then(|| {
            format!(
                "The container catalog was verified against League patch {}.{}, but the game is on {}.{}: some mods may fail to apply until Magnolia is updated.",
                verified.0, verified.1, game.0, game.1
            )
        })
    }
}

/// `(major, minor)` of a version string such as `16.24`, `16.24.8469498+branch…`.
fn major_minor(v: &str) -> Option<(u32, u32)> {
    let mut it = v.trim().split(['.', '+']);
    let major = it.next()?.parse().ok()?;
    let minor = it.next()?.parse().ok()?;
    Some((major, minor))
}

/// The patch of an install from its `GameIndex::fingerprint()` (`<version>#<hash>`).
fn fingerprint_patch(fingerprint: &str) -> Option<(u32, u32)> {
    major_minor(fingerprint.split('#').next().unwrap_or(""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_warning_compares_major_minor() {
        let cat = Catalog {
            schema_version: 1,
            key_min_patch: "13.3".into(),
            verified_against_patch: "16.24".into(),
            ..Default::default()
        };
        assert_eq!(cat.cache_key(), "1/16.24");
        assert!(cat
            .game_patch_warning("16.24.8469498+branch.releases-16-24.content.release#606f5f5633d38e19")
            .is_none());
        let w = cat.game_patch_warning("16.25.1+branch#00").unwrap();
        assert!(w.contains("16.24") && w.contains("16.25"), "{w}");
        assert!(cat.game_patch_warning("files#0123").is_none());
        assert!(cat.game_patch_warning("").is_none());
    }
}
