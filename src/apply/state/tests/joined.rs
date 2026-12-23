//! Mods installed as one with those they are on top of, on a fake install.

use super::support::*;
use crate::apply::state::*;
use crate::files::norm_path;
use crate::planning::stack_solver::clash::{beside, Beside};
use crate::planning::stack_solver::lab::apply_stack;
use crate::planning::stack_solver::{conditions_in, Change, ModConditions, ModDescriptor};
use anyhow::Result;

/// The mods whose stock files are in a WAD of the map and in one of the interface.
const PLACES: [&str; 2] = ["m", "a"];

impl Stage {
    /// Mod `m` on top of the mods `under`, the newest first.
    fn on_top(&self, m: &str, under: &[&str]) -> ModDescriptor {
        ModDescriptor { under: under.iter().map(|u| self.mod_path(u)).collect(), ..self.desc(m) }
    }

    /// What `desc` needs on the install without mods.
    fn needs_of(&self, desc: &ModDescriptor) -> Result<ModConditions> {
        let index = pristine_index(&self.fk.game, &self.fk.state)?;
        conditions_in(desc, &self.env(&index))
    }

    fn apply_one(&self, desc: &ModDescriptor) -> Result<ModConditions> {
        let index = self.index();
        let env = self.env(&index);
        let c = conditions_in(desc, &env)?;
        apply_stack(std::slice::from_ref(&c), &env, &self.fk.state, false)?;
        Ok(c)
    }
}

/// A mod moves pictures, another changes a value in the BIN that names them, or brings that BIN: both are in
/// the game, whichever comes first, and leave it together.
#[test]
fn moved_pictures_go_with_another_change_of_the_bin_that_names_them() {
    for m in PLACES {
        let s = Stage::shared(&format!("joined_{m}"), 3);
        s.pack_edit("edit", m, 9);
        s.pack_bin("bin", m, 7);
        let how = |other: &str| s.bin_lock(m, &s.needs(other).unwrap()).change;
        assert_eq!((how(m), how("edit"), how("bin")), (Change::Followed, Change::Edited, Change::Replaced), "{m}");
        for (first, second, number) in
            [(m, "edit", 9), ("edit", m, 9), (m, "bin", 7), ("bin", m, 7), ("bin", "edit", 9)]
        {
            let case = format!("{second} on top of {first}");
            let (older, newer) = (s.needs(first).unwrap(), s.needs(second).unwrap());
            let joined = matches!(beside(&older, &[&newer]), Beside::Joined { ref with, .. } if *with == [0]);
            assert!(joined, "{case}");
            let desc = s.on_top(second, &[first]);
            s.apply_one(&desc).unwrap_or_else(|e| panic!("{case}: {e:#}"));
            assert_eq!(s.number(m), number, "{case}");
            assert_eq!(s.shown(m).is_some(), first == m || second == m, "{case}");
            // One mod of the state, which tells what it is on top of.
            let record = s.record(second);
            assert_eq!(record.under, [s.mod_path(first)], "{case}");
            assert!(record.is_current(0, LOCALE, &desc.content_id()), "{case}");
            let there: Vec<String> =
                read_mods_in_game(&s.fk.state).into_iter().map(|a| norm_path(&a.mod_path)).collect();
            assert_eq!(there, [second, first].map(|x| norm_path(&s.mod_path(x).to_string_lossy())), "{case}");
            assert_eq!(s.state().mods_list().len(), 1, "{case}");
            assert!(s.remove(second), "{case}");
            s.assert_stock();
        }
        // The other way round, nothing of the edit would be left.
        let (edit, bin) = (s.needs("edit").unwrap(), s.needs("bin").unwrap());
        assert!(matches!(beside(&edit, &[&bin]), Beside::Not { with: 0, .. }), "{m}");
    }
}

/// Three mods as one, next to another mod in the same containers.
#[test]
fn several_mods_as_one_share_the_containers_with_others() {
    let s = Stage::shared("joined_three", 3);
    s.pack_edit("edit", "m", 9);
    s.pack_bin("bin", "m", 7);
    let desc = s.on_top("m", &["edit", "bin"]);
    let index = s.index();
    let env = s.env(&index);
    let stack = [s.desc("a"), desc.clone(), s.desc("b")].map(|d| conditions_in(&d, &env).unwrap());
    apply_stack(&stack, &env, &s.fk.state, false).unwrap();
    assert!(s.all_shown(&["a", "b", "m"]) && s.number("m") == 9);
    assert_eq!(read_mods_in_game(&s.fk.state).len(), 5);
    assert!(s.remove("a"));
    assert!(s.all_shown(&["b", "m"]) && s.number("m") == 9);
    s.restore();
}

/// Two mods that set the same value differently, or bring different versions of a file, are no mod together.
#[test]
fn changes_of_the_same_thing_are_never_joined() {
    let s = Stage::shared("joined_not", 3);
    for (name, value) in [("nine", 9), ("eight", 8), ("again", 9)] {
        s.pack_edit(name, "m", value);
    }
    s.pack_bin("six", "m", 6);
    s.pack_bin("seven", "m", 7);
    let refused = |top: &str, under: &str| format!("{:#}", s.needs_of(&s.on_top(top, &[under])).unwrap_err());
    let e = refused("eight", "nine");
    assert!(e.contains("in different ways"), "{e}");
    let e = refused("six", "seven");
    assert!(e.contains("both bring their own data/ux/m.bin"), "{e}");
    s.apply_one(&s.on_top("again", &["nine"])).unwrap();
    assert_eq!(s.number("m"), 9);
    s.restore();
}
