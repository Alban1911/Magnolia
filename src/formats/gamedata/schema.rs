//! Property paths, and the types of properties as stock BINs show them.

use super::*;

/// What picks one item of a list, an option or a map.
#[derive(Debug, Clone)]
pub(super) enum Sub {
    Index(usize),
    Key(String),
}

/// One property of a path, with its subscripts.
#[derive(Debug, Clone)]
pub(super) struct Segment {
    pub(super) name: u32,
    pub(super) subs: Vec<Sub>,
}

/// The segments of a path, at least one.
pub(super) fn parse_path(text: &str) -> Result<Vec<Segment>> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut segs = Vec::new();
    loop {
        let start = i;
        while i < n && !matches!(bytes[i], b'.' | b'[' | b'{') {
            i += 1;
        }
        if i == start {
            bail!("invalid path: {text}");
        }
        let name_str = &text[start..i];
        let mut subs = Vec::new();
        while i < n && matches!(bytes[i], b'[' | b'{') {
            let close = if bytes[i] == b'[' { b']' } else { b'}' };
            let rel = bytes[i + 1..]
                .iter()
                .position(|&b| b == close)
                .ok_or_else(|| anyhow!("unclosed subscript in {text}"))?;
            let j = i + 1 + rel;
            let inner = &text[i + 1..j];
            if close == b']' {
                subs.push(Sub::Index(inner.parse()?));
            } else {
                subs.push(Sub::Key(inner.to_string()));
            }
            i = j + 1;
        }
        segs.push(Segment { name: entry_hash(name_str), subs });
        if i == n {
            return Ok(segs);
        }
        if bytes[i] != b'.' {
            bail!("invalid path separator in {text}");
        }
        i += 1;
    }
}

/// The type of a property.
#[derive(Debug, Clone)]
pub struct Shape {
    pub kind: u8,
    /// Kind of the items of a list or an option, or of the values of a map.
    pub item: Option<u8>,
    /// Kind of the keys of a map.
    pub key: Option<u8>,
    /// Bytes of a hash value, or of the hashes in `item`: 4 or 8.
    pub width: usize,
    /// Bytes of the hashes in `key`.
    pub key_width: usize,
    pub(super) embed_class: Option<u32>,
    /// The value the type was read from: a new struct starts as a copy of the old one.
    pub(super) template: Option<BinValue>,
}

/// Types of the properties of every class, read from stock BINs: what tells how to write a property
/// or a struct the target BIN does not hold yet.
#[derive(Debug, Clone, Default)]
pub struct ClassSchema {
    /// By class and property.
    pub(super) fields: HashMap<(u32, u32), Shape>,
    /// By property alone, `None` when classes disagree on its type. A class inherits properties, and
    /// stock BINs may only show one on a sibling of it (`LayoutStyleVerticalList` and
    /// `LayoutStyleHorizontalList`).
    pub(super) by_field: HashMap<u32, Option<Shape>>,
    pub(super) classes: HashSet<u32>,
}

impl ClassSchema {
    pub fn new() -> Self {
        Self::default()
    }

    /// The type of a property of a class.
    pub fn shape(&self, class: u32, property: u32) -> Option<&Shape> {
        self.fields.get(&(class, property))
    }

    pub fn harvest_bin(&mut self, bin_bytes: &[u8]) {
        let Ok(pb) = PropBin::parse(bin_bytes) else {
            return;
        };
        self.harvest_objects(&pb);
        for p in &pb.patches {
            if let Ok((_, v)) = p.decode() {
                self.harvest_value(&v);
            }
        }
    }

    pub(super) fn harvest_objects(&mut self, pb: &PropBin) {
        for (&class, blob) in pb.classes.iter().zip(&pb.objects) {
            self.classes.insert(class);
            if let Ok(obj) = decode_object(class, blob) {
                self.harvest_fields(class, &obj.fields);
            }
        }
    }

    pub fn merge(&mut self, other: &ClassSchema) {
        self.classes.extend(other.classes.iter().copied());
        for (&k, v) in &other.fields {
            self.insert_shape(k, v.clone());
        }
        for (&fh, entry) in &other.by_field {
            match entry {
                None => {
                    self.by_field.insert(fh, None);
                }
                Some(sh) => self.record_field_fallback(fh, sh),
            }
        }
    }

    fn record_field_fallback(&mut self, field_hash: u32, sh: &Shape) {
        match self.by_field.get_mut(&field_hash) {
            None => {
                self.by_field.insert(field_hash, Some(sh.clone()));
            }
            Some(None) => {}
            Some(Some(prev)) => {
                if prev.same_kinds(sh) {
                    if sh.tells_more_than(prev) {
                        *prev = sh.clone();
                    }
                } else {
                    self.by_field.insert(field_hash, None);
                }
            }
        }
    }

    fn insert_shape(&mut self, key: (u32, u32), sh: Shape) {
        self.record_field_fallback(key.1, &sh);
        match self.fields.get(&key) {
            Some(prev) if !sh.tells_more_than(prev) => {}
            _ => {
                self.fields.insert(key, sh);
            }
        }
    }

    fn harvest_fields(&mut self, class_hash: u32, fields: &[BinField]) {
        for f in fields {
            self.insert_shape((class_hash, f.name), Shape::type_only(&f.value));
            self.harvest_value(&f.value);
        }
    }

    fn harvest_value(&mut self, v: &BinValue) {
        match v {
            BinValue::Struct(_, Some(st)) => {
                self.classes.insert(st.class_hash);
                self.harvest_fields(st.class_hash, &st.fields);
            }
            BinValue::List(_, _, items) => {
                for it in items {
                    self.harvest_value(it);
                }
            }
            BinValue::Option(_, Some(inner)) => {
                self.harvest_value(inner);
            }
            BinValue::Map(_, _, pairs) => {
                for (k, val) in pairs {
                    self.harvest_value(k);
                    self.harvest_value(val);
                }
            }
            _ => {}
        }
    }
}

/// Bytes per hash of a container of `kind` items, as its `first` one shows it (4 when it has none).
pub(super) fn hash_width(kind: u8, first: Option<&BinValue>) -> usize {
    match first {
        Some(BinValue::Hash(b)) if kind == KIND_HASH => b.len(),
        _ => 4,
    }
}

impl Shape {
    /// A type with nothing to tell but its kind.
    pub(super) fn plain(kind: u8) -> Self {
        Self { kind, item: None, key: None, width: 4, key_width: 4, embed_class: None, template: None }
    }

    /// The type of `v`, without a template.
    fn type_only(v: &BinValue) -> Self {
        let mut s = Self::plain(v.kind());
        match v {
            BinValue::List(_, item, items) => {
                s.item = Some(*item);
                s.width = hash_width(*item, items.first());
            }
            BinValue::Option(item, value) => {
                s.item = Some(*item);
                s.width = hash_width(*item, value.as_deref());
            }
            BinValue::Map(key, item, pairs) => {
                s.item = Some(*item);
                s.key = Some(*key);
                s.width = hash_width(*item, pairs.first().map(|(_, v)| v));
                s.key_width = hash_width(*key, pairs.first().map(|(k, _)| k));
            }
            BinValue::Hash(b) => s.width = b.len(),
            BinValue::Struct(_, Some(st)) => s.embed_class = Some(st.class_hash),
            _ => {}
        }
        s
    }

    pub(super) fn of(v: &BinValue) -> Self {
        Self { template: Some(v.clone()), ..Self::type_only(v) }
    }

    /// Whether `v` has this type. What an empty container could hold does not matter.
    pub fn is_of(&self, v: &BinValue) -> bool {
        let of = Self::type_only(v);
        let empty = match v {
            BinValue::List(_, _, items) => items.is_empty(),
            BinValue::Option(_, item) => item.is_none(),
            BinValue::Map(_, _, pairs) => pairs.is_empty(),
            _ => false,
        };
        self.kind == of.kind
            && (empty || self.same_kinds(&of) && self.width == of.width && self.key_width == of.key_width)
    }

    /// Whether values of this type hold items of another one.
    pub(super) fn is_container(&self) -> bool {
        matches!(self.kind, KIND_LIST | KIND_LIST2 | KIND_OPTION | KIND_MAP)
    }

    pub(super) fn same_kinds(&self, other: &Shape) -> bool {
        self.kind == other.kind && self.item == other.item && self.key == other.key
    }

    /// Whether this shape shows a struct class or a wide hash that `other` does not.
    fn tells_more_than(&self, other: &Shape) -> bool {
        (other.embed_class.is_none() && self.embed_class.is_some())
            || other.width < self.width
            || other.key_width < self.key_width
    }

    /// The type of the items of a container.
    pub(super) fn item_shape(&self) -> Shape {
        let template = match &self.template {
            Some(BinValue::Map(_, _, pairs)) => pairs.first().map(|(_, v)| v.clone()),
            Some(BinValue::List(_, _, items)) => items.first().cloned(),
            Some(BinValue::Option(_, opt)) => opt.as_deref().cloned(),
            _ => None,
        };
        Shape { width: self.width, template, ..Shape::plain(self.item.unwrap_or(KIND_NONE)) }
    }
}
