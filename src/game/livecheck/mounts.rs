//! Where the game mounts each WAD, and the three mounts a container may replace.

use crate::files::norm_path;
use crate::formats::wad::{self, WadName};
use crate::game::index::GameIndex;
use crate::game::livecheck::modes::map_number;

/// WADs the game opens in every game, in mount order (as traced in real games). Game-relative,
/// canonical spelling; `locale` is the client locale (`ll_CC`). The map's WADs come after these (Summoner's Rift: `Map11`, then
/// `Map11.<loc>`; every game-mode map takes that place), then the champions of the match.
pub fn fixed_mount_order(locale: &str) -> Vec<String> {
    vec![
        "DATA/FINAL/Bootstrap.windows.wad.client".to_string(),
        "DATA/FINAL/Global.wad.client".to_string(),
        "DATA/FINAL/Scripts.wad.client".to_string(),
        "DATA/FINAL/UI.wad.client".to_string(),
        "DATA/FINAL/Audio.wad.client".to_string(),
        "DATA/FINAL/Shaders/Shaders.wad.client".to_string(),
        "DATA/FINAL/ShaderCache.dx11.wad.client".to_string(),
        "DATA/FINAL/DATA.wad.client".to_string(),
        format!("DATA/FINAL/Localized/Global.{locale}.wad.client"),
        format!("DATA/FINAL/UI.{locale}.wad.client"),
        "DATA/FINAL/Maps/Shipping/Common.wad.client".to_string(),
        format!("DATA/FINAL/Maps/Shipping/Common.{locale}.wad.client"),
    ]
}

/// The startup WAD ([`is_boot_wad`]): the first of [`fixed_mount_order`].
const BOOT_WAD: &str = "DATA/FINAL/Bootstrap.windows.wad.client";

/// Is `rel` the WAD the game reads at startup on its own? The game opens
/// `Bootstrap.windows.wad.client` (mount #1) alone, and every other WAD together about two seconds
/// later. In between it reads startup files from it (fonts and their configuration), and crashes when
/// one of them names a path in a container. So what is written there must not need a container: no
/// stub, no reference rewritten to a container path. A path it shares with a later-mounted WAD is
/// served by that WAD once everything is mounted, but what the game read at startup stays as it was: a
/// font configuration changed in the UI WAD only is never used. `planning::overrides` places such files
/// inside the startup WAD (`overrides/boot.rs`).
pub fn is_boot_wad(rel: &str) -> bool {
    norm_path(rel) == norm_path(BOOT_WAD)
}

/// Position (1-based) of the map WAD of the game mode being played.
const MAP_POS: u32 = 13;
/// Position of the map's locale WAD.
const MAP_LOCALE_POS: u32 = 14;
/// Champion WADs mount after everything above (local player's champion first).
const CHAMPION_POS: u32 = 15;

/// Where an installed WAD mounts, relative to the fixed order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountPos {
    /// Known position (1-based): the fixed list, the map (13), its locale WAD (14), champions (15).
    At(u32),
    /// Not seen in the traced games (e.g. a new or renamed WAD): position unknown.
    Unknown,
}

/// Mount position of the installed WAD `rel` for a client in `locale`.
pub fn mount_position(index: &GameIndex, rel: &str, locale: &str) -> MountPos {
    let n = norm_path(rel);
    if let Some(i) = fixed_mount_order(locale).iter().position(|f| norm_path(f) == n) {
        return MountPos::At(i as u32 + 1);
    }
    if index.champion_of(rel).is_some() {
        return MountPos::At(CHAMPION_POS);
    }
    if map_number(rel).is_some() {
        let loc = WadName::parse(rel).and_then(|w| w.locale);
        return MountPos::At(if loc.is_some() { MAP_LOCALE_POS } else { MAP_POS });
    }
    MountPos::Unknown
}

/// Does `rel` mount before position `position`? `None` when its position is unknown.
pub(super) fn mounted_before(index: &GameIndex, rel: &str, locale: &str, position: u32) -> Option<bool> {
    match mount_position(index, rel, locale) {
        MountPos::At(q) => Some(q < position),
        MountPos::Unknown => None,
    }
}

/// True when the installed WAD `rel` can be mounted in a game of a `locale` client: no locale
/// segment, or the client's.
pub(crate) fn co_mountable(rel: &str, locale: &str) -> bool {
    WadName::parse(rel).is_none_or(|w| w.locale.is_none_or(|l| l.eq_ignore_ascii_case(locale)))
}

/// The client locale to check and plan with: `requested` (any case) when the install has WADs of
/// that locale, else the install's own ([`GameIndex::detect_locale`]), else `requested`
/// canonicalized. A locale setting that names no installed locale (another account's, a typo)
/// would leave every `<name>.<locale>.wad.client` of the install out of the checks.
pub fn client_locale(index: &GameIndex, requested: &str) -> String {
    let requested = requested.trim();
    if let Some(l) = index.installed_locales().into_iter().find(|l| l.eq_ignore_ascii_case(requested)) {
        return l;
    }
    index.detect_locale().unwrap_or_else(|| {
        if wad::is_locale_segment(requested) {
            wad::canonical_locale(requested)
        } else {
            requested.to_string()
        }
    })
}

/// A WAD Magnolia may replace by a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaceableMount {
    /// Game-relative path as installed (real case).
    pub rel: String,
    /// Mount position (1-based).
    pub pos: u32,
    /// What the user loses while a container replaces it (`None`: nothing).
    pub warning: Option<String>,
}

/// The mounts Magnolia may replace, in preference order, those installed: `Audio.wad.client`
/// (#5, empty), `Maps/Shipping/Common.<loc>.wad.client` (#12, legacy emote/event voice-over the
/// game no longer plays), `UI.<loc>.wad.client` (#10: its end-of-game banners are not shown while
/// it is replaced). Nothing else: other WADs carry live content (champion voice-over, announcer,
/// shaders) or are never opened (`Online.wad.client`).
pub fn replaceable_mounts(index: &GameIndex, locale: &str) -> Vec<ReplaceableMount> {
    let wanted: [(String, u32); 3] = [
        ("DATA/FINAL/Audio.wad.client".to_string(), 5),
        (format!("DATA/FINAL/Maps/Shipping/Common.{locale}.wad.client"), 12),
        (format!("DATA/FINAL/UI.{locale}.wad.client"), 10),
    ];
    let mut out = Vec::new();
    for (w, pos) in wanted {
        // Exact Game-relative lookup (a bare file name could match another folder's WAD).
        let Some(rel) = index.rel(&w).filter(|r| norm_path(r) == norm_path(&w)).map(str::to_string) else { continue };
        let warning = (pos == 10).then(|| {
            let n = index.toc(&rel).map(|t| t.len()).unwrap_or(0);
            format!(
                "{rel} is replaced by a container while this mod is active: its {n} stock file(s) (the end-of-game Victory/Defeat banners) are not shown"
            )
        });
        out.push(ReplaceableMount { rel, pos, warning });
    }
    out
}

/// The [`ReplaceableMount`] for `rel`, if it is one.
pub fn replaceable_mount(index: &GameIndex, locale: &str, rel: &str) -> Option<ReplaceableMount> {
    replaceable_mounts(index, locale).into_iter().find(|m| norm_path(&m.rel) == norm_path(rel))
}
