//! Binary, archive and League asset formats: WADs, Riot manifests, property BINs, textures,
//! mod archives and `game_data` YAML edits.

pub mod gamedata;
pub mod mod_reader;
pub mod propbin;
pub mod rman;
pub mod rst;
pub mod textures;
pub mod wad;
pub mod wpk;

/// Little-endian numbers at a byte offset the caller has checked.
pub(crate) fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(data[at..at + 2].try_into().unwrap())
}

pub(crate) fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

pub(crate) fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().unwrap())
}

/// The hash written as 16 hexadecimal digits.
pub(crate) fn hash_from_hex(s: &str) -> Option<u64> {
    let all_digits = s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit());
    all_digits.then(|| u64::from_str_radix(s, 16).ok()).flatten()
}
