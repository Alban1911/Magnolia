//! What a mod's card says about how it was installed: the planner's warnings, shortened.

use crate::game::livecheck;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// What a mod's card says about how it was applied.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Notes {
    /// What may be seen in the game.
    pub(super) important: Vec<String>,
    /// Good to know, without effect.
    pub(super) minor: Vec<String>,
}

/// Whether `head` (the text before a `": "`) is a part or skin label the planner puts in front of
/// its notes: `file overrides`, `map game_data`, `UI game_data`, `<champion> skin`,
/// `<champion> skin<N>`.
fn is_part_prefix(head: &str) -> bool {
    let h = head.trim().to_ascii_lowercase();
    if h.is_empty() || h.len() > 48 || h.contains(':') {
        return false;
    }
    if matches!(h.as_str(), "file overrides" | "map game_data" | "ui game_data" | "custom shaders" | "generic") {
        return true;
    }
    match h.rfind(" skin") {
        Some(i) if i > 0 => h[i + " skin".len()..].bytes().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

/// `w` without its leading part / skin labels (`"kayn skin: kayn skin0: …"` → `"…"`).
pub(super) fn strip_part_prefixes(w: &str) -> &str {
    let mut s = w.trim();
    while let Some(pos) = s.find(": ") {
        if !is_part_prefix(&s[..pos]) {
            break;
        }
        s = s[pos + 2..].trim_start();
    }
    s
}

/// The number a note starts with (`"3 relocated file(s) …"` → 3).
fn leading_count(s: &str) -> Option<usize> {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn is_hex_hash(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// File names (no folder, no WAD, no bare hashes) of the relocated files a "do not follow the
/// move" note lists (`<wad>:<path> is named by …, which keeps showing the original; …`).
fn relocated_names(s: &str) -> Vec<String> {
    let body = match s
        .find("without this file): ")
        .map(|i| i + "without this file): ".len())
        .or_else(|| s.find("): ").map(|i| i + 3))
    {
        Some(i) => &s[i..],
        None => return Vec::new(),
    };
    let mut out: Vec<String> = Vec::new();
    for item in body.split("; ") {
        let label = item.split(" is named by ").next().unwrap_or("").trim();
        let base = label.rsplit('/').next().unwrap_or(label);
        let base = base.rsplit(':').next().unwrap_or(base).trim();
        if !base.is_empty() && !is_hex_hash(base) && !out.iter().any(|x| x == base) {
            out.push(base.to_string());
        }
    }
    out
}

/// What a "reduced to half size to fit" or "compressed at full size to fit" note (`planning::prepare`)
/// says: the file name (none for a file known only by hash) and what was done (`"reduced to half size"`,
/// `"compressed at full size"`).
fn reduced_texture(s: &str) -> Option<(Option<String>, String)> {
    let (how, rest) = s.strip_prefix("Texture ")?.split_once(" to fit: ")?;
    if !how.starts_with("reduced to ") && how != "compressed at full size" {
        return None;
    }
    let file = rest.rsplit_once(" (").map_or(rest, |(f, _)| f);
    let base = file.rsplit('/').next().unwrap_or(file).trim();
    Some(((!base.is_empty() && !is_hex_hash(base)).then(|| base.to_string()), how.to_string()))
}

/// Up to three `names` in parentheses, with how many of `total` are not shown (`""` without names).
fn short_list(names: &[String], total: usize) -> String {
    let shown: Vec<&str> = names.iter().take(3).map(String::as_str).collect();
    if shown.is_empty() {
        return String::new();
    }
    let rest = total.max(names.len()) - shown.len();
    let more = if rest > 0 { format!(" +{rest} more") } else { String::new() };
    format!(" ({}{more})", shown.join(", "))
}

/// A note without the file list it ends with (WAD labels, hash walls), capitalized, at most ~220
/// characters.
fn condense_other_warning(s: &str) -> String {
    let mut out = s.trim().to_string();
    if let Some(i) = out.rfind(": ") {
        let tail = &out[i + 2..];
        let lists_files = tail.contains(".wad.client:")
            || tail.contains(".wad:")
            || tail.split(|c: char| !c.is_ascii_hexdigit()).any(is_hex_hash);
        if lists_files {
            out.truncate(i);
        }
    }
    if out.chars().count() > 220 {
        out = out.chars().take(217).collect::<String>() + "…";
    }
    let out = out.trim_end_matches(['.', ';', ',', ':', ' ']);
    let mut chars = out.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Notes with a count, by a part of their text: what the card says instead (`#`: the count, added up over
/// the parts of the mod), and whether it shows in the game.
const COUNTED: [(&str, &str, bool); 11] = [
    (
        "target paths that don't exist in this patch",
        "# unused file(s) from an older patch were skipped (no effect in-game).",
        false,
    ),
    (
        "which does not exist in this game version",
        "# outdated skin dependency link(s) from an older patch (ignored).",
        false,
    ),
    (
        "share their stored data with other paths",
        "# replaced file(s) share data with another stock path (both update together).",
        false,
    ),
    ("file(s) skipped: not referenced by any BIN", "# file(s) the game never uses were left out.", false),
    (
        "not installed: only stock files this mod replaces use them",
        "# file(s) nothing in the game needs any more were left out.",
        false,
    ),
    ("not installed: only files of other WADs", "# file(s) meant for other champions or maps were left out.", false),
    ("file(s) are in the mod twice", "# file(s) are in the mod twice: the one its other files load is used.", false),
    ("are not mod content", "# extra non-mod file(s) in the archive were ignored.", false),
    (
        "were resized to match their stock slot size",
        "# texture(s) were resized to the size the game has room for.",
        false,
    ),
    (
        "had conflicting mod variants",
        "# texture(s) the game stores only once came in several versions: one was used.",
        false,
    ),
    (
        "live in subchunked stock slots and kept their default look",
        "# texture(s) can't be replaced and keep their default look.",
        true,
    ),
];

/// One mod's apply notes (planner / applier warnings) as short, deduplicated lines for its card:
/// part labels dropped, the common verbose notes condensed (with their counts added up across
/// parts), file lists and raw hashes left out. Those without effect in the game are apart. Mode
/// warnings are excluded (they have their own banner, see `mode_warnings`).
pub(super) fn summarize_mod_warnings(raw: &[String]) -> Notes {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        Counted(usize),
        Relocated,
        AltSkins,
        Reduced(usize),
        Other(usize),
    }
    let mut seen: HashSet<&str> = HashSet::new();
    let mut order: Vec<Kind> = Vec::new();
    let mut counts = [0usize; COUNTED.len()];
    let mut reloc = 0usize;
    let mut reloc_names: Vec<String> = Vec::new();
    let mut alt_skins: Option<String> = None;
    // Reduced textures, per amount: (amount, count, file names).
    let mut reduced: Vec<(String, usize, Vec<String>)> = Vec::new();
    let mut others: Vec<String> = Vec::new();
    for w in raw {
        if livecheck::is_mode_warning(w) {
            continue;
        }
        let s = strip_part_prefixes(w);
        // The same note may come with and without its part label.
        if s.is_empty() || !seen.insert(s) {
            continue;
        }
        let n = leading_count(s).unwrap_or(1);
        let kind = if let Some(i) = COUNTED.iter().position(|(part, ..)| s.contains(part)) {
            counts[i] += n;
            Kind::Counted(i)
        } else if s.contains("relocated file(s) are also named by files that do not follow the move") {
            reloc += n;
            for name in relocated_names(s) {
                if !reloc_names.contains(&name) {
                    reloc_names.push(name);
                }
            }
            Kind::Relocated
        } else if s.contains("the mod also has skin BINs for skin(s)") {
            if alt_skins.is_none() {
                alt_skins = s
                    .split("for skin(s) ")
                    .nth(1)
                    .and_then(|r| r.split(" (").next())
                    .map(|ids| ids.trim().to_string())
                    .filter(|ids| !ids.is_empty() && ids.len() <= 40);
            }
            Kind::AltSkins
        } else if let Some((name, how)) = reduced_texture(s) {
            let i = reduced.iter().position(|r| r.0 == how).unwrap_or_else(|| {
                reduced.push((how, 0, Vec::new()));
                reduced.len() - 1
            });
            reduced[i].1 += 1;
            if let Some(name) = name.filter(|n| !reduced[i].2.contains(n)) {
                reduced[i].2.push(name);
            }
            Kind::Reduced(i)
        } else {
            let c = condense_other_warning(s);
            if c.is_empty() {
                continue;
            }
            match others.iter().position(|o| *o == c) {
                Some(i) => Kind::Other(i),
                None => {
                    others.push(c);
                    Kind::Other(others.len() - 1)
                }
            }
        };
        if !order.contains(&kind) {
            order.push(kind);
        }
    }
    let mut notes = Notes::default();
    for k in order {
        let minor = match k {
            Kind::Counted(i) => !COUNTED[i].2,
            Kind::AltSkins => true,
            Kind::Relocated | Kind::Reduced(_) | Kind::Other(_) => false,
        };
        let line = match k {
            Kind::Counted(i) => COUNTED[i].1.replacen('#', &counts[i].to_string(), 1),
            Kind::Relocated => {
                let names = short_list(&reloc_names, reloc);
                format!("{reloc} icon/asset(s){names} may keep the default look in some places (HUD scripts, the game's startup screens, or games without them).")
            }
            Kind::AltSkins => match &alt_skins {
                Some(ids) => {
                    format!("Also includes skin(s) {ids} — change the skin number in the mod's settings to use them.")
                }
                None => "Also includes other skin slots — change the skin number in the mod's settings to use them."
                    .to_string(),
            },
            Kind::Reduced(i) => {
                let (how, n, names) = &reduced[i];
                match n {
                    1 => format!("1 texture {how} to fit{}.", short_list(names, 1)),
                    _ => {
                        let how = how.replace("of its size", "of their size");
                        format!("{n} textures {how} to fit{}.", short_list(names, *n))
                    }
                }
            }
            Kind::Other(i) => others[i].clone(),
        };
        if minor { &mut notes.minor } else { &mut notes.important }.push(line);
    }
    notes
}
