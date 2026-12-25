//! Downloads from Riot's CDN.

use super::ChunkRef;
use crate::progress::Progress;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

const BUNDLE_BASE: &str = "https://lol.secure.dyn.riotcdn.net/channels/public/bundles";
/// Largest range asked for in one request: what a request that fails has to load again.
const MAX_RANGE: u64 = 4 << 20;
/// Requests of one download at the same time: with more, each waits longer for its part of a slow connection.
const AT_ONCE: usize = 6;
/// Chunks of a bundle this close together share a request.
const MAX_GAP: u64 = 64 << 10;

/// The network use of one operation: HTTP requests answered and body bytes received.
#[derive(Default)]
pub struct NetStats {
    requests: AtomicU64,
    bytes: AtomicU64,
    /// Nothing answered the first requests: the ones after them are not tried.
    offline: AtomicBool,
    progress: Option<Progress>,
}

impl NetStats {
    /// Counters that also tell `progress` the bytes received.
    pub(super) fn showing(progress: Progress) -> NetStats {
        NetStats { progress: Some(progress), ..Default::default() }
    }

    pub fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
    #[cfg(test)]
    pub(super) fn shown(&self) -> Option<String> {
        self.progress.as_ref()?.text()
    }
    /// The whole body of an answer.
    fn receive(&self, mut from: impl Read) -> std::io::Result<Vec<u8>> {
        let mut body = Vec::new();
        loop {
            let before = body.len();
            let read = from.by_ref().take(64 << 10).read_to_end(&mut body);
            if let Some(p) = &self.progress {
                p.add((body.len() - before) as u64);
            }
            if read.inspect_err(|_| self.lost(body.len()))? == 0 {
                self.requests.fetch_add(1, Ordering::Relaxed);
                self.bytes.fetch_add(body.len() as u64, Ordering::Relaxed);
                return Ok(body);
            }
        }
    }
    /// `bytes` that were received have to be received again.
    fn lost(&self, bytes: usize) {
        if let Some(p) = &self.progress {
            p.take_back(bytes as u64);
        }
    }
}

/// Shared HTTP agent (connection reuse across requests and threads). A request may take as long as it needs,
/// but not go silent.
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(30))
            .timeout_write(Duration::from_secs(30))
            .build()
    })
}

/// GET `url` (optionally the bytes from `range.0` up to `range.1`), with 3 attempts. Counts the
/// requests in `stats`.
pub fn http_get(url: &str, range: Option<(u64, u64)>, stats: &NetStats) -> Result<Vec<u8>> {
    let nothing_yet = || stats.requests() == 0;
    if nothing_yet() && stats.offline.load(Ordering::Relaxed) {
        bail!("GET {url} not tried: no connection");
    }
    let mut last = anyhow!("no answer");
    for _ in 0..3 {
        match get_once(url, range, stats) {
            Ok(body) => return Ok(body),
            Err(e) => last = e,
        }
    }
    if nothing_yet() && matches!(last.downcast_ref(), Some(ureq::Error::Transport(_))) {
        stats.offline.store(true, Ordering::Relaxed);
    }
    Err(last.context(format!("GET {url} failed")))
}

fn get_once(url: &str, range: Option<(u64, u64)>, stats: &NetStats) -> Result<Vec<u8>> {
    let mut req = agent().get(url);
    if let Some((start, end)) = range {
        req = req.set("Range", &format!("bytes={start}-{}", end - 1));
    }
    let resp = req.call()?;
    let status = resp.status();
    let body = stats.receive(resp.into_reader())?;
    let Some((start, end)) = range else {
        return Ok(body);
    };
    if status == 200 && body.len() as u64 >= end {
        // The server ignored the range.
        return Ok(body[start as usize..end as usize].to_vec());
    }
    let want = (end - start) as usize;
    if body.len() != want {
        stats.lost(body.len());
        bail!("short range response ({} of {want} bytes)", body.len());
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

/// Download `refs` from the CDN and return their decompressed bytes concatenated in order.
pub fn fetch_chunks(refs: &[ChunkRef], stats: &NetStats) -> Result<Vec<u8>> {
    let mut in_order = side_by_side(&plan_requests(refs), |req| req.fetch(refs, stats))?;
    in_order.sort_by_key(|(i, _)| *i);
    let mut out = Vec::with_capacity(in_order.iter().map(|(_, raw)| raw.len()).sum());
    in_order.iter().for_each(|(_, raw)| out.extend_from_slice(raw));
    Ok(out)
}

/// What `fetch` gives for each of `requests`, [`AT_ONCE`] at a time on threads of their own: rayon's have
/// better things to do than wait. The first error ends it.
pub(super) fn side_by_side<R: Sync, T: Send>(
    requests: &[R],
    fetch: impl Fn(&R) -> Result<Vec<T>> + Sync,
) -> Result<Vec<T>> {
    let next = AtomicUsize::new(0);
    let work = || {
        let mut got = Vec::new();
        while let Some(request) = requests.get(next.fetch_add(1, Ordering::Relaxed)) {
            got.extend(fetch(request).inspect_err(|_| next.store(requests.len(), Ordering::Relaxed))?);
        }
        Ok(got)
    };
    thread::scope(|s| {
        let threads: Vec<_> = requests.iter().take(AT_ONCE).map(|_| s.spawn(work)).collect();
        let parts: Vec<Result<Vec<T>>> =
            threads.into_iter().map(|t| t.join().unwrap_or_else(|p| std::panic::resume_unwind(p))).collect();
        Ok(parts.into_iter().collect::<Result<Vec<_>>>()?.into_iter().flatten().collect())
    })
}
