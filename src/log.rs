//! `magnolia.log` in the state folder: what the app did and what went wrong, one line each. It is made to be
//! shared in a report: the user's folder is written as `%USERPROFILE%`.

use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A log larger than this makes way for a new one at the next start. The one before is kept beside it.
const MAX_SIZE: u64 = 512 << 10;
/// Longest text of a line, in characters: some messages list many files.
const MAX_TEXT: usize = 1000;

static FILE: Mutex<Option<File>> = Mutex::new(None);

/// Where the log of the state folder `dir` is.
pub fn path(dir: &Path) -> PathBuf {
    dir.join("magnolia.log")
}

/// Write to the log of the state folder `dir` from now on. Before that, and if it can't be opened, lines only
/// go to the error output.
pub fn open(dir: &Path) {
    let path = path(dir);
    let _ = fs::create_dir_all(dir);
    if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_SIZE) {
        let _ = fs::rename(&path, dir.join("magnolia.old.log"));
    }
    *FILE.lock().unwrap_or_else(|p| p.into_inner()) = OpenOptions::new().create(true).append(true).open(&path).ok();
}

/// Something the app did.
pub fn info(text: impl Display) {
    write("info ", &text);
}

/// Something that did not work as the user wished.
pub fn warn(text: impl Display) {
    write("warn ", &text);
}

/// Something that is broken, or that the user asked for and did not get.
pub fn error(text: impl Display) {
    write("ERROR", &text);
}

fn write(level: &str, text: &dyn Display) {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let line = format!("{} {level} {}\n", now(), one_line(&text.to_string(), &home));
    eprint!("{line}");
    if let Some(file) = FILE.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
        let _ = file.write_all(line.as_bytes());
    }
}

/// `text` as one line, not too long, without the user's folder `home`.
fn one_line(text: &str, home: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let mut line = lines.join(" | ").replace(r"\\?\", "");
    if !home.is_empty() {
        for spelled in [home.to_string(), home.replace('\\', "/"), home.replace('\\', r"\\")] {
            line = replace_ignoring_case(&line, &spelled, "%USERPROFILE%");
        }
    }
    match line.char_indices().nth(MAX_TEXT) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

fn replace_ignoring_case(text: &str, from: &str, to: &str) -> String {
    // The lengths stay the same: only ASCII letters change.
    let (low, from) = (text.to_ascii_lowercase(), from.to_ascii_lowercase());
    let mut out = String::new();
    let mut at = 0;
    for (i, found) in low.match_indices(&from) {
        out.push_str(&text[at..i]);
        out.push_str(to);
        at = i + found.len();
    }
    out + &text[at..]
}

/// The local time, `2026-12-23 13:30:05`.
fn now() -> String {
    /// `SYSTEMTIME`: year, month, day of the week, day, hour, minute, second, milliseconds.
    #[repr(C)]
    struct SystemTime([u16; 8]);
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(time: *mut SystemTime);
    }
    let mut time = SystemTime([0; 8]);
    // SAFETY: Windows fills the structure, which has its size and layout.
    unsafe { GetLocalTime(&mut time) };
    let [year, month, _, day, hour, minute, second, _] = time.0;
    format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_short_and_does_not_name_the_user() {
        let home = r"C:\Users\Some One";
        let said = |text: &str| one_line(text, home);
        assert_eq!(said("a failed:\n  because of b\n\n"), "a failed: | because of b");
        assert_eq!(said(r"cannot write \\?\C:\Users\some one\x.wad"), r"cannot write %USERPROFILE%\x.wad");
        assert_eq!(
            said(r#"{"C:\\Users\\Some One\\x"} é c:/users/some one/y"#),
            r#"{"%USERPROFILE%\\x"} é %USERPROFILE%/y"#
        );
        assert_eq!(said(&"é".repeat(MAX_TEXT)).chars().count(), MAX_TEXT);
        assert_eq!(said(&"é".repeat(MAX_TEXT + 1)), "é".repeat(MAX_TEXT) + "…");
        assert_eq!(one_line("C:\\x", ""), "C:\\x");
        assert!(now().len() == 19 && now().starts_with("20"), "{}", now());
    }

    /// Only this test opens a log: the others would write to it too.
    #[test]
    fn a_large_log_makes_way_for_a_new_one() {
        let dir = std::env::temp_dir().join(format!("magnolia_log_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        open(&dir);
        warn("first");
        open(&dir);
        info("second");
        let text = fs::read_to_string(path(&dir)).unwrap();
        assert!(text.find(" warn  first\n") < text.find(" info  second\n") && text.contains("first"), "{text}");
        fs::write(path(&dir), vec![b'x'; MAX_SIZE as usize + 1]).unwrap();
        open(&dir);
        error("third");
        *FILE.lock().unwrap() = None;
        assert!(fs::read_to_string(path(&dir)).unwrap().contains(" ERROR third\n"));
        assert_eq!(fs::metadata(dir.join("magnolia.old.log")).unwrap().len(), MAX_SIZE + 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
