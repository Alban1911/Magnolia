//! Planner-internal model: items, file facts and the slots filled so far.

use super::*;
use crate::files::norm_path;

/// One payload that needs a container slot.
#[derive(Debug, Clone)]
pub(super) struct Item {
    /// Identifies it within the part ([`crate::planning::stack_solver::pool::PoolItem::key`]): the
    /// slot reserved for this key is its slot.
    pub(super) key: u64,
    /// Hash BINs reference it by (its path hash).
    pub(super) path_hash: u64,
    /// Every hash BINs may use for it, with the spelling when known (its path, locale-substituted
    /// spellings found in BINs).
    pub(super) keys: Vec<(u64, Option<String>)>,
    /// Suffix of the synthesized reference when a key's spelling is unknown.
    pub(super) suffix: String,
    pub(super) payload: Payload,
    pub(super) size: PayloadSize,
    pub(super) prefer_raw: bool,
    pub(super) raw_allowed: bool,
    pub(super) label: String,
    pub(super) refs_rewritten: usize,
    /// See [`PackItem::short_link`].
    pub(super) short_link: bool,
    /// Conservative `(growth, extra_shrink)` for a relocated bank whose references to other moved
    /// banks will be remapped (`bank_ref_growth`).
    pub(super) bank_growth: Option<(fit::BinGrowth, u64)>,
    /// Original stock entry `(wad_rel, path_hash)` when pulled in from stock (e.g. a stock bank).
    pub(super) stock_key: Option<(String, u64)>,
}

impl Item {
    /// A BIN hosted in a container (never in a raw slot).
    pub(super) fn bin(
        key: u64,
        path_hash: u64,
        payload: Payload,
        size: PayloadSize,
        label: String,
        refs_rewritten: usize,
    ) -> Item {
        Item {
            key,
            path_hash,
            keys: vec![(path_hash, None)],
            suffix: ".bin".to_string(),
            payload,
            size,
            prefer_raw: false,
            raw_allowed: false,
            label,
            refs_rewritten,
            short_link: false,
            bank_growth: None,
            stock_key: None,
        }
    }

    pub(super) fn raw(&self) -> bool {
        self.raw_allowed || self.prefer_raw
    }

    /// Whether its bytes fit such a slot: the exact check, where the size is an estimate.
    pub(super) fn fits(&self, loaded: &LoadedMod, dims: SlotDims) -> bool {
        let data = self.payload.bytes(loaded);
        let Some((g, shrink)) = self.bank_growth else {
            return fit::fit_slot(data, dims).is_ok();
        };
        let mut size = PayloadSize::measure(data).grown_with_shrink(g, shrink);
        let mut r = fit::fit(&size, dims);
        for &level in [9].iter().chain(fit::slow_levels(data.len())) {
            if !matches!(r, Err(fit::NoFit::CompressedTooLarge { .. })) || !fit::may_fit_tighter(&size, dims) {
                break;
            }
            size = PayloadSize::measure_at(data, level).grown_with_shrink(g, shrink);
            r = fit::fit(&size, dims);
        }
        r.is_ok()
    }

    /// What the solver is told about it.
    pub(super) fn pool_item(&self, splittable: bool) -> PoolItem {
        PoolItem {
            key: self.key,
            label: self.label.clone(),
            size: self.size.into(),
            raw_allowed: self.raw(),
            splittable,
            short_link: self.short_link,
        }
    }
}

/// How a claimed file compares with the stock entry it overrides.
#[derive(Debug, Clone)]
pub(super) enum Compared {
    /// A BIN: judged once its references are known.
    Bin,
    /// Identical to it: nothing to write.
    Unchanged,
    Differs {
        size: PayloadSize,
        /// How it is written over the stock entry, when it can be.
        in_place: Option<InPlace>,
        /// Why it cannot (reporting).
        refusal: Option<String>,
    },
}

/// A file that fits its own stock slot.
#[derive(Debug, Clone)]
pub(super) struct InPlace {
    /// The bytes to write instead of the mod's: a lossless shrink of a texture for this slot
    /// (`textures::lossless_shrink_for_slot`: opaque DXT5 -> DXT1, mips the stock entry lacks
    /// dropped), when only that fits.
    pub(super) shrunk: Option<Arc<Vec<u8>>>,
    /// zstd level it fits at ([`StockWrite::min_level`]).
    pub(super) level: i32,
}

/// A BIN to rewrite (mod or stock) and where it lives.
#[derive(Debug, Clone)]
pub(super) struct BinJob {
    /// Original bytes.
    pub(super) data: Payload,
    /// Hash BINs reference it by.
    pub(super) path_hash: u64,
    /// Its own stock slot, if any.
    pub(super) own: Option<StockSlot>,
    /// Stock BIN (true) or mod BIN (false).
    pub(super) stock: bool,
    pub(super) label: String,
}

impl BinJob {
    /// Pool key: its path hash, with the WAD of its stock slot (two WADs may hold different BINs
    /// at one path).
    pub(super) fn key(&self) -> u64 {
        match &self.own {
            Some(s) => xxhash_rust::xxh64::xxh64(norm_path(&s.wad_rel).as_bytes(), self.path_hash),
            None => self.path_hash,
        }
    }
}

/// The slots of a view and what went into them so far.
#[derive(Clone)]
pub(super) struct Fill<'v, 'c> {
    pub(super) view: &'v PoolView<'c>,
    used: Vec<bool>,
    /// Reserved for a payload of the part: never given to another one.
    reserved: Arc<HashSet<usize>>,
    pub(super) fills: Vec<SlotFill>,
}

/// Where an item went: its index in [`Fill::fills`].
pub(super) type Placed = usize;

impl<'v, 'c> Fill<'v, 'c> {
    pub(super) fn new(view: &'v PoolView<'c>) -> Self {
        Fill { view, used: vec![false; view.slots.slots.len()], reserved: Arc::new(view.reserved()), fills: Vec::new() }
    }

    /// Dimensions of the slot fill `p` is in.
    pub(super) fn dims(&self, p: Placed) -> SlotDims {
        self.view.dims(self.view.index_of(self.fills[p].slot_hash).expect("a slot of the view"))
    }

    /// Place `items`: each into the slot reserved for its key when it still fits there (`fits`:
    /// the exact check for a payload whose size estimate alone refuses it), the others packed
    /// into the unreserved slots. Returns where each item went (`None` = not placed) and a reason
    /// per unplaced item.
    pub(super) fn place(
        &mut self,
        items: &[Item],
        fits: &(dyn Fn(&Item, SlotDims) -> bool + Sync),
    ) -> (Vec<Option<Placed>>, Vec<(usize, String)>) {
        let list: Vec<(u64, PackItem)> = items
            .iter()
            .map(|it| {
                let Item { size, prefer_raw, raw_allowed, short_link, .. } = *it;
                (it.key, PackItem { key: 0, size, prefer_raw, raw_allowed, short_link })
            })
            .collect();
        let (at, left) = self.view.place(&list, &mut self.used, &|i, dims| fits(&items[i], dims));
        (at.into_iter().zip(items).map(|(k, it)| Some(self.put(k?, it))).collect(), left)
    }

    fn put(&mut self, slot: usize, it: &Item) -> Placed {
        let s = &self.view.slots.slots[slot];
        self.fills.push(SlotFill {
            key: it.key,
            slot_path: s.p.clone(),
            slot_hash: s.hash().expect("view slots have valid hashes"),
            ref_path: String::new(),
            payload: it.payload.clone(),
            label: it.label.clone(),
            refs_rewritten: it.refs_rewritten,
            min_level: fit::MEASURE_LEVEL,
            stock_key: it.stock_key.clone(),
        });
        self.fills.len() - 1
    }

    /// The type-3 slot still free for a new payload that holds the most decoded bytes of a payload
    /// compressing to `ratio` (compressed / decoded): `min(usz, csz / ratio)`. Returns the slot
    /// and that capacity.
    pub(super) fn largest_free_t3(&self, ratio: f64) -> Option<(SlotDims, u64)> {
        let ratio = ratio.max(1e-3);
        let mut best: Option<(SlotDims, u64)> = None;
        for (k, s) in self.view.slots.slots.iter().enumerate() {
            if s.t != 3 || self.used[k] || self.reserved.contains(&k) {
                continue;
            }
            let cap = s.u.min((s.c as f64 / ratio) as u64);
            if best.is_none_or(|(_, b)| cap > b) {
                best = Some((SlotDims::from(s), cap));
            }
        }
        best
    }
}

/// The refusal of files no slot can take.
pub(super) fn no_room(unfitted: Vec<(String, String)>) -> anyhow::Error {
    let n = unfitted.len();
    let shown: Vec<String> = unfitted.iter().take(8).map(|(l, r)| format!("{l} ({r})")).collect();
    SizeRefusal(format!("{n} file(s) do not fit: {}{}", shown.join("; "), if n > 8 { "; ..." } else { "" })).into()
}
