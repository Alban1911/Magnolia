//! The install as the container checks of one apply (or one planning pass) see it.

use super::co_mounted::{planned_mounts, CoMount};
use super::modes::{enabled_modes, mode_universe, modes_of, GameMode};
use super::mounts::{client_locale, replaceable_mounts, ReplaceableMount};
use crate::catalog::Catalog;
use crate::files::norm_path;
use crate::game::index::GameIndex;
use crate::packing::pack;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The install as seen by the validity ([`super::validity`]) and slot ([`super::slots`]) checks of one
/// apply (or one planning pass).
pub struct LiveEnv<'a> {
    /// The install.
    pub index: &'a GameIndex,
    /// Client locale (canonical `ll_CC`, an installed one: [`client_locale`]).
    pub locale: String,
    /// WADs whose on-disk content is not stock (lowercase Game-relative): containers mounted by
    /// another tool or by another active mod. Never compared or owned as stock.
    pub not_stock: Vec<String>,
    /// WADs with stock slots patched in place (lowercase Game-relative): never a free mount
    /// (`apply::state::wads_with_patched_slots`, set with [`LiveEnv::with_patched`]).
    pub patched: Vec<String>,
    /// Every mode of the install ([`mode_universe`]).
    pub(super) universe: Vec<GameMode>,
    /// The modes the user plays (the universe minus `disabled_modes` at construction).
    pub(super) enabled: Vec<GameMode>,
    /// The containers at mounts held by other active Magnolia mods or by another tool
    /// ([`pack::detect_mounted_containers`]): co-mounted with ours and checked as they are, in every
    /// mode that mounts them.
    pub(super) co_mounted: Vec<CoMount>,
    /// Installed stock WADs whose TOC cannot be read: `(rel, error, modes mounting it)`.
    pub(super) unreadable: Vec<(String, String, Vec<GameMode>)>,
    /// `(mount, path hash)` -> whether the co-mounted container there holds a written file.
    pub(super) written_memo: Mutex<HashMap<(String, u64), bool>>,
    /// Mount -> per index into `GameIndex::wads`, whether that WAD forbids the slots it holds
    /// ([`LiveEnv::slot_use`]).
    pub(super) slot_blockers: Mutex<HashMap<String, Arc<Vec<bool>>>>,
}

impl<'a> LiveEnv<'a> {
    /// Build the environment: `other_mod_mounts` are the mounts other active Magnolia mods (and
    /// earlier parts of this mod) replace. Enabled modes: every mode of the install but the
    /// current `disabled_modes`. `locale` is corrected to an installed one ([`client_locale`]).
    pub fn new(index: &'a GameIndex, locale: &str, catalog: &Catalog, other_mod_mounts: &[String]) -> Self {
        let locale = client_locale(index, locale);
        let detected: Vec<String> =
            pack::detect_mounted_containers(index, catalog).into_iter().map(|(r, _)| r).collect();
        let mut not_stock: Vec<String> = detected.iter().chain(other_mod_mounts).map(|r| norm_path(r)).collect();
        not_stock.sort();
        not_stock.dedup();
        let by_mods: Vec<String> = other_mod_mounts
            .iter()
            .filter_map(|m| index.rel(m).filter(|r| norm_path(r) == norm_path(m)).map(str::to_string))
            .collect();
        // A container another tool mounted is checked as a pair with ours like another mod's, not only
        // left out of the stock comparison.
        let mut mounts: Vec<String> = by_mods.iter().cloned().chain(detected).collect();
        mounts.sort_by_key(|r| norm_path(r));
        mounts.dedup_by_key(|r| norm_path(r));
        let planned = planned_mounts();
        let universe = mode_universe(index);
        let co_mounted = mounts
            .into_iter()
            .map(|rel| {
                let by_mod = by_mods.iter().any(|m| norm_path(m) == norm_path(&rel));
                let whose = if by_mod { "another mod's" } else { "another tool's" };
                CoMount::read(index, &locale, catalog, &universe, &planned, rel, whose)
            })
            .collect();
        let enabled = enabled_modes(&universe);
        let unreadable = index
            .unreadable_wads()
            .iter()
            .filter(|(r, _)| !not_stock.contains(&norm_path(r)))
            .map(|(r, e)| (r.clone(), e.clone(), modes_of(index, r, &locale, &universe)))
            .filter(|(_, _, ms)| !ms.is_empty())
            .collect();
        LiveEnv {
            index,
            locale,
            not_stock,
            patched: Vec::new(),
            universe,
            enabled,
            co_mounted,
            unreadable,
            written_memo: Mutex::default(),
            slot_blockers: Mutex::default(),
        }
    }

    /// Same environment where the WADs `patched` (slots patched in place) are never free mounts.
    pub fn with_patched(mut self, patched: impl IntoIterator<Item = String>) -> Self {
        self.patched = patched.into_iter().map(|w| norm_path(&w)).collect();
        self
    }

    /// The replaceable mounts not held by another mod or another tool, in preference order, minus
    /// the WADs holding slots patched in place (a container would hide them).
    pub fn free_mounts(&self) -> Vec<ReplaceableMount> {
        replaceable_mounts(self.index, &self.locale)
            .into_iter()
            .filter(|m| !self.not_stock.contains(&norm_path(&m.rel)) && !self.patched.contains(&norm_path(&m.rel)))
            .collect()
    }

    /// WADs left out of stock ownership queries when a container goes to `mount`.
    pub(super) fn excluded_for(&self, mount: &str) -> Vec<String> {
        let mut v = self.not_stock.clone();
        v.push(norm_path(mount));
        v
    }
}
