//! The values inside an object, read and written, with limits that keep malformed input cheap.

use super::*;
use crate::formats::{u16_at, u32_at};
use anyhow::{anyhow, bail, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinStruct {
    pub class_hash: u32,
    pub fields: Vec<BinField>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinField {
    pub name: u32,
    pub value: BinValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinValue {
    Fixed(u8, Vec<u8>),
    Hash(Vec<u8>), // 4 or 8 bytes
    String(Vec<u8>),
    List(u8, u8, Vec<BinValue>),   // (kind=128|129, item_kind, items)
    Struct(u8, Option<BinStruct>), // (kind=130|131, opt struct)
    Option(u8, Option<Box<BinValue>>),
    Map(u8, u8, Vec<(BinValue, BinValue)>),
}

impl BinValue {
    pub fn kind(&self) -> u8 {
        match self {
            BinValue::Fixed(k, _) => *k,
            BinValue::Hash(_) => KIND_HASH,
            BinValue::String(_) => KIND_STRING,
            BinValue::List(k, _, _) => *k,
            BinValue::Struct(k, _) => *k,
            BinValue::Option(_, _) => KIND_OPTION,
            BinValue::Map(_, _, _) => KIND_MAP,
        }
    }

    /// The object a link names, by path hash.
    pub fn link_target(&self) -> Option<u32> {
        match self {
            BinValue::Fixed(KIND_LINK, b) => Some(u32::from_le_bytes(b[..].try_into().ok()?)),
            _ => None,
        }
    }

    /// The object this value may name, by path hash: a link or a 4-byte hash.
    pub fn object_ref(&self) -> Option<u32> {
        match self {
            BinValue::Hash(b) => Some(u32::from_le_bytes(b[..].try_into().ok()?)),
            _ => self.link_target(),
        }
    }

    /// Call `f` for this value and every value inside it (a map's keys included), outermost first.
    pub fn visit<F: FnMut(&BinValue)>(&self, f: &mut F) {
        f(self);
        match self {
            BinValue::List(_, _, items) => items.iter().for_each(|v| v.visit(f)),
            BinValue::Option(_, Some(v)) => v.visit(f),
            BinValue::Map(_, _, pairs) => pairs.iter().for_each(|(k, v)| {
                k.visit(f);
                v.visit(f);
            }),
            BinValue::Struct(_, Some(s)) => s.fields.iter().for_each(|x| x.value.visit(f)),
            _ => {}
        }
    }

    /// [`BinValue::visit`], to change the values.
    pub fn visit_mut<F: FnMut(&mut BinValue)>(&mut self, f: &mut F) {
        f(self);
        match self {
            BinValue::List(_, _, items) => items.iter_mut().for_each(|v| v.visit_mut(f)),
            BinValue::Option(_, Some(v)) => v.visit_mut(f),
            BinValue::Map(_, _, pairs) => pairs.iter_mut().for_each(|(k, v)| {
                k.visit_mut(f);
                v.visit_mut(f);
            }),
            BinValue::Struct(_, Some(s)) => s.fields.iter_mut().for_each(|x| x.value.visit_mut(f)),
            _ => {}
        }
    }
}

#[derive(Debug, Clone)]
pub struct BinObject {
    pub path_hash: u32,
    pub class_hash: u32,
    pub fields: Vec<BinField>,
}

impl BinObject {
    /// [`BinValue::visit`] for every field.
    pub fn visit<F: FnMut(&BinValue)>(&self, f: &mut F) {
        self.fields.iter().for_each(|x| x.value.visit(f));
    }
}

/// The path hash of an encoded object, which its bytes start with.
pub fn object_hash(blob: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(blob.get(..4)?.try_into().ok()?))
}

/// Deepest value nesting the decoder accepts (structs, lists, maps and options inside each other).
/// Stock BINs nest far less; the limit keeps malformed input from exhausting the stack.
pub(super) const MAX_NESTING: usize = 128;
const TOO_DEEP: &str = "PROP values nested deeper than the nesting limit (128 levels)";

/// Shared work budget of one object or patch decode. Hash-width ambiguity (4 or 8 bytes) is
/// resolved by backtracking, which nested values could make exponential: every value read costs
/// one step, and the whole decode gets a budget linear in the input size.
pub(super) struct Budget {
    steps: usize,
    /// Set when a limit is hit: final, no other hash width is tried.
    fatal: Option<&'static str>,
}

impl Budget {
    pub(super) fn for_len(len: usize) -> Self {
        Budget { steps: 4096usize.saturating_add(len.saturating_mul(32)), fatal: None }
    }

    fn spend(&mut self) -> Result<()> {
        if self.steps == 0 {
            return Err(self.fail("PROP decode work limit exceeded (malformed or adversarial nesting)"));
        }
        self.steps -= 1;
        Ok(())
    }

    fn fail(&mut self, why: &'static str) -> anyhow::Error {
        self.fatal = Some(why);
        anyhow!(why)
    }

    /// The limit that was hit, if any.
    fn check(&self) -> Result<()> {
        match self.fatal {
            Some(why) => bail!(why),
            None => Ok(()),
        }
    }
}

/// Encoded size of a value that has no length of its own.
fn fixed_size(kind: u8) -> Option<usize> {
    match kind {
        0 => Some(0),
        1 | 2 | 3 | KIND_FLAG => Some(1),
        4 | 5 => Some(2),
        6 | 7 | 10 | 15 | KIND_LINK => Some(4),
        8 | 9 | 11 | KIND_FILE => Some(8),
        12 => Some(12),
        13 => Some(16),
        14 => Some(64),
        _ => None,
    }
}

/// Smallest encoded size of one value of `kind` (0 only for `KIND_NONE`).
fn min_value_size(kind: u8) -> usize {
    match kind {
        KIND_HASH => 4,
        KIND_STRING | KIND_OPTION => 2,
        KIND_LIST | KIND_LIST2 => 9,
        KIND_POINTER | KIND_EMBED => 4,
        KIND_MAP => 10,
        k => fixed_size(k).unwrap_or(1),
    }
}

/// True if a list/map that declares `count` items of at least `min_item` bytes each can hold them
/// in `bytes` bytes. Items of zero width (`KIND_NONE`) carry no data, so a list of them may only be
/// empty: a huge count with no bytes behind it is malformed, not a list.
fn count_fits(count: usize, min_item: usize, bytes: usize) -> bool {
    count.checked_mul(min_item.max(1)).is_some_and(|n| n <= bytes)
}

pub fn decode_object(class_hash: u32, blob: &[u8]) -> Result<BinObject> {
    if blob.len() < 6 {
        bail!("truncated BinObject");
    }
    let path_hash = u32_at(blob, 0);
    let count = u16_at(blob, 4) as usize;
    let mut budget = Budget::for_len(blob.len());
    let fields = read_fields(blob, 6, blob.len(), count, 0, &mut budget)?;
    Ok(BinObject { path_hash, class_hash, fields })
}

/// Whether the field at `start` is a hash, or an option that holds one.
fn holds_hash(buf: &[u8], start: usize) -> bool {
    if start + 5 > buf.len() {
        return false;
    }
    let kind = buf[start + 4];
    kind == KIND_HASH
        || (kind == KIND_OPTION && start + 7 <= buf.len() && buf[start + 5] == KIND_HASH && buf[start + 6] == 1)
}

/// Decode `count` fields filling `buf[pos..end]` exactly. A field whose value may be a 4- or an
/// 8-byte hash is tried both ways; a choice that does not let the remaining fields end exactly at
/// `end` is undone (iterative backtracking: the field count never deepens the call stack).
fn read_fields(
    buf: &[u8],
    pos: usize,
    end: usize,
    count: usize,
    depth: usize,
    budget: &mut Budget,
) -> Result<Vec<BinField>> {
    // Every field takes at least 5 bytes (name + kind).
    if !count_fits(count, 5, end.saturating_sub(pos)) {
        bail!("PROP struct declares {count} fields in {} B", end.saturating_sub(pos));
    }
    let mut fields: Vec<BinField> = Vec::with_capacity(count);
    // For every decoded field: where it started and the next hash width to try there.
    let mut choices: Vec<(usize, usize)> = Vec::with_capacity(count);
    let (mut cur, mut next_width) = (pos, 0usize);
    loop {
        let mut advanced = false;
        if fields.len() < count && cur + 5 <= end {
            let name = u32_at(buf, cur);
            let kind = buf[cur + 4];
            let widths: &[usize] = if holds_hash(buf, cur) { &[4, 8] } else { &[4] };
            for (wi, &w) in widths.iter().enumerate().skip(next_width) {
                if let Ok((value, after)) = read_value(buf, cur + 5, end, kind, w, depth, budget) {
                    fields.push(BinField { name, value });
                    choices.push((cur, wi + 1));
                    cur = after;
                    next_width = 0;
                    advanced = true;
                    break;
                }
                // A limit failure is final, not a reason to try another width.
                budget.check()?;
            }
        } else if fields.len() == count && cur == end {
            return Ok(fields);
        }
        if !advanced {
            budget.spend()?;
            match choices.pop() {
                Some((start, nw)) => {
                    fields.pop();
                    cur = start;
                    next_width = nw;
                }
                None => bail!("failed to decode {count} PROP fields in [{pos}..{end})"),
            }
        }
    }
}

/// The value of `kind` at `off`, and where it ends. `hash_width`: bytes of a hash, which only the size
/// of what holds it can tell.
pub(super) fn read_value(
    buf: &[u8],
    off: usize,
    limit: usize,
    kind: u8,
    hash_width: usize,
    depth: usize,
    budget: &mut Budget,
) -> Result<(BinValue, usize)> {
    budget.spend()?;
    if let Some(sz) = fixed_size(kind) {
        let end = off + sz;
        if end > limit {
            bail!("truncated fixed kind {kind}");
        }
        return Ok((BinValue::Fixed(kind, buf[off..end].to_vec()), end));
    }
    if depth >= MAX_NESTING
        && matches!(kind, KIND_LIST | KIND_LIST2 | KIND_POINTER | KIND_EMBED | KIND_OPTION | KIND_MAP)
    {
        return Err(budget.fail(TOO_DEEP));
    }
    match kind {
        KIND_HASH => {
            let end = off + hash_width;
            if end > limit {
                bail!("truncated hash");
            }
            Ok((BinValue::Hash(buf[off..end].to_vec()), end))
        }
        KIND_STRING => {
            if off + 2 > limit {
                bail!("truncated string len");
            }
            let n = u16_at(buf, off) as usize;
            let end = off + 2 + n;
            if end > limit {
                bail!("truncated string body");
            }
            Ok((BinValue::String(buf[off + 2..end].to_vec()), end))
        }
        KIND_LIST | KIND_LIST2 => read_list(buf, off, limit, kind, depth, budget),
        KIND_POINTER | KIND_EMBED => read_struct(buf, off, limit, kind, depth, budget),
        KIND_OPTION => {
            if off + 2 > limit {
                bail!("truncated option");
            }
            let item_kind = buf[off];
            let present = buf[off + 1];
            if present == 0 {
                Ok((BinValue::Option(item_kind, None), off + 2))
            } else if present == 1 {
                let (v, end) = read_value(buf, off + 2, limit, item_kind, hash_width, depth + 1, budget)?;
                Ok((BinValue::Option(item_kind, Some(Box::new(v))), end))
            } else {
                bail!("invalid option count {present}");
            }
        }
        KIND_MAP => read_map(buf, off, limit, depth, budget),
        _ => bail!("unknown PROP value kind {kind}"),
    }
}

fn read_list(
    buf: &[u8],
    off: usize,
    limit: usize,
    kind: u8,
    depth: usize,
    budget: &mut Budget,
) -> Result<(BinValue, usize)> {
    if off + 9 > limit {
        bail!("truncated list");
    }
    let item_kind = buf[off];
    let size = u32_at(buf, off + 1) as usize;
    let count = u32_at(buf, off + 5) as usize;
    let end = off + 5 + size;
    if end > limit || size < 4 {
        bail!("list out of bounds");
    }
    if !count_fits(count, min_value_size(item_kind), size - 4) {
        bail!("list declares {count} items of kind {item_kind} in {} B", size - 4);
    }
    let width = if item_kind == KIND_HASH && count > 0 {
        let w = (size - 4) / count;
        if (w != 4 && w != 8) || w * count != size - 4 {
            bail!("invalid hash list width");
        }
        w
    } else {
        4
    };
    let mut pos = off + 9;
    let mut items = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let (v, next) = read_value(buf, pos, end, item_kind, width, depth + 1, budget)?;
        items.push(v);
        pos = next;
    }
    if pos != end {
        bail!("list ended off its declared size");
    }
    Ok((BinValue::List(kind, item_kind, items), end))
}

fn read_struct(
    buf: &[u8],
    off: usize,
    limit: usize,
    kind: u8,
    depth: usize,
    budget: &mut Budget,
) -> Result<(BinValue, usize)> {
    if off + 4 > limit {
        bail!("truncated struct class_hash");
    }
    let class_hash = u32_at(buf, off);
    if class_hash == 0 {
        return Ok((BinValue::Struct(kind, None), off + 4));
    }
    if off + 10 > limit {
        bail!("truncated struct header");
    }
    let size = u32_at(buf, off + 4) as usize;
    let count = u16_at(buf, off + 8) as usize;
    let end = off + 8 + size;
    if end > limit || size < 2 {
        bail!("struct out of bounds");
    }
    let fields = read_fields(buf, off + 10, end, count, depth + 1, budget)?;
    Ok((BinValue::Struct(kind, Some(BinStruct { class_hash, fields })), end))
}

/// A map says neither how wide its key hashes are nor its value hashes: the first widths that fill its
/// size exactly are right.
fn read_map(buf: &[u8], off: usize, limit: usize, depth: usize, budget: &mut Budget) -> Result<(BinValue, usize)> {
    if off + 10 > limit {
        bail!("truncated map");
    }
    let key_kind = buf[off];
    let val_kind = buf[off + 1];
    let size = u32_at(buf, off + 2) as usize;
    let count = u32_at(buf, off + 6) as usize;
    let end = off + 6 + size;
    if end > limit || size < 4 {
        bail!("map out of bounds");
    }
    if !count_fits(count, min_value_size(key_kind) + min_value_size(val_kind), size - 4) {
        bail!("map declares {count} entries in {} B", size - 4);
    }
    let kw_list: &[usize] = if key_kind == KIND_HASH { &[4, 8] } else { &[4] };
    let vw_list: &[usize] = if val_kind == KIND_HASH { &[4, 8] } else { &[4] };
    for &kw in kw_list {
        for &vw in vw_list {
            let mut pos = off + 10;
            let mut pairs = Vec::with_capacity(count.min(4096));
            while pairs.len() < count {
                let Ok((k, p1)) = read_value(buf, pos, end, key_kind, kw, depth + 1, budget) else { break };
                let Ok((v, p2)) = read_value(buf, p1, end, val_kind, vw, depth + 1, budget) else { break };
                pairs.push((k, v));
                pos = p2;
            }
            if pairs.len() == count && pos == end {
                return Ok((BinValue::Map(key_kind, val_kind, pairs), end));
            }
            budget.check()?;
        }
    }
    bail!("map did not match any hash width combination")
}

pub fn encode_object(obj: &BinObject) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(&obj.path_hash.to_le_bytes());
    out.extend_from_slice(&(obj.fields.len() as u16).to_le_bytes());
    for f in &obj.fields {
        write_field(&mut out, f)?;
    }
    Ok(out)
}

fn write_field(out: &mut Vec<u8>, f: &BinField) -> Result<()> {
    out.extend_from_slice(&f.name.to_le_bytes());
    out.push(f.value.kind());
    write_value(out, &f.value)
}

pub(super) fn write_value(out: &mut Vec<u8>, v: &BinValue) -> Result<()> {
    match v {
        BinValue::Fixed(_, bytes) | BinValue::Hash(bytes) => {
            out.extend_from_slice(bytes);
        }
        BinValue::String(bytes) => {
            if bytes.len() > 0xFFFF {
                bail!("PROP string exceeds u16 length");
            }
            out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(bytes);
        }
        BinValue::List(_, item_kind, items) => {
            let start = out.len();
            out.push(*item_kind);
            out.extend_from_slice(&0u32.to_le_bytes()); // size placeholder
            out.extend_from_slice(&(items.len() as u32).to_le_bytes());
            for it in items {
                write_value(out, it)?;
            }
            let sz = (out.len() - start - 5) as u32;
            out[start + 1..start + 5].copy_from_slice(&sz.to_le_bytes());
        }
        BinValue::Struct(_, None) => {
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        BinValue::Struct(_, Some(st)) => {
            let start = out.len();
            out.extend_from_slice(&st.class_hash.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // size placeholder
            out.extend_from_slice(&(st.fields.len() as u16).to_le_bytes());
            for f in &st.fields {
                write_field(out, f)?;
            }
            let sz = (out.len() - start - 8) as u32;
            out[start + 4..start + 8].copy_from_slice(&sz.to_le_bytes());
        }
        BinValue::Option(item_kind, opt) => {
            out.push(*item_kind);
            match opt {
                None => out.push(0),
                Some(inner) => {
                    out.push(1);
                    write_value(out, inner)?;
                }
            }
        }
        BinValue::Map(k_kind, v_kind, pairs) => {
            let start = out.len();
            out.push(*k_kind);
            out.push(*v_kind);
            out.extend_from_slice(&0u32.to_le_bytes()); // size placeholder
            out.extend_from_slice(&(pairs.len() as u32).to_le_bytes());
            for (k, val) in pairs {
                write_value(out, k)?;
                write_value(out, val)?;
            }
            let sz = (out.len() - start - 6) as u32;
            out[start + 2..start + 6].copy_from_slice(&sz.to_le_bytes());
        }
    }
    Ok(())
}
