//! Whether League is running.

/// Whether a game is running: no game file may change then. Never in unit tests: their installs are
/// made up, and must not depend on what runs on the machine.
pub(crate) fn is_league_running() -> bool {
    !cfg!(test) && is_running("League of Legends.exe")
}

/// Whether a program whose file is named `exe` runs. Asks Windows itself: while it shuts down, no program
/// that could tell can be started any more.
fn is_running(exe: &str) -> bool {
    /// `PROCESSENTRY32W`
    #[repr(C)]
    struct Process {
        size: u32,
        usage: u32,
        id: u32,
        heap: usize,
        module: u32,
        threads: u32,
        parent: u32,
        priority: i32,
        flags: u32,
        exe: [u16; 260],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(what: u32, process: u32) -> isize;
        fn Process32FirstW(snapshot: isize, process: *mut Process) -> i32;
        fn Process32NextW(snapshot: isize, process: *mut Process) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }
    const TH32CS_SNAPPROCESS: u32 = 2;
    const INVALID_HANDLE: isize = -1;
    // SAFETY: `Process` is plain numbers, laid out as Windows expects, with its size set. The snapshot is
    // valid until it is closed, once.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE {
            return false;
        }
        let mut process: Process = std::mem::zeroed();
        process.size = std::mem::size_of::<Process>() as u32;
        let mut there = Process32FirstW(snapshot, &mut process) != 0;
        let mut found = false;
        while there && !found {
            let name = process.exe.split(|&c| c == 0).next().unwrap_or_default();
            found = String::from_utf16_lossy(name).eq_ignore_ascii_case(exe);
            there = Process32NextW(snapshot, &mut process) != 0;
        }
        CloseHandle(snapshot);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program is found by the name of its file, whatever its case.
    #[test]
    fn running_programs_are_found_by_name() {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().into_owned();
        assert!(is_running(&name) && is_running(&name.to_uppercase()));
        assert!(!is_running("no such program.exe") && !is_running(""));
    }
}
