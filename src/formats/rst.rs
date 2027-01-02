//! Riot's text tables (`*.stringtable`): the texts the game shows, by key.
//!
//! Layout of version 5: `"RST"`, a version byte, a `u32` count, that many `u64` entries, then the texts, each
//! ended by a zero byte. An entry is the hash of its key (`xxh3_64` of the lowercase key, its low 38 bits) with
//! the place of its text among the texts above it. The entries are sorted by hash; keys with the same text
//! share it.

use super::{u32_at, u64_at};
use anyhow::{bail, ensure, Context, Result};
use std::collections::HashMap;
use xxhash_rust::xxh3::xxh3_64;

const MAGIC: &[u8] = b"RST\x05";
const HASH_BITS: u32 = 38;
const HASH_MASK: u64 = (1 << HASH_BITS) - 1;

/// The hash a table knows `key` by.
pub fn key_hash(key: &str) -> u64 {
    xxh3_64(key.to_lowercase().as_bytes()) & HASH_MASK
}

/// A table, read.
pub struct StringTable<'a> {
    /// `(key hash, place of the text)`, in the order of the file.
    entries: Vec<(u64, usize)>,
    texts: &'a [u8],
    len: usize,
}

/// A table laid out again with room for texts of any content: everything before that room, and where in it the
/// text of each key goes. Zeros follow it up to the size the table had.
pub struct Roomy {
    pub head: Vec<u8>,
    /// How big the room is.
    pub room: usize,
    /// Per key that was asked for: where its text starts in the room.
    pub starts: Vec<usize>,
}

impl<'a> StringTable<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        ensure!(data.starts_with(MAGIC) && data.len() >= 8, "not a text table of version 5");
        let count = u32_at(data, 4) as usize;
        let start = count.checked_mul(8).and_then(|n| n.checked_add(8)).filter(|s| *s <= data.len());
        let start = start.context("the text table is cut short")?;
        let entries: Vec<(u64, usize)> = (8..start)
            .step_by(8)
            .map(|at| u64_at(data, at))
            .map(|e| (e & HASH_MASK, (e >> HASH_BITS) as usize))
            .collect();
        let texts = &data[start..];
        ensure!(texts.last() == Some(&0) || entries.is_empty(), "the last text of the table has no end");
        ensure!(entries.iter().all(|e| e.1 < texts.len()), "an entry of the text table names no text");
        ensure!(entries.windows(2).all(|w| w[0].0 < w[1].0), "the text table is not sorted");
        Ok(StringTable { entries, texts, len: data.len() })
    }

    fn text_at(&self, at: usize) -> &'a [u8] {
        let text = &self.texts[at..];
        &text[..text.iter().position(|b| *b == 0).unwrap_or(text.len())]
    }

    fn place(&self, key: u64) -> Option<usize> {
        self.entries.binary_search_by_key(&key, |e| e.0).ok().map(|i| self.entries[i].1)
    }

    /// The text of `key` ([`key_hash`]).
    pub fn get(&self, key: u64) -> Option<&'a [u8]> {
        self.place(key).map(|at| self.text_at(at))
    }

    /// Lay the table out again without making it bigger: the text of each key of `own` gets a room of its own of
    /// that many bytes, and the keys `same` are added, each with the text another one has. The room comes from
    /// storing a text that ends a longer one inside it.
    pub fn with_room(&self, own: &[(u64, usize)], same: &[(u64, u64)]) -> Result<Roomy> {
        let mut starts = Vec::with_capacity(own.len());
        let mut in_room: HashMap<u64, usize> = HashMap::with_capacity(own.len());
        let mut room = 0;
        for &(key, len) in own {
            ensure!(self.place(key).is_some(), "the text table has no key {key:010x}");
            ensure!(in_room.insert(key, room).is_none(), "the key {key:010x} is there twice");
            starts.push(room);
            room += len;
        }
        // The added ones have the text the game has, whatever the other one gets.
        let mut entries = self.entries.clone();
        for &(key, like) in same {
            let text = self.place(like).with_context(|| format!("the text table has no key {like:010x}"))?;
            match entries.binary_search_by_key(&key, |e| e.0) {
                Ok(_) => bail!("the text table has the key {key:010x} already"),
                Err(at) => entries.insert(at, (key, text)),
            }
        }
        let (texts, places) = self.packed(entries.iter().filter(|e| !in_room.contains_key(&e.0)).map(|e| e.1));
        let mut head = Vec::with_capacity(self.len);
        head.extend_from_slice(MAGIC);
        head.extend_from_slice(&u32::try_from(entries.len())?.to_le_bytes());
        for (key, old) in &entries {
            let at = in_room.get(key).map_or_else(|| places[old], |start| texts.len() + start);
            ensure!(at >> (64 - HASH_BITS) == 0, "the text table is too big");
            head.extend_from_slice(&((at as u64) << HASH_BITS | key).to_le_bytes());
        }
        head.extend_from_slice(&texts);
        ensure!(head.len() + room <= self.len, "the text table has no {room} bytes to spare");
        Ok(Roomy { head, room, starts })
    }

    /// The texts at `used`, each once, those that end a longer one inside it, and where each is now.
    fn packed(&self, used: impl Iterator<Item = usize>) -> (Vec<u8>, HashMap<usize, usize>) {
        let mut all: Vec<(usize, &[u8])> = used.map(|at| (at, self.text_at(at))).collect();
        // Read from its end, a text that ends another one comes right before one it ends.
        all.sort_unstable_by(|a, b| a.1.iter().rev().cmp(b.1.iter().rev()).then(a.0.cmp(&b.0)));
        all.dedup_by_key(|t| t.0);
        // Per text, last to first: the text it is stored in, and where in that.
        let mut hosts: HashMap<usize, (usize, usize)> = HashMap::with_capacity(all.len());
        for (i, (at, text)) in all.iter().enumerate().rev() {
            let host = all.get(i + 1).filter(|next| next.1.ends_with(text)).map(|next| {
                let (host, inside) = hosts[&next.0];
                (host, inside + next.1.len() - text.len())
            });
            hosts.insert(*at, host.unwrap_or((*at, 0)));
        }
        // In the order they had: they compress as well as before.
        all.sort_unstable_by_key(|t| t.0);
        let mut texts = Vec::new();
        let mut kept: HashMap<usize, usize> = HashMap::new();
        for (at, text) in all.iter().filter(|t| hosts[&t.0].0 == t.0) {
            kept.insert(*at, texts.len());
            texts.extend_from_slice(text);
            texts.push(0);
        }
        (texts, hosts.into_iter().map(|(at, (host, inside))| (at, kept[&host] + inside)).collect())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A table of `texts` by key, laid out as Riot does it.
    pub(crate) fn table(texts: &[(&str, &str)]) -> Vec<u8> {
        let (mut all, mut places) = (Vec::new(), HashMap::new());
        let mut entries: BTreeMap<u64, usize> = BTreeMap::new();
        for (key, text) in texts {
            let at = *places.entry(*text).or_insert_with(|| {
                all.extend_from_slice(text.as_bytes());
                all.push(0);
                all.len() - text.len() - 1
            });
            entries.insert(key_hash(key), at);
        }
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        entries.iter().for_each(|(k, at)| out.extend_from_slice(&((*at as u64) << HASH_BITS | k).to_le_bytes()));
        out.extend_from_slice(&all);
        out
    }

    /// The whole table with `fill` in its room.
    fn whole(roomy: &Roomy, fill: &[u8], len: usize) -> Vec<u8> {
        let mut out = [&roomy.head[..], fill].concat();
        out.resize(len, 0);
        out
    }

    /// Every other text stays, those inside longer ones included, and the new key keeps the old text.
    #[test]
    fn only_the_texts_asked_for_change() {
        let raw = table(&[
            ("Name_Ana", "Ana"),
            ("title", "the Queen Ana"),
            ("quote", "I am the Queen Ana"),
            ("other", "Ana"),
            ("empty", ""),
            ("accent", "Reine des épées"),
            ("sword", "épées"),
            ("long", "nothing ends with this one, so that there is some room to take from the others"),
        ]);
        let t = StringTable::parse(&raw).unwrap();
        assert_eq!(t.get(key_hash("NAME_ana")), Some(&b"Ana"[..]));
        let roomy = t.with_room(&[(key_hash("name_ana"), 8)], &[(key_hash("own_ana"), key_hash("name_ana"))]).unwrap();
        assert_eq!((roomy.room, &roomy.starts), (8, &vec![0]));
        let new = whole(&roomy, b"Ana 2\0\0\0", raw.len());
        let n = StringTable::parse(&new).unwrap();
        assert_eq!(n.get(key_hash("name_ana")), Some(&b"Ana 2"[..]));
        assert_eq!(n.get(key_hash("own_ana")), Some(&b"Ana"[..]));
        for key in ["title", "quote", "other", "empty", "accent", "sword", "long"] {
            assert_eq!(n.get(key_hash(key)), t.get(key_hash(key)), "{key}");
        }
    }

    #[test]
    fn what_cannot_be_laid_out_is_refused() {
        let raw = table(&[("a", "one"), ("b", "two")]);
        let t = StringTable::parse(&raw).unwrap();
        assert!(t.with_room(&[(key_hash("a"), 64)], &[]).is_err(), "no room");
        assert!(t.with_room(&[(key_hash("c"), 1)], &[]).is_err(), "no such key");
        assert!(t.with_room(&[], &[(key_hash("b"), key_hash("a"))]).is_err(), "the key is taken");
        assert!(StringTable::parse(b"RST\x04\0\0\0\0").is_err(), "another version");
        assert!(StringTable::parse(&raw[..20]).is_err(), "cut short");
    }
}
