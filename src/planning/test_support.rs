//! Mods made up in memory, for the tests of the planning modules.

use crate::formats::mod_reader::{LoadedMod, ModEntry, ModMetadata};
use crate::formats::wad::path_hash;

/// A file of a mod, with its path as text only when `hinted`.
pub(crate) fn entry(wad: &str, path: &str, hinted: bool, data: Vec<u8>) -> ModEntry {
    ModEntry { wad: wad.into(), path_hash: path_hash(path), path_hint: hinted.then(|| path.into()), data }
}

/// A mod with these files.
pub(crate) fn loaded_mod(entries: Vec<ModEntry>) -> LoadedMod {
    LoadedMod {
        archive_size: 0,
        meta: ModMetadata { format: "fantome".into(), name: "t".into(), author: String::new(), version: String::new() },
        entries,
        game_data_yaml: None,
        thumbnail: None,
        background: None,
        ignored_files: Vec::new(),
    }
}

/// An empty folder for the test `name`.
pub(crate) fn fresh_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("magnolia_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Build a valid `TOC3.0` file with `bundled` bundled shaders and `stype` (0=VS, 1=PS).
pub(crate) fn fake_toc3(bundled: u32, stype: u32, extra_shaders: u32) -> Vec<u8> {
    let sh_cnt = bundled.max(1) + extra_shaders;
    let mut out = Vec::new();
    out.extend_from_slice(&6u32.to_le_bytes());
    out.extend_from_slice(b"TOC3.0");
    out.extend_from_slice(&sh_cnt.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // base_defines_count
    out.extend_from_slice(&bundled.to_le_bytes());
    out.extend_from_slice(&stype.to_le_bytes());
    out.extend_from_slice(&11u32.to_le_bytes());
    out.extend_from_slice(b"baseDefines");
    out.extend_from_slice(&7u32.to_le_bytes());
    out.extend_from_slice(b"shaders");
    for i in 0..sh_cnt {
        out.extend_from_slice(&(0xef46_db37_51d8_e999u64.wrapping_add(i as u64)).to_le_bytes());
    }
    for i in 0..sh_cnt {
        out.extend_from_slice(&(i % bundled.max(1)).to_le_bytes());
    }
    out
}

/// Build a fake DXBC bundle blob (`u32 len` + `DXBC` + `len - 4` bytes).
pub(crate) fn fake_bundle(size: usize, seed: u8) -> Vec<u8> {
    let payload_len = size.saturating_sub(4).max(8);
    let mut out = Vec::with_capacity(4 + payload_len);
    out.extend_from_slice(&(payload_len as u32).to_le_bytes());
    out.extend_from_slice(b"DXBC");
    for i in 4..payload_len {
        out.push(((i.wrapping_mul(37).wrapping_add(seed as usize * 13)) ^ (i >> 3)) as u8);
    }
    out
}
