//! A list found by searching the whole install, remembered until the game is patched.

use crate::game::index::GameIndex;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// The last list found, in memory and in a file of the cache folder: a line with its key (rules, game
/// version, locale), the list, then a line `.` so that a file cut short is told apart.
pub(crate) struct Remembered<T> {
    /// Name of the file.
    file: &'static str,
    /// Version of the rules the list was found by: part of the key.
    version: u32,
    encode: fn(&[T]) -> String,
    decode: fn(&str) -> Option<Vec<T>>,
    /// Whether the install still has all of it: a repair can change a WAD without a new version.
    still_there: fn(&GameIndex, &[T]) -> bool,
    /// The last list of this process for each game folder, with its key.
    last: Mutex<BTreeMap<PathBuf, (String, Arc<Vec<T>>)>>,
}

impl<T> Remembered<T> {
    pub(crate) const fn new(
        file: &'static str,
        version: u32,
        encode: fn(&[T]) -> String,
        decode: fn(&str) -> Option<Vec<T>>,
        still_there: fn(&GameIndex, &[T]) -> bool,
    ) -> Remembered<T> {
        Remembered { file, version, encode, decode, still_there, last: Mutex::new(BTreeMap::new()) }
    }

    /// The list for a client in `locale`: the remembered one, else what `find` finds. The file is only
    /// written for an install without containers (`stock`).
    pub(crate) fn get(
        &self,
        index: &GameIndex,
        locale: &str,
        stock: bool,
        find: impl FnOnce() -> Option<Vec<T>>,
    ) -> Option<Arc<Vec<T>>> {
        let key = format!("{}|{}|{}", self.version, index.fingerprint(), locale.to_ascii_lowercase());
        let file = crate::game::livecheck::ContainerStore::global().dir().map(|d| d.join(self.file));
        let last = self.last.lock().unwrap().get(index.game_dir()).filter(|l| l.0 == key).map(|l| l.1.clone());
        let known = last
            .or_else(|| self.read(&std::fs::read_to_string(file.as_ref()?).ok()?, &key).map(Arc::new))
            .filter(|v| (self.still_there)(index, v));
        let list = match known {
            Some(v) => v,
            None => {
                let v = find()?;
                if let Some(f) = file.filter(|_| stock) {
                    let tmp = f.with_extension(format!("{}.tmp", std::process::id()));
                    // Best effort: looked for again next time.
                    let _ = std::fs::write(&tmp, self.text(&v, &key)).and_then(|_| std::fs::rename(&tmp, f));
                }
                Arc::new(v)
            }
        };
        self.last.lock().unwrap().insert(index.game_dir().to_path_buf(), (key, list.clone()));
        Some(list)
    }

    /// The content of the file.
    pub(crate) fn text(&self, list: &[T], key: &str) -> String {
        format!("{key}\n{}.\n", (self.encode)(list))
    }

    /// The list in the content of a file, when it is whole and for `key`.
    pub(crate) fn read(&self, text: &str, key: &str) -> Option<Vec<T>> {
        let (first, rest) = text.split_once('\n')?;
        if first != key {
            return None;
        }
        (self.decode)(rest.strip_suffix(".\n")?)
    }
}
