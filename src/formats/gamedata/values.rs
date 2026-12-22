//! YAML literals as `BinValue`s, and the value at a property path.

use super::*;

pub(super) fn yaml_key_str(v: &YVal) -> String {
    match v {
        YVal::String(s) => s.clone(),
        YVal::Number(n) => n.to_string(),
        YVal::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

/// Key and value of a mapping that has only one.
fn only_pair(v: &YVal) -> Option<(&str, &YVal)> {
    let m = v.as_mapping()?;
    let (k, val) = m.iter().next()?;
    (m.len() == 1).then_some((k.as_str()?, val))
}

/// Type and literal of a pinned value (`{u32: 5}`).
pub(super) fn is_pin(v: &YVal) -> Option<(&str, &YVal)> {
    only_pair(v).filter(|(k, _)| kind_from_name(k).is_some())
}

/// Text of a reference (`{ref: "Object:property"}`).
pub(super) fn ref_of(v: &YVal) -> Option<&str> {
    only_pair(v).filter(|(k, _)| *k == "ref")?.1.as_str()
}

pub(super) fn int_value(n: i128, kind: u8) -> Result<BinValue> {
    let bytes = match kind {
        KIND_I8 => i8::try_from(n)?.to_le_bytes().to_vec(),
        KIND_U8 => u8::try_from(n)?.to_le_bytes().to_vec(),
        KIND_I16 => i16::try_from(n)?.to_le_bytes().to_vec(),
        KIND_U16 => u16::try_from(n)?.to_le_bytes().to_vec(),
        KIND_I32 => i32::try_from(n)?.to_le_bytes().to_vec(),
        KIND_U32 => u32::try_from(n)?.to_le_bytes().to_vec(),
        KIND_I64 => i64::try_from(n)?.to_le_bytes().to_vec(),
        KIND_U64 => u64::try_from(n)?.to_le_bytes().to_vec(),
        _ => bail!("not an int kind {kind}"),
    };
    Ok(BinValue::Fixed(kind, bytes))
}

pub(super) fn is_int_kind(kind: u8) -> bool {
    matches!(kind, KIND_I8 | KIND_U8 | KIND_I16 | KIND_U16 | KIND_I32 | KIND_U32 | KIND_I64 | KIND_U64)
}

/// A 4-byte hash written as text: a name, the hash in hexadecimal, or nothing for 0.
fn text_hash32(text: &str) -> u32 {
    if text.is_empty() {
        0
    } else {
        entry_hash(text)
    }
}

/// Same for an 8-byte hash; `hash` is what the property's type hashes a name with.
fn text_hash64(text: &str, hash: impl Fn(&[u8]) -> u64) -> u64 {
    match fixed_hex(text, 16) {
        Some(n) => n,
        None if text.is_empty() => 0,
        None => hash(text.to_ascii_lowercase().as_bytes()),
    }
}

/// `width`: bytes of a `KIND_HASH` value.
pub(super) fn from_string(text: &str, kind: u8, width: usize) -> Result<BinValue> {
    match kind {
        KIND_STRING => Ok(BinValue::String(text.as_bytes().to_vec())),
        KIND_HASH if width == 8 => {
            if fixed_hex(text, 8).is_some() {
                bail!("4-byte hex for 8-byte hash");
            }
            Ok(BinValue::Hash(text_hash64(text, xxh3_64).to_le_bytes().to_vec()))
        }
        KIND_HASH => Ok(BinValue::Hash(match fixed_hex(text, 16) {
            Some(n) => n.to_le_bytes().to_vec(),
            None => text_hash32(text).to_le_bytes().to_vec(),
        })),
        KIND_LINK => Ok(BinValue::Fixed(KIND_LINK, text_hash32(text).to_le_bytes().to_vec())),
        KIND_FILE => Ok(BinValue::Fixed(KIND_FILE, text_hash64(text, |b| xxh64(b, 0)).to_le_bytes().to_vec())),
        _ => bail!("string not valid for kind {kind}"),
    }
}

/// The key of a map, or a `{key}` subscript, as a value of the map's key type.
pub(super) fn key_value(text: &str, kind: u8, width: usize) -> Result<BinValue> {
    if is_int_kind(kind) {
        let n: i128 = if let Some(hx) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            i128::from_str_radix(hx, 16)?
        } else {
            text.parse()?
        };
        return int_value(n, kind);
    }
    if matches!(kind, KIND_HASH | KIND_LINK | KIND_FILE) && text.bytes().all(|b| b.is_ascii_digit()) && !text.is_empty()
    {
        let n: u64 = text.parse()?;
        let (short, long) = ((n as u32).to_le_bytes().to_vec(), n.to_le_bytes().to_vec());
        return Ok(match kind {
            KIND_FILE => BinValue::Fixed(kind, long),
            KIND_LINK => BinValue::Fixed(kind, short),
            _ => BinValue::Hash(if width == 8 { long } else { short }),
        });
    }
    if kind == KIND_BOOL {
        return Ok(BinValue::Fixed(KIND_BOOL, vec![u8::from(text.eq_ignore_ascii_case("true"))]));
    }
    if kind == KIND_F32 {
        let f: f32 = text.parse()?;
        return Ok(BinValue::Fixed(KIND_F32, f.to_le_bytes().to_vec()));
    }
    from_string(text, kind, width)
}

pub(super) fn yaml_as_f32(v: &YVal) -> Result<f32> {
    v.as_f64().map(|f| f as f32).ok_or_else(|| anyhow!("expected number for f32"))
}

pub(super) fn yaml_as_i128(v: &YVal) -> Result<i128> {
    if let Some(i) = v.as_i64() {
        return Ok(i as i128);
    }
    if let Some(u) = v.as_u64() {
        return Ok(u as i128);
    }
    bail!("expected integer")
}

pub(super) fn field(fields: &[BinField], name: u32) -> Option<&BinValue> {
    fields.iter().find(|f| f.name == name).map(|f| &f.value)
}

fn field_mut(fields: &mut [BinField], name: u32) -> Option<&mut BinValue> {
    fields.iter_mut().find(|f| f.name == name).map(|f| &mut f.value)
}

/// Give the property `name` this value, adding it at the end when it is missing.
pub(super) fn set_field(fields: &mut Vec<BinField>, name: u32, value: BinValue) {
    match field_mut(fields, name) {
        Some(old) => *old = value,
        None => fields.push(BinField { name, value }),
    }
}

/// The value at `segs` inside `fields`.
pub(super) fn resolve_in_fields<'a>(fields: &'a [BinField], segs: &[Segment]) -> Result<&'a BinValue> {
    let (first, rest) = segs.split_first().ok_or_else(|| anyhow!("empty path"))?;
    let mut cur = field(fields, first.name).ok_or_else(|| anyhow!("missing property"))?;
    for sub in &first.subs {
        cur = subscript_ref(cur, sub)?;
    }
    match cur {
        _ if rest.is_empty() => Ok(cur),
        BinValue::Struct(_, Some(st)) => resolve_in_fields(&st.fields, rest),
        BinValue::Struct(_, None) => bail!("null pointer"),
        _ => bail!("cannot descend into non-struct"),
    }
}

/// Put `value` at `segs` inside `fields`. The last property of the path is added when it is missing
/// (and has no subscript); everything before it must exist.
pub(super) fn set_at_path(fields: &mut Vec<BinField>, segs: &[Segment], value: BinValue) -> Result<()> {
    let (first, rest) = segs.split_first().ok_or_else(|| anyhow!("empty path"))?;
    if rest.is_empty() && first.subs.is_empty() {
        set_field(fields, first.name, value);
        return Ok(());
    }
    let mut cur = field_mut(fields, first.name).ok_or_else(|| anyhow!("missing property"))?;
    for sub in &first.subs {
        cur = subscript_mut(cur, sub)?;
    }
    match cur {
        _ if rest.is_empty() => {
            *cur = value;
            Ok(())
        }
        BinValue::Struct(_, Some(st)) => set_at_path(&mut st.fields, rest, value),
        _ => bail!("cannot descend into non-struct"),
    }
}

fn subscript_key(kind: u8, pairs: &[(BinValue, BinValue)], text: &str) -> Result<BinValue> {
    key_value(text, kind, hash_width(kind, pairs.first().map(|(k, _)| k)))
}

fn subscript_ref<'a>(container: &'a BinValue, sub: &Sub) -> Result<&'a BinValue> {
    match (container, sub) {
        (BinValue::List(_, _, items), Sub::Index(i)) => items.get(*i).ok_or_else(|| anyhow!("index out of range")),
        (BinValue::Option(_, Some(inner)), Sub::Index(0)) => Ok(inner),
        (BinValue::Map(kind, _, pairs), Sub::Key(text)) => {
            let key = subscript_key(*kind, pairs, text)?;
            pairs.iter().find(|(k, _)| k == &key).map(|(_, v)| v).ok_or_else(|| anyhow!("key not found"))
        }
        _ => bail!("not indexable"),
    }
}

fn subscript_mut<'a>(container: &'a mut BinValue, sub: &Sub) -> Result<&'a mut BinValue> {
    match (container, sub) {
        (BinValue::List(_, _, items), Sub::Index(i)) => items.get_mut(*i).ok_or_else(|| anyhow!("index out of range")),
        (BinValue::Option(_, Some(inner)), Sub::Index(0)) => Ok(inner),
        (BinValue::Map(kind, _, pairs), Sub::Key(text)) => {
            let key = subscript_key(*kind, pairs, text)?;
            pairs.iter_mut().find(|(k, _)| k == &key).map(|(_, v)| v).ok_or_else(|| anyhow!("key not found"))
        }
        _ => bail!("not indexable"),
    }
}
