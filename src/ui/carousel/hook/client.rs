//! The window of the League client that is open: whether the DLL is in it, and starting it again so that it is, or no
//! longer is. What the DLL changed in the client can't be taken back piece by piece while that runs.

use super::DLL_NAME;
use crate::apply::state::{find_processes, loaded_at};
use crate::log;
use anyhow::{Context, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring, verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use std::fs::{self, File};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const WINDOW: &str = "LeagueClientUx.exe";

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, id: u32) -> isize;
    fn TerminateProcess(process: isize, code: u32) -> i32;
    fn K32GetMappedFileNameW(process: isize, address: usize, name: *mut u16, size: u32) -> u32;
    fn GetFinalPathNameByHandleW(file: isize, name: *mut u16, size: u32, flags: u32) -> u32;
}

/// What the window of the client is to be like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Goal<'a> {
    /// With this DLL in it. One of an earlier version does not count.
    With(&'a Path),
    /// Without any.
    Without,
}

/// What to do about the window of the client.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Window {
    /// Not open, or as it is to be.
    Fine,
    /// It is not, and the player is in the middle of something.
    Busy,
    /// It is not, and the client does not say what the player is at.
    Silent,
    /// It is not, and can start again.
    Idle(Vec<u32>),
}

/// Look at the window of the client that belongs to the `Game` folder `game_dir`.
pub(super) fn window(game_dir: &Path, goal: Goal) -> Window {
    let windows: Vec<u32> = find_processes(WINDOW).into_iter().filter(|&id| !is_reached(id, goal)).collect();
    if windows.is_empty() {
        return Window::Fine;
    }
    match phase(game_dir) {
        Ok(p) if is_idle(&p) => Window::Idle(windows),
        Ok(_) => Window::Busy,
        Err(_) => Window::Silent,
    }
}

/// Whether any window has the DLL in it.
pub(super) fn has_dll() -> bool {
    find_processes(WINDOW).into_iter().any(|id| !is_reached(id, Goal::Without))
}

fn is_reached(process: u32, goal: Goal) -> bool {
    match (loaded_at(process, DLL_NAME), goal) {
        (None, Goal::With(_)) => false,
        (None, Goal::Without) => true,
        (Some(_), Goal::Without) => false,
        // What can't be told is left alone.
        (Some(at), Goal::With(dll)) => {
            mapped_file(process, at).zip(device_path(dll)).is_none_or(|(there, ours)| there.eq_ignore_ascii_case(&ours))
        }
    }
}

/// The file the process has at the address `at`, as it is called now: an update renames the one in use.
fn mapped_file(process: u32, at: usize) -> Option<String> {
    const PROCESS_QUERY_INFORMATION: u32 = 0x400;
    const PROCESS_VM_READ: u32 = 0x10;
    let process = open(process, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ)?;
    // SAFETY: the handle is open, and at most `size` characters are written.
    text(|name, size| unsafe { K32GetMappedFileNameW(process.as_raw_handle() as isize, at, name, size) })
}

/// `path` in the same form, `\\Device\HarddiskVolume3\…`.
fn device_path(path: &Path) -> Option<String> {
    const VOLUME_NAME_NT: u32 = 2;
    let file = File::open(path).ok()?;
    // SAFETY: as above.
    text(|name, size| unsafe { GetFinalPathNameByHandleW(file.as_raw_handle() as isize, name, size, VOLUME_NAME_NT) })
}

/// What `write` writes, which returns its length. 0, or more than there is room for: nothing.
fn text(write: impl FnOnce(*mut u16, u32) -> u32) -> Option<String> {
    let mut name = [0u16; 2048];
    let n = write(name.as_mut_ptr(), name.len() as u32) as usize;
    (n > 0 && n < name.len()).then(|| String::from_utf16_lossy(&name[..n]))
}

fn open(process: u32, access: u32) -> Option<OwnedHandle> {
    // SAFETY: the handle is ours when there is one.
    unsafe {
        let handle = OpenProcess(access, 0, process);
        (handle != 0).then(|| OwnedHandle::from_raw_handle(handle as _))
    }
}

/// Close the `windows`: the League client opens them again at once, and the player stays where they were.
pub(super) fn start_again(windows: &[u32], why: &str) {
    const PROCESS_TERMINATE: u32 = 1;
    for &id in windows {
        // SAFETY: the handle is open.
        let done = open(id, PROCESS_TERMINATE)
            .is_some_and(|process| unsafe { TerminateProcess(process.as_raw_handle() as isize, 0) } != 0);
        log::info(format!("window of the League client started again {why}: {done}"));
    }
}

/// Neither in a queue nor in a champion select or a match. What is not known counts as busy.
fn is_idle(phase: &str) -> bool {
    matches!(phase, "None" | "Lobby" | "EndOfGame")
}

/// What the League client is at (`/lol-gameflow/v1/gameflow-phase`).
fn phase(game_dir: &Path) -> Result<String> {
    let lockfile = game_dir.parent().context("no League folder")?.join("lockfile");
    let lockfile = fs::read_to_string(lockfile)?;
    let (port, password) = address(&lockfile).context("the lockfile of the client is different")?;
    let config = ClientConfig::builder_with_provider(Arc::new(cryptography()))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(LocalClient(cryptography())))
        .with_no_client_auth();
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(3)).tls_config(Arc::new(config)).build();
    let url = format!("https://riot:{password}@127.0.0.1:{port}/lol-gameflow/v1/gameflow-phase");
    // Its error would have the password in it.
    let answer = agent.get(&url).call().map_err(|e| anyhow::anyhow!("the client does not answer: {:?}", e.kind()))?;
    Ok(answer.into_string()?.trim_matches(['"', '\r', '\n', ' ']).to_string())
}

/// Port and password of `LeagueClient:<process>:<port>:<password>:https`.
fn address(lockfile: &str) -> Option<(u16, &str)> {
    let mut parts = lockfile.trim().split(':').skip(2);
    Some((parts.next()?.parse().ok()?, parts.next().filter(|p| !p.is_empty())?))
}

/// The one that is in Magnolia for its downloads already. Deprecated for what it lacks against future computers, which
/// have no part in a question within this PC.
#[allow(deprecated)]
fn cryptography() -> CryptoProvider {
    ring::default_provider()
}

/// Riot signs the certificate of the client itself. It is asked on this PC only.
#[derive(Debug)]
struct LocalClient(CryptoProvider);

impl ServerCertVerifier for LocalClient {
    fn verify_server_cert(
        &self,
        _: &CertificateDer,
        _: &[CertificateDer],
        _: &ServerName,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, signed, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, signed, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_address_of_the_client() {
        assert_eq!(address("LeagueClient:18656:50123:s3-cret_:https\n"), Some((50123, "s3-cret_")));
        for bad in ["", "LeagueClient:1:2", "LeagueClient:1:x:p:https", "LeagueClient:1:2::https"] {
            assert_eq!(address(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_player_in_the_middle_of_something_is_left_alone() {
        assert!(["None", "Lobby", "EndOfGame"].into_iter().all(is_idle));
        for phase in ["Matchmaking", "ReadyCheck", "ChampSelect", "GameStart", "InProgress", "Reconnect", ""] {
            assert!(!is_idle(phase), "{phase}");
        }
    }

    /// Asks the client that is open what it is at. Changes nothing.
    #[test]
    #[ignore = "needs an open League client"]
    fn asks_the_open_client() {
        let game = std::env::var("MAGNOLIA_GAME_DIR").unwrap_or(r"C:\Riot Games\League of Legends\Game".into());
        let window_id = find_processes(WINDOW)[0];
        println!("{:?}, {:?}", phase(Path::new(&game)).unwrap(), window(Path::new(&game), Goal::Without));
        assert!(loaded_at(window_id, "libcef.dll").is_some() && loaded_at(window_id, "no_such.dll").is_none());
    }

    /// An update renames the DLL that is in the client, and puts the new one in its place.
    #[test]
    fn a_replaced_dll_is_not_taken_for_the_new_one() {
        #[link(name = "kernel32")]
        extern "system" {
            fn LoadLibraryW(path: *const u16) -> isize;
            fn FreeLibrary(module: isize) -> i32;
        }
        let dir = std::env::temp_dir().join(format!("magnolia_loaded_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let dll = dir.join(DLL_NAME);
        let any = Path::new(&std::env::var("SystemRoot").unwrap()).join(r"System32\version.dll");
        fs::copy(&any, &dll).unwrap();
        let me = std::process::id();
        assert!(!is_reached(me, Goal::With(&dll)) && is_reached(me, Goal::Without));

        let wide: Vec<u16> = dll.to_string_lossy().encode_utf16().chain([0]).collect();
        // SAFETY: the path ends with a zero, and nothing of the library is used.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        assert_ne!(module, 0);
        assert!(is_reached(me, Goal::With(&dll)) && !is_reached(me, Goal::Without));
        assert!(fs::remove_file(&dll).is_err(), "in use");
        fs::rename(&dll, dir.join("magnolia_client.dll.1.old")).unwrap();
        fs::copy(&any, &dll).unwrap();
        assert!(!is_reached(me, Goal::With(&dll)));
        unsafe { FreeLibrary(module) };
        assert!(is_reached(me, Goal::Without));
        fs::remove_dir_all(&dir).unwrap();
    }
}
