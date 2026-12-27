//! What a plan starts from: the mod's files and the install.

use super::{locale_variants, REFERENCE_LOCALE};
use crate::files::norm_path;
use crate::formats::wad::{canonical_locale, is_locale_segment};
use crate::game::index::GameIndex;
use crate::game::livecheck;
use std::collections::HashSet;
use xxhash_rust::xxh64::xxh64;

/// One file a mod wants in the game.
#[derive(Debug, Clone, Copy)]
pub struct OverrideInput<'a> {
    /// Target WAD file name as given by the mod (any case, `.wad` or `.wad.client`).
    pub wad: &'a str,
    /// `xxh64` of the lowercase path.
    pub path_hash: u64,
    /// Plaintext path when known.
    pub path: Option<&'a str>,
    /// File content.
    pub data: &'a [u8],
}

/// What the planner needs to know about the install.
#[derive(Clone)]
pub struct PlanEnv<'a> {
    /// Index of the installed game.
    pub index: &'a GameIndex,
    /// Client locale, canonical `ll_CC` (e.g. `fr_FR`).
    pub locale: String,
    /// WADs (Game-relative or file names) whose on-disk content is not stock: containers mounted
    /// by Magnolia or another tool (`pack::detect_mounted_containers`) and mounts of other active
    /// mods. They are never read as stock and never written.
    pub excluded_wads: Vec<String>,
    /// Hashes referenced by BINs of the mod that are not inputs of this plan (other parts' BINs,
    /// `game_data.yaml` edits): a file named there is never skipped.
    pub external_refs: HashSet<u64>,
    /// The stock WADs whose files are searched for references (Game-relative): every installed
    /// WAD mounted in a game mode the user plays (`livecheck`: core WADs, the enabled modes' map
    /// WADs, every champion), minus [`PlanEnv::excluded_wads`].
    pub searched: Vec<String>,
    /// Lowercase `objectPath` keys of custom shaders owned by this mod's `Shaders` part: any BIN
    /// defining one stays `Placement::AtStockSlot` even when nothing is relocated, so the slot
    /// assignment rewrites its `objectPath` and hosts it with a stub if the rewrite outgrows its
    /// stock slot.
    pub shader_keys: HashSet<String>,
    /// Last-resort fallback: resize oversized stock-slot textures (TEX/DDS) to match their stock
    /// slot dimensions/format so they fit in place (only enabled when lossless relocation cannot
    /// fit in available containers or a texture cannot be relocated).
    pub allow_resize: bool,
    /// The user wants no texture of lower quality: a texture that only fits re-encoded, at the one place it
    /// can be, is left out.
    pub lossless: bool,
}

impl<'a> PlanEnv<'a> {
    /// Build an environment; `locale` is canonicalized (`fr_fr` -> `fr_FR`).
    pub fn new(index: &'a GameIndex, locale: &str, excluded_wads: Vec<String>) -> Self {
        let locale = if is_locale_segment(locale) { canonical_locale(locale) } else { locale.to_string() };
        let mut env = PlanEnv {
            index,
            locale,
            excluded_wads,
            external_refs: HashSet::new(),
            searched: Vec::new(),
            shader_keys: HashSet::new(),
            allow_resize: false,
            lossless: false,
        };
        let enabled = livecheck::enabled_modes(&livecheck::mode_universe(index));
        env.searched = livecheck::comounted_wads(index, &enabled, &env.locale)
            .into_iter()
            .filter(|w| !env.is_excluded(w))
            .collect();
        env
    }

    /// The same environment with [`PlanEnv::external_refs`] set.
    pub fn with_external_refs(mut self, refs: HashSet<u64>) -> Self {
        self.external_refs = refs;
        self
    }

    /// The same environment with [`PlanEnv::shader_keys`] set.
    pub fn with_shader_keys(mut self, keys: HashSet<String>) -> Self {
        self.shader_keys = keys;
        self
    }

    /// The same environment with [`PlanEnv::lossless`] set to `lossless`.
    pub fn with_lossless(mut self, lossless: bool) -> Self {
        self.lossless = lossless;
        self
    }

    /// A copy of this environment with [`PlanEnv::allow_resize`] set.
    pub fn with_resize(&self) -> Self {
        PlanEnv { allow_resize: true, ..self.clone() }
    }

    pub(super) fn is_excluded(&self, rel: &str) -> bool {
        let r = norm_path(rel);
        self.excluded_wads.iter().any(|w| {
            let n = norm_path(w);
            n == r || self.index.rel(&n).is_some_and(|x| norm_path(x) == r)
        })
    }

    /// The installed WADs that hold `key` in their stock content.
    pub(super) fn owners(&self, key: u64) -> Vec<&'a str> {
        let excluded: Vec<&str> = self.excluded_wads.iter().map(String::as_str).collect();
        self.index.owners_of_excluding(key, &excluded)
    }

    /// Does some installed WAD hold a file one of `keys` names?
    pub(super) fn installed(&self, keys: &[u64]) -> bool {
        keys.iter().any(|&k| !self.owners(k).is_empty())
    }

    /// Hashes BINs may use to name a file, with their spelling when known: its path hash, and when
    /// the path is known and has locale directory segments, the same path with the client's or the
    /// reference locale.
    pub(super) fn spellings(&self, path_hash: u64, path: Option<&str>) -> Vec<(u64, Option<String>)> {
        let mut keys = vec![(path_hash, path.map(str::to_string))];
        for v in path.map(|p| locale_variants(p, &[&self.locale, REFERENCE_LOCALE])).unwrap_or_default() {
            let h = xxh64(v.as_bytes(), 0);
            if !keys.iter().any(|k| k.0 == h) {
                keys.push((h, Some(v)));
            }
        }
        keys
    }

    /// The hashes of [`PlanEnv::spellings`].
    pub(super) fn keys(&self, path_hash: u64, path: Option<&str>) -> Vec<u64> {
        self.spellings(path_hash, path).into_iter().map(|k| k.0).collect()
    }
}
