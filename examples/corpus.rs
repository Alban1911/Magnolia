//! Install each mod of a list alone, the way the app does (planned, given its slots, built from that
//! plan), as a dry run: nothing is written to the game.
//!
//! cargo run --release --example corpus -- <game_dir> <state_dir> <list.txt> [options]
//!   --reduction=<step>  lower the texture quality by this step at most (0 to 6); 6 without this option
//!   --hold              when done, wait for a line on stdin (to look at the memory the process keeps)
mod common;

use anyhow::{bail, Context, Result};
use common::Install;
use magnolia::formats::mod_reader::load_mod;
use magnolia::planning::classify::{classify_mod, default_skin_id};
use magnolia::planning::stack_solver::env::StackEnv;
use magnolia::planning::stack_solver::lab::{apply_stack, lowest_step, MAX_REDUCTION};
use magnolia::planning::stack_solver::{conditions_in, ModDescriptor};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn main() -> Result<()> {
    let (flags, args): (Vec<String>, Vec<String>) = std::env::args().skip(1).partition(|a| a.starts_with("--"));
    let [game_dir, state_dir, list] = &args[..] else {
        bail!("usage: corpus <game_dir> <state_dir> <list.txt> [options]");
    };
    let reduction = match flags.iter().find_map(|f| f.strip_prefix("--reduction=")) {
        Some(step) => step.parse().context("--reduction")?,
        None => MAX_REDUCTION,
    };
    let state_dir = Path::new(state_dir);
    let install = common::open(Path::new(game_dir), state_dir)?;
    for line in std::fs::read_to_string(list)?.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let path = PathBuf::from(line);
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        println!("\n=== {name}");
        println!("RESULT {name} | {}", try_mod(&name, path, reduction, &install, state_dir));
    }
    drop(install);
    if flags.iter().any(|f| f == "--hold") {
        println!("DONE");
        std::io::stdin().read_line(&mut String::new())?;
    }
    Ok(())
}

/// Install one mod, with its textures lowered `max_reduction` steps at most; how far it got, and how
/// long that took.
fn try_mod(name: &str, mod_path: PathBuf, max_reduction: u8, install: &Install, state_dir: &Path) -> String {
    let loaded = match load_mod(&mod_path) {
        Ok(l) => l,
        Err(e) => return format!("LOAD-FAILED | {e:#}"),
    };
    let parts = match classify_mod(&loaded, Some(&install.index), &[]) {
        Ok(p) => p,
        Err(e) => return format!("CLASSIFY-FAILED | {e:#}"),
    };
    let labels: Vec<String> = parts.parts.iter().map(|p| p.label()).collect();
    println!("entries={} parts={labels:?}", loaded.entries.len());
    drop(loaded);
    let desc = ModDescriptor {
        id: name.to_string(),
        name: name.to_string(),
        mod_path,
        // The app does this when the mod is added to the library.
        skin_id: default_skin_id(&parts.skin_bins).unwrap_or(0),
        reduction: 0,
        without: Vec::new(),
    };
    let env = StackEnv::new(&install.index, &install.catalog, &install.locale).keeping_open();
    let t = Instant::now();
    let conditions = lowest_step(&desc, max_reduction, |d| conditions_in(d, &env));
    let check = t.elapsed().as_secs_f64();
    let conditions = match conditions {
        Ok(c) => c,
        Err(e) => return format!("REFUSED-PLAN | check {check:.1}s | {e:#}"),
    };
    if conditions.reduction > 0 {
        println!("texture quality lowered: step {}", conditions.reduction);
    }
    conditions.warnings.iter().for_each(|w| println!("  warn: {w}"));
    let t = Instant::now();
    let applied = apply_stack(&[conditions], &env, state_dir, true);
    let times = format!("check {check:.1}s install {:.1}s", t.elapsed().as_secs_f64());
    match applied {
        Ok((_, o)) => format!(
            "OK | {times} | mounts {} writes {} skipped {}",
            o[0].mounts.len(),
            o[0].stock_writes.len(),
            o[0].skipped.len()
        ),
        Err(e) => format!("REFUSED | {times} | {e:#}"),
    }
}
