//! The game's text table with room for the names of custom skins.
//!
//! Compressing it takes ten seconds: it is done once, with the names in a block of its own that is stored as it
//! is. Other names are then written over the bytes of that block.

use super::{champion_key, shown_key};
use crate::files::write_atomic;
use crate::formats::rst::{key_hash, StringTable};
use crate::formats::wad::{path_hash, zstd_decompress, TocEntry, TYPE_ZSTD};
use crate::game::index::GameIndex;
use crate::packing::xxh3_align::{align_zstd_frame, prefix_budget};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::Path;
use xxhash_rust::xxh3::{xxh3_64, Xxh3};

/// Version of what is saved ([`NameTable::save`]).
const VERSION: u32 = 1;
/// Room for one name, in bytes, with the zero at its end. More when the game's own is longer.
const ROOM: usize = 64;
/// A zstd block holds no more.
const BLOCK: usize = 128 << 10;
/// The first is mostly enough, the second four times as slow.
const LEVELS: [i32; 2] = [20, 22];

/// Where the table for the client locale `locale` is: the WAD as the install spells it, and its entry.
pub(crate) fn table_slot(index: &GameIndex, locale: &str) -> Result<(String, TocEntry)> {
    let wad = format!("DATA/FINAL/Localized/Global.{locale}.wad.client");
    let rel = index.rel(&wad).with_context(|| format!("{wad} is not installed"))?;
    let toc = index.toc(rel)?;
    // Whatever the language, its table has the path of the English one.
    let entry = toc.get(path_hash("data/menu/en_us/lol.stringtable"));
    Ok((rel.to_string(), *entry.with_context(|| format!("{rel} has no text table"))?))
}

/// One text that can be changed.
#[derive(Serialize, Deserialize)]
struct Place {
    /// Where its room starts in the block, and how big it is.
    at: usize,
    room: usize,
    /// What the game has there.
    stock: String,
}

#[derive(Serialize, Deserialize)]
struct About {
    /// What it was made from ([`made_of`]).
    of: String,
    /// The skins it was made for, those without a name in the game included.
    skins: BTreeSet<(String, u32)>,
    places: BTreeMap<String, Place>,
    /// Where the block of the names starts in the frame, and in the table.
    in_frame: usize,
    in_table: usize,
    room: usize,
    /// Of the table without that block ([`rest`]).
    rest: u64,
}

pub(crate) struct NameTable {
    about: About,
    frame: Vec<u8>,
}

/// Names the stock table of `slot`, and how it is laid out.
fn made_of(slot: &TocEntry) -> String {
    format!("{VERSION}|{:016x}|{}|{}", slot.checksum, slot.csz, slot.usz)
}

/// The hash of `table` without the `room` bytes at `at`.
fn rest(table: &[u8], at: usize, room: usize) -> u64 {
    let mut h = Xxh3::new();
    h.update(&table[..at]);
    h.update(&table[at + room..]);
    h.digest()
}

/// `len` bytes that can't be compressed: their block is stored as it is.
fn noise(len: usize) -> Vec<u8> {
    let mut out: Vec<u8> = (0..len.div_ceil(8) as u64).flat_map(|i| xxh3_64(&i.to_le_bytes()).to_le_bytes()).collect();
    out.truncate(len);
    out
}

/// `name` as the game can show it in `room` bytes: without what it takes for markup, cut where it is too long.
fn fitted(name: &str, room: usize) -> String {
    const CUT: char = '…';
    let plain: String = name.chars().filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '@' | '{' | '}')).collect();
    let plain = plain.trim();
    if plain.len() < room {
        return plain.to_string();
    }
    let mut end = room - 1 - CUT.len_utf8();
    while !plain.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{CUT}", plain[..end].trim_end())
}

impl NameTable {
    /// Make the table of `slot`, which holds `stock`, with room for the names of `skins`: `(champion, number)`. Those
    /// the game has no name for are left out. Takes ten seconds.
    pub(crate) fn make(slot: &TocEntry, stock: &[u8], skins: &BTreeSet<(String, u32)>) -> Result<NameTable> {
        ensure!(slot.typ == TYPE_ZSTD && stock.len() == slot.usz as usize, "the text table is stored in another way");
        let table = StringTable::parse(stock)?;
        let (mut places, mut own, mut same) = (BTreeMap::new(), Vec::new(), Vec::new());
        for (champion, n) in skins {
            let key = shown_key(champion, *n);
            let Some(text) = table.get(key_hash(&key)) else { continue };
            let room = ROOM.max(text.len() + 1);
            own.push((key_hash(&key), room));
            places.insert(key, Place { at: 0, room, stock: std::str::from_utf8(text)?.to_string() });
        }
        for champion in skins.iter().map(|s| &s.0).collect::<BTreeSet<_>>() {
            if places.contains_key(&shown_key(champion, 0)) {
                same.push((key_hash(&champion_key(champion)), key_hash(&shown_key(champion, 0))));
            }
        }
        let roomy = table.with_room(&own, &same)?;
        ensure!(roomy.room <= BLOCK, "{} names are more than fit", own.len());
        let starts: HashMap<u64, usize> = own.iter().map(|o| o.0).zip(roomy.starts).collect();
        places.iter_mut().for_each(|(key, place)| place.at = starts[&key_hash(key)]);
        let gap = noise(roomy.room);
        let zeros = vec![0u8; stock.len() - roomy.head.len() - gap.len()];
        let most = prefix_budget(slot.csz as usize).saturating_sub(8);
        for level in LEVELS {
            let (frame, in_frame) = compressed(&roomy.head, &gap, &zeros, level)?;
            if frame.len() > most {
                continue;
            }
            let whole = [&roomy.head[..], &gap, &zeros].concat();
            ensure!(zstd_decompress(&frame, whole.len())? == whole, "the text table does not decompress to itself");
            let (in_table, room) = (roomy.head.len(), roomy.room);
            let rest = rest(&whole, in_table, room);
            let about = About { of: made_of(slot), skins: skins.clone(), places, in_frame, in_table, room, rest };
            return Ok(NameTable { about, frame });
        }
        bail!("the text table has no room for {} names", own.len())
    }

    /// Whether it is the table of `slot`, made for all of `skins`.
    pub(crate) fn is_for(&self, slot: &TocEntry, skins: &BTreeSet<(String, u32)>) -> bool {
        self.about.of == made_of(slot) && skins.is_subset(&self.about.skins)
    }

    /// Whether the text of `key` can be another one.
    pub(crate) fn has(&self, key: &str) -> bool {
        self.about.places.contains_key(key)
    }

    /// The exact bytes of `slot` with the texts `names`, by key.
    pub(crate) fn with(&self, slot: &TocEntry, names: &BTreeMap<String, String>) -> Result<Vec<u8>> {
        ensure!(self.about.of == made_of(slot), "the text table is another one");
        let about = &self.about;
        let mut block = vec![0u8; about.room];
        for (key, place) in &about.places {
            let name = names.get(key).map(|n| fitted(n, place.room)).filter(|n| !n.is_empty());
            let text = name.as_deref().unwrap_or(&place.stock);
            block[place.at..][..text.len()].copy_from_slice(text.as_bytes());
        }
        if let Some(key) = names.keys().find(|k| !self.has(k)) {
            bail!("the text table has no room for {key}");
        }
        let mut frame = self.frame.clone();
        frame[about.in_frame..][..about.room].copy_from_slice(&block);
        let bytes = align_zstd_frame(&frame, slot.csz as usize, slot.checksum)?;
        // The frame may come from a file.
        let table = zstd_decompress(&bytes, slot.usz as usize)?;
        let as_made = table.len() == slot.usz as usize
            && table[about.in_table..][..about.room] == block
            && rest(&table, about.in_table, about.room) == about.rest;
        ensure!(as_made, "the text table that was made is damaged");
        Ok(bytes)
    }

    pub(crate) fn save(&self, path: &Path) -> Result<()> {
        let mut out = serde_json::to_vec(&self.about)?;
        out.push(b'\n');
        out.extend_from_slice(&self.frame);
        write_atomic(path, &out)
    }

    pub(crate) fn load(path: &Path) -> Result<NameTable> {
        let all = fs::read(path)?;
        let end = all.iter().position(|b| *b == b'\n').context("not a text table of Magnolia")?;
        let about: About = serde_json::from_slice(&all[..end])?;
        let frame = all[end + 1..].to_vec();
        let fits = |at: usize, len: usize, all: usize| at.checked_add(len).is_some_and(|end| end <= all);
        let sound = fits(about.in_frame, about.room, frame.len())
            && about.places.values().all(|p| fits(p.at, p.room, about.room) && p.stock.len() < p.room);
        ensure!(sound, "the text table that was made is damaged");
        Ok(NameTable { about, frame })
    }
}

/// `head`, `gap` and `tail` as one zstd frame, with the gap as it is in it, and where.
fn compressed(head: &[u8], gap: &[u8], tail: &[u8], level: i32) -> Result<(Vec<u8>, usize)> {
    let mut z = zstd::stream::write::Encoder::new(Vec::new(), level)?;
    z.include_contentsize(true)?;
    z.set_pledged_src_size(Some((head.len() + gap.len() + tail.len()) as u64))?;
    z.write_all(head)?;
    // Each flush ends a block.
    z.flush()?;
    let before = z.get_ref().len();
    z.write_all(gap)?;
    z.flush()?;
    let at = z.get_ref()[before..].windows(gap.len().max(1)).position(|w| w == gap);
    let at = before + at.context("the names were not stored as they are")?;
    z.write_all(tail)?;
    Ok((z.finish()?, at))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::rst::tests::table;
    use crate::game::index::test_support::real_game_dir;
    use crate::planning::test_support::fresh_dir;

    /// A table in which the texts of [`shown_key`] of `ana` and others are, and the slot it is in.
    fn stock() -> (TocEntry, Vec<u8>) {
        let long: Vec<(String, String)> = (1..60).map(|n| (format!("line_{n}"), "x".repeat(n))).collect();
        let (base, second) = (shown_key("Ana", 0), shown_key("Ana", 2));
        let mut texts = vec![(base.as_str(), "Ana"), (&second, "Ana of the Sea"), ("other", "Ana")];
        texts.extend(long.iter().map(|(k, t)| (k.as_str(), t.as_str())));
        let data = table(&texts);
        let csz = zstd::bulk::compress(&data, 1).unwrap().len() as u32 + 600;
        let slot = TocEntry {
            path_hash: 1,
            off: 0,
            csz,
            usz: data.len() as u32,
            typ: TYPE_ZSTD,
            subchunk_count: 0,
            duplicate: false,
            first_subchunk: 0,
            checksum: 0x1234,
        };
        (slot, data)
    }

    fn skins() -> BTreeSet<(String, u32)> {
        [0, 2, 9].map(|n| ("ana".to_string(), n)).into()
    }

    #[test]
    fn only_the_names_given_change() {
        let (slot, data) = stock();
        let made = NameTable::make(&slot, &data, &skins()).unwrap();
        assert!(made.has(&shown_key("ana", 2)) && !made.has(&shown_key("ana", 9)), "the game has no such skin");
        assert!(made.is_for(&slot, &skins()) && !made.is_for(&slot, &[("bo".to_string(), 0)].into()));
        assert!(!made.is_for(&TocEntry { checksum: 1, ..slot }, &skins()), "another version of the game");

        let dir = fresh_dir("name_table");
        made.save(&dir.join("t")).unwrap();
        let made = NameTable::load(&dir.join("t")).unwrap();
        let bytes = made.with(&slot, &[(shown_key("ana", 0), "Ana 2".to_string())].into()).unwrap();
        assert_eq!((bytes.len(), xxh3_64(&bytes)), (slot.csz as usize, slot.checksum));
        let new = zstd_decompress(&bytes, slot.usz as usize).unwrap();
        assert_eq!(new.len(), data.len());
        let (new, old) = (StringTable::parse(&new).unwrap(), StringTable::parse(&data).unwrap());
        assert_eq!(new.get(key_hash(&shown_key("ana", 0))), Some(&b"Ana 2"[..]));
        assert_eq!(new.get(key_hash(&champion_key("ana"))), Some(&b"Ana"[..]));
        for key in (1..60).map(|n| format!("line_{n}")).chain([shown_key("ana", 2), "other".into()]) {
            assert_eq!(new.get(key_hash(&key)), old.get(key_hash(&key)), "{key}");
        }
        assert!(made.with(&slot, &[(shown_key("ana", 9), "x".to_string())].into()).is_err());

        // A file that was damaged is noticed before anything is written.
        let mut saved = fs::read(dir.join("t")).unwrap();
        let end = saved.iter().position(|b| *b == b'\n').unwrap();
        saved[end + 40] ^= 0xff;
        fs::write(dir.join("t"), &saved).unwrap();
        assert!(NameTable::load(&dir.join("t")).and_then(|t| t.with(&slot, &BTreeMap::new())).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_are_made_to_fit() {
        assert_eq!(fitted("  Dragon\nLore <3 ", 64), "DragonLore 3");
        assert_eq!(fitted("épée", 7), "épée", "six bytes and the zero");
        assert_eq!(fitted("épée", 6), "é…");
        assert_eq!(fitted("<{{}}>", 64), "");
    }

    /// Every champion of the real game: a name for each of its skins fits, and its record can keep its own.
    #[test]
    #[ignore = "reads a League install (MAGNOLIA_GAME_DIR)"]
    fn every_champion_can_have_a_name() {
        let index = GameIndex::build(&real_game_dir().expect("a League install")).unwrap();
        let locale = index.detect_locale().unwrap();
        let (rel, slot) = table_slot(&index, &locale).unwrap();
        let stock = index.read_entry(&rel, &slot).unwrap();
        let champions = index.champion_names();
        let bases: BTreeSet<(String, u32)> = champions.iter().map(|c| (c.clone(), 0)).collect();
        let start = std::time::Instant::now();
        let made = NameTable::make(&slot, &stock, &bases).unwrap();
        println!(
            "{} names in {:?}, {} of {} bytes",
            made.about.places.len(),
            start.elapsed(),
            made.frame.len(),
            slot.csz
        );
        let start = std::time::Instant::now();
        made.with(&slot, &[(shown_key("talon", 0), "Talon Splendor Opus".to_string())].into()).unwrap();
        println!("one name written in {:?}", start.elapsed());
        for c in champions.iter().filter(|c| made.has(&shown_key(c, 0))) {
            let mut m = crate::planning::test_support::loaded_mod(Vec::new());
            match super::super::keep_champion_name(&mut m, &index, c) {
                Ok(()) if m.entries.is_empty() => println!("{c}: the chat has a text of its own"),
                Ok(()) => {}
                Err(e) => println!("{c}: {e:#}"),
            }
        }
    }
}
