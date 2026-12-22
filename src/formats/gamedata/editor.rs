//! The edit session over one BIN: what type a property has, what a `ref` reads, and YAML literals turned
//! into values of that type.

use super::*;

pub(super) struct Editor<'a> {
    pub(super) pb: PropBin,
    /// Position in `pb` of every object, by path hash.
    pub(super) index: HashMap<u32, usize>,
    /// `index` before any edit: `ref`s read the BIN as it was.
    orig_index: HashMap<u32, usize>,
    /// Objects as the edits left them so far.
    pub(super) decoded: HashMap<u32, BinObject>,
    /// Objects as they were before any edit.
    orig_cache: HashMap<u32, BinObject>,
    /// Positions of removed objects.
    pub(super) dropped: HashSet<usize>,
    local_schema: ClassSchema,
    shared_schema: &'a ClassSchema,
    pub(super) extra_refs: Option<&'a HashMap<u32, BinObject>>,
    pub(super) report: GameDataReport,
}

impl<'a> Editor<'a> {
    pub(super) fn new(
        data: &[u8],
        shared_schema: &'a ClassSchema,
        extra_refs: Option<&'a HashMap<u32, BinObject>>,
    ) -> Result<Self> {
        let pb = PropBin::parse(data)?;
        let index: HashMap<u32, usize> = pb.objects.iter().enumerate().map(|(i, b)| (u32_at(b, 0), i)).collect();
        let mut local_schema = ClassSchema::new();
        local_schema.harvest_objects(&pb);
        Ok(Self {
            pb,
            orig_index: index.clone(),
            index,
            decoded: HashMap::new(),
            orig_cache: HashMap::new(),
            dropped: HashSet::new(),
            local_schema,
            shared_schema,
            extra_refs,
            report: GameDataReport::default(),
        })
    }

    fn lookup_schema(&self, class_hash: u32, field_hash: u32) -> Option<&Shape> {
        let key = (class_hash, field_hash);
        self.local_schema.fields.get(&key).or_else(|| self.shared_schema.fields.get(&key))
    }

    /// The type every class gives this property, if they agree.
    fn lookup_field_fallback(&self, field_hash: u32) -> Option<&Shape> {
        let local = self.local_schema.by_field.get(&field_hash);
        let shared = self.shared_schema.by_field.get(&field_hash);
        match (local, shared) {
            (Some(Some(a)), Some(Some(b))) => a.same_kinds(b).then_some(b),
            (Some(Some(a)), None) => Some(a),
            (None, Some(Some(b))) => Some(b),
            _ => None,
        }
    }

    pub(super) fn knows_class(&self, class_hash: u32) -> bool {
        self.local_schema.classes.contains(&class_hash) || self.shared_schema.classes.contains(&class_hash)
    }

    pub(super) fn ensure_decoded(&mut self, h: u32) -> Option<&mut BinObject> {
        if let Entry::Vacant(free) = self.decoded.entry(h) {
            let &i = self.index.get(&h)?;
            let obj = decode_object(self.pb.classes[i], &self.pb.objects[i]).ok()?;
            self.orig_cache.entry(h).or_insert_with(|| obj.clone());
            free.insert(obj);
        }
        self.decoded.get_mut(&h)
    }

    /// The value a reference names, as it was before any edit.
    fn read_ref(&mut self, text: &str) -> Result<BinValue> {
        let Some((entry, path)) = text.split_once(':') else {
            bail!("invalid ref {text}");
        };
        let h = entry_hash(entry);
        let segs = parse_path(path)?;
        if !self.orig_cache.contains_key(&h) {
            if let Some(&i) = self.orig_index.get(&h) {
                let obj = decode_object(self.pb.classes[i], &self.pb.objects[i])?;
                self.orig_cache.insert(h, obj);
            } else if let Some(ext) = self.extra_refs.and_then(|m| m.get(&h)) {
                return Ok(resolve_in_fields(&ext.fields, &segs)?.clone());
            } else {
                bail!("ref missing entry {entry}");
            }
        }
        let obj = &self.orig_cache[&h];
        Ok(resolve_in_fields(&obj.fields, &segs)?.clone())
    }

    /// The type to write `lit` with: that of the `current` value, else what the class of the parent says,
    /// the literal itself, what other classes say, or the look of a colour.
    pub(super) fn shape_for(
        &mut self,
        current: Option<&BinValue>,
        parent_class: Option<u32>,
        field_hash: u32,
        lit: &YVal,
    ) -> Result<Shape> {
        if let Some(c) = current {
            return Ok(Shape::of(c));
        }
        if let Some(sh) = parent_class.and_then(|c| self.lookup_schema(c, field_hash)) {
            return Ok(sh.clone());
        }
        if let Some(r) = ref_of(lit) {
            let v = self.read_ref(r)?;
            return Ok(Shape::of(&v));
        }
        if let Some((pin, _)) = is_pin(lit) {
            let shape = Shape::plain(kind_from_name(pin).unwrap());
            if shape.is_container() {
                bail!("pin on container cannot type missing field");
            }
            return Ok(shape);
        }
        if let Some(sh) = self.lookup_field_fallback(field_hash) {
            // The literal puts its value in a list of one, which is how an option is written: this class
            // makes the property optional (`outlineColor: [[0, 0, 0, 0]]`), the one the type is from does not.
            if !sh.is_container()
                && lit.as_sequence().is_some_and(|s| s.len() == 1 && (sh.kind == KIND_RGBA || s[0].is_sequence()))
            {
                return Ok(Shape {
                    item: Some(sh.kind),
                    width: sh.width,
                    embed_class: sh.embed_class,
                    ..Shape::plain(KIND_OPTION)
                });
            }
            return Ok(sh.clone());
        }
        // No stock BIN has the property (`LevelTextColorSelf`), but four bytes `[r, g, b, a]` can only be a
        // colour, and `[[r, g, b, a]]` an optional one.
        let is_colour = |v: &YVal| {
            v.as_sequence().is_some_and(|xs| {
                xs.len() == 4 && xs.iter().all(|x| x.as_i64().is_some_and(|n| (0..=255).contains(&n)))
            })
        };
        if is_colour(lit) {
            return Ok(Shape::plain(KIND_RGBA));
        }
        if lit.as_sequence().is_some_and(|s| s.len() == 1 && is_colour(&s[0])) {
            return Ok(Shape { item: Some(KIND_RGBA), ..Shape::plain(KIND_OPTION) });
        }
        bail!("untypable missing property")
    }

    /// `lit` as a value of type `shape`.
    pub(super) fn coerce(&mut self, lit: &YVal, shape: &Shape) -> Result<BinValue> {
        if let Some(r) = ref_of(lit) {
            let v = self.read_ref(r)?;
            if v.kind() != shape.kind {
                bail!("ref kind mismatch");
            }
            return Ok(v);
        }
        if let Some((pin, inner)) = is_pin(lit) {
            if matches!(pin, "pointer" | "embed") {
                return self.coerce_struct_pin(pin, inner, shape);
            }
            // The type written on a container is that of its items.
            let expected = if shape.is_container() { shape.item } else { Some(shape.kind) };
            if kind_from_name(pin) != expected {
                bail!("pin mismatch");
            }
            return self.coerce(inner, shape);
        }

        let kind = shape.kind;
        match lit {
            YVal::Null => match kind {
                KIND_HASH => Ok(BinValue::Hash(vec![0u8; shape.width])),
                KIND_LINK => Ok(BinValue::Fixed(KIND_LINK, vec![0u8; 4])),
                KIND_FILE => Ok(BinValue::Fixed(KIND_FILE, vec![0u8; 8])),
                KIND_POINTER => Ok(BinValue::Struct(KIND_POINTER, None)),
                KIND_OPTION => Ok(BinValue::Option(shape.item.unwrap_or(KIND_NONE), None)),
                _ => bail!("null for kind {kind}"),
            },
            YVal::Bool(b) => match kind {
                KIND_BOOL | KIND_FLAG => Ok(BinValue::Fixed(kind, vec![u8::from(*b)])),
                _ => bail!("bool for kind {kind}"),
            },
            YVal::Number(_) => match kind {
                KIND_FLAG => {
                    let n = yaml_as_i128(lit)?;
                    if n != 0 && n != 1 {
                        bail!("flag out of range");
                    }
                    Ok(BinValue::Fixed(KIND_FLAG, vec![n as u8]))
                }
                KIND_F32 => Ok(BinValue::Fixed(KIND_F32, yaml_as_f32(lit)?.to_le_bytes().to_vec())),
                KIND_OPTION => self.coerce_present(lit, shape),
                _ if is_int_kind(kind) => int_value(yaml_as_i128(lit)?, kind),
                _ => bail!("number for kind {kind}"),
            },
            YVal::String(_) if kind == KIND_OPTION => self.coerce_present(lit, shape),
            YVal::String(s) => from_string(s, kind, shape.width),
            YVal::Sequence(seq) => self.coerce_sequence(seq, shape),
            YVal::Mapping(map) => match kind {
                KIND_MAP => {
                    let key = shape.key.unwrap_or(KIND_NONE);
                    Ok(BinValue::Map(key, shape.item.unwrap_or(KIND_NONE), self.coerce_pairs(map, key, shape)?))
                }
                KIND_POINTER | KIND_EMBED => {
                    let mut st = match (&shape.template, shape.embed_class) {
                        (Some(BinValue::Struct(_, Some(st))), _) => st.clone(),
                        (_, Some(class_hash)) => BinStruct { class_hash, fields: Vec::new() },
                        _ => bail!("struct without template"),
                    };
                    self.set_struct_fields(&mut st, map, |key| anyhow!("invalid struct key {key}"))?;
                    Ok(BinValue::Struct(kind, Some(st)))
                }
                KIND_OPTION => self.coerce_present(lit, shape),
                _ => bail!("mapping for kind {kind}"),
            },
            _ => bail!("unsupported yaml value"),
        }
    }

    /// An option that holds `lit`.
    fn coerce_present(&mut self, lit: &YVal, shape: &Shape) -> Result<BinValue> {
        let item = shape.item_shape();
        let inner = self.coerce(lit, &item)?;
        Ok(BinValue::Option(item.kind, Some(Box::new(inner))))
    }

    fn coerce_sequence(&mut self, seq: &[YVal], shape: &Shape) -> Result<BinValue> {
        let kind = shape.kind;
        match kind {
            KIND_LIST | KIND_LIST2 => {
                let item = shape.item_shape();
                let items = seq.iter().map(|x| self.coerce(x, &item)).collect::<Result<_>>()?;
                Ok(BinValue::List(kind, item.kind, items))
            }
            KIND_OPTION => match seq {
                [] => Ok(BinValue::Option(shape.item.unwrap_or(KIND_NONE), None)),
                [one] => self.coerce_present(one, shape),
                _ => bail!("option arity"),
            },
            KIND_VEC2 | KIND_VEC3 | KIND_VEC4 | KIND_MTX44 => {
                let expected = match kind {
                    KIND_VEC2 => 2,
                    KIND_VEC3 => 3,
                    KIND_VEC4 => 4,
                    _ => 16,
                };
                if seq.len() != expected {
                    bail!("vec arity mismatch");
                }
                let mut bytes = Vec::with_capacity(expected * 4);
                for x in seq {
                    bytes.extend_from_slice(&yaml_as_f32(x)?.to_le_bytes());
                }
                Ok(BinValue::Fixed(kind, bytes))
            }
            KIND_RGBA => {
                if seq.len() != 4 {
                    bail!("rgba arity");
                }
                let bytes = seq.iter().map(|x| Ok(u8::try_from(yaml_as_i128(x)?)?)).collect::<Result<_>>()?;
                Ok(BinValue::Fixed(KIND_RGBA, bytes))
            }
            _ => bail!("list for kind {kind}"),
        }
    }

    /// The pairs of a map of type `shape`, whose keys have the type `key`.
    pub(super) fn coerce_pairs(&mut self, map: &Mapping, key: u8, shape: &Shape) -> Result<Vec<(BinValue, BinValue)>> {
        let item = shape.item_shape();
        map.iter()
            .map(|(k, v)| Ok((key_value(&yaml_key_str(k), key, shape.key_width)?, self.coerce(v, &item)?)))
            .collect()
    }

    /// Set the properties of `st` that `map` names, each one a plain name; `bad_key` is the error for any
    /// other path.
    fn set_struct_fields(
        &mut self,
        st: &mut BinStruct,
        map: &Mapping,
        bad_key: impl Fn(&str) -> anyhow::Error,
    ) -> Result<()> {
        for (k, lit) in map {
            let key = yaml_key_str(k);
            let segs = parse_path(&key)?;
            if segs.len() != 1 || !segs[0].subs.is_empty() {
                return Err(bad_key(&key));
            }
            let name = segs[0].name;
            let shape = self.shape_for(field(&st.fields, name), Some(st.class_hash), name, lit)?;
            let value = self.coerce(lit, &shape)?;
            set_field(&mut st.fields, name, value);
        }
        Ok(())
    }

    /// `{pointer: {class: ..., set: {...}}}` or the same with `embed`.
    fn coerce_struct_pin(&mut self, which: &str, body: &YVal, shape: &Shape) -> Result<BinValue> {
        let kind = kind_from_name(which).unwrap();
        if shape.item == Some(kind) && matches!(shape.kind, KIND_LIST | KIND_LIST2 | KIND_OPTION) {
            let one = self.coerce_struct_pin(which, body, &shape.item_shape())?;
            return Ok(match shape.kind {
                KIND_OPTION => BinValue::Option(kind, Some(Box::new(one))),
                _ => BinValue::List(shape.kind, kind, vec![one]),
            });
        }
        if shape.kind != kind {
            bail!("struct pin mismatch");
        }
        if body.is_null() || body.as_mapping().is_some_and(Mapping::is_empty) {
            if kind != KIND_POINTER {
                bail!("null embed");
            }
            return Ok(BinValue::Struct(kind, None));
        }
        let Some(body) = body.as_mapping() else {
            bail!("invalid struct pin body");
        };
        let old = match &shape.template {
            Some(BinValue::Struct(_, Some(st))) => Some(st),
            _ => None,
        };
        let class_hash = match (body.get("class").and_then(|v| v.as_str()), old) {
            (Some(class), _) => entry_hash(class),
            (None, Some(old)) => old.class_hash,
            (None, None) => bail!("struct pin missing class"),
        };
        // A struct of another class starts empty.
        let fields = old.filter(|t| t.class_hash == class_hash).map(|t| t.fields.clone()).unwrap_or_default();
        let mut st = BinStruct { class_hash, fields };
        if let Some(set) = body.get("set").and_then(|v| v.as_mapping()) {
            self.set_struct_fields(&mut st, set, |_| anyhow!("invalid struct pin set key"))?;
        }
        Ok(BinValue::Struct(kind, Some(st)))
    }
}
