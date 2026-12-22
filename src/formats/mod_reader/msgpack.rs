//! A MessagePack reader for the few texts a `.modpkg`'s metadata holds; the rest is skipped.

use std::collections::HashMap;

#[derive(Debug)]
pub(super) enum Value {
    Str(String),
    Array(Vec<Value>),
    Map(HashMap<String, Value>),
    /// Numbers, booleans, nil and binary data.
    Other,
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

    /// A big-endian number of `bytes` bytes.
    fn uint(&mut self, bytes: usize) -> Option<usize> {
        Some(self.take(bytes)?.iter().fold(0, |v, &b| v << 8 | b as usize))
    }

    fn skip(&mut self, n: usize) -> Option<Value> {
        self.take(n).map(|_| Value::Other)
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > 32 {
            return None;
        }
        let tag = self.uint(1)?;
        match tag {
            0x00..=0x7f | 0xe0..=0xff | 0xc0 | 0xc2 | 0xc3 => Some(Value::Other),
            0x80..=0x8f => self.map(tag & 0x0f, depth),
            0x90..=0x9f => self.array(tag & 0x0f, depth),
            0xa0..=0xbf => self.str(tag & 0x1f),
            // Binary data, then extensions (with their type byte), behind a length of 1, 2 or 4 bytes.
            0xc4..=0xc6 => self.uint(1 << (tag - 0xc4)).and_then(|n| self.skip(n)),
            0xc7..=0xc9 => self.uint(1 << (tag - 0xc7)).and_then(|n| self.skip(n + 1)),
            0xca => self.skip(4),
            0xcb => self.skip(8),
            0xcc..=0xcf => self.skip(1 << (tag - 0xcc)),
            0xd0..=0xd3 => self.skip(1 << (tag - 0xd0)),
            0xd4..=0xd8 => self.skip(1 + (1 << (tag - 0xd4))),
            0xd9..=0xdb => self.uint(1 << (tag - 0xd9)).and_then(|n| self.str(n)),
            0xdc | 0xdd => self.uint(2 << (tag - 0xdc)).and_then(|n| self.array(n, depth)),
            0xde | 0xdf => self.uint(2 << (tag - 0xde)).and_then(|n| self.map(n, depth)),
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
        let mut out = HashMap::new();
        for _ in 0..n {
            let (key, value) = (self.value(depth + 1)?, self.value(depth + 1)?);
            if let Value::Str(key) = key {
                out.insert(key, value);
            }
        }
        Some(Value::Map(out))
    }
}
