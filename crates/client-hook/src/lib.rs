//! `magnolia_client.dll`: shows the custom skins of Magnolia in the champion select of the League client.
//!
//! Only for `LeagueClientUx.exe` and its renderers (`LeagueClientUxRender.exe --type=renderer`), never for the game.
//! Windows starts it in place of the client ([`_BootstrapEntryW`]) while Magnolia is open; it starts the client,
//! and then loads itself into it. Without Magnolia the client is left as it is.
//!
//! How the client is started, loaded into and hooked follows Pengu Loader (<https://github.com/PenguLoader/PenguLoader>,
//! MIT, see THIRD_PARTY.md).

mod browser;
mod cef;
mod imports;
mod pipe;
mod renderer;
mod win32;

use crate::cef::{LibCef, CEF_VERSION_MAJOR};
use crate::imports::ImportHook;
use crate::pipe::{init_paths, log_line, pipe_is_alive};
use crate::win32::{
    proc_address, wide_ptr_to_string, Bool, CloseHandle, CreateProcessW, CreateProcessWFn, CreateRemoteThread,
    DisableThreadLibraryCalls, GetCommandLineW, GetExitCodeProcess, GetExitCodeThread, GetLastError,
    GetModuleFileNameW, HModule, Handle, NtCloseFn, NtQueryInformationProcessFn, NtRemoveProcessDebugFn,
    ProcessInformation, ResumeThread, StartupInfoW, VirtualAllocEx, VirtualFreeEx, WaitForSingleObject,
    WriteProcessMemory, CREATE_SUSPENDED, DEBUG_ONLY_THIS_PROCESS, DLL_PROCESS_ATTACH, INFINITE, MEM_COMMIT,
    MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, WAIT_OBJECT_0,
};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

static THIS_MODULE: AtomicUsize = AtomicUsize::new(0);
static CREATE_PROCESS: ImportHook = ImportHook::new();

/// Loading this library into another process takes a moment. Something holds it up after this time, and the
/// client starts without it.
const LOADING_TAKES_MS: u32 = 10_000;

fn contains_ci(haystack: &str, needle: &str) -> bool {
    haystack.to_ascii_lowercase().contains(&needle.to_ascii_lowercase())
}

fn verify_cef_108() -> bool {
    let Some(cef) = LibCef::get() else {
        log_line("[init] libcef.dll not found — staying inactive");
        return false;
    };
    let major = cef.major_version();
    if major != CEF_VERSION_MAJOR {
        log_line(&format!(
            "[init] unsupported CEF major version {major} (expected {CEF_VERSION_MAJOR}) — staying inactive"
        ));
        return false;
    }
    true
}

unsafe fn inject_this_dll(target_process: Handle) -> bool {
    let module = THIS_MODULE.load(Ordering::Acquire) as HModule;
    if module.is_null() {
        return false;
    }
    let mut path_buf = vec![0u16; 4096];
    let n = GetModuleFileNameW(module, path_buf.as_mut_ptr(), path_buf.len() as u32);
    if n == 0 || (n as usize) >= path_buf.len() {
        return false;
    }
    path_buf[n as usize] = 0;
    let byte_len = ((n as usize) + 1) * std::mem::size_of::<u16>();

    let Some(load_lib) = proc_address(b"kernel32.dll\0", b"LoadLibraryW\0") else {
        return false;
    };

    let remote = VirtualAllocEx(target_process, ptr::null_mut(), byte_len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if remote.is_null() {
        return false;
    }

    let mut loaded = false;
    let mut in_use = false;
    if WriteProcessMemory(target_process, remote, path_buf.as_ptr() as *const c_void, byte_len, ptr::null_mut()) != 0 {
        let thread = CreateRemoteThread(target_process, ptr::null_mut(), 0, load_lib, remote, 0, ptr::null_mut());
        if !thread.is_null() {
            in_use = WaitForSingleObject(thread, LOADING_TAKES_MS) != WAIT_OBJECT_0;
            // What `LoadLibraryW` returned, or half of it: 0 when it failed.
            let mut module = 0;
            loaded = !in_use && GetExitCodeThread(thread, &mut module) != 0 && module != 0;
            CloseHandle(thread);
        }
    }
    if !in_use {
        VirtualFreeEx(target_process, remote, 0, MEM_RELEASE);
    }
    loaded
}

unsafe extern "system" fn hooked_create_process_w(
    lp_application_name: *const u16,
    lp_command_line: *mut u16,
    lp_process_attributes: *mut c_void,
    lp_thread_attributes: *mut c_void,
    b_inherit_handles: Bool,
    dw_creation_flags: u32,
    lp_environment: *mut c_void,
    lp_current_directory: *const u16,
    lp_startup_info: *mut StartupInfoW,
    lp_process_information: *mut ProcessInformation,
) -> Bool {
    let cmd = wide_ptr_to_string(lp_command_line);
    let is_renderer = contains_ci(&cmd, "LeagueClientUxRender.exe") && contains_ci(&cmd, "--type=renderer");

    let original: CreateProcessWFn = std::mem::transmute(CREATE_PROCESS.original());
    let ok = original(
        lp_application_name,
        lp_command_line,
        lp_process_attributes,
        lp_thread_attributes,
        b_inherit_handles,
        if is_renderer { dw_creation_flags | CREATE_SUSPENDED } else { dw_creation_flags },
        lp_environment,
        lp_current_directory,
        lp_startup_info,
        lp_process_information,
    );

    if ok != 0 && is_renderer && !lp_process_information.is_null() {
        let pi = &*lp_process_information;
        let injected = inject_this_dll(pi.process);
        log_line(&format!("[browser] injected renderer pid={} ok={injected}", pi.process_id));
        // One the client wanted to wait is for the client to start.
        if dw_creation_flags & CREATE_SUSPENDED == 0 {
            ResumeThread(pi.thread);
        }
    }

    ok
}

unsafe fn initialize(module: HModule) {
    init_paths(module);
    let mut exe_buf = vec![0u16; 4096];
    let n = GetModuleFileNameW(ptr::null_mut(), exe_buf.as_mut_ptr(), exe_buf.len() as u32);
    if n == 0 || (n as usize) >= exe_buf.len() {
        return;
    }
    let exe = String::from_utf16_lossy(&exe_buf[..n as usize]);

    if contains_ci(&exe, "LeagueClientUx.exe") {
        if !pipe_is_alive() {
            log_line("[init] Magnolia is not running — leaving LeagueClientUx.exe vanilla");
            return;
        }
        log_line("[init] attached to LeagueClientUx.exe");
        if verify_cef_108() {
            browser::install();
            // It is CEF that starts the renderers.
            let ok = CREATE_PROCESS.install(
                Some(c"libcef.dll"),
                c"CreateProcessW",
                hooked_create_process_w as *const c_void,
            );
            log_line(&format!("[init] CreateProcessW hooked: ok={ok}"));
        }
    } else if contains_ci(&exe, "LeagueClientUxRender.exe") {
        let cmd = wide_ptr_to_string(GetCommandLineW());
        if contains_ci(&cmd, "--type=renderer") {
            if !pipe_is_alive() {
                log_line("[init] Magnolia is not running — leaving renderer vanilla");
                return;
            }
            log_line("[init] attached to LeagueClientUxRender.exe --type=renderer");
            if verify_cef_108() {
                renderer::install();
            }
        }
    }
}

/// # Safety
/// For Windows only, which calls it when the library is loaded.
#[no_mangle]
pub unsafe extern "system" fn DllMain(module: HModule, reason: u32, _reserved: *mut c_void) -> Bool {
    if reason == DLL_PROCESS_ATTACH {
        THIS_MODULE.store(module as usize, Ordering::Release);
        DisableThreadLibraryCalls(module);
        initialize(module);
    }
    1
}

/// IFEO Debugger entry point invoked by Windows via:
/// `rundll32.exe "<path>\magnolia_client.dll",_BootstrapEntryW <original LeagueClientUx cmdline>`
///
/// # Safety
/// `command_line` is null or ends with a zero.
#[no_mangle]
pub unsafe extern "system" fn _BootstrapEntryW(
    _hwnd: *mut c_void,
    _hinst: *mut c_void,
    command_line: *mut u16,
    _show: i32,
) -> i32 {
    let module = THIS_MODULE.load(Ordering::Acquire) as HModule;
    init_paths(module);

    let cmd = wide_ptr_to_string(command_line);
    if cmd.is_empty() {
        return 1;
    }
    let mut cmd_wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();

    let mut si: StartupInfoW = std::mem::zeroed();
    si.cb = std::mem::size_of::<StartupInfoW>() as u32;
    let mut pi: ProcessInformation = std::mem::zeroed();

    if CreateProcessW(
        ptr::null(),
        cmd_wide.as_mut_ptr(),
        ptr::null_mut(),
        ptr::null_mut(),
        0,
        CREATE_SUSPENDED | DEBUG_ONLY_THIS_PROCESS,
        ptr::null_mut(),
        ptr::null(),
        &mut si,
        &mut pi,
    ) == 0
    {
        // Not the command line: it holds the key to the client.
        log_line(&format!("[bootstrap] CreateProcessW failed: err=0x{:08x}", GetLastError()));
        return 1;
    }

    // Detach the IFEO debug object immediately before resuming so Riot's client runs normally.
    if let (Some(q), Some(rem), Some(close)) = (
        proc_address(b"ntdll.dll\0", b"NtQueryInformationProcess\0"),
        proc_address(b"ntdll.dll\0", b"NtRemoveProcessDebug\0"),
        proc_address(b"ntdll.dll\0", b"NtClose\0"),
    ) {
        let query: NtQueryInformationProcessFn = std::mem::transmute(q);
        let remove_debug: NtRemoveProcessDebugFn = std::mem::transmute(rem);
        let nt_close: NtCloseFn = std::mem::transmute(close);
        let mut debug_obj: Handle = ptr::null_mut();
        // ProcessDebugObjectHandle == 30
        if query(
            pi.process,
            30,
            &mut debug_obj as *mut Handle as *mut c_void,
            std::mem::size_of::<Handle>() as u32,
            ptr::null_mut(),
        ) >= 0
            && !debug_obj.is_null()
        {
            remove_debug(pi.process, debug_obj);
            nt_close(debug_obj);
        }
    }

    // Defense-in-depth (e.g. after a hard power cut): if Magnolia is not running, launch
    // LeagueClientUx.exe 100% vanilla without injecting magnolia_client.dll at all.
    let magnolia_alive = pipe_is_alive();
    let injected = magnolia_alive && inject_this_dll(pi.process);
    log_line(&format!(
        "[bootstrap] launched pid={} magnolia_alive={magnolia_alive} injected={injected}",
        pi.process_id
    ));
    ResumeThread(pi.thread);
    WaitForSingleObject(pi.process, INFINITE);

    let mut exit_code = 0u32;
    GetExitCodeProcess(pi.process, &mut exit_code);
    CloseHandle(pi.thread);
    CloseHandle(pi.process);
    exit_code as i32
}

#[no_mangle]
pub extern "C" fn _GetCefVersion() -> i32 {
    CEF_VERSION_MAJOR
}
