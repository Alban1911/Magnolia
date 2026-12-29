//! Placing the items of a stack in a given set of containers.

use super::{takes, ItemSize, Layouts, PoolLayout, PoolPart, PoolRules, Shortage};
use crate::catalog::{Catalog, ContainerSlot, ContainerWad};
use crate::packing::fit::{PayloadSize, SlotDims};
use crate::packing::pathsynth::has_short_link;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

/// A set of the slots of one container.
type Bits = Vec<u64>;

fn bits(n: usize) -> Bits {
    vec![0; n.div_ceil(64)]
}

fn set_bit(b: &mut Bits, i: usize) {
    b[i / 64] |= 1 << (i % 64);
}

fn clear_bit(b: &mut Bits, i: usize) {
    b[i / 64] &= !(1 << (i % 64));
}

/// A container seen by the solver: its slots reordered by how many items could use them, fewest
/// first, so the first usable bit is always the slot least useful to the others.
pub(super) struct Cont {
    /// Bit -> catalog slot index.
    order: Vec<usize>,
    /// Bit -> how many items fit the slot.
    score: Vec<u32>,
    /// Bit -> path hash.
    hash: Vec<u64>,
    /// Distinct [`Need`] -> slots that take it.
    fits: Vec<Bits>,
    /// Size of its WAD.
    pub(super) bytes: u64,
}

/// Type, unpacked and stored size of a slot, and whether it is known to have a short link.
type Kind = (u8, u64, u64, bool);

/// What decides which slots take an item, and how many items share it.
struct Need {
    size: PayloadSize,
    raw_allowed: bool,
    short_link: bool,
    items: u32,
}

impl Need {
    fn takes(&self, dims: SlotDims) -> bool {
        takes(&self.size, self.raw_allowed, dims)
    }
}

impl Cont {
    fn new(slots: &[ContainerSlot], needs: &[Need], bytes: u64) -> Cont {
        // Looked for only where it matters: most stacks need no short link.
        let short: Vec<&Need> = needs.iter().filter(|n| n.short_link).collect();
        let is_short = |s: &ContainerSlot| {
            short.iter().any(|n| n.takes(SlotDims::from(s))) && s.hash().is_some_and(has_short_link)
        };
        let is_short: Vec<bool> = slots.par_iter().map(is_short).collect();
        // Slots of one container often repeat: one fit per distinct size.
        let mut dims: HashMap<Kind, Vec<usize>> = HashMap::new();
        for (i, s) in slots.iter().enumerate() {
            if (s.t == 0 || s.t == 3) && s.hash().is_some() {
                dims.entry((s.t, s.u, s.c, is_short[i])).or_default().push(i);
            }
        }
        let mut dims: Vec<(Kind, Vec<usize>)> = dims.into_iter().collect();
        dims.sort_unstable();
        let ok: Vec<Vec<bool>> = needs
            .par_iter()
            .map(|n| {
                dims.iter()
                    .map(|&((typ, usz, csz, short), _)| (short || !n.short_link) && n.takes(SlotDims { typ, usz, csz }))
                    .collect()
            })
            .collect();
        let mut order: Vec<(u32, u64, u64, usize, usize)> = Vec::new();
        for (d, ((_, u, c, _), members)) in dims.iter().enumerate() {
            let score: u32 = needs.iter().zip(&ok).filter(|(_, ok)| ok[d]).map(|(n, _)| n.items).sum();
            order.extend(members.iter().map(|&s| (score, *u, *c, s, d)));
        }
        order.sort_unstable();
        let fits = ok
            .iter()
            .map(|ok| {
                let mut b = bits(order.len());
                for (bit, o) in order.iter().enumerate() {
                    if ok[o.4] {
                        set_bit(&mut b, bit);
                    }
                }
                b
            })
            .collect();
        Cont {
            hash: order.iter().map(|o| slots[o.3].hash().unwrap_or(0)).collect(),
            score: order.iter().map(|o| o.0).collect(),
            order: order.iter().map(|o| o.3).collect(),
            fits,
            bytes,
        }
    }
}

/// One item of the stack.
struct ItemRef {
    part: usize,
    idx: usize,
    /// Index into the distinct [`Need`]s.
    size: usize,
    raw_len: u64,
    mounts: u8,
    splittable: bool,
}

/// The containers of one attempt with their usable slots.
pub(super) struct Set {
    /// `(container, mounts it may count for)`.
    pub(super) conts: Vec<(usize, u8)>,
    free: Vec<Bits>,
}

/// Where the items go in a [`Set`].
pub(super) struct Placement {
    /// Per item: `(index into Set::conts, bit)`.
    at: Vec<Option<(usize, usize)>>,
    /// Per container of the set, per bit: the item there.
    owner: Vec<Vec<u32>>,
    /// Items without a slot, splittable ones that may still be split excluded.
    pub(super) unplaced: Vec<usize>,
}

/// Items no search finds a slot for, and every slot they could use.
struct Rivals {
    items: Vec<usize>,
    slots: Vec<(usize, usize)>,
}

const NOBODY: u32 = u32::MAX;
/// Slots kept in reserve per BIN that may have to be split.
const SPLIT_RESERVE: usize = 32;
/// Most parts the room check assumes a BIN is split into.
const MAX_SPLIT_PARTS: usize = 24;

/// See the docs of `pool`.
pub struct PoolSolver<'a> {
    /// The catalog containers, then the WADs with spare slots.
    pub(super) wads: Vec<&'a ContainerWad>,
    /// Number of catalog containers.
    catalog: usize,
    pub(super) rules: &'a dyn PoolRules,
    pub(super) parts: &'a [PoolPart<'a>],
    items: Vec<ItemRef>,
    pub(super) conts: Vec<Cont>,
    /// `[container][mount]`: writable slots (bit order), `None` when known invalid there.
    pub(super) free: Vec<Vec<Option<Bits>>>,
}

impl<'a> PoolSolver<'a> {
    pub fn new(catalog: &'a Catalog, rules: &'a dyn PoolRules, parts: &'a [PoolPart<'a>]) -> Self {
        let mut items = Vec::new();
        let mut needs: Vec<Need> = Vec::new();
        let mut known: HashMap<(ItemSize, bool, bool), usize> = HashMap::new();
        for (p, part) in parts.iter().enumerate() {
            for (i, it) in part.items.iter().enumerate() {
                let size = *known.entry((it.size, it.raw_allowed, it.short_link)).or_insert_with(|| {
                    let (raw_allowed, short_link) = (it.raw_allowed, it.short_link);
                    needs.push(Need { size: it.size.into(), raw_allowed, short_link, items: 0 });
                    needs.len() - 1
                });
                needs[size].items += 1;
                items.push(ItemRef {
                    part: p,
                    idx: i,
                    size,
                    raw_len: it.size.raw_len(),
                    mounts: part.mounts,
                    splittable: it.splittable,
                });
            }
        }
        let wads: Vec<&ContainerWad> = catalog.wads.iter().chain(rules.spares()).collect();
        let catalog = catalog.wads.len();
        let conts: Vec<Cont> = if items.is_empty() {
            Vec::new()
        } else {
            wads.par_iter().map(|w| Cont::new(&w.slots, &needs, w.size_bytes)).collect()
        };
        let mounts = rules.mounts();
        let free: Vec<Vec<Option<Bits>>> = (0..conts.len())
            .into_par_iter()
            .map(|c| {
                (0..mounts.len())
                    .map(|m| {
                        let fixed = mounts[m].fixed.as_ref();
                        if fixed.is_some_and(|(id, _)| *id != c)
                            || (fixed.is_none() && rules.known_valid(c, m) == Some(false))
                        {
                            return None;
                        }
                        let ok = rules.writable(c, m);
                        let mut b = bits(conts[c].order.len());
                        for (bit, &slot) in conts[c].order.iter().enumerate() {
                            if ok[slot] && fixed.is_none_or(|(_, held)| !held.contains(&conts[c].hash[bit])) {
                                set_bit(&mut b, bit);
                            }
                        }
                        Some(b)
                    })
                    .collect()
            })
            .collect();
        PoolSolver { wads, catalog, rules, parts, items, conts, free }
    }

    /// Why some mounts take no container ([`PoolRules::unusable`]).
    pub fn unusable(&self) -> &[String] {
        self.rules.unusable()
    }

    /// Why no catalog container at all may be mounted, when that is so.
    pub fn all_refused(&self) -> Option<String> {
        let conts = &self.free[..self.catalog.min(self.free.len())];
        if self.rules.mounts().len() <= self.rules.spares().len() || conts.iter().flatten().any(Option::is_some) {
            return None;
        }
        (0..conts.len()).find_map(|c| self.rules.check(&[(c, 0)]).err())
    }

    /// The layouts that hold every item, best first (see the docs of `pool`).
    pub fn layouts(&self) -> Layouts<'_, 'a> {
        Layouts::new(self)
    }

    /// Whether there is anything to place.
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The usable slots of `conts` mounted together at one of their mounts: a slot is dropped when
    /// another container of the set also holds its path.
    pub(super) fn set(&self, conts: Vec<(usize, u8)>) -> Set {
        let paths: Vec<Arc<HashSet<u64>>> = conts.iter().map(|(c, _)| self.rules.paths(*c)).collect();
        let free = conts
            .iter()
            .enumerate()
            .map(|(k, &(c, mask))| {
                let mut b = bits(self.conts[c].order.len());
                for (m, f) in self.free[c].iter().enumerate() {
                    if let Some(f) = f.as_ref().filter(|_| mask & (1 << m) != 0) {
                        b.iter_mut().zip(f).for_each(|(x, y)| *x |= y);
                    }
                }
                if conts.len() > 1 {
                    for (bit, h) in self.conts[c].hash.iter().enumerate() {
                        if paths.iter().enumerate().any(|(o, p)| o != k && p.contains(h)) {
                            clear_bit(&mut b, bit);
                        }
                    }
                }
                b
            })
            .collect();
        Set { conts, free }
    }

    fn candidates<'s>(&'s self, set: &'s Set, item: usize) -> impl Iterator<Item = (usize, &'s Bits, &'s Bits)> + 's {
        let it = &self.items[item];
        set.conts
            .iter()
            .enumerate()
            .filter(move |(_, (_, mask))| mask & it.mounts != 0)
            .map(move |(k, (c, _))| (k, &self.conts[*c].fits[it.size], &set.free[k]))
    }

    /// Place every item (see the docs of `pool`: exact for these containers). Gives up once more than
    /// `limit` items have no slot.
    pub(super) fn place(&self, set: &Set, limit: usize) -> Placement {
        let n = self.items.len();
        let splittable = self.items.iter().filter(|i| i.splittable).count();
        let mut order: Vec<(u8, usize, std::cmp::Reverse<u64>, usize)> = (0..n)
            .map(|i| {
                let count: usize = self
                    .candidates(set, i)
                    .map(|(_, f, u)| f.iter().zip(u).map(|(a, b)| (a & b).count_ones() as usize).sum::<usize>())
                    .sum();
                // An item with more slots than there are items always finds one: last.
                let class = if count >= n + SPLIT_RESERVE * splittable { 2 } else { self.items[i].splittable as u8 };
                (class, if class == 2 { 0 } else { count }, std::cmp::Reverse(self.items[i].raw_len), i)
            })
            .collect();
        order.sort_unstable();
        let mut p = Placement {
            at: vec![None; n],
            owner: set.conts.iter().map(|(c, _)| vec![NOBODY; self.conts[*c].order.len()]).collect(),
            unplaced: Vec::new(),
        };
        let mut left: Vec<Bits> = set.free.clone();
        let mut to_split: Vec<usize> = Vec::new();
        let mut dead: Vec<Bits> = set.free.iter().map(|b| vec![0; b.len()]).collect();
        for (_, _, _, i) in order {
            if p.unplaced.len() > limit {
                return p;
            }
            // The free slot the fewest items could use, in a container if possible.
            let best =
                self.candidates(set, i)
                    .filter_map(|(k, f, _)| {
                        let bit =
                            f.iter().zip(&left[k]).enumerate().find_map(|(w, (a, b))| {
                                (a & b != 0).then(|| w * 64 + (a & b).trailing_zeros() as usize)
                            })?;
                        let c = set.conts[k].0;
                        Some((c >= self.catalog, self.conts[c].score[bit], k, bit))
                    })
                    .min();
            match best {
                Some((_, _, k, bit)) => {
                    p.at[i] = Some((k, bit));
                    p.owner[k][bit] = i as u32;
                    clear_bit(&mut left[k], bit);
                }
                None if self.augment(set, &mut p, &mut left, &mut dead, i).is_ok() => {}
                None if self.items[i].splittable => to_split.push(i),
                None => p.unplaced.push(i),
            }
        }
        if !to_split.is_empty() && !self.room_to_split(set, &left, &to_split) {
            p.unplaced.extend(to_split);
        }
        p
    }

    /// Give item `i` a slot by moving placed items to other slots of theirs. `Err`: impossible;
    /// the items competing with `i` for its slots and those slots, which are then `dead`: no path
    /// through them will ever reach a free slot (none is freed), so later searches skip them.
    fn augment(
        &self,
        set: &Set,
        p: &mut Placement,
        left: &mut [Bits],
        dead: &mut [Bits],
        i: usize,
    ) -> Result<(), Rivals> {
        let mut seen: Vec<Bits> = dead.to_vec();
        // Slot -> the item that reached it.
        let mut via: HashMap<(usize, usize), usize> = HashMap::new();
        let mut queue: VecDeque<usize> = VecDeque::from([i]);
        let mut items: Vec<usize> = vec![i];
        let mut slots: Vec<(usize, usize)> = Vec::new();
        while let Some(it) = queue.pop_front() {
            for (k, fits, free) in self.candidates(set, it) {
                for w in 0..fits.len() {
                    let mut word = fits[w] & free[w] & !seen[k][w];
                    seen[k][w] |= word;
                    while word != 0 {
                        let bit = w * 64 + word.trailing_zeros() as usize;
                        word &= word - 1;
                        via.insert((k, bit), it);
                        slots.push((k, bit));
                        let o = p.owner[k][bit];
                        if o != NOBODY {
                            items.push(o as usize);
                            queue.push_back(o as usize);
                            continue;
                        }
                        // A free slot: shift the items along the path to it.
                        clear_bit(&mut left[k], bit);
                        let mut at = (k, bit);
                        loop {
                            let mover = via[&at];
                            let from = p.at[mover].replace(at);
                            p.owner[at.0][at.1] = mover as u32;
                            match from {
                                Some(f) => at = f,
                                None => return Ok(()),
                            }
                        }
                    }
                }
            }
        }
        dead.clone_from_slice(&seen);
        Err(Rivals { items, slots })
    }

    /// Whether the free type-3 slots left can hold the parts of the BINs `items` once split.
    fn room_to_split(&self, set: &Set, left: &[Bits], items: &[usize]) -> bool {
        let mut slots: Vec<(u64, u64, u8)> = Vec::new();
        for (k, (c, mask)) in set.conts.iter().enumerate() {
            for (bit, &s) in self.conts[*c].order.iter().enumerate() {
                let slot = &self.wads[*c].slots[s];
                if slot.t == 3 && left[k][bit / 64] & (1 << (bit % 64)) != 0 {
                    slots.push((slot.u, slot.c, *mask));
                }
            }
        }
        for &i in items {
            let it = &self.parts[self.items[i].part].items[self.items[i].idx];
            let ratio = (it.size.zstd_len() as f64 / it.size.raw_len().max(1) as f64).max(1e-3);
            let mut caps: Vec<(u64, usize)> = slots
                .iter()
                .enumerate()
                .filter(|(_, s)| s.2 & self.items[i].mounts != 0)
                .map(|(k, s)| (s.0.min((s.1 as f64 / ratio) as u64), k))
                .collect();
            caps.sort_unstable_by(|a, b| b.cmp(a));
            // `n` equal parts, each in one of the `n` largest slots, with a margin.
            let Some(n) = (1..=caps.len().min(MAX_SPLIT_PARTS))
                .find(|&n| caps[n - 1].0 as f64 * 0.8 * n as f64 >= it.size.raw_len() as f64)
            else {
                return false;
            };
            let mut used: Vec<usize> = caps[..n].iter().map(|c| c.1).collect();
            used.sort_unstable_by(|a, b| b.cmp(a));
            for k in used {
                slots.swap_remove(k);
            }
        }
        true
    }

    /// Why the items do not all fit `set` (after a [`Self::place`] that left some out).
    pub(super) fn shortage(&self, set: &Set, p: &mut Placement) -> Shortage {
        let mut out = p.unplaced.clone();
        out.sort_by_key(|&i| (std::cmp::Reverse(self.items[i].raw_len), i));
        let mut left: Vec<Bits> = set.free.iter().map(|b| vec![0; b.len()]).collect();
        let mut dead = left.clone();
        let Rivals { mut items, slots } = match self.augment(set, p, &mut left, &mut dead, out[0]) {
            Err(rivals) => rivals,
            Ok(()) => Rivals { items: vec![out[0]], slots: Vec::new() },
        };
        // Other files left out that compete for nothing but the same slots.
        let mut held: Vec<Bits> = set.free.iter().map(|b| vec![0; b.len()]).collect();
        for &(k, bit) in &slots {
            set_bit(&mut held[k], bit);
        }
        for &i in &out[1..] {
            if self.candidates(set, i).all(|(k, f, u)| f.iter().zip(u).zip(&held[k]).all(|((a, b), h)| a & b & !h == 0))
            {
                items.push(i);
            }
        }
        let types: HashSet<u8> = slots
            .iter()
            .map(|&(k, bit)| {
                let c = set.conts[k].0;
                self.wads[c].slots[self.conts[c].order[bit]].t
            })
            .collect();
        let mut by_part: BTreeMap<usize, usize> = BTreeMap::new();
        for &i in &items {
            *by_part.entry(self.items[i].part).or_default() += 1;
        }
        let mut by_part: Vec<(usize, usize)> = by_part.into_iter().collect();
        by_part.sort_by_key(|&(p, n)| (std::cmp::Reverse(n), p));
        Shortage {
            needed: items.len(),
            available: slots.len(),
            min_len: items.iter().map(|&i| self.items[i].raw_len).min().unwrap_or(0),
            slot_type: (types.len() == 1).then(|| *types.iter().next().unwrap()),
            by_part,
            left_out: out
                .iter()
                .map(|&i| self.parts[self.items[i].part].items[self.items[i].idx].label.clone())
                .collect(),
        }
    }

    pub(super) fn layout(&self, mounts: Vec<(usize, usize)>, set: &Set, p: &Placement) -> PoolLayout {
        let mut slots: Vec<Vec<Option<(usize, usize)>>> =
            self.parts.iter().map(|p| vec![None; p.items.len()]).collect();
        for (it, at) in self.items.iter().zip(&p.at) {
            slots[it.part][it.idx] = at.map(|(k, bit)| (k, self.conts[set.conts[k].0].order[bit]));
        }
        let spare = set
            .conts
            .iter()
            .enumerate()
            .map(|(k, (c, _))| {
                let mut v: Vec<usize> = (0..self.conts[*c].order.len())
                    .filter(|&b| set.free[k][b / 64] & (1 << (b % 64)) != 0 && p.owner[k][b] == NOBODY)
                    .map(|b| self.conts[*c].order[b])
                    .collect();
                v.sort_unstable();
                v
            })
            .collect();
        PoolLayout { mounts, slots, spare }
    }
}
