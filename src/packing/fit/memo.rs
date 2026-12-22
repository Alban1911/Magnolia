//! Process-wide memo of what recompressing the same bytes gives.
//!
//! One mod is measured many times: once per container, per mount pair, by the solver's conditions
//! and again by the apply. Every value here is a pure function of the bytes (and the few numbers
//! in the key), so a hit is exactly what the computation would return.
//!
//! Bounded: each table keeps two generations of at most [`GENERATION`] entries; when the young one
//! is full it becomes the old one and the previous old one is dropped (an entry found in the old
//! one moves back to the young one). Entries never hold payload bytes.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, OnceLock};

/// Entries per generation of a table (two generations; a few hundred bytes per entry at most).
const GENERATION: usize = 16_384;

/// Content identity: XXH3-128 of the bytes and their length.
pub(crate) type ContentKey = (u128, usize);

pub(crate) fn content_key(data: &[u8]) -> ContentKey {
    (xxhash_rust::xxh3::xxh3_128(data), data.len())
}

struct Tables<K, V> {
    young: HashMap<K, V>,
    old: HashMap<K, V>,
}

/// A bounded, thread-safe memo table. Never locked while computing, and no thread waits for
/// another one's computation (two threads asking for a new key at once both compute it): safe to
/// use from rayon jobs whatever the computation runs.
pub(crate) struct Memo<K, V> {
    tables: OnceLock<Mutex<Tables<K, V>>>,
    generation: usize,
}

impl<K: Eq + Hash + Copy, V: Clone> Memo<K, V> {
    pub(crate) const fn new() -> Self {
        Self::with_generation(GENERATION)
    }

    pub(crate) const fn with_generation(generation: usize) -> Self {
        Memo { tables: OnceLock::new(), generation }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Tables<K, V>> {
        self.tables
            .get_or_init(|| Mutex::new(Tables { young: HashMap::new(), old: HashMap::new() }))
            .lock()
            // Losing an entry is harmless, a wrong one is impossible: values are stored whole.
            .unwrap_or_else(|e| e.into_inner())
    }

    fn insert(&self, t: &mut Tables<K, V>, key: K, v: V) {
        if t.young.len() >= self.generation && !t.young.contains_key(&key) {
            t.old = std::mem::take(&mut t.young);
        }
        t.young.insert(key, v);
    }

    /// The value of `key` when it is already known.
    pub(crate) fn get(&self, key: &K) -> Option<V> {
        let mut t = self.lock();
        if let Some(v) = t.young.get(key) {
            return Some(v.clone());
        }
        let v = t.old.remove(key)?;
        self.insert(&mut t, *key, v.clone());
        Some(v)
    }

    /// Record a value.
    pub(crate) fn put(&self, key: K, v: V) {
        let mut t = self.lock();
        self.insert(&mut t, key, v);
    }

    /// The value of `key`, computed by `f` when it is not known.
    pub(crate) fn get_or(&self, key: K, f: impl FnOnce() -> V) -> V {
        if let Some(v) = self.get(&key) {
            return v;
        }
        let v = f();
        self.put(key, v.clone());
        v
    }

    /// Forget everything.
    pub(crate) fn clear(&self) {
        let mut t = self.lock();
        t.young = HashMap::new();
        t.old = HashMap::new();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        let t = self.lock();
        t.young.len() + t.old.len()
    }
}

/// zstd frame lengths by content and level (`xxh3_align::zstd_frame_len`), shared by the
/// measurements and the aligner.
static FRAME_LENS: Memo<(ContentKey, i32), u64> = Memo::new();

/// `xxh3_align::zstd_frame_len` of `data` at `level`, memoized; `None` when zstd fails (not
/// remembered).
pub(crate) fn frame_len(data: &[u8], level: i32) -> Option<u64> {
    let key = (content_key(data), level);
    if let Some(n) = FRAME_LENS.get(&key) {
        return Some(n);
    }
    let n = crate::packing::xxh3_align::zstd_frame_len(data, level).ok()? as u64;
    FRAME_LENS.put(key, n);
    Some(n)
}

/// The frame length of the content `key` at `level` when it is already known.
pub(crate) fn known_frame_len(key: ContentKey, level: i32) -> Option<u64> {
    FRAME_LENS.get(&(key, level))
}

/// Remember the length of a frame just produced.
pub(crate) fn note_frame_len(key: ContentKey, level: i32, len: u64) {
    FRAME_LENS.put((key, level), len);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packing::fit::{PayloadSize, ALIGN_LEVELS};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn computes_once_and_stays_bounded() {
        let m: Memo<u32, u32> = Memo::with_generation(10);
        let n = AtomicUsize::new(0);
        let f = |k: u32| {
            m.get_or(k, || {
                n.fetch_add(1, Ordering::SeqCst);
                k * 2
            })
        };
        assert_eq!((f(1), f(1), f(1)), (2, 2, 2));
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert_eq!((m.get(&1), m.get(&2)), (Some(2), None));
        for k in 0..1000 {
            assert_eq!(f(k), k * 2);
            // A key in constant use survives the generations.
            assert_eq!(f(1), 2);
            assert!(m.len() <= 20, "{}", m.len());
        }
        assert_eq!(n.load(Ordering::SeqCst), 1000, "each key is computed once while remembered");
    }

    #[test]
    fn shared_between_threads() {
        let m: Memo<u32, u64> = Memo::with_generation(64);
        std::thread::scope(|s| {
            for t in 0..8u32 {
                let m = &m;
                s.spawn(move || {
                    for i in 0..5_000u32 {
                        let k = (i * 7 + t) % 300;
                        assert_eq!(m.get_or(k, || k as u64 + 1), k as u64 + 1);
                    }
                });
            }
        });
        assert!(m.len() <= 128);
    }

    /// The memoized measurement is the computed one, for every kind and level, first and second
    /// time; payloads that differ by one byte or by length only are told apart.
    #[test]
    fn measurements_are_the_computed_ones() {
        let mut anm = b"r3d2anmd".to_vec();
        anm.extend_from_slice(&5u32.to_le_bytes());
        anm.extend_from_slice(&(20_000u32 - 12).to_le_bytes());
        anm.resize(20_000, 0x3C);
        let mut text: Vec<u8> = (0..40_000u32).map(|i| (i * i % 251) as u8).collect();
        let samples = [
            crate::formats::textures::tests::tiny_tex(64, 64),
            crate::formats::propbin::build_stub_bin("assets/x/y.bin"),
            anm,
            text.clone(),
            vec![0u8; 1000],
            vec![0u8; 1001],
            Vec::new(),
        ];
        for s in &samples {
            for level in ALIGN_LEVELS {
                let want = PayloadSize::measure_uncached(s, level);
                assert_eq!(PayloadSize::measure_at(s, level), want);
                assert_eq!(PayloadSize::measure_at(s, level), want);
            }
        }
        let a = PayloadSize::measure(&text);
        text.truncate(39_999);
        assert_ne!(PayloadSize::measure(&text), a);
    }
}
