//! The picture on a mod's card: from the mod's own files, else the champion's official splash art. And the
//! portraits of the champions.

use super::state::SharedApp;
use crate::files::norm_path;
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{decode_object, BinValue, PropBin};
use crate::formats::textures::tex_or_dds_to_png;
use crate::planning::asset::extract_bin_references;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use xxhash_rust::xxh64::xxh64;

/// File extension and bytes.
type Picture = (String, Vec<u8>);

/// `SkinCharacterDataProperties`, the object of a skin BIN that names the pictures of the skin.
const SKIN_PROPERTIES: u32 = 0x9B67_E9F6;
const LOADSCREEN: u32 = 0x97F7_188D;
const ICON_SQUARE: u32 = 0xAC47_3FEF;
const ICON_CIRCLE: u32 = 0xE672_84F4;
const ICON_AVATAR: u32 = 0x089A_FF69;

/// The best picture inside a mod. For a skin: its loading screen (named by the skin BIN, else by file name,
/// else recognized by its size), the author's picture, or the champion's portrait. For any other mod: the
/// author's picture.
pub(super) fn extract_mod_preview(loaded: &LoadedMod, skin: bool) -> Option<Picture> {
    if !skin {
        return loaded.thumbnail.clone();
    }
    let textures = Textures::of(loaded);
    let named = Named::in_mod(loaded);
    textures
        .first(&named.typed_loadscreens)
        .or_else(|| textures.first(&named.loadscreens))
        .or_else(|| loadscreen_by_size(loaded))
        .or_else(|| loaded.thumbnail.clone())
        .or_else(|| textures.first(&named.typed_icons))
        .or_else(|| textures.first(&named.icons))
}

fn is_texture(data: &[u8]) -> bool {
    data.starts_with(b"TEX\0") || data.starts_with(b"DDS ")
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn to_png(texture: &[u8]) -> Option<Picture> {
    tex_or_dds_to_png(texture).ok().map(|png| ("png".to_string(), png))
}

/// The textures of a mod by path hash.
struct Textures<'m>(HashMap<u64, &'m [u8]>);

impl<'m> Textures<'m> {
    fn of(loaded: &'m LoadedMod) -> Self {
        let mut by_hash: HashMap<u64, &[u8]> = HashMap::with_capacity(loaded.entries.len());
        for e in loaded.entries.iter().filter(|e| is_texture(&e.data)) {
            by_hash.entry(e.path_hash).or_insert(&e.data);
            if let Some(hint) = &e.path_hint {
                by_hash.entry(xxh64(norm_path(hint).as_bytes(), 0)).or_insert(&e.data);
            }
        }
        Textures(by_hash)
    }

    /// The first of `paths` that is in the mod and can be shown. BINs often name a `.dds` where the WAD has a
    /// `.tex`, and the other way round.
    fn first(&self, paths: &[String]) -> Option<Picture> {
        let get = |path: &str| self.0.get(&xxh64(path.as_bytes(), 0)).copied();
        paths.iter().find_map(|path| {
            let path = norm_path(path);
            let swapped = || match path.strip_suffix(".dds") {
                Some(stem) => get(&format!("{stem}.tex")),
                None => get(&format!("{}.dds", path.strip_suffix(".tex")?)),
            };
            to_png(get(&path).or_else(swapped)?)
        })
    }
}

/// Paths of pictures of the champion that the mod names, the best first.
#[derive(Default)]
struct Named {
    /// From the fields of the skin BIN made for them.
    typed_loadscreens: Vec<String>,
    typed_icons: Vec<String>,
    /// From any name in the mod.
    loadscreens: Vec<String>,
    icons: Vec<String>,
}

impl Named {
    fn in_mod(loaded: &LoadedMod) -> Self {
        let mut named = Named::default();
        for e in &loaded.entries {
            if is_texture(&e.data) {
                if let Some(hint) = &e.path_hint {
                    named.add(norm_path(hint));
                }
            } else if e.data.starts_with(b"PROP") {
                named.add_skin_fields(&e.data);
                for path in extract_bin_references(&e.data).into_values().map(|p| norm_path(&p)) {
                    if path.ends_with(".tex") || path.ends_with(".dds") {
                        named.add(path);
                    }
                }
            }
        }
        for list in [&mut named.typed_loadscreens, &mut named.loadscreens] {
            list.sort_by_cached_key(|p| (loadscreen_rank(p), p.len(), p.clone()));
        }
        for list in [&mut named.typed_icons, &mut named.icons] {
            list.sort_by_cached_key(|p| (icon_rank(p), p.len(), p.clone()));
        }
        named
    }

    fn add(&mut self, path: String) {
        let name = file_name(&path);
        if name.contains("loadscreen") {
            self.loadscreens.push(path);
        } else if path.contains("/hud/")
            && !path.contains("/particles/")
            && !["normal", "glow"].iter().any(|w| name.contains(w))
            && ["square", "circle", "avatar"].iter().any(|w| name.contains(w))
        {
            self.icons.push(path);
        }
    }

    fn add_skin_fields(&mut self, bin: &[u8]) {
        let Ok(bin) = PropBin::parse(bin) else { return };
        for (&class, blob) in bin.classes.iter().zip(&bin.objects) {
            if class != SKIN_PROPERTIES {
                continue;
            }
            let Ok(object) = decode_object(class, blob) else { continue };
            for field in &object.fields {
                match field.name {
                    LOADSCREEN => collect_strings(&field.value, &mut self.typed_loadscreens),
                    ICON_SQUARE | ICON_CIRCLE | ICON_AVATAR => collect_strings(&field.value, &mut self.typed_icons),
                    _ => {}
                }
            }
        }
    }
}

fn collect_strings(value: &BinValue, out: &mut Vec<String>) {
    match value {
        BinValue::String(b) => out.extend(std::str::from_utf8(b).ok().filter(|s| !s.is_empty()).map(str::to_string)),
        BinValue::Struct(_, Some(object)) => object.fields.iter().for_each(|f| collect_strings(&f.value, out)),
        BinValue::Option(_, Some(inner)) => collect_strings(inner, out),
        BinValue::List(_, _, items) => items.iter().for_each(|v| collect_strings(v, out)),
        _ => {}
    }
}

/// The base skin before chromas and other forms.
fn loadscreen_rank(path: &str) -> u8 {
    let path = path.to_ascii_lowercase();
    if ["/base/", "skin0/", "skin00/"].iter().any(|w| path.contains(w)) {
        0
    } else if !path.contains("_slay") && !path.contains("_ass") {
        1
    } else {
        2
    }
}

fn icon_rank(path: &str) -> u8 {
    let name = file_name(path);
    match () {
        _ if name.contains("square") => 0,
        _ if name.contains("circle") => 1,
        _ => 2,
    }
}

/// A texture with the odd size of loading screen art (308x560, 616x1120, or close): a mod that replaces the
/// stock picture by its hash does not name it.
fn loadscreen_by_size(loaded: &LoadedMod) -> Option<Picture> {
    let mut candidates: Vec<(bool, u32, &[u8])> = Vec::new();
    for e in &loaded.entries {
        let Some((w, h)) = texture_size(&e.data) else { continue };
        let exact = matches!((w, h), (308, 560) | (616, 1120));
        let close = !w.is_power_of_two()
            && !h.is_power_of_two()
            && (280..=700).contains(&w)
            && (480..=1200).contains(&h)
            && h * 10 >= w * 15;
        if exact || close {
            candidates.push((!exact, w * h, &e.data));
        }
    }
    candidates.sort_by_key(|&(other, area, _)| (other, std::cmp::Reverse(area)));
    candidates.into_iter().find_map(|(_, _, data)| to_png(data))
}

fn texture_size(data: &[u8]) -> Option<(u32, u32)> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?) as u32);
    let u32_at = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    if data.starts_with(b"TEX\0") {
        Some((u16_at(4)?, u16_at(6)?))
    } else if data.starts_with(b"DDS ") {
        Some((u32_at(16)?, u32_at(12)?))
    } else {
        None
    }
}

/// Content type and bytes of the picture of the mod `id`, if there is any.
pub(super) fn thumbnail(app: &SharedApp, id: &str) -> Option<(&'static str, Vec<u8>)> {
    let (file, champion, skin_id) = {
        let mods = app.mods.lock().unwrap();
        let m = mods.iter().find(|m| m.id == id)?;
        (m.thumb_file.clone(), m.champion.clone(), m.skin_id)
    };
    if let Some(file) = file {
        if let Ok(bytes) = fs::read(app.thumbs_dir().join(&file)) {
            let content_type = match file.rsplit('.').next() {
                Some("webp") => "image/webp",
                Some("png") => "image/png",
                _ => "image/jpeg",
            };
            return Some((content_type, bytes));
        }
    }
    Some(("image/jpeg", champion_splash(app, &champion?, skin_id)?))
}

/// The official portrait (JPEG) of a champion the library has a mod for.
pub(super) fn portrait(app: &SharedApp, champion: &str) -> Option<Vec<u8>> {
    if !app.mods.lock().unwrap().iter().any(|m| m.champion.as_deref() == Some(champion)) {
        return None;
    }
    let id = champion_id(app, champion);
    official_picture(app, &format!("{id}_portrait.jpg"), &[format!("tiles/{id}_0")])
}

/// What Data Dragon has at `path`. Once it does not answer it is not asked for some minutes: the page can't
/// even ask how a job is doing while all its connections wait for pictures.
fn data_dragon(path: &str) -> Option<Vec<u8>> {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    static SILENT: Mutex<Option<Instant>> = Mutex::new(None);
    if SILENT.lock().unwrap().is_some_and(|since| since.elapsed() < Duration::from_secs(300)) {
        return None;
    }
    let agent = AGENT.get_or_init(|| {
        let builder = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(5));
        builder.timeout_read(Duration::from_secs(10)).build()
    });
    let answer = agent.get(&format!("https://ddragon.leagueoflegends.com/{path}")).call();
    let mut bytes = Vec::new();
    match answer.map(|a| a.into_reader().read_to_end(&mut bytes)) {
        Ok(Ok(_)) => Some(bytes),
        Err(ureq::Error::Status(..)) => None,
        _ => {
            *SILENT.lock().unwrap() = Some(Instant::now());
            None
        }
    }
}

/// The champions of the current patch by lower-case name, from Riot's Data Dragon: `"monkeyking"` and
/// `"wukong"` are both `"MonkeyKing"`.
fn fetch_champion_ids() -> Option<HashMap<String, String>> {
    let get = |path: &str| -> Option<Value> { serde_json::from_slice(&data_dragon(path)?).ok() };
    let versions = get("api/versions.json")?;
    let latest = versions.get(0)?.as_str()?;
    let champions = get(&format!("cdn/{latest}/data/en_US/champion.json"))?;
    let mut ids = HashMap::new();
    for (id, info) in champions.get("data")?.as_object()? {
        ids.insert(id.to_ascii_lowercase(), id.clone());
        if let Some(name) = info.get("name").and_then(Value::as_str) {
            let name: String =
                name.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
            ids.entry(name).or_insert_with(|| id.clone());
        }
    }
    Some(ids)
}

/// How Data Dragon spells a champion, remembered between starts.
fn champion_id(app: &SharedApp, champion: &str) -> String {
    let champion = champion.to_ascii_lowercase();
    let cache = app.ddragon_cache_path();
    let known: HashMap<String, String> =
        fs::read_to_string(&cache).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if let Some(id) = known.get(&champion) {
        return id.clone();
    }
    if let Some(ids) = fetch_champion_ids() {
        let _ = fs::create_dir_all(cache.parent().unwrap_or(&app.state_dir));
        if let Ok(json) = serde_json::to_string_pretty(&ids) {
            let _ = fs::write(&cache, json);
        }
        if let Some(id) = ids.get(&champion) {
            return id.clone();
        }
    }
    // Offline: right for most champions.
    let mut chars = champion.chars();
    chars.next().map_or(String::new(), |c| c.to_ascii_uppercase().to_string() + chars.as_str())
}

/// The official splash art of a champion's skin (else of the champion).
fn champion_splash(app: &SharedApp, champion: &str, skin_id: u32) -> Option<Vec<u8>> {
    let id = champion_id(app, champion);
    let pictures = [format!("centered/{id}_{skin_id}"), format!("centered/{id}_0"), format!("splash/{id}_0")];
    official_picture(app, &format!("{id}_{skin_id}.jpg"), &pictures)
}

/// The first of these `pictures` that Data Dragon has, kept as `file` once downloaded.
fn official_picture(app: &SharedApp, file: &str, pictures: &[String]) -> Option<Vec<u8>> {
    let dir = app.champs_dir();
    let _ = fs::create_dir_all(&dir);
    let cached = dir.join(file);
    if let Some(bytes) = fs::read(&cached).ok().filter(|b| !b.is_empty()) {
        return Some(bytes);
    }
    pictures.iter().find_map(|picture| {
        let bytes = data_dragon(&format!("cdn/img/champion/{picture}.jpg"))?;
        (bytes.len() > 1024).then(|| {
            let _ = fs::write(&cached, &bytes);
            bytes
        })
    })
}
