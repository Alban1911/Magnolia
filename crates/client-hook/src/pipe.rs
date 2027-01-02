//! Magnolia state directory resolution, deterministic Named Pipe path (matching
//! `magnolia::ui::carousel::pipe_name`), liveness probe, and message-mode RPC client.

use crate::win32::{
    to_wide_z, CloseHandle, CreateFileW, GetLastError, GetModuleFileNameW, HModule, ReadFile, SetNamedPipeHandleState,
    WaitNamedPipeW, WriteFile, ERROR_MORE_DATA, ERROR_PIPE_BUSY, ERROR_SEM_TIMEOUT, GENERIC_READ, GENERIC_WRITE,
    INVALID_HANDLE_VALUE, OPEN_EXISTING, PIPE_READMODE_MESSAGE, SECURITY_IDENTIFICATION,
};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::OnceLock;

const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_LOG_BYTES: u64 = 512 * 1024;

pub struct RuntimePaths {
    pub champ_select_dir: PathBuf,
    pub pipe_name_wide: Vec<u16>,
}

static PATHS: OnceLock<RuntimePaths> = OnceLock::new();

pub fn init_paths(dll_module: HModule) {
    let _ = PATHS.get_or_init(|| {
        let state_dir = resolve_state_dir(dll_module);
        let pipe = pipe_name(&state_dir);
        let champ_select_dir = state_dir.join("champ_select");
        // Keep the diagnostic log bounded across long-lived installs.
        let log_path = champ_select_dir.join("client.log");
        if let Ok(meta) = fs::metadata(&log_path) {
            if meta.len() > MAX_LOG_BYTES {
                let _ = fs::write(&log_path, b"");
            }
        }
        RuntimePaths { champ_select_dir, pipe_name_wide: to_wide_z(&pipe) }
    });
}

pub fn paths() -> Option<&'static RuntimePaths> {
    PATHS.get()
}

/// Mirror `magnolia::state_dir()`: `<dll_dir>\.state` if portable, else `%LOCALAPPDATA%\Magnolia`.
pub fn resolve_state_dir(dll_module: HModule) -> PathBuf {
    if !dll_module.is_null() {
        let mut buf = vec![0u16; 4096];
        let n = unsafe { GetModuleFileNameW(dll_module, buf.as_mut_ptr(), buf.len() as u32) };
        if n > 0 && (n as usize) < buf.len() {
            let dll_path = PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]));
            if let Some(dir) = dll_path.parent() {
                let portable = dir.join(".state");
                if portable.is_dir() {
                    return portable;
                }
            }
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("Magnolia");
    }
    PathBuf::from(".")
}

/// Deterministic Windows Named Pipe path matching `magnolia::ui::carousel::pipe_name`.
pub fn pipe_name(state_dir: &Path) -> String {
    let norm =
        state_dir.to_string_lossy().trim_start_matches(r"\\?\").trim_end_matches(['\\', '/']).to_ascii_lowercase();
    let hash = xxhash_rust::xxh64::xxh64(norm.as_bytes(), 0);
    format!(r"\\.\pipe\MagnoliaCarousel_{hash:016x}")
}

/// Instant kernel check: `true` iff Magnolia currently owns the Named Pipe for this `state_dir`.
pub fn pipe_is_alive() -> bool {
    let Some(p) = paths() else { return false };
    unsafe {
        if WaitNamedPipeW(p.pipe_name_wide.as_ptr(), 25) != 0 {
            return true;
        }
        GetLastError() == ERROR_SEM_TIMEOUT
    }
}

/// Send one JSON message over the Named Pipe and read Magnolia's JSON reply.
pub fn pipe_rpc(payload: &[u8]) -> Option<Vec<u8>> {
    let p = paths()?;
    unsafe {
        let mut handle = INVALID_HANDLE_VALUE;
        for attempt in 0..3 {
            handle = CreateFileW(
                p.pipe_name_wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null_mut(),
                OPEN_EXISTING,
                SECURITY_IDENTIFICATION,
                ptr::null_mut(),
            );
            if handle != INVALID_HANDLE_VALUE {
                break;
            }
            if GetLastError() == ERROR_PIPE_BUSY && attempt < 2 {
                if WaitNamedPipeW(p.pipe_name_wide.as_ptr(), 1000) == 0 {
                    return None;
                }
                continue;
            }
            return None;
        }
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }

        let mode = PIPE_READMODE_MESSAGE;
        let _ = SetNamedPipeHandleState(handle, &mode, ptr::null(), ptr::null());

        let mut written = 0u32;
        let ok = WriteFile(
            handle,
            payload.as_ptr(),
            payload.len().min(u32::MAX as usize) as u32,
            &mut written,
            ptr::null_mut(),
        );
        if ok == 0 {
            CloseHandle(handle);
            return None;
        }

        let mut reply = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let mut n = 0u32;
            let r = ReadFile(handle, chunk.as_mut_ptr(), chunk.len() as u32, &mut n, ptr::null_mut());
            if n > 0 {
                let take = (n as usize).min(MAX_RESPONSE_BYTES.saturating_sub(reply.len()));
                reply.extend_from_slice(&chunk[..take]);
            }
            if r != 0 {
                break;
            }
            if GetLastError() == ERROR_MORE_DATA && reply.len() < MAX_RESPONSE_BYTES {
                continue;
            }
            CloseHandle(handle);
            return None;
        }

        CloseHandle(handle);
        Some(reply)
    }
}

pub fn log_line(msg: &str) {
    let Some(p) = paths() else { return };
    let _ = fs::create_dir_all(&p.champ_select_dir);
    let path = p.champ_select_dir.join("client.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{msg}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same as in the test of Magnolia (`src/ui/carousel/mod.rs`).
    #[test]
    fn pipe_name_matches_magnolia() {
        let name = pipe_name(Path::new(r"\\?\C:\Users\Test\AppData\Local\Magnolia\"));
        assert_eq!(name, pipe_name(Path::new(r"c:\users\test\appdata\local\magnolia")));
        assert_eq!(name, r"\\.\pipe\MagnoliaCarousel_5d9819cc085712ee");
    }
}
