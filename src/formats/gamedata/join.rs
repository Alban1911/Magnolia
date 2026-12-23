//! Several `game_data.yaml` documents as one.

use super::edits::{split_sign, Op, LINK_KEYS};
use super::*;

/// One edit, as far as telling whether two of them go together needs it.
struct Touch<'y> {
    /// Index of its document.
    doc: usize,
    op: Op,
    /// Names and subscripts down to what it changes; empty for the whole object.
    path: Vec<String>,
    value: &'y YVal,
}

/// The edits of some documents, by what they are about.
#[derive(Default)]
struct Touches<'y> {
    /// By target BIN and object.
    objects: HashMap<(u64, u32), Vec<Touch<'y>>>,
    /// By target BIN and (lowercase) dependency: whether it is added or removed.
    links: HashMap<(u64, String), bool>,
}

/// The document that does what `documents` do, the first one's edits first. Refused when two of them change
/// the same thing in different ways.
pub fn join_game_data(documents: &[String]) -> Result<String> {
    let mut modules: Vec<YVal> = Vec::new();
    let mut parsed: Vec<Vec<GameDataModule>> = Vec::with_capacity(documents.len());
    for text in documents {
        parsed.push(parse_game_data_yaml(text)?);
        let doc: YVal = serde_yaml::from_str(text)?;
        modules.extend(doc.get("modules").and_then(YVal::as_sequence).into_iter().flatten().cloned());
    }
    let mut seen = Touches::default();
    for (doc, m) in parsed.iter().enumerate().flat_map(|(d, ms)| ms.iter().map(move |m| (d, m))) {
        for batch in &m.edits {
            seen.add_batch(doc, m, batch)?;
        }
    }
    let joined = serde_yaml::to_string(&Mapping::from_iter([(YVal::from("modules"), YVal::Sequence(modules))]))?;
    let same = |a: &GameDataModule, b: &GameDataModule| a.target_hash == b.target_hash && a.edits == b.edits;
    let back = parse_game_data_yaml(&joined)?;
    let all: Vec<&GameDataModule> = parsed.iter().flatten().collect();
    if back.len() != all.len() || !back.iter().zip(all).all(|(a, b)| same(a, b)) {
        bail!("internal error: joining the game_data.yaml documents changed them");
    }
    Ok(joined)
}

impl<'y> Touches<'y> {
    fn add_batch(&mut self, doc: usize, m: &GameDataModule, batch: &'y YVal) -> Result<()> {
        // What is no mapping is refused when it is applied.
        for (k, v) in batch.as_mapping().into_iter().flatten() {
            let key = yaml_key_str(k);
            if LINK_KEYS.contains(&key.as_str()) {
                self.add_links(m, &key, v)?;
            } else if key == "objects" {
                for (name, body) in v.as_mapping().into_iter().flatten() {
                    self.add(m, &yaml_key_str(name), Touch { doc, op: Op::Set, path: Vec::new(), value: body })?;
                }
            } else {
                self.add_entry(doc, m, &key, &[], v)?;
            }
        }
        Ok(())
    }

    fn add_links(&mut self, m: &GameDataModule, key: &str, links: &YVal) -> Result<()> {
        let added = key != "-links";
        let one = std::slice::from_ref(links);
        for link in links.as_sequence().map_or(one, |s| s.as_slice()) {
            let link = yaml_key_str(link).to_ascii_lowercase();
            if self.links.insert((m.target_hash, link.clone()), added).is_some_and(|before| before != added) {
                bail!("both change the dependency {link} of {}", m.target);
            }
        }
        Ok(())
    }

    /// The edits `body` makes to the object `name`, below `prefix`.
    fn add_entry(
        &mut self,
        doc: usize,
        m: &GameDataModule,
        name: &str,
        prefix: &[String],
        body: &'y YVal,
    ) -> Result<()> {
        for (k, v) in body.as_mapping().into_iter().flatten() {
            let key = yaml_key_str(k);
            if prefix.is_empty() && LINK_KEYS.contains(&key.as_str()) {
                self.add_links(m, &key, v)?;
                continue;
            }
            let (op, text) = split_sign(&key);
            let path = [prefix, &path_items(text)].concat();
            let nested = v.as_mapping().is_some_and(|m| !m.is_empty()) && is_pin(v).is_none() && ref_of(v).is_none();
            if op == Op::Set && nested {
                self.add_entry(doc, m, name, &path, v)?;
            } else {
                self.add(m, name, Touch { doc, op, path, value: v })?;
            }
        }
        Ok(())
    }

    fn add(&mut self, m: &GameDataModule, name: &str, t: Touch<'y>) -> Result<()> {
        let object = self.objects.entry((m.target_hash, entry_hash(name))).or_default();
        if object.iter().any(|o| o.doc != t.doc && o.clashes(&t)) {
            bail!("both change '{name}' of {} in different ways", m.target);
        }
        object.push(t);
        Ok(())
    }
}

impl Touch<'_> {
    /// Whether the two edits do not both take effect, whichever comes last.
    fn clashes(&self, other: &Touch) -> bool {
        let (short, long) = if self.path.len() <= other.path.len() { (self, other) } else { (other, self) };
        let n = short.path.len();
        if short.path[..] != long.path[..n] {
            return false;
        }
        if n < long.path.len() {
            // Something inside of what the other one changes: what is added leaves the rest as it was.
            return short.op != Op::Add || adds(short.value, &long.path[n]);
        }
        match (short.op, long.op) {
            (Op::Set, Op::Set) => short.value != long.value,
            (Op::Add, Op::Add) => add_the_same(short.value, long.value),
            _ => true,
        }
    }
}

/// The names and subscripts of a property path. One that cannot be read is refused when it is applied.
fn path_items(text: &str) -> Vec<String> {
    let Ok(segments) = parse_path(text) else { return vec![text.to_string()] };
    let mut out = Vec::new();
    for s in segments {
        out.push(format!("{:08x}", s.name));
        out.extend(s.subs.into_iter().map(|sub| match sub {
            Sub::Index(i) => format!("[{i}]"),
            Sub::Key(k) => format!("{{{k}}}"),
        }));
    }
    out
}

/// Whether adding `value` to a container may set its item `item` (`{key}`).
fn adds(value: &YVal, item: &str) -> bool {
    match value.as_mapping() {
        Some(_) if ref_of(value).is_some() => true,
        Some(pairs) => pairs.keys().any(|k| format!("{{{}}}", yaml_key_str(k)) == item),
        None => false,
    }
}

/// Whether `a` and `b`, added to one container, give an item twice or a key two values.
fn add_the_same(a: &YVal, b: &YVal) -> bool {
    if let (Some(x), Some(y)) = (a.as_mapping(), b.as_mapping()) {
        let unknown = ref_of(a).is_some() || ref_of(b).is_some();
        return unknown || x.iter().any(|(k, v)| y.get(k).is_some_and(|w| w != v));
    }
    let items = |v: &YVal| v.as_sequence().cloned().unwrap_or_else(|| vec![v.clone()]);
    let (x, y) = (items(a), items(b));
    x.iter().any(|v| y.contains(v))
}
