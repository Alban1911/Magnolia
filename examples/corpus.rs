//! Install each mod of a list, the way the app does (planned, given its slots, built from that plan), as a
//! dry run: nothing is written to the game. A line is one mod file; `a|b` is mod a on top of mod b, as one
//! mod; mods to install next to each other are separated by tabs.
//!
//! cargo run --release --example corpus -- <game_dir> <state_dir> <list.txt> [options]
//!   --reduction=<step>  lower the texture quality by this step at most (0 to 12); 12 without this option
//!   --hold              when done, wait for a line on stdin (to look at the memory the process keeps)
mod common;

use anyhow::{bail, Context, Result};
use common::Install;
use magnolia::formats::mod_reader::load_mod;
use magnolia::planning::classify::{classify_mod, default_skin_id};
use magnolia::planning::stack_solver::env::StackEnv;
use magnolia::planning::stack_solver::lab::{apply_stack, solve_least_reduced, MAX_REDUCTION};
use magnolia::planning::stack_solver::{check_sizes, conditions_in, ModDescriptor};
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
        let file = |f: &str| Path::new(f.trim()).file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let name = line.split(['\t', '|']).map(file).collect::<Vec<_>>().join(" + ");
        println!("\n=== {name}");
        println!("RESULT {name} | {}", try_line(line, reduction, &install, state_dir));
    }
    drop(install);
    if flags.iter().any(|f| f == "--hold") {
        println!("DONE");
        std::io::stdin().read_line(&mut String::new())?;
    }
    Ok(())
}

/// Install the mods of a line together, with their textures lowered `max` steps at most; how far that got,
/// and how long it took.
fn try_line(line: &str, max: u8, install: &Install, state_dir: &Path) -> String {
    let mods: Vec<ModDescriptor> = match line.split('\t').map(|m| descriptor(m, install)).collect::<Result<_>>() {
        Ok(m) => m,
        Err(e) => return format!("UNREADABLE | {e:#}"),
    };
    let env = StackEnv::new(&install.index, &install.catalog, &install.locale).keeping_open();
    let t = Instant::now();
    let mut asked: Vec<String> = Vec::new();
    let mut steps: Vec<u8> = Vec::new();
    let applied = solve_least_reduced(
        &mods,
        max,
        |d| {
            let t = Instant::now();
            let c = conditions_in(d, &env);
            let ok = if c.is_ok() { "" } else { " no" };
            asked.push(format!("{}:{:.1}s{ok}", d.reduction, t.elapsed().as_secs_f64()));
            c
        },
        |conditions| check_sizes(conditions, &env),
        |conditions| {
            steps = conditions.iter().map(|c| c.reduction).collect();
            conditions.iter().flat_map(|c| &c.warnings).for_each(|w| println!("  warn: {w}"));
            apply_stack(conditions, &env, state_dir, true)
        },
    );
    println!("steps asked for: {}", asked.join(", "));
    let time = t.elapsed().as_secs_f64();
    match applied {
        Ok((_, o)) => format!(
            "OK | {time:.1}s | step {steps:?} | mounts {} writes {} skipped {}",
            o.iter().map(|o| o.mounts.len()).sum::<usize>(),
            o.iter().map(|o| o.stock_writes.len()).sum::<usize>(),
            o.iter().map(|o| o.skipped.len()).sum::<usize>()
        ),
        Err(e) => format!("REFUSED | {time:.1}s | step {steps:?} | {:#}", e.error),
    }
}

/// The mod `files` (the first on top of the others), as the app names it.
fn descriptor(files: &str, install: &Install) -> Result<ModDescriptor> {
    let mut files = files.split('|').map(|f| PathBuf::from(f.trim()));
    let mod_path = files.next().expect("split gives one at least");
    let loaded = load_mod(&mod_path)?;
    let parts = classify_mod(&loaded, Some(&install.index), &[])?;
    let labels: Vec<String> = parts.parts.iter().map(|p| p.label()).collect();
    println!("{}: entries={} parts={labels:?}", loaded.meta.name, loaded.entries.len());
    Ok(ModDescriptor {
        id: mod_path.to_string_lossy().into_owned(),
        name: loaded.meta.name,
        mod_path,
        // The app does this when the mod is added to the library.
        skin_id: default_skin_id(&parts.skin_bins).unwrap_or(0),
        under: files.collect(),
        ..ModDescriptor::default()
    })
}
