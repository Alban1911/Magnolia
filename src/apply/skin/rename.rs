//! A mod's skin applied to another skin slot of its champion.

use crate::formats::mod_reader::LoadedMod;
use crate::formats::propbin::{fnv1a_32, is_prop_like, object_hash, PropBin};
use crate::formats::wad;
use crate::game::index::GameIndex;
use crate::planning::asset::{
    chosen_skin_bins, detect_skin_bins_with, rename_skin_objects, skin_bin_path, skin_object_base, skin_renames,
    DetectedSkinBin,
};
use anyhow::{anyhow, bail, Context, Result};
use std::borrow::Cow;

/// When the mod's skin BIN of a character of `champion`'s WAD made for slot N is applied to the
/// user's stock slot `skin_id` = M != N, rename its skin objects for M (`asset::skin_renames`: the
/// objects named `characters/<character>/skins/skinN[/...]`, every link and hash referring to them
/// and the strings naming them, in every BIN of the part). This is done for the main character
/// and for each sub-character (Zed's `zedshadow`, Annie's `annietibbers`, ...) the mod has a skin
/// BIN for. The game looks skin M's data up under M's names; that convention is checked on the
/// installed stock `skinM.bin` of the character first, so a character whose stock skin BIN names
/// its skin object otherwise is refused rather than guessed. Returns the part's entries as planned,
/// and a note when something was renamed. `champion`: lowercase.
pub(super) fn rename_for_slot<'a>(
    loaded: &'a LoadedMod,
    champion: &str,
    skin_id: u32,
    index: &GameIndex,
) -> Result<(Cow<'a, LoadedMod>, Option<String>)> {
    let bins = detect_skin_bins_with(loaded, Some(index));
    let todo: Vec<&DetectedSkinBin> =
        chosen_skin_bins(&bins, champion, skin_id).into_iter().filter(|b| b.skin_id != skin_id).collect();
    if todo.is_empty() {
        return Ok((Cow::Borrowed(loaded), None));
    }
    let champ_wad = index
        .rel(&format!("{champion}.wad.client"))
        .ok_or_else(|| anyhow!("{champion}.wad.client is not installed"))?;
    let mut out = loaded.clone();
    let mut notes: Vec<String> = Vec::new();
    for chosen in todo {
        let c = chosen.character.as_str();
        let who = if c == champion { String::new() } else { format!("{c} ") };
        let (from, to) = (chosen.skin_id, skin_id);
        let (base_from, base_to) = (skin_object_base(c, from), skin_object_base(c, to));
        // How the stock BIN of the user's slot names its skin object (data, not assumption).
        let stock_path = skin_bin_path(c, to);
        let stock = index
            .read_hash(champ_wad, wad::path_hash(&stock_path))?
            .ok_or_else(|| anyhow!("{champion} has no stock {who}skin {to} ({stock_path} is not in {champ_wad})"))?;
        let stock = PropBin::parse(&stock).with_context(|| format!("reading stock {stock_path}"))?;
        if !stock.objects.iter().any(|o| object_hash(o) == Some(fnv1a_32(&base_to))) {
            bail!(
                "cannot apply the mod's {c} skin{from}.bin to {champion} skin {to}: the stock {stock_path} does not name its skin object {base_to}, so the name the game looks skin {to} up under is unknown"
            );
        }
        let renames = skin_renames(&out.entries[chosen.entry_index].data, c, from, to)
            .with_context(|| format!("renaming the objects of the mod's {c} skin{from}.bin for skin {to}"))?;
        if !renames.objects.contains_key(&fnv1a_32(&base_from)) {
            bail!(
                "cannot apply the mod's {c} skin{from}.bin to {champion} skin {to}: it defines no skin object named {base_from}, so which of its objects the game should find as skin {to} is unknown"
            );
        }
        let mut changes = 0usize;
        let mut bins_changed = 0usize;
        for e in out.entries.iter_mut().filter(|e| is_prop_like(&e.data)) {
            let (bytes, n) = rename_skin_objects(&e.data, &renames)?;
            if n > 0 {
                e.data = bytes;
                changes += n;
                bins_changed += 1;
            }
        }
        notes.push(format!(
            "{champion} skin{to}: the mod's {who}skin{from}.bin names its objects for skin {from}; {} object(s) renamed for skin {to} ({changes} change(s) in {bins_changed} BIN(s))",
            renames.objects.len()
        ));
    }
    let note = notes.join("; ");
    eprintln!("[SKIN ] {note}");
    Ok((Cow::Owned(out), Some(note)))
}
