//! Asynchronous DirectStorage file reads: Windows 11 kernel `IoRing`
//! (dynamically loaded from `kernelbase.dll`) with transparent
//! `FILE_FLAG_OVERLAPPED` fallback for Windows 10 and Wine/Proton.
//!
//! Opening archive handles with [`ASYNC_FILE_FLAGS`] (`FILE_FLAG_OVERLAPPED |
//! FILE_FLAG_RANDOM_ACCESS`) removes Windows NT's `FileObject->Lock`
//! serialization when multiple `dstorage` workers read the same archive
//! concurrently. On Windows 11, each worker submits reads through a
//! thread-local kernel `HIORING` (one syscall per read, no kernel Event
//! signaling); on Windows 10 or whenever kernel `IoRing` is unavailable,
//! each worker falls back to `ReadFile` + `GetOverlappedResult` with a
//! thread-local reusable manual-reset event.

#![allow(non_camel_case_types, clippy::upper_case_acronyms)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_HANDLE_EOF, ERROR_IO_PENDING, GetLastError, HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OVERLAPPED, FILE_FLAG_RANDOM_ACCESS, ReadFile,
};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE};

/// Flags passed to `CreateFileW` / `OpenOptionsExt::custom_flags` for
/// concurrent DirectStorage cache reads.
pub(super) const ASYNC_FILE_FLAGS: u32 = FILE_FLAG_OVERLAPPED | FILE_FLAG_RANDOM_ACCESS;

/// Flags passed to `CreateFileW` for DirectStorage archive handles: omits
/// `FILE_FLAG_RANDOM_ACCESS` by default so Windows OS sequential read-ahead
/// prefetches adjacent pages during area loads (set
/// `VICTORYX_DSTORAGE_RANDOM_ACCESS=1` to restore `FILE_FLAG_RANDOM_ACCESS`).
pub(super) fn archive_file_flags() -> u32 {
    static FLAGS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *FLAGS.get_or_init(|| {
        let random = std::env::var("VICTORYX_DSTORAGE_RANDOM_ACCESS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"));
        if random {
            tracing::info!("dstorage: archive handles use FILE_FLAG_RANDOM_ACCESS (VICTORYX_DSTORAGE_RANDOM_ACCESS=1)");
            FILE_FLAG_OVERLAPPED | FILE_FLAG_RANDOM_ACCESS
        } else {
            FILE_FLAG_OVERLAPPED
        }
    })
}

type HIORING = *mut c_void;
type HRESULT = i32;

const IORING_VERSION_1: u32 = 1;
const IORING_VERSION_3: u32 = 300;
const IORING_FEATURE_UM_EMULATION: u32 = 1;
const IORING_REF_RAW: u32 = 0;
const HRESULT_EOF: HRESULT = (0x8007_0000 | ERROR_HANDLE_EOF) as i32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IORING_CREATE_FLAGS {
    required: u32,
    advisory: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IORING_CAPABILITIES {
    max_version: u32,
    max_sq_size: u32,
    max_cq_size: u32,
    feature_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IORING_HANDLE_REF {
    kind: u32,
    handle: HANDLE,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IORING_BUFFER_REF {
    kind: u32,
    address: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IORING_CQE {
    user_data: usize,
    result_code: HRESULT,
    information: usize,
}

struct IoRingApi {
    query_caps: unsafe extern "system" fn(*mut IORING_CAPABILITIES) -> HRESULT,
    create: unsafe extern "system" fn(u32, IORING_CREATE_FLAGS, u32, u32, *mut HIORING) -> HRESULT,
    build_read: unsafe extern "system" fn(
        HIORING,
        IORING_HANDLE_REF,
        IORING_BUFFER_REF,
        u32,
        u64,
        usize,
        u32,
    ) -> HRESULT,
    submit: unsafe extern "system" fn(HIORING, u32, u32, *mut u32) -> HRESULT,
    pop: unsafe extern "system" fn(HIORING, *mut IORING_CQE) -> HRESULT,
    close: unsafe extern "system" fn(HIORING) -> HRESULT,
    version: u32,
}

// SAFETY: `IoRingApi` holds only process-wide function pointers from `kernelbase.dll`
// and an immutable version number.
unsafe impl Send for IoRingApi {}
unsafe impl Sync for IoRingApi {}

impl IoRingApi {
    fn get() -> Option<&'static Self> {
        static API: OnceLock<Option<IoRingApi>> = OnceLock::new();
        API.get_or_init(Self::load).as_ref()
    }

    fn load() -> Option<Self> {
        // SAFETY: `kernelbase.dll` is always loaded in Win32 processes; every
        // `GetProcAddress` signature matches `ioringapi.h` in Windows SDK 10.0.22621+.
        unsafe {
            let name: Vec<u16> = "kernelbase.dll\0".encode_utf16().collect();
            let module = GetModuleHandleW(name.as_ptr());
            if module.is_null() {
                return None;
            }
            macro_rules! sym {
                ($s:literal, $ty:ty) => {
                    match GetProcAddress(module, concat!($s, "\0").as_ptr()) {
                        Some(f) => std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(f),
                        None => return None,
                    }
                };
            }
            let api = Self {
                query_caps: sym!(
                    "QueryIoRingCapabilities",
                    unsafe extern "system" fn(*mut IORING_CAPABILITIES) -> HRESULT
                ),
                create: sym!(
                    "CreateIoRing",
                    unsafe extern "system" fn(u32, IORING_CREATE_FLAGS, u32, u32, *mut HIORING) -> HRESULT
                ),
                build_read: sym!(
                    "BuildIoRingReadFile",
                    unsafe extern "system" fn(
                        HIORING,
                        IORING_HANDLE_REF,
                        IORING_BUFFER_REF,
                        u32,
                        u64,
                        usize,
                        u32,
                    ) -> HRESULT
                ),
                submit: sym!(
                    "SubmitIoRing",
                    unsafe extern "system" fn(HIORING, u32, u32, *mut u32) -> HRESULT
                ),
                pop: sym!(
                    "PopIoRingCompletion",
                    unsafe extern "system" fn(HIORING, *mut IORING_CQE) -> HRESULT
                ),
                close: sym!("CloseIoRing", unsafe extern "system" fn(HIORING) -> HRESULT),
                version: IORING_VERSION_1,
            };
            let mut caps = IORING_CAPABILITIES::default();
            if (api.query_caps)(&mut caps) < 0 {
                return None;
            }
            // Refuse user-mode emulation: `FILE_FLAG_OVERLAPPED` beats emulated IoRing.
            if caps.max_version < IORING_VERSION_1
                || (caps.feature_flags & IORING_FEATURE_UM_EMULATION) != 0
            {
                return None;
            }
            let version = if caps.max_version >= IORING_VERSION_3 {
                IORING_VERSION_3
            } else {
                caps.max_version
            };
            tracing::debug!(
                version,
                max_sq = caps.max_sq_size,
                max_cq = caps.max_cq_size,
                "dstorage: kernel IoRing enabled"
            );
            Some(Self { version, ..api })
        }
    }
}

struct WorkerIo {
    ring: Option<(&'static IoRingApi, HIORING)>,
    ring_probed: bool,
    event: HANDLE,
}

impl WorkerIo {
    const fn new() -> Self {
        Self {
            ring: None,
            ring_probed: false,
            event: std::ptr::null_mut(),
        }
    }

    fn ensure_ring(&mut self) -> Option<(&'static IoRingApi, HIORING)> {
        if !self.ring_probed {
            self.ring_probed = true;
            if let Some(api) = IoRingApi::get() {
                let mut ring: HIORING = std::ptr::null_mut();
                // SAFETY: `api` was validated at load time; `ring` receives the handle on S_OK.
                let hr = unsafe {
                    (api.create)(api.version, IORING_CREATE_FLAGS::default(), 16, 16, &mut ring)
                };
                if hr >= 0 && !ring.is_null() {
                    self.ring = Some((api, ring));
                }
            }
        }
        self.ring
    }

    fn ensure_event(&mut self) -> std::io::Result<HANDLE> {
        if self.event.is_null() {
            // SAFETY: anonymous manual-reset, initially non-signaled event owned by this thread.
            let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if ev.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            self.event = ev;
        }
        Ok(self.event)
    }

    fn read_exact_at(&mut self, handle: HANDLE, out: &mut [u8], offset: u64) -> std::io::Result<()> {
        if out.is_empty() {
            return Ok(());
        }
        if let Some((api, ring)) = self.ensure_ring() {
            match read_ioring_exact(api, ring, handle, out, offset) {
                Ok(()) => return Ok(()),
                Err(IoRingFailure::Io(err)) => return Err(err),
                Err(IoRingFailure::Fallback) => {
                    // Fall through to `FILE_FLAG_OVERLAPPED` for this read (e.g. non-IoRing handle).
                }
            }
        }
        let event = self.ensure_event()?;
        read_overlapped_exact(handle, event, out, offset)
    }
}

impl Drop for WorkerIo {
    fn drop(&mut self) {
        if let Some((api, ring)) = self.ring.take() {
            // SAFETY: `ring` was created by `CreateIoRing` and is owned solely by this thread.
            unsafe {
                let _ = (api.close)(ring);
            }
        }
        if !self.event.is_null() {
            // SAFETY: `event` was created by `CreateEventW` and is owned solely by this thread.
            unsafe {
                CloseHandle(self.event);
            }
            self.event = std::ptr::null_mut();
        }
    }
}

thread_local! {
    static WORKER_IO: RefCell<WorkerIo> = const { RefCell::new(WorkerIo::new()) };
}

enum IoRingFailure {
    Io(std::io::Error),
    Fallback,
}

fn error_from_hresult(hr: HRESULT) -> std::io::Error {
    let raw = hr as u32;
    if (raw & 0xFFFF_0000) == 0x8007_0000 {
        std::io::Error::from_raw_os_error((raw & 0xFFFF) as i32)
    } else {
        std::io::Error::other(format!("IoRing HRESULT {raw:#010x}"))
    }
}

fn read_ioring_exact(
    api: &IoRingApi,
    ring: HIORING,
    handle: HANDLE,
    out: &mut [u8],
    offset: u64,
) -> Result<(), IoRingFailure> {
    let mut done = 0usize;
    while done < out.len() {
        let want = (out.len() - done).min(u32::MAX as usize) as u32;
        let at = offset + done as u64;
        // SAFETY: `handle` is open for the duration of this call; `out[done..done+want]`
        // stays pinned and valid until `SubmitIoRing(..., wait = 1)` + `PopIoRingCompletion` return.
        let build_hr = unsafe {
            (api.build_read)(
                ring,
                IORING_HANDLE_REF {
                    kind: IORING_REF_RAW,
                    handle,
                },
                IORING_BUFFER_REF {
                    kind: IORING_REF_RAW,
                    address: out.as_mut_ptr().add(done).cast(),
                },
                want,
                at,
                0,
                0,
            )
        };
        if build_hr < 0 {
            return Err(if done == 0 {
                IoRingFailure::Fallback
            } else {
                IoRingFailure::Io(error_from_hresult(build_hr))
            });
        }
        let mut submitted = 0u32;
        // SAFETY: waits until our 1 submitted operation has completed before returning.
        let sub_hr = unsafe { (api.submit)(ring, 1, INFINITE, &mut submitted) };
        if sub_hr < 0 {
            return Err(if done == 0 {
                IoRingFailure::Fallback
            } else {
                IoRingFailure::Io(error_from_hresult(sub_hr))
            });
        }
        let mut cqe = IORING_CQE::default();
        // SAFETY: `SubmitIoRing` waited for 1 completion, so a CQE is ready to pop.
        let pop_hr = unsafe { (api.pop)(ring, &mut cqe) };
        if pop_hr != 0 {
            return Err(IoRingFailure::Io(error_from_hresult(pop_hr)));
        }
        if cqe.result_code == HRESULT_EOF {
            return Err(IoRingFailure::Io(std::io::Error::from_raw_os_error(
                ERROR_HANDLE_EOF as i32,
            )));
        }
        if cqe.result_code < 0 {
            return Err(IoRingFailure::Io(error_from_hresult(cqe.result_code)));
        }
        if cqe.information == 0 {
            return Err(IoRingFailure::Io(std::io::Error::from_raw_os_error(
                ERROR_HANDLE_EOF as i32,
            )));
        }
        done += cqe.information;
    }
    Ok(())
}

fn read_overlapped_exact(
    handle: HANDLE,
    event: HANDLE,
    out: &mut [u8],
    offset: u64,
) -> std::io::Result<()> {
    let mut done = 0usize;
    while done < out.len() {
        let want = (out.len() - done).min(u32::MAX as usize) as u32;
        let at = offset + done as u64;
        // SAFETY: `OVERLAPPED` is a plain Win32 POD struct; `ReadFile` resets `hEvent`
        // before starting async I/O and `GetOverlappedResult(..., TRUE)` waits for
        // completion before `ov` or `out` goes out of scope.
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.Anonymous.Anonymous.Offset = at as u32;
        ov.Anonymous.Anonymous.OffsetHigh = (at >> 32) as u32;
        ov.hEvent = event;
        let mut got = 0u32;
        let ok = unsafe { ReadFile(handle, out.as_mut_ptr().add(done), want, &mut got, &mut ov) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_IO_PENDING {
                let wait_ok = unsafe { GetOverlappedResult(handle, &ov, &mut got, 1) };
                if wait_ok == 0 {
                    let err2 = unsafe { GetLastError() };
                    return Err(std::io::Error::from_raw_os_error(err2 as i32));
                }
            } else {
                return Err(std::io::Error::from_raw_os_error(err as i32));
            }
        }
        if got == 0 {
            return Err(std::io::Error::from_raw_os_error(ERROR_HANDLE_EOF as i32));
        }
        done += got as usize;
    }
    Ok(())
}

/// Reads exactly `out.len()` bytes from `file` starting at `offset` using the
/// current thread's async I/O backend (`IoRing` on Windows 11, `OVERLAPPED` on
/// Windows 10). Returns `ERROR_HANDLE_EOF` if the file ends early.
pub(super) fn read_exact_at(
    file: &std::fs::File,
    out: &mut [u8],
    offset: u64,
) -> std::io::Result<()> {
    let handle = file.as_raw_handle() as HANDLE;
    WORKER_IO.with(|cell| cell.borrow_mut().read_exact_at(handle, out, offset))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::windows::fs::{FileExt, OpenOptionsExt};
    use std::os::windows::io::FromRawHandle;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_NO_BUFFERING, FILE_SHARE_READ, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::{
        CreateIoCompletionPort, GetQueuedCompletionStatusEx, OVERLAPPED_ENTRY,
    };

    fn temp_test_file(name: &str, data: &[u8]) -> (std::path::PathBuf, std::fs::File) {
        let dir = std::env::temp_dir().join("revive-dstorage-io-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}-{name}", std::process::id()));
        std::fs::write(&path, data).unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(ASYNC_FILE_FLAGS)
            .open(&path)
            .unwrap();
        (path, file)
    }

    #[test]
    fn async_read_exact_and_eof_both_backends() {
        let payload: Vec<u8> = (0..131_072u32).map(|i| (i.wrapping_mul(31) ^ (i >> 7)) as u8).collect();
        let (path, file) = temp_test_file("exact.bin", &payload);

        // 1. Default backend (IoRing on Win11, OVERLAPPED on Win10)
        let mut buf = vec![0u8; 4096];
        read_exact_at(&file, &mut buf, 12_345).unwrap();
        assert_eq!(buf, &payload[12_345..12_345 + 4096]);

        // Zero-length read is a no-op
        read_exact_at(&file, &mut [], 0).unwrap();

        // Reading past EOF returns ERROR_HANDLE_EOF
        let mut past = vec![0u8; 4096];
        let err = read_exact_at(&file, &mut past, payload.len() as u64 - 1024).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(ERROR_HANDLE_EOF as i32));

        // 2. Explicit OVERLAPPED fallback path
        let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!ev.is_null());
        let mut ov_buf = vec![0u8; 8192];
        read_overlapped_exact(file.as_raw_handle() as HANDLE, ev, &mut ov_buf, 50_000).unwrap();
        assert_eq!(ov_buf, &payload[50_000..50_000 + 8192]);
        let ov_err = read_overlapped_exact(
            file.as_raw_handle() as HANDLE,
            ev,
            &mut past,
            payload.len() as u64 - 1024,
        )
        .unwrap_err();
        assert_eq!(ov_err.raw_os_error(), Some(ERROR_HANDLE_EOF as i32));
        unsafe { CloseHandle(ev) };

        drop(file);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn concurrent_shared_handle_reads_match_data() {
        let payload: Vec<u8> = (0..(1 << 20)).map(|i| ((i * 73 + 19) & 0xFF) as u8).collect();
        let (path, file) = temp_test_file("concurrent.bin", &payload);
        let file = Arc::new(file);
        let payload = Arc::new(payload);

        std::thread::scope(|s| {
            for t in 0..8usize {
                let file = Arc::clone(&file);
                let payload = Arc::clone(&payload);
                s.spawn(move || {
                    let mut buf = vec![0u8; 4096];
                    for step in 0..64usize {
                        let off = ((t * 97 + step * 15_401) % (payload.len() - buf.len())) as usize;
                        read_exact_at(&file, &mut buf, off as u64).unwrap();
                        assert_eq!(buf, &payload[off..off + buf.len()]);
                    }
                });
            }
        });

        drop(file);
        let _ = std::fs::remove_file(&path);
    }

    fn wide_path(path: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    fn open_raw(path: &Path, flags: u32) -> HANDLE {
        let w = wide_path(path);
        let h = unsafe {
            CreateFileW(
                w.as_ptr(),
                0x8000_0000,
                FILE_SHARE_READ,
                std::ptr::null(),
                OPEN_EXISTING,
                flags,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(h, INVALID_HANDLE_VALUE, "CreateFileW failed: {}", std::io::Error::last_os_error());
        h
    }

    struct AlignedBuf {
        ptr: *mut u8,
        layout: std::alloc::Layout,
    }

    impl AlignedBuf {
        fn new(size: usize) -> Self {
            let layout = std::alloc::Layout::from_size_align(size, 4096).unwrap();
            let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
            assert!(!ptr.is_null());
            Self { ptr, layout }
        }
        fn as_mut_slice(&mut self) -> &mut [u8] {
            unsafe { std::slice::from_raw_parts_mut(self.ptr, self.layout.size()) }
        }
    }

    impl Drop for AlignedBuf {
        fn drop(&mut self) {
            unsafe { std::alloc::dealloc(self.ptr, self.layout) };
        }
    }

    unsafe impl Send for AlignedBuf {}

    fn gen_offsets(file_size: u64, chunk: usize, count: usize) -> Vec<u64> {
        let max_slot = (file_size / chunk as u64) as usize;
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        (0..count)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                ((state as usize) % max_slot) as u64 * chunk as u64
            })
            .collect()
    }

    fn run_suite(label: &str, path: &Path, extra_flags: u32, chunk: usize, count: usize, workers: usize) {
        let file_size = std::fs::metadata(path).unwrap().len();
        let offsets = Arc::new(gen_offsets(file_size, chunk, count));
        let total_mb = (chunk * count) as f64 / (1024.0 * 1024.0);
        println!("\n=== {label}: {count} x {} KiB ({total_mb:.0} MiB), {workers} workers ===", chunk / 1024);

        // 1. Sync shared handle (previous dstorage.rs baseline)
        {
            let h = open_raw(path, extra_flags);
            let file = Arc::new(unsafe { std::fs::File::from_raw_handle(h) });
            let next = Arc::new(AtomicUsize::new(0));
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..workers {
                    let file = Arc::clone(&file);
                    let offsets = Arc::clone(&offsets);
                    let next = Arc::clone(&next);
                    s.spawn(move || {
                        let mut buf = AlignedBuf::new(chunk);
                        let mut acc = 0u64;
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            if i >= offsets.len() {
                                break;
                            }
                            let slice = buf.as_mut_slice();
                            let n = file.seek_read(slice, offsets[i]).unwrap();
                            acc = acc.wrapping_add(slice[0] as u64 + n as u64);
                        }
                        std::hint::black_box(acc);
                    });
                }
            });
            let dt = t0.elapsed();
            println!(
                "  1. Sync shared handle (baseline)      : {:7.2} ms  ({:7.1} MB/s)",
                dt.as_secs_f64() * 1000.0,
                total_mb / dt.as_secs_f64()
            );
        }

        // 2. OVERLAPPED shared handle (Win10+11 fallback path)
        {
            let h = open_raw(path, extra_flags | FILE_FLAG_OVERLAPPED);
            let file = Arc::new(unsafe { std::fs::File::from_raw_handle(h) });
            let next = Arc::new(AtomicUsize::new(0));
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..workers {
                    let file = Arc::clone(&file);
                    let offsets = Arc::clone(&offsets);
                    let next = Arc::clone(&next);
                    s.spawn(move || {
                        let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
                        assert!(!ev.is_null());
                        let raw = file.as_raw_handle() as HANDLE;
                        let mut buf = AlignedBuf::new(chunk);
                        let mut acc = 0u64;
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            if i >= offsets.len() {
                                break;
                            }
                            let slice = buf.as_mut_slice();
                            read_overlapped_exact(raw, ev, slice, offsets[i]).unwrap();
                            acc = acc.wrapping_add(slice[0] as u64);
                        }
                        unsafe { CloseHandle(ev) };
                        std::hint::black_box(acc);
                    });
                }
            });
            let dt = t0.elapsed();
            println!(
                "  2. OVERLAPPED shared (per-worker ev)  : {:7.2} ms  ({:7.1} MB/s)",
                dt.as_secs_f64() * 1000.0,
                total_mb / dt.as_secs_f64()
            );
        }

        // 3. Production `read_exact_at` (Win11 IoRing per-worker, Win10 OVERLAPPED fallback)
        {
            let h = open_raw(path, extra_flags | FILE_FLAG_OVERLAPPED);
            let file = Arc::new(unsafe { std::fs::File::from_raw_handle(h) });
            let next = Arc::new(AtomicUsize::new(0));
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..workers {
                    let file = Arc::clone(&file);
                    let offsets = Arc::clone(&offsets);
                    let next = Arc::clone(&next);
                    s.spawn(move || {
                        let mut buf = AlignedBuf::new(chunk);
                        let mut acc = 0u64;
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            if i >= offsets.len() {
                                break;
                            }
                            let slice = buf.as_mut_slice();
                            read_exact_at(&file, slice, offsets[i]).unwrap();
                            acc = acc.wrapping_add(slice[0] as u64);
                        }
                        std::hint::black_box(acc);
                    });
                }
            });
            let dt = t0.elapsed();
            println!(
                "  3. Production read_exact_at (IoRing)  : {:7.2} ms  ({:7.1} MB/s)",
                dt.as_secs_f64() * 1000.0,
                total_mb / dt.as_secs_f64()
            );
        }

        // 4. IOCP batched (QD=32) reference
        {
            const QD: usize = 32;
            let h = open_raw(path, extra_flags | FILE_FLAG_OVERLAPPED);
            let file = unsafe { std::fs::File::from_raw_handle(h) };
            let iocp = unsafe {
                CreateIoCompletionPort(file.as_raw_handle() as HANDLE, std::ptr::null_mut(), 0, 1)
            };
            assert!(!iocp.is_null());
            let mut bufs: Vec<AlignedBuf> = (0..QD).map(|_| AlignedBuf::new(chunk)).collect();
            let mut ovs: Box<[OVERLAPPED]> = (0..QD).map(|_| unsafe { std::mem::zeroed() }).collect();
            let mut entries: [OVERLAPPED_ENTRY; QD] = unsafe { std::mem::zeroed() };
            let mut in_flight = 0usize;
            let mut submitted = 0usize;
            let mut free_slots: Vec<usize> = (0..QD).collect();
            let mut acc = 0u64;
            let t0 = Instant::now();
            while submitted < offsets.len() || in_flight > 0 {
                while submitted < offsets.len() && !free_slots.is_empty() {
                    let slot = free_slots.pop().unwrap();
                    let off = offsets[submitted];
                    submitted += 1;
                    ovs[slot] = unsafe { std::mem::zeroed() };
                    ovs[slot].Anonymous.Anonymous.Offset = off as u32;
                    ovs[slot].Anonymous.Anonymous.OffsetHigh = (off >> 32) as u32;
                    let ok = unsafe {
                        ReadFile(
                            file.as_raw_handle() as HANDLE,
                            bufs[slot].ptr,
                            chunk as u32,
                            std::ptr::null_mut(),
                            &mut ovs[slot],
                        )
                    };
                    if ok == 0 {
                        assert_eq!(unsafe { GetLastError() }, ERROR_IO_PENDING);
                    }
                    in_flight += 1;
                }
                if in_flight > 0 {
                    let mut got = 0u32;
                    let ok = unsafe {
                        GetQueuedCompletionStatusEx(iocp, entries.as_mut_ptr(), QD as u32, &mut got, INFINITE, 0)
                    };
                    assert_ne!(ok, 0);
                    for e in &entries[..got as usize] {
                        let base = ovs.as_ptr() as usize;
                        let slot = (e.lpOverlapped as usize - base) / size_of::<OVERLAPPED>();
                        acc = acc.wrapping_add(bufs[slot].as_mut_slice()[0] as u64);
                        free_slots.push(slot);
                        in_flight -= 1;
                    }
                }
            }
            let dt = t0.elapsed();
            std::hint::black_box(acc);
            unsafe { CloseHandle(iocp) };
            println!(
                "  4. IOCP batched (QD=32, 1 pump)       : {:7.2} ms  ({:7.1} MB/s)",
                dt.as_secs_f64() * 1000.0,
                total_mb / dt.as_secs_f64()
            );
        }
    }

    #[test]
    #[ignore]
    fn benchmark_dstorage_io_backends() {
        let dir = std::env::temp_dir().join("revive-io-bench");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("archive-256m.bin");
        const FILE_BYTES: usize = 256 << 20;
        if std::fs::metadata(&path).ok().is_none_or(|m| m.len() != FILE_BYTES as u64) {
            let mut f = std::fs::File::create(&path).unwrap();
            let block = vec![0x5Au8; 4 << 20];
            for _ in 0..(FILE_BYTES / block.len()) {
                f.write_all(&block).unwrap();
            }
            f.sync_all().unwrap();
        }
        let workers = 8;
        run_suite("OS-CACHED (64 KiB random)", &path, FILE_FLAG_RANDOM_ACCESS, 64 << 10, 4096, workers);
        run_suite("OS-CACHED (512 KiB random)", &path, FILE_FLAG_RANDOM_ACCESS, 512 << 10, 512, workers);
        run_suite("NVME DIRECT (64 KiB random)", &path, FILE_FLAG_NO_BUFFERING | FILE_FLAG_RANDOM_ACCESS, 64 << 10, 2048, workers);
        run_suite("NVME DIRECT (512 KiB random)", &path, FILE_FLAG_NO_BUFFERING | FILE_FLAG_RANDOM_ACCESS, 512 << 10, 512, workers);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }
}
