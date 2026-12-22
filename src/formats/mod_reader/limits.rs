//! Reading what an archive holds without trusting the sizes it declares.

use anyhow::{bail, Context, Result};
use std::fmt::Display;
use std::io::Read;

/// Largest decoded archive member or WAD entry: a WAD entry's sizes are `u32`, so nothing larger
/// can ever be installed.
pub(super) const MAX_ENTRY_SIZE: u64 = u32::MAX as u64;
/// Largest total a mod may unpack to (every member, metadata included). Generous for real mods
/// (the largest League WAD is ~2.5 GB), and it stops zip/zstd/gzip bombs before memory runs out.
const MAX_TOTAL_SIZE: u64 = 4 << 30;
/// Most memory reserved on the word of an archive.
const MAX_RESERVED: u64 = 64 << 20;

/// Running total of the bytes a mod unpacks to (see [`MAX_TOTAL_SIZE`]).
#[derive(Debug, Default)]
pub(super) struct SizeBudget {
    used: u64,
}

impl SizeBudget {
    /// Account for `n` more decoded bytes of `what`.
    pub(super) fn take(&mut self, n: u64, what: &dyn Display) -> Result<()> {
        if n > MAX_ENTRY_SIZE {
            bail!("{what}: {n} B unpacked exceeds the {MAX_ENTRY_SIZE} B limit of one WAD entry");
        }
        self.used = self.used.saturating_add(n);
        if self.used > MAX_TOTAL_SIZE {
            bail!(
                "the mod unpacks to more than {} GiB (at {what}); refusing it (an archive bomb or not a mod)",
                MAX_TOTAL_SIZE >> 30
            );
        }
        Ok(())
    }
}

/// Read exactly `declared` decoded bytes from `r` (counted in `budget`); more or fewer is an error.
pub(super) fn read_declared(
    r: impl Read,
    declared: u64,
    budget: &mut SizeBudget,
    what: &dyn Display,
) -> Result<Vec<u8>> {
    budget.take(declared, what)?;
    read_exactly(r, declared, what)
}

/// [`read_declared`] for bytes already counted in the budget.
pub(super) fn read_exactly(r: impl Read, declared: u64, what: &dyn Display) -> Result<Vec<u8>> {
    let out = read_capped(r, declared).with_context(|| format!("cannot read {what}"))?;
    if out.len() as u64 != declared {
        bail!("{what}: unpacks to {} B instead of the declared {declared} B", size_found(out.len(), declared));
    }
    Ok(out)
}

/// The bytes of `r`, stopping one past `len`: enough to see that there are more.
pub(super) fn read_capped(r: impl Read, len: u64) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len.min(MAX_RESERVED) as usize);
    r.take(len.saturating_add(1)).read_to_end(&mut out)?;
    Ok(out)
}

/// The number of bytes read by [`read_capped`], with a `+` when there may be more.
pub(super) fn size_found(found: usize, declared: u64) -> String {
    format!("{found}{}", if found as u64 > declared { "+" } else { "" })
}

/// The zstd data `stored` decoded in one go, several times faster than by a streaming decoder. `None`
/// when it is not `len` bytes (or damaged), and for sizes too large to allocate on the word of an archive:
/// the streaming decoder then finds out what is wrong.
pub(super) fn zstd_at_once(stored: &[u8], len: u64) -> Option<Vec<u8>> {
    if len > MAX_RESERVED {
        return None;
    }
    let len = len as usize;
    crate::formats::wad::zstd_decompress(stored, len + 1).ok().filter(|v| v.len() == len)
}
