//! Planning a skin in the slots of a view: placing its files, rewriting and hosting its BINs.

use super::host::{host_bins, Hosted};
use super::split::with_chain_link;
use super::*;
use crate::files::norm_path;
use crate::game::livecheck::{is_boot_wad, replaceable_mounts};
use crate::packing::pathsynth::short_link;
use crate::packing::stub::{needs_short_link, stub_for, takes_stub, PROP_BIN as SKIN_BIN};
use crate::planning::league_wads;
use crate::planning::own_shader::rewrite_shader_object_paths;
use std::borrow::Cow;

impl SkinItems {
    /// Place the skin in the slots of `view` (see the module docs of `planning::skin`). Refused for
    /// size (`SizeRefusal`) when some file has no slot.
    pub fn plan_in(&self, input: &PlanInput, view: &PoolView) -> Result<SkinPlan> {
        let loaded = input.loaded;
        let exact = |it: &Item, dims: SlotDims| it.fits(loaded, dims);
        let mut items = Cow::Borrowed(self.items.as_slice());
        let mut fill = Fill::new(view);
        let (mut placed, mut left) = fill.place(&items, &exact);
        // Only a compressed-size estimate can improve with a tighter measurement: the files that
        // found no slot, and those as large (they compete for the same slots). The ones no slot would
        // take even then are not measured: they are the largest, so the slowest.
        if let Some(min) = left.iter().map(|(i, _)| self.items[*i].size.exact.raw_len).min() {
            let slots = &view.slots.slots;
            let may_gain = |s: &PayloadSize| slots.iter().any(|t| fit::may_fit_tighter(s, SlotDims::from(t)));
            let tight: Vec<Item> = self
                .items
                .par_iter()
                .map(|it| {
                    let mut it = it.clone();
                    if it.size.exact.raw_len >= min && may_gain(&it.size) {
                        let s = PayloadSize::measure_at(it.payload.bytes(loaded), fit::TIGHT_LEVEL);
                        it.size = match it.bank_growth {
                            Some((g, shrink)) => s.grown_with_shrink(g, shrink),
                            None => s,
                        };
                    }
                    it
                })
                .collect();
            fill = Fill::new(view);
            (placed, left) = fill.place(&tight, &exact);
            items = Cow::Owned(tight);
        }
        if !left.is_empty() {
            return Err(no_room(left.into_iter().map(|(i, r)| (items[i].label.clone(), r)).collect()));
        }
        let at: Vec<Placed> = placed.into_iter().map(|p| p.expect("placed")).collect();
        let mut plan = Placing::new(self, input, fill, &items, &at)?;
        let hostless = plan.place_hostless()?;
        let (finals, writes) = plan.rewrite_bins()?;
        let to_host = plan.write_in_place(writes)?;
        let mut hosted = plan.host(&to_host)?;
        plan.finish_hostless(&hostless, finals)?;
        hosted.extend(hostless.iter().map(|(_, p)| *p));
        Ok(plan.finish(&hosted))
    }
}

/// A BIN with its references rewritten.
struct Rewritten {
    bytes: Vec<u8>,
    /// References that changed.
    refs: usize,
    /// Shader names that changed.
    shaders: ShaderHosts,
}

/// A rewritten BIN for its stock slot.
struct BinWrite<'p> {
    job: &'p BinJob,
    own: &'p StockSlot,
    bin: Rewritten,
}

/// A plan being made: the relocated files are placed, the BINs follow.
struct Placing<'p, 'v, 'c> {
    skin: &'p SkinItems,
    input: &'p PlanInput<'p>,
    fill: Fill<'v, 'c>,
    /// Where BIN references lead.
    redirects: SlotRedirects,
    stock_writes: Vec<StockWrite>,
    pool: Vec<PoolItem>,
    unchanged: usize,
    notes: Vec<String>,
    splits: Vec<BinSplit>,
    shaders_used: ShaderHosts,
}

impl<'p, 'v, 'c> Placing<'p, 'v, 'c> {
    /// `items` are placed in `fill` (`at`: item -> slot).
    fn new(
        skin: &'p SkinItems,
        input: &'p PlanInput<'p>,
        mut fill: Fill<'v, 'c>,
        items: &[Item],
        at: &[Placed],
    ) -> Result<Self> {
        let mut redirects = SlotRedirects::new(fill.view.paths());
        redirects.extend(&redirect_jobs(&fill, items.iter().zip(at.iter().copied())))?;
        for (it, &p) in items.iter().zip(at) {
            fill.fills[p].ref_path = redirects.map[&it.path_hash].clone();
        }
        Ok(Placing {
            skin,
            input,
            fill,
            redirects,
            stock_writes: skin.in_place.clone(),
            pool: items.iter().map(|it| it.pool_item(false)).collect(),
            unchanged: skin.unchanged,
            notes: Vec::new(),
            splits: Vec::new(),
            shaders_used: Vec::new(),
        })
    }

    /// A BIN with the redirects known so far.
    fn rewrite(&self, b: &BinJob) -> Result<Rewritten> {
        let raw = b.data.bytes(self.input.loaded);
        let both = self.redirects.rewrite(raw).and_then(|(bytes, n)| {
            let (bytes, renamed, shaders) = rewrite_shader_object_paths(&bytes, &self.fill.view.shaders)?;
            Ok(Rewritten { bytes, refs: n + renamed, shaders })
        });
        both.with_context(|| format!("rewriting {}", b.label))
    }

    /// Place the BINs without a usable stock slot (new paths, foreign WADs). Their references to each
    /// other are only known after placement: bounded by the synthesized path length.
    fn place_hostless(&mut self) -> Result<Vec<(Item, Placed)>> {
        let hostless: Vec<&BinJob> = self.skin.bins.iter().filter(|b| b.own.is_none()).collect();
        let hashes: HashSet<u64> = hostless.iter().map(|b| b.path_hash).collect();
        let items: Vec<Item> = hostless
            .iter()
            .map(|b| {
                let Rewritten { bytes, refs, .. } = self.rewrite(b)?;
                let growth = bin_growth_upper_bound(&bytes, &hashes, MAX_SYNTH_LEN);
                let size = PayloadSize::measure(&bytes).grown(growth).grown(path_noise(refs));
                Ok(Item::bin(b.key(), b.path_hash, b.data.clone(), size, b.label.clone(), 0))
            })
            .collect::<Result<_>>()?;
        self.pool.extend(items.iter().map(|it| it.pool_item(false)));
        let (at, left) = self.fill.place(&items, &|_, _| false);
        if !left.is_empty() {
            return Err(no_room(left.into_iter().map(|(i, r)| (items[i].label.clone(), r)).collect()));
        }
        let placed: Vec<(Item, Placed)> = items.into_iter().zip(at.into_iter().map(|p| p.expect("placed"))).collect();
        self.redirects.extend(&redirect_jobs(&self.fill, placed.iter().map(|(it, p)| (it, *p))))?;
        Ok(placed)
    }

    /// The final bytes of every BIN: of those without a stock slot by path hash, and of the others that
    /// change something.
    fn rewrite_bins(&mut self) -> Result<(HashMap<u64, Rewritten>, Vec<BinWrite<'p>>)> {
        let skin = self.skin;
        let rewritten: Vec<Rewritten> = skin.bins.par_iter().map(|b| self.rewrite(b)).collect::<Result<_>>()?;
        let mut hostless = HashMap::new();
        let mut writes = Vec::new();
        for (job, mut bin) in skin.bins.iter().zip(rewritten) {
            self.shaders_used.append(&mut bin.shaders);
            let Some(own) = &job.own else {
                hostless.insert(job.path_hash, bin);
                continue;
            };
            if job.stock && bin.refs == 0 {
                continue;
            }
            if own.entry.usz as usize == bin.bytes.len()
                && self.input.index.read_entry(&own.wad_rel, &own.entry).is_ok_and(|s| s == bin.bytes)
            {
                self.unchanged += 1;
                continue;
            }
            writes.push(BinWrite { job, own, bin });
        }
        Ok((hostless, writes))
    }

    /// Write the BINs that fit their stock slot in place; returns the others.
    fn write_in_place(&mut self, writes: Vec<BinWrite<'p>>) -> Result<Vec<(Item, &'p StockSlot)>> {
        // A BIN with a slot reserved for it, or to be split, was found not to fit its stock slot when
        // the part was planned in all slots: the slow levels are not tried again there.
        let view = self.fill.view;
        let is_known = |w: &BinWrite| view.slot_for(w.job.key()).is_some() || view.to_split.contains(&w.job.key());
        let dims = |w: &BinWrite| SlotDims::from(&w.own.entry);
        let levels: Vec<Option<i32>> = writes
            .par_iter()
            .map(|w| if is_known(w) { None } else { fit::fit_slot(&w.bin.bytes, dims(w)).ok().map(|(level, _)| level) })
            .collect();
        // The others go to a container: tight sizes for those that nearly fit (slots their size are the
        // ones to look for), unless their slot is known.
        let sizes: Vec<Option<PayloadSize>> = writes
            .par_iter()
            .zip(&levels)
            .map(|(w, level)| {
                if level.is_some() {
                    return None;
                }
                let size = PayloadSize::measure(&w.bin.bytes);
                let is_far = is_known(w) || !fit::may_fit_tighter(&size, dims(w));
                Some(if is_far { size } else { PayloadSize::measure_at(&w.bin.bytes, fit::TIGHT_LEVEL) })
            })
            .collect();
        let mut to_host = Vec::new();
        for ((w, level), size) in writes.into_iter().zip(levels).zip(sizes) {
            let BinWrite { job, own, bin } = w;
            let payload = if bin.refs == 0 { job.data.clone() } else { Payload::Bytes(Arc::new(bin.bytes)) };
            if let Some(min_level) = level {
                self.stock_writes.push(StockWrite {
                    wad_rel: own.wad_rel.clone(),
                    entry: own.entry,
                    payload,
                    slot_path: self.input.label(job.path_hash),
                    kind: if job.stock { WriteKind::RewrittenStock } else { WriteKind::InPlace },
                    label: job.label.clone(),
                    link: format!("in-place:{}", job.label),
                    min_level,
                });
            } else {
                let (size, label) = (size.expect("measured"), job.label.clone());
                let short_link = needs_short_link(&own.entry, SKIN_BIN, &self.input.label(job.path_hash))?;
                let item = Item::bin(job.key(), job.path_hash, payload, size, label, bin.refs);
                to_host.push((Item { short_link, ..item }, own));
            }
        }
        Ok(to_host)
    }

    /// Host BINs in container slots, each with a stub in its stock slot. Returns where they are.
    fn host(&mut self, to_host: &[(Item, &StockSlot)]) -> Result<Vec<Placed>> {
        self.pool.extend(to_host.iter().map(|(it, _)| {
            let noisy = Item { size: it.size.grown(path_noise(it.refs_rewritten)), ..it.clone() };
            noisy.pool_item(true)
        }));
        let bins: Vec<Item> = to_host.iter().map(|(it, _)| it.clone()).collect();
        let Hosted { groups, notes, splits } = host_bins(self.input.loaded, &mut self.fill, &bins)?;
        self.notes = notes;
        self.splits = splits;
        let at: Vec<Placed> = groups.iter().flatten().copied().collect();
        let want: Vec<(u64, String)> = at.iter().map(|&p| (self.fill.fills[p].slot_hash, ".bin".to_string())).collect();
        let paths = self.fill.view.paths().get_all(&want)?;
        for (&p, key) in at.iter().zip(&want) {
            self.fill.fills[p].ref_path = paths[key].clone();
        }
        for ((it, _), parts) in to_host.iter().zip(&groups).filter(|((it, _), _)| it.short_link) {
            let first = &mut self.fill.fills[parts[0]];
            first.ref_path =
                short_link(first.slot_hash).with_context(|| format!("no short link to the slot of {}", it.label))?;
        }
        for ((it, own), parts) in to_host.iter().zip(&groups) {
            let links = self.chain(it, parts)?;
            let stub = self.stub(it, own, &links)?;
            self.stock_writes.push(stub);
        }
        Ok(at)
    }

    /// Link the parts of a BIN: a split one is a chain, each part listing the next one as a dependency
    /// (so the game loads a part with everything its particle systems link to). Returns the path of
    /// each part.
    fn chain(&mut self, it: &Item, parts: &[Placed]) -> Result<Vec<String>> {
        let links: Vec<String> = parts.iter().map(|&p| self.fill.fills[p].ref_path.clone()).collect();
        for (&p, next) in parts.iter().zip(&links[1..]) {
            let bytes = with_chain_link(self.fill.fills[p].payload.bytes(self.input.loaded), next)
                .with_context(|| format!("rewriting {}", it.label))?;
            let fits = fit::fit_slot(&bytes, self.fill.dims(p)).is_ok();
            let f = &mut self.fill.fills[p];
            if !fits {
                let why = format!("no longer fits {} once linked to the next part", f.slot_path);
                return Err(no_room(vec![(f.label.clone(), why)]));
            }
            f.payload = Payload::Bytes(Arc::new(bytes));
        }
        Ok(links)
    }

    /// The stub for the stock slot `own` of a hosted BIN: it links the first of `links`, the head of the
    /// chain.
    fn stub(&self, it: &Item, own: &StockSlot, links: &[String]) -> Result<StockWrite> {
        let stub = stub_for(&links[0], &own.entry, SKIN_BIN);
        let slot_path = self.input.label(it.path_hash);
        if let Err(e) = takes_stub(&stub, &own.entry, &slot_path) {
            return Err(no_room(vec![(format!("stub for {}", it.label), e.to_string())]));
        }
        Ok(StockWrite {
            wad_rel: own.wad_rel.clone(),
            entry: own.entry,
            payload: Payload::Bytes(Arc::new(stub)),
            slot_path,
            kind: WriteKind::Stub,
            label: it.label.clone(),
            link: links.join(" > "),
            min_level: fit::MEASURE_LEVEL,
        })
    }

    /// Give the BINs without a stock slot their final bytes, which must fit the slot they got.
    fn finish_hostless(&mut self, hostless: &[(Item, Placed)], mut finals: HashMap<u64, Rewritten>) -> Result<()> {
        for (it, p) in hostless {
            let Rewritten { bytes, refs, .. } = finals.remove(&it.path_hash).expect("final bytes of a hosted BIN");
            let fits = fit::fit_slot(&bytes, self.fill.dims(*p)).is_ok();
            let f = &mut self.fill.fills[*p];
            if !fits {
                let why = format!("no longer fits {} once rewritten", f.slot_path);
                return Err(no_room(vec![(it.label.clone(), why)]));
            }
            f.ref_path = self.redirects.map[&it.path_hash].clone();
            f.payload = Payload::Bytes(Arc::new(bytes));
            f.refs_rewritten = refs;
        }
        Ok(())
    }

    /// The plan, once everything is placed. `hosted`: the BINs in container slots.
    fn finish(mut self, hosted: &[Placed]) -> SkinPlan {
        // The level each hosted BIN fits its slot at (memoized above).
        let (fill, loaded) = (&mut self.fill, self.input.loaded);
        let levels: Vec<i32> = hosted
            .par_iter()
            .map(|&p| fit::fit_slot(fill.fills[p].payload.bytes(loaded), fill.dims(p)))
            .map(|fitted| fitted.map_or(fit::MEASURE_LEVEL, |(level, _)| level))
            .collect();
        hosted.iter().zip(levels).for_each(|(&p, level)| fill.fills[p].min_level = level);

        mirror_comounted_stock_writes(self.input, &mut self.stock_writes);
        self.stock_writes.sort_by_key(|w| (norm_path(&w.wad_rel), w.entry.off));
        self.shaders_used.sort();
        self.shaders_used.dedup();
        let who = self.input.an.who();
        let kept = copies_warning(self.skin.copies).into_iter().chain(kept_original_warning(&self.skin.kept_original));
        SkinPlan {
            fills: self.fill.fills,
            stock_writes: self.stock_writes,
            items: self.pool,
            splits: self.splits,
            shaders_used: self.shaders_used,
            warnings: self.notes.into_iter().chain(kept).map(|n| format!("{who}: {n}")).collect(),
            relocated: self.skin.relocated,
            moved: self.skin.items.iter().flat_map(|it| it.keys.iter().map(|k| k.0)).collect(),
            unchanged: self.unchanged,
        }
    }
}

/// The redirects to the slots `placed` items are in.
fn redirect_jobs<'i>(fill: &Fill, placed: impl Iterator<Item = (&'i Item, Placed)>) -> Vec<RedirectJob> {
    placed
        .map(|(it, p)| RedirectJob {
            keys: it.keys.clone(),
            slot_hash: fill.fills[p].slot_hash,
            default_suffix: it.suffix.clone(),
        })
        .collect()
}

/// Growth that covers what a hosted BIN's compressed size changes by when its references get other
/// synthesized paths (same length, 16 other characters each).
fn path_noise(refs: usize) -> fit::BinGrowth {
    fit::BinGrowth { occurrences: refs as u64, raw: 0, zstd: 32 + 2 * refs as u64 }
}

/// Repeat stock writes on the identical copies other League WADs have of those files. A map WAD bundles
/// its own copies of some skin BINs of champions, and the game reads those in a match on that map.
fn mirror_comounted_stock_writes(input: &PlanInput, stock_writes: &mut Vec<StockWrite>) {
    if stock_writes.is_empty() {
        return;
    }
    let league: HashSet<String> =
        league_wads(input.index, &input.live.locale).into_iter().map(|w| norm_path(&w)).collect();
    let replaceable: HashSet<String> =
        replaceable_mounts(input.index, &input.live.locale).into_iter().map(|m| norm_path(&m.rel)).collect();
    let excluded: Vec<&str> = input.live.not_stock.iter().map(String::as_str).collect();
    let mut seen: HashSet<(String, u32)> = stock_writes.iter().map(|w| (norm_path(&w.wad_rel), w.entry.off)).collect();
    let mut extra: Vec<StockWrite> = Vec::new();
    for w in stock_writes.iter() {
        let w_norm = norm_path(&w.wad_rel);
        for owner in input.index.owners_of_excluding(w.entry.path_hash, &excluded) {
            let o_norm = norm_path(owner);
            if o_norm == w_norm
                || !league.contains(&o_norm)
                || replaceable.contains(&o_norm)
                || is_boot_wad(owner)
                || input.index.champion_of(owner).is_some()
            {
                continue;
            }
            let Ok(toc) = input.index.toc(owner) else { continue };
            let Some(&oe) = toc.get(w.entry.path_hash) else { continue };
            if oe.typ != w.entry.typ
                || oe.usz != w.entry.usz
                || oe.csz != w.entry.csz
                || oe.checksum != w.entry.checksum
            {
                continue;
            }
            if seen.insert((o_norm, oe.off)) {
                let mut m = w.clone();
                m.wad_rel = owner.to_string();
                m.entry = oe;
                extra.push(m);
            }
        }
    }
    stock_writes.extend(extra);
}
