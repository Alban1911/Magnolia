//! What is decided about a plan's files before they get their slots.

use crate::formats::wad::TocEntry;
use crate::packing::fit::memo::{content_key, ContentKey};
use crate::packing::fit::PayloadKind;
use crate::packing::slotprep::prepare_for_slot_at_level;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// What is known of the files of a plan before they get their slots, by index into the plan's files.
#[derive(Debug)]
pub struct Given<'s> {
    /// The slots (path hashes) reserved for some of them, which no other file takes. A file goes there when
    /// it still fits; a BIN is hosted there without another look at its stock slot.
    pub slots: HashMap<usize, u64>,
    /// The zstd level each BIN that stayed in its stock slot fitted it at, when the plan was made with other
    /// paths of the same length: those it does not name were hosted. `None`: not known.
    pub levels: Option<HashMap<usize, i32>>,
    pub stored: &'s Stored,
}

/// What BINs are stored as in their stock slots (`None`: it does not fit), by plan file and content: finding
/// out whether one fits is making it.
#[derive(Debug, Default)]
pub struct Stored(Mutex<StoredBins>);

type StoredBins = HashMap<(usize, ContentKey), Option<Arc<Vec<u8>>>>;

impl Stored {
    /// What the BIN `bytes`, file `i` of the plan, is stored as in `entry`, starting at zstd level `level`.
    pub(super) fn get(
        &self,
        i: usize,
        bytes: &[u8],
        entry: &TocEntry,
        path: Option<&str>,
        level: i32,
    ) -> Option<Arc<Vec<u8>>> {
        let key = (i, content_key(bytes));
        let known = || self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(stored) = known().get(&key) {
            return stored.clone();
        }
        let made = prepare_for_slot_at_level(bytes, PayloadKind::Prop, entry, path.unwrap_or(""), level);
        let made = made.ok().map(Arc::new);
        known().insert(key, made.clone());
        made
    }
}
