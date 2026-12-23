//! Tests of the override engine on fake installs, one file per topic.

use super::test_support::*;
use super::*;
use crate::catalog::{ContainerSlot, ContainerWad};
use crate::formats::wad::{self, TocEntry};
use crate::game::index::GameIndex;
use crate::packing::pathsynth::RefPaths;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

mod boot;
mod plan;
mod referrers;
mod resolve;
mod shared;
mod slots;

fn input<'a>(wad: &'a str, path: &'a str, data: &'a [u8]) -> OverrideInput<'a> {
    OverrideInput { wad, path_hash: wad::path_hash(path), path: Some(path), data }
}

fn env_of(gi: &GameIndex) -> PlanEnv<'_> {
    PlanEnv::new(gi, "fr_FR", Vec::new())
}

fn placement_of<'p>(p: &'p OverridePlan, label_end: &str) -> &'p Placement {
    &p.files
        .iter()
        .find(|f| f.label.ends_with(label_end))
        .unwrap_or_else(|| panic!("no file {label_end}: {:?}", p.files.iter().map(|f| &f.label).collect::<Vec<_>>()))
        .placement
}

const SKN: &str = "assets/characters/zed/skins/base/zed.skn";

const SKN2: &str = "assets/characters/zed/skins/base/zed_alt.skn";

const SKIN_BIN: &str = "data/characters/zed/skins/skin0.bin";

const LOOSE: &str = "assets/characters/zed/loose.dat";

const FONT_CFG: &str = "ux/fonts";

const FONTS: [&str; 4] =
    ["assets/ux/fonts/small.ttf", "assets/ux/fonts/other.otf", "assets/ux/fonts/large.ttf", "assets/ux/fonts/wide.ttf"];

fn zed_install(root: &Path) {
    fake_install(
        root,
        &[
            (
                "DATA/FINAL/Champions/Zed.wad.client",
                vec![
                    (SKN, 3, noise(&[0x33, 0x22, 0x11, 0x00], 3000, 1)),
                    (SKN2, 4, noise(&[0x33, 0x22, 0x11, 0x00], 3000, 9)),
                    (SKIN_BIN, 3, bin_with_refs(&[SKN, SKN2], true)),
                    (LOOSE, 3, noise(b"LOOS", 2000, 2)),
                ],
            ),
            (
                "DATA/FINAL/Champions/Zed.fr_FR.wad.client",
                vec![(
                    "assets/sounds/wwise2016/vo/en_us/characters/zed/skins/base/zed_base_vo_audio.wpk",
                    0,
                    noise(b"r3d2\x01\x00\x00\x00", 5000, 3),
                )],
            ),
            ("DATA/FINAL/UI.wad.client", vec![("assets/ux/x.tex", 3, noise(b"TEX\0", 1000, 4))]),
        ],
    );
}

fn cslot(p: &str, t: u8, u: u64, c: u64) -> ContainerSlot {
    ContainerSlot { p: p.to_string(), h: format!("{:016x}", wad::path_hash(p)), t, u, c }
}

fn container(slots: Vec<ContainerSlot>) -> ContainerWad {
    ContainerWad {
        id: "test".into(),
        patch: "0.0".into(),
        wad_path: "Test.wad.client".into(),
        slots,
        ..Default::default()
    }
}

/// The assignment of `plan` to any slot of `cw`, without custom shaders.
fn assign(
    plan: &OverridePlan,
    cw: &ContainerWad,
    tight: bool,
) -> anyhow::Result<std::result::Result<SlotAssignment, AssignFailure>> {
    let opts = AssignOptions { tight, paths: RefPaths::Real, given: None };
    assign_with_shaders(plan, cw, &|_, _| true, opts, &BTreeMap::new())
}

/// A type-3 entry with a made-up checksum.
fn type3_entry(path_hash: u64, usz: u32, csz: u32) -> TocEntry {
    TocEntry {
        path_hash,
        off: 0,
        csz,
        usz,
        typ: wad::TYPE_ZSTD,
        subchunk_count: 0,
        duplicate: false,
        first_subchunk: 0,
        checksum: 0x1234_5678_9abc_def0,
    }
}

/// The TOC of `cw`, with made-up checksums.
fn toc_of(cw: &ContainerWad) -> HashMap<u64, TocEntry> {
    let entry = |(i, s): (usize, &ContainerSlot)| {
        let e = type3_entry(s.hash().unwrap(), s.u as u32, s.c as u32);
        (e.path_hash, TocEntry { off: 1000 * i as u32, typ: s.t, checksum: 0xABCD_0000 + i as u64, ..e })
    };
    cw.slots.iter().enumerate().map(entry).collect()
}
