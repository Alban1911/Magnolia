//! The record of a champion: the key of its own name.

use super::{champion_key, shown_key};
use crate::formats::mod_reader::{LoadedMod, ModEntry};
use crate::formats::propbin::{decode_object, encode_object, fnv1a_32, BinValue, PropBin};
use crate::formats::wad::path_hash;
use crate::game::index::GameIndex;
use anyhow::{bail, Context, Result};

fn record_path(champion: &str) -> String {
    format!("data/characters/{champion}/{champion}.bin")
}

/// The path hash of the file with the record of `champion`.
pub(crate) fn record_hash(champion: &str) -> u64 {
    path_hash(&record_path(champion))
}

/// Make the record of `champion` name the text that stays the champion's, in the mod's own file or in the game's,
/// which the mod then brings. Nothing changes when it names another text than the one shown for the base skin.
pub(crate) fn keep_champion_name(loaded: &mut LoadedMod, index: &GameIndex, champion: &str) -> Result<()> {
    let hash = record_hash(champion);
    let mut own = loaded.entries.iter_mut().filter(|e| e.path_hash == hash).peekable();
    if own.peek().is_some() {
        for e in own {
            if let Some(data) = with_own_name(&e.data, champion)? {
                e.data = data;
            }
        }
        return Ok(());
    }
    let wad = index
        .wads()
        .iter()
        .find(|w| w.champion.as_deref() == Some(champion) && w.name.locale.is_none())
        .with_context(|| format!("the game has no champion {champion}"))?;
    let stock = index.read_hash(&wad.rel, hash)?.with_context(|| format!("{} has no record", wad.rel))?;
    if let Some(data) = with_own_name(&stock, champion)? {
        let path_hint = Some(record_path(champion));
        loaded.entries.push(ModEntry { wad: wad.name.file_lower.clone(), path_hash: hash, path_hint, data });
    }
    Ok(())
}

/// The record `data` with the other key for the name of the champion. `None`: it does not name the one shown.
fn with_own_name(data: &[u8], champion: &str) -> Result<Option<Vec<u8>>> {
    let (name, shown, own) = (fnv1a_32("name"), shown_key(champion, 0), champion_key(champion));
    let mut bin = PropBin::parse(data).with_context(|| format!("the record of {champion} cannot be read"))?;
    let (mut names, mut changed) = (0, false);
    for (&class, blob) in bin.classes.iter().zip(&mut bin.objects) {
        // Most objects are spells: only those that hold the key are worth decoding.
        let may_hold = blob.windows(4).any(|w| w == name.to_le_bytes());
        if !may_hold {
            continue;
        }
        let mut object = decode_object(class, blob)?;
        let mut here = false;
        for field in object.fields.iter_mut().filter(|f| f.name == name) {
            let BinValue::String(key) = &mut field.value else { continue };
            names += 1;
            if key.eq_ignore_ascii_case(shown.as_bytes()) {
                *key = own.clone().into_bytes();
                here = true;
            }
        }
        if here {
            *blob = encode_object(&object)?;
            changed = true;
        }
    }
    if names == 0 {
        bail!("the record of {champion} names no text");
    }
    Ok(changed.then(|| bin.to_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::propbin::{BinField, BinObject};
    use crate::planning::overrides::test_support::fake_install;
    use crate::planning::test_support::{entry, fresh_dir, loaded_mod};

    fn record(key: &str) -> Vec<u8> {
        let text = |name: &str, s: &str| BinField { name: fnv1a_32(name), value: BinValue::String(s.into()) };
        let class_hash = fnv1a_32("CharacterRecord");
        let object = |path_hash, fields| encode_object(&BinObject { path_hash, class_hash, fields }).unwrap();
        let (spell, root) = (object(1, vec![text("title", key)]), object(2, vec![text("name", key)]));
        PropBin { classes: vec![class_hash; 2], objects: vec![spell, root], ..PropBin::default() }.to_bytes()
    }

    /// The game's record is brought along, a mod's own is edited, and only the name in it changes.
    #[test]
    fn the_record_names_the_text_that_stays() {
        let dir = fresh_dir("own_name");
        let wad = "DATA/FINAL/Champions/Ana.wad.client";
        let key = "game_character_displayname_Ana";
        fake_install(&dir, &[(wad, vec![("data/characters/ana/ana.bin", 3, record(key))])]);
        let index = GameIndex::build(&dir).unwrap();
        let expected = {
            let mut bin = PropBin::parse(&record(key)).unwrap();
            bin.objects[1] = PropBin::parse(&record("magnolia_the_champion_name_ana")).unwrap().objects[1].clone();
            bin.to_bytes()
        };
        let mut without = loaded_mod(Vec::new());
        keep_champion_name(&mut without, &index, "ana").unwrap();
        let added = &without.entries[0];
        assert_eq!((added.wad.as_str(), added.path_hash), ("ana.wad.client", record_hash("ana")));
        assert_eq!(added.data, expected);

        let mut with = loaded_mod(vec![entry("ana.wad.client", "data/characters/ana/ana.bin", false, record(key))]);
        keep_champion_name(&mut with, &index, "ana").unwrap();
        assert!(with.entries.len() == 1 && with.entries[0].data == expected);
        assert!(keep_champion_name(&mut without, &index, "nobody").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_record_with_another_key_stays_as_it_is() {
        assert!(with_own_name(&record("Character_Ana_Name"), "ana").unwrap().is_none());
        assert!(with_own_name(&PropBin::default().to_bytes(), "ana").is_err(), "no name at all");
    }
}
