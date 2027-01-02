//! In the browser process (`LeagueClientUx.exe`):
//! - the main window (`https://riot:…/bootstrap.html`) is marked for the renderer ([`MAIN_WINDOW`]);
//! - `https://magnolia` answers the pages of the client: `/index.json`, `/art/{bg,tile}/<file>` and
//!   `POST /event`, which goes to Magnolia through its pipe.

use crate::cef::{
    cef_str_to_string, CefBaseRefCounted, CefBrowserHostCreateBrowserFn, CefDictionaryValue, CefFrame,
    CefPostDataElement, CefRef, CefRequest, CefRequestContext, CefRequestContextCreateContextFn, CefResourceHandler,
    CefResponse, CefSchemeHandlerFactory, CefStrBuf, CefStringUtf16, CefUserFreeStr, LibCef, ERR_NONE, PDE_TYPE_BYTES,
};
use crate::imports::ImportHook;
use crate::pipe::{log_line, paths, pipe_is_alive, pipe_rpc};
use std::ffi::c_void;
use std::fs;
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};

const MAGNOLIA_PREFIX: &str = "https://magnolia";
/// Set in the extra information of the main window.
pub const MAIN_WINDOW: &str = "magnolia_main";

static CREATE_BROWSER: ImportHook = ImportHook::new();
static CREATE_CONTEXT: ImportHook = ImportHook::new();

pub unsafe fn install() {
    let window =
        CREATE_BROWSER.install(None, c"cef_browser_host_create_browser", hooked_create_browser as *const c_void);
    let context =
        CREATE_CONTEXT.install(None, c"cef_request_context_create_context", hooked_create_context as *const c_void);
    log_line(&format!("[browser] hooks installed: create_browser={window} create_context={context}"));
}

unsafe extern "C" fn hooked_create_browser(
    window_info: *const c_void,
    client: *mut c_void,
    url: *const CefStringUtf16,
    settings: *const c_void,
    mut extra_info: *mut CefDictionaryValue,
    request_context: *mut CefRequestContext,
) -> i32 {
    let url_str = cef_str_to_string(url).to_ascii_lowercase();
    if url_str.starts_with("https://riot:") && url_str.ends_with("/bootstrap.html") {
        if extra_info.is_null() {
            if let Some(cef) = LibCef::get() {
                extra_info = (cef.dictionary_value_create)();
            }
        }
        if !extra_info.is_null() {
            if let Some(set_null) = (*extra_info).set_null {
                let key = CefStrBuf::from_str(MAIN_WINDOW);
                let cef_key = key.as_cef();
                set_null(extra_info, &cef_key);
            }
        }
        log_line("[browser] main window of the client marked");
    }

    let original: CefBrowserHostCreateBrowserFn = std::mem::transmute(CREATE_BROWSER.original());
    original(window_info, client, url, settings, extra_info, request_context)
}

unsafe extern "C" fn hooked_create_context(settings: *const c_void, handler: *mut c_void) -> *mut CefRequestContext {
    let original: CefRequestContextCreateContextFn = std::mem::transmute(CREATE_CONTEXT.original());
    let ctx = original(settings, handler);
    if !ctx.is_null() {
        if let Some(register) = (*ctx).register_scheme_handler_factory {
            let scheme = CefStrBuf::from_str("https");
            let domain = CefStrBuf::from_str("magnolia");
            let cef_scheme = scheme.as_cef();
            let cef_domain = domain.as_cef();
            let factory = MagnoliaFactory::new_raw();
            let ok = register(ctx, &cef_scheme, &cef_domain, factory);
            log_line(&format!("[browser] registered https://magnolia scheme handler: ok={ok}"));
        }
    }
    ctx
}

// ── Ref-counted CEF SchemeHandlerFactory ─────────────────────────────────────

#[repr(C)]
struct MagnoliaFactory {
    cef: CefSchemeHandlerFactory,
    refs: AtomicI32,
}

impl MagnoliaFactory {
    fn new_raw() -> *mut CefSchemeHandlerFactory {
        let boxed = Box::new(Self {
            cef: CefSchemeHandlerFactory {
                base: CefBaseRefCounted {
                    size: std::mem::size_of::<CefSchemeHandlerFactory>(),
                    add_ref: Some(Self::add_ref),
                    release: Some(Self::release),
                    has_one_ref: Some(Self::has_one_ref),
                    has_at_least_one_ref: Some(Self::has_at_least_one_ref),
                },
                create: Some(Self::create),
            },
            refs: AtomicI32::new(1),
        });
        Box::into_raw(boxed) as *mut CefSchemeHandlerFactory
    }

    unsafe extern "system" fn add_ref(base: *mut CefBaseRefCounted) {
        let this = &*(base as *const Self);
        this.refs.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "system" fn release(base: *mut CefBaseRefCounted) -> i32 {
        let this = base as *mut Self;
        if (*this).refs.fetch_sub(1, Ordering::Release) == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            drop(Box::from_raw(this));
            1
        } else {
            0
        }
    }

    unsafe extern "system" fn has_one_ref(base: *mut CefBaseRefCounted) -> i32 {
        let this = &*(base as *const Self);
        i32::from(this.refs.load(Ordering::Acquire) == 1)
    }

    unsafe extern "system" fn has_at_least_one_ref(base: *mut CefBaseRefCounted) -> i32 {
        let this = &*(base as *const Self);
        i32::from(this.refs.load(Ordering::Acquire) >= 1)
    }

    unsafe extern "system" fn create(
        _self: *mut CefSchemeHandlerFactory,
        browser: *mut c_void,
        frame: *mut CefFrame,
        _scheme: *const CefStringUtf16,
        request: *mut CefRequest,
    ) -> *mut CefResourceHandler {
        let (_browser, frame, _request) = (CefRef::new(browser), CefRef::new(frame), CefRef::new(request));
        MagnoliaResourceHandler::new_raw(client_origin(&frame))
    }
}

/// The origin of `frame` when its page is one of the client, not another one shown inside it.
unsafe fn client_origin(frame: &CefRef<CefFrame>) -> Option<String> {
    let get_url = frame.get()?.get_url?;
    riot_origin(&CefUserFreeStr::from_raw(get_url(frame.as_ptr())).to_string_lossy())
}

/// The origin of a page of the client, `https://127.0.0.1:<port>`. Its address can have the user `riot` and the
/// password of this client in front of that.
fn riot_origin(url: &str) -> Option<String> {
    let site = url.strip_prefix("https://")?.split(['/', '\\', '?', '#']).next()?;
    let host = match site.rsplit_once('@') {
        Some((user, host)) => user.starts_with("riot:").then_some(host)?,
        None => site,
    };
    let port = host.strip_prefix("127.0.0.1:")?;
    (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())).then(|| format!("https://{host}"))
}

// ── Ref-counted CEF ResourceHandler ──────────────────────────────────────────

#[repr(C)]
struct MagnoliaResourceHandler {
    cef: CefResourceHandler,
    refs: AtomicI32,
    /// Of the page that asks. `None`: not one of the client, it gets nothing.
    origin: Option<String>,
    status: i32,
    mime: &'static str,
    body: Vec<u8>,
    offset: usize,
}

impl MagnoliaResourceHandler {
    fn new_raw(origin: Option<String>) -> *mut CefResourceHandler {
        let boxed = Box::new(Self {
            cef: CefResourceHandler {
                base: CefBaseRefCounted {
                    size: std::mem::size_of::<CefResourceHandler>(),
                    add_ref: Some(Self::add_ref),
                    release: Some(Self::release),
                    has_one_ref: Some(Self::has_one_ref),
                    has_at_least_one_ref: Some(Self::has_at_least_one_ref),
                },
                open: Some(Self::open),
                process_request: ptr::null(),
                get_response_headers: Some(Self::get_response_headers),
                skip: Some(Self::skip),
                read: Some(Self::read),
                read_response: ptr::null(),
                cancel: Some(Self::cancel),
            },
            refs: AtomicI32::new(1),
            origin,
            status: 404,
            mime: "",
            body: Vec::new(),
            offset: 0,
        });
        Box::into_raw(boxed) as *mut CefResourceHandler
    }

    unsafe extern "system" fn add_ref(base: *mut CefBaseRefCounted) {
        let this = &*(base as *const Self);
        this.refs.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "system" fn release(base: *mut CefBaseRefCounted) -> i32 {
        let this = base as *mut Self;
        if (*this).refs.fetch_sub(1, Ordering::Release) == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            drop(Box::from_raw(this));
            1
        } else {
            0
        }
    }

    unsafe extern "system" fn has_one_ref(base: *mut CefBaseRefCounted) -> i32 {
        let this = &*(base as *const Self);
        i32::from(this.refs.load(Ordering::Acquire) == 1)
    }

    unsafe extern "system" fn has_at_least_one_ref(base: *mut CefBaseRefCounted) -> i32 {
        let this = &*(base as *const Self);
        i32::from(this.refs.load(Ordering::Acquire) >= 1)
    }

    unsafe extern "system" fn open(
        self_: *mut CefResourceHandler,
        request: *mut CefRequest,
        handle_request: *mut i32,
        callback: *mut c_void,
    ) -> i32 {
        let this = &mut *(self_ as *mut Self);
        let (request, _callback) = (CefRef::new(request), CefRef::new(callback));
        let text = |get: Option<unsafe extern "system" fn(*mut CefRequest) -> *mut CefStringUtf16>| {
            get.map(|f| CefUserFreeStr::from_raw(f(request.as_ptr())).to_string_lossy()).unwrap_or_default()
        };
        let (url, method) = match request.get() {
            Some(r) => (text(r.get_url), text(r.get_method)),
            None => Default::default(),
        };
        let body = || read_post_bytes(&request);
        (this.status, this.mime, this.body) = match this.origin {
            Some(_) => answer(&method, extract_path(&url), body),
            None => (403, "", Vec::new()),
        };
        this.offset = 0;
        if !handle_request.is_null() {
            *handle_request = 1;
        }
        1
    }

    unsafe extern "system" fn get_response_headers(
        self_: *mut CefResourceHandler,
        response: *mut CefResponse,
        response_length: *mut i64,
        _redirect_url: *mut CefStringUtf16,
    ) {
        let this = &*(self_ as *const Self);
        let owned = CefRef::new(response);
        if owned.get().is_some() {
            if let Some(origin) = &this.origin {
                set_header(response, "Access-Control-Allow-Origin", origin);
            }
            set_header(response, "Access-Control-Allow-Methods", "GET, POST, OPTIONS");
            set_header(response, "Access-Control-Allow-Headers", "Content-Type");
            set_header(response, "Cache-Control", "no-store");
            if let Some(set_status) = (*response).set_status {
                set_status(response, this.status);
            }
            if let Some(set_error) = (*response).set_error {
                set_error(response, ERR_NONE);
            }
            if !this.mime.is_empty() {
                if let Some(set_mime) = (*response).set_mime_type {
                    let m = CefStrBuf::from_str(this.mime);
                    let cm = m.as_cef();
                    set_mime(response, &cm);
                }
            }
        }
        if !response_length.is_null() {
            *response_length = this.body.len() as i64;
        }
    }

    unsafe extern "system" fn skip(
        self_: *mut CefResourceHandler,
        bytes_to_skip: i64,
        bytes_skipped: *mut i64,
        callback: *mut c_void,
    ) -> i32 {
        let _callback = CefRef::new(callback);
        let this = &mut *(self_ as *mut Self);
        if bytes_to_skip <= 0 || this.offset >= this.body.len() {
            if !bytes_skipped.is_null() {
                *bytes_skipped = 0;
            }
            return 0;
        }
        let avail = this.body.len() - this.offset;
        let step = (bytes_to_skip as usize).min(avail);
        this.offset += step;
        if !bytes_skipped.is_null() {
            *bytes_skipped = step as i64;
        }
        1
    }

    unsafe extern "system" fn read(
        self_: *mut CefResourceHandler,
        data_out: *mut c_void,
        bytes_to_read: i32,
        bytes_read: *mut i32,
        callback: *mut c_void,
    ) -> i32 {
        let _callback = CefRef::new(callback);
        let this = &mut *(self_ as *mut Self);
        if !bytes_read.is_null() {
            *bytes_read = 0;
        }
        if bytes_to_read <= 0 || data_out.is_null() || this.offset >= this.body.len() {
            return 0;
        }
        let remaining = this.body.len() - this.offset;
        let n = (bytes_to_read as usize).min(remaining);
        ptr::copy_nonoverlapping(this.body.as_ptr().add(this.offset), data_out as *mut u8, n);
        this.offset += n;
        if !bytes_read.is_null() {
            *bytes_read = n as i32;
        }
        1
    }

    unsafe extern "system" fn cancel(_self: *mut CefResourceHandler) {}
}

unsafe fn set_header(response: *mut CefResponse, name: &str, value: &str) {
    if let Some(f) = (*response).set_header_by_name {
        let n = CefStrBuf::from_str(name);
        let v = CefStrBuf::from_str(value);
        let cn = n.as_cef();
        let cv = v.as_cef();
        f(response, &cn, &cv, 1);
    }
}

/// Status, type and body of the answer to a page of the client.
fn answer(method: &str, path: &str, body: impl FnOnce() -> Vec<u8>) -> (i32, &'static str, Vec<u8>) {
    const JSON: &str = "application/json";
    match (method, path) {
        ("OPTIONS", _) => (204, "", Vec::new()),
        ("POST", "/event") => match pipe_rpc(&body()) {
            Some(reply) => (200, JSON, reply),
            None => (503, JSON, b"null".to_vec()),
        },
        ("GET", "/index.json") => (200, JSON, read_index_json()),
        ("GET", path) => {
            let art = match (path.strip_prefix("/art/bg/"), path.strip_prefix("/art/tile/")) {
                (Some(name), _) => read_art_file(["custom_bg", "bg"], name),
                (_, Some(name)) => read_art_file(["custom_tile", "tile"], name),
                _ => None,
            };
            art.map_or((404, "", Vec::new()), |png| (200, "image/png", png))
        }
        _ => (404, "", Vec::new()),
    }
}

unsafe fn read_post_bytes(request: &CefRef<CefRequest>) -> Vec<u8> {
    let Some(get_post) = request.get().and_then(|r| r.get_post_data) else { return Vec::new() };
    let post = CefRef::new(get_post(request.as_ptr()));
    let Some((count, get_elements)) =
        post.get().and_then(|p| Some((p.get_element_count?(post.as_ptr()), p.get_elements?)))
    else {
        return Vec::new();
    };
    let mut found = count;
    let mut elements: Vec<*mut CefPostDataElement> = vec![ptr::null_mut(); count];
    get_elements(post.as_ptr(), &mut found, elements.as_mut_ptr());

    let mut out = Vec::new();
    for element in elements.into_iter().map(|e| CefRef::new(e)) {
        let bytes = element.get().and_then(|e| Some((e.get_type?, e.get_bytes_count?, e.get_bytes?)));
        let Some((kind, len, read)) = bytes else { continue };
        if kind(element.as_ptr()) == PDE_TYPE_BYTES {
            let (start, len) = (out.len(), len(element.as_ptr()));
            out.resize(start + len, 0);
            let got = read(element.as_ptr(), len, out[start..].as_mut_ptr().cast());
            out.truncate(start + got.min(len));
        }
    }
    out
}

fn extract_path(url: &str) -> &str {
    let rest =
        if url.len() >= MAGNOLIA_PREFIX.len() && url[..MAGNOLIA_PREFIX.len()].eq_ignore_ascii_case(MAGNOLIA_PREFIX) {
            &url[MAGNOLIA_PREFIX.len()..]
        } else {
            ""
        };
    match rest.find('?') {
        Some(q) => &rest[..q],
        None => rest,
    }
}

fn read_index_json() -> Vec<u8> {
    if !pipe_is_alive() {
        return b"{}".to_vec();
    }
    let Some(p) = paths() else { return b"{}".to_vec() };
    fs::read(p.champ_select_dir.join("index.json")).unwrap_or_else(|_| b"{}".to_vec())
}

/// The picture `name` in the first of the folders `subs` that has it.
fn read_art_file(subs: [&str; 2], name: &str) -> Option<Vec<u8>> {
    if !is_art_name(name) || !pipe_is_alive() {
        return None;
    }
    let art = paths()?.champ_select_dir.join("art");
    subs.iter().find_map(|sub| fs::read(art.join(sub).join(name)).ok())
}

/// Whether `name` is one Magnolia gives its pictures: the id of a mod (`sanitize_id` in `src/ui/library.rs`).
fn is_art_name(name: &str) -> bool {
    name.strip_suffix(".png").is_some_and(|id| {
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_pictures_of_mods_are_read() {
        assert!(is_art_name("star-guardian-2.png"));
        for name in [
            "",
            ".png",
            "..png",
            "../a.png",
            "a/b.png",
            "a\\b.png",
            "C:lockfile",
            "c:a.png",
            "a.png:s",
            "a%2Fb.png",
            "C%3Alockfile",
            "a.json",
            "A.png",
            "nul .png",
        ] {
            assert!(!is_art_name(name), "{name}");
        }
    }

    #[test]
    fn only_the_page_of_the_client_is_answered() {
        for url in [
            "https://riot:s3-cr_t@127.0.0.1:39168/bootstrap.html",
            "https://riot:s3-cr_t@127.0.0.1:39168/index.html?a=b@c#d",
            "https://127.0.0.1:39168/bootstrap.html",
            "https://127.0.0.1:39168",
        ] {
            assert_eq!(riot_origin(url).as_deref(), Some("https://127.0.0.1:39168"), "{url}");
        }
        for url in [
            "https://riot:127.0.0.1:1@evil.com/",
            "https://evil.com/@127.0.0.1:1",
            "https://evil.com\\@127.0.0.1:1",
            "https://evil.com?riot:x@127.0.0.1:1",
            "https://127.0.0.1:1.evil.com/",
            "https://127.0.0.1:/",
            "https://127.0.0.1/",
            "http://127.0.0.1:1/",
            "https://riot:50123/",
            "about:blank",
            "",
        ] {
            assert_eq!(riot_origin(url), None, "{url}");
        }
    }

    #[test]
    fn extract_path_strips_origin_and_query() {
        assert_eq!(extract_path("https://magnolia/art/bg/foo.png?v=123"), "/art/bg/foo.png");
        assert_eq!(extract_path("HTTPS://MAGNOLIA/index.json"), "/index.json");
    }

    /// Every object CEF passes is given back exactly once.
    #[test]
    fn a_request_leaves_no_reference_behind() {
        #[repr(C)]
        struct Object<T> {
            cef: T,
            refs: AtomicI32,
        }
        unsafe extern "system" fn release(base: *mut CefBaseRefCounted) -> i32 {
            let refs = base.cast::<u8>().add((*base).size).cast::<AtomicI32>();
            i32::from((*refs).fetch_sub(1, Ordering::SeqCst) == 1)
        }
        /// An object of CEF without any function, with one reference.
        fn object<T>() -> Box<Object<T>> {
            // SAFETY: the structures of CEF are sizes and optional pointers.
            let mut made: Box<Object<T>> = Box::new(unsafe { std::mem::zeroed() });
            let base = ptr::from_mut(&mut made.cef).cast::<CefBaseRefCounted>();
            unsafe {
                (*base).size = std::mem::offset_of!(Object<T>, refs);
                (*base).release = Some(release);
            }
            made.refs = AtomicI32::new(1);
            made
        }
        let (mut browser, mut frame, mut request) =
            (object::<CefBaseRefCounted>(), object::<CefFrame>(), object::<CefRequest>());
        let (mut again, mut response) = (object::<CefRequest>(), object::<CefResponse>());
        let mut callbacks = [0; 3].map(|_| object::<CefBaseRefCounted>());
        let [open, skip, read] = callbacks.each_mut().map(|c| ptr::from_mut(&mut c.cef).cast::<c_void>());
        unsafe {
            let factory = MagnoliaFactory::new_raw();
            let browser = ptr::from_mut(&mut browser.cef).cast();
            let handler = (*factory).create.unwrap()(factory, browser, &mut frame.cef, ptr::null(), &mut request.cef);
            let (h, mut n, mut length, mut data) = (&*handler, 0, 0, [0u8; 4]);
            assert_eq!(h.open.unwrap()(handler, &mut again.cef, &mut n, open), 1);
            h.get_response_headers.unwrap()(handler, &mut response.cef, &mut length, ptr::null_mut());
            // Not the page of the client: refused.
            assert_eq!(((*handler.cast::<MagnoliaResourceHandler>()).status, length), (403, 0));
            h.skip.unwrap()(handler, 1, &mut length, skip);
            h.read.unwrap()(handler, data.as_mut_ptr().cast(), 4, &mut n, read);
            assert_eq!(h.base.release.unwrap()(handler.cast()), 1);
            assert_eq!((*factory).base.release.unwrap()(factory.cast()), 1);
        }
        let left = [&browser.refs, &frame.refs, &request.refs, &again.refs, &response.refs];
        let left: Vec<i32> =
            left.into_iter().chain(callbacks.iter().map(|c| &c.refs)).map(|r| r.load(Ordering::SeqCst)).collect();
        assert_eq!(left, [0; 8]);
    }
}
