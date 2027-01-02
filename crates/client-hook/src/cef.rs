//! Exact CEF 108 C API struct definitions (`#[repr(C)]`) and dynamic `libcef.dll` symbol lookups.
//!
//! Layout is verified against CEF `108.4.13` CAPI headers by unit tests at the bottom of this file.

#![allow(dead_code)]

use crate::win32::proc_address;
use std::ffi::c_void;
use std::sync::OnceLock;

pub const CEF_VERSION_MAJOR: i32 = 108;
pub const ERR_NONE: i32 = 0;
pub const ERR_FAILED: i32 = -2;
pub const ERR_FILE_NOT_FOUND: i32 = -6;
pub const PDE_TYPE_BYTES: i32 = 1;

#[repr(C)]
pub struct CefStringUtf16 {
    pub str_: *mut u16,
    pub length: usize,
    pub dtor: Option<unsafe extern "C" fn(*mut u16)>,
}

/// Stack-owned UTF-16 string buffer exposing a borrowed `CefStringUtf16` (`dtor: None`).
pub struct CefStrBuf {
    buf: Vec<u16>,
}

impl CefStrBuf {
    pub fn from_str(s: &str) -> Self {
        Self { buf: s.encode_utf16().collect() }
    }

    pub fn as_cef(&self) -> CefStringUtf16 {
        CefStringUtf16 {
            str_: if self.buf.is_empty() { std::ptr::null_mut() } else { self.buf.as_ptr() as *mut u16 },
            length: self.buf.len(),
            dtor: None,
        }
    }
}

/// Borrowed UTF-16 `CefStringUtf16` decoded to a Rust `String`.
pub unsafe fn cef_str_to_string(s: *const CefStringUtf16) -> String {
    if s.is_null() {
        return String::new();
    }
    let r = &*s;
    if r.str_.is_null() || r.length == 0 {
        return String::new();
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(r.str_, r.length))
}

/// Owned `cef_string_userfree_utf16_t` returned by CEF getters; freed automatically on `Drop`.
pub struct CefUserFreeStr {
    ptr: *mut CefStringUtf16,
}

impl CefUserFreeStr {
    pub unsafe fn from_raw(ptr: *mut CefStringUtf16) -> Self {
        Self { ptr }
    }

    pub fn to_string_lossy(&self) -> String {
        unsafe { cef_str_to_string(self.ptr) }
    }
}

impl Drop for CefUserFreeStr {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            if let Some(syms) = LibCef::get() {
                unsafe { (syms.string_userfree_utf16_free)(self.ptr) };
            }
            self.ptr = std::ptr::null_mut();
        }
    }
}

/// A reference to an object of CEF that is ours to give back: what a getter returns, and every object CEF passes
/// to a callback besides the callback's own.
pub struct CefRef<T>(*mut T);

impl<T> CefRef<T> {
    /// # Safety
    /// `object` is null or a CEF object, which all start with a [`CefBaseRefCounted`], and the reference to it is
    /// given back nowhere else.
    pub unsafe fn new(object: *mut T) -> Self {
        Self(object)
    }

    /// The object, unless there is none.
    pub fn get(&self) -> Option<&T> {
        unsafe { self.0.as_ref() }
    }

    pub fn as_ptr(&self) -> *mut T {
        self.0
    }
}

impl<T> Drop for CefRef<T> {
    fn drop(&mut self) {
        let base = self.0.cast::<CefBaseRefCounted>();
        if let Some(release) = unsafe { base.as_ref() }.and_then(|b| b.release) {
            unsafe { release(base) };
        }
    }
}

#[repr(C)]
pub struct CefBaseRefCounted {
    pub size: usize,
    pub add_ref: Option<unsafe extern "system" fn(*mut CefBaseRefCounted)>,
    pub release: Option<unsafe extern "system" fn(*mut CefBaseRefCounted) -> i32>,
    pub has_one_ref: Option<unsafe extern "system" fn(*mut CefBaseRefCounted) -> i32>,
    pub has_at_least_one_ref: Option<unsafe extern "system" fn(*mut CefBaseRefCounted) -> i32>,
}

#[repr(C)]
pub struct CefPreferenceManager {
    pub base: CefBaseRefCounted,
    pub has_preference: *const c_void,
    pub get_preference: *const c_void,
    pub get_all_preferences: *const c_void,
    pub can_set_preference: *const c_void,
    pub set_preference: *const c_void,
}

#[repr(C)]
pub struct CefRequestContext {
    pub base: CefPreferenceManager,
    pub is_same: *const c_void,
    pub is_sharing_with: *const c_void,
    pub is_global: *const c_void,
    pub get_handler: *const c_void,
    pub get_cache_path: *const c_void,
    pub get_cookie_manager: *const c_void,
    pub register_scheme_handler_factory: Option<
        unsafe extern "system" fn(
            self_: *mut CefRequestContext,
            scheme_name: *const CefStringUtf16,
            domain_name: *const CefStringUtf16,
            factory: *mut CefSchemeHandlerFactory,
        ) -> i32,
    >,
}

#[repr(C)]
pub struct CefSchemeHandlerFactory {
    pub base: CefBaseRefCounted,
    pub create: Option<
        unsafe extern "system" fn(
            self_: *mut CefSchemeHandlerFactory,
            browser: *mut c_void,
            frame: *mut CefFrame,
            scheme_name: *const CefStringUtf16,
            request: *mut CefRequest,
        ) -> *mut CefResourceHandler,
    >,
}

#[repr(C)]
pub struct CefResourceHandler {
    pub base: CefBaseRefCounted,
    pub open: Option<
        unsafe extern "system" fn(
            self_: *mut CefResourceHandler,
            request: *mut CefRequest,
            handle_request: *mut i32,
            callback: *mut c_void,
        ) -> i32,
    >,
    pub process_request: *const c_void,
    pub get_response_headers: Option<
        unsafe extern "system" fn(
            self_: *mut CefResourceHandler,
            response: *mut CefResponse,
            response_length: *mut i64,
            redirect_url: *mut CefStringUtf16,
        ),
    >,
    pub skip: Option<
        unsafe extern "system" fn(
            self_: *mut CefResourceHandler,
            bytes_to_skip: i64,
            bytes_skipped: *mut i64,
            callback: *mut c_void,
        ) -> i32,
    >,
    pub read: Option<
        unsafe extern "system" fn(
            self_: *mut CefResourceHandler,
            data_out: *mut c_void,
            bytes_to_read: i32,
            bytes_read: *mut i32,
            callback: *mut c_void,
        ) -> i32,
    >,
    pub read_response: *const c_void,
    pub cancel: Option<unsafe extern "system" fn(self_: *mut CefResourceHandler)>,
}

#[repr(C)]
pub struct CefRequest {
    pub base: CefBaseRefCounted,
    pub is_read_only: *const c_void,
    pub get_url: Option<unsafe extern "system" fn(*mut CefRequest) -> *mut CefStringUtf16>,
    pub set_url: *const c_void,
    pub get_method: Option<unsafe extern "system" fn(*mut CefRequest) -> *mut CefStringUtf16>,
    pub set_method: *const c_void,
    pub set_referrer: *const c_void,
    pub get_referrer_url: *const c_void,
    pub get_referrer_policy: *const c_void,
    pub get_post_data: Option<unsafe extern "system" fn(*mut CefRequest) -> *mut CefPostData>,
}

#[repr(C)]
pub struct CefPostData {
    pub base: CefBaseRefCounted,
    pub is_read_only: *const c_void,
    pub has_excluded_elements: *const c_void,
    pub get_element_count: Option<unsafe extern "system" fn(*mut CefPostData) -> usize>,
    pub get_elements: Option<
        unsafe extern "system" fn(
            self_: *mut CefPostData,
            elements_count: *mut usize,
            elements: *mut *mut CefPostDataElement,
        ),
    >,
}

#[repr(C)]
pub struct CefPostDataElement {
    pub base: CefBaseRefCounted,
    pub is_read_only: *const c_void,
    pub set_to_empty: *const c_void,
    pub set_to_file: *const c_void,
    pub set_to_bytes: *const c_void,
    pub get_type: Option<unsafe extern "system" fn(*mut CefPostDataElement) -> i32>,
    pub get_file: *const c_void,
    pub get_bytes_count: Option<unsafe extern "system" fn(*mut CefPostDataElement) -> usize>,
    pub get_bytes: Option<unsafe extern "system" fn(*mut CefPostDataElement, size: usize, bytes: *mut c_void) -> usize>,
}

#[repr(C)]
pub struct CefResponse {
    pub base: CefBaseRefCounted,
    pub is_read_only: *const c_void,
    pub get_error: *const c_void,
    pub set_error: Option<unsafe extern "system" fn(*mut CefResponse, error: i32)>,
    pub get_status: *const c_void,
    pub set_status: Option<unsafe extern "system" fn(*mut CefResponse, status: i32)>,
    pub get_status_text: *const c_void,
    pub set_status_text: Option<unsafe extern "system" fn(*mut CefResponse, status_text: *const CefStringUtf16)>,
    pub get_mime_type: *const c_void,
    pub set_mime_type: Option<unsafe extern "system" fn(*mut CefResponse, mime_type: *const CefStringUtf16)>,
    pub get_charset: *const c_void,
    pub set_charset: *const c_void,
    pub get_header_by_name: *const c_void,
    pub set_header_by_name: Option<
        unsafe extern "system" fn(
            self_: *mut CefResponse,
            name: *const CefStringUtf16,
            value: *const CefStringUtf16,
            overwrite: i32,
        ),
    >,
}

#[repr(C)]
pub struct CefDictionaryValue {
    pub base: CefBaseRefCounted,
    pub is_valid: *const c_void,
    pub is_owned: *const c_void,
    pub is_read_only: *const c_void,
    pub is_same: *const c_void,
    pub is_equal: *const c_void,
    pub copy: *const c_void,
    pub get_size: *const c_void,
    pub clear: *const c_void,
    pub has_key: Option<unsafe extern "system" fn(*mut CefDictionaryValue, key: *const CefStringUtf16) -> i32>,
    pub get_keys: *const c_void,
    pub remove: *const c_void,
    pub get_type: *const c_void,
    pub get_value: *const c_void,
    pub get_bool: *const c_void,
    pub get_int: *const c_void,
    pub get_double: *const c_void,
    pub get_string: *const c_void,
    pub get_binary: *const c_void,
    pub get_dictionary: *const c_void,
    pub get_list: *const c_void,
    pub set_value: *const c_void,
    pub set_null: Option<unsafe extern "system" fn(*mut CefDictionaryValue, key: *const CefStringUtf16) -> i32>,
}

#[repr(C)]
pub struct CefFrame {
    pub base: CefBaseRefCounted,
    pub is_valid: *const c_void,
    pub undo: *const c_void,
    pub redo: *const c_void,
    pub cut: *const c_void,
    pub copy: *const c_void,
    pub paste: *const c_void,
    pub del: *const c_void,
    pub select_all: *const c_void,
    pub view_source: *const c_void,
    pub get_source: *const c_void,
    pub get_text: *const c_void,
    pub load_request: *const c_void,
    pub load_url: *const c_void,
    pub execute_java_script: Option<
        unsafe extern "system" fn(
            self_: *mut CefFrame,
            code: *const CefStringUtf16,
            script_url: *const CefStringUtf16,
            start_line: i32,
        ),
    >,
    pub is_main: *const c_void,
    pub is_focused: *const c_void,
    pub get_name: *const c_void,
    pub get_identifier: *const c_void,
    pub get_parent: *const c_void,
    pub get_url: Option<unsafe extern "system" fn(*mut CefFrame) -> *mut CefStringUtf16>,
}

#[repr(C)]
pub struct CefApp {
    pub base: CefBaseRefCounted,
    pub on_before_command_line_processing: *const c_void,
    pub on_register_custom_schemes: *const c_void,
    pub get_resource_bundle_handler: *const c_void,
    pub get_browser_process_handler: *const c_void,
    pub get_render_process_handler: Option<unsafe extern "system" fn(*mut CefApp) -> *mut CefRenderProcessHandler>,
}

#[repr(C)]
pub struct CefRenderProcessHandler {
    pub base: CefBaseRefCounted,
    pub on_web_kit_initialized: *const c_void,
    pub on_browser_created: Option<
        unsafe extern "system" fn(
            self_: *mut CefRenderProcessHandler,
            browser: *mut c_void,
            extra_info: *mut CefDictionaryValue,
        ),
    >,
    pub on_browser_destroyed: *const c_void,
    pub get_load_handler: *const c_void,
    pub on_context_created: Option<
        unsafe extern "system" fn(
            self_: *mut CefRenderProcessHandler,
            browser: *mut c_void,
            frame: *mut CefFrame,
            context: *mut c_void,
        ),
    >,
}

pub type CefBrowserHostCreateBrowserFn = unsafe extern "C" fn(
    window_info: *const c_void,
    client: *mut c_void,
    url: *const CefStringUtf16,
    settings: *const c_void,
    extra_info: *mut CefDictionaryValue,
    request_context: *mut CefRequestContext,
) -> i32;

pub type CefRequestContextCreateContextFn =
    unsafe extern "C" fn(settings: *const c_void, handler: *mut c_void) -> *mut CefRequestContext;

pub type CefExecuteProcessFn =
    unsafe extern "C" fn(args: *const c_void, app: *mut CefApp, windows_sandbox_info: *mut c_void) -> i32;

pub struct LibCef {
    pub version_info: unsafe extern "C" fn(entry: i32) -> i32,
    pub dictionary_value_create: unsafe extern "C" fn() -> *mut CefDictionaryValue,
    pub string_userfree_utf16_free: unsafe extern "C" fn(*mut CefStringUtf16),
}

unsafe impl Send for LibCef {}
unsafe impl Sync for LibCef {}

static LIBCEF: OnceLock<Option<LibCef>> = OnceLock::new();

impl LibCef {
    pub fn get() -> Option<&'static Self> {
        LIBCEF
            .get_or_init(|| unsafe {
                let version_info = proc_address(b"libcef.dll\0", b"cef_version_info\0")?;
                let dict_create = proc_address(b"libcef.dll\0", b"cef_dictionary_value_create\0")?;
                let str_free = proc_address(b"libcef.dll\0", b"cef_string_userfree_utf16_free\0")?;
                Some(LibCef {
                    version_info: std::mem::transmute::<*const c_void, unsafe extern "C" fn(i32) -> i32>(version_info),
                    dictionary_value_create: std::mem::transmute::<
                        *const c_void,
                        unsafe extern "C" fn() -> *mut CefDictionaryValue,
                    >(dict_create),
                    string_userfree_utf16_free: std::mem::transmute::<
                        *const c_void,
                        unsafe extern "C" fn(*mut CefStringUtf16),
                    >(str_free),
                })
            })
            .as_ref()
    }

    pub fn major_version(&self) -> i32 {
        unsafe { (self.version_info)(0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn cef_108_x64_offsets_match_capi_headers() {
        const PTR: usize = size_of::<usize>();
        assert_eq!(size_of::<CefStringUtf16>(), 3 * PTR);
        assert_eq!(size_of::<CefBaseRefCounted>(), 5 * PTR);
        assert_eq!(size_of::<CefPreferenceManager>(), 10 * PTR);
        assert_eq!(size_of::<CefSchemeHandlerFactory>(), 6 * PTR);
        assert_eq!(size_of::<CefResourceHandler>(), 12 * PTR);

        assert_eq!(offset_of!(CefRequestContext, register_scheme_handler_factory), 16 * PTR);
        assert_eq!(offset_of!(CefSchemeHandlerFactory, create), 5 * PTR);

        assert_eq!(offset_of!(CefResourceHandler, open), 5 * PTR);
        assert_eq!(offset_of!(CefResourceHandler, get_response_headers), 7 * PTR);
        assert_eq!(offset_of!(CefResourceHandler, skip), 8 * PTR);
        assert_eq!(offset_of!(CefResourceHandler, read), 9 * PTR);
        assert_eq!(offset_of!(CefResourceHandler, cancel), 11 * PTR);

        assert_eq!(offset_of!(CefRequest, get_url), 6 * PTR);
        assert_eq!(offset_of!(CefRequest, get_method), 8 * PTR);
        assert_eq!(offset_of!(CefRequest, get_post_data), 13 * PTR);

        assert_eq!(offset_of!(CefPostData, get_element_count), 7 * PTR);
        assert_eq!(offset_of!(CefPostData, get_elements), 8 * PTR);

        assert_eq!(offset_of!(CefPostDataElement, get_type), 9 * PTR);
        assert_eq!(offset_of!(CefPostDataElement, get_bytes_count), 11 * PTR);
        assert_eq!(offset_of!(CefPostDataElement, get_bytes), 12 * PTR);

        assert_eq!(offset_of!(CefResponse, set_error), 7 * PTR);
        assert_eq!(offset_of!(CefResponse, set_status), 9 * PTR);
        assert_eq!(offset_of!(CefResponse, set_status_text), 11 * PTR);
        assert_eq!(offset_of!(CefResponse, set_mime_type), 13 * PTR);
        assert_eq!(offset_of!(CefResponse, set_header_by_name), 17 * PTR);

        assert_eq!(offset_of!(CefDictionaryValue, has_key), 13 * PTR);
        assert_eq!(offset_of!(CefDictionaryValue, set_null), 26 * PTR);

        assert_eq!(offset_of!(CefFrame, execute_java_script), 18 * PTR);
        assert_eq!(offset_of!(CefFrame, get_url), 24 * PTR);

        assert_eq!(offset_of!(CefApp, get_render_process_handler), 9 * PTR);
        assert_eq!(offset_of!(CefRenderProcessHandler, on_browser_created), 6 * PTR);
        assert_eq!(offset_of!(CefRenderProcessHandler, on_context_created), 9 * PTR);
    }
}
