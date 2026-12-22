use super::*;

/// A WPK as the stock files are laid out: records right after the table, clips 8-byte aligned.
/// `gap`: extra zero bytes before the first record (half the stock files have 4).
fn wpk(clips: &[(u32, &[u8])], gap: usize) -> Vec<u8> {
    let mut d = b"r3d2\x01\0\0\0".to_vec();
    d.extend_from_slice(&(clips.len() as u32).to_le_bytes());
    let table = d.len();
    d.resize(table + 4 * clips.len() + gap, 0);
    let mut at = Vec::new();
    for (i, (id, clip)) in clips.iter().enumerate() {
        d.resize(d.len().next_multiple_of(ALIGN), 0);
        let pos = d.len();
        at.push(pos);
        d[table + 4 * i..table + 4 * i + 4].copy_from_slice(&(pos as u32).to_le_bytes());
        let name: Vec<u16> = format!("{id}.wem").encode_utf16().collect();
        d.extend_from_slice(&0u32.to_le_bytes());
        d.extend_from_slice(&(clip.len() as u32).to_le_bytes());
        d.extend_from_slice(&(name.len() as u32).to_le_bytes());
        d.extend(name.iter().flat_map(|c| c.to_le_bytes()));
    }
    for (&pos, (_, clip)) in at.iter().zip(clips) {
        d.resize(d.len().next_multiple_of(ALIGN), 0);
        let off = d.len() as u32;
        d[pos..pos + 4].copy_from_slice(&off.to_le_bytes());
        d.extend_from_slice(clip);
    }
    d
}

/// `(name, clip)` of every record, in table order: what the game can read from the file.
fn content(d: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let (recs, _) = records(d).expect("a valid WPK");
    recs.iter()
        .map(|r| {
            let n = rd(d, r.at + 8).unwrap();
            (d[r.at + 12..r.at + 12 + 2 * n].to_vec(), d[r.off..r.off + r.len].to_vec())
        })
        .collect()
}

#[test]
fn identical_clips_are_stored_once_and_every_record_reads_the_same() {
    let (a, b, c) = (vec![1u8; 1001], vec![2u8; 1001], vec![3u8; 77]);
    for gap in [0, 4] {
        let d = wpk(&[(30, &a), (10, &b), (20, &a), (40, &c), (50, &a), (60, &b)], gap);
        let out = share_duplicate_clips(&d).unwrap();
        assert_eq!(content(&out), content(&d), "same records, same order, same clips");
        // Three distinct clips stay, each aligned; the head is untouched but for the offsets.
        let (recs, end) = records(&out).unwrap();
        assert!(recs.iter().all(|r| r.off % ALIGN == 0));
        assert_eq!(recs.iter().map(|r| r.off).collect::<std::collections::BTreeSet<_>>().len(), 3);
        assert_eq!(out.len(), end.next_multiple_of(8) + 1008 + 1008 + 77);
        assert_eq!(&out[..12 + 24], &d[..12 + 24]);
        // Done once, there is nothing left to share.
        assert!(share_duplicate_clips(&out).is_none());
    }
}

#[test]
fn nothing_to_share_or_not_a_wpk_is_left_alone() {
    let (a, b) = (vec![1u8; 100], vec![2u8; 100]);
    assert!(share_duplicate_clips(&wpk(&[(1, &a), (2, &b)], 0)).is_none());
    assert!(share_duplicate_clips(&wpk(&[(1, &[]), (2, &[])], 0)).is_none(), "empty clips save nothing");
    assert!(share_duplicate_clips(&wpk(&[], 0)).is_none());
    let dup = wpk(&[(1, &a), (2, &a)], 0);
    assert!(share_duplicate_clips(&dup).is_some());
    let mut v2 = dup.clone();
    v2[4] = 2;
    assert!(share_duplicate_clips(&v2).is_none(), "unknown version");
    for magic in [&b"r3d2Mesh"[..], b"BKHD", b"", b"r3d2"] {
        assert!(share_duplicate_clips(magic).is_none());
    }
}

/// Truncated and damaged packages never panic, and whatever is accepted still reads the same.
#[test]
fn damaged_input_never_panics() {
    let a = vec![9u8; 64];
    let d = wpk(&[(1, &a), (2, &a), (3, &a)], 4);
    for n in 0..d.len() {
        assert!(share_duplicate_clips(&d[..n]).is_none(), "truncated to {n}");
    }
    for at in 0..d.len() {
        for v in [0u8, 1, 0x7F, 0xFF] {
            let mut m = d.clone();
            m[at] = v;
            if let Some(out) = share_duplicate_clips(&m) {
                assert_eq!(content(&out), content(&m), "byte {at} = {v}");
            }
        }
    }
}
