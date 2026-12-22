//! Keeps the container catalog valid for the installed game, patch after patch.
//!
//! A *container* is an old-patch, Riot-signed WAD that Magnolia hardlinks over one of the three
//! replaceable mounts (`livecheck::replaceable_mounts`: `Audio.wad.client`,
//! `Maps/Shipping/Common.<loc>.wad.client`, `UI.<loc>.wad.client`) and whose entries ("slots") it
//! rewrites with mod data. Whether a container is usable depends on the installed game and on the
//! game modes the user plays, so it is re-checked whenever Riot patches the game or the mode
//! setting changes. The rules are those of [`crate::game::livecheck`]; this module applies them to
//! candidates it only knows by their table of contents:
//!
//! 1. **Signing key.** The game only mounts WADs signed with its current key. Riot's empty WADs
//!    (272 bytes, 0 entries) are byte-identical across every file and patch signed with the same
//!    key, so comparing the signature of an empty WAD of the container's patch with one of the
//!    install tells whether the keys match ([`key_fingerprint`]).
//! 2. **Validity per mount and game mode** (`livecheck::container_findings`). At each replaceable
//!    mount: every path the container shares with an installed WAD mounted in some game mode must
//!    have the same (checksum, size) (else the game refuses the mount, "Inconsistent"; a conflict
//!    with any champion WAD counts, since any champion can be in the match), and no shared path may
//!    be type 4 in the container when the other WAD mounts before that mount or at an unknown
//!    position (a type-4 entry served from a renamed WAD is unreadable). Each finding names the
//!    game modes it breaks. A container is valid at a mount when nothing breaks in a mode the user
//!    plays (`livecheck::disabled_modes`, default: all of them); what breaks only in disabled
//!    modes is recorded, and mods using it carry the warning "turn the patcher off before playing
//!    <mode>".
//! 3. **Usable slots.** Type-0 and type-3 entries whose path hash exists in no installed WAD
//!    mounted in an enabled mode and in no champion WAD (a slot existing in a WAD mounted earlier
//!    would override that WAD's file; one mounted later would shadow the mod), not at a path the
//!    engine opens by name (`pack::engine_probed`, checked when the slot's name is known), stored
//!    in a chunk of their own (not flagged duplicate, offset not shared, so writing one never
//!    changes another entry), and non-empty. Slots that only WADs of disabled modes hold stay
//!    usable (counted in the report). Slot names do not matter (any slot can host any asset through
//!    `pathsynth`), so no hash list is needed; names already known are kept for information.
//! 4. **Pairs** (`livecheck::pair_findings`). Two containers mounted together must agree on every
//!    shared path, and the later-mounted one must not serve a shared path as type 4. Among the
//!    valid versions of one WAD path the refresh prefers the ones compatible with the containers
//!    picked for the other paths ([`select`]); the catalog lists the pairs that cannot be
//!    mounted together at any of their valid mounts (`ContainerWad::incompatible_with`).
//!
//! The catalog records every finding per container and mount, with the modes it breaks, under a
//! verdict key (`livecheck::verdict_key`: install, locale, rules and mode setting, non-stock WADs);
//! `LiveEnv::validity` reuses those verdicts instead of reading the container when its key matches.
//!
//! WADs that currently hold a mounted container (detected by header identity with a candidate,
//! by `pack::detect_mounted_containers`, or reported by the caller from Magnolia's own state)
//! are left out of the live side: their TOC is not the stock one. The report lists them.
//!
//! Candidates: a seed list embedded in the binary (`seeds.json`: WADs of past patches that belong to no
//! champion, each with the CDN location of the chunks holding its header + TOC), the non-champion
//! containers of the previous catalog, containers found by earlier deep rescans, and an optional deep
//! rescan of newer patches through a public manifest index (github.com/Morilli/riot-manifests, EUW1
//! windows `lol-game-client`).
//!
//! Network: re-verifying the seeds fetches only each candidate's TOC chunks from Riot's CDN
//! (a few KB to ~110 KB each, cached in `<state>/cache/tocs` since they never change), falling
//! back to the release manifest (15-23 MB each) when a seed has no chunk list. The deep rescan
//! is opt-in and additionally reads the GitHub index and one manifest per scanned patch. Nothing
//! else is contacted and nothing about the user is sent.

use crate::catalog::major_minor;
use crate::formats::wad;

mod candidate;
mod deep;
mod evaluate;
mod fetch;
mod live;
mod refresh;
mod report;
mod seeds;
mod select;

pub(crate) use fetch::{cached_head, cached_toc};
pub use refresh::{refresh, refresh_reason, RefreshOptions};
pub use report::{last_report, report_path, RefreshReport};

/// Receives the steps of a refresh, short and human-readable.
type Progress<'a> = &'a (dyn Fn(String) + Sync);

/// Signing-key fingerprint of an empty v3 WAD (272 bytes, 0 entries): xxh3 of its 256-byte
/// signature. `None` for anything else.
fn key_fingerprint(empty_wad: &[u8]) -> Option<u64> {
    if empty_wad.len() != wad::V3_HEADER_LEN || &empty_wad[..2] != b"RW" || empty_wad[2] != 3 {
        return None;
    }
    let n = u32::from_le_bytes(empty_wad[268..272].try_into().unwrap());
    (n == 0).then(|| xxhash_rust::xxh3::xxh3_64(&empty_wad[4..260]))
}

fn key_hex(k: u64) -> String {
    format!("{k:016x}")
}

/// The patch `major.minor` as numbers, for comparing.
fn patch_key(p: &str) -> (u32, u32) {
    major_minor(p).unwrap_or((0, 0))
}

#[cfg(test)]
mod tests;
