//! Several mods installed as one: mods that change different things about the same stock files
//! ([`clash::Beside::Joined`](super::clash::Beside)).
//!
//! A retexture that has to move its textures rewrites the BINs that name them, and a mod that edits one of
//! those BINs does not leave it as it is: apart, both would write it. Together they are one mod like any
//! other, planned and checked as one, which is made again from the mod files each time.

use super::open::UNREADABLE;
use super::ModDescriptor;
use crate::formats::gamedata::join_game_data;
use crate::formats::mod_reader::{load_mod, LoadedMod, ModEntry};
use crate::formats::propbin::texture_path_variants;
use crate::formats::wad::path_hash;
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::collections::HashMap;

/// Whether a mod works without the file: a picture.
pub(super) fn is_picture(data: &[u8]) -> bool {
    data.starts_with(b"TEX\0") || data.starts_with(b"DDS ")
}

/// The path hashes a picture is found under: its own first, then that of the game's other format.
pub(super) fn picture_hashes(e: &ModEntry) -> Vec<u64> {
    let mut out = vec![e.path_hash];
    if let Some(path) = &e.path_hint {
        out.extend(texture_path_variants(path).iter().map(|p| path_hash(p)).filter(|h| *h != e.path_hash));
    }
    out
}

/// The mod of `desc`, on top of those it is installed with, and the files that are its own or theirs: how
/// many, and their size.
pub(super) fn read(desc: &ModDescriptor) -> Result<(LoadedMod, (usize, u64))> {
    let paths: Vec<_> = desc.files().collect();
    let mut mods: Vec<LoadedMod> =
        paths.into_par_iter().map(|p| load_mod(p).context(UNREADABLE)).collect::<Result<_>>()?;
    let files = |m: &LoadedMod| (m.entries.len(), m.entries.iter().map(|e| e.data.len() as u64).sum::<u64>());
    let before: Vec<(usize, u64)> = mods.iter().map(files).collect();
    for m in &mut mods {
        m.entries.retain(|e| desc.without.binary_search(&e.path_hash).is_err());
    }
    let all = before.iter().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    Ok((if mods.len() == 1 { mods.remove(0) } else { join(mods, &before)? }, all))
}

/// Whether a mod of the files `all` that leaves the files `lost` to newer mods is still what it was: at most a
/// quarter of it is gone, by number and by size.
pub(super) fn is_whole_enough(lost: (usize, u64), all: (usize, u64)) -> bool {
    lost.0 * 4 <= all.0 && lost.1 * 4 <= all.1
}

/// `mods`, the newest first, as one. Of a picture several have, the newest one's is taken. Refused when two
/// of them have different versions of another file, set the same property to different values, or little is
/// left of one. `files`: the files each had at first (number and size).
fn join(mods: Vec<LoadedMod>, files: &[(usize, u64)]) -> Result<LoadedMod> {
    let mut mods = mods.into_iter();
    let mut out = mods.next().expect("at least one mod");
    // The document of the oldest comes first: later edits apply on top.
    let mut edits: Vec<String> = out.game_data_yaml.take().into_iter().collect();
    let mut names = vec![out.meta.name.clone()];
    let mut taken: HashMap<(String, u64), usize> = HashMap::new();
    take(&out.entries, 0, &mut taken);
    for (m, &all) in mods.zip(&files[1..]) {
        let first = out.entries.len();
        let (mut number, mut size) = (all.0 - m.entries.len(), all.1);
        for e in m.entries {
            size -= e.data.len() as u64;
            let Some(&newer) = taken.get(&(e.wad.clone(), e.path_hash)) else {
                out.entries.push(e);
                continue;
            };
            if out.entries[newer].data == e.data {
                continue;
            }
            if !is_picture(&e.data) {
                let file = e.path_hint.unwrap_or_else(|| format!("{:016x}", e.path_hash));
                bail!("'{}' and '{}' both bring their own {file}", names.join("', '"), m.meta.name);
            }
            number += 1;
            size += e.data.len() as u64;
        }
        if !is_whole_enough((number, size), all) {
            bail!("little would be left of '{}' under '{}'", m.meta.name, names.join("', '"));
        }
        let (_, added) = out.entries.split_at(first);
        take(added, first, &mut taken);
        edits.extend(m.game_data_yaml);
        out.archive_size += m.archive_size;
        out.ignored_files.extend(m.ignored_files);
        names.push(m.meta.name);
    }
    edits.reverse();
    out.game_data_yaml = match edits.len() {
        0 | 1 => edits.pop(),
        _ => Some(join_game_data(&edits)?),
    };
    out.meta.name = names.join(" + ");
    out.thumbnail = None;
    Ok(out)
}

/// Note in `taken` what the files `entries` take the place of, by WAD and path hash: `first` is the index of
/// the first of them.
fn take(entries: &[ModEntry], first: usize, taken: &mut HashMap<(String, u64), usize>) {
    for (i, e) in entries.iter().enumerate() {
        let hashes = if is_picture(&e.data) { picture_hashes(e) } else { vec![e.path_hash] };
        for h in hashes {
            taken.entry((e.wad.clone(), h)).or_insert(first + i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planning::overrides::test_support::noise;
    use crate::planning::test_support::{entry, loaded_mod};

    const UI: &str = "ui.wad.client";
    const MAP: &str = "map11.wad.client";

    fn picture(len: usize, seed: u32) -> Vec<u8> {
        noise(b"DDS ", len, seed)
    }

    fn a_mod(name: &str, files: &[(&str, &str, Vec<u8>)], yaml: Option<&str>) -> LoadedMod {
        let mut m = loaded_mod(files.iter().map(|(wad, path, data)| entry(wad, path, true, data.clone())).collect());
        m.meta.name = name.into();
        m.game_data_yaml = yaml.map(str::to_string);
        m
    }

    /// [`join`] of mods that go without nothing.
    fn join_whole(mods: &[&LoadedMod]) -> Result<LoadedMod> {
        let size = |m: &LoadedMod| m.entries.iter().map(|e| e.data.len() as u64).sum();
        let files: Vec<(usize, u64)> = mods.iter().map(|m| (m.entries.len(), size(m))).collect();
        join(mods.iter().map(|m| (*m).clone()).collect(), &files)
    }

    /// Of a picture both have the newer one's is taken, whatever format each has it in; everything else of
    /// both is there once.
    #[test]
    fn the_newest_picture_is_taken() {
        let bin = noise(b"PROP", 50, 1);
        let new = a_mod("new", &[(UI, "a/x.dds", picture(90, 1)), (UI, "a/same.bin", bin.clone())], None);
        let old = a_mod(
            "old",
            &[
                (UI, "a/x.tex", noise(b"TEX\0", 80, 2)),
                (UI, "a/same.bin", bin.clone()),
                (UI, "a/y.dds", picture(200, 3)),
                (UI, "a/z.dds", picture(200, 4)),
                // Of another WAD: not the same file.
                (MAP, "a/x.dds", picture(200, 5)),
            ],
            None,
        );
        let m = join_whole(&[&new, &old]).unwrap();
        let files: Vec<(&str, &str)> =
            m.entries.iter().map(|e| (e.wad.as_str(), e.path_hint.as_deref().unwrap())).collect();
        assert_eq!(files, [(UI, "a/x.dds"), (UI, "a/same.bin"), (UI, "a/y.dds"), (UI, "a/z.dds"), (MAP, "a/x.dds")]);
        assert!(m.entries[0].data == new.entries[0].data && m.entries[4].data == old.entries[4].data);
        assert_eq!((m.meta.name.as_str(), m.game_data_yaml), ("new + old", None));
        // Under two mods, the newest of all has the picture.
        let newest = a_mod("newest", &[(UI, "a/x.tex", noise(b"TEX\0", 70, 9))], None);
        let m = join_whole(&[&newest, &a_mod("new", &[(UI, "a/n.dds", picture(9, 1))], None), &old]).unwrap();
        assert!(m.entries[0].data == newest.entries[0].data && m.entries.len() == 6);
    }

    /// Nothing is joined that would not be there afterwards.
    #[test]
    fn a_mod_that_would_lose_too_much_is_not_joined() {
        let refused = |new: &LoadedMod, old: &LoadedMod| join_whole(&[new, old]).unwrap_err().to_string();
        let new = a_mod("new", &[(UI, "a/x.dds", picture(90, 1)), (UI, "a/b.bin", noise(b"PROP", 50, 1))], None);
        let bin = a_mod("old", &[(UI, "a/b.bin", noise(b"PROP", 50, 2))], None);
        assert_eq!(refused(&new, &bin), "'new' and 'old' both bring their own a/b.bin");
        let rest = |n: u32| (0..n).map(|i| (UI, ["a/1.dds", "a/2.dds", "a/3.dds"][i as usize], picture(100, 10 + i)));
        let old = |n: u32, len: usize| {
            a_mod("old", &rest(n).chain([(UI, "a/x.dds", picture(len, 2))]).collect::<Vec<_>>(), None)
        };
        assert!(join_whole(&[&new, &old(3, 100)]).is_ok());
        for (few_or_large, why) in [(old(2, 100), "a third by number"), (old(3, 101), "more than a quarter by size")] {
            assert_eq!(refused(&new, &few_or_large), "little would be left of 'old' under 'new'", "{why}");
        }
        // What it goes without already counts too.
        let mut less = old(3, 100);
        less.entries.remove(0);
        assert!(join(vec![new, less], &[(2, 140), (4, 400)]).is_err());
    }

    /// The edits of the older mod come first; two that change the same thing are no mod together.
    #[test]
    fn the_edits_are_joined_oldest_first() {
        let yaml = |v: u32, field: &str| format!("modules:\n- target: data/{v}.bin\n  Obj: {{{field}: {v}}}\n");
        let of = |name: &str, yaml: &str| a_mod(name, &[], Some(yaml));
        let (new, old) = (of("new", &yaml(1, "mValue")), of("old", &yaml(2, "mValue")));
        let joined = join_whole(&[&new, &a_mod("none", &[], None), &old]).unwrap().game_data_yaml.unwrap();
        assert!(joined.find("data/2.bin").unwrap() < joined.find("data/1.bin").unwrap(), "{joined}");
        // Only one of them has any: it stays as it is.
        let one = join_whole(&[&a_mod("none", &[], None), &old]).unwrap();
        assert_eq!(one.game_data_yaml, old.game_data_yaml);
        let other = of("other", "modules:\n- target: data/2.bin\n  Obj: {mValue: 3}\n");
        assert!(join_whole(&[&other, &old]).unwrap_err().to_string().contains("'Obj' of data/2.bin"));
    }
}
