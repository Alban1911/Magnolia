//! Which mods can be installed, and what each needs: planned on the install as it is without any mod, and
//! remembered between starts.

use super::library::LibraryMod;
use super::messages::{cannot_install, outdated};
use super::settings::UiSettings;
use super::state::SharedApp;
use crate::apply::state::{is_league_running, pristine_index};
use crate::game::index::GameIndex;
use crate::log;
use crate::planning::stack_solver::env::StackEnv;
use crate::planning::stack_solver::pool::{is_size_refusal, SizeRefusal};
use crate::planning::stack_solver::reduce::lowest_step;
use crate::planning::stack_solver::{conditions_in, ModConditions, ModDescriptor};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

/// Version of what `conditions_cache.json` holds, part of every key in it. Raise it when planning records
/// something else about a mod without a new version of the package: every mod is then looked at again.
const CONDITIONS_CACHE_VERSION: u32 = 28;

/// What looking at a mod told, remembered between starts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) enum Checked {
    Fits(Box<ModConditions>),
    /// It can't be installed. `size`: its files are too big (`is_size_refusal`).
    Refused {
        size: bool,
        why: String,
    },
}

/// The background check of the library ([`check_library`]).
#[derive(Debug, Default)]
pub(super) struct Checking {
    pub(super) running: bool,
    /// Asked for since it last started.
    pub(super) asked: bool,
    /// Name of the mod it looks at.
    pub(super) now: String,
}

fn conditions_cache_marker() -> String {
    format!("conds v{CONDITIONS_CACHE_VERSION}")
}

/// The results kept in `state_dir`. Those of an older version can never be used again: left out.
pub(super) fn load_conditions(state_dir: &Path) -> HashMap<String, Checked> {
    let marker = format!("|{}|", conditions_cache_marker());
    let all: HashMap<String, Checked> = fs::read_to_string(state_dir.join("conditions_cache.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    all.into_iter().filter(|(k, _)| k.contains(&marker)).collect()
}

impl SharedApp {
    fn conditions_cache_path(&self) -> PathBuf {
        self.state_dir.join("conditions_cache.json")
    }

    fn save_conditions_cache(&self, map: &HashMap<String, Checked>) {
        let _ = fs::create_dir_all(&self.state_dir);
        if let Ok(json) = serde_json::to_string(map) {
            let _ = fs::write(self.conditions_cache_path(), json);
        }
    }

    /// Everything conditions depend on besides the mod itself: the install's patch fingerprint, the
    /// catalog version, this build of Magnolia (planning code changes invalidate the cache) and the
    /// container-validity rules with the disabled game modes.
    pub(super) fn conditions_env_key(&self, index: &GameIndex) -> String {
        format!(
            "{}|{}|catalog {}|magnolia {}|{}",
            conditions_cache_marker(),
            index.fingerprint(),
            self.catalog().cache_key(),
            env!("CARGO_PKG_VERSION"),
            crate::game::livecheck::rules_key()
        )
    }

    /// Key of the conditions of `d`. The current identity of its files (size + mtime) is part of it, so a
    /// file replaced at the same path is planned again.
    fn conditions_key(&self, d: &ModDescriptor, locale: &str, env_key: &str) -> String {
        let without: String = d.without.iter().map(|h| format!(" without {h:016x}")).collect();
        let under: String = d.under.iter().map(|p| under_mark(&p.to_string_lossy())).collect();
        let named = d.named.as_ref().map(|c| format!(" named {c}")).unwrap_or_default();
        format!(
            "{}|{}|{locale}|reduction {}{}{without}{under}{named}|{env_key}",
            d.mod_path.display(),
            d.content_id(),
            d.reduction,
            if d.lossless { " lossless" } else { "" }
        )
    }

    /// The conditions of `d`, planned on the install without any mod (`env`) or remembered from an earlier
    /// time. So is a refusal, unless it may be gone the next time (a file that could not be read).
    pub(super) fn get_or_extract_conditions(
        &self,
        d: &ModDescriptor,
        locale: &str,
        env: &StackEnv,
    ) -> Result<ModConditions> {
        let env_key = self.conditions_env_key(env.index);
        let key = self.conditions_key(d, locale, &env_key);
        match self.conditions_cache.lock().unwrap().get(&key).cloned() {
            // The mod may have been renamed since.
            Some(Checked::Fits(c)) => return Ok(ModConditions { mod_name: d.name.clone(), ..*c }),
            Some(Checked::Refused { size: true, why }) => bail!(SizeRefusal(why)),
            Some(Checked::Refused { size: false, why }) => bail!(why),
            None => {}
        }
        let result = conditions_in(d, env);
        let checked = match &result {
            Ok(c) => Checked::Fits(Box::new(c.clone())),
            Err(e) if e.chain().any(|c| c.is::<std::io::Error>()) => return result,
            Err(e) => Checked::Refused { size: is_size_refusal(e), why: format!("{e:#}") },
        };
        let mut guard = self.conditions_cache.lock().unwrap();
        // Entries computed for another patch / catalog / build can never be hit again.
        guard.retain(|k, _| k.ends_with(&env_key));
        guard.insert(key, checked);
        self.save_conditions_cache(&guard);
        result
    }

    /// How many files the mod `id` counted on were missing when it was first looked at; `now` when that is now.
    pub(super) fn missing_at_first(&self, id: &str, now: usize) -> usize {
        let mut mods = self.mods.lock().unwrap();
        let Some(m) = mods.iter_mut().find(|m| m.id == id) else { return now };
        if let Some(before) = m.missing_files {
            return before;
        }
        m.missing_files = Some(now);
        if let Err(e) = self.save_library(&mods) {
            log::warn(format!("the library could not be saved: {e:#}"));
        }
        now
    }

    /// Look at `m` again the next time, if it could not be installed.
    pub(super) fn forget_refusal(&self, m: &LibraryMod) {
        let of_mod = format!("{}|", m.mod_path);
        let under = under_mark(&m.mod_path);
        self.conditions_cache
            .lock()
            .unwrap()
            .retain(|k, c| !(matches!(c, Checked::Refused { .. }) && (k.starts_with(&of_mod) || k.contains(&under))));
        self.refused.lock().unwrap().remove(&m.id);
    }

    /// Forget what is known about every mod (it depends on the game-mode setting).
    pub(super) fn clear_conditions_cache(&self) {
        self.conditions_cache.lock().unwrap().clear();
        self.refused.lock().unwrap().clear();
        let _ = fs::remove_file(self.conditions_cache_path());
    }
}

/// How a key names a mod another one is installed on top of.
fn under_mark(mod_path: &str) -> String {
    format!(" under <{mod_path}>")
}

/// `m` alone, as the solver names it, with the texture quality the settings allow.
fn descriptor(m: &LibraryMod, settings: &UiSettings) -> ModDescriptor {
    ModDescriptor {
        id: m.id.clone(),
        name: m.name.clone(),
        mod_path: PathBuf::from(&m.mod_path),
        lossless: !settings.allow_reduced_textures,
        ..ModDescriptor::default()
    }
}

pub(super) fn max_reduction(settings: &UiSettings) -> u8 {
    if settings.allow_reduced_textures {
        crate::planning::prepare::MAX_REDUCTION
    } else {
        0
    }
}

/// What `m` needs when it is the only mod, with as little quality reduction as the setting allows and
/// it needs; remembers for its card whether it can be installed, and whether it is outdated. `loud`: names
/// the mod as the step of the current job.
pub(super) fn check_alone(
    app: &SharedApp,
    m: &LibraryMod,
    settings: &UiSettings,
    env: &StackEnv,
    loud: bool,
) -> Result<ModConditions> {
    let result = lowest_step(&descriptor(m, settings), max_reduction(settings), |d| {
        if loud {
            checking(app, d);
        }
        app.get_or_extract_conditions(d, &settings.locale, env)
    });
    let old = result.as_ref().ok().and_then(|c| outdated(&c.repairs, app.missing_at_first(&m.id, c.repairs.missing)));
    let mut known = app.outdated.lock().unwrap();
    if let Some(old) = old.as_ref().filter(|old| known.get(&m.id) != Some(old)) {
        log::info(format!("{}: {}", m.name, old.text));
    }
    match old {
        Some(old) => known.insert(m.id.clone(), old),
        None => known.remove(&m.id),
    };
    drop(known);
    let mut refused = app.refused.lock().unwrap();
    match &result {
        Ok(_) => refused.remove(&m.id),
        Err(e) => {
            let why = cannot_install(&m.name, e, settings.allow_reduced_textures);
            // A job says it itself.
            if !loud && refused.get(&m.id) != Some(&why) {
                log::warn(&why);
            }
            refused.insert(m.id.clone(), why)
        }
    };
    result
}

/// Name `d` as what the current job looks at.
pub(super) fn checking(app: &SharedApp, d: &ModDescriptor) {
    let with = if d.under.is_empty() { "" } else { " with the mods it shares files with" };
    app.job.lock().unwrap().step = match d.reduction {
        0 => format!("Checking {}{with}…", d.name),
        n => format!("Checking {}{with}, with smaller textures (step {n})…", d.name),
    };
}

/// Look in the background which mods of the library can be installed, for their cards, and so that
/// turning one on is quick. Asked again while it runs, it goes over the library again.
pub(super) fn check_library(app: &Arc<SharedApp>) {
    super::names::warm(app);
    {
        let mut c = app.checking.lock().unwrap();
        c.asked = true;
        if std::mem::replace(&mut c.running, true) {
            return;
        }
    }
    let app = app.clone();
    thread::spawn(move || loop {
        {
            let mut c = app.checking.lock().unwrap();
            if !std::mem::take(&mut c.asked) {
                c.running = false;
                return;
            }
        }
        check_mods(&app);
    });
}

pub(super) fn check_mods(app: &SharedApp) {
    let busy = || app.job.lock().unwrap_or_else(|p| p.into_inner()).running;
    let mut done: HashSet<String> = HashSet::new();
    loop {
        while busy() {
            thread::sleep(std::time::Duration::from_millis(100));
        }
        // Not while someone plays: it takes the whole processor.
        if is_league_running() {
            return;
        }
        let _files = app.files.lock().unwrap_or_else(|p| p.into_inner());
        let settings = app.settings.lock().unwrap().clone();
        let Ok(index) = pristine_index(Path::new(&settings.game_dir), &app.state_dir) else { return };
        let catalog = app.catalog();
        let env = StackEnv::new(&index, &catalog, &settings.locale);
        // The likeliest to be turned on first: those that are on, then the newest.
        let mut left: Vec<LibraryMod> =
            app.mods.lock().unwrap().iter().filter(|m| !done.contains(&m.id)).cloned().collect();
        left.sort_by_key(|m| std::cmp::Reverse((m.enabled, m.added_at)));
        let mut interrupted = false;
        for m in left {
            // A job waits for the files: it goes first.
            if busy() {
                interrupted = true;
                break;
            }
            app.checking.lock().unwrap().now = m.name.clone();
            // A mod that makes the check crash is no reason not to look at the others.
            let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let c = check_alone(app, &m, &settings, &env, false)?;
                // With its name too: putting it in then starts from what is known.
                if let Some(champion) = super::names::base_skin_of(&m) {
                    let named = ModDescriptor { named: Some(champion), ..c.descriptor() };
                    let _ = app.get_or_extract_conditions(&named, &settings.locale, &env);
                }
                anyhow::Ok(())
            }));
            if checked.is_err() {
                log::error(format!("checking {} crashed", m.name));
            }
            done.insert(m.id);
        }
        if !interrupted {
            if settings.champ_select_carousel {
                super::carousel::refresh_index(app);
            }
            return;
        }
    }
}
