//! The mods the user added: importing, editing, replacing and removing them.

use super::messages::LEAGUE_RUNS;
use super::preview::extract_mod_preview;
use super::state::SharedApp;
use crate::apply::state::is_league_running;
use crate::files::norm_path;
use crate::formats::mod_reader::{load_mod, LoadedMod};
use crate::formats::wad::{self, WadName};
use crate::game::index::GameIndex;
use crate::planning::asset::characters_in;
use crate::planning::classify::{category, parts_to_show, ModParts, CATEGORIES};
use crate::planning::prepare::rebase_unknown_wads;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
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
    /// The skin whose official picture stands for a mod without one: the first the mod is for.
    #[serde(default)]
    pub(super) skin_id: u32,
    /// All of them, sorted. None: not known.
    #[serde(default)]
    pub(super) skin_ids: Vec<u32>,
    /// It changes files of several champions: no skin of `champion`, whatever it has for that one. `None`: not known.
    #[serde(default)]
    pub(super) pack: Option<bool>,
    /// `champion` and `skin_ids` are as good as they get ([`identify_skins`]). Older libraries lack some.
    #[serde(default)]
    pub(super) identified: bool,
    pub(super) format: String,
    pub(super) file_size: u64,
    pub(super) mod_path: String,
    pub(super) thumb_file: Option<String>,
    pub(super) enabled: bool,
    /// A skin that is in the game whether it is picked in champion select or not. Only while that offers the skins:
    /// `enabled` then means that it is offered.
    #[serde(default)]
    pub(super) always_active: bool,
    /// It was offered in champion select when that was turned off, and will be again ([`leave_champ_select`]).
    #[serde(default)]
    pub(super) offered: bool,
    /// Its place in the order the mods were turned on, the last one highest: of two that change the same
    /// thing, that one stays ([`turn_on`]). 0 in older libraries.
    #[serde(default)]
    pub(super) enabled_at: u64,
    pub(super) added_at: u64,
    /// How many files it counted on were missing when it was first looked at (`prepare::Repairs`): more later
    /// means that an update of the game took them away.
    #[serde(default)]
    pub(super) missing_files: Option<usize>,
}

/// The champion, its skins, and [`LibraryMod::pack`].
type Identity = (Option<String>, Vec<u32>, Option<bool>);

impl LibraryMod {
    /// Fill in what is not known yet.
    fn identify(&mut self, (champion, skin_ids, pack): Identity) {
        self.pack = self.pack.or(pack);
        self.champion = self.champion.take().or(champion);
        if self.skin_ids.is_empty() && !skin_ids.is_empty() {
            self.skin_id = skin_ids[0];
            self.skin_ids = skin_ids;
        }
    }
}

/// Turn the mod `id` on (it becomes the last one turned on) or off.
#[cfg(test)]
pub(super) fn turn_on(mods: &mut [LibraryMod], id: &str, on: bool) {
    set_mod_mode(mods, id, on, false);
}

/// Set a mod's `enabled` and `always_active` state (advancing `enabled_at` whenever it is turned
/// on or promoted to `always_active` so it wins clashes over older mods).
pub(super) fn set_mod_mode(mods: &mut [LibraryMod], id: &str, on: bool, always_active: bool) {
    let next = mods.iter().map(|m| m.enabled_at).max().unwrap_or(0) + 1;
    let always = on && always_active;
    if let Some(m) = mods.iter_mut().find(|m| m.id == id) {
        if (on && !m.enabled) || (always && !m.always_active) {
            m.enabled_at = next;
        }
        m.enabled = on;
        m.always_active = always;
        m.offered = false;
    }
}

/// Champion select offers the skins from now on: those that were on, and those it offered before.
pub(super) fn enter_champ_select(mods: &mut [LibraryMod]) {
    for m in mods {
        m.enabled |= std::mem::take(&mut m.offered);
    }
}

/// It no longer does. The skins it only offered are off: otherwise all of them would go into the game.
pub(super) fn leave_champ_select(mods: &mut [LibraryMod]) {
    for m in mods.iter_mut().filter(|m| m.category == "skin" && m.enabled && !m.always_active) {
        m.enabled = false;
        m.offered = true;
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

/// Whether the name of the file at `path` is that of a mod.
fn is_mod_file(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("fantome") || ext.eq_ignore_ascii_case("modpkg"))
}

/// The mod files in the folder `dir` and in the folders inside it, in the order of their paths, and the folders
/// that could not be read. Links to other folders are not followed: they may lead back.
pub(super) fn mod_files(dir: &Path) -> (Vec<PathBuf>, Vec<(PathBuf, std::io::Error)>) {
    let (mut files, mut unread, mut left) = (Vec::new(), Vec::new(), vec![dir.to_path_buf()]);
    while let Some(dir) = left.pop() {
        let entries = match fs::read_dir(&dir).and_then(|entries| entries.collect::<std::io::Result<Vec<_>>>()) {
            Ok(entries) => entries,
            Err(e) => {
                unread.push((dir, e));
                continue;
            }
        };
        for entry in entries {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                left.push(path);
            } else if is_mod_file(&path) && path.is_file() {
                files.push(path);
            }
        }
    }
    files.sort();
    (files, unread)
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
    if !is_mod_file(path) {
        bail!("only .fantome and .modpkg files are supported");
    }
    let ext = path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();

    let mut loaded = load_mod(path).with_context(|| format!("failed to parse {}", path.display()))?;
    let game_dir = app.settings.lock().unwrap().game_dir.clone();
    let index = GameIndex::build(Path::new(&game_dir)).ok();
    if let Some(ix) = index.as_ref() {
        rebase_unknown_wads(&mut loaded, ix, &[]);
    }
    let parts = parts_to_show(&loaded, index.as_ref());
    let category = category(&loaded, &parts, index.as_ref()).to_string();
    let champion = detect_champion(&loaded, &parts, &category, index.as_ref());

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

    let skin_ids = collect_skin_ids(&loaded, &parts, champion.as_deref());
    let item = LibraryMod {
        id,
        name: loaded.meta.name.clone(),
        author: loaded.meta.author.clone(),
        version: loaded.meta.version.clone(),
        category,
        champion,
        skin_id: skin_ids.first().copied().unwrap_or(0),
        skin_ids,
        pack: index.as_ref().map(|ix| is_pack(&loaded, ix)),
        identified: index.is_some(),
        format: loaded.meta.format.clone(),
        file_size: loaded.archive_size,
        mod_path: mod_path.to_string_lossy().into_owned(),
        thumb_file,
        enabled,
        always_active: false,
        offered: false,
        enabled_at: 0,
        added_at: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
        missing_files: None,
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
    super::carousel::remove_mod_art(app, id);
    true
}

/// Infer the primary champion across **all** WADs of a mod when it ships no `skinN.bin` (for example
/// a direct model/texture/animation/sound replacement inside `Jhin.wad.client`, or a multi-WAD skin
/// with `UI.wad.client` + `Jhin.wad.client`). Never stops at the first WAD.
pub(super) fn detect_champion_from_wads(
    loaded: &LoadedMod,
    parts: &ModParts,
    index: Option<&GameIndex>,
) -> Option<String> {
    // champion -> (non-localized entry count, total entry count)
    let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    fn record(counts: &mut BTreeMap<String, (usize, usize)>, champ: &str, localized: bool) {
        let entry = counts.entry(champ.to_ascii_lowercase()).or_default();
        if !localized {
            entry.0 += 1;
        }
        entry.1 += 1;
    }

    if let Some(ix) = index {
        for e in &loaded.entries {
            let parsed = WadName::parse(&e.wad);
            let localized = parsed.as_ref().is_some_and(|n| n.locale.is_some());
            let champ = ix
                .champion_of(&e.wad)
                .or_else(|| parsed.as_ref().and_then(|n| ix.champion_of(&format!("{}.wad.client", n.stem))));
            if let Some(champ) = champ {
                record(&mut counts, champ, localized);
            }
        }
        if counts.is_empty() {
            for m in &parts.modules {
                for owner in ix.owners_of(m.target_hash) {
                    if let Some(champ) = ix.champion_of(owner) {
                        let localized = WadName::parse(owner).is_some_and(|n| n.locale.is_some());
                        record(&mut counts, champ, localized);
                    }
                }
            }
        }
        if counts.is_empty() {
            let mut chars = BTreeSet::new();
            for e in &loaded.entries {
                if let Some(hint) = &e.path_hint {
                    characters_in(hint, &mut chars);
                }
            }
            for c in chars {
                if let Some(champ) = ix.champion_of(&format!("{c}.wad.client")) {
                    record(&mut counts, champ, false);
                }
            }
        }
    } else {
        let mut chars = BTreeSet::new();
        loaded.entries.iter().filter_map(|e| e.path_hint.as_deref()).for_each(|hint| characters_in(hint, &mut chars));
        for e in &loaded.entries {
            let Some(name) = WadName::parse(&e.wad).filter(|n| chars.contains(&n.stem)) else { continue };
            record(&mut counts, &name.stem, name.locale.is_some());
        }
    }

    counts
        .into_iter()
        .max_by(|(ca, (na, ta)), (cb, (nb, tb))| {
            (*na > 0).cmp(&(*nb > 0)).then_with(|| na.cmp(nb)).then_with(|| ta.cmp(tb)).then_with(|| cb.cmp(ca))
        })
        .map(|(champ, _)| champ)
}

/// Best champion for a library mod: explicit `skinN.bin` parts first, else (for skins) any champion
/// WAD across all WADs in the archive.
pub(super) fn detect_champion(
    loaded: &LoadedMod,
    parts: &ModParts,
    category: &str,
    index: Option<&GameIndex>,
) -> Option<String> {
    let champs = parts.champions();
    if !champs.is_empty() {
        if champs.len() == 1 {
            return Some(champs[0].to_string());
        }
        return champs
            .into_iter()
            .max_by(|a, b| {
                let ca = parts.skin_bins.iter().filter(|s| s.champion == *a).count();
                let cb = parts.skin_bins.iter().filter(|s| s.champion == *b).count();
                ca.cmp(&cb).then_with(|| b.cmp(a))
            })
            .map(str::to_string);
    }
    if category == "skin" {
        return detect_champion_from_wads(loaded, parts, index);
    }
    None
}

/// Infer target official skin slots for a direct-override skin mod that ships no `skinN.bin`, by
/// scanning path hints and probing standard skin mesh/skeleton/loadscreen hashes across all entries.
fn detect_skin_ids_from_assets(loaded: &LoadedMod, champion: &str) -> Vec<u32> {
    let c = champion.to_ascii_lowercase();
    let mut ids: BTreeSet<u32> = BTreeSet::new();
    let prefix = format!("characters/{c}/skins/");
    let load_prefix = format!("{c}loadscreen_");

    for e in &loaded.entries {
        let Some(hint) = e.path_hint.as_deref() else { continue };
        let p = norm_path(hint);
        if let Some((_, rest)) = p.split_once(&prefix) {
            if let Some((seg, _)) = rest.split_once('/') {
                if seg == "base" {
                    ids.insert(0);
                } else if let Some(num) = seg.strip_prefix("skin") {
                    if let Ok(id) = num.parse::<u32>() {
                        if id <= 999 {
                            ids.insert(id);
                        }
                    }
                }
            }
        }
        if let Some(fname) = p.rsplit('/').next() {
            if let Some(rest) = fname.strip_prefix(&load_prefix) {
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                if let Ok(id) = digits.parse::<u32>() {
                    if id <= 999 {
                        ids.insert(id);
                    }
                }
            }
        }
    }

    let hashes: HashSet<u64> = loaded.entries.iter().map(|e| e.path_hash).collect();
    let has = |path: &str| hashes.contains(&wad::path_hash(path));

    let base_candidates = [
        format!("assets/characters/{c}/skins/base/{c}.skn"),
        format!("assets/characters/{c}/skins/base/{c}_base.skn"),
        format!("assets/characters/{c}/skins/base/{c}.skl"),
        format!("assets/characters/{c}/skins/base/{c}_base.skl"),
        format!("assets/characters/{c}/skins/base/{c}loadscreen_0.tex"),
        format!("assets/characters/{c}/skins/base/{c}loadscreen_0.dds"),
        format!("assets/characters/{c}/skins/base/{c}loadscreen.tex"),
        format!("assets/characters/{c}/skins/base/{c}loadscreen.dds"),
    ];
    if base_candidates.iter().any(|p| has(p)) {
        ids.insert(0);
    }

    for sid in 1..=99u32 {
        let skin_candidates = [
            format!("assets/characters/{c}/skins/skin{sid:02}/{c}_skin{sid:02}.skn"),
            format!("assets/characters/{c}/skins/skin{sid:02}/{c}_skin{sid:02}.skl"),
            format!("assets/characters/{c}/skins/skin{sid:02}/{c}loadscreen_{sid}.tex"),
            format!("assets/characters/{c}/skins/skin{sid:02}/{c}loadscreen_{sid}.dds"),
            format!("assets/characters/{c}/skins/skin{sid:02}/{c}loadscreen_{sid:02}.tex"),
            format!("assets/characters/{c}/skins/skin{sid:02}/{c}loadscreen_{sid:02}.dds"),
        ];
        if skin_candidates.iter().any(|p| has(p)) {
            ids.insert(sid);
        }
    }

    ids.into_iter().collect()
}

/// Sorted unique official skin slots (`skinN.bin`, or probed mesh/loadscreen assets) a mod targets
/// for `champion`.
pub(super) fn collect_skin_ids(loaded: &LoadedMod, parts: &ModParts, champion: Option<&str>) -> Vec<u32> {
    let mut ids: Vec<u32> = parts
        .skin_bins
        .iter()
        .filter(|b| champion.is_none_or(|c| b.champion.eq_ignore_ascii_case(c)))
        .map(|b| b.skin_id)
        .collect();
    if ids.is_empty() {
        ids = parts.skin_bins.iter().map(|b| b.skin_id).collect();
    }
    if ids.is_empty() {
        if let Some(c) = champion {
            ids = detect_skin_ids_from_assets(loaded, c);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Whether the files of a mod are in the WADs of several champions.
fn is_pack(loaded: &LoadedMod, index: &GameIndex) -> bool {
    loaded.entries.iter().filter_map(|e| index.champion_of(&e.wad)).collect::<HashSet<_>>().len() > 1
}

/// Detect champion and official skin slots of an existing skin mod on disk (one of an older
/// library, or a direct override).
pub(super) fn detect_mod_identity(
    mod_path: &Path,
    existing_champion: Option<&str>,
    index: Option<&GameIndex>,
) -> Identity {
    let Ok(loaded) = load_mod(mod_path) else { return (existing_champion.map(str::to_string), Vec::new(), None) };
    let parts = parts_to_show(&loaded, index);
    let champion = existing_champion.map(str::to_string).or_else(|| detect_champion(&loaded, &parts, "skin", index));
    let skin_ids = collect_skin_ids(&loaded, &parts, champion.as_deref());
    (champion, skin_ids, index.map(|ix| is_pack(&loaded, ix)))
}

/// Find out the champion and the skins of the skin mods an older Magnolia added, once for each.
pub(super) fn identify_skins(app: &SharedApp) {
    let unknown = |m: &&LibraryMod| m.category == "skin" && (!m.identified || m.pack.is_none());
    let left: Vec<LibraryMod> = app.mods.lock().unwrap().iter().filter(unknown).cloned().collect();
    let game_dir = app.settings.lock().unwrap().game_dir.clone();
    // Without the game it would only be guessed.
    let Some(index) = (!left.is_empty()).then(|| GameIndex::build(Path::new(&game_dir)).ok()).flatten() else { return };
    for m in left {
        let found = detect_mod_identity(Path::new(&m.mod_path), m.champion.as_deref(), Some(&index));
        let mut mods = app.mods.lock().unwrap();
        let Some(m) = mods.iter_mut().find(|n| n.id == m.id) else { continue };
        m.identify(found);
        m.identified = true;
        let _ = app.save_library(&mods);
    }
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
    m.enabled = was.enabled;
    m.always_active = was.always_active;
    m.offered = was.offered;
    m.enabled_at = was.enabled_at;
    super::carousel::migrate_custom_art(app, old, new);
    delete_mod(app, &mut mods, old);
    app.save_library(&mods)?;
    Ok(active && was.enabled)
}

/// Change what the user decides about the mod `id`: those of `name` and `category` (one of [`CATEGORIES`])
/// that `edit` has, all or none.
pub(super) fn edit_mod(app: &SharedApp, edit: &Value) -> Result<()> {
    let text = |k: &str| edit.get(k).and_then(|x| x.as_str()).map(str::trim);
    let id = text("id").unwrap_or_default();
    let new_category = text("category");
    if let Some(category) = new_category {
        if !CATEGORIES.iter().any(|(k, _)| *k == category) {
            bail!("unknown category '{category}'");
        }
    }
    // If the user marks a mod as a skin and it has no champion/skin_ids yet, inspect its archive
    // outside the library lock so multi-WAD or direct-override skins appear in Champ Select too.
    let probe = if new_category == Some("skin") {
        let existing = app
            .mods
            .lock()
            .unwrap()
            .iter()
            .find(|m| m.id == id)
            .filter(|m| m.champion.is_none() || m.skin_ids.is_empty() || m.pack.is_none())
            .map(|m| (m.mod_path.clone(), m.champion.clone()));
        existing.map(|(mod_path, champ)| {
            let game_dir = app.settings.lock().unwrap().game_dir.clone();
            let index = GameIndex::build(Path::new(&game_dir)).ok();
            detect_mod_identity(Path::new(&mod_path), champ.as_deref(), index.as_ref())
        })
    } else {
        None
    };

    let mut mods = app.mods.lock().unwrap();
    let at = mods.iter().position(|m| m.id == id).context("this mod is no longer in the library")?;
    let mut m = mods[at].clone();
    if let Some(name) = text("name") {
        if name.is_empty() {
            bail!("the name cannot be empty");
        }
        m.name = name.to_string();
    }
    if let Some(category) = new_category {
        m.category = category.to_string();
    }
    if let Some(found) = probe {
        m.identify(found);
    }
    let before = std::mem::replace(&mut mods[at], m);
    if let Err(e) = app.save_library(&mods) {
        mods[at] = before;
        return Err(e.context("the library could not be saved"));
    }
    Ok(())
}
