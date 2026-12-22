//! The installed game as the catalog checks see it.

use super::key_fingerprint;
use crate::files::norm_path;
use crate::formats::wad;
use crate::game::index::GameIndex;
use crate::game::livecheck::{self, co_mountable, GameMode, ReplaceableMount};
use anyhow::{bail, Result};
use std::collections::HashMap;
use std::io::Read;

/// How an installed WAD constrains container slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WadRole {
    /// Mounted in a mode the user plays, or a champion WAD of the client's locale: its paths are
    /// never slots.
    Blocks,
    /// Mounted only in disabled modes: its paths stay usable slots (the patcher warns).
    DisabledOnly(Vec<GameMode>),
    /// Mounted in no mode (another locale, a WAD the game never opens): ignored.
    Ignored,
}

/// The installed game as the checks see it: the install index, the WADs left out (mounted
/// containers), the game modes (all of them, and the enabled ones), the replaceable mounts
/// present, the role of every installed WAD for the slot rule, and the known slot names.
pub(super) struct LiveSide<'a> {
    pub(super) index: &'a GameIndex,
    pub(super) locale: String,
    /// WADs left out of every check because their content is not stock (a container is mounted
    /// there): `(Game-relative path, reason)`.
    pub(super) excluded: Vec<(String, String)>,
    excluded_norm: Vec<String>,
    /// Installed WADs no game mode mounts (other locales, WADs the game never opens), with why.
    pub(super) ignored: Vec<(String, String)>,
    /// Every game mode of the install (`livecheck::mode_universe`).
    pub(super) universe: Vec<GameMode>,
    /// The modes the user plays.
    pub(super) enabled: Vec<GameMode>,
    /// The replaceable mounts present in the install, in preference order.
    pub(super) targets: Vec<ReplaceableMount>,
    pub(super) roles: HashMap<String, WadRole>,
    /// Known slot names (path hash -> path), for the engine-probed rule.
    pub(super) names: HashMap<u64, String>,
    /// Signing-key fingerprint of the install (most common empty-WAD signature); `None` if the
    /// install has no empty WAD.
    pub(super) key: Option<u64>,
}

impl<'a> LiveSide<'a> {
    /// Read the install. `exclude`: `(Game-relative path, reason)` of WADs whose content is not
    /// stock (mounted containers). Enabled modes: every mode of the install but
    /// `livecheck::disabled_modes()`. Fails when an installed WAD some mode mounts cannot be read
    /// (consistency with it could not be vouched for).
    pub(super) fn build(index: &'a GameIndex, locale: &str, exclude: &[(String, String)]) -> Result<Self> {
        let ex: HashMap<String, &str> = exclude.iter().map(|(r, why)| (norm_path(r), why.as_str())).collect();
        let mut excluded = Vec::new();
        for w in index.wads() {
            if let Some(why) = ex.get(&norm_path(&w.rel)) {
                excluded.push((w.rel.clone(), why.to_string()));
            }
        }
        let mut excluded_norm: Vec<String> = excluded.iter().map(|(r, _)| norm_path(r)).collect();
        excluded_norm.sort();
        let universe = livecheck::mode_universe(index);
        let enabled = livecheck::enabled_modes(&universe);
        let mut s = Self {
            index,
            locale: locale.to_string(),
            excluded,
            excluded_norm,
            ignored: Vec::new(),
            universe,
            enabled,
            targets: livecheck::replaceable_mounts(index, locale),
            roles: HashMap::new(),
            names: HashMap::new(),
            key: live_key(index),
        };
        // Builds the ownership index (reads every installed TOC) before any parallel use.
        let unreadable: Vec<String> = index
            .unreadable_wads()
            .iter()
            .filter(|(r, _)| !s.excluded_norm.contains(&norm_path(r)) && s.mounted_somewhere(r))
            .map(|(r, e)| format!("{r}: {e}"))
            .collect();
        if !unreadable.is_empty() {
            bail!("cannot read the installed {}; is League updating?", unreadable.join("; "));
        }
        s.compute_roles();
        Ok(s)
    }

    /// Same install with these known slot names.
    pub(super) fn with_names(mut self, names: HashMap<u64, String>) -> Self {
        self.names = names;
        self
    }

    fn mounted_somewhere(&self, rel: &str) -> bool {
        !livecheck::modes_of(self.index, rel, &self.locale, &self.universe).is_empty()
    }

    /// Fill `roles` and `ignored` for the enabled modes.
    pub(super) fn compute_roles(&mut self) {
        let mut roles = HashMap::new();
        let mut ignored = Vec::new();
        for w in self.index.wads() {
            if self.excluded_norm.contains(&norm_path(&w.rel)) {
                continue;
            }
            let role = if !co_mountable(&w.rel, &self.locale) {
                ignored.push((w.rel.clone(), format!("locale is not the client's ({}), never mounted", self.locale)));
                WadRole::Ignored
            } else if self.index.champion_of(&w.rel).is_some() {
                WadRole::Blocks
            } else {
                let modes = livecheck::modes_of(self.index, &w.rel, &self.locale, &self.universe);
                if modes.iter().any(|m| self.enabled.contains(m)) {
                    WadRole::Blocks
                } else if !modes.is_empty() {
                    WadRole::DisabledOnly(modes)
                } else {
                    ignored.push((w.rel.clone(), "mounted in no game mode".to_string()));
                    WadRole::Ignored
                }
            };
            roles.insert(w.rel.clone(), role);
        }
        self.roles = roles;
        self.ignored = ignored;
    }

    /// Number of installed WADs checked against (mounted in some mode, not excluded).
    pub(super) fn wad_count(&self) -> usize {
        self.roles.values().filter(|r| **r != WadRole::Ignored).count()
    }

    /// The disabled modes of the universe.
    pub(super) fn disabled(&self) -> Vec<GameMode> {
        self.universe.iter().copied().filter(|m| !self.enabled.contains(m)).collect()
    }

    /// `livecheck::verdict_key` of this live side.
    pub(super) fn verdict_key(&self) -> String {
        livecheck::verdict_key(self.index.fingerprint(), &self.locale, &self.universe, &self.excluded_norm)
    }

    /// The excluded WADs, normalized.
    pub(super) fn excluded_refs(&self) -> Vec<&str> {
        self.excluded_norm.iter().map(String::as_str).collect()
    }
}

/// Most common signing-key fingerprint among the installed empty WADs.
fn live_key(index: &GameIndex) -> Option<u64> {
    let mut counts: HashMap<u64, usize> = HashMap::new();
    for w in index.wads().iter().filter(|w| w.size == wad::V3_HEADER_LEN as u64) {
        let mut buf = [0u8; wad::V3_HEADER_LEN];
        let ok = std::fs::File::open(index.abs(&w.rel)).and_then(|mut f| f.read_exact(&mut buf)).is_ok();
        if let Some(k) = ok.then(|| key_fingerprint(&buf)).flatten() {
            *counts.entry(k).or_default() += 1;
        }
    }
    counts.into_iter().max_by_key(|&(k, n)| (n, k)).map(|(k, _)| k)
}
