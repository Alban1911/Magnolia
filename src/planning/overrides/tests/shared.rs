//! Shared stock chunks and Wwise bank IDs.

use super::*;
use std::borrow::Cow;
use std::collections::BTreeSet;

#[test]
fn moved_banks_take_their_bank_id_references_along() {
    use crate::formats::propbin::{
        bnk_referenced_bank_ids, bnk_stid_entries,
        tests::{bank, with_stid},
        wwise_hash, BankTarget,
    };
    let root = tmp_root("plan_bank");
    let (a_path, b_path, c_path) =
        ("assets/sounds/shared/a_events.bnk", "assets/sounds/shared/b_events.bnk", "assets/sounds/shared/c_events.bnk");
    let (a_id, b_id, c_id) = (wwise_hash("a_events"), wwise_hash("b_events"), wwise_hash("c_events"));
    let install = |b_refs_a: bool| {
        let b = if b_refs_a {
            with_stid(bank(145, b_id, &[(b_id, 0, 0), (a_id, 0, 0)]), &[(a_id, "a_events")])
        } else {
            bank(145, b_id, &[(b_id, 0, 0)])
        };
        fake_install(
            &root,
            &[(
                "DATA/FINAL/Shared.wad.client",
                vec![
                    (a_path, 3, bank(145, a_id, &[(a_id, 0, 0)])),
                    (b_path, 3, b),
                    ("data/shared/sounds.bin", 3, bin_with_refs(&[a_path, b_path], true)),
                ],
            )],
        );
    };
    // The mod's A is much bigger than its slot: relocated, so its ID changes.
    let mut big_a = bank(145, a_id, &[(a_id, 0, 0)]);
    big_a.extend(noise(b"PAD!", 9000, 3));
    let ins_a = [input("shared.wad.client", a_path, &big_a)];

    // Stock bank B references A with a STID entry shorter than a synthesized stem (8 < 27), so B
    // outgrows its stock slot's `usz` and must relocate too: pulled in, relocated, and sounds.bin
    // is rewritten for both A and B!
    install(true);
    let gi = GameIndex::build(&root).unwrap();
    let p = plan(&ins_a, &env_of(&gi)).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert!(
        p.files.iter().any(|f| f.path_hash == wad::path_hash(b_path) && f.input.is_none() && f.is_relocated()),
        "stock bank B should be pulled in and relocated: {:?}",
        p.files.iter().map(|f| (&f.label, &f.placement)).collect::<Vec<_>>()
    );
    // Assign & finalize: both A and B get container slots, and B's Play action + STID follow A's
    // new ID and stem while B's own ID and self Play action follow B's new slot.
    let cw = container(vec![
        cslot("assets/slot/a.bin", 3, 20_000, 18_000),
        cslot("assets/slot/b.bin", 3, 20_000, 18_000),
        cslot("assets/slot/bin.bin", 3, 20_000, 18_000),
    ]);
    let asg = assign(&p, &cw, true).unwrap().expect("fits");
    assert_eq!(asg.bank_ids.len(), 2, "{:?}", asg.bank_ids);
    let a_target = &asg.bank_ids[&a_id];
    let b_target = &asg.bank_ids[&b_id];
    let tocs = toc_of(&cw);
    let writes = finalize_container(&p, &asg, &|h| tocs.get(&h).copied()).unwrap();
    let b_slot =
        asg.slots.iter().position(|s| p.files[s.files[0]].path_hash == wad::path_hash(b_path)).expect("B slot");
    let b_written = writes.iter().find(|w| w.slot == b_slot).unwrap();
    let b_dec = zstd::bulk::decompress(&b_written.bytes, b_written.entry.usz as usize + 64).unwrap();
    assert_eq!(bank_id(&b_dec), Some(b_target.id));
    assert_eq!(bnk_referenced_bank_ids(&b_dec), vec![b_target.id, a_target.id]);
    assert_eq!(bnk_stid_entries(&b_dec), vec![(a_target.id, a_target.stem.clone())]);

    // When stock bank B has NO STID (so remapping keeps its exact length) and fits its stock slot,
    // B is pulled in and rewritten in place without needing a container slot or BIN rewrite.
    fake_install(
        &root,
        &[(
            "DATA/FINAL/Shared.wad.client",
            vec![
                (a_path, 3, bank(145, a_id, &[(a_id, 0, 0)])),
                (b_path, 3, bank(145, b_id, &[(b_id, 0, 0), (a_id, 0, 0)])),
                ("data/shared/sounds.bin", 3, bin_with_refs(&[a_path], true)),
            ],
        )],
    );
    let gi = GameIndex::build(&root).unwrap();
    let p = plan(&ins_a, &env_of(&gi)).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    assert!(
        p.files.iter().any(|f| f.path_hash == wad::path_hash(b_path)
            && f.input.is_none()
            && matches!(f.placement, Placement::InPlace { .. })),
        "stock bank B should stay in place when it still fits: {:?}",
        p.files.iter().map(|f| (&f.label, &f.placement)).collect::<Vec<_>>()
    );

    // When stock bank B must relocate (STID grows) but NO BIN names B, relocating A is refused and
    // B is cleaned out of the plan.
    fake_install(
        &root,
        &[(
            "DATA/FINAL/Shared.wad.client",
            vec![
                (a_path, 3, bank(145, a_id, &[(a_id, 0, 0)])),
                (b_path, 3, with_stid(bank(145, b_id, &[(b_id, 0, 0), (a_id, 0, 0)]), &[(a_id, "a_events")])),
                ("data/shared/sounds.bin", 3, bin_with_refs(&[a_path], true)),
            ],
        )],
    );
    let gi = GameIndex::build(&root).unwrap();
    let p = plan(&ins_a, &env_of(&gi)).unwrap();
    let err = p.unhandled_error().expect("refused when referencing stock bank has no BIN");
    assert!(err.contains("changes its bank ID") && err.contains(&format!("{:016x}", wad::path_hash(b_path))), "{err}");
    assert!(p.files.is_empty(), "orphaned stock files should be cleaned up: {:?}", p.files.len());

    // 2-hop transitive chain (C -> B -> A, like Kai'Sa): relocating A pulls in B (relocated),
    // which pulls in C (relocated), and sounds.bin is rewritten for all three.
    fake_install(
        &root,
        &[(
            "DATA/FINAL/Shared.wad.client",
            vec![
                (a_path, 3, bank(145, a_id, &[(a_id, 0, 0)])),
                (b_path, 3, with_stid(bank(145, b_id, &[(b_id, 0, 0), (a_id, 0, 0)]), &[(a_id, "a_events")])),
                (c_path, 3, with_stid(bank(145, c_id, &[(c_id, 0, 0), (b_id, 0, 0)]), &[(b_id, "b_events")])),
                ("data/shared/sounds.bin", 3, bin_with_refs(&[a_path, b_path, c_path], true)),
            ],
        )],
    );
    let gi = GameIndex::build(&root).unwrap();
    let p = plan(&ins_a, &env_of(&gi)).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    for path in [a_path, b_path, c_path] {
        assert!(
            p.files.iter().any(|f| f.path_hash == wad::path_hash(path) && f.is_relocated()),
            "{path} should be relocated"
        );
    }

    // No stock bank references A: nothing pulled in.
    install(false);
    let gi = GameIndex::build(&root).unwrap();
    assert!(plan(&ins_a, &env_of(&gi)).unwrap().unplaceable.is_empty());

    // Direct remap helper check: HIRC Play action and STID both follow, own ID stays.
    let b_mod = with_stid(bank(145, b_id, &[(a_id, 0, 0), (b_id, 0, 0)]), &[(a_id, "a_events")]);
    let ids = bank_id_map([(big_a.as_slice(), "assets/magnolia/x/abc_events.bnk")].into_iter());
    assert_eq!(ids, [(a_id, BankTarget::from_path("assets/magnolia/x/abc_events.bnk"))].into_iter().collect());
    let b_out = with_bank_refs(&b_mod, &ids);
    assert_eq!(bnk_referenced_bank_ids(&b_out), vec![wwise_hash("abc_events"), b_id]);
    assert_eq!(bnk_stid_entries(&b_out), vec![(wwise_hash("abc_events"), "abc_events".to_string())]);
    assert_eq!(bank_id(&b_out), Some(b_id));
    assert!(matches!(with_bank_refs(b"not a bank", &ids), Cow::Borrowed(_)));
    std::fs::remove_dir_all(&root).ok();
}

/// Stock banks that load a moved bank by ID are searched in every WAD of the played modes (here
/// Global.wad, outside the owner's WADs): refused. A bank of a WAD whose own load condition ships the
/// moved path loads that copy: left alone.
#[test]
fn bank_id_references_are_searched_in_every_played_wad() {
    use crate::formats::propbin::{tests::bank, wwise_hash};
    let root = tmp_root("plan_bank_all");
    let a_path = "assets/sounds/wwise2016/sfx/characters/zed/skins/base/zed_base_sfx_events.bnk";
    let a_id = wwise_hash("zed_base_sfx_events");
    let (g_id, h_id) = (wwise_hash("global_events"), wwise_hash("ahri_events"));
    let install = |global_refs: bool| {
        let g =
            if global_refs { bank(145, g_id, &[(g_id, 0, 0), (a_id, 0, 0)]) } else { bank(145, g_id, &[(g_id, 0, 0)]) };
        fake_install(
            &root,
            &[
                (
                    "DATA/FINAL/Champions/Zed.wad.client",
                    vec![(a_path, 3, bank(145, a_id, &[(a_id, 0, 0)])), (SKIN_BIN, 3, bin_with_refs(&[a_path], true))],
                ),
                ("DATA/FINAL/Global.wad.client", vec![("assets/sounds/global_events.bnk", 3, g)]),
                // Ahri ships her own copy of the path: her bank loads that copy.
                (
                    "DATA/FINAL/Champions/Ahri.wad.client",
                    vec![
                        (a_path, 3, bank(145, a_id, &[(a_id, 0, 0)])),
                        ("assets/sounds/ahri_events.bnk", 3, bank(145, h_id, &[(h_id, 0, 0), (a_id, 0, 0)])),
                    ],
                ),
            ],
        );
    };
    let mut big_a = bank(145, a_id, &[(a_id, 0, 0)]);
    big_a.extend(noise(b"PAD!", 9000, 3));
    let ins = [input("zed.wad.client", a_path, &big_a)];
    install(true);
    let gi = GameIndex::build(&root).unwrap();
    let p = plan(&ins, &env_of(&gi)).unwrap();
    let err = p.unhandled_error().expect("refused");
    assert!(err.contains("changes its bank ID") && err.contains("global.wad.client:"), "{err}");
    assert!(!err.contains("ahri.wad.client:"), "{err}");
    install(false);
    let gi = GameIndex::build(&root).unwrap();
    let p = plan(&ins, &env_of(&gi)).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    std::fs::remove_dir_all(&root).ok();
}

/// A stock chunk shared by several paths. Writing it in place locks every alias, warns about
/// the aliases the mod does not override, writes identical overrides once and refuses
/// different ones; a stock BIN alias of a BIN the plan already writes is not written twice.
#[test]
fn shared_chunks_lock_every_alias() {
    let root = tmp_root("plan_alias");
    let (a, b, c) = ("assets/ux/a.tex", "assets/ux/b.tex", "assets/ux/c.dds");
    let (bin1, bin2) = ("data/ux/one.bin", "data/ux/two.bin");
    let ui = "DATA/FINAL/UI.wad.client";
    fake_install(
        &root,
        &[(
            ui,
            vec![
                (a, 3, noise(b"TEX\0", 1000, 1)),
                (b, 3, noise(b"TEX\0", 1000, 2)),
                (c, 3, noise(b"DDS ", 1000, 3)),
                (bin1, 3, bin_with_refs(&[c], true)),
                (bin2, 3, bin_with_refs(&[c], false)),
            ],
        )],
    );
    share_chunk(&root, ui, a, b);
    share_chunk(&root, ui, bin1, bin2);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let ui_low = ui.to_ascii_lowercase();
    let new_a = noise(b"TEX\0", 1000, 9);
    let p = plan(&[input("ui.wad.client", a, &new_a)], &env).unwrap();
    assert!(matches!(placement_of(&p, "a.tex"), Placement::InPlace { .. }));
    assert_eq!(
        p.stock_writes(),
        vec![(ui_low.clone(), wad::path_hash(a)), (ui_low.clone(), wad::path_hash(b))]
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
    );
    assert!(
        p.warnings.iter().any(|w| w.contains("share their stored data") && w.contains("a.tex (1 other path(s))")),
        "{:?}",
        p.warnings
    );
    // Both paths with the same content: one write, nothing changes behind the mod's back.
    let p = plan(&[input("ui.wad.client", a, &new_a), input("ui.wad.client", b, &new_a)], &env).unwrap();
    assert_eq!(p.files.len(), 1);
    assert!(
        p.unplaceable.is_empty() && !p.warnings.iter().any(|w| w.contains("share their stored data")),
        "{:?}",
        p.warnings
    );
    // Different content on one chunk, which no BIN names: refused.
    let new_b = noise(b"TEX\0", 1000, 10);
    let p = plan(&[input("ui.wad.client", a, &new_a), input("ui.wad.client", b, &new_b)], &env).unwrap();
    let err = p.unhandled_error().expect("refused");
    assert!(err.contains("one in-place write cannot hold both"), "{err}");
    // When BINs load both, both move and the chunk keeps its stock bytes.
    let (d, bin3) = ("assets/ux/d.dds", "data/ux/three.bin");
    let root3 = tmp_root("plan_alias3");
    fake_install(
        &root3,
        &[(
            ui,
            vec![
                (c, 3, noise(b"DDS ", 1000, 3)),
                (d, 3, noise(b"DDS ", 1000, 4)),
                (bin3, 3, bin_with_refs(&[c, d], true)),
            ],
        )],
    );
    share_chunk(&root3, ui, c, d);
    let gi3 = GameIndex::build(&root3).unwrap();
    let env3 = PlanEnv::new(&gi3, "fr_FR", Vec::new());
    let (new_c, new_d) = (noise(b"DDS ", 900, 21), noise(b"DDS ", 900, 22));
    let p = plan(&[input("ui.wad.client", c, &new_c), input("ui.wad.client", d, &new_d)], &env3).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    for (f, want) in [("c.dds", &new_c), ("d.dds", &new_d)] {
        assert!(matches!(placement_of(&p, f), Placement::Relocated { .. }));
        assert!(p.files.iter().any(|x| x.label.ends_with(f) && x.data.as_ref() == &want[..] && x.referrers.len() == 1));
    }
    assert_eq!(p.stock_writes(), vec![(ui_low.clone(), wad::path_hash(bin3))]);
    std::fs::remove_dir_all(&root3).ok();
    // A relocated texture named by two BIN paths stored in one chunk: that chunk is written once.
    let big_c = noise(b"DDS ", 9000, 11);
    let p = plan(&[input("ui.wad.client", c, &big_c)], &env).unwrap();
    assert!(p.unplaceable.is_empty(), "{:?}", p.unplaceable);
    let bins: Vec<&PlannedFile> = p.files.iter().filter(|f| f.input.is_none()).collect();
    assert_eq!(bins.len(), 1, "{:?}", p.files.iter().map(|f| &f.label).collect::<Vec<_>>());
    let w = p.stock_writes();
    assert!(
        w.contains(&(ui_low.clone(), wad::path_hash(bin1))) && w.contains(&(ui_low.clone(), wad::path_hash(bin2))),
        "{w:?}"
    );
    std::fs::remove_dir_all(&root).ok();
}

/// The rule for the skin and UI appliers: [`shared_chunks`] over their stock writes.
#[test]
fn shared_chunk_rule_for_other_appliers() {
    let root = tmp_root("chunk_rule");
    let (a, b) = ("assets/characters/zed/skins/skin1/a.tex", "assets/characters/zed/skins/skin3/a.tex");
    let zed = "DATA/FINAL/Champions/Zed.wad.client";
    fake_install(
        &root,
        &[(
            zed,
            vec![(a, 3, noise(b"TEX\0", 900, 1)), (b, 3, noise(b"TEX\0", 900, 2)), (SKN, 3, noise(b"SKN!", 900, 3))],
        )],
    );
    share_chunk(&root, zed, a, b);
    let gi = GameIndex::build(&root).unwrap();
    let toc = gi.toc(zed).unwrap();
    let (ea, eb, es) = (
        *toc.get(wad::path_hash(a)).unwrap(),
        *toc.get(wad::path_hash(b)).unwrap(),
        *toc.get(wad::path_hash(SKN)).unwrap(),
    );
    let (x, y) = (noise(b"TEX\0", 900, 5), noise(b"TEX\0", 900, 6));
    let zl = zed.to_ascii_lowercase();
    let w = |e: TocEntry, c: &'static [u8], label: &'static str| ChunkWrite {
        wad_rel: zed,
        entry: e,
        content: c,
        from_mod: true,
        label,
    };
    let x: &'static [u8] = Box::leak(x.into_boxed_slice());
    let y: &'static [u8] = Box::leak(y.into_boxed_slice());
    // One write: both paths locked, the other skin's texture changes too (warning).
    let none = HashMap::new();
    let r = shared_chunks(&gi, &[w(ea, x, "a"), w(es, y, "skn")], &none).unwrap().unwrap();
    assert_eq!(r.keys.len(), 3);
    assert!(r.keys.contains(&(zl.clone(), wad::path_hash(b))));
    assert!(
        r.warning.as_deref().is_some_and(|w| w.starts_with("1 file(s)") && w.contains("a (1 other path(s))")),
        "{:?}",
        r.warning
    );
    // Two writes of one chunk: once when identical, refused when not.
    let r = shared_chunks(&gi, &[w(ea, x, "a"), w(eb, x, "b")], &none).unwrap().unwrap();
    assert_eq!(r.duplicates, vec![1]);
    assert!(r.warning.is_none());
    assert!(shared_chunks(&gi, &[w(ea, x, "a"), w(eb, y, "b")], &none)
        .unwrap()
        .unwrap_err()
        .contains("different content"));
    // The mod gives the alias other content (placed elsewhere): the in-place write would replace it.
    let mods: HashMap<(String, u64), &[u8]> =
        [((zl.clone(), wad::path_hash(a)), x), ((zl.clone(), wad::path_hash(b)), y)].into_iter().collect();
    assert!(shared_chunks(&gi, &[w(ea, x, "a")], &mods).unwrap().unwrap_err().contains("other content"));
    // Shipped as it is in the game: like a path the mod does not have.
    let stock_b = gi.read_entry(zed, &eb).unwrap();
    let mods: HashMap<(String, u64), &[u8]> =
        [((zl.clone(), wad::path_hash(a)), x), ((zl.clone(), wad::path_hash(b)), stock_b.as_slice())]
            .into_iter()
            .collect();
    let r = shared_chunks(&gi, &[w(ea, x, "a")], &mods).unwrap().unwrap();
    assert!(r.warning.as_deref().is_some_and(|w| w.contains("a (1 other path(s))")), "{:?}", r.warning);
    // A stock BIN rewrite means the same for every alias: locked, no warning.
    let stock = ChunkWrite { from_mod: false, ..w(ea, x, "a") };
    let r = shared_chunks(&gi, &[stock], &none).unwrap().unwrap();
    assert_eq!(r.keys.len(), 2);
    assert!(r.warning.is_none());
    std::fs::remove_dir_all(&root).ok();
}

/// A mod changes one of two paths stored in one chunk and ships the other as it is in the game: the
/// other changes too, and the warning says so as when the mod does not have it.
#[test]
fn an_unmodified_file_stored_with_a_changed_one_is_reported() {
    let root = tmp_root("same_alias");
    let (a, b) = ("assets/ux/a.dds", "assets/ux/b.dds");
    let ui = "DATA/FINAL/UI.wad.client";
    let stock = noise(b"DDS ", 1000, 1);
    fake_install(
        &root,
        &[(
            ui,
            vec![
                (a, 3, stock.clone()),
                (b, 3, noise(b"DDS ", 1000, 2)),
                ("data/ux/one.bin", 3, bin_with_refs(&[a, b], true)),
            ],
        )],
    );
    share_chunk(&root, ui, a, b);
    let gi = GameIndex::build(&root).unwrap();
    let env = env_of(&gi);
    let new_a = noise(b"DDS ", 900, 9);
    for files in [
        vec![input("ui.wad.client", a, &new_a)],
        vec![input("ui.wad.client", a, &new_a), input("ui.wad.client", b, &stock)],
    ] {
        let p = plan(&files, &env).unwrap();
        assert!(p.unplaceable.is_empty() && p.files.len() == 1);
        assert!(p.warnings.iter().any(|w| w.contains("share their stored data")), "{:?}", p.warnings);
    }
    std::fs::remove_dir_all(&root).ok();
}
