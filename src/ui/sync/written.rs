//! What is said about a mod that was written.

use crate::apply::state::ApplyOutcome;
use crate::files::norm_path;
use crate::game::livecheck;
use crate::planning::stack_solver::{ModDescriptor, SolvedModPlan};
use crate::ui::jobs::log_some;
use crate::ui::library::LibraryMod;
use crate::ui::messages::combined_with;
use crate::ui::names::base_skin_of;
use crate::ui::notes::{summarize_mod_warnings, Notes};
use crate::ui::state::SharedApp;

/// What the log says about a mod that was written.
pub(super) fn added(name: &str, outcome: &ApplyOutcome, desc: &ModDescriptor) -> String {
    let mounts: Vec<&str> = outcome.mounts.iter().chain(&outcome.shared_mounts).map(String::as_str).collect();
    let mut line = format!("added {name}: {} stock file(s) written", outcome.stock_writes.len());
    if !mounts.is_empty() {
        line.push_str(&format!(", container(s) over {}", mounts.join(", ")));
    }
    if desc.reduction > 0 {
        line.push_str(&format!(", quality step {}", desc.reduction));
    }
    if !outcome.skipped.is_empty() {
        line.push_str(&format!(", without {} file(s)", outcome.skipped.len()));
    }
    line
}

/// Keep what applying a mod noted: on its card (and on those of the mods installed with it), and in the
/// mode banner.
pub(super) fn record_notes(app: &SharedApp, plan: &SolvedModPlan, outcome: &ApplyOutcome, desc: &ModDescriptor) {
    let key = norm_path(&plan.mod_path);
    let mode_ws: Vec<String> = outcome
        .warnings
        .iter()
        .filter(|w| livecheck::is_mode_warning(w))
        .map(|w| format!("{}: {w}", plan.mod_name))
        .collect();
    app.update_mode_warnings(|m| {
        if mode_ws.is_empty() {
            m.remove(&key);
        } else {
            m.insert(key.clone(), mode_ws);
        }
    });
    let mut notes = summarize_mod_warnings(&outcome.warnings);
    log_some(&notes.important.iter().map(|w| format!("{}: {w}", plan.mod_name)).collect::<Vec<_>>());
    match desc.without.len() {
        0 => {}
        1 => notes.minor.push("1 picture comes from a newer mod that changes it too.".to_string()),
        n => notes.minor.push(format!("{n} pictures come from newer mods that change them too.")),
    }
    let unnamed = |m: &LibraryMod| norm_path(&m.mod_path) == key && base_skin_of(m).is_some();
    if desc.named.is_none() && app.mods.lock().unwrap().iter().any(unnamed) {
        notes.minor.push("The loading screen shows the champion's name for it, not its own.".to_string());
    }
    let mut cards = vec![(key, notes)];
    if !desc.under.is_empty() {
        cards.extend(desc.under.iter().map(|p| (norm_path(&p.to_string_lossy()), Notes::default())));
        let mods = app.mods.lock().unwrap();
        let name = |k: &str| mods.iter().find(|m| norm_path(&m.mod_path) == k).map(|m| m.name.clone());
        let names: Vec<Option<String>> = cards.iter().map(|(k, _)| name(k)).collect();
        for (i, (_, notes)) in cards.iter_mut().enumerate() {
            let others: Vec<&str> =
                names.iter().enumerate().filter(|(j, _)| *j != i).filter_map(|(_, n)| n.as_deref()).collect();
            notes.minor.push(combined_with(&others));
        }
    }
    app.update_mod_notes(|m| m.extend(cards));
}
