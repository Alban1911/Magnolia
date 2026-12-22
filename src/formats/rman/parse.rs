//! The manifest file: a FlatBuffer in a zstd stream behind a small header.

use super::{ChunkRef, Manifest, ManifestFile};
use crate::formats::{u32_at, u64_at};
use anyhow::{bail, Context, Result};
use std::cell::Cell;
use std::collections::HashMap;
use std::io::Read;

/// Reader of the FlatBuffer; tables are named by their offset, fields by their index. What lies outside
/// the buffer reads as nothing, and sets `damaged`.
struct Fb<'a> {
    buf: &'a [u8],
    damaged: Cell<bool>,
}

impl<'a> Fb<'a> {
    fn bytes(&self, at: usize, n: usize) -> &'a [u8] {
        self.buf.get(at..at.saturating_add(n)).unwrap_or_else(|| {
            self.damaged.set(true);
            &[]
        })
    }

    fn u16_at(&self, at: usize) -> usize {
        self.bytes(at, 2).try_into().map_or(0, u16::from_le_bytes).into()
    }

    fn u32_at(&self, at: usize) -> u32 {
        self.bytes(at, 4).try_into().map_or(0, u32::from_le_bytes)
    }

    fn u64_at(&self, at: usize) -> u64 {
        self.bytes(at, 8).try_into().map_or(0, u64::from_le_bytes)
    }

    fn field_off(&self, table: usize, idx: usize) -> Option<usize> {
        let vtable = (table as isize - self.u32_at(table) as i32 as isize) as usize;
        let vlen = self.u16_at(vtable);
        let pos = 4 + idx * 2;
        if pos >= vlen {
            return None;
        }
        let rel = self.u16_at(vtable + pos);
        (rel != 0).then_some(table + rel)
    }

    fn u32(&self, table: usize, idx: usize) -> u32 {
        self.field_off(table, idx).map_or(0, |o| self.u32_at(o))
    }

    fn u64(&self, table: usize, idx: usize) -> u64 {
        self.field_off(table, idx).map_or(0, |o| self.u64_at(o))
    }

    /// The items of a string or vector (`size` bytes each) and their offset; none when the field is absent.
    fn items(&self, table: usize, idx: usize, size: usize) -> (usize, &'a [u8]) {
        self.field_off(table, idx).map_or((0, &[]), |o| {
            let v = o + self.u32_at(o) as usize;
            (v + 4, self.bytes(v + 4, self.u32_at(v) as usize * size))
        })
    }

    fn str(&self, table: usize, idx: usize) -> String {
        String::from_utf8_lossy(self.items(table, idx, 1).1).into_owned()
    }

    fn tables(&self, table: usize, idx: usize) -> Vec<usize> {
        let (at, items) = self.items(table, idx, 4);
        (0..items.len() / 4).map(|i| at + i * 4).map(|o| o + self.u32_at(o) as usize).collect()
    }

    fn u64s(&self, table: usize, idx: usize) -> Vec<u64> {
        self.items(table, idx, 8).1.chunks_exact(8).map(|b| u64_at(b, 0)).collect()
    }
}

/// Parse a manifest file (RMAN 2.x).
pub(super) fn parse(raw: &[u8]) -> Result<Manifest> {
    if raw.len() < 16 || &raw[..4] != b"RMAN" {
        bail!("not an RMAN manifest");
    }
    let offset = u32_at(raw, 8) as usize;
    let len = u32_at(raw, 12) as usize;
    if offset.saturating_add(len) > raw.len() {
        bail!("truncated RMAN body");
    }
    // A 2.1 body is several zstd frames, which the streaming decoder reads as one.
    let mut dec =
        zstd::stream::read::Decoder::new(&raw[offset..offset + len]).context("failed to init zstd decoder for RMAN")?;
    let mut body = Vec::new();
    dec.read_to_end(&mut body).context("failed to decompress RMAN manifest body")?;

    let fb = Fb { buf: &body, damaged: Cell::new(false) };
    let root = fb.u32_at(0) as usize;

    let mut chunks: HashMap<u64, ChunkRef> = HashMap::new();
    for bundle_table in fb.tables(root, 0) {
        let bundle = fb.u64(bundle_table, 0);
        let mut offset = 0u64;
        for chunk in fb.tables(bundle_table, 1) {
            let (csz, usz) = (fb.u32(chunk, 1), fb.u32(chunk, 2));
            chunks.insert(fb.u64(chunk, 0), ChunkRef { bundle, offset, csz, usz });
            offset += csz as u64;
        }
    }

    // Folders by id: name and parent.
    let dirs: HashMap<u64, (String, u64)> =
        fb.tables(root, 3).into_iter().map(|t| (fb.u64(t, 0), (fb.str(t, 2), fb.u64(t, 1)))).collect();
    let full_path = |mut dir: u64, name: String| -> String {
        let mut parts = vec![name.as_str()];
        // The depth limit stops a folder that is its own ancestor.
        for _ in 0..64 {
            let Some((name, parent)) = dirs.get(&dir).filter(|_| dir != 0) else {
                break;
            };
            if !name.is_empty() {
                parts.push(name);
            }
            dir = *parent;
        }
        parts.reverse();
        parts.join("/")
    };

    let files = fb.tables(root, 2).into_iter().map(|t| ManifestFile {
        path: full_path(fb.u64(t, 1), fb.str(t, 3)),
        size: fb.u32(t, 2) as u64,
        chunks: fb.u64s(t, 7),
    });
    let files = files.collect();
    if fb.damaged.get() {
        bail!("damaged RMAN body");
    }
    Ok(Manifest { files, chunks })
}
