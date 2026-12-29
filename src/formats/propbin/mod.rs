//! League property BINs: `PROP` files and the `PTCH` files that override them.
//!
//! `container` splits a file into objects, `tree` reads and writes the values inside one, `rewrite`
//! finds and replaces the assets they name, `pad` brings a file to an exact size. `bank` does the same
//! kind of work for Wwise sound banks (`.bnk`), which are named by hash as well.
//!
//! Container layout (all little-endian):
//! ```text
//! [ "PTCH" u64 header-field ]                      only for PTCH (override) bins
//! "PROP" u32 version                               1, 2 or 3
//! [ u32 dep_count { u16 len, bytes }* ]            version >= 2
//! u32 obj_count, u32 class_hash * obj_count
//! { u32 size, object bytes }* obj_count
//! [ u32 patch_count { u32 object_hash, u32 len, body[len] }* ]   PTCH and version >= 3
//!     body = u8 kind, u16 len + property path, value
//! ```

mod bank;
mod container;
mod pad;
mod rewrite;
mod tree;

pub use bank::{
    bank_stem, bnk_referenced_bank_ids, bnk_stid_entries, pad_bnk_exact, retarget_bnk, retarget_bnk_refs, wwise_hash,
    BankTarget,
};
pub use container::{
    build_ptch_stub_bin, build_small_stub_bin, build_stub_bin, build_stub_bin_for, declared_object_hashes, BinPatch,
    PropBin,
};
pub use pad::{pad_prop_exact, DUMMY_OVERHEAD, DUMMY_STRING_MAX};
pub use rewrite::{extract_all_file_hashes, path_strings, texture_path_variants};
pub use tree::{decode_object, encode_object, object_hash, BinField, BinObject, BinStruct, BinValue};

const PROP_MAGIC: &[u8; 4] = b"PROP";
const PTCH_MAGIC: &[u8; 4] = b"PTCH";

/// True for any property bin this module can parse: plain `PROP` or `PTCH` override bins.
/// Use this instead of `starts_with(b"PROP")` when deciding whether bytes are a BIN.
pub fn is_prop_like(data: &[u8]) -> bool {
    data.starts_with(PROP_MAGIC) || data.starts_with(PTCH_MAGIC)
}

// Kinds of a value, as the file stores them.
pub const KIND_NONE: u8 = 0;
pub const KIND_BOOL: u8 = 1;
pub const KIND_I8: u8 = 2;
pub const KIND_U8: u8 = 3;
pub const KIND_I16: u8 = 4;
pub const KIND_U16: u8 = 5;
pub const KIND_I32: u8 = 6;
pub const KIND_U32: u8 = 7;
pub const KIND_I64: u8 = 8;
pub const KIND_U64: u8 = 9;
pub const KIND_F32: u8 = 10;
pub const KIND_VEC2: u8 = 11;
pub const KIND_VEC3: u8 = 12;
pub const KIND_VEC4: u8 = 13;
pub const KIND_MTX44: u8 = 14;
pub const KIND_RGBA: u8 = 15;
pub const KIND_STRING: u8 = 16;
pub const KIND_HASH: u8 = 17;
pub const KIND_FILE: u8 = 18;
pub const KIND_LIST: u8 = 128;
pub const KIND_LIST2: u8 = 129;
pub const KIND_POINTER: u8 = 130;
pub const KIND_EMBED: u8 = 131;
pub const KIND_LINK: u8 = 132;
pub const KIND_OPTION: u8 = 133;
pub const KIND_MAP: u8 = 134;
pub const KIND_FLAG: u8 = 135;

/// Standard 32-bit FNV-1a hash (XOR then multiply) for PROP names, classes, object paths, and links.
pub fn fnv1a_32(text: &str) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for b in text.to_ascii_lowercase().as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

#[cfg(test)]
pub(crate) mod tests;
