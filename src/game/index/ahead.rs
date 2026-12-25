//! Many entries of a WAD, read in the order they are stored in and many at a time. In any other order a hard
//! disk spends its time on the way: going somewhere else takes it as long as reading a megabyte.

use super::GameIndex;
use crate::formats::wad::TocEntry;
use anyhow::Result;
use rayon::prelude::*;
use std::ops::Range;

/// Most bytes read at once.
const READ_SIZE: u64 = 8 << 20;
/// What lies between two entries is read as well when it is no more than this.
const READ_OVER: u64 = 1 << 20;

/// The reads that bring all of `wanted`, places in a file by their start: from where to where, and which of
/// `wanted` are there.
pub(super) fn reads(wanted: impl Iterator<Item = Range<u64>>) -> Vec<(Range<u64>, Range<usize>)> {
    let mut reads: Vec<(Range<u64>, Range<usize>)> = Vec::new();
    for (i, place) in wanted.enumerate() {
        match reads.last_mut() {
            Some((read, of)) if place.start <= read.end + READ_OVER && place.end <= read.start + READ_SIZE => {
                read.end = read.end.max(place.end);
                of.end = i + 1;
            }
            _ => reads.push((place, i..i + 1)),
        }
    }
    reads
}

impl GameIndex {
    /// `f` of each of `entries` of `wad` and its content, in their order.
    pub fn read_all<T: Send>(
        &self,
        wad: &str,
        entries: &[TocEntry],
        f: impl Fn(&TocEntry, Result<Vec<u8>>) -> T + Sync,
    ) -> Result<Vec<T>> {
        let reader = self.reader(wad)?;
        let mut stored: Vec<usize> = (0..entries.len()).collect();
        stored.sort_unstable_by_key(|&i| entries[i].off);
        let place = |&i: &usize| entries[i].off as u64..entries[i].off as u64 + entries[i].csz as u64;
        let mut out: Vec<(usize, T)> = reads(stored.iter().map(place))
            .into_par_iter()
            .flat_map_iter(|(read, of)| {
                let ahead = reader.ahead(read);
                let each = |&i: &usize| (i, f(&entries[i], reader.entry_from(&ahead, &entries[i])));
                stored[of].iter().map(each).collect::<Vec<_>>()
            })
            .collect();
        out.sort_unstable_by_key(|(i, _)| *i);
        Ok(out.into_iter().map(|(_, t)| t).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours_are_read_at_once() {
        let mb = 1 << 20;
        let wanted = [0..10, 10..20, 500..600, 2 * mb..3 * mb, 3 * mb..9 * mb, 9 * mb..30 * mb, 30 * mb..30 * mb + 5];
        let expected = [
            (0..600, 0..3),
            // More than a megabyte further.
            (2 * mb..9 * mb, 3..5),
            // Too much for one read, and larger than one itself.
            (9 * mb..30 * mb, 5..6),
            (30 * mb..30 * mb + 5, 6..7),
        ];
        assert_eq!(reads(wanted.into_iter()), expected);
        assert!(reads(std::iter::empty()).is_empty());
    }
}
