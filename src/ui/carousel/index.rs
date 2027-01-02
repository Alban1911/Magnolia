//! `champ_select/index.json`: the custom skins the champion select offers. `magnolia_client.dll` hands it to the
//! League client.

use super::assets::{effective_path, version_of, ArtKind};
use crate::files::write_atomic;
use crate::log;
use crate::ui::library::LibraryMod;
use crate::ui::preview::champion_numbers;
use crate::ui::state::SharedApp;
use anyhow::Result;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::MutexGuard;

/// The custom skins of a champion are numbered from here (`isCustom` in `plugin/src/skins.ts`); Riot's stay far
/// below. A number has three digits.
const FIRST_CUSTOM: i64 = 900;
const PER_CHAMPION: usize = 100;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CustomSkin {
    id: i64,
    mod_id: String,
    name: String,
    bg_url: Option<String>,
    tile_url: Option<String>,
    injects_on: Vec<u32>,
}

fn path(app: &SharedApp) -> PathBuf {
    app.champ_select_dir().join("index.json")
}

/// Another one after every change of the index.
pub(super) fn index_version(app: &SharedApp) -> String {
    version_of(&path(app)).to_string()
}

/// The library ids of the skins that are offered for `champion`, as they are shown.
pub(super) fn offered(app: &SharedApp, champion: i64) -> Vec<String> {
    let index: serde_json::Value =
        fs::read(path(app)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let skins = index[champion.to_string()].as_array();
    skins.into_iter().flatten().filter_map(|s| Some(s["modId"].as_str()?.to_string())).collect()
}

/// Held from reading the library until the index is written: one that read it before must not write after.
fn alone(app: &SharedApp) -> MutexGuard<'_, ()> {
    app.carousel_index.lock().unwrap_or_else(|p| p.into_inner())
}

/// Offer nothing.
pub(super) fn clear_index(app: &SharedApp) {
    let _alone = alone(app);
    write(app, &BTreeMap::new());
}

/// Write the index for the library as it is now. It offers nothing while the feature is off.
pub(in crate::ui) fn refresh_index(app: &SharedApp) {
    let _alone = alone(app);
    if !app.settings.lock().unwrap().champ_select_carousel {
        return write(app, &BTreeMap::new());
    }
    let mut skins: Vec<(String, LibraryMod)> = app.mods.lock().unwrap().iter().filter_map(with_champion).collect();
    // The numbers count all skins of the champion in the order they were added: turning one on or off, or adding
    // another, leaves those of the others as they are.
    skins.sort_by(|(_, a), (_, b)| (a.added_at, &a.id).cmp(&(b.added_at, &b.id)));
    let refused = app.refused.lock().unwrap().clone();
    let numbers = champion_numbers(app, skins.iter().filter(|(_, m)| m.enabled).map(|(champion, _)| champion.as_str()));

    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut index: BTreeMap<i64, Vec<CustomSkin>> = BTreeMap::new();
    for (champion, skin) in skins {
        let n = seen.entry(champion.clone()).or_default();
        let at = *n;
        *n += 1;
        let Some(&champion) = numbers.get(&champion).filter(|_| skin.enabled && !refused.contains_key(&skin.id)) else {
            continue;
        };
        if at >= PER_CHAMPION {
            log::warn(format!("{} is not in champion select: the champion has too many custom skins", skin.name));
            continue;
        }
        let url = |kind: ArtKind| {
            let (path, _) = effective_path(app, kind, &skin.id)?;
            Some(format!("https://magnolia/art/{}/{}.png?v={}", kind.folder(), skin.id, version_of(&path)))
        };
        index.entry(champion).or_default().push(CustomSkin {
            id: champion * 1000 + FIRST_CUSTOM + at as i64,
            bg_url: url(ArtKind::Background),
            tile_url: url(ArtKind::Tile),
            injects_on: skin.skin_ids,
            mod_id: skin.id,
            name: skin.name,
        });
    }
    write(app, &index);
}

fn with_champion(m: &LibraryMod) -> Option<(String, LibraryMod)> {
    let champion = m.champion.as_ref().filter(|_| m.category == "skin")?;
    Some((champion.to_ascii_lowercase(), m.clone()))
}

/// Left alone when it is the same: the client would show its carousel again.
fn write(app: &SharedApp, index: &BTreeMap<i64, Vec<CustomSkin>>) {
    let write = || -> Result<()> {
        let bytes = serde_json::to_vec(index)?;
        if fs::read(path(app)).is_ok_and(|there| there == bytes) {
            return Ok(());
        }
        fs::create_dir_all(app.champ_select_dir())?;
        write_atomic(&path(app), &bytes)
    };
    if let Err(e) = write() {
        log::warn(format!("the skins for champion select could not be written: {e:#}"));
    }
}
