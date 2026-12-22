use super::cache::*;
use super::download::plan_requests;
use super::parse::parse;
use super::ChunkRef;
use std::fs;

/// A cached container of the right size but with corrupt data (or a TOC that is not the published one)
/// is never used; it is downloaded again.
#[test]
fn cached_container_is_verified_before_use() {
    use crate::planning::overrides::test_support::{fake_install, noise, tmp_root};
    let root = tmp_root("rman_verify");
    fake_install(
        &root.join("src"),
        &[("x.wad.client", vec![("a.bin", 0, noise(b"PROP", 300, 1)), ("b.bin", 3, noise(b"PROP", 300, 2))])],
    );
    let good = fs::read(root.join("src/x.wad.client")).unwrap();
    let size = good.len() as u64;
    let cache = root.join("cache");
    fs::create_dir_all(cache.join("wads")).unwrap();
    let dest = cached_wad_path(&cache, "9.9", "X.wad.client");

    // Intact: used from the cache.
    fs::write(&dest, &good).unwrap();
    assert!(usable_cached(&dest, size, None));
    assert!(verify_container_bytes(&good, size, Some(&good[..272 + 64])).is_ok());
    assert_eq!(
        ensure_cached_wad(&cache, "9.9", "X.wad.client", "DATA/FINAL/X.wad.client", "unused", size).unwrap(),
        dest,
        "no download"
    );

    // Same size, corrupt data: refused and removed (ensure_cached_wad then downloads it again).
    let mut bad = good.clone();
    let last = bad.len() - 1;
    bad[last] ^= 0xFF;
    fs::write(&dest, &bad).unwrap();
    assert!(!usable_cached(&dest, size, None));
    assert!(!dest.exists(), "the corrupt file is not kept");
    assert!(verify_container_bytes(&bad, size, None).unwrap_err().to_string().contains("checksum"));

    // A TOC that is not the published one (header + TOC known from the catalog refresh).
    let mut other_head = good[..272 + 64].to_vec();
    other_head[300] ^= 1;
    assert!(verify_container_bytes(&good, size, Some(&other_head)).unwrap_err().to_string().contains("published"));
    let _ = fs::remove_dir_all(&root);
}

/// Chunks of one bundle share a request while they are close together and the request stays small.
#[test]
fn nearby_chunks_share_a_request() {
    let chunk = |bundle, offset, csz| ChunkRef { bundle, offset, csz, usz: 1 };
    let refs = [
        chunk(1, 5000, 100),
        chunk(2, 0, 10),
        chunk(1, 0, 1000),
        chunk(1, 1 << 20, 1 << 20),
        chunk(1, 2 << 20, 15 << 20),
        chunk(1, 17 << 20, 1),
    ];
    let mut reqs: Vec<_> = plan_requests(&refs).into_iter().map(|r| (r.chunks, r.start, r.end)).collect();
    reqs.sort();
    assert_eq!(
        reqs,
        [(vec![1], 0, 10), (vec![2, 0], 0, 5100), (vec![3, 4], 1 << 20, 17 << 20), (vec![5], 17 << 20, (17 << 20) + 1),]
    );
}

/// A manifest cut short or with an offset that leads nowhere is an error, not a crash.
#[test]
fn a_damaged_manifest_is_refused() {
    let file = |body: &[u8]| {
        let body = zstd::encode_all(body, 3).unwrap();
        let mut raw = b"RMAN\x02\x01\0\0".to_vec();
        raw.extend_from_slice(&16u32.to_le_bytes());
        raw.extend_from_slice(&(body.len() as u32).to_le_bytes());
        raw.extend_from_slice(&body);
        raw
    };
    // A root table without fields: no files at all.
    let empty = [8u32.to_le_bytes().as_slice(), &4u16.to_le_bytes(), &4u16.to_le_bytes(), &4i32.to_le_bytes()].concat();
    let parsed = parse(&file(&empty)).unwrap();
    assert!(parsed.files.is_empty() && parsed.chunks.is_empty());
    for cut in 0..empty.len() {
        assert!(parse(&file(&empty[..cut])).is_err(), "{cut} bytes");
    }
    // A list of bundles far outside the file.
    let mut far =
        [12u32.to_le_bytes().as_slice(), &[0; 2], &6u16.to_le_bytes(), &8u16.to_le_bytes(), &4u16.to_le_bytes()]
            .concat();
    far.extend_from_slice(&6i32.to_le_bytes());
    far.extend_from_slice(&u32::MAX.to_le_bytes());
    assert!(parse(&file(&far)).is_err());
    assert!(parse(&file(&empty)[..20]).is_err());
}
