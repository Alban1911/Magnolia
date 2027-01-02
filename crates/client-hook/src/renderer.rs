//! Renderer process (`LeagueClientUxRender.exe --type=renderer`) hooks:
//! - Intercepts `cef_execute_process` to wrap `on_browser_created` and `on_context_created`.
//! - Detects the main Riot browser via the [`MAIN_WINDOW`] mark of `browser.rs`.
//! - Injects the bundled TypeScript carousel plugin (`dist/carousel.js`) into `https://riot:.../index.html`.

use crate::browser::MAIN_WINDOW;
use crate::cef::{
    CefApp, CefDictionaryValue, CefExecuteProcessFn, CefFrame, CefRenderProcessHandler, CefStrBuf, CefUserFreeStr,
};
use crate::imports::ImportHook;
use crate::pipe::log_line;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const CAROUSEL_JS: &str = include_str!("../plugin/dist/carousel.js");

static EXECUTE_PROCESS: ImportHook = ImportHook::new();
static LOGGED_WRAP: AtomicBool = AtomicBool::new(false);
static IS_MAIN_BROWSER: AtomicBool = AtomicBool::new(false);

static ORIG_GET_RENDER_HANDLER: AtomicUsize = AtomicUsize::new(0);
static ORIG_ON_BROWSER_CREATED: AtomicUsize = AtomicUsize::new(0);
static ORIG_ON_CONTEXT_CREATED: AtomicUsize = AtomicUsize::new(0);

type GetRenderHandlerFn = unsafe extern "system" fn(*mut CefApp) -> *mut CefRenderProcessHandler;
type OnBrowserCreatedFn = unsafe extern "system" fn(*mut CefRenderProcessHandler, *mut c_void, *mut CefDictionaryValue);
type OnContextCreatedFn =
    unsafe extern "system" fn(*mut CefRenderProcessHandler, *mut c_void, *mut CefFrame, *mut c_void);

pub unsafe fn install() {
    let ok = EXECUTE_PROCESS.install(None, c"cef_execute_process", hooked_execute_process as *const c_void);
    log_line(&format!("[renderer] cef_execute_process hooked: ok={ok}"));
}

unsafe extern "C" fn hooked_execute_process(
    args: *const c_void,
    app: *mut CefApp,
    windows_sandbox_info: *mut c_void,
) -> i32 {
    if !app.is_null() {
        if let Some(orig_get) = (*app).get_render_process_handler {
            ORIG_GET_RENDER_HANDLER.store(orig_get as usize, Ordering::Release);
            (*app).get_render_process_handler = Some(hooked_get_render_process_handler);
        }
    }

    let f: CefExecuteProcessFn = std::mem::transmute(EXECUTE_PROCESS.original());
    f(args, app, windows_sandbox_info)
}

unsafe extern "system" fn hooked_get_render_process_handler(app: *mut CefApp) -> *mut CefRenderProcessHandler {
    let orig_addr = ORIG_GET_RENDER_HANDLER.load(Ordering::Acquire);
    if orig_addr == 0 {
        return std::ptr::null_mut();
    }
    let orig: GetRenderHandlerFn = std::mem::transmute(orig_addr);
    let handler = orig(app);
    if !handler.is_null() {
        // CEF's C++->C bridge allocates a fresh `cef_render_process_handler_t` wrapper struct on
        // every `get_render_process_handler` call, so patch each returned struct unless it already
        // points at our callbacks.
        let bc_ptr = (*handler).on_browser_created.map(|f| f as usize).unwrap_or(0);
        if bc_ptr != hooked_on_browser_created as *const () as usize {
            if bc_ptr != 0 {
                ORIG_ON_BROWSER_CREATED.store(bc_ptr, Ordering::Release);
            }
            (*handler).on_browser_created = Some(hooked_on_browser_created);
        }

        let cc_ptr = (*handler).on_context_created.map(|f| f as usize).unwrap_or(0);
        if cc_ptr != hooked_on_context_created as *const () as usize {
            if cc_ptr != 0 {
                ORIG_ON_CONTEXT_CREATED.store(cc_ptr, Ordering::Release);
            }
            (*handler).on_context_created = Some(hooked_on_context_created);
        }

        if LOGGED_WRAP.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            log_line("[renderer] wrapped render process handler");
        }
    }
    handler
}

unsafe extern "system" fn hooked_on_browser_created(
    self_: *mut CefRenderProcessHandler,
    browser: *mut c_void,
    extra_info: *mut CefDictionaryValue,
) {
    let is_main = if !extra_info.is_null() {
        if let Some(has_key) = (*extra_info).has_key {
            let key = CefStrBuf::from_str(MAIN_WINDOW);
            let ck = key.as_cef();
            has_key(extra_info, &ck) != 0
        } else {
            false
        }
    } else {
        false
    };
    if is_main {
        IS_MAIN_BROWSER.store(true, Ordering::Release);
        log_line("[renderer] attached to main Riot browser");
    }

    let orig_addr = ORIG_ON_BROWSER_CREATED.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig: OnBrowserCreatedFn = std::mem::transmute(orig_addr);
        orig(self_, browser, extra_info);
    }
}

unsafe extern "system" fn hooked_on_context_created(
    self_: *mut CefRenderProcessHandler,
    browser: *mut c_void,
    frame: *mut CefFrame,
    context: *mut c_void,
) {
    if IS_MAIN_BROWSER.load(Ordering::Acquire) && !frame.is_null() {
        let url = (*frame)
            .get_url
            .map(|f| CefUserFreeStr::from_raw(f(frame)).to_string_lossy())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if url.starts_with("https://riot:") && url.ends_with("/index.html") {
            if let Some(exec_js) = (*frame).execute_java_script {
                let code = CefStrBuf::from_str(CAROUSEL_JS);
                let script_url = CefStrBuf::from_str("https://magnolia/carousel.js");
                let c_code = code.as_cef();
                let c_url = script_url.as_cef();
                exec_js(frame, &c_code, &c_url, 1);
                log_line("[renderer] executed carousel plugin in main Riot frame");
            }
        }
    }

    let orig_addr = ORIG_ON_CONTEXT_CREATED.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig: OnContextCreatedFn = std::mem::transmute(orig_addr);
        orig(self_, browser, frame, context);
    }
}
