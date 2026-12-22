//! The mods the user added: importing, editing, replacing and removing them.

use super::messages::LEAGUE_RUNS;
use super::preview::extract_mod_preview;
use super::state::SharedApp;
use crate::apply::state::is_league_running;
use crate::formats::mod_reader::{load_mod, LoadedMod};
use crate::game::index::GameIndex;
use crate::planning::asset::{detect_skin_bins, MAX_PROBED_SKIN_ID};
use crate::planning::classify::{category, classify_mod, default_skin_id, ModParts, PartKind, CATEGORIES};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct LibraryMod {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) author: String,
    pub(super) version: String,
    /// A key of `classify::CATEGORIES`: guessed on import, then the user's choice.
    pub(super) category: String,
    pub(super) champion: Option<String>,
    /// Stock skin slot the mod's skin parts replace (default: the detected skin id).
    pub(super) skin_id: u32,
    /// Skin ids of the skin BINs the mod ships (any champion), sorted. Empty for non-skin mods and
    /// for library entries imported by older versions.
    #[serde(default)]
    pub(super) shipped_skins: Vec<u32>,
    pub(super) format: String,
    pub(super) file_size: u64,
    pub(super) mod_path: String,
    pub(super) thumb_file: Option<String>,
    pub(super) enabled: bool,
    /// Its place in the order the mods were turned on, the last one highest: of two that change the same
    /// thing, that one stays ([`turn_on`]). 0 in older libraries.
    #[serde(default)]
    pub(super) enabled_at: u64,
    pub(super) added_at: u64,
}

/// Turn the mod `id` on (it becomes the last one turned on) or off.
pub(super) fn turn_on(mods: &mut [LibraryMod], id: &str, on: bool) {
    let next = mods.iter().map(|m| m.enabled_at).max().unwrap_or(0) + 1;
    if let Some(m) = mods.iter_mut().find(|m| m.id == id) {
        if on && !m.enabled {
            m.enabled_at = next;
        }
        m.enabled = on;
    }
}

/// What importing a file did.
pub(super) enum Imported {
    New(LibraryMod),
    /// The library has the very same file already, as this mod.
    Already(LibraryMod),
}

/// Whether two files hold the same bytes.
fn same_file(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (a, b) = (fs::File::open(a)?, fs::File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut a, mut b) = (BufReader::with_capacity(1 << 20, a), BufReader::with_capacity(1 << 20, b));
    loop {
        let (x, y) = (a.fill_buf()?, b.fill_buf()?);
        let n = x.len().min(y.len());
        if n == 0 || x[..n] != y[..n] {
            return Ok(x.is_empty() && y.is_empty());
        }
        a.consume(n);
        b.consume(n);
    }
}

/// The library id a mod named `raw` gets (before it is made unique).
fn sanitize_id(raw: &str) -> String {
    let mut s: String =
        raw.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    let trimmed = s.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "mod".to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}

/// Parts of a mod for display purposes. Never fails: without an install index a `game_data.yaml`
/// part cannot be routed, so only the skin parts (if any) are listed.
fn display_parts(loaded: &LoadedMod, index: Option<&GameIndex>) -> ModParts {
    classify_mod(loaded, index, &[]).unwrap_or_else(|_| {
        let skin_bins = detect_skin_bins(loaded);
        let mut parts = Vec::new();
        for b in &skin_bins {
            let p = PartKind::Skin { champion: b.champion.clone() };
            if !parts.contains(&p) {
                parts.push(p);
            }
        }
        ModParts { parts, skin_bins, modules: Vec::new() }
    })
}

/// Copy the mod file at `path` into the library, turned off.
pub(super) fn import_mod(app: &SharedApp, path: &Path) -> Result<Imported> {
    add_mod(app, path, true, false)
}

/// Add the mod file at `path` to the library, as a copy (`copy`) or where it is.
pub(super) fn add_mod(app: &SharedApp, path: &Path, copy: bool, enabled: bool) -> Result<Imported> {
    if !path.is_file() {
        bail!("file not found: {}", path.display());
    }
    let library = app.mods.lock().unwrap().clone();
    if let Some(m) = library.into_iter().find(|m| same_file(Path::new(&m.mod_path), path).unwrap_or(false)) {
        return Ok(Imported::Already(m));
    }
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext != "fantome" && ext != "modpkg" {
        bail!("only .fantome and .modpkg files are supported");
    }

    let loaded = load_mod(path).with_context(|| format!("failed to parse {}", path.display()))?;
    let game_dir = app.settings.lock().unwrap().game_dir.clone();
    let index = GameIndex::build(Path::new(&game_dir)).ok();
    let parts = display_parts(&loaded, index.as_ref());
    let champion = parts.champions().first().map(|c| c.to_string());
    let category = category(&loaded, &parts, index.as_ref()).to_string();
    let mut shipped_skins: Vec<u32> = parts.skin_bins.iter().map(|b| b.skin_id).collect();
    shipped_skins.sort_unstable();
    shipped_skins.dedup();

    let mut mods = app.mods.lock().unwrap();
    let base = sanitize_id(&loaded.meta.name);
    let taken = |id: &String| mods.iter().any(|m| m.id == *id);
    let id = std::iter::once(base.clone())
        .chain((2..).map(|n: u32| format!("{base}-{n}")))
        .find(|id| !taken(id))
        .expect("one of endless names is free");

    fs::create_dir_all(app.mods_dir())?;
    fs::create_dir_all(app.thumbs_dir())?;
    let mod_path = if copy {
        let dest = app.mods_dir().join(format!("{id}.{ext}"));
        fs::copy(path, &dest)?;
        dest
    } else {
        fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    };
    let picture = extract_mod_preview(&loaded, champion.is_some() || category == "skin");
    let thumb_file = picture.and_then(|(ext, bytes)| {
        let name = format!("{id}.{ext}");
        fs::write(app.thumbs_dir().join(&name), bytes).ok().map(|()| name)
    });

    let item = LibraryMod {
        id,
        name: loaded.meta.name.clone(),
        author: loaded.meta.author.clone(),
        version: loaded.meta.version.clone(),
        category,
        champion,
        skin_id: default_skin_id(&parts.skin_bins).unwrap_or(0),
        shipped_skins,
        format: loaded.meta.format.clone(),
        file_size: loaded.archive_size,
        mod_path: mod_path.to_string_lossy().into_owned(),
        thumb_file,
        enabled,
        enabled_at: 0,
        added_at: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
    };
    mods.push(item.clone());
    app.save_library(&mods)?;
    Ok(Imported::New(item))
}

/// The mod of the library `new` looks like another version of: same name, same author.
pub(super) fn earlier_version<'m>(mods: &'m [LibraryMod], new: &LibraryMod) -> Option<&'m LibraryMod> {
    let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
    mods.iter().rev().find(|m| {
        m.id != new.id && same(&m.name, &new.name) && same(&m.author, &new.author) && m.champion == new.champion
    })
}

/// Take the mod `id` out of the library, with the files of it that are ours. `false`: it is not there.
pub(super) fn delete_mod(app: &SharedApp, mods: &mut Vec<LibraryMod>, id: &str) -> bool {
    let Some(at) = mods.iter().position(|m| m.id == id) else { return false };
    let removed = mods.remove(at);
    // Only remove the mod file if it lives inside our managed library folder.
    let mp = Path::new(&removed.mod_path);
    if mp.starts_with(app.mods_dir()) {
        let _ = fs::remove_file(mp);
    }
    if let Some(tf) = &removed.thumb_file {
        let _ = fs::remove_file(app.thumbs_dir().join(tf));
    }
    true
}

/// Let the mod `new` take the place of the mod `old` ([`earlier_version`]), as the user set that one up.
/// True when the game must follow.
pub(super) fn replace_mod(app: &SharedApp, old: &str, new: &str) -> Result<bool> {
    let active = *app.patcher_active.lock().unwrap();
    let mut mods = app.mods.lock().unwrap();
    let was = mods.iter().find(|m| m.id == old).cloned().context("this mod is no longer in the library")?;
    let at = mods.iter().position(|m| m.id == new && new != old).context("this mod is no longer in the library")?;
    if active && was.enabled && is_league_running() {
        bail!(LEAGUE_RUNS);
    }
    let m = &mut mods[at];
    m.name = was.name;
    m.category = was.category;
    if m.shipped_skins == was.shipped_skins {
        m.skin_id = was.skin_id;
    }
    m.enabled = was.enabled;
    m.enabled_at = was.enabled_at;
    delete_mod(app, &mut mods, old);
    app.save_library(&mods)?;
    Ok(active && was.enabled)
}

/// Change what the user decides about the mod `id`: those of `name`, `category` (one of [`CATEGORIES`]) and
/// `skin_id` (the stock skin it replaces) that `edit` has, all or none. True when the mod is in the game and
/// must be applied again, for another skin.
pub(super) fn edit_mod(app: &SharedApp, edit: &Value) -> Result<bool> {
    let text = |k: &str| edit.get(k).and_then(|x| x.as_str()).map(str::trim);
    let active = *app.patcher_active.lock().unwrap();
    let mut mods = app.mods.lock().unwrap();
    let id = text("id").unwrap_or_default();
    let at = mods.iter().position(|m| m.id == id).context("this mod is no longer in the library")?;
    let mut m = mods[at].clone();
    if let Some(name) = text("name") {
        if name.is_empty() {
            bail!("the name cannot be empty");
        }
        m.name = name.to_string();
    }
    if let Some(category) = text("category") {
        if !CATEGORIES.iter().any(|(k, _)| *k == category) {
            bail!("unknown category '{category}'");
        }
        m.category = category.to_string();
    }
    if let Some(skin) = edit.get("skin_id") {
        let skin = skin.as_u64().filter(|&n| n <= MAX_PROBED_SKIN_ID as u64);
        m.skin_id = skin.with_context(|| format!("the skin must be a number from 0 to {MAX_PROBED_SKIN_ID}"))? as u32;
    }
    let resync = active && m.enabled && m.skin_id != mods[at].skin_id;
    if resync && is_league_running() {
        bail!(LEAGUE_RUNS);
    }
    let before = std::mem::replace(&mut mods[at], m);
    if let Err(e) = app.save_library(&mods) {
        mods[at] = before;
        return Err(e.context("the library could not be saved"));
    }
    Ok(resync)
}
