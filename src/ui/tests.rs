use super::checks::*;
use super::close::*;
use super::containers::*;
use super::http::*;
use super::jobs::*;
use super::library::*;
use super::messages::*;
use super::notes::*;
use super::repair::*;
use super::routes::*;
use super::settings::*;
use super::signature::signer;
use super::startup::*;
use super::state::*;
use super::update::{download, newer, open_signed};
use super::view::*;
use crate::apply::state::tests::shared::Applied;
use crate::catalog::Catalog;
use crate::game::livecheck::GameMode;
use crate::planning::prepare::Repairs;
use crate::planning::stack_solver::pool::SizeRefusal;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;

/// The local server only answers its own page: right Host, same Origin, launch token on API
/// calls (thumbnails and the page itself excepted).
#[test]
fn requests_need_host_origin_and_token() {
    let h = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    };
    let ok = h(&[("host", "127.0.0.1:4242"), ("origin", "http://127.0.0.1:4242"), (TOKEN_HEADER, "tok")]);
    assert!(request_refusal("POST", "/api/toggle", &ok, 4242, "tok").is_none());
    assert!(request_refusal(
        "GET",
        "/api/state",
        &h(&[("host", "localhost:4242"), (TOKEN_HEADER, "tok")]),
        4242,
        "tok"
    )
    .is_none());
    // Page, logo, portraits and thumbnails need no token (an <img> cannot send it).
    for p in ["/", "/style.css", "/app.js", "/logo.png", "/champion/x", "/api/thumb/x"] {
        assert!(request_refusal("GET", p, &h(&[("host", "127.0.0.1:4242")]), 4242, "tok").is_none(), "{p}");
    }
    // DNS rebinding (foreign Host), cross-site Origin, missing or wrong token: refused.
    assert!(request_refusal("GET", "/", &h(&[("host", "evil.example:4242")]), 4242, "tok").is_some());
    assert!(request_refusal("GET", "/", &h(&[]), 4242, "tok").is_some());
    let cross = h(&[("host", "127.0.0.1:4242"), ("origin", "https://evil.example"), (TOKEN_HEADER, "tok")]);
    assert!(request_refusal("POST", "/api/toggle", &cross, 4242, "tok").is_some());
    assert!(request_refusal("POST", "/api/restore", &h(&[("host", "127.0.0.1:4242")]), 4242, "tok").is_some());
    assert!(request_refusal(
        "GET",
        "/api/state",
        &h(&[("host", "127.0.0.1:4242"), (TOKEN_HEADER, "nope")]),
        4242,
        "tok"
    )
    .is_some());
    assert!(request_refusal("POST", "/api/thumb/x", &h(&[("host", "127.0.0.1:4242")]), 4242, "tok").is_some());
    // The served page carries the token, and tokens differ per launch.
    assert_eq!(INDEX_HTML.matches(TOKEN_PLACEHOLDER).count(), 1);
    assert_eq!(INDEX_HTML.matches(THEME_PLACEHOLDER).count(), 1);
    let (a, b) = (launch_token(), launch_token());
    assert_eq!(a.len(), 64);
    assert_ne!(a, b);
}

#[test]
fn game_mode_setting() {
    // Settings saved before the setting existed: default (every mode played).
    let old: UiSettings = serde_json::from_str(r#"{"game_dir":"C:/x","locale":"fr_FR"}"#).unwrap();
    assert_eq!(old.disabled_modes, None);
    assert!(old.disabled().is_empty());
    // Unknown keys are ignored, "tft" and "map22" (saved before TFT was removed) included.
    let s = UiSettings {
        disabled_modes: Some(vec!["map453".into(), "bogus".into(), "tft".into(), "map22".into()]),
        ..old.clone()
    };
    assert_eq!(s.disabled(), vec![GameMode::OtherMap(453)]);
    let all = UiSettings { disabled_modes: Some(Vec::new()), ..old };
    assert!(all.disabled().is_empty());

    let universe = [GameMode::SummonersRift, GameMode::Aram, GameMode::Arena, GameMode::OtherMap(453)];
    // Unticking ARAM on an install without Map453 keeps an earlier Map453 choice.
    let no_453 = [GameMode::SummonersRift, GameMode::Aram, GameMode::Arena];
    let d = disabled_after_choice(&no_453, &[GameMode::SummonersRift, GameMode::Arena], &[GameMode::OtherMap(453)]);
    assert_eq!(d, vec![GameMode::Aram, GameMode::OtherMap(453)]);
    // Ticking everything the install has: only choices outside it stay.
    assert_eq!(disabled_after_choice(&no_453, &no_453, &[GameMode::OtherMap(453)]), vec![GameMode::OtherMap(453)]);
    assert!(disabled_after_choice(&universe, &universe, &[GameMode::OtherMap(453)]).is_empty());
}

/// An app over an empty state folder `magnolia_ui_<name>_<pid>`, which it returns too.
fn test_app(name: &str) -> (SharedApp, PathBuf) {
    let dir = std::env::temp_dir().join(format!("magnolia_ui_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let app = SharedApp {
        catalog: RwLock::new(Arc::new(Catalog::default())),
        catalog_note: Mutex::default(),
        state_dir: dir.clone(),
        home: None,
        mods: Mutex::new(Vec::new()),
        settings: Mutex::new(UiSettings {
            game_dir: "C:/nowhere".into(),
            locale: "fr_FR".into(),
            disabled_modes: Some(vec!["map453".into()]),
            allow_reduced_textures: false,
            stop_on_close: true,
            look: Look::default(),
        }),
        job: Mutex::new(JobStatus::default()),
        patcher_active: Mutex::new(false),
        sync_pending: Mutex::new(false),
        league_cache: Mutex::new((false, std::time::Instant::now())),
        conditions_cache: Mutex::new(HashMap::new()),
        files: Mutex::default(),
        checking: Mutex::default(),
        refused: Mutex::default(),
        outdated: Mutex::default(),
        patch_notice: Mutex::new(None),
        missing: Mutex::default(),
        modes: Mutex::new(vec![GameMode::SummonersRift, GameMode::Aram, GameMode::OtherMap(453)]),
        mode_warnings: Mutex::new(BTreeMap::new()),
        mod_notes: Mutex::new(BTreeMap::new()),
        update: Mutex::default(),
        setup: Mutex::default(),
        token: "t".into(),
    };
    (app, dir)
}

/// The look of the page is saved, one choice at a time, and changes nothing else.
#[test]
fn look_is_saved() {
    let (app, dir) = test_app("look");
    let read = |json: &str| serde_json::from_str::<UiSettings>(json).unwrap().look;
    let old = read(r#"{"game_dir":"C:/x","locale":"fr_FR"}"#);
    assert!(!old.dark && !old.skin_list, "settings of older versions");
    assert!(read(r#"{"game_dir":"C:/x","locale":"fr_FR","look":{"dark":true}}"#).dark);

    *app.patcher_active.lock().unwrap() = true;
    change_look(&app, &serde_json::json!({"skin_list": true}));
    change_look(&app, &serde_json::json!({"dark": true}));
    change_look(&app, &serde_json::json!({"dark": "no"}));
    assert_eq!(page_state(&app)["settings"]["look"], serde_json::json!({"dark": true, "skin_list": true}));
    let saved = read(&fs::read_to_string(dir.join("ui_settings.json")).unwrap());
    assert!(saved.dark && saved.skin_list);
    assert!(!*app.sync_pending.lock().unwrap());
    let _ = fs::remove_dir_all(&dir);
}

/// The reduced-texture setting: on by default, saved and read back, and changing it (only then)
/// asks for the same re-sync as the game-mode setting.
#[test]
fn reduced_texture_setting_is_saved_and_resyncs() {
    let (app, dir) = test_app("reduce");
    let pending = || std::mem::take(&mut *app.sync_pending.lock().unwrap());
    assert_eq!(page_state(&app)["settings"]["allow_reduced_textures"], false);
    // Never chosen: on. Turned off: stays off.
    let read = |json: &str| serde_json::from_str::<UiSettings>(json).unwrap().allow_reduced_textures;
    assert!(read(r#"{"game_dir":"C:/x","locale":"fr_FR"}"#));
    assert!(!read(r#"{"game_dir":"C:/x","locale":"fr_FR","allow_reduced_textures":false}"#));

    // Patcher off: saved, nothing to sync.
    change_settings(&app, &serde_json::json!({"allow_reduced_textures": true})).unwrap();
    assert!(!pending());
    assert_eq!(page_state(&app)["settings"]["allow_reduced_textures"], true);
    let saved: UiSettings = serde_json::from_slice(&fs::read(dir.join("ui_settings.json")).unwrap()).unwrap();
    assert!(saved.allow_reduced_textures);
    assert_eq!(
        (saved.game_dir.as_str(), saved.locale.as_str()),
        ("C:/nowhere", "fr_FR"),
        "absent fields keep their value"
    );
    assert_eq!(saved.disabled_modes, Some(vec!["map453".to_string()]));

    // Closing stops the patcher unless the user turned that off.
    assert!(saved.stop_on_close);
    change_settings(&app, &serde_json::json!({"stop_on_close": false})).unwrap();
    assert_eq!(page_state(&app)["settings"]["stop_on_close"], false);
    let off: UiSettings = serde_json::from_slice(&fs::read(dir.join("ui_settings.json")).unwrap()).unwrap();
    assert!(!off.stop_on_close && off.allow_reduced_textures);
    let old: UiSettings = serde_json::from_str(r#"{"game_dir":"C:/x","locale":"fr_FR"}"#).unwrap();
    assert!(old.stop_on_close, "settings of older versions");

    // Patcher on: only a change re-syncs, either way.
    *app.patcher_active.lock().unwrap() = true;
    for (value, sync) in [(true, false), (false, true), (false, false), (true, true)] {
        change_settings(&app, &serde_json::json!({"allow_reduced_textures": value})).unwrap();
        assert_eq!(pending(), sync, "set to {value}");
    }
    change_settings(&app, &serde_json::json!({"locale": "fr_FR"})).unwrap();
    assert!(!pending() && app.settings.lock().unwrap().allow_reduced_textures);
    let _ = fs::remove_dir_all(&dir);
}

/// The settings dialog has the toggle, fills it and sends it.
#[test]
fn page_has_the_reduced_texture_toggle() {
    assert_eq!(INDEX_HTML.matches(r#"id="reduceTextures""#).count(), 1);
    assert!(INDEX_HTML.contains("Lower texture quality when a mod doesn't fit"));
    assert!(APP_JS.contains("getElementById('reduceTextures').checked = !!state.settings.allow_reduced_textures"));
    assert!(APP_JS.contains("allow_reduced_textures: document.getElementById('reduceTextures').checked"));
    assert_eq!(INDEX_HTML.matches(r#"id="stopOnClose""#).count(), 1);
    assert!(APP_JS.contains("getElementById('stopOnClose').checked = !!state.settings.stop_on_close"));
    assert!(APP_JS.contains("stop_on_close: document.getElementById('stopOnClose').checked"));
}

/// The Discord button sits immediately to the left of Settings and opens the invite link.
#[test]
fn discord_button_is_left_of_settings() {
    let discord = INDEX_HTML.find(r#"id="discordBtn""#).expect("discordBtn in index.html");
    let settings = INDEX_HTML.find(r#"id="settingsBtn""#).expect("settingsBtn in index.html");
    assert!(discord < settings, "discordBtn must appear before settingsBtn");
    assert!(!INDEX_HTML[discord + 1..settings].contains("id=\""), "discordBtn must be directly left of settingsBtn");
    assert!(APP_JS.contains("getElementById('discordBtn').onclick"));
    assert!(APP_JS.contains("/api/open-discord"));
    assert_eq!(DISCORD_URL, "https://discord.gg/p28UYChFns");
}

/// A refusal in plain words: the setting that may lift it only for size and while it is off, the
/// technical message apart.
#[test]
fn refusals_are_explained_in_plain_words() {
    let size: anyhow::Error = SizeRefusal("3 file(s) do not fit: a.tex (needs 97 MB)".into()).into();
    let p = cannot_install("Yone", &size.context("'Yone': cannot plan the yone skin"), false);
    assert!(
        p.text.starts_with("Yone can't be installed: some of its files are too big") && p.text.contains(REDUCE_SETTING),
        "{}",
        p.text
    );
    assert_eq!(p.details, "'Yone': cannot plan the yone skin: 3 file(s) do not fit: a.tex (needs 97 MB)");
    let size: anyhow::Error = SizeRefusal("x".into()).into();
    assert!(!cannot_install("Yone", &size, true).text.contains("Settings"), "the setting is on already");
    // The file two mods share has the name either of them knows it by.
    let (a, b) = (library_mod("a", Path::new("a"), true), library_mod("b", Path::new("b"), true));
    let same = "a was turned off, because b was turned on after it and both change the same game file";
    assert_eq!(
        replaced(&a, &b, ["map11 (0123456789abcdef)", "map11.wad.client:data/maps/map11.bin"]),
        format!("{same}, map11.bin.")
    );
    assert_eq!(replaced(&a, &b, ["0123456789abcdef", ""]), format!("{same}."));
    assert!(does_not_fit("Yone", &size, false).text.contains("isn't enough room"));
    for (technical, plain) in [
        ("UNHANDLED: no unused shader slot of the game is large enough for its custom shader 'a/toon' (4 files; the game has 33 unused shaders)", "too big for the space"),
        ("UNHANDLED: custom shader 'a/toon' is missing its PS index file (x)", "is incomplete"),
        ("the game files could not be searched for unused shader slots", "could not read all of the game's files"),
        ("the mod file cannot be read: cannot open x", "import it again"),
        ("this game has no zed skin 99 (it has: 0, 1)", "doesn't have the skin it is for"),
        ("UNHANDLED: 4 file(s) cannot be placed: a.wad.client:0123456789abcdef: no BIN names it", "left them all out"),
    ] {
        let p = cannot_install("Zed", &anyhow::anyhow!(technical), false);
        assert!(p.text.contains(plain) && !p.text.contains("UNHANDLED") && !p.text.contains("Settings may"), "{}", p.text);
        assert_eq!(p.details, technical);
    }
    // Messages meant to be read stay as they are; others get a sentence.
    assert_eq!(Problem::stopped(&Plain(LEAGUE_RUNS.into()).into()), Problem::plain(LEAGUE_RUNS));
    let p = Problem::stopped(&anyhow::anyhow!("os error 5"));
    assert!(p.text.contains("could not be changed") && p.details == "os error 5");
}

#[test]
fn state_lists_modes_and_hides_mode_warnings_without_applied_mods() {
    let (app, dir) = test_app("state");
    app.update_mode_warnings(|m| {
        m.insert("c:/mods/a.fantome".into(), vec!["a: x: not safe in Brawl/event maps (Map453) (disabled game mode(s)): y — turn the patcher off before playing Brawl/event maps (Map453)".into()]);
    });
    assert!(dir.join("mode_warnings.json").is_file());
    let st = page_state(&app);
    let modes = st["settings"]["modes"].as_array().unwrap();
    let played: Vec<(String, bool)> =
        modes.iter().map(|m| (m["key"].as_str().unwrap().to_string(), m["played"].as_bool().unwrap())).collect();
    assert_eq!(played, vec![("sr".into(), true), ("aram".into(), true), ("map453".into(), false)]);
    // No mod applied: nothing to warn about.
    assert!(st["mode_warnings"].as_array().unwrap().is_empty());
    assert!(st["unsafe_modes"].as_array().unwrap().is_empty());

    // An applied mod installed without some files: its card says so (the list for the tooltip).
    let lib = |id: &str, path: &str| library_mod(id, Path::new(path), true);
    *app.mods.lock().unwrap() = vec![lib("a", "C:/mods/A.fantome"), lib("b", "C:/mods/b.fantome")];
    let state = serde_json::json!({
        "applied_at_unix": 0, "mod_name": "a", "mod_path": "C:/mods/A.fantome", "champion": "", "skin_id": 0,
        "game_dir": "C:/nowhere", "replaced_wads": [], "patched_slots": [],
        "applied_mods": [{"mod_name": "a", "mod_path": "C:/mods/A.fantome", "champion": "", "skin_id": 0}],
        "skipped_files": {"c:/mods/a.fantome": ["kassadin.wad.client:14876241d362902d: not referenced by any BIN and too big"]}
    });
    fs::write(dir.join("active_state.json"), state.to_string()).unwrap();
    let st = page_state(&app);
    let mods = st["mods"].as_array().unwrap();
    assert_eq!(mods[0]["skipped"].as_array().unwrap().len(), 1);
    assert!(mods[1]["skipped"].as_array().unwrap().is_empty(), "not applied: nothing shown");
    // Card notes: only for applied mods, always present as an array.
    assert!(mods[0]["warnings"].as_array().unwrap().is_empty());
    app.update_mod_notes(|m| {
        let notes = |s: &str| Notes { important: vec![s.into()], minor: vec![format!("minor {s}")] };
        m.insert("c:/mods/a.fantome".into(), notes("1 note."));
        m.insert("c:/mods/b.fantome".into(), notes("not shown"));
    });
    assert!(dir.join("mod_notes.json").is_file());
    let st = page_state(&app);
    let mods = st["mods"].as_array().unwrap();
    assert_eq!(
        (&mods[0]["warnings"], &mods[0]["notes"]),
        (&serde_json::json!(["1 note."]), &serde_json::json!(["minor 1 note."]))
    );
    assert!(mods[1]["warnings"].as_array().unwrap().is_empty(), "not applied: nothing shown");
    // The mod's settings are the user's choice, kept in the library file.
    assert_eq!(st["categories"].as_array().unwrap().len(), 10);
    let edit = |v: serde_json::Value| edit_mod(&app, &v);
    edit(serde_json::json!({"id": "a", "name": " My mod ", "category": "loading_screen"})).unwrap();
    // All or none: a bad value changes nothing.
    for bad in [
        serde_json::json!({"id": "a", "name": "x", "category": "hud"}),
        serde_json::json!({"id": "a", "name": "  "}),
        serde_json::json!({"id": "gone", "name": "x"}),
    ] {
        assert!(edit(bad).is_err());
    }
    let shown = |app: &SharedApp| page_state(app)["mods"][0].clone();
    let m = shown(&app);
    assert_eq!((&m["name"], &m["category"]), (&"My mod".into(), &"loading_screen".into()));
    edit(serde_json::json!({"id": "a", "category": "ui"})).unwrap();
    assert_eq!((&shown(&app)["name"], &shown(&app)["category"]), (&"My mod".into(), &"ui".into()));
    let saved = fs::read_to_string(dir.join("library.json")).unwrap();
    assert!(saved.contains("\"My mod\"") && saved.contains("\"ui\""));
    // Card notes never reach the global banner.
    assert!(st["job"]["warnings"].as_array().unwrap().is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mod_warnings_are_condensed_and_deduplicated() {
    let reloc = "3 relocated file(s) are also named by files that do not follow the move (not BINs, or BINs also loaded in games without this file): \
            kayn.wad.client:assets/characters/kayn/hud/icons2d/kayn_passive_ass.dds is named by ui.wad.client:0123456789abcdef (luaobj), which keeps showing the original; \
            kayn.wad.client:assets/characters/kayn/hud/icons2d/kayn_r1_primary.dds is named by ui.wad.client:0123456789abcdef (luaobj), which keeps showing the original; \
            kayn.wad.client:assets/characters/kayn/hud/icons2d/kayn_passive_slay.dds is named by ui.wad.client:fedcba9876543210 (luaobj), which keeps showing the original";
    let raw: Vec<String> = vec![
        // The same note with and without its part labels.
        format!("kayn skin: kayn skin0: {reloc}"),
        format!("kayn skin0: {reloc}"),
        "file overrides: 203 file(s) target paths that don't exist in this patch and nothing references them; they would have no effect and are not installed: scripts.wad.client:0123456789abcdef, scripts.wad.client:fedcba9876543210".into(),
        "kassadin skin: kassadin skin0: 2 file(s) written in place share their stored data with other paths of the same WAD (Riot stores identical files once), which change too: a.tex (1 other path(s)), b.tex (1 other path(s))".into(),
        "file overrides: 4 archive member(s) are not mod content and are not installed: readme.txt; preview.png; x; y".into(),
        "kayn skin: 15 of its skins are not in this game version".into(),
        "file overrides: 1 file(s) skipped: not referenced by any BIN and too big for (or not in) their stock slot, so the game would keep the original: kassadin.wad.client:14876241d362902d".into(),
        "1 file(s) skipped: not referenced by any BIN and too big for (or not in) their stock slot, so the game would keep the original: kassadin.wad.client:14876241d362902d".into(),
        "kayn skin: x: not safe in ARAM (disabled game mode(s)): y — turn the patcher off before playing ARAM".into(),
    ];
    let out = summarize_mod_warnings(&raw);
    assert_eq!(
        out.important,
        vec![
            "3 icon/asset(s) (kayn_passive_ass.dds, kayn_r1_primary.dds, kayn_passive_slay.dds) may keep the default look in some places (HUD scripts, the game's startup screens, or games without them).".to_string(),
        ]
    );
    assert_eq!(
        out.minor,
        vec![
            "203 unused file(s) from an older patch were skipped (no effect in-game).".to_string(),
            "2 replaced file(s) share data with another stock path (both update together).".to_string(),
            "4 extra non-mod file(s) in the archive were ignored.".to_string(),
            "15 of its skins don't exist in the game.".to_string(),
            "1 file(s) the game never uses were left out.".to_string(),
        ]
    );
    // What a skin mod or an interface mod always says, added up over its parts; only what shows matters.
    let out = summarize_mod_warnings(&[
        "file overrides: 2000 oversized texture(s) were resized to match their stock slot size so they fit in place".into(),
        "UI game_data: 108 oversized texture(s) were resized to match their stock slot size so they fit in place".into(),
        "file overrides: 1 shared stock texture slot(s) had conflicting mod variants (kept one variant in place)".into(),
        "file overrides: 3 texture(s) live in subchunked stock slots and kept their default look".into(),
        "katarina skin0: 1079 file(s) not installed: only files of other WADs (other champions, other maps) name them, and those keep using the original: katarina.wad.client:0011255286603853 (not present in stock katarina.wad.client)".into(),
        "88 file(s) are in the mod twice (as .dds and .tex, or in two WADs); the one the mod's files load is used.".into(),
        "ezreal skin0: 1 file(s) not installed: only stock files this mod replaces use them, and they are too big for their stock slot: x.wad.client:0123456789abcdef".into(),
    ]);
    assert_eq!(out.important, ["3 texture(s) can't be replaced and keep their default look."]);
    assert_eq!(
        out.minor,
        [
            "2108 texture(s) were resized to the size the game has room for.",
            "1 texture(s) the game stores only once came in several versions: one was used.",
            "1079 file(s) meant for other champions or maps were left out.",
            "88 file(s) are in the mod twice: the one its other files load is used.",
            "1 file(s) nothing in the game needs any more were left out.",
        ]
    );
    let out = summarize_mod_warnings(&raw);
    // No hash walls, no part labels, nothing listed twice.
    for line in out.important.iter().chain(&out.minor) {
        assert!(
            !line.contains("wad.client:") && !line.contains("skin0:") && !line.contains("file overrides:"),
            "{line}"
        );
    }
    assert_eq!(summarize_mod_warnings(&[]), Notes::default());
    // Labels only come off the front; other notes keep their text.
    assert_eq!(strip_part_prefixes("kayn skin: kayn skin12: also piggybacked on x"), "also piggybacked on x");
    assert_eq!(strip_part_prefixes("UI game_data: 2 slots"), "2 slots");
    assert_eq!(strip_part_prefixes("note: kayn skin: y"), "note: kayn skin: y");
}

/// A mod is outdated when something of it had to be repaired, or when it counts on more files that are missing
/// than when it was first looked at.
#[test]
fn outdated_mods_are_marked() {
    let found = |done, left, missing| Repairs { done, left, missing, never_there: 0 };
    let says = |r: Repairs, at_first| outdated(&r, at_first).map(|o| (o.repaired, o.text.contains("newer version")));
    assert_eq!(says(found(0, 0, 0), 0), None);
    assert_eq!(says(found(0, 0, 3), 3), None, "its author left them out");
    assert_eq!(says(found(9, 0, 0), 0), Some((true, false)));
    assert_eq!(says(found(9, 0, 1), 1), Some((false, true)));
    assert_eq!(says(found(0, 2, 0), 0), Some((false, true)));
    assert_eq!(says(found(0, 0, 4), 3), Some((false, true)), "an update of the game took one away");
    assert!(outdated(&found(1, 1, 0), 0).unwrap().text.contains("1 part of it no longer works:"));
    // What its author left out is said, but is no reason to look for a newer version.
    let without = |never_there, r: Repairs| Repairs { never_there, ..r };
    assert_eq!(says(without(4, found(0, 0, 0)), 0), None);
    assert_eq!(says(without(4, found(9, 0, 0)), 0), Some((true, false)));
    assert!(outdated(&without(4, found(9, 0, 0)), 0).unwrap().text.contains("names 4 files that were never in it"));
    assert!(outdated(&without(1, found(9, 1, 0)), 0).unwrap().text.contains("names a file that was never in it"));

    let (app, dir) = test_app("outdated");
    app.mods.lock().unwrap().push(library_mod("m", Path::new("m.fantome"), false));
    assert_eq!([3, 5].map(|now| app.missing_at_first("m", now)), [3, 3]);
    assert!(fs::read_to_string(dir.join("library.json")).unwrap().contains("\"missing_files\": 3"));
    let _ = fs::remove_dir_all(&dir);
}

/// The status line of the containers is short; the numbers are in its details.
#[test]
fn the_container_status_is_one_short_line() {
    let (app, dir) = test_app("catalog_note");
    let mut cat = Catalog::clone(&app.catalog());
    let n = cat.wads.len();
    cat.verified_fingerprint = String::new();
    let note = catalog_note(&cat, &dir);
    assert_eq!((note.text, note.details), (format!("{n} containers, not checked yet."), String::new()));
    cat.verified_fingerprint = "16.24.8469498+branch.releases-16-24.content.release#606f".into();
    let note = catalog_note(&cat, &dir);
    assert_eq!((note.text, note.details), (format!("{n} containers ready for League 16.24."), String::new()));
    let _ = fs::remove_dir_all(&dir);
}

/// Reduced textures: one line per amount, with a few names, whatever part they came from.
#[test]
fn reduced_textures_are_condensed() {
    let note = |how: &str, f: &str| format!("Texture reduced to {how} to fit: {f} (2048x2048 -> 1024x1024)");
    let raw = vec![
        note("half size", "assets/characters/x/a_tx_cm.tex"),
        note("half size", "0123456789abcdef"),
        note("half size", "assets/characters/x/b.dds"),
        note("a quarter of its size", "assets/characters/x/c.tex"),
        note("half size", "assets/characters/x/d.dds"),
        note("half size", "assets/characters/x/e.dds"),
        note("half size", "assets/characters/x/e.dds"),
        "Texture compressed at full size to fit: assets/characters/x/f.tex (22.4 MB -> 5.6 MB)".to_string(),
        "2 slots".to_string(),
    ];
    assert_eq!(
        summarize_mod_warnings(&raw).important,
        vec![
            "5 textures reduced to half size to fit (a_tx_cm.tex, b.dds, d.dds +2 more).",
            "1 texture reduced to a quarter of its size to fit (c.tex).",
            "1 texture compressed at full size to fit (f.tex).",
            "2 slots.",
        ]
    );
    assert_eq!(summarize_mod_warnings(&raw[1..2]).important, vec!["1 texture reduced to half size to fit."]);
    let two = ["a.tex", "b.tex"].map(|f| note("a quarter of its size", f));
    let two = summarize_mod_warnings(&two).important;
    assert_eq!(two, vec!["2 textures reduced to a quarter of their size to fit (a.tex, b.tex)."]);
}

/// An app over the install of `s`, with its mod in the library, enabled, and the patcher on.
fn app_with(name: &str, s: &Applied) -> (Arc<SharedApp>, PathBuf) {
    let (mut app, dir) = test_app(name);
    app.catalog = RwLock::new(Arc::new(s.catalog.clone()));
    app.state_dir = s.state_dir.clone();
    app.mods = Mutex::new(vec![library_mod("a", &s.archive, true)]);
    app.settings = Mutex::new(UiSettings {
        game_dir: s.game.to_string_lossy().into_owned(),
        locale: "fr_FR".into(),
        disabled_modes: None,
        allow_reduced_textures: false,
        stop_on_close: true,
        look: Look::default(),
    });
    app.patcher_active = Mutex::new(true);
    (Arc::new(app), dir)
}

fn library_mod(id: &str, path: &Path, enabled: bool) -> LibraryMod {
    LibraryMod {
        id: id.into(),
        name: id.into(),
        author: String::new(),
        version: String::new(),
        category: "ui".into(),
        champion: None,
        skin_id: 0,
        format: "fantome".into(),
        file_size: 1,
        mod_path: path.to_string_lossy().into_owned(),
        thumb_file: None,
        enabled,
        enabled_at: 0,
        added_at: 0,
        missing_files: None,
    }
}

/// Flip switches of `app` (adding the mods it does not have) and wait for the sync: which mods are on.
fn flip(app: &Arc<SharedApp>, s: &Applied, mods: &[(&str, bool)]) -> (JobStatus, Vec<String>) {
    {
        let mut lib = app.mods.lock().unwrap();
        for (id, on) in mods {
            if !lib.iter().any(|m| m.id == *id) {
                lib.push(library_mod(id, &s.mod_path(id), false));
            }
            turn_on(&mut lib, id, *on);
        }
    }
    trigger_reconcile(app.clone());
    let job = finished(app);
    let on = app.mods.lock().unwrap().iter().filter(|m| m.enabled).map(|m| m.id.clone()).collect();
    (job, on)
}

/// Of two mods that change the same thing, the one turned on last is in the game; the other is off, and
/// the page says so. Turned on again, it takes its place back.
#[test]
fn the_mod_turned_on_last_wins_a_clash() {
    let s = Applied::new("for_app_clash");
    let (app, dir) = app_with("clash", &s);
    s.rival("r", true);
    let (job, on) = flip(&app, &s, &[("r", true)]);
    assert_eq!(on, ["r"], "{job:?}");
    assert!(
        job.problems.is_empty()
            && job.notices.len() == 1
            && job.notices[0].starts_with("a was turned off, because r was turned on after it"),
        "{job:?}"
    );
    assert!(s.rival_shown() && !s.large_shown());
    // Next to a mod that has nothing to do with it.
    let (job, on) = flip(&app, &s, &[("b", true), ("a", true)]);
    assert_eq!(on, ["a", "b"], "{job:?}");
    assert!(s.shown() && s.shows("b") && job.notices.len() == 1, "{job:?}");
    // All of them off.
    let (job, on) = flip(&app, &s, &[("a", false), ("b", false)]);
    assert!(on.is_empty() && job.problems.is_empty() && job.notices.is_empty(), "{job:?}");
    s.assert_stock();
    let _ = fs::remove_dir_all(&dir);
}

/// A picture two mods share is the newer one's; the older one keeps everything else, and gets the picture
/// back when it is alone again.
#[test]
fn a_shared_picture_is_left_to_the_newer_mod() {
    let s = Applied::new("for_app_share");
    let (app, dir) = app_with("share", &s);
    s.rival("r", false);
    let (job, on) = flip(&app, &s, &[("r", true)]);
    assert_eq!(on, ["a", "r"], "{job:?}");
    assert!(job.problems.is_empty() && job.notices.is_empty(), "{job:?}");
    assert!(s.rival_shown() && s.large_shown());
    let a = page_state(&app)["mods"][0].clone();
    assert!(
        a["notes"].to_string().contains("1 picture comes from a newer mod")
            && a["warnings"].as_array().unwrap().is_empty(),
        "{a}"
    );
    let (job, on) = flip(&app, &s, &[("r", false)]);
    assert!(on == ["a"] && s.shown(), "{job:?}");
    // The other way round there is nothing left of the small one.
    let (job, on) = flip(&app, &s, &[("a", false), ("r", true)]);
    assert!(on == ["r"] && s.rival_shown(), "{job:?}");
    let (job, on) = flip(&app, &s, &[("a", true)]);
    assert!(on == ["a"] && s.shown() && job.notices.len() == 1, "{job:?}");
    let _ = fs::remove_dir_all(&dir);
}

/// Mods that change different things about one file are both in the game, as one, whichever is turned on
/// first; the page says so, and each can be turned off alone. Of two that change the same thing the last one
/// stays.
#[test]
fn mods_that_change_a_file_differently_are_combined() {
    let s = Applied::new("for_app_combine");
    let (app, dir) = app_with("combine", &s);
    s.edit("nine", 9);
    s.edit("eight", 8);
    let card = |id: &str| {
        let state = page_state(&app);
        let mods = state["mods"].as_array().unwrap();
        mods.iter().find(|m| m["id"] == id).unwrap()["notes"].to_string()
    };
    let quiet = |job: &JobStatus| job.problems.is_empty() && job.notices.is_empty();
    for (first, second) in [("m", "nine"), ("nine", "m")] {
        flip(&app, &s, &[(first, true)]);
        assert!(!card(first).contains("Combined"));
        let (job, on) = flip(&app, &s, &[(second, true)]);
        assert!(on == ["a", "m", "nine"] && quiet(&job), "{second} after {first}: {on:?} {job:?}");
        assert!(s.shown() && s.shows("m") && s.number() == 9, "{second} after {first}");
        assert!(card("m").contains("Combined with nine") && card("nine").contains("Combined with m"));
        // Another mod comes and goes: they stay as they are.
        for b in [true, false] {
            let (job, on) = flip(&app, &s, &[("b", b)]);
            assert!(on.len() == if b { 4 } else { 3 } && quiet(&job), "{job:?}");
            assert!(s.shows("m") && s.number() == 9 && s.shows("b") == b);
            assert!(card("m").contains("Combined with nine"));
        }
        // Without the one or the other.
        let (job, on) = flip(&app, &s, &[(second, false)]);
        assert!(on == ["a", first] && quiet(&job), "{on:?} {job:?}");
        assert_eq!((s.shows("m"), s.number()), if first == "m" { (true, 5) } else { (false, 9) });
        assert!(!card(first).contains("Combined"));
        flip(&app, &s, &[(second, true), (first, false)]);
        assert_eq!((s.shows("m"), s.number()), if first == "m" { (false, 9) } else { (true, 5) });
        flip(&app, &s, &[(second, false)]);
        assert!(!s.shows("m") && s.number() == 5);
    }
    let (job, on) = flip(&app, &s, &[("m", true), ("nine", true), ("eight", true)]);
    assert_eq!(on, ["a", "m", "eight"], "{job:?}");
    assert!(
        job.problems.is_empty()
            && job.notices.len() == 1
            && job.notices[0].starts_with("nine was turned off, because eight was turned on after it"),
        "{job:?}"
    );
    assert!(s.shown() && s.shows("m") && s.number() == 8);
    // The library is lost: all that is in the game is in the new one.
    fs::remove_file(app.lib_json_path()).unwrap();
    app.mods.lock().unwrap().clear();
    adopt_applied_mods(&app);
    let names = |app: &SharedApp| {
        let mut v: Vec<String> = app.mods.lock().unwrap().iter().map(|m| m.name.clone()).collect();
        v.sort();
        v
    };
    assert_eq!(names(&app), ["mod a", "mod eight", "mod m"]);
    let _ = fs::remove_dir_all(&dir);
}

/// A mod that can't be installed is turned off with a reason; those that can are in the game, and the one
/// that was there never left.
#[test]
fn a_refused_mod_does_not_stop_the_others() {
    let s = Applied::new("for_app_refused");
    let (app, dir) = app_with("refused", &s);
    s.giant("g");
    let (job, on) = flip(&app, &s, &[("g", true), ("b", true)]);
    assert_eq!(on, ["a", "b"], "{job:?}");
    assert!(s.shown() && s.shows("b"));
    assert!(
        job.problems.len() == 1
            && job.problems[0].text.starts_with("g can't be installed")
            && !job.problems[0].details.is_empty(),
        "{job:?}"
    );
    // Its card says so, also after a restart: it is remembered.
    let card = |app: &SharedApp| {
        page_state(app)["mods"].as_array().unwrap().iter().find(|m| m["id"] == "g").unwrap()["refused"]["text"]
            .to_string()
    };
    assert!(card(&app).contains("g can't be installed"));
    app.refused.lock().unwrap().clear();
    check_mods(&app);
    assert!(card(&app).contains("g can't be installed"));
    // Without any other mod the patcher stays on, with nothing in the game.
    let (_, on) = flip(&app, &s, &[("a", false), ("b", false), ("g", true)]);
    assert!(on.is_empty() && *app.patcher_active.lock().unwrap());
    s.assert_stock();
    let _ = fs::remove_dir_all(&dir);
}

/// A mod of lowered quality gets it back when others leave, if that is easy to see; a step or two are not
/// worth planning everything again.
#[test]
fn quality_comes_back_when_it_shows() {
    let s = Applied::with_textures("for_app_quality");
    let (app, dir) = app_with("quality", &s);
    app.settings.lock().unwrap().allow_reduced_textures = true;
    let flip = |mods: &[(&str, bool)]| {
        let (job, on) = flip(&app, &s, mods);
        assert!(job.problems.is_empty(), "{job:?}");
        on.concat()
    };
    assert_eq!((flip(&[("b", true)]), s.step("a"), s.step("b")), ("ab".to_string(), 0, 6));
    assert_eq!((flip(&[("a", false)]), s.step("b")), ("b".to_string(), 0));
    assert_eq!((flip(&[("u", true)]), s.step("b"), s.step("u")), ("bu".to_string(), 0, 1));
    assert_eq!((flip(&[("b", false)]), s.step("u")), ("u".to_string(), 1));
    // It stayed where it was, so there is room for the other one again.
    assert_eq!((flip(&[("a", true)]), s.step("a"), s.step("u")), ("au".to_string(), 0, 1));
    flip(&[("a", false)]);
    // Without permission it does not stay at that step.
    app.settings.lock().unwrap().allow_reduced_textures = false;
    assert_eq!((flip(&[]), s.step("u")), ("u".to_string(), 0));
    flip(&[("u", false)]);
    s.assert_stock();
    let _ = fs::remove_dir_all(&dir);
}

/// An icon that only fits its place at a lower quality comes and goes with the setting, while its mod stays.
#[test]
fn a_texture_that_must_lose_quality_follows_the_setting() {
    let s = Applied::with_script_icon("for_app_icon");
    let (app, dir) = app_with("icon", &s);
    assert!(s.icon_changed());
    for allowed in [false, true, true, false] {
        app.settings.lock().unwrap().allow_reduced_textures = allowed;
        let (job, on) = flip(&app, &s, &[]);
        assert!(on == ["a"] && job.problems.is_empty(), "{job:?}");
        assert_eq!(s.icon_changed(), allowed);
        let card = page_state(&app)["mods"][0].to_string();
        assert_eq!(card.contains("keep their default look"), !allowed, "{card}");
    }
    flip(&app, &s, &[("a", false)]);
    s.assert_stock();
    let _ = fs::remove_dir_all(&dir);
}

/// Without room for all, what is in the game stays, then the mods turned on first come first.
#[test]
fn without_room_the_newest_mods_stay_out() {
    let s = Applied::with_room("for_app_room", 2);
    let (app, dir) = app_with("room", &s);
    let (job, on) = flip(&app, &s, &[("c", true), ("b", true), ("d", true)]);
    assert_eq!(on, ["a", "c"], "{job:?}");
    assert!(s.shown() && s.shows("c") && !s.shows("b"));
    assert_eq!(job.problems.len(), 2, "{job:?}");
    assert!(job.problems.iter().all(|p| p.text.contains("isn't enough room")), "{job:?}");
    let _ = fs::remove_dir_all(&dir);
}

/// A folder that is not the game's is not saved; the one above it is taken for it.
#[test]
fn a_wrong_league_folder_is_refused() {
    let s = Applied::new("for_app_folder");
    let (app, dir) = app_with("folder", &s);
    let set = |d: &Path| {
        change_settings(&app, &serde_json::json!({"game_dir": d.to_string_lossy(), "allow_reduced_textures": true}))
            .map_err(|e| e.to_string())
    };
    let e = set(&dir).unwrap_err();
    assert!(e.contains("is not the League of Legends Game folder"), "{e}");
    let kept = app.settings.lock().unwrap().clone();
    assert!(kept.game_dir == s.game.to_string_lossy() && !kept.allow_reduced_textures, "nothing of it is saved");
    fs::create_dir_all(dir.join("Game/DATA/FINAL")).unwrap();
    set(&dir).unwrap();
    assert_eq!(app.settings.lock().unwrap().game_dir, dir.join("Game").to_string_lossy());
    let _ = fs::remove_dir_all(&dir);
}

/// Started on a folder that is gone, the patcher is off again and says why.
#[test]
fn a_patcher_that_cannot_start_is_not_on() {
    let (app, dir) = test_app("nostart");
    let app = Arc::new(app);
    *app.patcher_active.lock().unwrap() = true;
    trigger_reconcile(app.clone());
    let job = finished(&app);
    assert!(job.problems.len() == 1 && job.problems[0].text.contains("Choose the right one in Settings"), "{job:?}");
    assert_eq!(page_state(&app)["patcher_active"], false);
    let _ = fs::remove_dir_all(&dir);
}

/// The same file is not added twice; another version of a mod can take the place of the one in the
/// library, with what the user chose for it.
#[test]
fn a_mod_is_not_imported_twice() {
    let s = Applied::new("for_app_twice");
    let (mut app, dir) = test_app("twice");
    app.state_dir = dir.clone();
    let import = |path: &Path| import_mod(&app, path).unwrap();
    let Imported::New(first) = import(&s.archive) else { panic!("new") };
    assert!(matches!(import(&s.archive), Imported::Already(m) if m.id == first.id));
    assert_eq!(app.mods.lock().unwrap().len(), 1);
    edit_mod(&app, &serde_json::json!({"id": first.id, "category": "vfx"})).unwrap();
    turn_on(&mut app.mods.lock().unwrap(), &first.id, true);
    // Same name and author, other content.
    let copy = dir.join("other.fantome");
    fs::copy(s.rival("a", false), &copy).unwrap();
    let Imported::New(second) = import(&copy) else { panic!("new") };
    assert_eq!(earlier_version(&app.mods.lock().unwrap(), &second).map(|m| m.id.clone()), Some(first.id.clone()));
    replace_mod(&app, &first.id, &second.id).unwrap();
    let left = app.mods.lock().unwrap().clone();
    assert!(left.len() == 1 && left[0].id == second.id && left[0].category == "vfx" && left[0].enabled, "{left:?}");
    assert!(!Path::new(&first.mod_path).exists() && Path::new(&second.mod_path).exists());
    assert!(replace_mod(&app, &second.id, &second.id).is_err());
    let _ = fs::remove_dir_all(&dir);
}

/// A folder stands for the mods in it and in its subfolders. Its other files are left alone, and one without
/// mods says so.
#[test]
fn a_folder_is_imported_with_the_mods_in_it() {
    let s = Applied::new("for_app_folder");
    let (mut app, dir) = test_app("folder");
    app.state_dir = dir.join("state");
    let app = Arc::new(app);
    let (mods, none) = (dir.join("My mods"), dir.join("Empty"));
    fs::create_dir_all(mods.join("more/inside")).unwrap();
    fs::create_dir_all(none.join("sub")).unwrap();
    fs::copy(&s.archive, mods.join("one.fantome")).unwrap();
    fs::copy(s.rival("a", false), mods.join("more/inside/two.FANTOME")).unwrap();
    fs::write(mods.join("more/broken.modpkg"), "no mod").unwrap();
    for other in [mods.join("readme.txt"), mods.join("fantome"), none.join("sub/mod.zip")] {
        fs::write(other, "text").unwrap();
    }

    let import = |paths: &[&Path]| {
        let answer = import(&app, &serde_json::json!({ "paths": paths })).unwrap_or_else(|_| panic!("refused"));
        let texts = answer["imported"]["problems"].as_array().unwrap().iter();
        let texts: Vec<String> = texts.map(|p| p["text"].as_str().unwrap().to_string()).collect();
        let count = |what: &str| answer["imported"][what].as_array().unwrap().len();
        (count("new"), count("already"), texts)
    };
    let (new, already, problems) = import(&[&mods]);
    assert_eq!((new, already, problems.len()), (2, 0, 1), "{problems:?}");
    assert!(problems[0].starts_with("broken.modpkg could not be imported"), "{problems:?}");
    assert_eq!(app.mods.lock().unwrap().len(), 2);
    // Once more, with a file of it and a folder without mods.
    let (new, already, problems) = import(&[&mods.join("one.fantome"), &none, &mods]);
    assert_eq!((new, already, problems.len()), (0, 3, 2), "{problems:?}");
    assert_eq!(problems[0], "The folder Empty has no .fantome or .modpkg files in it.");
    assert_eq!(app.mods.lock().unwrap().len(), 2);
    let _ = fs::remove_dir_all(&dir);
}

fn finished(app: &SharedApp) -> JobStatus {
    for _ in 0..1200 {
        let job = app.job.lock().unwrap().clone();
        if !job.running {
            return job;
        }
        thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("the job never ended");
}

/// The Riot client repaired the game while a mod was applied: the next sync puts the mod back.
#[test]
fn a_sync_after_a_repair_applies_the_mods_again() {
    let s = Applied::new("for_app_repair");
    let (app, dir) = app_with("repair", &s);
    s.repair();
    assert!(!s.shown());
    trigger_reconcile(app.clone());
    let job = finished(&app);
    assert!(s.shown(), "{job:?}");
    let _ = fs::remove_dir_all(&dir);
}

/// The Riot client took the mods out: the page says so, and they go in again, but only once the League client
/// is done with its look at the files, no match runs, and nothing else holds the files.
#[test]
fn mods_the_riot_client_took_out_go_in_again() {
    use std::os::windows::fs::OpenOptionsExt;
    let s = Applied::new("for_app_taken_out");
    let (app, dir) = app_with("taken_out", &s);
    let mut watcher = Watcher::default();
    let page = || {
        let p = page_state(&app);
        (p["active_count"].as_u64().unwrap(), p["mods"][0]["applied"].as_bool().unwrap(), p["patch_notice"].clone())
    };
    let idle = || !app.job.lock().unwrap().running && !s.shown();
    watcher.look(&app, Some(7), false);
    assert_eq!(page(), (1, true, serde_json::Value::Null));

    let logs = s.game.parent().unwrap().join("Logs").join("LeagueClient Logs");
    fs::create_dir_all(&logs).unwrap();
    let log = logs.join("2026-12-24T06-50-13_7_LeagueClient.log");
    let done = "000012.721|   OKAY|           rcp-be-lol-patch| Patcher Install is up to date\n";
    fs::write(&log, done).unwrap();
    s.repair();
    watcher.look(&app, Some(7), false);
    watcher.look(&app, Some(7), false);
    assert!(idle(), "more files may follow");
    watcher.look(&app, None, false);
    let (count, applied, before) = page();
    assert!(count == 0 && !applied && before.as_str().unwrap().contains("once the League client is open"));
    fs::write(&log, "000011.439|   OKAY|           rcp-be-lol-patch| Patcher Verifying game install at C:/x\n")
        .unwrap();
    // The logs of another League client, and of an older one with the same number.
    fs::write(logs.join("2026-12-24T06-51-00_17_LeagueClient.log"), done).unwrap();
    fs::write(logs.join("2026-12-23T06-50-13_7_LeagueClient.log"), done).unwrap();
    watcher.look(&app, Some(7), false);
    assert!(idle(), "it looks at the files");
    fs::write(&log, done).unwrap();
    watcher.look(&app, Some(7), true);
    assert!(idle() && Missing::TakenOut.said(true).contains("This match"));
    let held: Vec<_> = crate::apply::state::changed_files(&app.state_dir)
        .iter()
        .map(|f| fs::OpenOptions::new().read(true).share_mode(1).open(f).unwrap())
        .collect();
    watcher.look(&app, Some(7), false);
    assert!(idle() && page().2 == before, "another program has the files");
    drop(held);

    watcher.look(&app, Some(7), false);
    let job = finished(&app);
    assert!(s.shown() && job.problems.is_empty(), "{job:?}");
    assert!(job.notices.is_empty() && job.warnings.is_empty(), "the page has nothing to say: {job:?}");
    watcher.look(&app, Some(7), false);
    assert_eq!(page(), (1, true, serde_json::Value::Null));
    // Off: nothing is looked after.
    spawn_restore_job(app.clone()).unwrap();
    finished(&app);
    watcher.look(&app, Some(7), false);
    assert!(idle() && page().2.is_null());
    let _ = fs::remove_dir_all(&dir);
}

/// Stop refused because another job runs: the patcher stays on, like its mods.
#[test]
fn a_refused_stop_leaves_the_patcher_on() {
    let s = Applied::new("for_app_stop");
    let (app, dir) = app_with("stop", &s);
    app.job.lock().unwrap().running = true;
    assert!(spawn_restore_job(app.clone()).unwrap_err().to_string().contains("still busy"));
    app.job.lock().unwrap().running = false;
    assert_eq!(page_state(&app)["patcher_active"], true);
    spawn_restore_job(app.clone()).unwrap();
    let job = finished(&app);
    assert!(job.problems.is_empty() && job.warnings.is_empty(), "{job:?}");
    assert_eq!(page_state(&app)["patcher_active"], false);
    assert!(!s.shown());
    let _ = fs::remove_dir_all(&dir);
}

/// Closing puts the stock files back, after the job under way, and leaves the switches as they are. Not
/// when nobody waits for it any more, and not when the user wants the mods to stay.
#[test]
fn closing_stops_the_patcher() {
    let s = Applied::new("for_app_close");
    let (app, dir) = app_with("close", &s);
    app.settings.lock().unwrap().stop_on_close = false;
    assert!(!has_to_stop(&app));
    app.settings.lock().unwrap().stop_on_close = true;
    // Also when only the record says that mods are in the game.
    *app.patcher_active.lock().unwrap() = false;
    assert!(has_to_stop(&app));

    app.job.lock().unwrap().running = true;
    let asked = std::cell::Cell::new(0);
    let twice = || asked.replace(asked.get() + 1) < 2;
    assert_eq!(stop(&app, twice), Stopped::Cancelled);
    assert!(s.shown());
    let busy = app.clone();
    let job = thread::spawn(move || {
        thread::sleep(std::time::Duration::from_millis(200));
        busy.job.lock().unwrap().running = false;
    });
    assert_eq!(stop(&app, || true), Stopped::Yes);
    assert!(job.is_finished());
    s.assert_stock();
    assert!(!has_to_stop(&app) && app.mods.lock().unwrap()[0].enabled);
    let _ = fs::remove_dir_all(&dir);
}

/// A game file another program holds: the mods stay, with the reason on the page, until it lets go.
#[test]
fn closing_says_when_the_patcher_could_not_stop() {
    use std::os::windows::fs::OpenOptionsExt;
    let s = Applied::new("for_app_close_locked");
    let (app, dir) = app_with("close_locked", &s);
    let mut wads = Vec::new();
    let mut folders = vec![s.game.clone()];
    while let Some(folder) = folders.pop() {
        for path in fs::read_dir(folder).unwrap().flatten().map(|e| e.path()) {
            if path.is_dir() {
                folders.push(path);
            } else {
                wads.push(fs::OpenOptions::new().read(true).share_mode(1).open(path).unwrap());
            }
        }
    }
    assert_eq!(stop(&app, || true), Stopped::Failed);
    assert!(!app.job.lock().unwrap().problems.is_empty() && has_to_stop(&app));
    drop(wads);
    assert_eq!(stop(&app, || true), Stopped::Yes);
    s.assert_stock();
    let _ = fs::remove_dir_all(&dir);
}

/// Mods that the last session left in the game are taken out at the start, and the page says so.
#[test]
fn the_next_start_stops_what_was_left() {
    let s = Applied::new("for_app_left");
    let (app, dir) = app_with("left", &s);
    app.settings.lock().unwrap().stop_on_close = false;
    assert!(!stop_what_was_left(&app));
    app.settings.lock().unwrap().stop_on_close = true;
    assert!(stop_what_was_left(&app));
    let job = finished(&app);
    assert!(job.problems.is_empty() && job.notices.len() == 1, "{job:?}");
    assert_eq!(page_state(&app)["patcher_active"], false);
    s.assert_stock();
    assert!(!stop_what_was_left(&app));
    let _ = fs::remove_dir_all(&dir);
}

/// While something takes long the button tells how far it is, not only that a job runs.
#[test]
fn a_long_job_shows_how_far_it_is() {
    let (app, root) = test_app("progress");
    let step = || page_state(&app)["job"]["step"].as_str().unwrap().to_string();
    app.job.lock().unwrap().begin("Syncing…");
    let reading = crate::progress::Progress::start("Reading", 4);
    reading.add(1);
    // Another test may have something under way as well.
    assert!(step().ends_with('%'), "{}", step());
    app.job.lock().unwrap().end();
    assert_eq!(step(), "");
    drop(reading);
    let _ = std::fs::remove_dir_all(&root);
}

/// A switch flipped while a sync runs that then fails gets its own pass, and the error stays.
#[test]
fn a_request_during_a_failing_sync_is_not_lost() {
    let (app, dir) = test_app("pending");
    *app.patcher_active.lock().unwrap() = true;
    let app = Arc::new(app);
    trigger_reconcile(app.clone());
    let until = std::time::Instant::now() + std::time::Duration::from_millis(400);
    while std::time::Instant::now() < until {
        let job = app.job.lock().unwrap();
        // Over between two requests: the last one was made before its pass.
        if !job.running {
            break;
        }
        *app.sync_pending.lock().unwrap() = true; // what a request does while a job runs
        drop(job);
        thread::sleep(std::time::Duration::from_millis(1));
    }
    let job = finished(&app);
    assert!(!*app.sync_pending.lock().unwrap(), "{job:?}");
    assert_eq!(job.problems.len(), 1, "{job:?}");
    let _ = fs::remove_dir_all(&dir);
}

/// A panic ends the job, and the next one runs.
#[test]
fn a_panic_ends_the_job() {
    let (app, dir) = test_app("panic");
    let app = Arc::new(app);
    app.job.lock().unwrap().running = true;
    run_job(app.clone(), |_| panic!("on purpose"));
    assert!(finished(&app).problems[0].text.contains("Stop the patcher"));
    let _ = fs::remove_dir_all(&dir);
}

/// Two copies of the app with their own folders: the second refuses to apply over the first.
#[test]
fn another_copy_of_the_app_is_not_applied_over() {
    let s = Applied::new("for_app_two");
    let (mut app, dir) = test_app("two");
    app.state_dir = fs::canonicalize(&dir).unwrap();
    // This copy keeps its state beside itself; the other one, with the mod, uses the user's folder.
    app.home = Some(s.state_dir.clone());
    assert!(app.another_copy_applied(&s.game).unwrap().contains("Another copy"));
    assert!(app.another_copy_applied(&dir).is_none(), "another install");
    // The other way round: this copy is in the user's folder, and the other one made itself known.
    let home = dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let (blank, other_dir) = test_app("two_other");
    let other = SharedApp { state_dir: fs::canonicalize(&s.state_dir).unwrap(), home: Some(home.clone()), ..blank };
    assert!(other.another_copy_applied(&s.game).is_none());
    app.state_dir = fs::canonicalize(&home).unwrap();
    app.home = Some(home.clone());
    assert!(app.another_copy_applied(&s.game).is_some());
    assert_eq!(fs::read_to_string(home.join("other_copies.txt")).unwrap().lines().count(), 1);
    let _ = (fs::remove_dir_all(&dir), fs::remove_dir_all(&other_dir));
}

/// A damaged file of the app is set aside and named, never read as an empty library and overwritten.
#[test]
fn damaged_files_are_set_aside() {
    let (app, dir) = test_app("damaged");
    let path = dir.join("library.json");
    let mut notes = Vec::new();
    let read = |notes: &mut Vec<String>| -> Vec<LibraryMod> { read_or_set_aside(&path, "Import them again.", notes) };
    assert!(read(&mut notes).is_empty() && notes.is_empty(), "no file yet");
    app.save_library(&[]).unwrap();
    assert!(read(&mut notes).is_empty() && notes.is_empty());
    fs::write(&path, "[{\"id\": \"a\", ").unwrap();
    assert!(read(&mut notes).is_empty());
    assert!(notes.len() == 1 && notes[0].contains("Import them again."), "{notes:?}");
    assert!(!path.exists() && dir.join("library.damaged.json").is_file());
    let _ = fs::remove_dir_all(&dir);
}

/// What League's log says about a match: how it ended, and its errors with all their lines.
#[test]
fn a_league_log_tells_how_the_match_ended() {
    use super::last_match::read_game_log;
    let usual = "000000.000| ALWAYS| Logging started at 2026-12-23T13:28:27.741\n\
                 000007.169|  ERROR| >>> BuffHashMap::HashToName - Match not found for hash 0c458c81\n";
    let normal = format!("{usual}000024.817| ALWAYS| r3dRenderLayer::Close() exit\n");
    assert_eq!(read_game_log(&normal), (true, Vec::new()));
    let missing = "000009.000|  ERROR| Can't load emission skeleton: x.skl\n";
    let corrupt = "000010.000| ALWAYS| ALE-9D171D1D FATAL ERROR - Installation is corrupt.\n\
                   WadFile chunk verification failed\nChunk: 0f6f\n\n";
    let (ended, errors) = read_game_log(&format!("{usual}{missing}{missing}{corrupt}"));
    assert!(!ended);
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert_eq!(errors[0], "Can't load emission skeleton: x.skl");
    assert!(errors[1].starts_with("ALE-9D171D1D") && errors[1].ends_with("Chunk: 0f6f"), "{}", errors[1]);
    assert_eq!(read_game_log(""), (false, Vec::new()));
}

/// GitHub's answer about a release with the setup of `version`.
fn github_says(tag: &str, version: &str) -> serde_json::Value {
    let name = format!("Magnolia_Setup_{version}.exe");
    serde_json::json!({ "tag_name": tag, "assets": [
        { "name": "notes.txt", "browser_download_url": "https://x/notes.txt" },
        { "name": name, "browser_download_url": format!("https://x/{name}") },
    ] })
}

/// Only a higher version is an update, by its numbers and not by its letters.
#[test]
fn newer_releases_are_found() {
    let found = |tag: &str, current: &str| newer(&github_says(tag, "1.10.0"), current).map(|r| r.version);
    assert_eq!(found("1.10.0", "1.9.3").as_deref(), Some("1.10.0"));
    assert_eq!(found("v1.10.0", "1.0.0").as_deref(), Some("1.10.0"));
    for (tag, current) in [("1.10.0", "1.10.0"), ("1.10.0", "1.11.0"), ("1.10.0", "2.0.0")] {
        assert_eq!(found(tag, current), None, "{tag} over {current}");
    }
    for odd in ["", "1.10", "1.10.0.1", "1.10.0-beta", "latest", "../1.10.0", "1.-1.0"] {
        assert_eq!(found(odd, "1.0.0"), None, "{odd}");
    }
    assert!(newer(&serde_json::json!({ "message": "Not Found" }), "1.0.0").is_none());

    let release = newer(&github_says("1.10.0", "1.10.0"), "1.0.0").unwrap();
    assert_eq!(release.page(), "https://github.com/Alban1911/Magnolia/releases/tag/1.10.0");
    // The page is told nothing it could use to download something else.
    assert_eq!(serde_json::to_value(&release).unwrap(), serde_json::json!({"version": "1.10.0", "can_install": false}));
}

/// A signature counts as long as the file is what was signed.
#[test]
fn signatures_are_checked() {
    let own = std::env::current_exe().unwrap();
    assert_eq!(signer(&own, false), None, "nobody signs the tests");
    assert_eq!(signer(Path::new("C:/no/such.exe"), false), None);

    let edge = Path::new(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe");
    if !edge.is_file() {
        return;
    }
    assert_eq!(signer(edge, false).as_deref(), Some("Microsoft Corporation"));
    let dir = std::env::temp_dir().join(format!("magnolia_signed_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let copy = dir.join("copy.exe");
    let mut bytes = fs::read(edge).unwrap();
    fs::write(&copy, &bytes).unwrap();
    assert_eq!(signer(&copy, false).as_deref(), Some("Microsoft Corporation"));
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    fs::write(&copy, &bytes).unwrap();
    assert_eq!(signer(&copy, false), None, "one bit was changed");
    let _ = fs::remove_dir_all(&dir);
}

/// The setup of 1.0.0, from GitHub: accepted from its publisher only, and closed to changes from then on.
#[test]
#[ignore = "uses the network"]
fn a_setup_is_downloaded_and_checked() {
    let dir = std::env::temp_dir().join(format!("magnolia_setup_{}", std::process::id()));
    let url = "https://github.com/Alban1911/Magnolia/releases/download/1.0.0/Magnolia_Setup_1.0.0.exe";
    let refused = download(url, &dir, "Somebody Else").err().unwrap().to_string();
    assert!(refused.contains("signed by") && refused.contains("not by Somebody Else"), "{refused}");
    let path = dir.join("Magnolia_Setup.exe");
    let publisher = signer(&path, true).unwrap();
    let setup = download(url, &dir, &publisher).unwrap();
    assert!(fs::write(&path, b"something else").is_err());
    drop(setup);
    let mut bytes = fs::read(&path).unwrap();
    let last = bytes.len() / 2;
    bytes[last] ^= 1;
    fs::write(&path, &bytes).unwrap();
    assert!(open_signed(path, &publisher).err().unwrap().to_string().contains("missing or not valid"));
    let _ = fs::remove_dir_all(&dir);
}
