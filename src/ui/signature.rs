//! Who signed a program.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

/// `WINTRUST_FILE_INFO`
#[repr(C)]
struct TrustFile {
    size: u32,
    path: *const u16,
    handle: isize,
    known_subject: *const c_void,
}

/// `WINTRUST_DATA`
#[repr(C)]
struct TrustData {
    size: u32,
    policy: *mut c_void,
    sip: *mut c_void,
    ui: u32,
    revocation: u32,
    choice: u32,
    file: *mut TrustFile,
    action: u32,
    state: isize,
    url: *mut u16,
    flags: u32,
    context: u32,
    settings: *mut c_void,
}

/// The start of `CRYPT_PROVIDER_CERT`.
#[repr(C)]
struct ProviderCert {
    size: u32,
    cert: *const c_void,
}

#[link(name = "wintrust")]
extern "system" {
    fn WinVerifyTrust(window: isize, action: *const [u8; 16], data: *mut TrustData) -> i32;
    fn WTHelperProvDataFromStateData(state: isize) -> *mut c_void;
    fn WTHelperGetProvSignerFromChain(data: *mut c_void, signer: u32, counter: i32, counter_signer: u32)
        -> *mut c_void;
    fn WTHelperGetProvCertFromChain(signer: *mut c_void, cert: u32) -> *const ProviderCert;
}
#[link(name = "crypt32")]
extern "system" {
    fn CertGetNameStringW(
        cert: *const c_void,
        kind: u32,
        flags: u32,
        kind_data: *const c_void,
        name: *mut u16,
        len: u32,
    ) -> u32;
}

/// The name of who signed `file`. `None`: it has no signature, was changed since, or Windows does not trust
/// the certificate. `ask_issuer`: also not when the issuer withdrew it, or can't be reached to say so.
pub(super) fn signer(file: &Path, ask_issuer: bool) -> Option<String> {
    /// `WINTRUST_ACTION_GENERIC_VERIFY_V2`, {00AAC56B-CD44-11D0-8CC2-00C04FC295EE}
    const VERIFY: [u8; 16] =
        [0x6B, 0xC5, 0xAA, 0x00, 0x44, 0xCD, 0xD0, 0x11, 0x8C, 0xC2, 0x00, 0xC0, 0x4F, 0xC2, 0x95, 0xEE];
    const NO_WINDOW: isize = -1;
    const WTD_UI_NONE: u32 = 2;
    const WTD_CHOICE_FILE: u32 = 1;
    const WTD_STATEACTION_VERIFY: u32 = 1;
    const WTD_STATEACTION_CLOSE: u32 = 2;
    const WTD_REVOKE_WHOLECHAIN: u32 = 1;
    const WTD_REVOCATION_CHECK_NONE: u32 = 0x10;
    const WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT: u32 = 0x80;

    let path: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    let mut trust_file = TrustFile {
        size: std::mem::size_of::<TrustFile>() as u32,
        path: path.as_ptr(),
        handle: 0,
        known_subject: null(),
    };
    let mut data = TrustData {
        size: std::mem::size_of::<TrustData>() as u32,
        policy: null_mut(),
        sip: null_mut(),
        ui: WTD_UI_NONE,
        revocation: if ask_issuer { WTD_REVOKE_WHOLECHAIN } else { 0 },
        choice: WTD_CHOICE_FILE,
        file: &mut trust_file,
        action: WTD_STATEACTION_VERIFY,
        state: 0,
        url: null_mut(),
        flags: if ask_issuer { WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT } else { WTD_REVOCATION_CHECK_NONE },
        context: 0,
        settings: null_mut(),
    };
    // SAFETY: the structures are laid out as Windows expects, with their sizes set, and outlive the calls,
    // like the path. What is read of the state is only read before it is closed.
    unsafe {
        let trusted = WinVerifyTrust(NO_WINDOW, &VERIFY, &mut data) == 0;
        let name = if trusted { name_of_signer(data.state) } else { None };
        data.action = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(NO_WINDOW, &VERIFY, &mut data);
        name
    }
}

/// # Safety
/// `state` is that of a verification that is not closed yet.
unsafe fn name_of_signer(state: isize) -> Option<String> {
    const CERT_NAME_SIMPLE_DISPLAY_TYPE: u32 = 4;
    // SAFETY: each call gets what the one before returned, unless that is null.
    unsafe {
        let data = WTHelperProvDataFromStateData(state);
        if data.is_null() {
            return None;
        }
        let signer = WTHelperGetProvSignerFromChain(data, 0, 0, 0);
        if signer.is_null() {
            return None;
        }
        let cert = WTHelperGetProvCertFromChain(signer, 0);
        if cert.is_null() || (*cert).cert.is_null() {
            return None;
        }
        let mut name = [0u16; 512];
        let len = CertGetNameStringW(
            (*cert).cert,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            null(),
            name.as_mut_ptr(),
            name.len() as u32,
        );
        // With the zero at its end.
        let name = String::from_utf16_lossy(&name[..(len as usize).saturating_sub(1)]);
        (!name.is_empty()).then_some(name)
    }
}
