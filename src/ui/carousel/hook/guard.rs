//! The second Magnolia, run as an administrator: it registers the DLL for the League client, waits without using the
//! processor until the first one ends, asks it to stop or crashes, or until Windows shuts down, and takes it out
//! again.
//!
//! Anybody can start it, and Windows then asks the user with Magnolia's name. So it takes no path: it registers the
//! DLL beside its own exe, signed by the same publisher, and nobody can exchange that file while it is registered.

use super::registry::LEAGUE_CLIENT;
use super::{dll, Registered};
use crate::log;
use crate::ui::http::launch_token;
use crate::ui::signature::signer;
use anyhow::{bail, Context, Result};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;

const GUARD: &str = "--client-hook-guard";
/// The uninstaller calls it, too (`installer.iss`).
const CLEAN_UP: &str = "--client-hook-disable";

/// How the helper ends when it could not do its work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Failure {
    Registry = 10,
    Foreign = 11,
    NoDll = 12,
    NotSigned = 13,
}

impl Failure {
    fn said(code: u32) -> String {
        let text = match code {
            c if c == Failure::Registry as u32 => "The Windows registry could not be changed.",
            c if c == Failure::Foreign as u32 => "Another tool is registered for the League client. Turn it off first.",
            c if c == Failure::NoDll as u32 => "magnolia_client.dll is missing. Install Magnolia again.",
            c if c == Failure::NotSigned as u32 => {
                "magnolia_client.dll is not the one of this Magnolia. Install Magnolia again."
            }
            _ => return format!("The helper of Magnolia ended too early ({code})."),
        };
        text.to_string()
    }
}

const SYNCHRONIZE: u32 = 0x0010_0000;
const WAIT_TIMEOUT: u32 = 0x102;
const INFINITE: u32 = u32::MAX;
/// What `GetCurrentProcess` answers.
const THIS_PROCESS: isize = -1;

#[link(name = "kernel32")]
extern "system" {
    fn WaitForSingleObject(handle: isize, ms: u32) -> u32;
    fn WaitForMultipleObjects(count: u32, handles: *const isize, all: i32, ms: u32) -> u32;
    fn GetExitCodeProcess(process: isize, code: *mut u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, id: u32) -> isize;
    fn CreateEventW(security: *const c_void, manual: i32, set: i32, name: *const u16) -> isize;
    fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> isize;
    fn SetEvent(event: isize) -> i32;
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn raw(handle: &OwnedHandle) -> isize {
    handle.as_raw_handle() as isize
}

/// # Safety
/// `handle` is 0 or a handle that nobody else closes.
unsafe fn owned(handle: isize) -> Option<OwnedHandle> {
    (handle != 0).then(|| unsafe { OwnedHandle::from_raw_handle(handle as _) })
}

/// The names of the events of one guard: it is ready, it has to stop.
fn event_names(token: &str) -> [Vec<u16>; 2] {
    ["ready", "stop"].map(|what| wide(&format!(r"Local\MagnoliaHookGuard_{what}_{token}")))
}

#[link(name = "advapi32")]
extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        text: *const u16,
        revision: u32,
        descriptor: *mut *mut c_void,
        size: *mut u32,
    ) -> i32;
    fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
        descriptor: *const c_void,
        revision: u32,
        parts: u32,
        text: *mut *mut u16,
        length: *mut u32,
    ) -> i32;
    fn GetSecurityInfo(
        handle: isize,
        kind: u32,
        parts: u32,
        owner: *mut *mut c_void,
        group: *mut *mut c_void,
        access: *mut *mut c_void,
        audit: *mut *mut c_void,
        descriptor: *mut *mut c_void,
    ) -> u32;
    fn SetKernelObjectSecurity(handle: isize, parts: u32, descriptor: *const c_void) -> i32;
}

/// Who may do something with a process or an event, and not who owns it.
const ACCESS: u32 = 4;

/// Who may do what with this process, in the language of Windows for it (SDDL).
fn access_to_this_process() -> Option<String> {
    const KERNEL_OBJECT: u32 = 6;
    let (mut descriptor, mut text, mut length) = (null_mut(), null_mut(), 0);
    let none = null_mut;
    // SAFETY: what Windows makes is read as long as it says, and freed after its last use.
    unsafe {
        if GetSecurityInfo(THIS_PROCESS, KERNEL_OBJECT, ACCESS, none(), none(), none(), none(), &mut descriptor) != 0 {
            return None;
        }
        let made = ConvertSecurityDescriptorToStringSecurityDescriptorW(descriptor, 1, ACCESS, &mut text, &mut length);
        LocalFree(descriptor);
        if made == 0 {
            return None;
        }
        let said = String::from_utf16_lossy(std::slice::from_raw_parts(text, length as usize));
        LocalFree(text.cast());
        Some(said.trim_end_matches('\0').to_string())
    }
}

/// Let the helper wait for the end of this process, also when it runs as another user, the administrator of the PC.
/// Nothing else is allowed to anybody by it.
fn let_administrators_wait() -> Option<()> {
    let access = access_to_this_process()?;
    let wait = format!("(A;;0x{SYNCHRONIZE:x};;;BA)");
    // Not when everybody may do everything already.
    if access.contains("NO_ACCESS_CONTROL") || access.contains(&wait) {
        return Some(());
    }
    let (access, mut descriptor) = (wide(&(access + &wait)), null_mut());
    // SAFETY: the text ends with a zero, and the descriptor is freed after its last use.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(access.as_ptr(), 1, &mut descriptor, null_mut()) == 0 {
            return None;
        }
        let set = SetKernelObjectSecurity(THIS_PROCESS, ACCESS, descriptor);
        LocalFree(descriptor);
        (set != 0).then_some(())
    }
}

/// An event that the helper can open, also when it runs as another user, the administrator of the PC.
fn create_event(name: &[u16]) -> Result<OwnedHandle> {
    /// `SECURITY_ATTRIBUTES`
    #[repr(C)]
    struct Security {
        size: u32,
        descriptor: *mut c_void,
        inherit: i32,
    }
    /// Everything for administrators, the system and who is signed in at this PC.
    const WHO: &str = "D:(A;;GA;;;BA)(A;;GA;;;SY)(A;;GA;;;IU)";
    let mut security = Security { size: size_of::<Security>() as u32, descriptor: null_mut(), inherit: 0 };
    // SAFETY: the texts end with a zero, and the descriptor is freed after its last use.
    unsafe {
        let who = wide(WHO);
        ConvertStringSecurityDescriptorToSecurityDescriptorW(who.as_ptr(), 1, &mut security.descriptor, null_mut());
        let event = owned(CreateEventW((&raw const security).cast(), 1, 0, name.as_ptr()));
        LocalFree(security.descriptor);
        event.context("no event could be made for the helper")
    }
}

/// Run this exe again as an administrator, with `arguments`.
fn run_elevated(arguments: &str) -> Result<OwnedHandle> {
    /// `SHELLEXECUTEINFOW`
    #[repr(C)]
    struct Execute {
        size: u32,
        mask: u32,
        window: isize,
        verb: *const u16,
        file: *const u16,
        arguments: *const u16,
        folder: *const u16,
        show: i32,
        instance: isize,
        id_list: *const c_void,
        class: *const u16,
        class_key: isize,
        hot_key: u32,
        icon: isize,
        process: isize,
    }
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteExW(execute: *mut Execute) -> i32;
    }
    const SEE_MASK_NOCLOSEPROCESS: u32 = 0x40;
    const ERROR_CANCELLED: i32 = 1223;

    let exe: Vec<u16> = std::env::current_exe()?.as_os_str().encode_wide().chain([0]).collect();
    let (verb, arguments) = (wide("runas"), wide(arguments));
    // SAFETY: numbers and pointers that may be null.
    let mut execute: Execute = unsafe { std::mem::zeroed() };
    execute.size = size_of::<Execute>() as u32;
    execute.mask = SEE_MASK_NOCLOSEPROCESS;
    (execute.verb, execute.file, execute.arguments) = (verb.as_ptr(), exe.as_ptr(), arguments.as_ptr());
    // SAFETY: laid out as Windows expects, with its size set; the texts end with a zero and outlive the call.
    if unsafe { ShellExecuteExW(&mut execute) } == 0 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() == Some(ERROR_CANCELLED) {
            bail!("Windows asked for your permission, and did not get it.");
        }
        return Err(anyhow::Error::from(e).context("Windows could not start the helper of Magnolia"));
    }
    // SAFETY: asked for with the mask, and ours to close.
    unsafe { owned(execute.process) }.context("the helper of Magnolia could not be started")
}

/// How the helper `process` ended.
fn ended(process: &OwnedHandle) -> Result<()> {
    let mut code = 1;
    // SAFETY: the handle is open.
    unsafe { GetExitCodeProcess(raw(process), &mut code) };
    match code {
        0 => Ok(()),
        code => bail!(Failure::said(code)),
    }
}

/// The helper that keeps the DLL registered. Dropped, it is told to stop.
pub(in crate::ui) struct Guard {
    process: OwnedHandle,
    stop: OwnedHandle,
}

impl Guard {
    pub(in crate::ui) fn is_alive(&self) -> bool {
        // SAFETY: the handle is open.
        unsafe { WaitForSingleObject(raw(&self.process), 0) == WAIT_TIMEOUT }
    }

    /// Have the DLL taken out, and wait for it.
    pub(in crate::ui) fn stop(self) -> Result<()> {
        const TAKES_MS: u32 = 2_500;
        // SAFETY: the handles are open.
        let done = unsafe {
            SetEvent(raw(&self.stop));
            WaitForSingleObject(raw(&self.process), TAKES_MS) != WAIT_TIMEOUT
        };
        if !done {
            bail!("the helper of Magnolia does not answer");
        }
        ended(&self.process)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: the handle is open.
        unsafe { SetEvent(raw(&self.stop)) };
    }
}

pub(super) fn start() -> Result<Guard> {
    const STARTS_IN_MS: u32 = 30_000;
    let token = &launch_token()[..16];
    let [ready, stop] = event_names(token);
    let (ready, stop) = (create_event(&ready)?, create_event(&stop)?);
    if let_administrators_wait().is_none() {
        log::warn("a helper that runs as another user may not be able to wait for Magnolia");
    }
    let guard = Guard { process: run_elevated(&format!("{GUARD} {} {token}", std::process::id()))?, stop };
    let either = [raw(&ready), raw(&guard.process)];
    // SAFETY: the handles are open.
    match unsafe { WaitForMultipleObjects(2, either.as_ptr(), 0, STARTS_IN_MS) } {
        0 => Ok(guard),
        1 => ended(&guard.process).and(Err(anyhow::anyhow!("The helper of Magnolia ended too early."))),
        _ => bail!("The helper of Magnolia does not answer."),
    }
}

pub(super) fn clean_up() -> Result<()> {
    let process = run_elevated(CLEAN_UP)?;
    // SAFETY: the handle is open.
    unsafe { WaitForSingleObject(raw(&process), INFINITE) };
    ended(&process)
}

/// Do the work of the helper, when this is it. `Some`: that is done, with the code to end with.
pub fn run_as_helper() -> Option<i32> {
    let mut arguments = std::env::args().skip(1);
    let done = match arguments.next()?.as_str() {
        GUARD => match (arguments.next().and_then(|id| id.parse().ok()), arguments.next()) {
            (Some(parent), Some(token)) => stand_guard(parent, &token),
            _ => Ok(()),
        },
        CLEAN_UP => LEAGUE_CLIENT.remove().map_err(|_| Failure::Registry),
        _ => return None,
    };
    Some(done.map_or_else(|why| why as i32, |()| 0))
}

fn stand_guard(parent: u32, token: &str) -> Result<(), Failure> {
    const EVENT_MODIFY_STATE: u32 = 2;
    let [ready, stop] = event_names(token);
    // SAFETY: the names end with a zero; the handles are ours.
    let handles = unsafe {
        owned(OpenProcess(SYNCHRONIZE, 0, parent))
            .zip(owned(OpenEventW(EVENT_MODIFY_STATE, 0, ready.as_ptr())))
            .zip(owned(OpenEventW(SYNCHRONIZE, 0, stop.as_ptr())))
    };
    // Who started this is gone already: nothing to do.
    let Some(((parent, ready), stop)) = handles else { return Ok(()) };

    let dll = dll().ok_or(Failure::NoDll)?;
    // Until the end.
    let _held = hold(&dll).map_err(|_| Failure::NoDll)?;
    // A copy somebody built is not signed at all.
    let publisher = std::env::current_exe().ok().and_then(|exe| signer(&exe, false));
    if publisher.is_some() && signer(&dll, false) != publisher {
        return Err(Failure::NotSigned);
    }
    if matches!(LEAGUE_CLIENT.registered(&dll), Registered::Foreign(_)) {
        return Err(Failure::Foreign);
    }
    session_end::open_window();
    LEAGUE_CLIENT.set(&dll).map_err(|_| Failure::Registry)?;
    // SAFETY: the handle is open.
    unsafe { SetEvent(raw(&ready)) };
    session_end::wait_for(&[raw(&parent), raw(&stop)]);
    LEAGUE_CLIENT.remove().map_err(|_| Failure::Registry)
}

/// Open `file` so that nobody can change, delete or move it meanwhile.
fn hold(file: &std::path::Path) -> std::io::Result<File> {
    const FILE_SHARE_READ: u32 = 1;
    OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(file)
}

/// The helper has no window to see, but Windows only tells windows that it shuts down.
mod session_end {
    use super::{wide, INFINITE, LEAGUE_CLIENT};
    use std::ffi::c_void;
    use std::ptr::null;

    const WM_ENDSESSION: u32 = 0x16;

    /// `WNDCLASSW`
    #[repr(C)]
    struct Class {
        style: u32,
        procedure: unsafe extern "system" fn(isize, u32, usize, isize) -> isize,
        extra: [i32; 2],
        instance: isize,
        icon: isize,
        cursor: isize,
        background: isize,
        menu: *const u16,
        name: *const u16,
    }
    /// `MSG`
    #[repr(C)]
    struct Message {
        window: isize,
        message: u32,
        first: usize,
        second: isize,
        time: u32,
        at: [i32; 2],
    }
    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassW(class: *const Class) -> u16;
        fn CreateWindowExW(
            extended: u32,
            class: *const u16,
            title: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: isize,
            menu: isize,
            instance: isize,
            data: *const c_void,
        ) -> isize;
        fn DefWindowProcW(window: isize, message: u32, first: usize, second: isize) -> isize;
        fn MsgWaitForMultipleObjects(count: u32, handles: *const isize, all: i32, ms: u32, wake: u32) -> u32;
        fn PeekMessageW(message: *mut Message, window: isize, from: u32, to: u32, remove: u32) -> i32;
        fn DispatchMessageW(message: *const Message) -> isize;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> isize;
        fn SetProcessShutdownParameters(level: u32, flags: u32) -> i32;
    }

    unsafe extern "system" fn on_message(window: isize, message: u32, first: usize, second: isize) -> isize {
        // Windows may end this program as soon as it has returned from here.
        if message == WM_ENDSESSION && first != 0 {
            let _ = LEAGUE_CLIENT.remove();
        }
        unsafe { DefWindowProcW(window, message, first, second) }
    }

    /// Hear that Windows shuts down or the user signs out, before the other programs do.
    pub(super) fn open_window() {
        const FIRST: u32 = 0x3FF;
        let name = wide("MagnoliaHookGuard");
        // SAFETY: laid out as Windows expects; the name ends with a zero and outlives the calls.
        unsafe {
            SetProcessShutdownParameters(FIRST, 0);
            let instance = GetModuleHandleW(null());
            let class = Class {
                style: 0,
                procedure: on_message,
                extra: [0; 2],
                instance,
                icon: 0,
                cursor: 0,
                background: 0,
                menu: null(),
                name: name.as_ptr(),
            };
            RegisterClassW(&class);
            CreateWindowExW(0, name.as_ptr(), name.as_ptr(), 0, 0, 0, 0, 0, 0, 0, instance, null());
        }
    }

    /// Wait for one of `handles`, answering Windows meanwhile.
    pub(super) fn wait_for(handles: &[isize]) {
        const QS_ALLINPUT: u32 = 0x4FF;
        const PM_REMOVE: u32 = 1;
        let count = handles.len() as u32;
        // SAFETY: the handles are open, and a message is only dispatched once it was filled in.
        unsafe {
            while MsgWaitForMultipleObjects(count, handles.as_ptr(), 0, INFINITE, QS_ALLINPUT) == count {
                let mut message: Message = std::mem::zeroed();
                while PeekMessageW(&mut message, 0, 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn the_helper_finds_the_events() {
        let [ready, _] = event_names("0123456789abcdef");
        let event = create_event(&ready).unwrap();
        // SAFETY: the name ends with a zero; the handles are open.
        unsafe {
            let same = owned(OpenEventW(SYNCHRONIZE, 0, ready.as_ptr())).unwrap();
            assert_eq!(WaitForSingleObject(raw(&same), 0), WAIT_TIMEOUT);
            SetEvent(raw(&event));
            assert_eq!(WaitForSingleObject(raw(&same), 0), 0);
        }
    }

    /// An administrator who is not the user of this process is not allowed to otherwise.
    #[test]
    fn the_helper_may_wait_for_this_process() {
        let allowed = || {
            let access = access_to_this_process().unwrap();
            (access.matches(";;;BA)").count(), access)
        };
        let (_, before) = allowed();
        let_administrators_wait().unwrap();
        let (administrators, now) = allowed();
        assert!(administrators > 0, "{now}");
        // Who was allowed before still is, and a second time changes nothing.
        let users = |access: &str| access.matches("(A;").count();
        assert!(users(&now) >= users(&before), "{before} {now}");
        let_administrators_wait().unwrap();
        assert_eq!(allowed().1, now);
    }

    #[test]
    fn a_held_file_can_be_read_but_not_exchanged() {
        let dir = std::env::temp_dir().join(format!("magnolia_held_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.dll");
        fs::write(&file, "a").unwrap();
        let held = hold(&file).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"a");
        assert!(fs::write(&file, "b").is_err());
        assert!(fs::remove_file(&file).is_err());
        assert!(fs::rename(&file, dir.join("b.dll")).is_err());
        assert!(fs::rename(&dir, dir.with_extension("moved")).is_err());
        drop(held);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn says_why_the_helper_ended() {
        for failure in [Failure::Registry, Failure::Foreign, Failure::NoDll, Failure::NotSigned] {
            assert!(!Failure::said(failure as u32).contains("too early"), "{failure:?}");
        }
        assert!(Failure::said(3).contains("(3)"));
    }
}
