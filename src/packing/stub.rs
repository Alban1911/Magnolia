//! Stubs: what a stock slot gets when its BIN is in another slot, a small BIN that only links to it.
//!
//! The usual one ([`build_stub_bin_for`]) links a path of the usual length and is padded like any BIN. A
//! slot with no room for that (262 bytes compressed, for instance) can still take the small
//! one ([`build_small_stub_bin`]), which links a [`short_link`](crate::packing::pathsynth::short_link). Only
//! some slots have such a path, so what is hosted for it must go to one of those
//! ([`PackItem::short_link`](crate::packing::pack::PackItem::short_link)).

use crate::formats::propbin::{build_small_stub_bin, build_stub_bin_for};
use crate::formats::wad::{TocEntry, TYPE_ZSTD};
use crate::packing::fit::{fit, NoFit, PayloadSize, SlotDims};
use crate::packing::pathsynth::{RefPaths, SHORT_LINK_LEN};
use crate::packing::slotprep::aligns;
use anyhow::Result;

/// What a slot of a BIN that is no override BIN holds, as far as a stub is concerned (skin BINs never are).
pub const PROP_BIN: &[u8] = b"PROP";

/// The stub linking `link` for the stock slot `entry`, which holds `stock`: the small one for a short link,
/// unless the slot needs another form (the game wants the `PTCH` header of an override BIN, and a raw slot is
/// filled inside a padding object).
pub fn stub_for(link: &str, entry: &TocEntry, stock: &[u8]) -> Vec<u8> {
    let small = link.len() == SHORT_LINK_LEN && entry.typ == TYPE_ZSTD && stock.starts_with(b"PROP");
    let small = small.then(|| build_small_stub_bin(link, entry.usz as usize)).flatten();
    small.unwrap_or_else(|| build_stub_bin_for(link, stock))
}

/// Whether the stock slot `entry`, prepared as `slot_path`, can hold `stub`.
pub fn takes_stub(stub: &[u8], entry: &TocEntry, slot_path: &str) -> std::result::Result<(), NoFit> {
    let dims = SlotDims::from(entry);
    match fit(&PayloadSize::measure(stub), dims) {
        Ok(_) => Ok(()),
        // The estimate is pessimistic and there is one slot: the real aligner decides.
        Err(NoFit::CompressedTooLarge { .. }) if aligns(stub, dims, entry.path_hash, slot_path) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Whether `entry`, which holds `stock`, takes a stub with a short link only.
pub fn needs_short_link(entry: &TocEntry, stock: &[u8], slot_path: &str) -> Result<bool> {
    /// As hard to compress as a short link can be: no byte twice.
    const HARDEST: &str = "5kc6fs3v2m.bin";
    let takes = |link: &str| takes_stub(&stub_for(link, entry, stock), entry, slot_path).is_ok();
    Ok(!takes(&RefPaths::StandIn.get(entry.path_hash, ".bin")?) && takes(HARDEST))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::propbin::PropBin;
    use crate::packing::fit::PayloadKind;
    use crate::packing::pathsynth::short_link;
    use crate::packing::slotprep::prepare_for_slot;

    /// A slot of `usz` bytes, `csz` compressed.
    fn slot(usz: u32, csz: u32) -> TocEntry {
        TocEntry {
            path_hash: 0x1234_5678_9ABC_DEF0,
            off: 0,
            csz,
            usz,
            typ: TYPE_ZSTD,
            subchunk_count: 0,
            duplicate: false,
            first_subchunk: 0,
            checksum: 0x0123_4567_89AB_CDEF,
        }
    }

    #[test]
    fn a_slot_too_small_for_the_usual_stub_takes_the_small_one() {
        let (stock, path) = (b"PROP".as_slice(), "x.bin");
        assert!(needs_short_link(&slot(365, 262), stock, path).unwrap());
        assert!(!needs_short_link(&slot(767, 400), stock, path).unwrap(), "room for the usual one");
        // Up to 240 bytes the checksum works another way and takes less room.
        assert!(!needs_short_link(&slot(363, 239), stock, path).unwrap(), "room for the usual one");
        let usual = stub_for(&RefPaths::StandIn.get(1, ".bin").unwrap(), &slot(363, 239), stock);
        assert!(takes_stub(&usual, &slot(363, 239), path).is_ok());
        assert!(!needs_short_link(&slot(365, 250), stock, path).unwrap(), "no room for either");
        assert!(!needs_short_link(&slot(365, 262), b"PTCH", path).unwrap(), "override BINs keep their format");
        assert!(!needs_short_link(&TocEntry { typ: 0, csz: 365, ..slot(365, 262) }, stock, path).unwrap());

        // What is written: exactly the slot's size and checksum, and it links the hosted BIN.
        let entry = slot(365, 262);
        let link = short_link(7_522_855_691_115_874_521).unwrap();
        let stub = stub_for(&link, &entry, stock);
        let stored = prepare_for_slot(&stub, PayloadKind::Prop, &entry, path).unwrap();
        assert_eq!((stored.len(), xxhash_rust::xxh3::xxh3_64(&stored)), (262, entry.checksum));
        let mut frame = Vec::new();
        std::io::Read::read_to_end(&mut zstd::stream::Decoder::new(&stored[..]).unwrap(), &mut frame).unwrap();
        assert_eq!(frame, stub);
        let pb = PropBin::parse(&frame).unwrap();
        assert_eq!((pb.dependencies, pb.objects.len()), (vec![link.into_bytes()], 1));
        assert!(pb.trailing.iter().all(|&b| b == 0));
    }

    #[test]
    fn the_length_of_the_link_tells_which_stub() {
        let entry = slot(767, 400);
        let usual = RefPaths::StandIn.get(1, ".bin").unwrap();
        assert_eq!(stub_for(&usual, &entry, b"PROP"), build_stub_bin_for(&usual, b"PROP"));
        assert_eq!(stub_for("abcdefghij.bin", &entry, b"PROP").len(), 767);
    }
}
