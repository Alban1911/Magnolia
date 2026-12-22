//! The persistent synthesized-path cache and slot reference paths.

use super::*;
use crate::files::write_atomic;

pub(super) type SynthKey = (u64, String);

pub(super) type SynthMap = HashMap<SynthKey, String>;

fn synth_cache() -> &'static Mutex<SynthMap> {
    static C: OnceLock<Mutex<SynthMap>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Directory prefix [`slot_ref_path`] synthesizes under for `suffix`.
pub(super) fn slot_prefix(suffix: &str) -> &'static str {
    if suffix == ".bin" {
        BIN_PREFIX
    } else {
        ASSET_PREFIX
    }
}

// ---- persistent cache (best effort: I/O errors are swallowed, bad lines ignored) ----

/// File name of the on-disk synthesis cache inside the directory given to [`set_cache_dir`].
pub const CACHE_FILE: &str = "synth_paths.tsv";

/// Directory of the on-disk cache. Lock order: this lock, then `synth_cache()`.
fn cache_dir() -> &'static Mutex<Option<PathBuf>> {
    static D: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
    D.get_or_init(|| Mutex::new(None))
}

/// The in-memory cache holds entries the file lacks (or the file holds bad lines).
static CACHE_DIRTY: AtomicBool = AtomicBool::new(false);

fn lock_dir() -> std::sync::MutexGuard<'static, Option<PathBuf>> {
    cache_dir().lock().unwrap_or_else(|e| e.into_inner())
}

/// True when `path` is a plausible cached answer for `(hash, suffix)`: it hashes to `hash`, keeps
/// the suffix, sits under the prefix [`slot_ref_path`] uses and only holds lowercase printable
/// ASCII (so a corrupted or hand-edited line cannot inject anything else).
pub(super) fn cache_entry_ok(hash: u64, suffix: &str, path: &str) -> bool {
    let clean = |s: &str| s.bytes().all(|b| b.is_ascii_graphic() && !b.is_ascii_uppercase());
    suffix.len() <= MAX_SUFFIX
        && path.len() <= MAX_SYNTH_LEN
        && clean(suffix)
        && clean(path)
        && path.ends_with(suffix)
        && path.starts_with(slot_prefix(suffix))
        && xxh64(path.as_bytes(), 0) == hash
}

/// Parse one `<16-hex-hash>\t<suffix>\t<path>` line; `None` when malformed or not verified.
pub(super) fn parse_cache_line(line: &str) -> Option<(SynthKey, String)> {
    let mut it = line.splitn(3, '\t');
    let hex = it.next()?;
    let suffix = it.next()?;
    let path = it.next()?;
    if hex.len() != 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let hash = u64::from_str_radix(hex, 16).ok()?;
    if !cache_entry_ok(hash, suffix, path) {
        return None;
    }
    Some(((hash, suffix.to_string()), path.to_string()))
}

pub(super) fn format_cache_line(key: &SynthKey, path: &str) -> String {
    format!("{:016x}\t{}\t{}\n", key.0, key.1, path)
}

/// Load `file` into `map` (entries already in `map` win). Returns `(lines accepted, clean)`:
/// `clean` is false when the file holds a rejected line or does not end with a newline (a torn
/// append), i.e. when it should be rewritten. A missing file is empty and clean.
pub(super) fn load_cache_file(file: &Path, map: &mut SynthMap) -> (usize, bool) {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(_) => return (0, true),
    };
    let mut clean = bytes.is_empty() || bytes.ends_with(b"\n");
    let mut accepted = 0usize;
    for raw in bytes.split(|&b| b == b'\n') {
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        if raw.is_empty() {
            continue;
        }
        match std::str::from_utf8(raw).ok().and_then(parse_cache_line) {
            Some((k, p)) => {
                map.entry(k).or_insert(p);
                accepted += 1;
            }
            None => clean = false,
        }
    }
    (accepted, clean)
}

/// The whole cache as file text, sorted so the file is deterministic.
pub(super) fn format_cache(map: &SynthMap) -> String {
    let mut entries: Vec<(&SynthKey, &String)> = map.iter().collect();
    entries.sort();
    let mut text = String::with_capacity(entries.len() * (16 + 1 + 8 + 1 + MAX_SYNTH_LEN + 1));
    for (k, p) in entries {
        text.push_str(&format_cache_line(k, p));
    }
    text
}

/// Write `map` to `file` atomically ([`write_atomic`]).
#[cfg(test)]
pub(super) fn save_cache_file(file: &Path, map: &SynthMap) -> anyhow::Result<()> {
    write_atomic(file, format_cache(map).as_bytes())
}

/// Append one entry to `file` (a torn append is caught by [`load_cache_file`]).
pub(super) fn append_cache_line(file: &Path, key: &SynthKey, path: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file)?;
    f.write_all(format_cache_line(key, path).as_bytes())
}

/// Rewrite the cache file from memory when dirty. Caller holds the `cache_dir()` lock.
fn flush_locked(dir: &Option<PathBuf>) {
    let Some(dir) = dir else { return };
    if !CACHE_DIRTY.swap(false, Ordering::SeqCst) {
        return;
    }
    let text = format_cache(&synth_cache().lock().unwrap());
    if write_atomic(&dir.join(CACHE_FILE), text.as_bytes()).is_err() {
        CACHE_DIRTY.store(true, Ordering::SeqCst);
    }
}

/// Persist synthesized paths in `dir` (`synth_paths.tsv`): load the entries already there
/// (each verified, so a corrupted line is ignored) and write new syntheses back. Best effort:
/// I/O errors only cost a re-synthesis. Entries synthesized before the call are written too.
pub fn set_cache_dir(dir: &Path) {
    let mut g = lock_dir();
    *g = Some(dir.to_path_buf());
    let mut loaded = HashMap::new();
    let (_, clean) = load_cache_file(&dir.join(CACHE_FILE), &mut loaded);
    let n_file = loaded.len();
    let in_memory_only = {
        let mut c = synth_cache().lock().unwrap();
        for (k, p) in loaded {
            c.entry(k).or_insert(p);
        }
        c.len() > n_file
    };
    if !clean || in_memory_only {
        CACHE_DIRTY.store(true, Ordering::SeqCst);
    }
    flush_locked(&g);
}

/// Write pending syntheses to the cache file (no-op without [`set_cache_dir`] or when nothing
/// is pending). Errors are swallowed.
pub fn flush_cache() {
    let g = lock_dir();
    flush_locked(&g);
}

/// Record one fresh synthesis on disk: a single appended line, or a full rewrite when other
/// entries are pending.
fn persist_one(key: &SynthKey, path: &str) {
    let g = lock_dir();
    let Some(dir) = g.as_ref() else {
        CACHE_DIRTY.store(true, Ordering::SeqCst);
        return;
    };
    if CACHE_DIRTY.load(Ordering::SeqCst) {
        flush_locked(&g);
    } else if append_cache_line(&dir.join(CACHE_FILE), key, path).is_err() {
        CACHE_DIRTY.store(true, Ordering::SeqCst);
    }
}

/// The path BINs use to reach container slot `slot_hash` holding a file referenced with `suffix`
/// (see [`ref_suffix`]): `data/magnolia/...` for `.bin`, `assets/magnolia/...` otherwise. Its
/// `xxh64` is `slot_hash`, so it serves string references and (hashed) `KIND_FILE` references
/// alike. Cached in memory, and on disk after [`set_cache_dir`].
pub fn slot_ref_path(slot_hash: u64, suffix: &str) -> Result<String> {
    let key = (slot_hash, suffix.to_string());
    if let Some(p) = synth_cache().lock().unwrap().get(&key) {
        return Ok(p.clone());
    }
    let p = synthesize_path(slot_hash, slot_prefix(suffix), suffix)?;
    synth_cache().lock().unwrap().insert(key.clone(), p.clone());
    persist_one(&key, &p);
    Ok(p)
}

/// [`slot_ref_path`] for many `(slot hash, suffix)` pairs: cached pairs are answered under one
/// lock, misses are synthesized in parallel, then cached together and flushed to disk once.
pub fn slot_ref_paths(jobs: &[(u64, String)]) -> Result<HashMap<(u64, String), String>> {
    use rayon::prelude::*;
    let mut uniq: Vec<(u64, String)> = jobs.to_vec();
    uniq.sort();
    uniq.dedup();
    let mut out: SynthMap = HashMap::with_capacity(uniq.len());
    let mut misses: Vec<SynthKey> = Vec::new();
    {
        let c = synth_cache().lock().unwrap();
        for k in uniq {
            match c.get(&k) {
                Some(p) => {
                    out.insert(k, p.clone());
                }
                None => misses.push(k),
            }
        }
    }
    if misses.is_empty() {
        return Ok(out);
    }
    let solved: Vec<(SynthKey, Result<String>)> = misses
        .into_par_iter()
        .map(|k| {
            let p = synthesize_path(k.0, slot_prefix(&k.1), &k.1);
            (k, p)
        })
        .collect();
    let mut first_err = None;
    let mut fresh = false;
    {
        let mut c = synth_cache().lock().unwrap();
        for (k, p) in solved {
            match p {
                Ok(p) => {
                    c.entry(k.clone()).or_insert_with(|| p.clone());
                    out.insert(k, p);
                    fresh = true;
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
    }
    if fresh {
        CACHE_DIRTY.store(true, Ordering::SeqCst);
        flush_cache();
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(out),
    }
}
