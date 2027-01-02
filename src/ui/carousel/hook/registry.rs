//! The registry entry that makes Windows start `magnolia_client.dll` in place of `LeagueClientUx.exe`: `Debugger`
//! under *Image File Execution Options*. Another tool may have its own there, which is never touched.

use super::DLL_NAME;
use anyhow::{bail, Result};
use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};

/// The function of the DLL that `rundll32` calls: it looks for `_BootstrapEntryW` first, which gets UTF-16.
const ENTRY_POINT: &str = "_BootstrapEntry";

const KEY_READ: u32 = 0x0002_0019;
const KEY_SET_VALUE: u32 = 0x0002;
const KEY_WOW64_64KEY: u32 = 0x0100;
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const FILE_NOT_FOUND: i32 = 2;

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(root: isize, path: *const u16, options: u32, access: u32, key: *mut isize) -> i32;
    fn RegCreateKeyExW(
        root: isize,
        path: *const u16,
        reserved: u32,
        class: *const u16,
        options: u32,
        access: u32,
        security: *const c_void,
        key: *mut isize,
        created: *mut u32,
    ) -> i32;
    fn RegQueryValueExW(
        key: isize,
        name: *const u16,
        reserved: *mut u32,
        kind: *mut u32,
        data: *mut u8,
        size: *mut u32,
    ) -> i32;
    fn RegQueryInfoKeyW(
        key: isize,
        class: *mut u16,
        class_len: *mut u32,
        reserved: *mut u32,
        keys: *mut u32,
        longest_key: *mut u32,
        longest_class: *mut u32,
        values: *mut u32,
        longest_name: *mut u32,
        longest_value: *mut u32,
        security: *mut u32,
        written: *mut c_void,
    ) -> i32;
    fn RegSetValueExW(key: isize, name: *const u16, reserved: u32, kind: u32, data: *const u8, size: u32) -> i32;
    fn RegDeleteValueW(key: isize, name: *const u16) -> i32;
    fn RegDeleteKeyExW(root: isize, path: *const u16, access: u32, reserved: u32) -> i32;
    fn RegCloseKey(key: isize) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// An open key.
struct Key(isize);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by `Entry::open` or `Entry::set`, closed once.
        unsafe { RegCloseKey(self.0) };
    }
}

/// What is registered for the League client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui) enum Registered {
    /// This copy of Magnolia.
    Ours,
    /// Another copy of Magnolia, or one that was moved since.
    Stale,
    Nothing,
    /// Another tool, with its command.
    Foreign(String),
}

/// Where the entry is.
pub(super) struct Entry {
    root: isize,
    path: &'static str,
}

/// The one Windows reads. Writing to it takes an administrator.
pub(super) const LEAGUE_CLIENT: Entry = Entry {
    root: 0x8000_0002u32 as i32 as isize, // HKEY_LOCAL_MACHINE
    path: r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\LeagueClientUx.exe",
};

impl Entry {
    fn open(&self, access: u32) -> Result<Key, i32> {
        let mut key = 0;
        // SAFETY: the path ends with a zero and outlives the call.
        match unsafe { RegOpenKeyExW(self.root, wide(self.path).as_ptr(), 0, access | KEY_WOW64_64KEY, &mut key) } {
            0 => Ok(Key(key)),
            e => Err(e),
        }
    }

    /// The command that is there. One that is not text is somebody's, too.
    fn command(&self) -> Option<String> {
        let key = self.open(KEY_READ).ok()?;
        let name = wide("Debugger");
        let (mut kind, mut data) = (0, vec![0u16; 2048]);
        let mut size = (data.len() * 2) as u32;
        // SAFETY: at most `size` bytes are written into `data`.
        let e = unsafe {
            RegQueryValueExW(key.0, name.as_ptr(), null_mut(), &mut kind, data.as_mut_ptr().cast(), &mut size)
        };
        if e == FILE_NOT_FOUND {
            return None;
        }
        if e != 0 || !matches!(kind, REG_SZ | REG_EXPAND_SZ) {
            return Some("an entry that can't be read".into());
        }
        let text = String::from_utf16_lossy(&data[..size as usize / 2]);
        let text = text.trim_end_matches('\0').trim();
        (!text.is_empty()).then(|| text.to_string())
    }

    /// What is registered, seen from the copy of Magnolia with this `dll`.
    pub(super) fn registered(&self, dll: &Path) -> Registered {
        match self.command() {
            None => Registered::Nothing,
            Some(c) if c.eq_ignore_ascii_case(command_for(dll).trim()) => Registered::Ours,
            Some(c) if is_magnolia(&c) => Registered::Stale,
            Some(c) => Registered::Foreign(c),
        }
    }

    /// Register `dll`, unless another tool is.
    pub(super) fn set(&self, dll: &Path) -> Result<()> {
        if let Registered::Foreign(other) = self.registered(dll) {
            bail!("another tool is registered for the League client ({other})");
        }
        let (mut key, command) = (0, wide(&command_for(dll)));
        // SAFETY: the texts end with a zero and outlive the calls, and the size is that of `command`.
        let e = unsafe {
            let path = wide(self.path);
            let access = KEY_SET_VALUE | KEY_WOW64_64KEY;
            match RegCreateKeyExW(self.root, path.as_ptr(), 0, null(), 0, access, null(), &mut key, null_mut()) {
                0 => {
                    let key = Key(key);
                    let size = (command.len() * 2) as u32;
                    RegSetValueExW(key.0, wide("Debugger").as_ptr(), 0, REG_SZ, command.as_ptr().cast(), size)
                }
                e => e,
            }
        };
        if e != 0 {
            bail!("the registry could not be changed (error {e})");
        }
        Ok(())
    }

    /// Take the entry out if it is one of Magnolia, and the key it leaves behind when nothing else is in there.
    pub(super) fn remove(&self) -> Result<()> {
        if !self.command().is_some_and(|c| is_magnolia(&c)) {
            return Ok(());
        }
        let (mut keys, mut values) = (1, 1);
        // SAFETY: the texts end with a zero and outlive the calls; what is not asked for is null.
        let e = match self.open(KEY_READ | KEY_SET_VALUE) {
            Ok(key) => unsafe {
                let e = RegDeleteValueW(key.0, wide("Debugger").as_ptr());
                let (n, no) = (null_mut(), null_mut::<u32>());
                RegQueryInfoKeyW(key.0, n, no, no, &mut keys, no, no, &mut values, no, no, no, null_mut());
                e
            },
            Err(e) => e,
        };
        if e != 0 && e != FILE_NOT_FOUND {
            bail!("the registry could not be changed (error {e})");
        }
        if (keys, values) == (0, 0) {
            // SAFETY: as above.
            unsafe { RegDeleteKeyExW(self.root, wide(self.path).as_ptr(), KEY_WOW64_64KEY, 0) };
        }
        Ok(())
    }
}

/// Windows puts the command line of the client behind it.
fn command_for(dll: &Path) -> String {
    format!(r#"rundll32.exe "{}",{ENTRY_POINT} "#, dll.to_string_lossy().trim_start_matches(r"\\?\"))
}

/// Other tools have a DLL with the same function: the name of the file tells.
fn is_magnolia(command: &str) -> bool {
    let command = command.to_ascii_lowercase();
    command.contains(DLL_NAME) && command.contains(&ENTRY_POINT.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;

    /// A key of its own under the user's settings, gone at the end.
    struct Test(Entry);
    impl Test {
        fn new(path: &'static str) -> Self {
            let t = Test(Entry { root: HKEY_CURRENT_USER, path });
            t.delete();
            t
        }
        fn put(&self, name: &str, kind: u32, text: &str) {
            let (mut key, text) = (0, wide(text));
            unsafe {
                let path = wide(self.0.path);
                RegCreateKeyExW(self.0.root, path.as_ptr(), 0, null(), 0, KEY_SET_VALUE, null(), &mut key, null_mut());
                let key = Key(key);
                let size = (text.len() * 2) as u32;
                assert_eq!(RegSetValueExW(key.0, wide(name).as_ptr(), 0, kind, text.as_ptr().cast(), size), 0);
            }
        }
        fn delete(&self) {
            unsafe { RegDeleteKeyExW(self.0.root, wide(self.0.path).as_ptr(), 0, 0) };
        }
        fn is_there(&self) -> bool {
            self.0.open(KEY_READ).is_ok()
        }
    }
    impl Drop for Test {
        fn drop(&mut self) {
            self.delete();
        }
    }

    #[test]
    fn our_entry_comes_and_goes_without_a_trace() {
        let t = Test::new(r"Software\MagnoliaTestOurs");
        let dll = Path::new(r"\\?\C:\Apps\Magnolia\magnolia_client.dll");
        assert_eq!(t.0.registered(dll), Registered::Nothing);
        t.0.remove().unwrap();
        t.0.set(dll).unwrap();
        assert_eq!(t.0.registered(dll), Registered::Ours);
        assert_eq!(t.0.command().unwrap(), r#"rundll32.exe "C:\Apps\Magnolia\magnolia_client.dll",_BootstrapEntry"#);
        let moved = Path::new(r"D:\magnolia_client.dll");
        assert_eq!(t.0.registered(moved), Registered::Stale);
        t.0.set(moved).unwrap();
        assert_eq!(t.0.registered(moved), Registered::Ours);
        t.0.remove().unwrap();
        assert!(!t.is_there());
    }

    #[test]
    fn what_others_have_there_stays() {
        let t = Test::new(r"Software\MagnoliaTestOthers");
        let dll = Path::new(r"C:\magnolia_client.dll");
        const REG_BINARY: u32 = 3;
        let pengu = r#"rundll32 "C:\Pengu\core.dll", _BootstrapEntry"#;
        for (kind, text) in [(REG_SZ, pengu), (REG_EXPAND_SZ, r"%X%\tool.exe"), (REG_BINARY, "?")] {
            t.put("Debugger", kind, text);
            assert!(matches!(t.0.registered(dll), Registered::Foreign(_)), "{text}");
            assert!(t.0.set(dll).is_err());
            t.0.remove().unwrap();
            assert!(matches!(t.0.registered(dll), Registered::Foreign(_)), "{text}");
        }
        t.delete();
        // Another setting next to ours.
        t.put("UseLargePages", REG_SZ, "1");
        t.0.set(dll).unwrap();
        t.0.remove().unwrap();
        assert!(t.is_there());
        assert_eq!(t.0.registered(dll), Registered::Nothing);
    }
}
