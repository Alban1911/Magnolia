//! How long picks in champion select take, on a copy of a League install and of a library.

use super::rehearse;
use crate::ui::carousel::CarouselPick;
use crate::ui::jobs::trigger_reconcile;
use crate::ui::startup::open;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// `MAGNOLIA_SCRATCH`: a folder with `Game` and `state`, both copies. `MAGNOLIA_PICKS`: library ids in the order
/// they are picked, `-` for none. `MAGNOLIA_AHEAD`: those made ready first.
#[test]
#[ignore = "changes the game files in a copy of a League install (MAGNOLIA_SCRATCH)"]
fn how_long_picks_take() {
    let scratch = PathBuf::from(std::env::var("MAGNOLIA_SCRATCH").expect("MAGNOLIA_SCRATCH"));
    let app = Arc::new(open(&scratch.join("state")).unwrap());
    let game = PathBuf::from(&app.settings.lock().unwrap().game_dir);
    assert!(game.starts_with(&scratch), "{} is no copy", game.display());
    *app.patcher_active.lock().unwrap() = true;
    let ahead: HashSet<String> =
        std::env::var("MAGNOLIA_AHEAD").unwrap_or_default().split(',').map(Into::into).collect();
    for id in ahead.iter().filter(|id| !id.is_empty()) {
        let start = Instant::now();
        let ready = rehearse(&app, id, &|| false).unwrap().expect("something to make ready");
        ready.build(&app).unwrap();
        println!("READY {id}: {} ms, {} MB", start.elapsed().as_millis(), ready.size >> 20);
        app.ahead.keep(ready);
    }
    for id in std::env::var("MAGNOLIA_PICKS").expect("MAGNOLIA_PICKS").split(',') {
        let pick = (id != "-").then(|| CarouselPick { mod_id: id.into(), champion_id: 1, game_id: 1 });
        *app.carousel_pick.lock().unwrap() = pick;
        let start = Instant::now();
        trigger_reconcile(app.clone());
        let mut steps: Vec<(u128, String)> = Vec::new();
        let job = loop {
            let job = app.job.lock().unwrap().clone();
            if steps.last().is_none_or(|s| s.1 != job.step) {
                steps.push((start.elapsed().as_millis(), job.step.clone()));
            }
            if !job.running {
                break job;
            }
            sleep(Duration::from_millis(1));
        };
        println!("PICK {id}: {} ms {steps:?} {:?}", start.elapsed().as_millis(), job.problems);
    }
}
