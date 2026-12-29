use super::*;

#[test]
fn inverses_are_correct() {
    assert_eq!(P1.wrapping_mul(P1_INV), 1);
    assert_eq!(P2.wrapping_mul(P2_INV), 1);
    assert_eq!(P3.wrapping_mul(P3_INV), 1);
}

#[test]
fn suffixes_and_slot_paths() {
    assert_eq!(ref_suffix("assets/sounds/wwise2016/vo/en_us/x/kassadin_base_vo_events.bnk"), "_events.bnk");
    assert_eq!(ref_suffix("ASSETS/A/B_audio.wpk"), "_audio.wpk");
    assert_eq!(ref_suffix("a/b/c.TEX"), ".tex");
    assert_eq!(ref_suffix("a/grasstint_srx.milkshake_env.dds"), ".dds");
    assert_eq!(ref_suffix("DATA/Characters/Kayn/Kayn.bin"), ".bin");
    assert_eq!(ref_suffix("0123456789abcdef"), "");
    let h = 0x0123_4567_89ab_cdefu64;
    let b = slot_ref_path(h, ".bin").unwrap();
    assert!(b.starts_with(BIN_PREFIX) && b.ends_with(".bin") && xxh64(b.as_bytes(), 0) == h, "{b}");
    let e = slot_ref_path(h, "_events.bnk").unwrap();
    assert!(e.starts_with(ASSET_PREFIX) && e.ends_with("_events.bnk") && e.len() <= MAX_SYNTH_LEN, "{e}");
    assert!(!e.contains("/vo/"));
    let many = slot_ref_paths(&[(1, ".tex".into()), (2, ".dds".into()), (1, ".tex".into())]).unwrap();
    // Redirect tables keep each name's extension, and the texture twin spelling's.
    let r = SlotRedirects::build(
        &[RedirectJob {
            keys: vec![(xxh64(b"a/b/c.tex", 0), Some("a/b/c.tex".into())), (77, None)],
            slot_hash: 5,
            default_suffix: ".dds".into(),
        }],
        RefPaths::Real,
    )
    .unwrap();
    assert!(r.map[&xxh64(b"a/b/c.tex", 0)].ends_with(".tex"));
    assert!(r.map[&77].ends_with(".dds"));
    let twin = r.twin(xxh64(b"a/b/c.dds", 0)).unwrap();
    assert!(twin.ends_with(".dds") && r.twin(77).is_none());
    for p in r.map.values().chain([twin]) {
        assert_eq!(xxh64(p.as_bytes(), 0), 5);
    }
    let clash = RedirectJob { keys: vec![(77, None)], slot_hash: 6, default_suffix: String::new() };
    assert!(SlotRedirects::build(&[clash.clone(), RedirectJob { slot_hash: 7, ..clash }], RefPaths::Real).is_err());
    assert_eq!(many.len(), 2);
    assert_eq!(xxh64(many[&(2, ".dds".to_string())].as_bytes(), 0), 2);
}

/// A stand-in has the length, the folder and the suffix of the real path, and other characters per slot.
#[test]
fn stand_ins_look_like_the_real_paths() {
    for suffix in [".bin", ".tex", "_events.bnk", ""] {
        let real = slot_ref_path(0x0123_4567_89ab_cdef, suffix).unwrap();
        let s = RefPaths::StandIn.get(0x0123_4567_89ab_cdef, suffix).unwrap();
        assert_eq!((s.len(), &s[..32]), (real.len(), &real[..32]));
        assert_eq!(s.len(), synth_len(suffix.len()));
        assert!(s.ends_with(suffix) && s[32..48].bytes().all(|b| CHARSET.contains(&b)));
        assert_ne!(s[32..48], RefPaths::StandIn.get(1, suffix).unwrap()[32..48]);
    }
    // The clash check goes by slot, not by path.
    let job = RedirectJob { keys: vec![(77, None)], slot_hash: 6, default_suffix: ".tex".into() };
    let mut r = SlotRedirects::build(&[job.clone(), job.clone()], RefPaths::StandIn).unwrap();
    assert!(r.extend(&[RedirectJob { slot_hash: 7, ..job }]).is_err());
}

#[test]
fn synthesized_paths_hash_to_target() {
    let targets = [
        xxh64(b"assets/characters/kayle/skins/skin01/animations/kayle_skin01_idle1.anm", 0),
        0x02e1_97f0_45bd_dd9a,
        0xffff_ffff_ffff_ffff,
        0,
    ];
    for t in targets {
        for sfx in [".tex", ".dds", "_events.bnk", ""] {
            let p = synthesize_path(t, "assets/magnolia/", sfx).unwrap();
            assert_eq!(xxh64(p.as_bytes(), 0), t, "{p}");
            assert_eq!(p, p.to_ascii_lowercase());
            assert!(p.ends_with(sfx) && p.starts_with("assets/magnolia/"));
        }
    }
}

/// The pre-odometer search (division per byte per try), kept to pin the visiting order.
fn synthesize_path_reference(target: u64, dir_prefix: &str, suffix: &str) -> String {
    let SynthSetup { prefix, h0, need_base } = synth_setup(target, dir_prefix, suffix).unwrap();
    let mut first = [0u8; 8];
    for counter in 0u64.. {
        let mut n = counter;
        for b in first.iter_mut() {
            *b = CHARSET[(n % CHARSET.len() as u64) as usize];
            n /= CHARSET.len() as u64;
        }
        let second = solve_second(h0, need_base, u64::from_le_bytes(first)).to_le_bytes();
        if second.iter().all(|&b| CHARSET_OK[b as usize]) {
            return finish(prefix, &first, &second, suffix, target).unwrap();
        }
    }
    unreachable!()
}

#[test]
fn odometer_matches_reference_search() {
    let targets = [
        xxh64(b"assets/characters/kayn/skins/skin08/kayn_skin08_tx_cm.tex", 0),
        0x02e1_97f0_45bd_dd9a,
        0xdead_beef_0bad_f00d,
        1,
    ];
    let others = [(BIN_PREFIX, ".bin"), (ASSET_PREFIX, "_audio.wpk"), ("", ""), (ASSET_PREFIX, "_events.bnk")];
    for (i, t) in targets.into_iter().enumerate() {
        // Every target with `.tex` and one other suffix (the reference is slow in debug builds).
        for (prefix, sfx) in [(ASSET_PREFIX, ".tex"), others[i]] {
            let fast = synthesize_path(t, prefix, sfx).unwrap();
            assert_eq!(fast, synthesize_path_reference(t, prefix, sfx), "{t:016x} {sfx}");
            assert_eq!(xxh64(fast.as_bytes(), 0), t, "{fast}");
            assert!(fast.starts_with(prefix) && fast.ends_with(sfx));
            assert_eq!(fast.len(), 32 + 16 + sfx.len(), "{fast}");
            // Deterministic: same input, same path.
            assert_eq!(fast, synthesize_path(t, prefix, sfx).unwrap());
        }
    }
    assert!(synthesize_path(1, "Assets/", ".tex").is_err());
    assert!(synthesize_path(1, ASSET_PREFIX, ".0123456789abcdef").is_err());
}

fn temp_cache_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("magnolia_pathsynth_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[test]
fn disk_cache_round_trip_and_corruption() {
    let dir = temp_cache_dir("roundtrip");
    let file = dir.join(CACHE_FILE);
    // Missing file: empty and clean.
    let mut m = SynthMap::new();
    assert_eq!(load_cache_file(&file, &mut m), (0, true));
    assert!(m.is_empty());

    let mut src = SynthMap::new();
    for (h, s) in [(0x0123_4567_89ab_cdefu64, ".bin"), (42, ".tex"), (42, "_events.bnk"), (7, "")] {
        src.insert((h, s.to_string()), synthesize_path(h, slot_prefix(s), s).unwrap());
    }
    save_cache_file(&file, &src).unwrap();
    assert!(file.exists());
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(".tmp");
    assert!(!PathBuf::from(tmp).exists());
    // Deterministic text: saving again gives the same bytes.
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(text, format_cache(&src));
    assert_eq!(text.lines().count(), src.len());

    let mut back = SynthMap::new();
    assert_eq!(load_cache_file(&file, &mut back), (src.len(), true));
    assert_eq!(back, src);

    // Corrupted lines are ignored and flag the file for a rewrite; good lines still load.
    let good = &src[&(42, ".tex".to_string())];
    let mut bad = text.clone();
    bad.push_str("not a cache line\n");
    bad.push_str(&format!("{:016x}\t.tex\t{}\n", 43u64, good)); // wrong hash
    bad.push_str(&format!("{:016x}\t.dds\t{}\n", 42u64, good)); // wrong suffix
    bad.push_str(&format!("{:016x}\t.tex\t{}\n", 42u64, good.to_ascii_uppercase())); // case
    bad.push_str(&format!("+{:015x}\t.tex\t{}\n", 42u64, good)); // malformed hex
    bad.push_str("\u{feff}\u{0}\t\t\n");
    bad.push_str(&format!("{:016x}\t.tex\t{}\r\n", 42u64, good)); // CRLF is fine
    bad.push_str(&format!("{:016x}\t.tex\t{}", 42u64, &good[..good.len() - 3])); // torn append
    std::fs::write(&file, &bad).unwrap();
    let mut back = SynthMap::new();
    let (n, clean) = load_cache_file(&file, &mut back);
    assert!(!clean);
    assert_eq!(n, src.len() + 1); // the saved lines and the CRLF duplicate
    assert_eq!(back, src);

    // Invalid UTF-8 never aborts the load.
    let mut raw = text.clone().into_bytes();
    raw.extend_from_slice(b"\xff\xfe\t.tex\tx\n");
    std::fs::write(&file, &raw).unwrap();
    let mut back = SynthMap::new();
    assert_eq!(load_cache_file(&file, &mut back), (src.len(), false));
    assert_eq!(back, src);

    // Existing in-memory entries win over the file's; appends load like saved lines.
    let mut pre = SynthMap::new();
    pre.insert((42, ".tex".to_string()), "keep".to_string());
    save_cache_file(&file, &SynthMap::new()).unwrap();
    for (k, p) in &src {
        append_cache_line(&file, k, p).unwrap();
    }
    assert_eq!(load_cache_file(&file, &mut pre), (src.len(), true));
    assert_eq!(pre[&(42, ".tex".to_string())], "keep");
    assert_eq!(pre.len(), src.len());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cache_line_validation() {
    let p = synthesize_path(9, BIN_PREFIX, ".bin").unwrap();
    let line = format_cache_line(&(9, ".bin".to_string()), &p);
    assert!(line.ends_with('\n'));
    assert_eq!(parse_cache_line(line.trim_end_matches('\n')), Some(((9, ".bin".to_string()), p.clone())));
    // A `.bin` slot path must live under BIN_PREFIX, other suffixes under ASSET_PREFIX.
    let a = synthesize_path(9, ASSET_PREFIX, ".bin").unwrap();
    assert!(!cache_entry_ok(9, ".bin", &a));
    assert!(cache_entry_ok(9, ".bin", &p));
    assert!(!cache_entry_ok(9, ".bin", &format!("{p}\tx")));
    assert_eq!(parse_cache_line(""), None);
    assert_eq!(parse_cache_line(&format!("{:016x}\t.bin", 9u64)), None);
}

#[test]
fn short_links_lead_to_their_slot() {
    let mut x = 1u64;
    let mut found = 0;
    for _ in 0..2_000 {
        x = xxh64(&x.to_le_bytes(), 7);
        let Some(link) = short_link(x) else { continue };
        assert_eq!((link.len(), xxh64(link.as_bytes(), 0)), (SHORT_LINK_LEN, x), "{link}");
        assert!(link.ends_with(".bin") && link.bytes().all(|b| b.is_ascii_graphic() && !b.is_ascii_uppercase()));
        found += 1;
    }
    // About one slot in 50 has one.
    assert!((15..80).contains(&found), "{found}");
    // A link of plain characters is found, and always the same one.
    assert_eq!(short_link(xxh64(b"5jc5fs3v2m.bin", 0)).as_deref(), Some("5jc5fs3v2m.bin"));
}
