//! A document whose `entries:` name objects the game no longer has.

use super::*;
use std::collections::BTreeSet;

/// Where the objects are that no BIN has under the name a document gives them: their path hash now, or `None`
/// for one that is gone.
pub(crate) type Moved = HashMap<String, Option<u32>>;

/// The objects the `entries:` modules of `doc` change, and those they read (`ref`).
pub(crate) fn entry_names(doc: &YVal) -> BTreeSet<String> {
    fn read_by(value: &YVal, out: &mut BTreeSet<String>) {
        if let Some((name, _)) = ref_of(value).and_then(|r| r.split_once(':')) {
            out.insert(name.to_string());
        }
        value.as_sequence().into_iter().flatten().for_each(|v| read_by(v, out));
        value.as_mapping().into_iter().flatten().for_each(|(_, v)| read_by(v, out));
    }
    let mut out = BTreeSet::new();
    let modules = doc.get("modules").and_then(YVal::as_sequence).into_iter().flatten();
    for (name, edits) in modules.filter_map(|m| m.get("entries")?.as_mapping()).flatten() {
        out.insert(yaml_key_str(name));
        read_by(edits, &mut out);
    }
    out
}

/// Name the objects of `moved` as the game does now in the `entries:` modules of `doc`, and take out what
/// needs one that is gone: how many objects have another name, and how many edits were taken out.
pub(crate) fn follow_entries(doc: &mut YVal, moved: &Moved) -> (usize, usize) {
    let named = entry_names(doc);
    let mut walk = Follow {
        moved,
        edited: named.iter().filter(|n| !moved.contains_key(*n)).map(|n| (entry_hash(n), n.clone())).collect(),
        found: BTreeSet::new(),
        lost: 0,
    };
    let Some(modules) = doc.get_mut("modules").and_then(YVal::as_sequence_mut) else { return (0, 0) };
    modules.retain_mut(|module| {
        let Some(entries) = module.get_mut("entries").and_then(YVal::as_mapping_mut) else { return true };
        let was_empty = entries.is_empty();
        for (name, edits) in std::mem::take(entries) {
            if let Some((name, edits)) = walk.entry(name, edits) {
                entries.insert(name, edits);
            }
        }
        was_empty || !entries.is_empty()
    });
    (walk.found.len(), walk.lost)
}

struct Follow<'m> {
    moved: &'m Moved,
    /// The objects the document edits, and what it calls them.
    edited: HashMap<u32, String>,
    /// Names that were replaced.
    found: BTreeSet<String>,
    /// Edits taken out.
    lost: usize,
}

impl Follow<'_> {
    fn entry(&mut self, name: YVal, edits: YVal) -> Option<(YVal, YVal)> {
        let text = yaml_key_str(&name);
        let name = match self.moved.get(&text) {
            None => name,
            Some(None) => {
                self.lost += 1;
                return None;
            }
            // Under its present name too, for whichever patch is installed: those edits stay.
            Some(Some(now)) if self.edited.entry(*now).or_insert_with(|| text.clone()) != &text => return None,
            Some(Some(now)) => {
                self.found.insert(text);
                YVal::from(format!("0x{now:08x}"))
            }
        };
        self.edits(edits).map(|edits| (name, edits))
    }

    /// `edits` without those that read an object that is gone; nothing when none is left.
    fn edits(&mut self, edits: YVal) -> Option<YVal> {
        let is_nested =
            edits.as_mapping().is_some_and(|m| !m.is_empty()) && is_pin(&edits).is_none() && ref_of(&edits).is_none();
        if !is_nested {
            let value = self.value(edits);
            self.lost += value.is_none() as usize;
            return value;
        }
        let YVal::Mapping(of) = edits else { unreachable!() };
        let left: Mapping = of.into_iter().filter_map(|(k, v)| Some((k, self.edits(v)?))).collect();
        (!left.is_empty()).then_some(YVal::Mapping(left))
    }

    /// `value` with the present names of the objects it reads, if they are all there.
    fn value(&mut self, value: YVal) -> Option<YVal> {
        if let Some((name, path)) = ref_of(&value).and_then(|r| r.split_once(':')) {
            let Some(now) = self.moved.get(name) else { return Some(value) };
            let present = format!("0x{:08x}:{path}", (*now)?);
            self.found.insert(name.to_string());
            return Some(YVal::Mapping(Mapping::from_iter([(YVal::from("ref"), YVal::from(present))])));
        }
        Some(match value {
            YVal::Sequence(items) => YVal::Sequence(items.into_iter().map(|v| self.value(v)).collect::<Option<_>>()?),
            YVal::Mapping(of) => {
                YVal::Mapping(of.into_iter().map(|(k, v)| Some((k, self.value(v)?))).collect::<Option<_>>()?)
            }
            other => other,
        })
    }
}
