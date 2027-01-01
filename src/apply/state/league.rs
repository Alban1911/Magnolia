//! Whether League is running, and its client.

/// Whether a game is running: no game file may change then. Never in unit tests: their installs are
/// made up, and must not depend on what runs on the machine.
pub(crate) fn is_league_running() -> bool {
    !cfg!(test) && process("League of Legends.exe").is_some()
}

/// The process of the League client (the window a match is started from), when it is open. None in unit tests.
pub(crate) fn league_client() -> Option<u32> {
    process("LeagueClient.exe").filter(|_| !cfg!(test))
}

/// The process of a program whose file is named `exe`, if one runs. Asks Windows itself: while it shuts down,
/// no program that could tell can be started any more. One without threads is over, or the copy Windows made of
/// one that hung: it can stay listed until the PC restarts.
fn process(exe: &str) -> Option<u32> {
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
            return None;
        }
        let mut process: Process = std::mem::zeroed();
        process.size = std::mem::size_of::<Process>() as u32;
        let mut there = Process32FirstW(snapshot, &mut process) != 0;
        let mut found = None;
        while there && found.is_none() {
            let name = process.exe.split(|&c| c == 0).next().unwrap_or_default();
            let named = String::from_utf16_lossy(name).eq_ignore_ascii_case(exe);
            found = (named && process.threads > 0).then_some(process.id);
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
        assert!(process(&name).is_some() && process(&name) == process(&name.to_uppercase()));
        assert!(process("no such program.exe").is_none() && process("").is_none());
    }

    /// What Windows copies of a program that hangs, to report it, has the program's name and can outlive it. No
    /// game runs in it.
    #[test]
    fn the_copy_of_a_program_that_hung_is_not_running() {
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        extern "system" {
            fn PssCaptureSnapshot(process: isize, what: u32, context: u32, snapshot: *mut isize) -> u32;
            fn PssFreeSnapshot(process: isize, snapshot: isize) -> u32;
            fn GetCurrentProcess() -> isize;
        }
        const PSS_CAPTURE_VA_CLONE: u32 = 1;
        // A program no other test and no one on this machine runs. It waits for its input.
        let name = format!("magnolia-hung-{}.exe", std::process::id());
        let exe = std::env::temp_dir().join(&name);
        std::fs::copy(std::env::var_os("ComSpec").unwrap(), &exe).unwrap();
        let mut program = std::process::Command::new(&exe)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let id = program.id();
        let mut copy = 0;
        // SAFETY: the program's handle is open until `program` is dropped, and `copy` outlives the call.
        let error = unsafe { PssCaptureSnapshot(program.as_raw_handle() as isize, PSS_CAPTURE_VA_CLONE, 0, &mut copy) };
        let while_it_ran = process(&name);
        program.kill().unwrap();
        program.wait().unwrap();
        drop(program);
        let afterwards = process(&name);
        if error == 0 {
            // SAFETY: the snapshot was made above, for this process, and is freed once.
            unsafe { PssFreeSnapshot(GetCurrentProcess(), copy) };
        }
        // Windows lets go of the file a moment after the copy is gone.
        for _ in 0..100 {
            if std::fs::remove_file(&exe).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(error, 0, "no copy was made");
        assert_eq!((while_it_ran, afterwards), (Some(id), None));
    }
}
