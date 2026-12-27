//! The categories of the library, and a first guess of the one a mod belongs to. Only shown: nothing
//! that is applied depends on them.

use super::{ModParts, PartKind};
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::formats::wad::WadName;
use crate::game::index::GameIndex;
use crate::packing::pack::is_mode_map_wad;

/// The categories of the library, in the order they are shown: `(key stored in the library, label)`.
pub const CATEGORIES: [(&str, &str); 10] = [
    ("skin", "Champion Skin"),
    ("map", "Map Skin"),
    ("ui", "UI"),
    ("vfx", "VFX"),
    ("loading_screen", "Loading Screen"),
    ("sfx", "SFX"),
    ("voiceover", "Voiceover"),
    ("announcer", "Announcer"),
    ("font", "Font"),
    ("misc", "Miscellaneous"),
];

/// The key in [`CATEGORIES`] for a stored `key`, which an older version may have written (`hud`, `other`).
pub fn known_category(key: &str) -> &'static str {
    let key = if key == "hud" { "ui" } else { key };
    CATEGORIES.iter().find(|(k, _)| *k == key).map_or("misc", |(k, _)| k)
}

/// A first guess of a mod's category (a key of [`CATEGORIES`]). The user has the last word.
///
/// Decided from the mod's files and where they land in the install (each entry's WAD, plus the WADs
/// holding its `game_data.yaml` targets), in this order:
/// 1. "VFX" in the mod's name -> `vfx` (its files look like a skin's);
/// 2. a skin BIN anywhere -> `skin`;
/// 3. only sounds -> `announcer`, `voiceover` or `sfx`;
/// 4. any game-mode map WAD (`DATA/FINAL/Maps/Shipping/Map<N>…`) -> `map`;
/// 5. a font file and no texture -> `font`;
/// 6. only files named after the loading screen -> `loading_screen`;
/// 7. any UI WAD (`UI[.<locale>].wad.client`), bootstrap WAD or font file -> `ui`;
/// 8. any champion WAD (installed under `DATA/FINAL/Champions/`) -> `skin`;
/// 9. otherwise `misc`.
///
/// UI comes before champion WADs so HUD mods that also restyle champion portraits stay `ui`.
/// Without an index, WADs are located by file name only (no champion detection).
pub fn category(loaded: &LoadedMod, parts: &ModParts, index: Option<&GameIndex>) -> &'static str {
    let path = |e: &ModEntry| e.path_hint.as_deref().unwrap_or_default().to_ascii_lowercase();
    let only = |test: &dyn Fn(&ModEntry) -> bool| {
        !loaded.entries.is_empty() && loaded.game_data_yaml.is_none() && loaded.entries.iter().all(test)
    };
    if loaded.meta.name.to_ascii_lowercase().contains("vfx") {
        return "vfx";
    }
    if !parts.skin_bins.is_empty() {
        return "skin";
    }
    // Locate every WAD the mod touches.
    let mut wads: Vec<String> = Vec::new();
    for e in &loaded.entries {
        let rel = index.and_then(|ix| ix.rel(&e.wad).map(str::to_string)).unwrap_or_else(|| e.wad.clone());
        if !wads.contains(&rel) {
            wads.push(rel);
        }
    }
    if let Some(ix) = index {
        for m in &parts.modules {
            for o in ix.owners_of(m.target_hash) {
                if !wads.iter().any(|w| w == o) {
                    wads.push(o.to_string());
                }
            }
        }
    }
    let stem = |w: &str| WadName::parse(w).map(|n| n.stem).unwrap_or_default();
    // Without an index, a bare file name cannot be located: accept `map<digits>` names too.
    let is_map = |w: &str| {
        is_mode_map_wad(w)
            || (!w.contains('/') && {
                let s = stem(w);
                s.len() > 3 && s.starts_with("map") && s.as_bytes()[3].is_ascii_digit()
            })
    };
    // Wwise banks (`BKHD`) and packages (`r3d2`, version 1).
    if only(&|e| e.data.starts_with(b"BKHD") || e.data.starts_with(b"r3d2\x01\0\0\0")) {
        // Speech is in the WADs of a language. The one of a map is the announcer.
        let speech =
            |e: &ModEntry| path(e).contains("/vo/") || WadName::parse(&e.wad).is_some_and(|n| n.locale.is_some());
        return if !loaded.entries.iter().any(speech) {
            "sfx"
        } else if wads.iter().any(|w| is_map(w)) || loaded.entries.iter().any(|e| path(e).contains("announcer")) {
            "announcer"
        } else {
            "voiceover"
        };
    }
    if wads.iter().any(|w| is_map(w)) || parts.parts.contains(&PartKind::MapGameData) {
        return "map";
    }
    // Fonts: by name, or by the sfnt magic (TrueType 0x00010000, `true`, collections `ttcf`, CFF `OTTO`).
    let is_font = |e: &ModEntry| {
        e.path_hint.as_deref().is_some_and(|p| {
            let l = p.to_ascii_lowercase();
            l.ends_with(".ttf") || l.ends_with(".otf") || l.ends_with(".ttc")
        }) || [&[0u8, 1, 0, 0][..], b"true", b"ttcf", b"OTTO"].iter().any(|m| e.data.starts_with(m))
    };
    let ui_wad = |w: &str| {
        let s = stem(w);
        s == "ui" || s.starts_with("bootstrap")
    };
    let fonts = loaded.entries.iter().any(is_font);
    if fonts && !loaded.entries.iter().any(|e| e.data.starts_with(b"TEX\0") || e.data.starts_with(b"DDS ")) {
        return "font";
    }
    if only(&|e| path(e).contains("loadscreen") || path(e).contains("loadingscreen")) {
        return "loading_screen";
    }
    if fonts || wads.iter().any(|w| ui_wad(w)) {
        return "ui";
    }
    if let Some(ix) = index {
        if wads.iter().any(|w| ix.champion_of(w).is_some()) {
            return "skin";
        }
    }
    "misc"
}
