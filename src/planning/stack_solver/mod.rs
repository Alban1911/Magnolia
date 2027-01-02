//! Global, order-independent planning of a mod stack.
//!
//! Every enabled mod is split into parts (`classify`), and every part has a planner
//! (`apply::state::PartPlanner`) that places its files in whatever container slots it is given.
//! [`conditions_in`] plans each part once in ALL the slots there could ever be
//! ([`env::StackEnv::union_view_for_shaders`]): that tells which files need a slot and how large, and
//! which stock entries the mod writes. [`solve_and`] then plans all enabled mods together:
//!
//! 1. **Exact conflict locks**: two mods conflict only if they write the same stock entry
//!    `(wad, path_hash)` (in place or as a stub), including `game_data.yaml` targets and the stock skin
//!    BIN slot a skin part redirects ([`StockLock`]). Two that only change different things about it are
//!    installed as one mod instead ([`join`], [`ModDescriptor::under`]).
//! 2. **One pool of slots** ([`pool`]): the containers for the mounts are chosen once for the whole
//!    stack, and every file of every part gets its own slot in one of them, or in one of the spare
//!    slots of the install (`planning::spare_slots`), which take no mount. No mount belongs to a mod.
//! 3. **Proof** ([`solve`]): every part is planned for real, self-check included, in exactly the slots
//!    it got. A stack is only accepted when that works, and the plans that proved it are the ones
//!    that are applied (or planned again from the slots they recorded, [`ApplyDirectives`]: the same
//!    slots give the same plan).
//! 4. **Determinism**: everything is sorted by content and `mod_id`, never by input order, so enabling
//!    mods in any order yields the same plan.

use crate::apply::state::{mod_content_id, ApplyDirectives, ModDirectives, PartDirectives, PartRequirements};
use crate::planning::classify::PartKind;
use crate::planning::prepare::Repairs;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub(crate) mod clash;
pub mod env;
mod join;
pub mod lab;
pub(crate) mod open;
pub(crate) mod pool;
pub(crate) mod reduce;
mod solve;
#[cfg(test)]
pub(crate) mod test_support;
pub(crate) mod view;

use env::StackEnv;
use open::OpenMod;
pub use solve::check_sizes;
pub(crate) use solve::{solve_and, solve_on_top, solve_opened, Opened};

/// A mod to plan, and how.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModDescriptor {
    pub id: String,
    pub name: String,
    pub mod_path: PathBuf,
    /// Quality-reduction step the mod's files are prepared with (`planning::prepare`; 0 = none).
    pub reduction: u8,
    /// The user wants no texture of lower quality: `reduction` is 0, and textures that only fit re-encoded are
    /// left out ([`PlanEnv::lossless`](crate::planning::overrides::PlanEnv::lossless)).
    pub lossless: bool,
    /// Files of the mod (path hashes, sorted) it goes without: another mod of the stack brings its own
    /// ([`StockLock::loose`]).
    pub without: Vec<u64>,
    /// The files of the mods it is installed on top of, as one mod with it ([`join`]): the newest first.
    pub under: Vec<PathBuf>,
    /// The champion whose base skin gets the name of the mod where the game shows one: its record then keeps the
    /// champion's own name for the chat (`apply::names`).
    pub named: Option<String>,
}

impl ModDescriptor {
    /// The files of the mod and of those under it.
    pub(crate) fn files(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.mod_path).chain(&self.under)
    }

    /// `mod_content_id` of each of them.
    pub(crate) fn content_id(&self) -> String {
        self.files().map(|p| mod_content_id(p)).collect::<Vec<_>>().join("+")
    }
}

/// One part of a mod and what applying it needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartConditions {
    pub kind: PartKind,
    pub requirements: PartRequirements,
}

/// One stock entry a mod writes (in place or as a stub). Two mods conflict when they share one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct StockLock {
    /// Lowercase Game-relative WAD path.
    pub wad: String,
    pub path_hash: u64,
    /// Human description (path when known, else the hash; plus the part that writes it).
    pub label: String,
    /// The mod's file written there when the mod works without it: a picture, which can as well be
    /// another mod's or the game's. `None` for everything else (BINs, models, sounds).
    #[serde(default)]
    pub loose: Option<LooseFile>,
    #[serde(default)]
    pub change: Change,
}

/// What a mod does to a stock entry it writes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Change {
    /// Its own file takes the place.
    #[default]
    Replaced,
    /// Its `game_data.yaml` edits the BIN that is there.
    Edited,
    /// The BIN that is there names the files the mod had to move by their new names.
    Followed,
}

impl Change {
    /// Whether a newer mod that does `newer` to the entry leaves room for this: nothing of an older mod is
    /// left in a file that is replaced, but its files.
    pub(crate) fn goes_under(self, newer: Change) -> bool {
        self == Change::Followed || newer != Change::Replaced
    }
}

/// A file a mod works without ([`ModDescriptor::without`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LooseFile {
    pub path_hash: u64,
    pub bytes: u64,
}

/// Everything the solver needs to know about one mod.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModConditions {
    pub mod_id: String,
    pub mod_name: String,
    pub mod_path: PathBuf,
    /// Quality-reduction step the mod's files are prepared with (`planning::prepare`; 0 = none).
    #[serde(default)]
    pub reduction: u8,
    /// See [`ModDescriptor::lossless`].
    #[serde(default)]
    pub lossless: bool,
    /// Whether `lossless` makes a difference for this mod, whatever its value.
    #[serde(default)]
    pub quality_matters: bool,
    /// See [`ModDescriptor::without`].
    #[serde(default)]
    pub without: Vec<u64>,
    /// See [`ModDescriptor::under`].
    #[serde(default)]
    pub under: Vec<PathBuf>,
    /// See [`ModDescriptor::named`].
    #[serde(default)]
    pub named: Option<String>,
    /// The files of the mod, those it goes without included: how many, and their size.
    #[serde(default)]
    pub files: (usize, u64),
    /// Parts in dispatch order (the order `apply::state::Applier` writes them in).
    pub parts: Vec<PartConditions>,
    /// Exact stock entries written by any part, sorted by `(wad, path_hash)`, deduplicated.
    pub locks: Vec<StockLock>,
    /// The spare slots of the install the mod writes or names itself (`spare_slots::used_by`), and the
    /// files of the TFT shaders it uses (`own_shader::used_by`): no file of the stack goes there.
    #[serde(default)]
    pub spare_used: Vec<u64>,
    /// What was old about it.
    #[serde(default)]
    pub repairs: Repairs,
    /// Non-fatal notes from the parts (deduplicated).
    pub warnings: Vec<String>,
}

impl ModConditions {
    /// What they are the conditions of.
    pub fn descriptor(&self) -> ModDescriptor {
        ModDescriptor {
            id: self.mod_id.clone(),
            name: self.mod_name.clone(),
            mod_path: self.mod_path.clone(),
            reduction: self.reduction,
            lossless: self.lossless,
            without: self.without.clone(),
            under: self.under.clone(),
            named: self.named.clone(),
        }
    }
}

/// What the solver decided for one part.
#[derive(Debug, Clone)]
pub struct SolvedPart {
    /// `PartKind::key()`.
    pub key: String,
    pub label: String,
    /// The slots the part uses.
    pub directives: ApplyDirectives,
}

/// What the solver decided for one mod.
#[derive(Debug, Clone)]
pub struct SolvedModPlan {
    pub mod_id: String,
    pub mod_name: String,
    pub mod_path: String,
    /// Per-part decisions in dispatch order.
    pub parts: Vec<SolvedPart>,
}

impl SolvedModPlan {
    /// The slots of every part, as the state records them.
    pub fn directives(&self) -> ModDirectives {
        ModDirectives {
            parts: self
                .parts
                .iter()
                .map(|p| PartDirectives { part: p.key.clone(), directives: p.directives.clone() })
                .collect(),
        }
    }
}

/// A solved stack.
#[derive(Debug, Clone)]
pub struct StackSolution {
    /// Plans in apply order (by `mod_id`).
    pub plans: Vec<SolvedModPlan>,
}

/// Inspect a mod archive and derive its [`ModConditions`] (read-only: never touches game files).
pub fn conditions_in(desc: &ModDescriptor, env: &StackEnv) -> Result<ModConditions> {
    let open = OpenMod::open(desc, env)?;
    let conditions = open.conditions(&open.planners(env)?, env)?;
    env.keep(open);
    Ok(conditions)
}

#[cfg(test)]
mod tests;
