//! A MessagePack reader for `.modpkg` metadata (name, authors, version, and embedded `game_data`).

use serde_yaml::{Mapping, Number, Value as YVal};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Str(String),
    Array(Vec<Value>),
    Map(Vec<(Value, Value)>),
    /// Binary and extension payloads.
    Other,
}

impl Value {
    /// Value stored under string key `key` in a map.
    pub(super) fn get(&self, key: &str) -> Option<&Value> {
        let Value::Map(entries) = self else { return None };
        entries.iter().find_map(|(k, v)| matches!(k, Value::Str(s) if s == key).then_some(v))
    }

    pub(super) fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Convert to a `serde_yaml::Value`, preserving map entry order. Returns `None` if the value
    /// contains binary or extension data (`Value::Other`).
    pub(super) fn to_yaml(&self) -> Option<YVal> {
        match self {
            Value::Null => Some(YVal::Null),
            Value::Bool(b) => Some(YVal::Bool(*b)),
            Value::Int(i) => Some(YVal::Number(Number::from(*i))),
            Value::Uint(u) => Some(YVal::Number(Number::from(*u))),
            Value::Float(f) => Some(YVal::Number(Number::from(*f))),
            Value::Str(s) => Some(YVal::String(s.clone())),
            Value::Array(items) => items.iter().map(Value::to_yaml).collect::<Option<Vec<_>>>().map(YVal::Sequence),
            Value::Map(entries) => {
                let mut m = Mapping::with_capacity(entries.len());
                for (k, v) in entries {
                    m.insert(k.to_yaml()?, v.to_yaml()?);
                }
                Some(YVal::Mapping(m))
            }
            Value::Other => None,
        }
    }
}

/// The value `data` starts with; `None` when it is damaged or nested too deep.
pub(super) fn read(data: &[u8]) -> Option<Value> {
    Reader { data }.value(0)
}

struct Reader<'a> {
    /// What is left to read.
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.data.split_at_checked(n)?;
        self.data = rest;
        Some(head)
    }

    /// A big-endian unsigned integer of `bytes` bytes (1..=8).
    fn u64_be(&mut self, bytes: usize) -> Option<u64> {
        Some(self.take(bytes)?.iter().fold(0u64, |v, &b| (v << 8) | b as u64))
    }

    fn len(&mut self, bytes: usize) -> Option<usize> {
        usize::try_from(self.u64_be(bytes)?).ok()
    }

    fn skip(&mut self, n: usize) -> Option<Value> {
        self.take(n).map(|_| Value::Other)
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > 64 {
            return None;
        }
        let tag = self.take(1)?[0];
        match tag {
            0x00..=0x7f => Some(Value::Uint(tag as u64)),
            0xe0..=0xff => Some(Value::Int((tag as i8) as i64)),
            0xc0 => Some(Value::Null),
            0xc2 => Some(Value::Bool(false)),
            0xc3 => Some(Value::Bool(true)),
            0x80..=0x8f => self.map((tag & 0x0f) as usize, depth),
            0x90..=0x9f => self.array((tag & 0x0f) as usize, depth),
            0xa0..=0xbf => self.str((tag & 0x1f) as usize),
            // Binary data, then extensions (with their type byte), behind a length of 1, 2 or 4 bytes.
            0xc4..=0xc6 => self.len(1 << (tag - 0xc4)).and_then(|n| self.skip(n)),
            0xc7..=0xc9 => self.len(1 << (tag - 0xc7)).and_then(|n| n.checked_add(1)).and_then(|n| self.skip(n)),
            0xca => Some(Value::Float(f32::from_be_bytes(self.take(4)?.try_into().ok()?) as f64)),
            0xcb => Some(Value::Float(f64::from_be_bytes(self.take(8)?.try_into().ok()?))),
            0xcc..=0xcf => self.u64_be(1 << (tag - 0xcc)).map(Value::Uint),
            0xd0 => Some(Value::Int((self.take(1)?[0] as i8) as i64)),
            0xd1 => Some(Value::Int(i16::from_be_bytes(self.take(2)?.try_into().ok()?) as i64)),
            0xd2 => Some(Value::Int(i32::from_be_bytes(self.take(4)?.try_into().ok()?) as i64)),
            0xd3 => Some(Value::Int(i64::from_be_bytes(self.take(8)?.try_into().ok()?))),
            0xd4..=0xd8 => self.skip(1 + (1 << (tag - 0xd4))),
            0xd9..=0xdb => self.len(1 << (tag - 0xd9)).and_then(|n| self.str(n)),
            0xdc | 0xdd => self.len(2 << (tag - 0xdc)).and_then(|n| self.array(n, depth)),
            0xde | 0xdf => self.len(2 << (tag - 0xde)).and_then(|n| self.map(n, depth)),
            _ => None,
        }
    }

    fn str(&mut self, n: usize) -> Option<Value> {
        self.take(n).map(|s| Value::Str(String::from_utf8_lossy(s).into_owned()))
    }

    fn array(&mut self, n: usize, depth: usize) -> Option<Value> {
        let mut out = Vec::new();
        for _ in 0..n {
            out.push(self.value(depth + 1)?);
        }
        Some(Value::Array(out))
    }

    fn map(&mut self, n: usize, depth: usize) -> Option<Value> {
        let mut out = Vec::new();
        for _ in 0..n {
            let (key, value) = (self.value(depth + 1)?, self.value(depth + 1)?);
            out.push((key, value));
        }
        Some(Value::Map(out))
    }
}
