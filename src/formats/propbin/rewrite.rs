//! The assets a BIN names: finding them, and pointing them at other files.

use super::*;
use crate::formats::u64_at;
use anyhow::Result;
use std::collections::HashMap;
use xxhash_rust::xxh64::xxh64;

/// The spellings of an asset path the game takes for the same file: the path itself first (lowercase,
/// `/` separators), then the one with the other extension of a texture (`.dds`, `.tex`). Most stock
/// textures are `.tex` while many BINs, stock and modded, still name the `.dds`, and mods ship either.
pub fn texture_path_variants(path: &str) -> Vec<String> {
    let norm = path.replace('\\', "/").to_ascii_lowercase();
    let alt = if let Some(stem) = norm.strip_suffix(".dds") {
        Some(format!("{stem}.tex"))
    } else {
        norm.strip_suffix(".tex").map(|stem| format!("{stem}.dds"))
    };
    let mut out = vec![norm];
    out.extend(alt);
    out
}

/// Every string of `data` that may be a path, at any offset: a `u16` length of 6 to 260, then that
/// many printable ASCII bytes with a `/` among them.
pub fn path_strings(data: &[u8]) -> impl Iterator<Item = &str> {
    let printable = |b: &u8| (32..127).contains(b);
    data.windows(8).enumerate().filter_map(move |(off, w)| {
        let len = u16::from_le_bytes([w[0], w[1]]) as usize;
        // The first characters rule out nearly everything that is no string.
        if !(6..=260).contains(&len) || !w[2..].iter().all(printable) {
            return None;
        }
        let s = data.get(off + 2..off + 2 + len)?;
        if s.iter().all(printable) && s.contains(&b'/') {
            std::str::from_utf8(s).ok()
        } else {
            None
        }
    })
}

/// Hashes of the files named by hash (`KIND_FILE`) anywhere in a BIN, patches included.
pub fn extract_all_file_hashes(bin_data: &[u8]) -> Vec<u64> {
    fn collect(v: &BinValue, out: &mut Vec<u64>) {
        match v {
            BinValue::Fixed(KIND_FILE, b) if b.len() == 8 => out.push(u64_at(b, 0)),
            BinValue::List(_, _, items) => items.iter().for_each(|v| collect(v, out)),
            BinValue::Option(_, Some(inner)) => collect(inner, out),
            BinValue::Map(_, _, pairs) => pairs.iter().for_each(|(k, v)| {
                collect(k, out);
                collect(v, out);
            }),
            BinValue::Struct(_, Some(st)) => st.fields.iter().for_each(|f| collect(&f.value, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    let Ok(pb) = PropBin::parse(bin_data) else {
        return out;
    };
    for (&class, blob) in pb.classes.iter().zip(&pb.objects) {
        if let Ok(obj) = decode_object(class, blob) {
            obj.fields.iter().for_each(|f| collect(&f.value, &mut out));
        }
    }
    for p in &pb.patches {
        if let Ok((_, v)) = p.decode() {
            collect(&v, &mut out);
        }
    }
    out
}

/// The path to use for a twin spelling, by its hash.
pub type TwinPath<'r, 'f> = dyn Fn(u64) -> Option<&'r String> + 'f;

/// What [`PropBin::rewrite_paths_keep_ext`] replaces.
struct Redirects<'r, 'f> {
    map: &'r HashMap<u64, String>,
    twins: &'f TwinPath<'r, 'f>,
    /// One bit per value of the low 16 bits of a key: a cheap first check that lets every 8-byte window
    /// of an object be tested as a file hash.
    low_bits: Vec<u64>,
}

impl<'r, 'f> Redirects<'r, 'f> {
    fn new(map: &'r HashMap<u64, String>, twins: &'f TwinPath<'r, 'f>) -> Self {
        let mut low_bits = vec![0u64; 1024];
        for k in map.keys() {
            let low = (*k & 0xFFFF) as usize;
            low_bits[low >> 6] |= 1 << (low & 63);
        }
        Self { map, twins, low_bits }
    }

    /// The path that replaces the path `s`.
    fn of_path(&self, s: &str) -> Option<&'r String> {
        let spellings = texture_path_variants(s);
        let exact = xxh64(spellings[0].as_bytes(), 0);
        if let Some(r) = self.map.get(&exact) {
            return Some(r);
        }
        let twin = spellings[1..].iter().find_map(|v| self.map.get(&xxh64(v.as_bytes(), 0)))?;
        Some((self.twins)(exact).unwrap_or(twin))
    }

    /// The path that replaces the file `hash`.
    fn of_hash(&self, hash: u64) -> Option<&'r String> {
        let low = (hash & 0xFFFF) as usize;
        if self.low_bits[low >> 6] & (1 << (low & 63)) == 0 {
            return None;
        }
        self.map.get(&hash)
    }

    /// Whether anything in `body` looks like a path or a file hash that is replaced: only then is it worth
    /// decoding.
    fn may_hit(&self, body: &[u8]) -> bool {
        path_strings(body).any(|s| self.of_path(s).is_some())
            || body.windows(8).any(|w| self.of_hash(u64_at(w, 0)).is_some())
    }

    /// Replace what `v` names; returns the number of replacements.
    fn apply(&self, v: &mut BinValue) -> usize {
        match v {
            BinValue::String(bytes) => {
                let Some(new) = std::str::from_utf8(bytes).ok().and_then(|s| self.of_path(s)) else { return 0 };
                *bytes = new.as_bytes().to_vec();
                1
            }
            BinValue::Fixed(KIND_FILE, bytes) if bytes.len() == 8 => {
                let Some(new) = self.of_hash(u64_at(bytes, 0)) else { return 0 };
                bytes.copy_from_slice(&xxh64(new.to_ascii_lowercase().as_bytes(), 0).to_le_bytes());
                1
            }
            BinValue::List(_, _, items) => items.iter_mut().map(|x| self.apply(x)).sum(),
            BinValue::Option(_, Some(inner)) => self.apply(inner),
            BinValue::Map(_, _, pairs) => pairs.iter_mut().map(|(k, v)| self.apply(k) + self.apply(v)).sum(),
            BinValue::Struct(_, Some(st)) => st.fields.iter_mut().map(|f| self.apply(&mut f.value)).sum(),
            _ => 0,
        }
    }
}

impl PropBin {
    /// Replace the assets the BIN names: path strings, file hashes and dependencies. `redirects` gives the
    /// new path by the `xxh64` of the old one in lowercase. Returns the number of replacements.
    pub fn rewrite_paths(&mut self, redirects: &HashMap<u64, String>) -> Result<usize> {
        self.rewrite_paths_keep_ext(redirects, &|_| None)
    }

    /// [`PropBin::rewrite_paths`] where a string that matches a redirect only through its
    /// `.dds`/`.tex` twin (see [`texture_path_variants`]) is replaced by `twins(xxh64(string))` when
    /// present: the same target spelled with the string's own extension. Which references are
    /// rewritten does not change; `KIND_FILE` hashes only use `redirects`.
    pub fn rewrite_paths_keep_ext<'r>(
        &mut self,
        redirects: &'r HashMap<u64, String>,
        twins: &TwinPath<'r, '_>,
    ) -> Result<usize> {
        if redirects.is_empty() {
            return Ok(0);
        }
        let redirects = Redirects::new(redirects, twins);
        let mut total = 0usize;
        for dep in &mut self.dependencies {
            if let Some(new) = std::str::from_utf8(dep).ok().and_then(|s| redirects.of_path(s)) {
                *dep = new.as_bytes().to_vec();
                total += 1;
            }
        }
        for (&class, blob) in self.classes.iter().zip(&mut self.objects) {
            // After the path hash and the property count.
            if !redirects.may_hit(&blob[6..]) {
                continue;
            }
            let mut obj = decode_object(class, blob)?;
            let changed: usize = obj.fields.iter_mut().map(|f| redirects.apply(&mut f.value)).sum();
            if changed > 0 {
                *blob = encode_object(&obj)?;
                total += changed;
            }
        }
        // The path of a patch names a property, never an asset.
        for p in &mut self.patches {
            if !redirects.may_hit(&p.body) {
                continue;
            }
            let (path, mut value) = p.decode()?;
            let changed = redirects.apply(&mut value);
            if changed > 0 {
                *p = BinPatch::encode(p.object_hash, &path, &value)?;
                total += changed;
            }
        }
        Ok(total)
    }
}
