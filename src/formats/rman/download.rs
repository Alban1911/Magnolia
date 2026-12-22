//! Downloads from Riot's CDN.

use super::ChunkRef;
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

const BUNDLE_BASE: &str = "https://lol.secure.dyn.riotcdn.net/channels/public/bundles";
/// Largest range asked for in one request.
const MAX_RANGE: u64 = 16 << 20;
/// Chunks of a bundle this close together share a request.
const MAX_GAP: u64 = 64 << 10;

/// Network counters for one operation (HTTP requests issued and body bytes received).
#[derive(Debug, Default)]
pub struct NetStats {
    requests: AtomicU64,
    bytes: AtomicU64,
}

impl NetStats {
    pub fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
    fn add(&self, bytes: usize) {
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

/// Shared HTTP agent (connection reuse across requests and threads).
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(90))
            .build()
    })
}

/// GET `url` (optionally the bytes from `range.0` up to `range.1`), with 3 attempts. Counts the
/// requests in `stats`.
pub fn http_get(url: &str, range: Option<(u64, u64)>, stats: &NetStats) -> Result<Vec<u8>> {
    let mut last_err = String::new();
    for _ in 0..3 {
        match get_once(url, range, stats) {
            Ok(body) => return Ok(body),
            Err(e) => last_err = e,
        }
    }
    bail!("GET {url} failed: {last_err}")
}

fn get_once(url: &str, range: Option<(u64, u64)>, stats: &NetStats) -> Result<Vec<u8>, String> {
    let mut req = agent().get(url);
    if let Some((start, end)) = range {
        req = req.set("Range", &format!("bytes={start}-{}", end - 1));
    }
    let resp = req.call().map_err(|e| e.to_string())?;
    let status = resp.status();
    let mut body = Vec::new();
    resp.into_reader().read_to_end(&mut body).map_err(|e| e.to_string())?;
    stats.add(body.len());
    let Some((start, end)) = range else {
        return Ok(body);
    };
    if status == 200 && body.len() as u64 >= end {
        // The server ignored the range.
        return Ok(body[start as usize..end as usize].to_vec());
    }
    let want = (end - start) as usize;
    if body.len() != want {
        return Err(format!("short range response ({} of {want} bytes)", body.len()));
    }
    Ok(body)
}

/// One request: the bytes `start..end` of a bundle, which hold these chunks (indexes into the list asked
/// for).
pub(super) struct RangeReq {
    bundle: u64,
    pub(super) start: u64,
    pub(super) end: u64,
    pub(super) chunks: Vec<usize>,
}

/// The requests that fetch `refs`: chunks of a bundle that are close together share one.
pub(super) fn plan_requests(refs: &[ChunkRef]) -> Vec<RangeReq> {
    let mut by_bundle: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, c) in refs.iter().enumerate() {
        by_bundle.entry(c.bundle).or_default().push(i);
    }
    let mut reqs: Vec<RangeReq> = Vec::new();
    for (bundle, mut list) in by_bundle {
        list.sort_by_key(|&i| refs[i].offset);
        for i in list {
            let (start, end) = (refs[i].offset, refs[i].offset + refs[i].csz as u64);
            match reqs.last_mut() {
                Some(r) if r.bundle == bundle && end.max(r.end) - r.start <= MAX_RANGE && start <= r.end + MAX_GAP => {
                    r.end = r.end.max(end);
                    r.chunks.push(i);
                }
                _ => reqs.push(RangeReq { bundle, start, end, chunks: vec![i] }),
            }
        }
    }
    reqs
}

impl RangeReq {
    /// Download the range; returns its chunks decompressed.
    fn fetch(&self, refs: &[ChunkRef], stats: &NetStats) -> Result<Vec<(usize, Vec<u8>)>> {
        let url = format!("{BUNDLE_BASE}/{:016X}.bundle", self.bundle);
        let body = http_get(&url, Some((self.start, self.end)), stats)?;
        let mut out = Vec::with_capacity(self.chunks.len());
        for &i in &self.chunks {
            let c = &refs[i];
            let s = (c.offset - self.start) as usize;
            let raw = zstd::bulk::decompress(&body[s..s + c.csz as usize], c.usz as usize)
                .with_context(|| format!("zstd decompress failed on chunk from {url}"))?;
            if raw.len() != c.usz as usize {
                bail!("chunk from {url} decompressed to {} bytes, expected {}", raw.len(), c.usz);
            }
            out.push((i, raw));
        }
        Ok(out)
    }
}

/// Download `refs` from the CDN and return their decompressed bytes concatenated in order. Requests run
/// in parallel.
pub fn fetch_chunks(refs: &[ChunkRef], stats: &NetStats) -> Result<Vec<u8>> {
    let pieces: Vec<Vec<(usize, Vec<u8>)>> =
        plan_requests(refs).par_iter().map(|req| req.fetch(refs, stats)).collect::<Result<_>>()?;
    let mut in_order: Vec<(usize, Vec<u8>)> = pieces.into_iter().flatten().collect();
    in_order.sort_by_key(|(i, _)| *i);
    let mut out = Vec::with_capacity(in_order.iter().map(|(_, raw)| raw.len()).sum());
    in_order.iter().for_each(|(_, raw)| out.extend_from_slice(raw));
    Ok(out)
}
