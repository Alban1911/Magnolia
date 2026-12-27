//! Edits of objects the game has under another name now, or no longer.
//!
//! The `entries:` of a `game_data.yaml` name the objects they change. Most are spells of a champion
//! (`Characters/Rengar/Spells/RengarQAbility/RengarQEmp`), and a rework of one may give them other names. Each
//! spell also says what it is called in the scripts of the game (`mScriptName`), which is the last part of that
//! name and is found once in the record of its champion: that is how a moved one is found again.
//!
//! Edits of an object that is nowhere are taken out, so that they do not keep the rest from being installed. A
//! mod that is nothing but such edits stays as it is, and is refused (`resolve_game_data_modules`).

use crate::files::norm_path;
use crate::formats::gamedata::{entry_hash, entry_names, follow_entries, read_document, Moved};
use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{decode_object, fnv1a_32, BinValue, PropBin};
use crate::formats::wad::path_hash;
use crate::game::index::GameIndex;
use serde_yaml::Value;
use std::collections::HashSet;

/// Bring the names in the `entries:` of `loaded` up to date: how many objects were found again, and how many
/// edits were taken out. `excluded`: WADs that are not as the game installed them.
pub(super) fn update_entries(loaded: &mut LoadedMod, index: &GameIndex, excluded: &[&str]) -> (usize, usize) {
    // A document that cannot be read is refused when it is used, and so is one whose objects cannot be looked up.
    let Some(mut doc) = loaded.game_data_yaml.as_ref().and_then(|yaml| read_document(yaml).ok()) else {
        return (0, 0);
    };
    let names = entry_names(&doc);
    let hashes: HashSet<u32> = names.iter().map(|n| entry_hash(n)).collect();
    let Ok(there) = index.bins_declaring(&hashes, excluded) else { return (0, 0) };
    let moved: Moved = names
        .into_iter()
        .filter(|name| !there.contains_key(&entry_hash(name)))
        .map(|name| {
            let now = moved_spell(&name, index, excluded);
            (name, now)
        })
        .collect();
    if moved.is_empty() {
        return (0, 0);
    }
    let (found, lost) = follow_entries(&mut doc, &moved);
    let is_empty = doc.get("modules").and_then(Value::as_sequence).is_none_or(|m| m.is_empty());
    if is_empty && loaded.entries.is_empty() {
        return (0, 0);
    }
    let Ok(text) = serde_yaml::to_string(&doc) else { return (0, 0) };
    loaded.game_data_yaml = (!is_empty).then_some(text);
    for (name, now) in &moved {
        match now {
            Some(now) => eprintln!("[MOD  ] {name} is {now:08x} in the game now"),
            None => eprintln!("[MOD  ] {name} is no longer in the game: what the mod changes there is left out"),
        }
    }
    (found, lost)
}

/// The spell of a champion that has the last part of `name` as its script name.
fn moved_spell(name: &str, index: &GameIndex, excluded: &[&str]) -> Option<u32> {
    let path = norm_path(name);
    let parts: Vec<&str> = path.split('/').collect();
    let ["characters", champion, "spells", .., script] = parts[..] else { return None };
    let record = path_hash(&format!("data/characters/{champion}/{champion}.bin"));
    let data = index.read_hash(index.owners_of_excluding(record, excluded).first()?, record).ok()??;
    let bin = PropBin::parse(&data).ok()?;
    let script_name = fnv1a_32("mScriptName");
    let is_it = |value: &BinValue| matches!(value, BinValue::String(s) if s.eq_ignore_ascii_case(script.as_bytes()));
    let mut found = bin.classes.iter().zip(&bin.objects).filter_map(|(class, blob)| {
        let object = decode_object(*class, blob).ok()?;
        object.fields.iter().any(|f| f.name == script_name && is_it(&f.value)).then_some(object.path_hash)
    });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}
