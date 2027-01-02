//! The app's window. The page fills all of it: its header is the title bar, with its own minimize,
//! maximize and close buttons (`app.js`, "Window"). The page asks for what only the window can do with
//! `window.ipc` messages ([`Control`]).

use crate::session_end;
use crate::win32::{is_shown, show, SW_HIDE, SW_SHOW};
use magnolia::log;
use magnolia::ui::{App, Stopped};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
use tao::window::{Icon, ResizeDirection, Theme, WindowBuilder};
use wry::{DragDropEvent, WebViewBuilder};

/// Class of the app's window, by which a second start finds it.
pub const WINDOW_CLASS: &str = "MagnoliaWindow";

/// What the page asks of the window.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Control {
    /// The page has loaded and wants to know whether the window is maximized.
    Ready,
    Minimize,
    /// Maximize, or restore a maximized window.
    Maximize,
    Close,
    /// The mouse went down on the title bar: move until it goes up.
    Move,
    /// The mouse went down on an edge: resize until it goes up.
    Resize(ResizeDirection),
}

impl Control {
    fn parse(message: &str) -> Option<Control> {
        use ResizeDirection::*;
        Some(match message {
            "ready" => Control::Ready,
            "minimize" => Control::Minimize,
            "maximize" => Control::Maximize,
            "close" => Control::Close,
            "move" => Control::Move,
            _ => Control::Resize(match message.strip_prefix("resize:")? {
                "n" => North,
                "ne" => NorthEast,
                "e" => East,
                "se" => SouthEast,
                "s" => South,
                "sw" => SouthWest,
                "w" => West,
                "nw" => NorthWest,
                _ => return None,
            }),
        })
    }
}

enum UserEvent {
    DragState(bool),
    DropPaths(Vec<String>),
    Control(Control),
    /// The patcher was to stop before the app closes.
    Stopped(Stopped),
}

/// Decode the embedded 64x64 pixel-art Magnolia PNG into a native Windows window/taskbar icon.
fn build_app_icon() -> Option<Icon> {
    const LOGO_64: &[u8] = include_bytes!("../assets/magnolia-64.png");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(LOGO_64));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => bytes.chunks_exact(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        _ => return None,
    };
    Icon::from_rgba(rgba, info.width, info.height).ok()
}

/// Show the page of `app` until the window is closed. That ends the process, once the patcher is stopped:
/// the window is gone at once, but comes back when it can't be, or when Magnolia is started again meanwhile.
pub fn run(app: App) -> ! {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let mut wb = WindowBuilder::new()
        .with_title("Magnolia")
        .with_inner_size(LogicalSize::new(1140.0, 780.0))
        .with_min_inner_size(LogicalSize::new(720.0, 520.0))
        .with_theme(Some(Theme::Light))
        .with_decorations(false)
        .with_undecorated_shadow(true)
        .with_window_classname(WINDOW_CLASS);
    if let Some(icon) = build_app_icon() {
        wb = wb.with_window_icon(Some(icon));
    }
    let window = wb.build(&event_loop).expect("failed to create app window");
    let handle = window.hwnd();
    session_end::watch(handle, app.clone());

    let proxy_ipc = proxy.clone();
    let proxy_close = proxy.clone();
    let webview = WebViewBuilder::new()
        .with_url(&app.url)
        .with_ipc_handler(move |message| {
            if let Some(control) = Control::parse(message.body()) {
                let _ = proxy_ipc.send_event(UserEvent::Control(control));
            }
        })
        .with_drag_drop_handler(move |ev| {
            match ev {
                DragDropEvent::Enter { .. } => {
                    let _ = proxy.send_event(UserEvent::DragState(true));
                }
                DragDropEvent::Leave => {
                    let _ = proxy.send_event(UserEvent::DragState(false));
                }
                DragDropEvent::Drop { paths, .. } => {
                    let list: Vec<String> = paths.into_iter().map(|p| p.to_string_lossy().into_owned()).collect();
                    let _ = proxy.send_event(UserEvent::DropPaths(list));
                }
                _ => {}
            }
            true
        })
        .build(&window)
        .expect("failed to initialize Windows WebView2");

    let mut maximized = false;
    // The window was closed, and what has to be done before the app closes is under way.
    let mut closing = false;
    // It could not be: the next time, the app closes all the same.
    let mut failed = false;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let tell_maximized = |maximized: bool| {
            let _ = webview.evaluate_script(&format!("window.magnolia?.maximized({maximized});"));
        };
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. }
            | Event::UserEvent(UserEvent::Control(Control::Close)) => {
                if failed || !app.has_to_finish() {
                    *control_flow = ControlFlow::Exit;
                    return;
                }
                show(handle, SW_HIDE);
                if !closing {
                    closing = true;
                    log::info("closing: stopping the patcher and leaving the League client first");
                    let (app, proxy) = (app.clone(), proxy_close.clone());
                    std::thread::spawn(move || {
                        let stopped = app.close(|| !is_shown(handle));
                        let _ = proxy.send_event(UserEvent::Stopped(stopped));
                    });
                }
            }
            Event::UserEvent(UserEvent::Stopped(stopped)) => {
                closing = false;
                match stopped {
                    Stopped::Failed => {
                        failed = true;
                        show(handle, SW_SHOW);
                        window.set_focus();
                    }
                    // Started again meanwhile: the window stays.
                    Stopped::Yes | Stopped::Cancelled if is_shown(handle) => {
                        app.stay_open(stopped);
                        log::info("opened again");
                    }
                    Stopped::Yes => *control_flow = ControlFlow::Exit,
                    // Started again and closed again.
                    Stopped::Cancelled => {
                        let _ = proxy_close.send_event(UserEvent::Control(Control::Close));
                    }
                }
            }
            Event::WindowEvent { event: WindowEvent::Resized(_), .. } => {
                if window.is_maximized() != maximized {
                    maximized = !maximized;
                    tell_maximized(maximized);
                }
            }
            Event::UserEvent(UserEvent::Control(control)) => match control {
                Control::Ready => tell_maximized(maximized),
                Control::Minimize => window.set_minimized(true),
                Control::Maximize => window.set_maximized(!window.is_maximized()),
                Control::Close => {} // above
                Control::Move => {
                    let _ = window.drag_window();
                }
                Control::Resize(direction) => {
                    let _ = window.drag_resize_window(direction);
                }
            },
            Event::UserEvent(UserEvent::DragState(active)) => {
                let js = format!("window.magnolia?.dragging({active});");
                let _ = webview.evaluate_script(&js);
            }
            Event::UserEvent(UserEvent::DropPaths(paths)) => {
                if let Ok(json_paths) = serde_json::to_string(&paths) {
                    let js = format!("window.magnolia?.dropped({json_paths});");
                    let _ = webview.evaluate_script(&js);
                }
            }
            Event::LoopDestroyed => {
                app.leave_champ_select();
                log::info("closed");
                app.run_setup();
            }
            _ => {}
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every message the page sends is understood.
    #[test]
    fn the_page_and_the_window_agree() {
        let page = include_str!("ui/page/index.html");
        let sent = |element: &str| -> Vec<&str> {
            page.split(&format!("<{element}=\"")).skip(1).filter_map(|s| s.split('"').next()).collect()
        };
        let buttons: Vec<_> = sent("button data-window").into_iter().map(Control::parse).collect();
        assert_eq!(buttons, [Some(Control::Minimize), Some(Control::Maximize), Some(Control::Close)]);
        let edges = sent("div data-edge");
        assert_eq!(edges.len(), 8);
        for edge in edges {
            assert!(matches!(Control::parse(&format!("resize:{edge}")), Some(Control::Resize(_))), "{edge}");
        }
        assert_eq!(["ready", "move"].map(Control::parse), [Some(Control::Ready), Some(Control::Move)]);
        assert_eq!(["", "resize:", "resize:x", "quit"].map(Control::parse), [None; 4]);
    }
}
