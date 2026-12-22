//! From a mod to the slots its files go to.
//!
//! - [`classify`]: which part of the mod (a skin, a map, the interface, ...) each file belongs to
//! - [`prepare`]: making a mod's files fit the installed game before they are planned
//! - [`asset`]: which files make up a champion's skin
//! - [`skin`]: placing a skin; [`overrides`]: placing every other file
//! - [`own_shader`]: shaders a mod brings itself; [`spare_slots`]: slots of the install no League game reads
//! - [`stack_solver`]: sharing the slots between all mods of a stack

pub(crate) mod asset;
pub mod classify;
pub mod overrides;
pub(crate) mod own_shader;
pub(crate) mod prepare;
pub(crate) mod skin;
pub(crate) mod spare_slots;
pub mod stack_solver;
#[cfg(test)]
pub(crate) mod test_support;

use crate::game::index::GameIndex;
use crate::game::livecheck::{comounted_wads, mode_universe};

/// Every WAD some League game of a client in `locale` mounts, whichever mode is played.
pub(crate) fn league_wads(index: &GameIndex, locale: &str) -> Vec<String> {
    comounted_wads(index, &mode_universe(index), locale)
}
