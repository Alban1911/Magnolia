//! Functions a module of this process imports from another one, replaced by ours.
//!
//! Only the address in the module's import table changes, in one write: no code is rewritten, other threads may
//! call the function meanwhile, and the original stays callable as it is.

use crate::win32::{GetModuleHandleA, VirtualProtect, PAGE_READWRITE};
use std::ffi::{c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

/// One replaced function.
pub struct ImportHook {
    original: AtomicUsize,
}

impl ImportHook {
    pub const fn new() -> Self {
        Self { original: AtomicUsize::new(0) }
    }

    /// What `function` was before. Null before [`ImportHook::install`].
    pub fn original(&self) -> *const c_void {
        self.original.load(Ordering::Acquire) as *const c_void
    }

    /// Let `importer` (`None`: the program) call `ours` when it calls `function`. `false`: it does not import it.
    ///
    /// # Safety
    /// `ours` has the signature of `function`, and is there as long as the process. `importer` is completely
    /// loaded and stays so.
    pub unsafe fn install(&self, importer: Option<&CStr>, function: &CStr, ours: *const c_void) -> bool {
        unsafe {
            let module = GetModuleHandleA(importer.map_or(ptr::null(), |name| name.as_ptr().cast()));
            let Some(slot) = (!module.is_null()).then(|| import_slot(module.cast(), function)).flatten() else {
                return false;
            };
            let mut protection = 0;
            if VirtualProtect(slot.cast(), size_of::<usize>(), PAGE_READWRITE, &mut protection) == 0 {
                return false;
            }
            // First the original, which ours needs as soon as it is called.
            self.original.store(*slot as usize, Ordering::Release);
            AtomicPtr::from_ptr(slot).store(ours.cast_mut(), Ordering::Release);
            VirtualProtect(slot.cast(), size_of::<usize>(), protection, &mut protection);
            true
        }
    }
}

/// Where the loaded module at `base` keeps the address of `function`.
///
/// # Safety
/// `base` is a module Windows loaded: its headers and tables are as the linker wrote them.
unsafe fn import_slot(base: *const u8, function: &CStr) -> Option<*mut *mut c_void> {
    /// `IMAGE_IMPORT_DESCRIPTOR`
    #[repr(C)]
    struct Descriptor {
        names: u32,
        time: u32,
        forwarder: u32,
        dll: u32,
        addresses: u32,
    }
    const HEADER: usize = 0x3C;
    /// Of a 64-bit program, from its `PE\0\0`.
    const IMPORTS: usize = 24 + 112 + 8;
    const BY_NUMBER: u64 = 1 << 63;

    unsafe {
        let u32_at = |at: usize| base.add(at).cast::<u32>().read_unaligned();
        let imports = u32_at(u32_at(HEADER) as usize + IMPORTS) as usize;
        if imports == 0 {
            return None;
        }
        let mut descriptor = base.add(imports).cast::<Descriptor>();
        while (*descriptor).dll != 0 {
            let Descriptor { names, addresses, .. } = descriptor.read();
            // Without a table of names, the one of addresses had them before it was filled in.
            let mut name = base.add(names as usize).cast::<u64>();
            let mut slot = base.add(addresses as usize).cast::<*mut c_void>().cast_mut();
            while names != 0 && *name != 0 {
                // Two bytes of a hint before the name.
                if *name & BY_NUMBER == 0 && CStr::from_ptr(base.add(*name as usize + 2).cast()) == function {
                    return Some(slot);
                }
                name = name.add(1);
                slot = slot.add(1);
            }
            descriptor = descriptor.add(1);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::{GetCurrentProcess, GetExitCodeProcess, Handle};

    static HOOK: ImportHook = ImportHook::new();
    static CALLS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn ours(process: Handle, code: *mut u32) -> i32 {
        CALLS.fetch_add(1, Ordering::Relaxed);
        let original: unsafe extern "system" fn(Handle, *mut u32) -> i32 =
            unsafe { std::mem::transmute(HOOK.original()) };
        unsafe { original(process, code) }
    }

    /// While the function is replaced, other threads keep calling it.
    #[test]
    fn an_import_is_replaced_while_it_is_used() {
        const STILL_ACTIVE: u32 = 259;
        let call = || {
            let mut code = 0;
            assert_ne!(unsafe { GetExitCodeProcess(GetCurrentProcess(), &mut code) }, 0);
            assert_eq!(code, STILL_ACTIVE);
        };
        std::thread::scope(|threads| {
            for _ in 0..4 {
                threads.spawn(|| (0..20_000).for_each(|_| call()));
            }
            assert!(unsafe { HOOK.install(None, c"GetExitCodeProcess", ours as *const c_void) });
        });
        let before = CALLS.load(Ordering::Relaxed);
        call();
        assert_eq!(CALLS.load(Ordering::Relaxed), before + 1);
    }

    #[test]
    fn what_is_not_imported_is_not_replaced() {
        static OTHER: ImportHook = ImportHook::new();
        assert!(!unsafe { OTHER.install(None, c"NoSuchFunction", ours as *const c_void) });
        assert!(!unsafe { OTHER.install(Some(c"no_such.dll"), c"GetExitCodeProcess", ours as *const c_void) });
        assert!(OTHER.original().is_null());
    }
}
