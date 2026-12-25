//! How far something that takes long is, for the page: reading the game's files, a download.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

struct Task {
    what: String,
    done: AtomicU64,
    total: u64,
}

impl Task {
    fn text(&self) -> Option<String> {
        let percent = (self.done.load(Ordering::Relaxed) * 100).checked_div(self.total)?;
        Some(format!("{}… {}%", self.what, percent.min(99)))
    }
}

/// What is under way, in the order it started.
static NOW: Mutex<Vec<Arc<Task>>> = Mutex::new(Vec::new());

fn now() -> MutexGuard<'static, Vec<Arc<Task>>> {
    NOW.lock().unwrap_or_else(|p| p.into_inner())
}

/// What started last of all that is under way, and how much of it is done.
pub(crate) fn text() -> Option<String> {
    now().iter().rev().find_map(|task| task.text())
}

/// Something that takes long, until this is dropped.
pub(crate) struct Progress(Arc<Task>);

impl Progress {
    /// `what` starts, and is over when `total` was added.
    pub(crate) fn start(what: impl Into<String>, total: u64) -> Progress {
        let task = Arc::new(Task { what: what.into(), done: AtomicU64::new(0), total });
        now().push(task.clone());
        Progress(task)
    }

    pub(crate) fn add(&self, n: u64) {
        self.0.done.fetch_add(n, Ordering::Relaxed);
    }

    /// `n` that were added are not done after all.
    pub(crate) fn take_back(&self, n: u64) {
        self.0.done.fetch_sub(n, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn text(&self) -> Option<String> {
        self.0.text()
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        now().retain(|task| !Arc::ptr_eq(task, &self.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_tells_how_much_is_done() {
        let p = Progress::start("Reading", 200);
        assert_eq!(p.text().as_deref(), Some("Reading… 0%"));
        p.add(150);
        p.take_back(50);
        assert_eq!(p.text().as_deref(), Some("Reading… 50%"));
        // More than expected: still not over.
        p.add(500);
        assert_eq!(p.text().as_deref(), Some("Reading… 99%"));
        assert_eq!(Progress::start("Nothing", 0).text(), None);
        // One that started later and is over does not hide it.
        drop(Progress::start("Downloading", 10));
        assert!(now().iter().any(|task| Arc::ptr_eq(task, &p.0)));
    }
}
