//! The names of custom skins on the loading screen and the scoreboard.
//!
//! The game takes the name it shows for a skin from its text table: `game_character_skin_displayname_<champion>_<n>`,
//! and for the base skin the name of the champion, `game_character_displayname_<champion>` ([`shown_key`]).
//! - [`NameTable`]: that table with room for other names, made once for a version of the game;
//! - [`keep_champion_name`]: the chat takes the name of the champion from its record, which mostly names the same
//!   text: with another name for the base skin, the record names one that stays as it is ([`champion_key`]).

mod record;
mod table;

pub(crate) use record::{keep_champion_name, record_hash};
pub(crate) use table::{table_slot, NameTable};

/// The key of the text the game shows for the skin `n` of `champion`.
pub(crate) fn shown_key(champion: &str, n: u32) -> String {
    match n {
        0 => format!("game_character_displayname_{champion}"),
        n => format!("game_character_skin_displayname_{champion}_{n}"),
    }
}

/// The key Magnolia adds for the name of `champion` itself: as long as the game's, so that the record it is written
/// in keeps its size.
fn champion_key(champion: &str) -> String {
    format!("magnolia_the_champion_name_{champion}")
}

#[cfg(test)]
#[test]
fn the_keys_of_a_champion_are_equally_long() {
    assert_eq!(shown_key("ana", 0).len(), champion_key("ana").len());
}
