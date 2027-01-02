//! What the tests of the kinds of parts build: mods and WADs.

use crate::formats::mod_reader::{LoadedMod, ModEntry, ModMetadata};
use crate::formats::wad;

pub(super) fn entry(wad: &str, path: &str, data: Vec<u8>) -> ModEntry {
    ModEntry { wad: wad.into(), path_hash: wad::path_hash(path), path_hint: Some(path.into()), data }
}

pub(super) fn mod_of(entries: Vec<ModEntry>) -> LoadedMod {
    LoadedMod {
        archive_size: 0,
        meta: ModMetadata {
            format: "fantome".into(),
            name: "synthetic".into(),
            author: String::new(),
            version: String::new(),
        },
        entries,
        game_data_yaml: None,
        thumbnail: None,
        background: None,
        ignored_files: Vec::new(),
    }
}

/// A v3.4 WAD that stores each of `files` (path hash, content) as one zstd frame.
pub(super) fn zstd_wad(files: &[(u64, Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![0u8; wad::V3_HEADER_LEN];
    out[0..4].copy_from_slice(&[b'R', b'W', 3, 4]);
    out[268..272].copy_from_slice(&(files.len() as u32).to_le_bytes());
    let mut off = wad::V3_HEADER_LEN + files.len() * 32;
    let mut data = Vec::new();
    for (h, content) in files {
        let z = zstd::bulk::compress(content, 3).unwrap();
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&(off as u32).to_le_bytes());
        out.extend_from_slice(&(z.len() as u32).to_le_bytes());
        out.extend_from_slice(&(content.len() as u32).to_le_bytes());
        out.extend_from_slice(&[3, 0, 0, 0]);
        out.extend_from_slice(&xxhash_rust::xxh3::xxh3_64(&z).to_le_bytes());
        off += z.len();
        data.extend_from_slice(&z);
    }
    out.extend_from_slice(&data);
    out
}
