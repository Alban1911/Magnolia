//! Several `game_data.yaml` documents as one.

use super::edits::{split_sign, Op, LINK_KEYS};
use super::*;

/// One edit, as far as telling whether two of them go together needs it.
struct Touch<'y> {
    /// Index of its document.
    doc: usize,
    /// Target BIN hash when bound by `target:`; `None` for an `entries:` module (may apply to any
    /// BIN declaring the object).
    target: Option<u64>,
    op: Op,
    /// Names and subscripts down to what it changes; empty for the whole object.
    path: Vec<String>,
    value: &'y YVal,
}

/// One link edit, for clash detection across `target:` and `entries:` modules.
struct LinkTouch {
    doc: usize,
    target: Option<u64>,
    added: bool,
}

/// The edits of some documents, by what they are about.
#[derive(Default)]
struct Touches<'y> {
    /// By object hash (`u32`).
    objects: HashMap<u32, Vec<Touch<'y>>>,
    /// By (lowercase) dependency path.
    links: HashMap<String, Vec<LinkTouch>>,
}

/// The document that does what `documents` do, the first one's edits first. Refused when two of them change
/// the same thing in different ways.
pub fn join_game_data(documents: &[String]) -> Result<String> {
    let mut modules: Vec<YVal> = Vec::new();
    let mut parsed: Vec<Vec<ParsedGameDataModule>> = Vec::with_capacity(documents.len());
    for text in documents {
        parsed.push(parse_game_data_document(text)?);
        let doc = read_document(text)?;
        modules.extend(doc.get("modules").and_then(YVal::as_sequence).into_iter().flatten().cloned());
    }
    let mut seen = Touches::default();
    for (doc, m) in parsed.iter().enumerate().flat_map(|(d, ms)| ms.iter().map(move |m| (d, m))) {
        match m {
            ParsedGameDataModule::Target(m) => {
                for batch in &m.edits {
                    seen.add_batch(doc, Some(m.target_hash), &m.target, batch)?;
                }
            }
            ParsedGameDataModule::Entries(entries) => {
                for (name, body) in entries {
                    seen.add_entry(doc, None, "entries", name, &[], body)?;
                }
            }
        }
    }
    let joined = serde_yaml::to_string(&Mapping::from_iter([(YVal::from("modules"), YVal::Sequence(modules))]))?;
    let same = |a: &ParsedGameDataModule, b: &ParsedGameDataModule| match (a, b) {
        (ParsedGameDataModule::Target(a), ParsedGameDataModule::Target(b)) => {
            a.target_hash == b.target_hash && a.edits == b.edits
        }
        (ParsedGameDataModule::Entries(a), ParsedGameDataModule::Entries(b)) => a == b,
        _ => false,
    };
    let back = parse_game_data_document(&joined)?;
    let all: Vec<&ParsedGameDataModule> = parsed.iter().flatten().collect();
    if back.len() != all.len() || !back.iter().zip(all).all(|(a, b)| same(a, b)) {
        bail!("internal error: joining the game_data.yaml documents changed them");
    }
    Ok(joined)
}

fn targets_overlap(a: Option<u64>, b: Option<u64>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    }
}

impl<'y> Touches<'y> {
    fn add_batch(&mut self, doc: usize, target: Option<u64>, label: &str, batch: &'y YVal) -> Result<()> {
        // What is no mapping is refused when it is applied.
        for (k, v) in batch.as_mapping().into_iter().flatten() {
            let key = yaml_key_str(k);
            if LINK_KEYS.contains(&key.as_str()) {
                self.add_links(doc, target, label, &key, v)?;
            } else if key == "objects" {
                for (name, body) in v.as_mapping().into_iter().flatten() {
                    self.add(
                        label,
                        &yaml_key_str(name),
                        Touch { doc, target, op: Op::Set, path: Vec::new(), value: body },
                    )?;
                }
            } else {
                self.add_entry(doc, target, label, &key, &[], v)?;
            }
        }
        Ok(())
    }

    fn add_links(&mut self, doc: usize, target: Option<u64>, label: &str, key: &str, links: &YVal) -> Result<()> {
        let added = key != "-links";
        let one = std::slice::from_ref(links);
        for link in links.as_sequence().map_or(one, |s| s.as_slice()) {
            let link = yaml_key_str(link).to_ascii_lowercase();
            let list = self.links.entry(link.clone()).or_default();
            if list.iter().any(|o| o.doc != doc && o.added != added && targets_overlap(o.target, target)) {
                bail!("both change the dependency {link} of {label}");
            }
            list.push(LinkTouch { doc, target, added });
        }
        Ok(())
    }

    /// The edits `body` makes to the object `name`, below `prefix`.
    fn add_entry(
        &mut self,
        doc: usize,
        target: Option<u64>,
        label: &str,
        name: &str,
        prefix: &[String],
        body: &'y YVal,
    ) -> Result<()> {
        for (k, v) in body.as_mapping().into_iter().flatten() {
            let key = yaml_key_str(k);
            if prefix.is_empty() && LINK_KEYS.contains(&key.as_str()) {
                self.add_links(doc, target, label, &key, v)?;
                continue;
            }
            let (op, text) = split_sign(&key);
            let path = [prefix, &path_items(text)].concat();
            let nested = v.as_mapping().is_some_and(|m| !m.is_empty()) && is_pin(v).is_none() && ref_of(v).is_none();
            if op == Op::Set && nested {
                self.add_entry(doc, target, label, name, &path, v)?;
            } else {
                self.add(label, name, Touch { doc, target, op, path, value: v })?;
            }
        }
        Ok(())
    }

    fn add(&mut self, label: &str, name: &str, t: Touch<'y>) -> Result<()> {
        let object = self.objects.entry(entry_hash(name)).or_default();
        if object.iter().any(|o| o.doc != t.doc && targets_overlap(o.target, t.target) && o.clashes(&t)) {
            bail!("both change '{name}' of {label} in different ways");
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
