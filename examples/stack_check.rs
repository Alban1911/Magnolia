//! Re-run the app's stack solve offline: the library mods given by id, planned with the app's state
//! folder (library, settings, catalog, downloads) against an install. Never writes game files, except
//! with `--apply` and `--restore-only`, which refuse an install under "Riot Games".
//!
//! cargo run --release --example stack_check -- <game_dir> <state_dir> [options] <mod_id>...
//!   (no option)         solve the mods together
//!   --groups=2,3        solve every group of 2 and of 3 of them instead (one line each)
//!   --sets=a+b,a+c      solve these groups instead (ids)
//!   --reduction=<step>  lower the texture quality of every mod by this step (0 to 12)
//!   --named=id:champion  give these skins their name on the loading screen (ids, separated by commas)
//!   --dry-apply-all     also dry-apply every solved stack: each mod planned again from its recorded
//!                       slots and written to container copies in <state_dir>/built, one after another,
//!                       then the copies checked from scratch
//!   --warnings          print the notes of every mod
//!   --wads              list every stock WAD the mods may write
//!   --apply             apply the stack for real, the way the app does (scratch installs only);
//!                       --remove=<id> then removes one mod, --restore-after then restores everything
//!   --restore-only      restore what <state_dir> has applied (scratch installs only)
mod common;

use anyhow::{anyhow, bail, Context, Result};
use common::Install;
use magnolia::apply::state::{read_active_mod_mounts, remove_mod, restore_all};
use magnolia::game::index::GameIndex;
use magnolia::game::livecheck::recheck_mounted;
use magnolia::planning::stack_solver::env::StackEnv;
use magnolia::planning::stack_solver::lab::{apply_stack, try_combinations, Trial};
use magnolia::planning::stack_solver::{conditions_in, ModConditions, ModDescriptor, StackSolution};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The options given (`--...`).
struct Options(Vec<String>);

impl Options {
    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|a| a == name)
    }

    /// What follows `name` (`--option=`).
    fn value(&self, name: &str) -> Option<&str> {
        self.0.iter().find_map(|a| a.strip_prefix(name))
    }

    /// The same, separated by commas.
    fn list(&self, name: &str) -> impl Iterator<Item = &str> {
        self.value(name).unwrap_or_default().split(',').filter(|s| !s.is_empty())
    }
}

fn main() -> Result<()> {
    let (options, args): (Vec<String>, Vec<String>) = std::env::args().skip(1).partition(|a| a.starts_with("--"));
    let options = Options(options);
    let [game_dir, state_dir, ids @ ..] = &args[..] else {
        bail!("usage: stack_check <game_dir> <state_dir> [options] <mod_id>...");
    };
    let (game_dir, state_dir) = (Path::new(game_dir), Path::new(state_dir));
    if options.has("--restore-only") {
        let state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(state_dir.join("active_state.json"))?)?;
        scratch_only("--restore-only", Path::new(state["game_dir"].as_str().unwrap_or_default()))?;
        return restore(state_dir);
    }
    let reduction = options.value("--reduction=").map_or(Ok(0), str::parse).context("--reduction")?;
    let install = common::open(game_dir, state_dir)?;
    let mut mods = library_mods(state_dir, ids, reduction)?;
    for (id, champion) in options.list("--named=").filter_map(|n| n.split_once(':')) {
        let d =
            mods.iter_mut().find(|d| d.id == id).ok_or_else(|| anyhow!("--named: '{id}' is not one of the mods"))?;
        d.named = Some(champion.to_lowercase());
    }
    let env = StackEnv::new(&install.index, &install.catalog, &install.locale).keeping_open();
    if options.has("--apply") {
        scratch_only("--apply", game_dir)?;
        apply(&mods, &env, &install, game_dir, state_dir, &options)
    } else {
        combinations(&mods, &env, state_dir, &options)
    }
}

/// The mods `ids` of the app's library.
fn library_mods(state_dir: &Path, ids: &[String], reduction: u8) -> Result<Vec<ModDescriptor>> {
    let library: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(state_dir.join("library.json"))?)?;
    ids.iter()
        .map(|id| {
            let m = library
                .iter()
                .find(|m| m["id"].as_str() == Some(id))
                .ok_or_else(|| anyhow!("mod id '{id}' not in library.json"))?;
            Ok(ModDescriptor {
                id: id.clone(),
                name: m["name"].as_str().unwrap_or(id).to_string(),
                mod_path: PathBuf::from(m["mod_path"].as_str().unwrap_or_default()),
                reduction,
                without: Vec::new(),
                under: Vec::new(),
                named: None,
                lossless: false,
            })
        })
        .collect()
}

/// `--apply`.
fn apply(
    mods: &[ModDescriptor],
    env: &StackEnv,
    install: &Install,
    game_dir: &Path,
    state_dir: &Path,
    options: &Options,
) -> Result<()> {
    let conditions: Vec<ModConditions> = mods
        .iter()
        .map(|d| conditions_in(d, env).with_context(|| format!("planning {}", d.id)))
        .collect::<Result<_>>()?;
    let t = Instant::now();
    let (solution, outcomes) = apply_stack(&conditions, env, state_dir, false)?;
    println!("APPLY OK in {:.1}s", t.elapsed().as_secs_f64());
    print_solution(&solution);
    for (p, o) in solution.plans.iter().zip(&outcomes) {
        println!(
            "  {}: mounted {:?}, shares {:?}, {} stock slot(s)",
            p.mod_name,
            o.mounts,
            o.shared_mounts,
            o.stock_writes.len()
        );
        o.warnings.iter().for_each(|w| println!("    warning: {w}"));
    }
    recheck(game_dir, state_dir, install)?;
    if let Some(id) = options.value("--remove=") {
        let d = mods.iter().find(|d| d.id == id).ok_or_else(|| anyhow!("--remove: '{id}' is not in the stack"))?;
        let (clean, warnings) = remove_mod(state_dir, &d.mod_path.to_string_lossy(), &d.name)?;
        println!("\nREMOVE {id}: {}", if clean { "in place" } else { "needs a full restore" });
        warnings.iter().for_each(|w| println!("  {w}"));
        recheck(game_dir, state_dir, install)?;
    }
    if options.has("--restore-after") {
        restore(state_dir)?;
    }
    Ok(())
}

/// Solve the mods together, or the groups `--groups` and `--sets` name.
fn combinations(mods: &[ModDescriptor], env: &StackEnv, state_dir: &Path, options: &Options) -> Result<()> {
    let of_size = |k: u32| {
        (0u32..1 << mods.len())
            .filter(move |m| m.count_ones() == k)
            .map(|m| (0..mods.len()).filter(|i| m & (1 << i) != 0).collect::<Vec<usize>>())
    };
    let position = |id: &str| {
        mods.iter().position(|m| m.id == id).ok_or_else(|| anyhow!("--sets: '{id}' is not one of the mods given"))
    };
    let mut sets: Vec<Vec<usize>> =
        options.list("--sets=").map(|s| s.split('+').map(position).collect()).collect::<Result<_>>()?;
    for k in options.list("--groups=") {
        sets.extend(of_size(k.parse().context("--groups")?));
    }
    let brief = !sets.is_empty();
    if !brief {
        sets.push((0..mods.len()).collect());
    }
    let dry = options.has("--dry-apply-all");
    // Per size of group: how many were tried, solved, and dry-applied.
    let mut tally: BTreeMap<usize, (usize, usize, usize)> = BTreeMap::new();
    try_combinations(
        mods,
        env,
        state_dir,
        dry,
        |i, conditions, seconds| match conditions {
            Ok(c) => {
                println!("\n{} ({}): planned in {seconds:.1}s", c.mod_name, c.mod_id);
                print_needs(c, options);
            }
            Err(e) => println!("\n{}: REFUSED ALONE in {seconds:.1}s: {e:#}", mods[i].id),
        },
        sets,
        |t| {
            let n = tally.entry(t.mods.len()).or_default();
            n.0 += 1;
            n.1 += t.solution.is_ok() as usize;
            n.2 += matches!(t.applied, Some(Ok(_))) as usize;
            print_trial(&t, mods, brief);
        },
    )?;
    for (k, (all, solved, applied)) in tally {
        println!(
            "TOTAL groups of {k}: {solved}/{all} solved{}",
            if dry { format!(", {applied}/{all} dry-applied and checked") } else { String::new() }
        );
    }
    Ok(())
}

/// What a mod needs, per part.
fn print_needs(c: &ModConditions, options: &Options) {
    for p in &c.parts {
        let r = &p.requirements;
        let raw = r.items.iter().filter(|i| i.raw_allowed).count();
        println!(
            "  {}: {} file(s) need a container slot ({raw} may take a raw one), largest {:.2} MB; {} stock entries",
            r.label,
            r.items.len(),
            r.items.iter().map(|i| i.size.raw_len()).max().unwrap_or(0) as f64 / 1048576.0,
            r.stock_writes.len()
        );
    }
    if options.has("--warnings") {
        c.warnings.iter().for_each(|w| println!("  warning: {w}"));
    }
    if options.has("--wads") {
        let mut wads: Vec<&str> = c.locks.iter().map(|l| l.wad.as_str()).collect();
        wads.sort_unstable();
        wads.dedup();
        wads.iter().for_each(|w| println!("LOCKWAD {w}"));
    }
}

/// How far one group got (`brief`: in one line).
fn print_trial(t: &Trial, mods: &[ModDescriptor], brief: bool) {
    let names = t.mods.iter().map(|&i| mods[i].id.as_str()).collect::<Vec<_>>().join(" + ");
    let applied = match &t.applied {
        None => String::new(),
        Some(Ok((_, slots))) => format!(", dry-applied and checked ({slots} container slots)"),
        Some(Err(e)) => format!(", DRY APPLY FAILED: {e:#}"),
    };
    match &t.solution {
        Ok(s) => {
            println!("{}SOLVED {names} in {:.1}s{applied}", if brief { "" } else { "\n" }, t.solve_seconds);
            if !brief {
                print_solution(s);
            }
        }
        Err(e) => println!("ERROR {names} in {:.1}s: {e:#}", t.solve_seconds),
    }
}

fn print_solution(s: &StackSolution) {
    for (n, p) in s.plans.iter().enumerate() {
        for part in &p.parts {
            let at: Vec<String> = part
                .directives
                .containers
                .iter()
                .map(|c| format!("{} slot(s) of {} at {}", c.slots.len(), c.container, c.mount))
                .collect();
            println!(
                "  #{n} {} / {}: {}",
                p.mod_name,
                part.label,
                if at.is_empty() { "no container slot".to_string() } else { at.join("; ") }
            );
        }
    }
}

fn scratch_only(what: &str, game_dir: &Path) -> Result<()> {
    let real = std::fs::canonicalize(game_dir).unwrap_or_else(|_| game_dir.to_path_buf());
    let bad = |p: &Path| p.as_os_str().is_empty() || p.to_string_lossy().to_ascii_lowercase().contains("riot games");
    if bad(game_dir) || bad(&real) {
        bail!("{what} writes game files: use a scratch copy of the install, not '{}'", game_dir.display());
    }
    Ok(())
}

/// The app's own consistency check of every container the active mods keep mounted, each against the
/// install as it is now with the others co-mounted.
fn recheck(game_dir: &Path, state_dir: &Path, install: &Install) -> Result<()> {
    let mut mounts: Vec<String> = read_active_mod_mounts(state_dir).into_values().flatten().collect();
    mounts.sort();
    mounts.dedup();
    let problems = recheck_mounted(&GameIndex::build(game_dir)?, &install.locale, &install.catalog, &mounts);
    println!(
        "RECHECK {mounts:?}: {}",
        if problems.is_empty() { "all consistent".to_string() } else { problems.join(" | ") }
    );
    Ok(())
}

fn restore(state_dir: &Path) -> Result<()> {
    println!("\nRESTORE");
    for w in restore_all(state_dir)? {
        println!("  restore: {w}");
    }
    println!("RESTORE OK");
    Ok(())
}
