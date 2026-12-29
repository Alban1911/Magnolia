//! `PROP`/`PTCH` files: objects, dependencies and patches in and out of the file's bytes, and stubs.

use super::tree::{read_value, write_value, Budget};
use super::*;
use crate::formats::{u16_at, u32_at};
use anyhow::{bail, Context, Result};

/// Version of the files this app writes.
const PROP_VERSION: u32 = 3;

#[derive(Debug, Clone)]
pub struct PropBin {
    /// PROP version (1, 2 or 3). Version 1 has no dependency list.
    pub version: u32,
    pub dependencies: Vec<Vec<u8>>,
    pub classes: Vec<u32>,
    pub objects: Vec<Vec<u8>>,
    /// `Some(field)` for PTCH override bins: the 8-byte header field that follows the `PTCH`
    /// magic, preserved verbatim. `None` for plain PROP bins.
    pub ptch_header: Option<[u8; 8]>,
    /// PTCH patch entries (PTCH bins of version >= 3 only), in file order.
    pub patches: Vec<BinPatch>,
    /// Bytes after the last object of a plain PROP, kept verbatim (no stock BIN has any). Editing
    /// tools store their own notes there; the object count ends what the game reads.
    pub trailing: Vec<u8>,
}

impl Default for PropBin {
    /// An empty plain PROP v3 bin (no dependencies, objects or patches).
    fn default() -> Self {
        Self {
            version: PROP_VERSION,
            dependencies: Vec::new(),
            classes: Vec::new(),
            objects: Vec::new(),
            ptch_header: None,
            patches: Vec::new(),
            trailing: Vec::new(),
        }
    }
}

/// One entry of a PTCH bin's patch section: "set property `path` of object `object_hash` to value".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinPatch {
    /// FNV-1a hash of the patched object's path (same space as object path hashes).
    pub object_hash: u32,
    /// Raw body: `u8 kind, u16 len + property path bytes, value` (the u32 length prefix is
    /// implied by `body.len()`). Kept verbatim so unchanged patches re-serialize byte-identically.
    pub body: Vec<u8>,
}

impl BinPatch {
    /// Decode the body into `(property path bytes, value)`.
    pub fn decode(&self) -> Result<(Vec<u8>, BinValue)> {
        let b = &self.body;
        if b.len() < 3 {
            bail!("truncated PTCH patch body ({} B)", b.len());
        }
        let kind = b[0];
        let plen = u16_at(b, 1) as usize;
        let voff = 3 + plen;
        if voff > b.len() {
            bail!("truncated PTCH patch path");
        }
        // The body length is known, so a HASH width ambiguity (4 vs 8 bytes) is resolved by
        // requiring the value to end exactly at the end of the body.
        let mut budget = Budget::for_len(b.len());
        for w in [4usize, 8] {
            if let Ok((v, end)) = read_value(b, voff, b.len(), kind, w, 0, &mut budget) {
                if end == b.len() {
                    return Ok((b[3..voff].to_vec(), v));
                }
            }
        }
        bail!("cannot decode PTCH patch value (kind {kind}) for object {:08x}", self.object_hash)
    }

    /// Re-encode the body from a property path and value.
    pub fn encode(object_hash: u32, path: &[u8], value: &BinValue) -> Result<Self> {
        if path.len() > 0xFFFF {
            bail!("PTCH patch path exceeds u16 length");
        }
        let mut body = Vec::with_capacity(3 + path.len() + 16);
        body.push(value.kind());
        body.extend_from_slice(&(path.len() as u16).to_le_bytes());
        body.extend_from_slice(path);
        write_value(&mut body, value)?;
        Ok(Self { object_hash, body })
    }
}

impl PropBin {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut r = Rd { d: data, p: 0 };
        let mut ptch_header = None;
        if data.starts_with(PTCH_MAGIC) {
            r.p = 4;
            ptch_header = Some(<[u8; 8]>::try_from(r.take(8, "PTCH header")?).unwrap());
        }
        if data.len() < r.p + 8 || &data[r.p..r.p + 4] != PROP_MAGIC {
            bail!("not a PROP file");
        }
        r.p += 4;
        let version = r.u32("version")?;
        if !(1..=3).contains(&version) {
            bail!("unsupported PROP version {version} (expected 1, 2 or 3)");
        }

        let mut dependencies = Vec::new();
        if version >= 2 {
            let dep_count = r.u32("dependency count")? as usize;
            if dep_count > (data.len() - r.p) / 2 {
                bail!("implausible PROP dependency count ({dep_count})");
            }
            dependencies.reserve(dep_count);
            for _ in 0..dep_count {
                let n = r.u16("dependency length")? as usize;
                dependencies.push(r.take(n, "dependency string")?.to_vec());
            }
        }

        let obj_count = r.u32("object count")? as usize;
        if obj_count > 200_000 || obj_count * 4 > data.len() - r.p {
            bail!("implausible or truncated PROP class table ({obj_count})");
        }

        let mut classes = Vec::with_capacity(obj_count);
        for _ in 0..obj_count {
            classes.push(r.u32("class table")?);
        }

        let mut objects = Vec::with_capacity(obj_count);
        for i in 0..obj_count {
            let sz = r.u32("object size")? as usize;
            if sz < 6 {
                bail!("PROP object {i} size {sz} out of bounds");
            }
            objects.push(
                r.take(sz, "object").with_context(|| format!("PROP object {i} size {sz} out of bounds"))?.to_vec(),
            );
        }

        let mut patches = Vec::new();
        if ptch_header.is_some() && version >= 3 {
            let n = r.u32("patch count")? as usize;
            if n > (data.len() - r.p) / 8 {
                bail!("implausible PTCH patch count ({n})");
            }
            patches.reserve(n);
            for i in 0..n {
                let object_hash = r.u32("patch object hash")?;
                let len = r.u32("patch length")? as usize;
                let body =
                    r.take(len, "patch body").with_context(|| format!("PTCH patch {i} length {len} out of bounds"))?;
                if len < 3 {
                    bail!("PTCH patch {i} body too short ({len} B)");
                }
                patches.push(BinPatch { object_hash, body: body.to_vec() });
            }
        }

        // The object count ends what the game reads: an editing tool's notes after it are kept.
        let trailing = data[r.p..].to_vec();
        if !trailing.is_empty() && ptch_header.is_some() {
            bail!("PTCH has {} trailing bytes after its last patch", trailing.len());
        }

        Ok(Self { version, dependencies, classes, objects, ptch_header, patches, trailing })
    }

    /// True for PTCH override bins.
    pub fn is_ptch(&self) -> bool {
        self.ptch_header.is_some()
    }

    /// Version actually written by [`to_bytes`](Self::to_bytes): the stored version, raised to
    /// 2 if dependencies were added to a v1 bin (v1 cannot store them) and to 3 if patches were
    /// added to an older PTCH bin (only v3 stores them). Parsed bins are never changed by this.
    fn written_version(&self) -> u32 {
        let mut v = self.version;
        if v < 2 && !self.dependencies.is_empty() {
            v = 2;
        }
        if v < 3 && self.ptch_header.is_some() && !self.patches.is_empty() {
            v = 3;
        }
        v
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let version = self.written_version();
        if let Some(h) = &self.ptch_header {
            out.extend_from_slice(PTCH_MAGIC);
            out.extend_from_slice(h);
        }
        out.extend_from_slice(PROP_MAGIC);
        out.extend_from_slice(&version.to_le_bytes());
        if version >= 2 {
            out.extend_from_slice(&(self.dependencies.len() as u32).to_le_bytes());
            for d in &self.dependencies {
                out.extend_from_slice(&(d.len() as u16).to_le_bytes());
                out.extend_from_slice(d);
            }
        }
        out.extend_from_slice(&(self.classes.len() as u32).to_le_bytes());
        for c in &self.classes {
            out.extend_from_slice(&c.to_le_bytes());
        }
        for obj in &self.objects {
            out.extend_from_slice(&(obj.len() as u32).to_le_bytes());
            out.extend_from_slice(obj);
        }
        if self.ptch_header.is_some() && version >= 3 {
            out.extend_from_slice(&(self.patches.len() as u32).to_le_bytes());
            for p in &self.patches {
                out.extend_from_slice(&p.object_hash.to_le_bytes());
                out.extend_from_slice(&(p.body.len() as u32).to_le_bytes());
                out.extend_from_slice(&p.body);
            }
        }
        out.extend_from_slice(&self.trailing);
        out
    }
}

/// Bounds-checked reader of [`PropBin::parse`].
struct Rd<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize, what: &str) -> Result<&'a [u8]> {
        if n > self.d.len() - self.p {
            bail!("truncated PROP {what} at offset {}", self.p);
        }
        let s = &self.d[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn u16(&mut self, what: &str) -> Result<u16> {
        Ok(u16_at(self.take(2, what)?, 0))
    }
    fn u32(&mut self, what: &str) -> Result<u32> {
        Ok(u32_at(self.take(4, what)?, 0))
    }
}

/// Path hashes (`u32`) of every object declared by a `PROP`/`PTCH` BIN, without decoding fields or
/// copying object blobs.
pub fn declared_object_hashes(data: &[u8]) -> Result<Vec<u32>> {
    let mut r = Rd { d: data, p: 0 };
    if data.starts_with(PTCH_MAGIC) {
        r.p = 4;
        r.take(8, "PTCH header")?;
    }
    if data.len() < r.p + 8 || &data[r.p..r.p + 4] != PROP_MAGIC {
        bail!("not a PROP file");
    }
    r.p += 4;
    let version = r.u32("version")?;
    if !(1..=3).contains(&version) {
        bail!("unsupported PROP version {version} (expected 1, 2 or 3)");
    }
    if version >= 2 {
        let dep_count = r.u32("dependency count")? as usize;
        if dep_count > (data.len() - r.p) / 2 {
            bail!("implausible PROP dependency count ({dep_count})");
        }
        for _ in 0..dep_count {
            let n = r.u16("dependency length")? as usize;
            r.take(n, "dependency string")?;
        }
    }
    let obj_count = r.u32("object count")? as usize;
    if obj_count > 200_000 || obj_count * 4 > data.len() - r.p {
        bail!("implausible or truncated PROP class table ({obj_count})");
    }
    r.take(obj_count * 4, "class table")?;
    let mut out = Vec::with_capacity(obj_count);
    for i in 0..obj_count {
        let sz = r.u32("object size")? as usize;
        if sz < 6 {
            bail!("PROP object {i} size {sz} out of bounds");
        }
        let blob = r.take(sz, "object").with_context(|| format!("PROP object {i} size {sz} out of bounds"))?;
        out.push(u32_at(blob, 0));
    }
    Ok(out)
}

/// The smallest `PROP` that loads another BIN: its path as the only dependency, and no object.
pub fn build_stub_bin(link: &str) -> Vec<u8> {
    PropBin { dependencies: vec![link.as_bytes().to_vec()], ..Default::default() }.to_bytes()
}

/// The smallest file of `len` bytes that loads another BIN, for a slot with no room for [`build_stub_bin`]:
/// one empty object (the game drops a BIN that has none, and its links with it), then zeros. The game reads
/// no further than the last object, and zeros take less room once compressed than padding objects do. The
/// object is always 1, the name that compresses best; nothing asks for it. `None` when `len` is too short.
pub fn build_small_stub_bin(link: &str, len: usize) -> Option<Vec<u8>> {
    let mut object = 1u32.to_le_bytes().to_vec();
    object.extend(0u16.to_le_bytes());
    let mut out = PropBin {
        version: PROP_VERSION,
        dependencies: vec![link.as_bytes().to_vec()],
        classes: vec![super::pad::DUMMY_CLASS_HASH],
        objects: vec![object],
        ..Default::default()
    }
    .to_bytes();
    if out.len() > len {
        return None;
    }
    out.resize(len, 0);
    Some(out)
}

/// The same for a slot that holds a `PTCH` override BIN: the game reads nothing else there ("Data
/// Override - Incorrect Format").
pub fn build_ptch_stub_bin(link: &str) -> Vec<u8> {
    let ptch_header = Some(1u64.to_le_bytes());
    PropBin { dependencies: vec![link.as_bytes().to_vec()], ptch_header, ..Default::default() }.to_bytes()
}

/// The stub for the slot that holds `target_bin`.
pub fn build_stub_bin_for(link: &str, target_bin: &[u8]) -> Vec<u8> {
    if target_bin.starts_with(PTCH_MAGIC) {
        build_ptch_stub_bin(link)
    } else {
        build_stub_bin(link)
    }
}
