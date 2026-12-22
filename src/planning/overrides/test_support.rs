//! Crate-wide test fixtures: fake installs, BINs with references and deterministic noise.

use crate::formats::propbin::{PropBin, KIND_FILE, KIND_STRING};
use crate::formats::wad;
use std::path::{Path, PathBuf};

/// `(inner path, stored type, bytes)` of a file of a fake WAD.
pub(crate) type FakeFile<'a> = (&'a str, u8, Vec<u8>);

/// A fake WAD: its Game-relative path and its files.
pub(crate) type FakeWad<'a> = (&'a str, Vec<FakeFile<'a>>);

/// A fake install of `wads`.
/// Type 3 entries are zstd-compressed at level 1 (so our level-3+ recompression usually fits
/// the same `csz`); type 4 entries are stored as one zstd frame.
pub(crate) fn fake_install(root: &Path, wads: &[FakeWad]) {
    let _ = std::fs::remove_dir_all(root);
    for (rel, entries) in wads {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut out = vec![0u8; wad::V3_HEADER_LEN];
        out[0..4].copy_from_slice(&[b'R', b'W', 3, 4]);
        out[268..272].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        let mut data_off = wad::V3_HEADER_LEN + entries.len() * 32;
        let mut toc = Vec::new();
        let mut blob = Vec::new();
        for (path, typ, bytes) in entries {
            let stored = match typ {
                0 => bytes.clone(),
                // A zstd frame followed by a 4 KiB skippable frame: real slots carry
                // Riot's compression, these leave the aligner room so tests exercise the
                // planning rules rather than compression ratios.
                3 => {
                    let mut s = zstd::bulk::compress(bytes, 1).unwrap();
                    s.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
                    s.extend_from_slice(&4096u32.to_le_bytes());
                    s.resize(s.len() + 4096, 0);
                    s
                }
                _ => zstd::bulk::compress(bytes, 1).unwrap(),
            };
            toc.extend_from_slice(&wad::path_hash(path).to_le_bytes());
            toc.extend_from_slice(&(data_off as u32).to_le_bytes());
            toc.extend_from_slice(&(stored.len() as u32).to_le_bytes());
            toc.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            let sub = if *typ == 4 { 1u8 } else { 0 };
            toc.push(typ | (sub << 4));
            toc.push(0);
            toc.extend_from_slice(&0u16.to_le_bytes());
            toc.extend_from_slice(&xxhash_rust::xxh3::xxh3_64(&stored).to_le_bytes());
            blob.extend_from_slice(&stored);
            data_off += stored.len();
        }
        out.extend_from_slice(&toc);
        out.extend_from_slice(&blob);
        std::fs::write(p, out).unwrap();
    }
}

/// Point the TOC entry of `alias` in the fake WAD `rel` at the stored chunk of `of`: one chunk
/// shared by two paths, as Riot stores identical files.
pub(crate) fn share_chunk(root: &Path, rel: &str, of: &str, alias: &str) {
    let p = root.join(rel);
    let mut b = std::fs::read(&p).unwrap();
    let n = u32::from_le_bytes(b[268..272].try_into().unwrap()) as usize;
    let at = |b: &[u8], h: u64| {
        (0..n)
            .map(|i| wad::V3_HEADER_LEN + i * 32)
            .find(|&o| u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) == h)
            .unwrap()
    };
    let (src, dst) = (at(&b, wad::path_hash(of)), at(&b, wad::path_hash(alias)));
    let e: Vec<u8> = b[src + 8..src + 32].to_vec();
    b[dst + 8..dst + 32].copy_from_slice(&e);
    std::fs::write(&p, b).unwrap();
}

pub(crate) fn tmp_root(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("magnolia_ovr_{name}_{}", std::process::id()))
}

/// PROP with one object per path: `(STRING path)` when `as_string`, else `(FILE hash)`.
pub(crate) fn bin_with_refs(paths: &[&str], as_string: bool) -> Vec<u8> {
    let mut pb = PropBin::default();
    for (i, p) in paths.iter().enumerate() {
        let mut blob = Vec::new();
        blob.extend_from_slice(&(0x1000 + i as u32).to_le_bytes());
        blob.extend_from_slice(&1u16.to_le_bytes());
        blob.extend_from_slice(&0xAAAAu32.to_le_bytes());
        if as_string {
            blob.push(KIND_STRING);
            blob.extend_from_slice(&(p.len() as u16).to_le_bytes());
            blob.extend_from_slice(p.as_bytes());
        } else {
            blob.push(KIND_FILE);
            blob.extend_from_slice(&wad::path_hash(p).to_le_bytes());
        }
        pb.classes.push(0x5555);
        pb.objects.push(blob);
    }
    // Some bulk so the BIN slot can hold a stub with room to spare.
    pb.append_dummy(600, 7).unwrap();
    pb.to_bytes()
}

/// Pseudo-random (incompressible) bytes with a given 4-byte magic.
pub(crate) fn noise(magic: &[u8], len: usize, seed: u32) -> Vec<u8> {
    let mut v = magic.to_vec();
    let mut x = seed | 1;
    while v.len() < len {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        v.push(x as u8);
    }
    v.truncate(len);
    v
}
