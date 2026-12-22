//! One Magnolia at a time.

use crate::window::WINDOW_CLASS;

/// Whether this is the only Magnolia running: two would write over each other's backups. The other
/// one's window is brought to the front instead. Windows drops the claim when this process ends, however
/// it ends.
pub fn claim_single_instance() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(attributes: *const core::ffi::c_void, owner: i32, name: *const u16) -> isize;
        fn GetLastError() -> u32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> isize;
        fn IsIconic(window: isize) -> i32;
        fn ShowWindow(window: isize, command: i32) -> i32;
        fn SetForegroundWindow(window: isize) -> i32;
        fn MessageBoxW(owner: isize, text: *const u16, title: *const u16, kind: u32) -> i32;
    }
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const SW_RESTORE: i32 = 9;
    const MB_ICONINFORMATION: u32 = 0x40;
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let (name, class) = (wide("Global\\MagnoliaModManager"), wide(WINDOW_CLASS));
    // SAFETY: every pointer is null where the call allows it, or a zero-terminated string that outlives the
    // call. The mutex is never closed: it is held as long as the process runs.
    unsafe {
        let mutex = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        // No mutex at all: it belongs to another user's Magnolia.
        if mutex != 0 && GetLastError() != ERROR_ALREADY_EXISTS {
            return true;
        }
        match FindWindowW(class.as_ptr(), std::ptr::null()) {
            0 => {
                MessageBoxW(
                    0,
                    wide("Magnolia is already running.").as_ptr(),
                    wide("Magnolia").as_ptr(),
                    MB_ICONINFORMATION,
                );
            }
            window => {
                if IsIconic(window) != 0 {
                    ShowWindow(window, SW_RESTORE);
                }
                SetForegroundWindow(window);
            }
        }
    }
    false
}
