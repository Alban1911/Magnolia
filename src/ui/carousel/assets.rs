//! Auto-generated (`v5`) and user-overridden Champ Select background & tile PNG cache.

use super::index::refresh_index;
use crate::art;
use crate::files::write_atomic;
use crate::formats::mod_reader::load_mod;
use crate::log;
use crate::ui::library::LibraryMod;
use crate::ui::preview::extract_champ_select_sources;
use crate::ui::state::SharedApp;
use anyhow::{Context, Result};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArtKind {
    Background,
    Tile,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ArtStatus {
    pub(crate) has_bg: bool,
    pub(crate) has_tile: bool,
    pub(crate) bg_scanned: bool,
    pub(crate) tile_scanned: bool,
    pub(crate) custom_bg: bool,
    pub(crate) custom_tile: bool,
    pub(crate) bg_version: u64,
    pub(crate) tile_version: u64,
}

impl ArtKind {
    /// Of the pictures made from the mod. Those the user chose are in `custom_…`.
    pub(super) fn folder(self) -> &'static str {
        match self {
            ArtKind::Background => "bg",
            ArtKind::Tile => "tile",
        }
    }
}

fn auto_path(app: &SharedApp, kind: ArtKind, id: &str) -> PathBuf {
    app.champ_select_art_dir().join(kind.folder()).join(format!("{id}.png"))
}

fn custom_path(app: &SharedApp, kind: ArtKind, id: &str) -> PathBuf {
    app.champ_select_art_dir().join(format!("custom_{}", kind.folder())).join(format!("{id}.png"))
}

/// Marker written when a mod was scanned and contains no custom art for `kind` (so the League
/// client plays the game's real splash/tile and Magnolia skips re-reading the archive).
fn none_path(app: &SharedApp, kind: ArtKind, id: &str) -> PathBuf {
    app.champ_select_art_dir().join(kind.folder()).join(format!("{id}.none"))
}

/// Effective path served to both the League Client and Magnolia's own preview UI (custom wins).
pub(super) fn effective_path(app: &SharedApp, kind: ArtKind, id: &str) -> Option<(PathBuf, bool)> {
    let custom = custom_path(app, kind, id);
    if custom.is_file() {
        return Some((custom, true));
    }
    let auto = auto_path(app, kind, id);
    if auto.is_file() {
        return Some((auto, false));
    }
    None
}

/// Another number after every change of the file at `path`. 0: there is none.
pub(super) fn version_of(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

pub(crate) fn art_status(app: &SharedApp, id: &str) -> ArtStatus {
    let bg = effective_path(app, ArtKind::Background, id);
    let tile = effective_path(app, ArtKind::Tile, id);
    let bg_scanned = bg.is_some() || none_path(app, ArtKind::Background, id).is_file();
    let tile_scanned = tile.is_some() || none_path(app, ArtKind::Tile, id).is_file();
    ArtStatus {
        has_bg: bg.is_some(),
        has_tile: tile.is_some(),
        bg_scanned,
        tile_scanned,
        custom_bg: bg.as_ref().is_some_and(|(_, c)| *c),
        custom_tile: tile.as_ref().is_some_and(|(_, c)| *c),
        bg_version: bg.as_ref().map_or(0, |(p, _)| version_of(p)),
        tile_version: tile.as_ref().map_or(0, |(p, _)| version_of(p)),
    }
}

/// Read the effective PNG bytes for `kind` of mod `id` (generating on demand if missing).
pub(crate) fn read_effective_art(app: &SharedApp, kind: ArtKind, id: &str) -> Option<Vec<u8>> {
    // Also because the page may ask for anything.
    let m = app.mods.lock().unwrap().iter().find(|m| m.id == id).cloned()?;
    if let Some((path, _)) = effective_path(app, kind, id) {
        return fs::read(path).ok();
    }
    let _ = ensure_auto_art(app, &m);
    let (path, _) = effective_path(app, kind, id)?;
    fs::read(&path).ok()
}

/// Decode user-provided image bytes, run through the `v5` composer for `kind`, and persist as custom override.
pub(crate) fn save_custom_art(app: &SharedApp, id: &str, kind: ArtKind, source_bytes: &[u8]) -> Result<()> {
    let rgb = art::decode_to_rgb(source_bytes).context("could not decode the chosen image")?;
    let png = match kind {
        ArtKind::Background => art::generate_background_png(&rgb)?,
        ArtKind::Tile => art::generate_tile_png(&rgb)?,
    };
    let dest = custom_path(app, kind, id);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    write_atomic(&dest, &png)?;
    refresh_index(app);
    Ok(())
}

/// Remove a user's custom override for `kind`, falling back to the auto-generated PNG.
pub(crate) fn reset_custom_art(app: &SharedApp, id: &str, kind: ArtKind) {
    let _ = fs::remove_file(custom_path(app, kind, id));
    refresh_index(app);
}

/// Remove all cached & custom Champ Select art for a deleted mod.
pub(crate) fn remove_mod_art(app: &SharedApp, id: &str) {
    for kind in [ArtKind::Background, ArtKind::Tile] {
        let _ = fs::remove_file(auto_path(app, kind, id));
        let _ = fs::remove_file(none_path(app, kind, id));
        let _ = fs::remove_file(custom_path(app, kind, id));
    }
}

/// Keep user custom art when replacing a mod with a newer version.
pub(crate) fn migrate_custom_art(app: &SharedApp, old_id: &str, new_id: &str) {
    for kind in [ArtKind::Background, ArtKind::Tile] {
        let old = custom_path(app, kind, old_id);
        let new = custom_path(app, kind, new_id);
        if old.is_file() && !new.is_file() {
            if let Some(parent) = new.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::rename(&old, &new);
        }
    }
}

/// Bump when auto-art source priority or output sizing changes so stale cached `bg/` & `tile/`
/// PNGs regenerate automatically (custom user overrides in `custom_bg/` / `custom_tile/` stay).
const ART_CACHE_VERSION: &str = "3";

fn ensure_cache_version(app: &SharedApp) {
    let dir = app.champ_select_art_dir();
    let marker = dir.join(".version");
    if fs::read_to_string(&marker).ok().as_deref().map(str::trim) == Some(ART_CACHE_VERSION) {
        return;
    }
    let _ = fs::remove_dir_all(dir.join("bg"));
    let _ = fs::remove_dir_all(dir.join("tile"));
    if fs::create_dir_all(&dir).is_ok() {
        let _ = write_atomic(&marker, ART_CACHE_VERSION.as_bytes());
    }
}

fn cache_is_fresh(source: &Path, cached: &Path) -> bool {
    let src_mtime = fs::metadata(source).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    let Ok(dst_mtime) = fs::metadata(cached).and_then(|m| m.modified()) else { return false };
    dst_mtime >= src_mtime
}

fn auto_art_is_fresh(source: &Path, png: &Path, none_marker: &Path) -> bool {
    cache_is_fresh(source, png) || cache_is_fresh(source, none_marker)
}

/// Generate auto background + tile PNGs for one skin mod if missing or stale. Skins without any
/// bundled `background.*`, `image.*`, or in-WAD splash/icon are marked `.none` so the League
/// client plays the game's real splash/tile natively. Returns `true` if art changed.
fn ensure_auto_art(app: &SharedApp, m: &LibraryMod) -> Result<bool> {
    if m.category != "skin" {
        return Ok(false);
    }
    ensure_cache_version(app);
    let bg_dest = auto_path(app, ArtKind::Background, &m.id);
    let tile_dest = auto_path(app, ArtKind::Tile, &m.id);
    let bg_none = none_path(app, ArtKind::Background, &m.id);
    let tile_none = none_path(app, ArtKind::Tile, &m.id);
    let src_path = Path::new(&m.mod_path);
    let needs_bg = !auto_art_is_fresh(src_path, &bg_dest, &bg_none);
    let needs_tile = !auto_art_is_fresh(src_path, &tile_dest, &tile_none);
    if !needs_bg && !needs_tile {
        return Ok(false);
    }

    // One that can't be read now is looked at again later.
    let (bg_src, icon_src) = extract_champ_select_sources(&load_mod(src_path)?);

    if let Some(p) = bg_dest.parent() {
        fs::create_dir_all(p)?;
    }
    if let Some(p) = tile_dest.parent() {
        fs::create_dir_all(p)?;
    }

    let mut wrote = false;
    match bg_src {
        Some(bg_rgb) => {
            if needs_bg && needs_tile && icon_src.is_none() {
                let (bg_png, tile_png) = art::generate_champ_select_assets(&bg_rgb)?;
                write_atomic(&bg_dest, &bg_png)?;
                write_atomic(&tile_dest, &tile_png)?;
                let _ = fs::remove_file(&bg_none);
                let _ = fs::remove_file(&tile_none);
                wrote = true;
            } else {
                if needs_bg {
                    let bg_png = art::generate_background_png(&bg_rgb)?;
                    write_atomic(&bg_dest, &bg_png)?;
                    let _ = fs::remove_file(&bg_none);
                    wrote = true;
                }
                if needs_tile {
                    let tile_png = match icon_src {
                        Some(ref icon) => art::format_icon_tile_png(icon)?,
                        None => art::generate_tile_png(&bg_rgb)?,
                    };
                    write_atomic(&tile_dest, &tile_png)?;
                    let _ = fs::remove_file(&tile_none);
                    wrote = true;
                }
            }
        }
        None => {
            if needs_bg {
                let _ = fs::remove_file(&bg_dest);
                let _ = write_atomic(&bg_none, b"");
            }
            if needs_tile {
                if let Some(ref icon) = icon_src {
                    let tile_png = art::format_icon_tile_png(icon)?;
                    write_atomic(&tile_dest, &tile_png)?;
                    let _ = fs::remove_file(&tile_none);
                    wrote = true;
                } else {
                    let _ = fs::remove_file(&tile_dest);
                    let _ = write_atomic(&tile_none, b"");
                }
            }
        }
    }
    Ok(wrote)
}

/// Make the missing pictures in the background, those of the skins that are offered first, and offer them.
pub(crate) fn warm_async(app: Arc<SharedApp>) {
    {
        let mut running = app.carousel_warming.lock().unwrap();
        if *running {
            return;
        }
        *running = true;
    }
    thread::spawn(move || {
        let _guard = WarmGuard(app.clone());

        let mods = app.mods.lock().unwrap().clone();
        let mut skins: Vec<LibraryMod> = mods.into_iter().filter(|m| m.category == "skin").collect();
        // Warm Champ Select-enabled skins first so the live carousel gets art right away.
        skins.sort_by_key(|m| !m.enabled);

        // Invalidate outdated auto-art caches before building the initial index.
        ensure_cache_version(&app);

        // Write an initial index immediately with whatever art is already cached.
        refresh_index(&app);

        // Generate any missing/stale v5 background + tile PNGs.
        let mut updated = false;
        for m in &skins {
            match ensure_auto_art(&app, m) {
                Ok(true) => {
                    updated = true;
                    refresh_index(&app);
                }
                Ok(false) => {}
                Err(e) => log::warn(format!("champ select art for {} skipped: {e:#}", m.name)),
            }
        }
        if updated {
            refresh_index(&app);
        }
    });
}

struct WarmGuard(Arc<SharedApp>);
impl Drop for WarmGuard {
    fn drop(&mut self) {
        *self.0.carousel_warming.lock().unwrap_or_else(|p| p.into_inner()) = false;
    }
}
