//! Xbox PIX event/marker decoder and host PIX capture integration.
//!
//! When PIX capture libraries are attached on the host (`VICTORYX_PIX=1`, or
//! launched under PIX with `WinPixGpuCapturer.dll` /
//! `WinPixTimingCapturer.dll` loaded), or when `VICTORYX_PIX_MARKERS` opts in,
//! D3D12.X `SetMarker` / `BeginEvent` / `EndEvent` / `InsertGpuMarker`
//! payloads on `ID3D12GraphicsCommandList`, `ID3D12XboxDmaCommandList`, and
//! `ID3D12CommandQueue` are decoded from the PIX3 binary wire format into
//! UTF-16LE strings and forwarded to host D3D12 (and/or logged under
//! `tracing`). When disabled, [`enabled`] is a single atomic load in release
//! builds (`tracing::enabled!` for `TRACE` is checked only with the
//! `diagnostics` feature).

mod events;
mod format;
mod wire;

use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Once, OnceLock};

use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

#[cfg(test)]
pub(crate) use events::MAX_QUEUE_EVENT_DEPTH;
pub(crate) use events::{BeginOutcome, QueueEventStack};
#[cfg(test)]
pub(crate) use wire::MarkerColor;
pub(crate) use wire::{
    DecodedMarker, EventKind, METADATA_UNICODE, decode_gpu_marker, decode_marker, wire_bytes,
};

/// Hard cap on tracked per-command-list open PIX `BeginEvent` scopes so
/// unbalanced title markers cannot grow `List::open_events` or `HostList::pix_depth`
/// without bound.
pub(crate) const MAX_LIST_EVENT_DEPTH: usize = 1024;

/// Whether the GPU capture library is in this process. The host then takes
/// only compiled pipelines that were made with it there, and without it
/// only those made without (`crate::pipeline`, the blobs' folder).
static CAPTURING: AtomicBool = AtomicBool::new(false);

/// Whether any PIX capture runtime (`WinPixGpuCapturer` or `WinPixTimingCapturer`)
/// is attached in this process.
static ATTACHED: AtomicBool = AtomicBool::new(false);

/// Fast-path state flags: uninitialized (`0x80`), or bitmask of `FLAG_*`.
const FLAG_FORWARD: u8 = 1 << 0;
const FLAG_LOG: u8 = 1 << 1;
const FLAG_DISABLED: u8 = 1 << 2;
const FLAG_UNINIT: u8 = 1 << 7;
static FLAGS: AtomicU8 = AtomicU8::new(FLAG_UNINIT);
static ENV_MODE: OnceLock<EnvMode> = OnceLock::new();
static LOGGED_STATE: Once = Once::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnvMode {
    Default,
    Disabled,
    Forward,
    LogOnly,
    ForwardAndLog,
}

const PIX_MARKER_WORDS: &[&str] = &[
    "0", "off", "false", "no", "1", "on", "true", "yes", "log", "all",
];

/// `VICTORYX_PIX_MARKERS` (`0`/`off`/`false`/`no`, `1`/`on`/`true`/`yes`, `log` or
/// `all`), as [`vx_core::switch::word`] reads it.
fn parse_env(value: Option<&OsStr>) -> EnvMode {
    match vx_core::switch::word_in("VICTORYX_PIX_MARKERS", value, PIX_MARKER_WORDS) {
        Some("0" | "off" | "false" | "no") => EnvMode::Disabled,
        Some("1" | "on" | "true" | "yes") => EnvMode::Forward,
        Some("log") => EnvMode::LogOnly,
        Some("all") => EnvMode::ForwardAndLog,
        _ => EnvMode::Default,
    }
}

fn env_mode() -> EnvMode {
    *ENV_MODE.get_or_init(|| {
        let mode = parse_env(std::env::var_os("VICTORYX_PIX_MARKERS").as_deref());
        LOGGED_STATE.call_once(|| match mode {
            EnvMode::Default => {}
            EnvMode::Disabled => {
                tracing::info!("pix markers: disabled (VICTORYX_PIX_MARKERS=0)");
            }
            EnvMode::Forward => {
                tracing::info!("pix markers: forwarding enabled (VICTORYX_PIX_MARKERS=1)");
            }
            EnvMode::LogOnly => {
                tracing::info!("pix markers: tracing log enabled (VICTORYX_PIX_MARKERS=log)");
            }
            EnvMode::ForwardAndLog => {
                tracing::info!(
                    "pix markers: forwarding and tracing log enabled (VICTORYX_PIX_MARKERS=all)"
                );
            }
        });
        mode
    })
}

fn compute_flags(mode: EnvMode, attached: bool) -> u8 {
    match mode {
        EnvMode::Disabled => FLAG_DISABLED,
        EnvMode::Default => {
            if attached {
                FLAG_FORWARD
            } else {
                0
            }
        }
        EnvMode::Forward => FLAG_FORWARD,
        EnvMode::LogOnly => FLAG_LOG,
        EnvMode::ForwardAndLog => FLAG_FORWARD | FLAG_LOG,
    }
}

fn refresh_flags() -> u8 {
    let attached = CAPTURING.load(Ordering::Relaxed) || ATTACHED.load(Ordering::Relaxed);
    let flags = compute_flags(env_mode(), attached);
    FLAGS.store(flags, Ordering::Relaxed);
    flags
}

#[inline]
fn flags() -> u8 {
    let f = FLAGS.load(Ordering::Relaxed);
    if f & FLAG_UNINIT != 0 {
        refresh_flags()
    } else {
        f
    }
}

/// Whether PIX's GPU capture library was loaded ([`load`]).
pub(crate) fn capturing() -> bool {
    CAPTURING.load(Ordering::Relaxed)
}

/// Records that a PIX capture library is attached in the current process
/// (e.g. launched under PIX directly).
pub(crate) fn mark_attached() {
    ATTACHED.store(true, Ordering::Relaxed);
    refresh_flags();
}

/// Fast-path gate for command list / queue PIX marker interception.
///
/// Active when PIX capture is attached on host, `VICTORYX_PIX_MARKERS` is enabled
/// (`1` / `log` / `all`), or `diagnostics` trace logging is active. When off,
/// this is a single relaxed atomic load in release builds (`tracing::enabled!`
/// for `TRACE` runs only when compiled with the `diagnostics` feature).
#[inline]
pub(crate) fn enabled() -> bool {
    let f = flags();
    if f & FLAG_DISABLED != 0 {
        return false;
    }
    (f & (FLAG_FORWARD | FLAG_LOG)) != 0
        || (cfg!(feature = "diagnostics") && tracing::enabled!(tracing::Level::TRACE))
}

/// Whether decoded markers should be forwarded to host D3D12 APIs.
#[inline]
pub(crate) fn forward_enabled() -> bool {
    let f = flags();
    (f & FLAG_DISABLED) == 0 && (f & FLAG_FORWARD) != 0
}

/// Logs a decoded marker when `VICTORYX_PIX_MARKERS=log` / `all` or `diagnostics` trace logging is on.
#[inline]
pub(crate) fn log_marker(source: &str, marker: &DecodedMarker) {
    let f = flags();
    if f & FLAG_LOG != 0 {
        match marker.kind {
            EventKind::BeginEvent => {
                tracing::info!(target: "vx_gpu::pix", source, name = %marker.name, "pix: begin event");
            }
            EventKind::SetMarker => {
                tracing::info!(target: "vx_gpu::pix", source, name = %marker.name, "pix: set marker");
            }
            EventKind::EndEvent => {
                tracing::info!(target: "vx_gpu::pix", source, "pix: end event");
            }
        }
    } else if cfg!(feature = "diagnostics") {
        match marker.kind {
            EventKind::BeginEvent => {
                tracing::trace!(target: "vx_gpu::pix", source, name = %marker.name, "pix: begin event");
            }
            EventKind::SetMarker => {
                tracing::trace!(target: "vx_gpu::pix", source, name = %marker.name, "pix: set marker");
            }
            EventKind::EndEvent => {
                tracing::trace!(target: "vx_gpu::pix", source, "pix: end event");
            }
        }
    }
}

/// Logs an `InsertTimingMarker` opcode when marker logging is enabled.
#[inline]
pub(crate) fn log_timing_marker(source: &str, opcode: u8) {
    let f = flags();
    if f & FLAG_LOG != 0 {
        tracing::info!(target: "vx_gpu::pix", source, opcode, "pix: timing marker");
    } else if cfg!(feature = "diagnostics") {
        tracing::trace!(target: "vx_gpu::pix", source, opcode, "pix: timing marker");
    }
}

/// Encodes `text` as a bounded, NUL-terminated UTF-16LE slice in thread-local scratch
/// storage and passes it to `f` (zero allocations in steady state).
pub(crate) fn with_utf16_nul<R>(text: &str, f: impl FnOnce(&[u16]) -> R) -> R {
    thread_local! {
        static SCRATCH: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
    }
    SCRATCH.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        buf.extend(
            text.encode_utf16()
                .filter(|&unit| unit != 0)
                .take(wire::MAX_OUTPUT_CHARS),
        );
        buf.push(0);
        f(&buf)
    })
}

/// Decodes a `SetMarker` or `BeginEvent` wire payload if PIX markers are [`enabled`].
///
/// # Safety
/// Caller must uphold the safety contract of [`wire_bytes`].
pub(crate) unsafe fn decode_marker_ptr(
    default_kind: EventKind,
    metadata: u32,
    data: *const std::ffi::c_void,
    size: u32,
) -> Option<DecodedMarker> {
    if !enabled() {
        return None;
    }
    // SAFETY: caller upholds `wire_bytes`.
    let bytes = unsafe { wire_bytes(data, size) };
    decode_marker(default_kind, metadata, bytes)
}

/// Decodes an Xbox `InsertGpuMarker(opcode, pData, Size)` payload if PIX markers are [`enabled`].
///
/// # Safety
/// Caller must uphold the safety contract of [`wire_bytes`].
pub(crate) unsafe fn decode_gpu_marker_ptr(
    opcode: u8,
    data: *const std::ffi::c_void,
    size: u32,
) -> Option<DecodedMarker> {
    if !enabled() {
        return None;
    }
    // SAFETY: caller upholds `wire_bytes`.
    let bytes = unsafe { wire_bytes(data, size) };
    decode_gpu_marker(opcode, bytes)
}

/// The newest version folder of PIX's installation.
fn installed() -> Option<PathBuf> {
    let root = PathBuf::from(std::env::var_os("ProgramFiles")?).join("Microsoft PIX");
    std::fs::read_dir(root)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.join("WinPixGpuCapturer.dll").is_file())
        .max()
}

/// Loads the capture libraries if the switch is on; says which, or why not.
pub(crate) fn load() {
    if !vx_core::switch::on("VICTORYX_PIX") {
        return;
    }
    let Some(folder) = installed() else {
        tracing::warn!(
            "PIX (VICTORYX_PIX): no WinPixGpuCapturer.dll under %ProgramFiles%\\Microsoft PIX; not loaded"
        );
        return;
    };
    for name in ["WinPixGpuCapturer.dll", "WinPixTimingCapturer.dll"] {
        let path = folder.join(name);
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: a null-terminated path.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            let error = std::io::Error::last_os_error();
            tracing::warn!(path = %path.display(), %error, "PIX (VICTORYX_PIX): a capture library did not load");
        } else {
            if name == "WinPixGpuCapturer.dll" {
                CAPTURING.store(true, Ordering::Relaxed);
            }
            mark_attached();
            tracing::debug!(path = %path.display(), "PIX (VICTORYX_PIX): capture library loaded; PIX can attach to the process");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_switch_parsing_uses_vx_core_switch_words_and_ignores_unknown() {
        assert_eq!(parse_env(None), EnvMode::Default);
        for empty in ["", " ", "\t\r\n"] {
            assert_eq!(parse_env(Some(OsStr::new(empty))), EnvMode::Default);
        }
        for off in ["0", " 0 ", "0\r", "off", "OFF", "false", "No"] {
            assert_eq!(parse_env(Some(OsStr::new(off))), EnvMode::Disabled);
        }
        for on in ["1", " 1 ", "on", "ON", "true", "YES"] {
            assert_eq!(parse_env(Some(OsStr::new(on))), EnvMode::Forward);
        }
        for log in ["log", " LOG ", "Log\r"] {
            assert_eq!(parse_env(Some(OsStr::new(log))), EnvMode::LogOnly);
        }
        for all in ["all", " ALL ", "All\r"] {
            assert_eq!(parse_env(Some(OsStr::new(all))), EnvMode::ForwardAndLog);
        }
        // Unknown values warn via `vx_core::switch::word_in` and fall back to Default.
        for unknown in ["garbage", "2", "1,log", "both", "trace"] {
            assert_eq!(parse_env(Some(OsStr::new(unknown))), EnvMode::Default);
        }
    }

    #[test]
    fn compute_flags_respects_log_only_even_when_pix_attached() {
        assert_eq!(compute_flags(EnvMode::LogOnly, true), FLAG_LOG);
        assert_eq!(compute_flags(EnvMode::LogOnly, false), FLAG_LOG);
        assert_eq!(compute_flags(EnvMode::Default, true), FLAG_FORWARD);
        assert_eq!(compute_flags(EnvMode::Default, false), 0);
        assert_eq!(compute_flags(EnvMode::Disabled, true), FLAG_DISABLED);
        assert_eq!(compute_flags(EnvMode::Forward, false), FLAG_FORWARD);
        assert_eq!(
            compute_flags(EnvMode::ForwardAndLog, false),
            FLAG_FORWARD | FLAG_LOG
        );
    }

    #[test]
    fn utf16_scratch_strips_nuls_caps_length_and_terminates() {
        assert_eq!(with_utf16_nul("a\0b", |s| s.to_vec()), [0x61, 0x62, 0]);
        assert_eq!(with_utf16_nul("", |s| s.to_vec()), [0]);
        assert_eq!(with_utf16_nul("xy", |s| s.len()), 3);
        assert_eq!(
            with_utf16_nul("a😀b", |s| s.to_vec()),
            [0x61, 0xD83D, 0xDE00, 0x62, 0]
        );
        assert_eq!(with_utf16_nul("z", |s| s[1]), 0);

        let long = "a".repeat(2000);
        let capped = with_utf16_nul(&long, |s| s.len());
        assert_eq!(capped, wire::MAX_OUTPUT_CHARS + 1);
        assert_eq!(with_utf16_nul(&long, |s| s[wire::MAX_OUTPUT_CHARS]), 0);
        assert_eq!(with_utf16_nul(&long, |s| s[0]), 0x61);

        // The scratch is cleared between calls: no tail from the longer string.
        assert_eq!(with_utf16_nul("hi", |s| s.to_vec()), [0x68, 0x69, 0]);
    }

    #[test]
    fn gates_follow_the_attached_state_and_marker_pointers_decode_only_when_open() {
        let mode = env_mode();
        let saved = (
            FLAGS.load(Ordering::Relaxed),
            ATTACHED.load(Ordering::Relaxed),
            CAPTURING.load(Ordering::Relaxed),
        );
        ATTACHED.store(false, Ordering::Relaxed);
        CAPTURING.store(false, Ordering::Relaxed);
        FLAGS.store(FLAG_UNINIT, Ordering::Relaxed);

        let detached = compute_flags(mode, false);
        let attached = compute_flags(mode, true);
        assert_eq!(
            flags(),
            detached,
            "the uninitialised flags refresh on first read"
        );
        assert!(!capturing());
        assert_eq!(forward_enabled(), detached & FLAG_FORWARD != 0);

        CAPTURING.store(true, Ordering::Relaxed);
        assert!(capturing());
        assert_eq!(refresh_flags(), attached);
        assert_eq!(flags(), attached);
        assert_eq!(forward_enabled(), attached & FLAG_FORWARD != 0);

        CAPTURING.store(false, Ordering::Relaxed);
        ATTACHED.store(false, Ordering::Relaxed);
        mark_attached();
        assert_eq!(flags(), attached);
        assert!(!capturing());
        assert_eq!(forward_enabled(), attached & FLAG_FORWARD != 0);

        // FLAG_DISABLED wins over the other bits in both gates.
        FLAGS.store(FLAG_DISABLED | FLAG_FORWARD | FLAG_LOG, Ordering::Relaxed);
        assert!(!enabled());
        assert!(!forward_enabled());

        // Disabled: the pointers are not touched (null is safe here).
        FLAGS.store(0, Ordering::Relaxed);
        assert_eq!(
            unsafe {
                decode_marker_ptr(EventKind::BeginEvent, METADATA_UNICODE, std::ptr::null(), 0)
            },
            None
        );
        assert_eq!(
            unsafe { decode_gpu_marker_ptr(wire::EVENT_BEGIN, std::ptr::null(), 0) },
            None
        );

        // Open: the payload decodes and the kind comes from the API entry point.
        FLAGS.store(FLAG_FORWARD, Ordering::Relaxed);
        let name: Vec<u16> = "Hello".encode_utf16().chain(Some(0)).collect();
        let bytes: Vec<u8> = name.iter().flat_map(|u| u.to_le_bytes()).collect();
        let ptr = bytes.as_ptr().cast();
        let len = bytes.len() as u32;
        let begin = unsafe { decode_marker_ptr(EventKind::BeginEvent, METADATA_UNICODE, ptr, len) }
            .unwrap();
        assert_eq!(begin.kind, EventKind::BeginEvent);
        assert_eq!(begin.name, "Hello");
        let set =
            unsafe { decode_marker_ptr(EventKind::SetMarker, METADATA_UNICODE, ptr, len) }.unwrap();
        assert_eq!(set.kind, EventKind::SetMarker);
        assert_eq!(set.name, "Hello");
        assert_eq!(
            unsafe {
                decode_marker_ptr(EventKind::SetMarker, METADATA_UNICODE, std::ptr::null(), 0)
            },
            None
        );
        let end = unsafe {
            decode_marker_ptr(EventKind::EndEvent, METADATA_UNICODE, std::ptr::null(), 0)
        }
        .unwrap();
        assert_eq!(end.kind, EventKind::EndEvent);
        assert_eq!(end.name, "");

        // An Xbox marker payload that does not read as a PIX3 blob (first byte 0).
        let wide: Vec<u16> = "Ā".encode_utf16().chain(Some(0)).collect();
        let wbytes: Vec<u8> = wide.iter().flat_map(|u| u.to_le_bytes()).collect();
        let (wptr, wlen) = (wbytes.as_ptr().cast(), wbytes.len() as u32);
        let gpu_begin = unsafe { decode_gpu_marker_ptr(wire::EVENT_BEGIN, wptr, wlen) }.unwrap();
        assert_eq!(gpu_begin.kind, EventKind::BeginEvent);
        assert_eq!(gpu_begin.name, "Ā");
        let gpu_mark = unsafe { decode_gpu_marker_ptr(wire::EVENT_MARKER, wptr, wlen) }.unwrap();
        assert_eq!(gpu_mark.kind, EventKind::SetMarker);
        assert_eq!(gpu_mark.name, "Ā");
        let gpu_end = unsafe { decode_gpu_marker_ptr(wire::EVENT_END, ptr, len) }.unwrap();
        assert_eq!(gpu_end.kind, EventKind::EndEvent);
        assert_eq!(gpu_end.name, "");
        assert_eq!(unsafe { decode_gpu_marker_ptr(0x03, ptr, len) }, None);
        assert_eq!(
            unsafe { decode_gpu_marker_ptr(wire::EVENT_MARKER, std::ptr::null(), 0) },
            None
        );

        // The logging paths run for each kind without changing the flags.
        let before = flags();
        log_marker("test", &begin);
        log_marker("test", &set);
        log_marker("test", &end);
        log_timing_marker("test", wire::EVENT_MARKER);
        assert_eq!(flags(), before);
        FLAGS.store(FLAG_LOG, Ordering::Relaxed);
        log_marker("test", &begin);
        log_marker("test", &set);
        log_marker("test", &end);
        log_timing_marker("test", wire::EVENT_MARKER);
        assert_eq!(flags(), FLAG_LOG);

        FLAGS.store(saved.0, Ordering::Relaxed);
        ATTACHED.store(saved.1, Ordering::Relaxed);
        CAPTURING.store(saved.2, Ordering::Relaxed);
    }
}
