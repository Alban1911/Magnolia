//! Minimal Win32 FFI for `magnolia_client.dll` (zero external crates).

use std::ffi::c_void;

pub type Handle = *mut c_void;
pub type HModule = *mut c_void;
pub type Bool = i32;

pub const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

pub const DLL_PROCESS_ATTACH: u32 = 1;

pub const PAGE_READWRITE: u32 = 0x04;
pub const MEM_COMMIT: u32 = 0x1000;
pub const MEM_RESERVE: u32 = 0x2000;
pub const MEM_RELEASE: u32 = 0x8000;

pub const CREATE_SUSPENDED: u32 = 0x0000_0004;
pub const DEBUG_ONLY_THIS_PROCESS: u32 = 0x0000_0002;
pub const INFINITE: u32 = 0xFFFF_FFFF;
pub const WAIT_OBJECT_0: u32 = 0;

pub const GENERIC_READ: u32 = 0x8000_0000;
pub const GENERIC_WRITE: u32 = 0x4000_0000;
pub const OPEN_EXISTING: u32 = 3;
/// `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION`: who answers on a pipe can't act as us.
pub const SECURITY_IDENTIFICATION: u32 = 0x0011_0000;
pub const PIPE_READMODE_MESSAGE: u32 = 0x0000_0002;

pub const ERROR_SEM_TIMEOUT: u32 = 121;
pub const ERROR_PIPE_BUSY: u32 = 231;
pub const ERROR_MORE_DATA: u32 = 234;

#[repr(C)]
pub struct StartupInfoW {
    pub cb: u32,
    pub reserved: *mut u16,
    pub desktop: *mut u16,
    pub title: *mut u16,
    pub x: u32,
    pub y: u32,
    pub x_size: u32,
    pub y_size: u32,
    pub x_count_chars: u32,
    pub y_count_chars: u32,
    pub fill_attribute: u32,
    pub flags: u32,
    pub show_window: u16,
    pub cb_reserved2: u16,
    pub lp_reserved2: *mut u8,
    pub std_input: Handle,
    pub std_output: Handle,
    pub std_error: Handle,
}

#[repr(C)]
pub struct ProcessInformation {
    pub process: Handle,
    pub thread: Handle,
    pub process_id: u32,
    pub thread_id: u32,
}

pub type CreateProcessWFn = unsafe extern "system" fn(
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
) -> Bool;

pub type NtQueryInformationProcessFn = unsafe extern "system" fn(
    process_handle: Handle,
    info_class: u32,
    info: *mut c_void,
    info_len: u32,
    return_len: *mut u32,
) -> i32;

pub type NtRemoveProcessDebugFn = unsafe extern "system" fn(process_handle: Handle, debug_object: Handle) -> i32;

pub type NtCloseFn = unsafe extern "system" fn(handle: Handle) -> i32;

#[link(name = "kernel32")]
extern "system" {
    pub fn DisableThreadLibraryCalls(hlib: HModule) -> Bool;
    pub fn GetModuleHandleA(name: *const u8) -> HModule;
    pub fn GetProcAddress(module: HModule, proc_name: *const u8) -> *const c_void;
    pub fn GetModuleFileNameW(module: HModule, buf: *mut u16, size: u32) -> u32;
    pub fn GetCommandLineW() -> *const u16;
    #[cfg(test)]
    pub fn GetCurrentProcess() -> Handle;
    pub fn GetLastError() -> u32;

    pub fn VirtualProtect(addr: *mut c_void, size: usize, new_protect: u32, old_protect: *mut u32) -> Bool;

    pub fn CreateProcessW(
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
    ) -> Bool;
    pub fn VirtualAllocEx(
        process: Handle,
        addr: *mut c_void,
        size: usize,
        alloc_type: u32,
        protect: u32,
    ) -> *mut c_void;
    pub fn VirtualFreeEx(process: Handle, addr: *mut c_void, size: usize, free_type: u32) -> Bool;
    pub fn WriteProcessMemory(
        process: Handle,
        base: *mut c_void,
        buf: *const c_void,
        size: usize,
        written: *mut usize,
    ) -> Bool;
    pub fn CreateRemoteThread(
        process: Handle,
        attrs: *mut c_void,
        stack_size: usize,
        start_addr: *const c_void,
        param: *mut c_void,
        flags: u32,
        thread_id: *mut u32,
    ) -> Handle;
    pub fn ResumeThread(thread: Handle) -> u32;
    pub fn WaitForSingleObject(handle: Handle, ms: u32) -> u32;
    pub fn GetExitCodeProcess(process: Handle, code: *mut u32) -> Bool;
    pub fn GetExitCodeThread(thread: Handle, code: *mut u32) -> Bool;
    pub fn CloseHandle(handle: Handle) -> Bool;

    pub fn WaitNamedPipeW(name: *const u16, timeout_ms: u32) -> Bool;
    pub fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        creation: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    pub fn SetNamedPipeHandleState(
        pipe: Handle,
        mode: *const u32,
        max_collection_count: *const u32,
        collect_data_timeout: *const u32,
    ) -> Bool;
    pub fn WriteFile(file: Handle, buf: *const u8, len: u32, written: *mut u32, overlapped: *mut c_void) -> Bool;
    pub fn ReadFile(file: Handle, buf: *mut u8, len: u32, read: *mut u32, overlapped: *mut c_void) -> Bool;
}

/// Convert a Rust string into a NUL-terminated UTF-16 buffer for Win32 `*W` APIs.
pub fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Read a NUL-terminated UTF-16 string pointer into a Rust `String`.
pub unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

/// Resolve an export from an already-loaded module.
pub unsafe fn proc_address(module_cstr: &[u8], proc_cstr: &[u8]) -> Option<*const c_void> {
    let m = GetModuleHandleA(module_cstr.as_ptr());
    if m.is_null() {
        return None;
    }
    let p = GetProcAddress(m, proc_cstr.as_ptr());
    if p.is_null() {
        None
    } else {
        Some(p)
    }
}
