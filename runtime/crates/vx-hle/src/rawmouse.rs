//! The mouse's raw input on a thread of its own (`VICTORYX_MOUSE_RAW_THREAD`,
//! on by default; `0` takes it back to the title's window).
//!
//! Ported from skuza-oss/vodka (GPL-3.0-or-later): `crates/larp-hle/src/mouselook.rs`
//! (the dedicated raw-input thread and its ownership check).
//!
//! Without it the mouse's `WM_INPUT` reaches the title's window, whose
//! messages the title pumps once a frame on the thread that also makes the
//! frames: the counts of a whole frame then arrive together just before or
//! just after the title's look reads them (`crate::mousehook`), so the camera
//! got a frame's motion one frame late, or two frames' at once. Here a
//! message-only window of a thread that does nothing else takes the mouse's
//! raw input (`RIDEV_INPUTSINK`) the moment it comes, and hands the counts to
//! the same place the title window's handler did
//! (`gameinput::mouse::on_raw_mouse`): the same counts, the same sensitivity,
//! the same mapping, only sooner.
//!
//! About once a second the thread checks the mouse's raw input is still its
//! own; if another part of the process registered it since, the thread ends
//! and the title's window registers it again, as before.

use std::sync::atomic::{AtomicBool, Ordering};

/// The thread's window has the mouse's raw input now.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// The timer (on the thread's own window) and period of the ownership check.
#[cfg(windows)]
const OWNER_TIMER: usize = 1;
#[cfg(windows)]
const OWNER_CHECK_MS: u32 = 1000;
/// `start`'s word for a thread that did not answer within its wait.
#[cfg(windows)]
const TIMED_OUT: &str = "timed out starting";

/// Whether `VICTORYX_MOUSE_RAW_THREAD` (its value, if set) asks for the thread:
/// on unless one of the usual off words.
fn wanted_by(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()) {
        None => true,
        Some(v) => !matches!(v.as_str(), "0" | "off" | "false" | "no"),
    }
}

/// Whether the mouse's raw input goes to the thread of its own now (not to
/// the title's window).
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Where the process's mouse raw input (generic desktop page 1, usage 2)
/// goes, relative to the thread's window.
#[derive(Debug, PartialEq, Eq)]
enum Owner {
    Ours,
    /// Another window (its handle; 0: no target, the input follows the focus).
    Other(usize),
    /// No registration for the mouse at all.
    Unregistered,
}

/// `(usage page, usage, target window)` of each registration.
fn owner(devices: &[(u16, u16, usize)], ours: usize) -> Owner {
    match devices.iter().find(|d| d.0 == 0x01 && d.1 == 0x02) {
        Some(d) if d.2 == ours => Owner::Ours,
        Some(d) => Owner::Other(d.2),
        None => Owner::Unregistered,
    }
}

/// Starts the thread, once, unless `VICTORYX_MOUSE_RAW_THREAD` turns it off;
/// returns when its window has the mouse's raw input or did not get it (then
/// the title's window takes it, as before).
#[cfg(windows)]
pub fn start() {
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if !wanted_by(std::env::var("VICTORYX_MOUSE_RAW_THREAD").ok().as_deref()) {
        tracing::info!("mouse: raw input on the title's window (VICTORYX_MOUSE_RAW_THREAD=0)");
        return;
    }
    STARTED.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let spawned = std::thread::Builder::new()
            .name("mouse: raw input".into())
            .spawn(move || run(tx));
        let outcome = match spawned {
            Ok(_) => rx
                .recv_timeout(std::time::Duration::from_millis(500))
                .unwrap_or_else(|_| Err(TIMED_OUT.to_owned())),
            Err(e) => Err(format!("could not spawn: {e}")),
        };
        match outcome {
            Ok(()) => tracing::info!(
                "mouse: raw input on a thread of its own (the camera's counts no longer wait for the title's message pump; VICTORYX_MOUSE_RAW_THREAD)"
            ),
            // Still starting: it may yet take the mouse (it logs when it does).
            Err(why) if why == TIMED_OUT => tracing::warn!(
                why,
                "mouse: the raw-input thread has not taken the mouse yet; the title's window has it until the thread does"
            ),
            Err(why) => tracing::warn!(why, "mouse: no raw-input thread; raw input stays on the title's window"),
        }
    });
}

#[cfg(windows)]
fn run(tx: std::sync::mpsc::SyncSender<Result<(), String>>) {
    use windows_sys::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_INPUTSINK, RegisterRawInputDevices};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, KillTimer, MSG,
        RegisterClassExW, SetTimer, WM_TIMER, WNDCLASSEXW,
    };
    vx_tracy::thread_name("mouse: raw input");
    // SAFETY: this thread's own priority; it only takes the mouse's counts.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    let class: Vec<u16> = "VictoryXRawMouse\0".encode_utf16().collect();
    // SAFETY: null asks for the executable's module.
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(window_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    // SAFETY: a valid class with a static procedure and a NUL-ended name.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS as i32) {
            let _ = tx.send(Err(format!("RegisterClassExW failed: {err}")));
            return;
        }
    }
    // SAFETY: a hidden message-only window of this thread.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        let _ = tx.send(Err(format!("CreateWindowExW failed: {}", std::io::Error::last_os_error())));
        return;
    }
    // SAFETY: the timer posts WM_TIMER to this thread's own window.
    if unsafe { SetTimer(hwnd, OWNER_TIMER, OWNER_CHECK_MS, None) } == 0 {
        let err = std::io::Error::last_os_error();
        // SAFETY: this thread's window.
        unsafe { DestroyWindow(hwnd) };
        let _ = tx.send(Err(format!("SetTimer failed: {err}")));
        return;
    }
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01, // HID_USAGE_PAGE_GENERIC
        usUsage: 0x02,     // HID_USAGE_GENERIC_MOUSE
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: hwnd,
    };
    // SAFETY: the mouse's raw input to this thread's message-only window.
    if unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) } == 0 {
        let err = std::io::Error::last_os_error();
        // SAFETY: this thread's timer and window.
        unsafe {
            KillTimer(hwnd, OWNER_TIMER);
            DestroyWindow(hwnd);
        }
        let _ = tx.send(Err(format!("RegisterRawInputDevices failed: {err}")));
        return;
    }
    ACTIVE.store(true, Ordering::Release);
    if tx.send(Ok(())).is_err() {
        // `start` stopped waiting (and said so): the thread has it now.
        tracing::info!("mouse: the raw-input thread took the mouse after its start wait (VICTORYX_MOUSE_RAW_THREAD)");
    }
    // SAFETY: zeroed MSG is a valid out value.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    // SAFETY: a blocking loop over this thread's own window only.
    while unsafe { GetMessageW(&mut msg, hwnd, 0, 0) } > 0 {
        if msg.message == WM_TIMER && msg.wParam == OWNER_TIMER {
            if !still_ours(hwnd as usize) {
                break;
            }
            continue;
        }
        // SAFETY: a message of this thread's window.
        unsafe { DispatchMessageW(&msg) };
    }
    ACTIVE.store(false, Ordering::Release);
    // The title's window registers the mouse again at its next message.
    crate::modules::gameinput::mouse::raw_thread_ended();
    // SAFETY: this thread's timer and window.
    unsafe {
        KillTimer(hwnd, OWNER_TIMER);
        DestroyWindow(hwnd);
    }
}

#[cfg(windows)]
unsafe extern "system" fn window_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    use windows_sys::Win32::UI::Input::{GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEMOUSE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DefWindowProcW, WM_INPUT};
    if message == WM_INPUT && !crate::modules::gameinput::mouse::mouse_captured() {
        // Let go (the map, the F10 menu): the title's window may take the mouse back.
        crate::modules::gameinput::mouse::raw_motion_released();
    } else if message == WM_INPUT {
        let mut raw = std::mem::MaybeUninit::<RAWINPUT>::zeroed();
        let mut size = size_of::<RAWINPUT>() as u32;
        // SAFETY: the packet of this WM_INPUT into a buffer of `size` bytes.
        let got = unsafe {
            GetRawInputData(
                lparam as HRAWINPUT,
                RID_INPUT,
                raw.as_mut_ptr().cast(),
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        if got != u32::MAX {
            // SAFETY: zero-initialised and (partly) filled above.
            let raw = unsafe { raw.assume_init() };
            if raw.header.dwType == RIM_TYPEMOUSE {
                // SAFETY: a mouse packet's union member.
                let m = unsafe { raw.data.mouse };
                if (m.usFlags & 1) == 0 {
                    // Relative motion (MOUSE_MOVE_ABSOLUTE clear), as on the title's window.
                    crate::modules::gameinput::mouse::on_raw_mouse(m.lLastX, m.lLastY);
                }
            }
        }
    }
    // SAFETY: WM_INPUT needs DefWindowProcW so the system frees its buffer.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// The process's raw-input registrations (`None`: could not be read).
#[cfg(windows)]
fn registered() -> Option<Vec<(u16, u16, usize)>> {
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::UI::Input::{GetRegisteredRawInputDevices, RAWINPUTDEVICE};
    let mut list = vec![RAWINPUTDEVICE::default(); 8];
    for _ in 0..3 {
        let mut count = list.len() as u32;
        // SAFETY: `list` has room for `count` entries of the size given.
        let got = unsafe { GetRegisteredRawInputDevices(list.as_mut_ptr(), &mut count, size_of::<RAWINPUTDEVICE>() as u32) };
        if got != u32::MAX {
            list.truncate(got as usize);
            return Some(list.iter().map(|d| (d.usUsagePage, d.usUsage, d.hwndTarget as usize)).collect());
        }
        let short = std::io::Error::last_os_error().raw_os_error() == Some(ERROR_INSUFFICIENT_BUFFER as i32);
        if !short || count as usize <= list.len() {
            return None;
        }
        list.resize(count as usize, RAWINPUTDEVICE::default());
    }
    None
}

/// Whether the thread's window still has the mouse's raw input. Only a
/// successful query that says otherwise ends the thread.
#[cfg(windows)]
fn still_ours(ours: usize) -> bool {
    let Some(devices) = registered() else { return true };
    match owner(&devices, ours) {
        Owner::Ours => return true,
        Owner::Other(hwnd) => tracing::warn!(
            target_window = format_args!("{hwnd:#x}"),
            "mouse: another part of the process took the raw mouse input; its thread ends and the title's window takes it back"
        ),
        Owner::Unregistered => tracing::warn!(
            "mouse: the raw mouse input was unregistered by another part of the process; its thread ends and the title's window takes it back"
        ),
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thread_is_on_unless_turned_off() {
        assert!(wanted_by(None));
        assert!(wanted_by(Some("")));
        assert!(wanted_by(Some("1")));
        assert!(wanted_by(Some("on")));
        assert!(!wanted_by(Some("0")));
        assert!(!wanted_by(Some(" OFF ")));
        assert!(!wanted_by(Some("false")));
        assert!(!wanted_by(Some("no")));
    }

    #[test]
    fn the_owner_is_the_mouse_registrations_target() {
        let ours = 0x1234;
        assert_eq!(owner(&[(1, 6, 0x99), (1, 2, ours)], ours), Owner::Ours);
        assert_eq!(owner(&[(1, 2, 0x99)], ours), Owner::Other(0x99));
        assert_eq!(owner(&[(1, 2, 0)], ours), Owner::Other(0));
        assert_eq!(owner(&[(1, 6, ours)], ours), Owner::Unregistered);
        assert_eq!(owner(&[], ours), Owner::Unregistered);
    }
}
