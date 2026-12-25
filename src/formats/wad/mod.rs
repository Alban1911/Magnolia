//! WAD archives: table of contents, stored chunks and their decoded content.
//!
//! Layout (all little-endian):
//! - v3.x (every WAD of the live client, any minor version): `"RW" major minor`, 256-byte signature,
//!   8-byte checksum, `u32` entry count at offset 268, entries (32 B each) from offset 272.
//! - v2: `"RW" 2 minor`, signature length + 83-byte signature, checksum, `u16` TOC start at 96,
//!   `u16` entry size (32) at 98, `u32` entry count at 100.
//! - v1: `"RW" 1 minor`, `u16` TOC start at 4, `u16` entry size (24) at 6, `u32` count at 8.
//!
//! Entry (v2/v3, 32 B): `u64 path_hash, u32 offset, u32 csz, u32 usz, u8 type|subchunks<<4,
//! u8 duplicate, u16 first_subchunk, u64 checksum`. v1 entries are the first 24 bytes of that.
//! In v3 the low nibble of byte 20 is the storage type and the high nibble the subchunk count;
//! v1/v2 have no subchunks.
//!
//! Storage types: 0 raw, 1 gzip, 2 file redirection (link), 3 zstd, 4 zstd "multi" (the data is
//! the concatenation of `subchunk_count` subchunks, each a zstd frame, or stored raw when the
//! subchunk's compressed size equals its uncompressed size; the per-subchunk sizes live in the
//! WAD's own `<rel path>.subchunktoc` entry, see [`read_subchunk_toc`]).
//!
//! v1/v2 support follows the LeagueToolkit layout; no live WAD uses it.

use std::fs::File;
use xxhash_rust::xxh64::xxh64;

mod entry;
mod name;
mod toc;

pub(crate) use entry::zstd_decompress;
pub use entry::{
    decode, read_entry_from, read_head_from, read_raw_from, read_subchunk_toc, ReadAhead, ReadAt, SubChunk, HEAD_SIZE,
};
pub use name::{canonical_locale, is_locale_segment, WadName};
pub use toc::{read_toc, Toc, TocEntry};

/// Storage type 0: bytes stored as-is (`csz == usz`).
pub const TYPE_RAW: u8 = 0;
/// Storage type 1: gzip (not used by live WADs).
pub const TYPE_GZIP: u8 = 1;
/// Storage type 2: file redirection (the data is a path string, not file content).
pub const TYPE_LINK: u8 = 2;
/// Storage type 3: one zstd frame (Magnolia-aligned slots also append a skippable frame).
pub const TYPE_ZSTD: u8 = 3;
/// Storage type 4: `subchunk_count` concatenated subchunks (zstd frames or raw).
pub const TYPE_ZSTD_MULTI: u8 = 4;

/// Size of the v3.x header (entries start right after it).
pub const V3_HEADER_LEN: usize = 272;

/// `xxh64` of a game path, normalised the way Riot hashes paths (lowercase, `/` separators).
pub fn path_hash(path: &str) -> u64 {
    let norm = path.replace('\\', "/").to_ascii_lowercase();
    xxh64(norm.as_bytes(), 0)
}

/// Positional read that does not depend on (or race on) the file cursor, so one `File` can be
/// shared across threads.
pub fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0usize;
        while done < buf.len() {
            let n = file.seek_read(&mut buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "unexpected end of WAD file"));
            }
            done += n;
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, offset)
    }
}

#[cfg(test)]
mod tests;
