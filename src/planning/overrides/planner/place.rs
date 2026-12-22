//! What stays in its own stock slot.

use super::super::fits::{in_place_fit, resize_in_place, shrink_in_place};
use super::super::resolve::Resolved;
use super::super::{label_of, wad_file_name, FileKey, Placement, PlannedFile};
use super::Planner;
use crate::files::norm_path;
use crate::formats::wad;
use crate::game::index::Readers;
use crate::packing::fit::{NoFit, PayloadKind};
use anyhow::Result;
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use xxhash_rust::xxh3::xxh3_64;

/// Where a file goes and its bytes (a texture may be shrunk without loss for its slot).
type Placed<'a> = (Placement, Cow<'a, [u8]>);

impl<'a> Planner<'a, '_> {
    /// Add the mod's files to the plan, each over its own stock slot or to be relocated. Returns the
    /// stock entries they give other content (a file shipped as it is in the game changes too when
    /// another one stored with it is written).
    pub(super) fn place(&mut self, resolved: Vec<(usize, Resolved)>) -> Result<HashSet<FileKey>> {
        let placed: Vec<Option<Placed<'a>>> = {
            let stock = self.env.index.readers();
            resolved.par_iter().map(|(i, r)| self.place_one(self.inputs[*i].data, r, &stock)).collect()
        };
        let mut changed: HashSet<FileKey> = HashSet::new();
        // The input placed for each stock entry.
        let mut first: HashMap<FileKey, usize> = HashMap::new();
        for ((i, r), placed) in resolved.into_iter().zip(placed) {
            let inp = &self.inputs[i];
            let key = (norm_path(&r.wad_rel), r.path_hash);
            let label = label_of(&r.wad_rel, r.path.as_deref(), r.path_hash);
            if placed.is_some() {
                changed.insert(key.clone());
            }
            if let Some(other) = first.get(&key).map(|&k| &self.inputs[k]) {
                if other.data != inp.data {
                    self.plan.refuse(
                        label,
                        format!(
                            "two mod files with different content target this entry (the other one comes from {})",
                            other.wad
                        ),
                    );
                }
                continue;
            }
            let Some((placement, data)) = placed else { continue };
            first.insert(key, i);
            let aliases = match r.stock {
                Some(e) => self.env.index.chunk_aliases(&r.wad_rel, &e)?,
                None => Vec::new(),
            };
            self.plan.files.push(PlannedFile {
                label,
                wad_rel: r.wad_rel,
                path_hash: r.path_hash,
                path: r.path,
                content: if matches!(data, Cow::Owned(_)) { xxh3_64(&data) } else { self.content[i] },
                data,
                input: Some(i),
                kind: PayloadKind::detect(inp.data),
                placement,
                referrers: Vec::new(),
                stock_entry: r.stock,
                aliases,
                edited: false,
            });
        }
        Ok(changed)
    }

    /// `None`: `data` is what the stock entry holds, nothing to write.
    fn place_one(&self, data: &'a [u8], r: &Resolved, stock: &Readers) -> Option<Placed<'a>> {
        let Some(entry) = r.stock else {
            let why = format!("not present in stock {}", wad_file_name(&r.wad_rel));
            return Some((Placement::relocated(why), Cow::Borrowed(data)));
        };
        if stock.holds(&r.wad_rel, &entry, data) {
            return None;
        }
        let placement = if PayloadKind::detect(data) == PayloadKind::Prop {
            if entry.typ == wad::TYPE_ZSTD {
                Placement::AtStockSlot { entry }
            } else {
                Placement::relocated(format!(
                    "BIN whose stock slot is storage type {}, which cannot hold a PROP",
                    entry.typ
                ))
            }
        } else {
            match in_place_fit(data, &entry, true) {
                Ok(level) => Placement::InPlace { entry, level },
                Err(NoFit::UnsupportedSlotType(t)) => Placement::relocated(format!(
                    "its stock slot is storage type {t}{}, which cannot be rewritten in place",
                    if t == wad::TYPE_ZSTD_MULTI { " (subchunked zstd)" } else { "" }
                )),
                Err(why) => match shrink_in_place(self.env.index, &r.wad_rel, &entry, data) {
                    Some((shrunk, level)) => return Some((Placement::InPlace { entry, level }, Cow::Owned(shrunk))),
                    None => Placement::relocated(format!("does not fit its stock slot ({why})")),
                },
            }
        };
        Some((placement, Cow::Borrowed(data)))
    }

    /// Resize fallback ([`PlanEnv::allow_resize`](super::PlanEnv::allow_resize)): downscale oversized
    /// stock-slot textures so that a pack of thousands of them fits in place without needing as many
    /// container slots.
    pub(super) fn resize_textures(&mut self) {
        let candidates: Vec<usize> =
            (0..self.plan.files.len()).filter(|&j| self.plan.files[j].is_resizable()).collect();
        let resized: Vec<Option<(Vec<u8>, i32)>> = candidates
            .par_iter()
            .map(|&j| {
                let f = &self.plan.files[j];
                resize_in_place(self.env.index, &f.wad_rel, &f.stock_entry?, &f.data)
            })
            .collect();
        let mut count = 0usize;
        for (j, resized) in candidates.into_iter().zip(resized) {
            let f = &mut self.plan.files[j];
            let (Some((bytes, level)), Some(entry)) = (resized, f.stock_entry) else { continue };
            f.content = xxh3_64(&bytes);
            f.data = Cow::Owned(bytes);
            f.placement = Placement::InPlace { entry, level };
            count += 1;
        }
        if count > 0 {
            self.plan.warnings.push(format!(
                "{count} oversized texture(s) were resized to match their stock slot size so they fit in place"
            ));
        }
    }

    /// Stock chunks shared by several paths (Riot stores identical files once): writing one slot
    /// changes every path stored there. Several mod files on one written chunk are written once when
    /// identical. Different ones all move into the container (the chunk is then not written) when
    /// BINs load them; refused otherwise, and for BINs (one stub cannot point at two files).
    ///
    /// Returns the files that move for this reason alone, or would.
    pub(super) fn settle_shared_chunks(&mut self) -> HashSet<FileKey> {
        let mut one_chunk: HashSet<FileKey> = HashSet::new();
        let mut groups: BTreeMap<(String, u32), Vec<usize>> = BTreeMap::new();
        for (j, f) in self.plan.files.iter().enumerate() {
            if let Some(e) = f.stock_entry.filter(|_| f.aliases.len() > 1) {
                groups.entry((norm_path(&f.wad_rel), e.off)).or_default().push(j);
            }
        }
        let mut dropped: Vec<usize> = Vec::new();
        let mut shared_tex_conflicts = 0usize;
        for ((_, off), g) in groups.into_iter().filter(|(_, g)| g.len() > 1) {
            let files = &mut self.plan.files;
            if g.iter().all(|&j| files[j].is_relocated()) {
                continue; // the chunk is not written: each moves on its own
            }
            if g.iter().all(|&j| files[j].data == files[g[0]].data) {
                dropped.extend(&g[1..]);
                continue;
            }
            if self.env.allow_resize && g.iter().all(|&j| files[j].kind.is_texture()) {
                // Giving each of them a place of its own would cost a container mount: the first by
                // name stays in the shared slot.
                let mut sorted = g;
                sorted.sort_by(|&a, &b| files[a].label.cmp(&files[b].label));
                let kept = &files[sorted[0]].label;
                for &j in &sorted[1..] {
                    self.plan.kept_stock.push((
                        files[j].label.clone(),
                        format!("the game stores it together with {kept}, which is shown in its place"),
                    ));
                    dropped.push(j);
                }
                shared_tex_conflicts += 1;
                continue;
            }
            let labels: Vec<&str> = g.iter().map(|&j| files[j].label.as_str()).collect();
            let why = format!(
                "{} stores {} in one chunk (offset {off}), and the mod gives them different content: one in-place write cannot hold both",
                wad_file_name(&files[g[0]].wad_rel),
                labels.join(" and ")
            );
            if g.iter().any(|&j| files[j].is_bin()) {
                for &j in &g {
                    self.plan.refuse(self.plan.files[j].label.clone(), why.clone());
                }
                dropped.extend(g);
                continue;
            }
            for &j in &g {
                let f = &mut files[j];
                one_chunk.insert(f.key());
                if let (Placement::InPlace { .. }, Some(i)) = (&f.placement, f.input) {
                    // The mod's own bytes (an in-place texture may hold its lossless shrink).
                    f.data = Cow::Borrowed(self.inputs[i].data);
                    f.content = self.content[i];
                    f.placement = Placement::relocated(why.clone());
                }
            }
        }
        if shared_tex_conflicts > 0 {
            self.plan.warnings.push(format!(
                "{shared_tex_conflicts} shared stock texture slot(s) had conflicting mod variants (kept one variant in place)"
            ));
        }
        self.plan.remove(&dropped);
        one_chunk
    }
}
