//! How much a BIN may grow when its paths are rewritten after packing.

use crate::formats::propbin::texture_path_variants;
use crate::formats::u16_at;
use std::collections::HashSet;
use xxhash_rust::xxh64::xxh64;

/// Conservative growth of a BIN whose path strings will be rewritten later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BinGrowth {
    /// Path strings that may be rewritten.
    pub occurrences: u64,
    /// Upper bound on decoded size growth.
    pub raw: u64,
    /// Upper bound on zstd frame growth.
    pub zstd: u64,
}

/// Upper bound for the growth of `bin` when every path string whose hash is in `redirected` is
/// replaced by a path of at most `max_new_path_len` bytes (what `PropBin::rewrite_paths` does).
///
/// Every `u16`-length-prefixed printable-ASCII run in the file is considered (whatever the
/// PROP/PTCH version), and matched like the rewriter does: `xxh64` of the lowercase,
/// `/`-normalised string, also trying the `.dds`<->`.tex` twin. Scanning every offset can only
/// find more candidates than the rewriter sees, so the bound holds. `KIND_FILE` hashes are
/// rewritten in place (8 -> 8 bytes) and never grow the file.
///
/// - `raw`: sum over matches of `max_new_path_len - old_len` (when positive).
/// - `zstd`: sum over matches of `max_new_path_len + 12` plus 32: in the worst case each new
///   string is stored as literals (at most one byte each, since zstd falls back to raw literals
///   when Huffman does not help) and splits one match into two sequences (a few bytes each).
pub fn bin_growth_upper_bound(bin: &[u8], redirected: &HashSet<u64>, max_new_path_len: usize) -> BinGrowth {
    let mut g = BinGrowth::default();
    if redirected.is_empty() || bin.len() < 3 {
        return g;
    }
    let hit = |s: &str| texture_path_variants(s).iter().any(|v| redirected.contains(&xxh64(v.as_bytes(), 0)));
    for off in 0..bin.len() - 2 {
        let n = u16_at(bin, off) as usize;
        let Some(s) = bin.get(off + 2..off + 2 + n) else { continue };
        if n == 0 || !s.iter().all(|b| (32..127).contains(b)) {
            continue;
        }
        if std::str::from_utf8(s).is_ok_and(hit) {
            g.occurrences += 1;
            g.raw += (max_new_path_len as u64).saturating_sub(n as u64);
            g.zstd += max_new_path_len as u64 + 12;
        }
    }
    if g.occurrences > 0 {
        g.zstd += 32;
    }
    g
}
