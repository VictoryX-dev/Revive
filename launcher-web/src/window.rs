//! The window: frameless (the page draws its own title bar), the page served from the files
//! built into the exe, hidden until the page has drawn itself (no white flash).
//!
//! `--screenshot <png> [--tab <page>] [--size WxH]` (as the egui launcher's): the window opens on
//! that page, the picture of it is saved after the page has settled, and the launcher exits. No
//! update check, no walkthrough and no import offer then (as in the egui launcher's).

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::webview::Color;
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

/// Set for `--screenshot`: Core leaves out the update check and the first-run dialogs.
pub static SHOT: AtomicBool = AtomicBool::new(false);

pub fn shot_mode() -> bool {
    SHOT.load(Ordering::Relaxed)
}

/// Microsoft's page for the WebView2 Runtime (the Evergreen Bootstrapper or the Standalone Installer).
pub const WEBVIEW2_PAGE: &str = "https://developer.microsoft.com/microsoft-edge/webview2/";

/// The installed WebView2 Runtime's version, if there is one (WebView2's own query).
#[cfg(windows)]
fn webview2_version() -> Option<String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
    let mut v = windows::core::PWSTR::null();
    // SAFETY: WebView2's documented query; the string it returns is freed by take_pwstr.
    unsafe { GetAvailableCoreWebView2BrowserVersionString(windows::core::PCWSTR::null(), &mut v) }.ok()?;
    if v.is_null() {
        return None;
    }
    Some(webview2_com::take_pwstr(v)).filter(|s| !s.is_empty())
}

#[cfg(not(windows))]
fn webview2_version() -> Option<String> {
    None
}

/// The WebView2 Runtime is missing: a message box with Microsoft's download page, opened on Yes.
fn webview2_missing() {
    let text = format!(
        "ReVIve's launcher needs the Microsoft Edge WebView2 Runtime, which this PC does not have.


         Windows 11 has it; some Windows 10 PCs do not. Install it from Microsoft's page (the 
         Evergreen Bootstrapper is the usual choice), then start ReVIve again:

{WEBVIEW2_PAGE}


         Open the page now?"
    );
    #[cfg(windows)]
    // SAFETY: null-terminated UTF-16 strings that outlive the modal MessageBoxW call.
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONWARNING, MB_YESNO, MessageBoxW};
        use windows::core::PCWSTR;
        let title: Vec<u16> = "ReVIve".encode_utf16().chain([0]).collect();
        let body: Vec<u16> = text.encode_utf16().chain([0]).collect();
        if MessageBoxW(None, PCWSTR(body.as_ptr()), PCWSTR(title.as_ptr()), MB_YESNO | MB_ICONWARNING) == IDYES {
            let _ = crate::settings::open_in_browser(WEBVIEW2_PAGE);
        }
    }
    #[cfg(not(windows))]
    eprintln!("{text}");
}

/// The page a `--tab` word opens (the earlier pages' words lead to where their content is now).
fn page_of(word: &str) -> &'static str {
    match word {
        "settings" | "game" | "hud" => "settings",
        "warmup" | "warm-up" | "first-start" => "warmup",
        "mods" => "mods",
        "tools" | "problems" | "fix" | "logs" | "saves" | "hardware" | "pc" | "advanced" => "tools",
        "contact" | "help" => "help",
        "keys" | "controls" | "bindings" => "keys",
        _ => "play",
    }
}

pub fn run(shot: Option<crate::shot::Shot>) -> anyhow::Result<()> {
    // The page needs Microsoft's WebView2 runtime (in Windows 11; some Windows 10 PCs lack it):
    // without it, say so and point to Microsoft's own download page, instead of failing quietly.
    if webview2_version().is_none() {
        webview2_missing();
        anyhow::bail!("the Microsoft Edge WebView2 Runtime is not installed: {WEBVIEW2_PAGE}");
    }
    SHOT.store(shot.is_some(), Ordering::Relaxed);
    let size = shot.as_ref().and_then(|s| s.size).unwrap_or([1280.0, 820.0]);
    let url = match &shot {
        // `--tab keys:conflict`: the page, and a state of it for the picture (its mount's opts.state).
        Some(s) => match s.tab.split_once(':') {
            Some((word, state)) => format!("index.html#{}:{state}", page_of(word)),
            None => format!("index.html#{}", page_of(&s.tab)),
        },
        None => "index.html".to_owned(),
    };
    tauri::Builder::default()
        .manage(crate::commands::App::default())
        .invoke_handler(crate::commands::handler())
        // Focus and minimising, told to the page from here: WebView2 does not always see them
        // (a minimised window can stay "visible" to the page), and the page pauses its
        // animations on them.
        .on_window_event(|w, e| match e {
            WindowEvent::Focused(on) => {
                let _ = w.emit("win-focus", *on);
            }
            WindowEvent::Resized(_) => {
                let _ = w.emit("win-minimized", w.is_minimized().unwrap_or(false));
            }
            _ => {}
        })
        .setup(move |app| {
            let w = WebviewWindowBuilder::new(app, "main", WebviewUrl::App(url.into()))
                .title("Project ReVIve")
                .inner_size(f64::from(size[0]), f64::from(size[1]))
                .min_inner_size(980.0, 640.0)
                .decorations(false)
                .shadow(true)
                .resizable(true)
                .visible(false)
                // A screenshot's window does not take the keyboard from what the user is typing in.
                .focused(!shot_mode())
                .center()
                .background_color(Color(11, 11, 12, 255))
                .build();
            // WebView2 refuses a second window on the same data folder (another launcher of this
            // kind open, error 0xAA "in use"): say so instead of a crash with no window.
            let w = match w {
                Ok(w) => w,
                Err(e) => {
                    crate::cli::show_error_dialog(&format!(
                        "ReVIve could not open its window:\n\n{e}\n\nIs the launcher already open? Close it and try again."
                    ));
                    std::process::exit(1);
                }
            };
            if shot_mode() {
                // The pointer goes through a screenshot's window: a click or the wheel over it
                // cannot change the page while the picture is taken.
                let _ = w.set_ignore_cursor_events(true);
            }
            let icon = crate::mark::icon_rgba(64);
            let _ = w.set_icon(tauri::image::Image::new_owned(icon, 64, 64));
            // The page shows the window once drawn; should it not, the window shows anyway.
            let late = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(4000));
                if let Some(w) = late.get_webview_window("main") {
                    let _ = w.show();
                }
            });
            if let Some(s) = shot.clone() {
                let h = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(6500));
                    if let Some(w) = h.get_webview_window("main") {
                        match capture(&w).and_then(|(wd, ht, rgba)| {
                            crate::shot::write_png(&s.path, wd, ht, &rgba).map_err(|e| anyhow::anyhow!("{e}"))
                        }) {
                            Ok(()) => println!("saved {}", s.path.display()),
                            Err(e) => eprintln!("{}: {e}", s.path.display()),
                        }
                    }
                    h.exit(0);
                });
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// The window's client area as RGBA (PrintWindow with PW_RENDERFULLCONTENT: WebView2 draws
/// through DirectComposition, which a plain BitBlt does not see).
#[cfg(windows)]
fn capture(w: &tauri::WebviewWindow) -> anyhow::Result<(usize, usize, Vec<u8>)> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
    };
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    let hwnd = HWND(w.hwnd()?.0);
    // SAFETY: GDI calls on our own window with handles made and released here.
    unsafe {
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r)?;
        let (wd, ht) = ((r.right - r.left).max(1), (r.bottom - r.top).max(1));
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, wd, ht);
        let old = SelectObject(dc, bmp.into());
        // 1: the client area only; 2: PW_RENDERFULLCONTENT.
        let ok = PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(1 | 2)).as_bool();
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: wd,
                biHeight: -ht,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (wd * ht * 4) as usize];
        let lines = GetDIBits(dc, bmp, 0, ht as u32, Some(px.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        if !ok || lines == 0 {
            anyhow::bail!("the window could not be captured");
        }
        for p in px.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            p[3] = 255;
        }
        Ok((wd as usize, ht as usize, px))
    }
}

#[cfg(not(windows))]
fn capture(_: &tauri::WebviewWindow) -> anyhow::Result<(usize, usize, Vec<u8>)> {
    anyhow::bail!("screenshots are made on Windows only")
}
