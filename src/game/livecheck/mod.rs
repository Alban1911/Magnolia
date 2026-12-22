//! Container validity against the live install, per game mode, and the mounts a container may
//! replace.
//!
//! What the game does:
//! - It mounts a fixed list of WADs in a fixed order ([`fixed_mount_order`]), then the map's WADs, then
//!   the champions of the match (the local player's first). When two mounted WADs hold the same path,
//!   the one mounted LATER serves it.
//! - Cross-WAD consistency: a path present in two WADs mounted in the same match must have the same
//!   `(checksum, usz)` in both, or the game refuses to mount ("WadFile mount failed - Problem:
//!   Inconsistent"). The game only compares the WADs mounted in the current match, which includes the
//!   champions of the match, so a conflict with ANY champion is an error (any champion can be played).
//! - A type-4 (subchunked) entry served from a renamed WAD is unreadable (the engine looks up
//!   `<mounted name>.subchunktoc`). A container at position `p` serves every path it shares with a
//!   WAD mounted before `p`, so none of those may be type 4 in the container.
//! - Only three WADs may be replaced ([`replaceable_mounts`]): `Audio.wad.client` (#5, empty),
//!   `Maps/Shipping/Common.<loc>.wad.client` (#12, dead legacy emote/event voice-over) and
//!   `UI.<loc>.wad.client` (#10, end-of-game banners). They are core WADs: mounted in every mode, at the
//!   same positions, so one set of rules covers them all.
//!
//! Game modes ([`GameMode`], [`comounted_wads`]): which WADs are mounted together. Summoner's Rift
//! (`Map11`), ARAM (`Map12`), Arena (`Map30`) and Brawl/event maps (`Map453`) mount the same core WADs at
//! the same positions, then their own map WADs. Any other installed `Maps/Shipping/Map<N>` family is
//! treated as a League mode too. TFT is no mode: its WADs ([`is_tft_wad`]) are mounted in none. Every
//! installed champion WAD (base + client locale) is treated as co-mounted in every mode. WADs of other
//! locales are never co-mounted. To be on the safe side, a WAD whose mode cannot be told from its name
//! (a new or renamed WAD, `ChampionSplashes`, `Online`, ...) counts as co-mounted in every mode, and one
//! whose table of contents cannot be read breaks every container in the modes mounting it.
//!
//! The modes the user does not play are an input ([`set_disabled_modes`], none by default): a container
//! is valid when no rule breaks in an enabled mode; what breaks only in disabled modes becomes ONE
//! warning ([`LiveEnv::mode_warning`]: "turn the patcher off before playing" them).
//!
//! [`container_findings`] and [`pair_findings`] read only the [`GameIndex`] and TOCs they are given (no
//! download, no cache), so the catalog refresh uses them too. [`LiveEnv`] adds the apply context
//! (non-stock WADs, other mods' containers, enabled modes, the download cache).
//!
//! Validity needs the container's full TOC (the catalog has no checksums), read from the downloaded
//! container ([`ContainerStore`]). Findings are cached in memory and in `<cache>/validity.json`
//! (keyed by the install, the container, the mount and the non-stock WADs; independent of the enabled
//! modes). Appliers re-check the downloaded file right before writing anything
//! ([`LiveEnv::recheck_file`]).
//!
//! [`GameIndex`]: crate::game::index::GameIndex

mod co_mounted;
mod env;
mod findings;
mod modes;
mod mounts;
mod slots;
mod store;
mod validity;

pub(crate) use co_mounted::PlannedMountsGuard;
pub use co_mounted::{plan_mounts, recheck_mounted};
pub use env::LiveEnv;
pub use findings::{container_findings, pair_findings, Finding};
pub use modes::{
    comounted_wads, default_modes, disabled_modes, enabled_modes, is_tft_wad, mode_key, mode_universe, parse_mode_key,
    rules_key, set_disabled_modes, GameMode,
};
pub(crate) use modes::{known_modes, modes_of, verdict_key};
pub(crate) use mounts::co_mountable;
pub use mounts::{
    client_locale, fixed_mount_order, is_boot_wad, mount_position, replaceable_mount, replaceable_mounts, MountPos,
    ReplaceableMount,
};
pub use slots::is_mode_warning;
pub use store::ContainerStore;
pub use validity::Validity;

/// Version of the validity rules; part of every cache key (bump when the rules change).
const RULES_VERSION: &str = "v4";

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
mod tests;
