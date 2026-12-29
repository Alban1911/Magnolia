//! Short links, for stock slots with no room for a stub that holds a path of the usual length.
//!
//! [`synthesize_path`] can give every slot a path because it has 16 free characters. A path of
//! [`SHORT_LINK_LEN`] bytes has ten, and hashing it backwards leaves two to choose: only some slots have
//! one (about one in 50). Who needs a short link asks for a slot that has one.

use super::solve::{need_before, step8_input, P5};
use crate::packing::fit::memo::Memo;
use xxhash_rust::xxh64::xxh64;

/// Length of every [`short_link`]: the longest whose stub still goes into the smallest slots.
pub const SHORT_LINK_LEN: usize = 14;

const SUFFIX: &[u8; 4] = b".bin";

/// Characters of a short link, the ones of other paths first. All are printable ASCII that lowercasing
/// keeps; no separator, quote or space.
const SHORT_CHARSET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_-.!#$%&()+,;=@[]^{}~";
/// How many of them other paths use too.
const PLAIN: usize = 39;

/// Per byte: 0 not allowed, 1 any short link, 2 a plain one too.
const ALLOWED: [u8; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < SHORT_CHARSET.len() {
        t[SHORT_CHARSET[i] as usize] = if i < PLAIN { 2 } else { 1 };
        i += 1;
    }
    t
};

/// A `.bin` path of [`SHORT_LINK_LEN`] bytes whose hash is `slot_hash`, when there is one: with letters,
/// digits, `_`, `-` and `.` only if possible. Always the same one for a slot.
pub fn short_link(slot_hash: u64) -> Option<String> {
    static LINKS: Memo<u64, Option<String>> = Memo::new();
    LINKS
        .get_or(slot_hash, || find(slot_hash, &SHORT_CHARSET[..PLAIN], 2).or_else(|| find(slot_hash, SHORT_CHARSET, 1)))
}

/// Whether slot `slot_hash` has a [`short_link`].
pub fn has_short_link(slot_hash: u64) -> bool {
    short_link(slot_hash).is_some()
}

/// The link is `8 bytes | 2 bytes . b | i | n`, as xxh64 reads it: the last ones are undone, and for each
/// pair in the middle the first eight follow.
fn find(target: u64, charset: &[u8], class: u8) -> Option<String> {
    let h0 = P5.wrapping_add(SHORT_LINK_LEN as u64);
    for &a in charset {
        for &b in charset {
            let first = step8_input(h0, need_before(target, &[a, b, SUFFIX[0], SUFFIX[1], SUFFIX[2], SUFFIX[3]]));
            if first.to_le_bytes().iter().any(|&c| ALLOWED[c as usize] < class) {
                continue;
            }
            let mut out = first.to_le_bytes().to_vec();
            out.extend([a, b]);
            out.extend(SUFFIX);
            if xxh64(&out, 0) == target {
                return String::from_utf8(out).ok();
            }
        }
    }
    None
}
