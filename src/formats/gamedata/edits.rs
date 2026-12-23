//! The edits themselves (objects, links, properties) and the edited BIN.

use super::*;

/// What an edit does with a property, in the order edits of the same property apply.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Op {
    Set,
    Remove,
    Add,
}

/// The operation a key asks for, and the path after its sign.
pub(super) fn split_sign(key: &str) -> (Op, &str) {
    if let Some(path) = key.strip_prefix('+') {
        (Op::Add, path)
    } else if let Some(path) = key.strip_prefix('-') {
        (Op::Remove, path)
    } else {
        (Op::Set, key)
    }
}

/// One edit of one property.
struct Leaf {
    op: Op,
    path: Vec<Segment>,
    value: YVal,
}

/// Keys of an entry that edit the dependencies of the BIN.
pub(super) const LINK_KEYS: [&str; 3] = ["links", "+links", "-links"];

/// Class of the struct, or of the object itself, that holds the property at `path`.
fn parent_class(obj: &BinObject, path: &[Segment]) -> Option<u32> {
    if path.len() == 1 {
        return Some(obj.class_hash);
    }
    match resolve_in_fields(&obj.fields, &path[..path.len() - 1]) {
        Ok(BinValue::Struct(_, Some(st))) => Some(st.class_hash),
        _ => None,
    }
}

impl<'a> Editor<'a> {
    pub(super) fn apply_batch(&mut self, body: &YVal) {
        let Some(map) = body.as_mapping() else {
            self.report.skip(format!("edit batch is not a mapping: {}", short_yaml(body)));
            return;
        };
        let removals = map.get("objects").map(|objs| self.create_objects(objs)).unwrap_or_default();

        for (k, v) in map {
            let ks = yaml_key_str(k);
            match ks.as_str() {
                "objects" => {}
                "links" | "+links" => self.edit_links(v, true),
                "-links" => self.edit_links(v, false),
                // What LeagueToolkit does with `overrides` is not documented: refused rather than guessed.
                "overrides" => self.report.skip("unsupported game_data feature: overrides".to_string()),
                _ => self.edit_entry(&ks, v),
            }
        }

        for name in removals {
            let h = entry_hash(&name);
            if let Some(i) = self.index.remove(&h) {
                self.decoded.remove(&h);
                self.dropped.insert(i);
                self.report.objects += 1;
            } else {
                self.report.skip(format!("objects: cannot remove '{name}': no such object in the target BIN"));
            }
        }
    }

    /// Create, clone and fill objects; returns the names of those to remove once the batch is applied.
    fn create_objects(&mut self, objs: &YVal) -> Vec<String> {
        let Some(map) = objs.as_mapping() else {
            self.report.skip(format!("'objects' is not a mapping: {}", short_yaml(objs)));
            return Vec::new();
        };
        // Only objects from before this batch can be cloned.
        let held: HashSet<u32> = self.index.keys().copied().collect();
        let mut made: Vec<(String, Option<YVal>)> = Vec::new();
        let mut removals: Vec<String> = Vec::new();

        for (k, body) in map {
            let name = yaml_key_str(k);
            let Some(bm) = body.as_mapping() else {
                self.report.skip(format!("objects: '{name}' body is not a mapping"));
                continue;
            };
            if bm.len() == 1 && bm.get("remove").and_then(|v| v.as_bool()) == Some(true) {
                removals.push(name);
                continue;
            }
            let clone_val = bm.get("clone").and_then(|v| v.as_str());
            let class_val = bm.get("class").and_then(|v| v.as_str());
            if clone_val.is_some() == class_val.is_some() {
                self.report.skip(format!("objects: '{name}' needs exactly one of 'clone' or 'class'"));
                continue;
            }
            for bk in bm.keys() {
                if !matches!(bk.as_str(), Some("clone" | "class" | "set")) {
                    self.report
                        .skip(format!("unsupported game_data feature: objects key '{}' in '{name}'", yaml_key_str(bk)));
                }
            }
            let h = entry_hash(&name);
            let existing_idx = self.index.get(&h).copied();
            if existing_idx.is_some() {
                // Decoded before it is replaced, so that a `ref` to it reads its old fields.
                let _ = self.ensure_decoded(h);
            }
            let obj = if let Some(src) = clone_val {
                let sh = entry_hash(src);
                if !held.contains(&sh) {
                    self.report.skip(format!("objects: '{name}' clones '{src}', which is not in the target BIN"));
                    continue;
                }
                let Some(mut cloned) = self.ensure_decoded(sh).cloned() else {
                    self.report.skip(format!("objects: '{name}' clones '{src}', which cannot be decoded"));
                    continue;
                };
                cloned.path_hash = h;
                rewrite_own_path(&mut cloned, src, sh, &name, h);
                cloned
            } else {
                let cls = class_val.unwrap();
                let ch = entry_hash(cls);
                if !self.knows_class(ch) {
                    self.report.skip(format!(
                        "objects: '{name}' has unknown class '{cls}' ({ch:08x}): no stock BIN of the target WADs uses it"
                    ));
                    continue;
                }
                BinObject { path_hash: h, class_hash: ch, fields: Vec::new() }
            };

            let encoded = match encode_object(&obj) {
                Ok(e) => e,
                Err(e) => {
                    self.report.skip(format!("objects: '{name}' cannot be encoded: {e}"));
                    continue;
                }
            };
            if let Some(i) = existing_idx {
                self.pb.classes[i] = obj.class_hash;
                self.pb.objects[i] = encoded;
            } else {
                self.index.insert(h, self.pb.objects.len());
                self.pb.classes.push(obj.class_hash);
                self.pb.objects.push(encoded);
            }
            self.decoded.insert(h, obj);
            self.report.objects += 1;
            made.push((name, bm.get("set").cloned()));
        }

        for (name, set_body) in made {
            let Some(set_body) = set_body else { continue };
            self.edit_entry(&name, &set_body);
            let h = entry_hash(&name);
            if self.decoded.get(&h).is_some_and(|o| o.fields.is_empty()) {
                // An object every edit of which failed is not written.
                if let Some(i) = self.index.remove(&h) {
                    self.decoded.remove(&h);
                    self.dropped.insert(i);
                    self.report.skip(format!("objects: '{name}' was created but 'set' gave it no field"));
                }
            }
        }
        removals
    }

    /// Add or remove dependencies, one path or a list of them.
    fn edit_links(&mut self, val: &YVal, add: bool) {
        let items: Vec<String> = if let Some(seq) = val.as_sequence() {
            seq.iter().map(yaml_key_str).collect()
        } else {
            vec![yaml_key_str(val)]
        };
        for p in items {
            let low = p.to_ascii_lowercase();
            let exists = self.pb.dependencies.iter().any(|d| String::from_utf8_lossy(d).to_ascii_lowercase() == low);
            match (add, exists) {
                (true, true) => {}
                (true, false) => {
                    self.pb.dependencies.push(p.into_bytes());
                    self.report.links += 1;
                }
                (false, true) => {
                    self.pb.dependencies.retain(|d| String::from_utf8_lossy(d).to_ascii_lowercase() != low);
                    self.report.links += 1;
                }
                (false, false) => self.report.skip(format!("-links: '{p}' is not a dependency of the target BIN")),
            }
        }
    }

    /// Edit the properties of one object: of the object itself, or in a `PTCH` BIN that does not hold it,
    /// in the list of patches.
    fn edit_entry(&mut self, name: &str, body: &YVal) {
        let h = entry_hash(name);
        let held = self.ensure_decoded(h).is_some();
        if !held && !self.pb.is_ptch() {
            self.report.skip(format!("entry '{name}' ({h:08x}) is not an object of the target BIN"));
            return;
        }
        let Some(map) = body.as_mapping() else {
            self.report.skip(format!("entry '{name}': body is not a mapping"));
            return;
        };
        for key in LINK_KEYS {
            if let Some(links) = map.get(key) {
                self.edit_links(links, key != "-links");
            }
        }
        if held {
            self.edit_object(name, h, map);
        } else {
            self.edit_patches(name, h, map);
        }
    }

    fn edit_object(&mut self, name: &str, h: u32, map: &Mapping) {
        // Edits of the same property apply together, whatever part of the body they are in.
        let mut leaves: HashMap<String, Vec<Leaf>> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        let obj = self.decoded[&h].clone();
        self.lower_entry(&obj, &[], "", map, &mut leaves, &mut order);

        for display in order {
            let mut ops = leaves.remove(&display).unwrap();
            ops.sort_by_key(|leaf| leaf.op);
            match self.apply_leaves(h, &ops) {
                Ok(()) => self.report.properties += 1,
                Err(e) => self.report.skip(format!("entry '{name}' field '{display}': {e}")),
            }
        }
    }

    /// Edits of an object a `PTCH` (override) BIN patches: each property path becomes, or replaces, one
    /// patch `(object hash, property path, value)`.
    fn edit_patches(&mut self, name: &str, h: u32, map: &Mapping) {
        for (k, v) in map {
            let key = yaml_key_str(k);
            if LINK_KEYS.contains(&key.as_str()) {
                continue;
            }
            let (op, path) = split_sign(&key);
            match self.edit_patch(h, op, path, v) {
                Ok(()) => self.report.properties += 1,
                Err(e) => self.report.skip(format!("entry '{name}' field '{path}': {e}")),
            }
        }
    }

    /// The current value of the property is that of its patch, else that of the object in the `PROP` BIN
    /// the target overrides (one of `extra_refs`).
    fn edit_patch(&mut self, obj_h: u32, op: Op, path_str: &str, lit: &YVal) -> Result<()> {
        let segs = parse_path(path_str)?;
        let patch = self.pb.patches.iter().enumerate().filter(|(_, p)| p.object_hash == obj_h).find_map(|(i, p)| {
            let (path, value) = p.decode().ok()?;
            let same = std::str::from_utf8(&path).is_ok_and(|s| s.eq_ignore_ascii_case(path_str));
            same.then_some((i, path, value))
        });
        let base = self.extra_refs.and_then(|m| m.get(&obj_h));
        let cur = match &patch {
            Some((_, _, value)) => Some(value),
            None => base.and_then(|b| resolve_in_fields(&b.fields, &segs).ok()),
        };
        let class = base.and_then(|b| parent_class(b, &segs));
        let new_val = self.apply_op(cur, class, segs[segs.len() - 1].name, op, lit)?;
        match patch {
            Some((i, path, _)) => self.pb.patches[i] = BinPatch::encode(obj_h, &path, &new_val)?,
            None => self.pb.patches.push(BinPatch::encode(obj_h, path_str.as_bytes(), &new_val)?),
        }
        Ok(())
    }

    /// Turn nested mappings into edits of single properties, by display path, `order` listing the paths as
    /// the document has them. A mapping over a struct the object holds edits the struct's properties; over
    /// anything else it is a value.
    fn lower_entry(
        &mut self,
        obj: &BinObject,
        prefix: &[Segment],
        prefix_text: &str,
        map: &Mapping,
        leaves: &mut HashMap<String, Vec<Leaf>>,
        order: &mut Vec<String>,
    ) {
        for (k, v) in map {
            let key = yaml_key_str(k);
            // The object's own dependency links are handled apart; deeper, it is a property like any other.
            if prefix.is_empty() && LINK_KEYS.contains(&key.as_str()) {
                continue;
            }
            let (op, path) = split_sign(&key);
            let display = if prefix_text.is_empty() { path.to_string() } else { format!("{prefix_text}.{path}") };
            let segs = match parse_path(path) {
                Ok(s) => s,
                Err(e) => {
                    self.report.skip(format!("field '{display}': {e}"));
                    continue;
                }
            };
            let full = [prefix, &segs].concat();

            if let (Op::Set, Some(inner), None, None) = (op, v.as_mapping(), is_pin(v), ref_of(v)) {
                match resolve_in_fields(&obj.fields, &full) {
                    Ok(BinValue::Struct(_, None)) => {
                        self.report.skip(format!("field '{display}': cannot set fields inside a null pointer"));
                        continue;
                    }
                    Ok(BinValue::Struct(_, Some(_))) => {
                        self.lower_entry(obj, &full, &display, inner, leaves, order);
                        continue;
                    }
                    _ => {}
                }
            }

            if !leaves.contains_key(&display) {
                order.push(display.clone());
            }
            leaves.entry(display).or_default().push(Leaf { op, path: full, value: v.clone() });
        }
    }

    /// Apply edits that all have the same path to an object.
    fn apply_leaves(&mut self, obj_h: u32, leaves: &[Leaf]) -> Result<()> {
        let path = &leaves[0].path;
        let obj = &self.decoded[&obj_h];
        let class = parent_class(obj, path);
        let mut cur = resolve_in_fields(&obj.fields, path).ok().cloned();
        for leaf in leaves {
            cur = Some(self.apply_op(cur.as_ref(), class, path[path.len() - 1].name, leaf.op, &leaf.value)?);
        }
        if let (Some(value), Some(obj)) = (cur, self.decoded.get_mut(&obj_h)) {
            set_at_path(&mut obj.fields, path, value)?;
        }
        Ok(())
    }

    /// The new value of property `name` of a `class` struct, from its current one.
    fn apply_op(
        &mut self,
        cur: Option<&BinValue>,
        class: Option<u32>,
        name: u32,
        op: Op,
        lit: &YVal,
    ) -> Result<BinValue> {
        if op == Op::Set {
            let shape = self.shape_for(cur, class, name, lit)?;
            return self.coerce(lit, &shape);
        }
        let container = cur.ok_or_else(|| anyhow!("container absent"))?;
        match op {
            Op::Remove => self.remove_from(container, lit),
            _ => self.add_to(container, lit),
        }
    }

    /// Remove what `lit` names, one item or a list: items of a list by value (structs by index), pairs of a
    /// map by key.
    fn remove_from(&mut self, container: &BinValue, lit: &YVal) -> Result<BinValue> {
        let lits: Vec<&YVal> = if let Some(seq) = lit.as_sequence() { seq.iter().collect() } else { vec![lit] };
        let shape = Shape::of(container);
        match container {
            BinValue::List(kind, item_kind @ (KIND_POINTER | KIND_EMBED), items) => {
                let mut dropped = HashSet::new();
                for x in lits {
                    let i = yaml_as_i128(x)? as usize;
                    if i >= items.len() {
                        bail!("remove index out of range");
                    }
                    dropped.insert(i);
                }
                let kept = items.iter().enumerate().filter(|(i, _)| !dropped.contains(i)).map(|(_, v)| v.clone());
                Ok(BinValue::List(*kind, *item_kind, kept.collect()))
            }
            BinValue::List(kind, item_kind, items) => {
                let mut kept = items.clone();
                let item = shape.item_shape();
                for x in lits {
                    let v = self.coerce(x, &item)?;
                    let before = kept.len();
                    kept.retain(|it| it != &v);
                    if kept.len() == before {
                        bail!("remove item unmatched");
                    }
                }
                Ok(BinValue::List(*kind, *item_kind, kept))
            }
            BinValue::Map(kk, vk, pairs) => {
                let mut kept = pairs.clone();
                for x in lits {
                    let k = key_value(&yaml_key_str(x), *kk, shape.key_width)?;
                    let before = kept.len();
                    kept.retain(|(pk, _)| pk != &k);
                    if kept.len() == before {
                        bail!("remove map key unmatched");
                    }
                }
                Ok(BinValue::Map(*kk, *vk, kept))
            }
            _ => bail!("sign on scalar"),
        }
    }

    /// Append to a list, or set pairs of a map: `lit` is one item, a list of them, a mapping, or a `ref` to
    /// a container of the same kind.
    fn add_to(&mut self, container: &BinValue, lit: &YVal) -> Result<BinValue> {
        let shape = Shape::of(container);
        match container {
            BinValue::List(kind, item_kind, items) => {
                let mut items = items.clone();
                if ref_of(lit).is_some() {
                    if let BinValue::List(_, _, more) = self.coerce(lit, &shape)? {
                        items.extend(more);
                    }
                } else {
                    let item = shape.item_shape();
                    for x in lit.as_sequence().map_or(std::slice::from_ref(lit), Vec::as_slice) {
                        items.push(self.coerce(x, &item)?);
                    }
                }
                Ok(BinValue::List(*kind, *item_kind, items))
            }
            BinValue::Map(kk, vk, pairs) => {
                let mut pairs = pairs.clone();
                let more = if ref_of(lit).is_some() {
                    match self.coerce(lit, &shape)? {
                        BinValue::Map(_, _, p) => p,
                        _ => bail!("ref not a map"),
                    }
                } else if let Some(m) = lit.as_mapping() {
                    self.coerce_pairs(m, *kk, &shape)?
                } else {
                    bail!("map addition must be mapping");
                };
                for (k, v) in more {
                    match pairs.iter_mut().find(|(pk, _)| pk == &k) {
                        Some(pair) => pair.1 = v,
                        None => pairs.push((k, v)),
                    }
                }
                Ok(BinValue::Map(*kk, *vk, pairs))
            }
            _ => bail!("sign on scalar"),
        }
    }

    /// The edited BIN.
    pub(super) fn finish(mut self) -> Result<(Vec<u8>, GameDataReport)> {
        for (h, obj) in self.decoded {
            if let Some(&i) = self.index.get(&h) {
                self.pb.objects[i] = encode_object(&obj)?;
            }
        }
        let dropped = self.dropped;
        let all = self.pb.classes.into_iter().zip(self.pb.objects).enumerate();
        (self.pb.classes, self.pb.objects) = all.filter(|(i, _)| !dropped.contains(i)).map(|(_, pair)| pair).unzip();
        Ok((self.pb.to_bytes(), self.report))
    }
}

/// One-line, length-limited rendering of a YAML value for error messages.
fn short_yaml(v: &YVal) -> String {
    let s = serde_yaml::to_string(v).unwrap_or_default().replace('\n', " ");
    let s = s.trim();
    if s.chars().count() > 80 {
        format!("{}...", s.chars().take(80).collect::<String>())
    } else {
        s.to_string()
    }
}

/// Point the properties of a clone that name its source (by path, or by a hash of the path) at the clone.
fn rewrite_own_path(obj: &mut BinObject, src: &str, src_h: u32, name: &str, h: u32) {
    let as_paths = fixed_hex(src, 8).is_none() && fixed_hex(name, 8).is_none();
    let (src_low, name_low) = (src.to_ascii_lowercase(), name.to_ascii_lowercase());
    for f in &mut obj.fields {
        match &mut f.value {
            BinValue::Hash(b) if b.len() == 4 => {
                if u32_at(b, 0) == src_h {
                    b.copy_from_slice(&h.to_le_bytes());
                }
            }
            BinValue::Hash(b) if as_paths && b.len() == 8 => {
                if u64_at(b, 0) == xxh3_64(src_low.as_bytes()) {
                    b.copy_from_slice(&xxh3_64(name_low.as_bytes()).to_le_bytes());
                }
            }
            BinValue::String(b) if as_paths => {
                if String::from_utf8_lossy(b).to_ascii_lowercase() == src_low {
                    *b = name.as_bytes().to_vec();
                }
            }
            _ => {}
        }
    }
}
