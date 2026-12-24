//! Pre-write self-check, shared by the appliers: after an applier has built its containers and its
//! rewritten BINs, and before anything is written (dry runs too), every path a BIN it writes names
//! is resolved in the final mounted set: the install with this part's containers over the mounts
//! they replace and its stock writes in place. A name is dangling when it no longer resolves
//! although it did before the apply (outside the mounts this part replaces, whose loss is reported
//! by their own warning) or although this part placed it (a synthesized path, a moved mod file);
//! a name of a moved mod file that still resolves to its stock copy is stale (the rewrite missed
//! it: the game would load the original). A name that resolves to an entry this part writes must
//! decode as the type its extension promises (textures as `TEX` or `DDS`), unless it is empty: only a
//! file the mod itself ships that way is. Any failure is an internal error: the apply is refused and the
//! names printed.
//!
//! Names that were already dangling in the stock game or in the mod (stale links the appliers
//! warn about) are not this part's doing and are not checked.

use crate::formats::propbin::{decode_object, BinValue, PropBin, KIND_FILE};
use crate::formats::wad::Toc;
use crate::game::index::{path_key_bytes, texture_twin, GameIndex};
use anyhow::{bail, Result};
use std::collections::{HashMap, HashSet};
use xxhash_rust::xxh64::xxh64;

/// The final mounted set of one part, as far as the check needs it.
pub struct FinalSet<'a> {
    /// The install (stock content, other active mods' containers as mounted).
    pub index: &'a GameIndex,
    /// Mounts this part replaces with its containers (Game-relative).
    pub replaced: Vec<String>,
    /// TOCs of this part's containers (their own entries stay mounted next to the slots it fills).
    pub containers: Vec<&'a Toc>,
    /// What every entry this part writes will hold (decoded, before slot preparation), by path
    /// hash: container slots by slot hash, stock writes by path hash and every alias of their
    /// chunk.
    pub written: HashMap<u64, &'a [u8]>,
    /// Hashes of mod files this part placed elsewhere than their own path (relocated), with every
    /// spelling a BIN may use: a written BIN must not name them any more.
    pub moved: HashSet<u64>,
    /// Synthesized paths this part's BINs use (slot hashes): they must resolve.
    pub synthesized: HashSet<u64>,
}

/// What a BIN names exactly: `(hash, lowercase path when it is a string)`.
pub(crate) fn names(bin: &[u8]) -> Result<Vec<(u64, Option<String>)>> {
    fn walk(v: &BinValue, out: &mut Vec<(u64, Option<String>)>) {
        match v {
            BinValue::String(b) if b.iter().any(|&c| c == b'/' || c == b'\\') => {
                let n = path_key_bytes(b);
                out.push((xxh64(&n, 0), Some(String::from_utf8_lossy(&n).into_owned())));
            }
            BinValue::Fixed(KIND_FILE, b) if b.len() == 8 => {
                out.push((u64::from_le_bytes(b[..8].try_into().unwrap()), None))
            }
            BinValue::List(_, _, items) => items.iter().for_each(|i| walk(i, out)),
            BinValue::Option(_, Some(i)) => walk(i, out),
            BinValue::Map(_, _, pairs) => pairs.iter().for_each(|(k, x)| {
                walk(k, out);
                walk(x, out);
            }),
            BinValue::Struct(_, Some(st)) => st.fields.iter().for_each(|f| walk(&f.value, out)),
            _ => {}
        }
    }
    let pb = PropBin::parse(bin)?;
    let mut out = Vec::new();
    for d in &pb.dependencies {
        let n = path_key_bytes(d);
        out.push((xxh64(&n, 0), Some(String::from_utf8_lossy(&n).into_owned())));
    }
    for (i, blob) in pb.objects.iter().enumerate() {
        decode_object(pb.classes[i], blob)?.fields.iter().for_each(|f| walk(&f.value, &mut out));
    }
    for p in &pb.patches {
        walk(&p.decode()?.1, &mut out);
    }
    Ok(out)
}

/// True when `data` decodes as the type the extension of `path` promises (unknown extensions:
/// anything).
fn decodes_as(path: &str, data: &[u8]) -> bool {
    let ext = path.rsplit('.').next().unwrap_or("");
    let head = |m: &[u8]| data.starts_with(m);
    match ext {
        "tex" | "dds" => head(b"TEX\0") || head(b"DDS "),
        "bin" => head(b"PROP") || head(b"PTCH"),
        "skn" => head(&[0x33, 0x22, 0x11, 0x00]),
        "skl" => head(b"r3d2sklt") || data.get(4..8) == Some(&[0xC3, 0x4F, 0xFD, 0x22][..]),
        "anm" => head(b"r3d2anmd") || head(b"r3d2canm"),
        "scb" => head(b"r3d2Mesh"),
        "bnk" => head(b"BKHD"),
        "wpk" => head(b"r3d2"),
        "mapgeo" => head(b"OEGM"),
        _ => true,
    }
}

impl FinalSet<'_> {
    fn resolves(&self, h: u64, replaced: &[&str]) -> bool {
        self.written.contains_key(&h)
            || self.containers.iter().any(|t| t.contains(h))
            || !self.index.owners_of_excluding(h, replaced).is_empty()
    }

    /// Check every BIN of `bins` (`(label, decoded content)`, as written before slot preparation).
    pub fn check(&self, bins: &[(String, &[u8])]) -> Result<()> {
        let replaced: Vec<&str> = self.replaced.iter().map(String::as_str).collect();
        let mut problems: Vec<String> = Vec::new();
        let mut seen: HashSet<(usize, u64)> = HashSet::new();
        for (bi, (label, bin)) in bins.iter().enumerate() {
            let named = match names(bin) {
                Ok(n) => n,
                Err(e) => {
                    problems.push(format!("{label}: the BIN this part writes cannot be read back ({e:#})"));
                    continue;
                }
            };
            for (h, path) in named {
                if !seen.insert((bi, h)) {
                    continue;
                }
                let show = || path.clone().unwrap_or_else(|| format!("{h:016x}"));
                // A texture named by one spelling resolves through either.
                let alt = path.as_deref().and_then(texture_twin).map(|t| xxh64(t.as_bytes(), 0));
                let found = [Some(h), alt].into_iter().flatten().find(|&k| self.resolves(k, &replaced));
                match found {
                    None => {
                        let before = [Some(h), alt].into_iter().flatten().any(|k| {
                            !self.index.owners_of(k).iter().all(|o| replaced.iter().any(|r| r.eq_ignore_ascii_case(o)))
                        });
                        let ours = self.synthesized.contains(&h) || self.moved.contains(&h);
                        if before || ours {
                            problems.push(format!("{label}: names {} which resolves to nothing once applied", show()));
                        }
                    }
                    Some(k) => {
                        if self.moved.contains(&k) && !self.written.contains_key(&k) {
                            problems.push(format!(
                                "{label}: still names {} which this part moved: the game would load the original",
                                show()
                            ));
                        } else if let (Some(p), Some(data)) = (path.as_deref(), self.written.get(&k)) {
                            if !data.is_empty() && !decodes_as(p, data) {
                                problems.push(format!(
                                    "{label}: names {p}, whose new content does not decode as .{} (starts with {:02x?})",
                                    p.rsplit('.').next().unwrap_or(""),
                                    &data[..data.len().min(8)]
                                ));
                            }
                        }
                    }
                }
            }
        }
        if !problems.is_empty() {
            let more =
                if problems.len() > 20 { format!("\n  ... and {} more", problems.len() - 20) } else { String::new() };
            bail!(
                "UNHANDLED: internal self-check failed before writing anything ({} dangling or wrong reference(s)):\n  - {}{more}",
                problems.len(),
                problems[..problems.len().min(20)].join("\n  - ")
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::propbin::build_stub_bin;
    use crate::formats::wad;
    use crate::planning::overrides::test_support::{bin_with_refs, fake_install, noise, tmp_root};

    #[test]
    fn dangling_stale_and_wrong_type_references_fail() {
        let root = tmp_root("selfcheck");
        let (tex, other) = ("assets/ux/a/icon.tex", "assets/ux/a/frame.dds");
        let banner = "assets/ux/endofgame/victory.tex";
        fake_install(
            &root,
            &[
                (
                    "DATA/FINAL/UI.wad.client",
                    vec![(tex, 3, noise(b"TEX\0", 500, 1)), (other, 3, noise(b"DDS ", 500, 2))],
                ),
                ("DATA/FINAL/UI.fr_FR.wad.client", vec![(banner, 3, noise(b"TEX\0", 500, 3))]),
            ],
        );
        let gi = GameIndex::build(&root).unwrap();
        let synth = "assets/magnolia/x/abc.tex";
        let sh = wad::path_hash(synth);
        let good = noise(b"DDS ", 900, 4);
        let bad = noise(b"BKHD", 900, 5);
        let set = |written: HashMap<u64, &'static [u8]>| FinalSet {
            index: &gi,
            replaced: vec!["DATA/FINAL/UI.fr_FR.wad.client".into()],
            containers: Vec::new(),
            written,
            moved: [wad::path_hash(tex)].into_iter().collect(),
            synthesized: [sh].into_iter().collect(),
        };
        let good: &'static [u8] = Box::leak(good.into_boxed_slice());
        let bad: &'static [u8] = Box::leak(bad.into_boxed_slice());
        // Rewritten BIN naming the synthesized slot (a texture), a stock file and the banner of the
        // replaced mount: fine.
        let ok_bin = bin_with_refs(&[synth, other, banner], true);
        set([(sh, good)].into_iter().collect()).check(&[("ok".into(), &ok_bin)]).unwrap();
        // The synthesized slot is not written: dangling.
        let e = set(HashMap::new()).check(&[("dangling".into(), &ok_bin)]).unwrap_err().to_string();
        assert!(e.contains("resolves to nothing") && e.contains(synth), "{e}");
        // The slot holds something that is not a texture.
        let e = set([(sh, bad)].into_iter().collect()).check(&[("type".into(), &ok_bin)]).unwrap_err().to_string();
        assert!(e.contains("does not decode as .tex"), "{e}");
        // A file the mod ships empty is left as its author made it.
        set([(sh, &[][..])].into_iter().collect()).check(&[("empty".into(), &ok_bin)]).unwrap();
        // A rewrite that missed the moved file (by string or by FILE hash): stale.
        for as_string in [true, false] {
            let stale = bin_with_refs(&[tex], as_string);
            let e = set(HashMap::new()).check(&[("stale".into(), &stale)]).unwrap_err().to_string();
            assert!(e.contains("still names"), "{e}");
        }
        // A stub links its hosted BIN through a synthesized .bin path.
        let link = "data/magnolia/x/host.bin";
        let stub = build_stub_bin(link);
        let host = bin_with_refs(&[other], true);
        let host: &'static [u8] = Box::leak(host.into_boxed_slice());
        let mut s = set([(wad::path_hash(link), host)].into_iter().collect());
        s.synthesized.insert(wad::path_hash(link));
        s.check(&[("stub".into(), &stub)]).unwrap();
        // Names dangling before the apply are not this part's doing.
        let old = bin_with_refs(&["assets/ux/a/removed_long_ago.tex"], true);
        set(HashMap::new()).check(&[("old".into(), &old)]).unwrap();
        std::fs::remove_dir_all(&root).ok();
    }
}
