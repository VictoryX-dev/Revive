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
use std::ops::Deref;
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
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE};

/// Per-worker pre-committed `IoRing`-registered buffer size (8 MiB, matching
/// `dstorage::SCRATCH_RETAIN_MAX`).
pub(super) const REGISTERED_BUF_BYTES: usize = 8 * 1024 * 1024;

/// `VICTORYX_DSTORAGE_IORING_REG` (default on; `=0` disables): registers one
/// page-aligned 8 MiB `VirtualAlloc` buffer per worker `HIORING` via
/// `BuildIoRingRegisterBuffers` so reads `<= 8 MiB` use `IORING_REF_REGISTERED`
/// without per-read kernel `MmProbeAndLockPages` MDL setup/teardown or
/// `READ_SCRATCH` heap allocation.
fn ioring_registered_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on_unless_off("VICTORYX_DSTORAGE_IORING_REG");
        if on {
            tracing::debug!(
                bytes = REGISTERED_BUF_BYTES,
                "dstorage: per-worker registered IoRing buffer enabled (VICTORYX_DSTORAGE_IORING_REG)"
            );
        }
        on
    })
}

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
const IORING_REF_RAW: i32 = 0;
const IORING_REF_REGISTERED: i32 = 1;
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
    kind: i32,
    handle: HANDLE,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IORING_BUFFER_INFO {
    address: *mut c_void,
    length: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IORING_REGISTERED_BUFFER {
    buffer_index: u32,
    offset: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union IORING_BUFFER_REF_UNION {
    address: *mut c_void,
    index_and_offset: IORING_REGISTERED_BUFFER,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IORING_BUFFER_REF {
    kind: i32,
    buffer: IORING_BUFFER_REF_UNION,
}

impl IORING_BUFFER_REF {
    #[inline]
    fn raw(address: *mut c_void) -> Self {
        Self {
            kind: IORING_REF_RAW,
            buffer: IORING_BUFFER_REF_UNION { address },
        }
    }

    #[inline]
    fn registered(buffer_index: u32, offset: u32) -> Self {
        Self {
            kind: IORING_REF_REGISTERED,
            buffer: IORING_BUFFER_REF_UNION {
                index_and_offset: IORING_REGISTERED_BUFFER {
                    buffer_index,
                    offset,
                },
            },
        }
    }
}

// Compile-time ABI verification against `windows-sys` (`ioringapi.h` / `ntioring_x.h`).
const _: () = {
    use windows_sys::Win32::Storage::FileSystem as ws;
    assert!(ws::IORING_REF_RAW == IORING_REF_RAW);
    assert!(ws::IORING_REF_REGISTERED == IORING_REF_REGISTERED);

    assert!(size_of::<IORING_HANDLE_REF>() == 16);
    assert!(align_of::<IORING_HANDLE_REF>() == 8);
    assert!(size_of::<IORING_HANDLE_REF>() == size_of::<ws::IORING_HANDLE_REF>());
    assert!(align_of::<IORING_HANDLE_REF>() == align_of::<ws::IORING_HANDLE_REF>());
    assert!(
        std::mem::offset_of!(IORING_HANDLE_REF, kind)
            == std::mem::offset_of!(ws::IORING_HANDLE_REF, Kind)
    );
    assert!(
        std::mem::offset_of!(IORING_HANDLE_REF, handle)
            == std::mem::offset_of!(ws::IORING_HANDLE_REF, Handle)
    );

    assert!(size_of::<IORING_BUFFER_INFO>() == 16);
    assert!(align_of::<IORING_BUFFER_INFO>() == 8);
    assert!(size_of::<IORING_BUFFER_INFO>() == size_of::<ws::IORING_BUFFER_INFO>());
    assert!(align_of::<IORING_BUFFER_INFO>() == align_of::<ws::IORING_BUFFER_INFO>());
    assert!(
        std::mem::offset_of!(IORING_BUFFER_INFO, address)
            == std::mem::offset_of!(ws::IORING_BUFFER_INFO, Address)
    );
    assert!(
        std::mem::offset_of!(IORING_BUFFER_INFO, length)
            == std::mem::offset_of!(ws::IORING_BUFFER_INFO, Length)
    );

    assert!(size_of::<IORING_REGISTERED_BUFFER>() == 8);
    assert!(align_of::<IORING_REGISTERED_BUFFER>() == 4);
    assert!(size_of::<IORING_REGISTERED_BUFFER>() == size_of::<ws::IORING_REGISTERED_BUFFER>());
    assert!(align_of::<IORING_REGISTERED_BUFFER>() == align_of::<ws::IORING_REGISTERED_BUFFER>());
    assert!(
        std::mem::offset_of!(IORING_REGISTERED_BUFFER, buffer_index)
            == std::mem::offset_of!(ws::IORING_REGISTERED_BUFFER, BufferIndex)
    );
    assert!(
        std::mem::offset_of!(IORING_REGISTERED_BUFFER, offset)
            == std::mem::offset_of!(ws::IORING_REGISTERED_BUFFER, Offset)
    );

    assert!(size_of::<IORING_BUFFER_REF>() == 16);
    assert!(align_of::<IORING_BUFFER_REF>() == 8);
    assert!(size_of::<IORING_BUFFER_REF>() == size_of::<ws::IORING_BUFFER_REF>());
    assert!(align_of::<IORING_BUFFER_REF>() == align_of::<ws::IORING_BUFFER_REF>());
    assert!(
        std::mem::offset_of!(IORING_BUFFER_REF, kind)
            == std::mem::offset_of!(ws::IORING_BUFFER_REF, Kind)
    );
    assert!(
        std::mem::offset_of!(IORING_BUFFER_REF, buffer)
            == std::mem::offset_of!(ws::IORING_BUFFER_REF, Buffer)
    );
};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IORING_CQE {
    user_data: usize,
    result_code: HRESULT,
    information: usize,
}

type BuildRegisterBuffersFn =
    unsafe extern "system" fn(HIORING, u32, *const IORING_BUFFER_INFO, usize) -> HRESULT;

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
    build_register_buffers: Option<BuildRegisterBuffersFn>,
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
                build_register_buffers: GetProcAddress(
                    module,
                    c"BuildIoRingRegisterBuffers".as_ptr().cast(),
                )
                .map(|f| {
                    std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        BuildRegisterBuffersFn,
                    >(f)
                }),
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
    reg_buf: *mut u8,
    reg_probed: bool,
    registered: bool,
    reg_in_use: bool,
    event: HANDLE,
}

impl WorkerIo {
    const fn new() -> Self {
        Self {
            ring: None,
            ring_probed: false,
            reg_buf: std::ptr::null_mut(),
            reg_probed: false,
            registered: false,
            reg_in_use: false,
            event: std::ptr::null_mut(),
        }
    }

    fn create_ring(api: &'static IoRingApi) -> Option<HIORING> {
        let mut ring: HIORING = std::ptr::null_mut();
        // SAFETY: `api` was validated at load time; `ring` receives the handle on S_OK.
        let hr =
            unsafe { (api.create)(api.version, IORING_CREATE_FLAGS::default(), 16, 16, &mut ring) };
        (hr >= 0 && !ring.is_null()).then_some(ring)
    }

    fn ensure_ring(&mut self) -> Option<(&'static IoRingApi, HIORING)> {
        if !self.ring_probed {
            self.ring_probed = true;
            if let Some(api) = IoRingApi::get()
                && let Some(ring) = Self::create_ring(api)
            {
                self.ring = Some((api, ring));
            }
        }
        self.ring
    }

    fn ensure_registered_ring(&mut self) -> Option<(&'static IoRingApi, HIORING, *mut u8)> {
        let (api, ring) = self.ensure_ring()?;
        if !self.reg_probed {
            self.reg_probed = true;
            if ioring_registered_enabled()
                && let Some(build_reg) = api.build_register_buffers
            {
                // SAFETY: allocates a private page-aligned 8 MiB RW region for this worker thread.
                let ptr = unsafe {
                    VirtualAlloc(
                        std::ptr::null(),
                        REGISTERED_BUF_BYTES,
                        MEM_COMMIT | MEM_RESERVE,
                        PAGE_READWRITE,
                    )
                };
                if !ptr.is_null() {
                    let info = IORING_BUFFER_INFO {
                        address: ptr,
                        length: REGISTERED_BUF_BYTES as u32,
                    };
                    // SAFETY: `info` remains valid on the stack until `SubmitIoRing` and
                    // `PopIoRingCompletion` complete below (`ntioring_x.h` contract).
                    let build_hr = unsafe { build_reg(ring, 1, &info, 0) };
                    if build_hr < 0 {
                        tracing::debug!(
                            hr = format_args!("{:#010x}", build_hr as u32),
                            "dstorage: BuildIoRingRegisterBuffers refused; falling back to IORING_REF_RAW"
                        );
                        // SAFETY: SQ was untouched, so the kernel never saw `ptr`.
                        unsafe {
                            let _ = VirtualFree(ptr, 0, MEM_RELEASE);
                        }
                    } else {
                        let mut submitted = 0u32;
                        // SAFETY: waits for the single registration SQE to complete.
                        let sub_hr = unsafe { (api.submit)(ring, 1, INFINITE, &mut submitted) };
                        if sub_hr >= 0 {
                            let mut cqe = IORING_CQE::default();
                            // SAFETY: `SubmitIoRing` waited for 1 completion.
                            let pop_hr = unsafe { (api.pop)(ring, &mut cqe) };
                            if pop_hr == 0 && cqe.result_code >= 0 {
                                self.reg_buf = ptr.cast::<u8>();
                                self.registered = true;
                            } else if pop_hr == 0 {
                                tracing::debug!(
                                    hr = format_args!("{:#010x}", cqe.result_code as u32),
                                    "dstorage: IoRing buffer registration CQE failed; falling back to IORING_REF_RAW"
                                );
                                // SAFETY: kernel completed the SQE with failure; `ptr` is not pinned.
                                unsafe {
                                    let _ = VirtualFree(ptr, 0, MEM_RELEASE);
                                }
                            } else {
                                // Close the ring before releasing `ptr`, then recreate an unregistered ring.
                                unsafe {
                                    let _ = (api.close)(ring);
                                    let _ = VirtualFree(ptr, 0, MEM_RELEASE);
                                }
                                self.ring = Self::create_ring(api).map(|fresh| (api, fresh));
                            }
                        } else {
                            tracing::debug!(
                                hr = format_args!("{:#010x}", sub_hr as u32),
                                "dstorage: SubmitIoRing for buffer registration failed; falling back to IORING_REF_RAW"
                            );
                            // Close the ring before releasing `ptr`, then recreate an unregistered ring.
                            unsafe {
                                let _ = (api.close)(ring);
                                let _ = VirtualFree(ptr, 0, MEM_RELEASE);
                            }
                            self.ring = Self::create_ring(api).map(|fresh| (api, fresh));
                        }
                    }
                }
            }
        }
        let (api, ring) = self.ring?;
        (self.registered && !self.reg_buf.is_null()).then_some((api, ring, self.reg_buf))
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
            // Must close `ring` BEFORE `VirtualFree` releases the registered buffer's pages.
            unsafe {
                let _ = (api.close)(ring);
            }
        }
        if !self.reg_buf.is_null() {
            // SAFETY: `reg_buf` was allocated with `VirtualAlloc(..., MEM_COMMIT | MEM_RESERVE, ...)`
            // and `CloseIoRing` above has already released any kernel MDL pins on it.
            unsafe {
                let _ = VirtualFree(self.reg_buf.cast(), 0, MEM_RELEASE);
            }
            self.reg_buf = std::ptr::null_mut();
            self.registered = false;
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

/// Thread-bound zero-copy view of bytes read directly into the current worker's
/// `IoRing`-registered 8 MiB buffer (`!Send`, `!Sync`). Marks the buffer idle
/// again when dropped so nested or subsequent reads never alias it.
pub(super) struct RegisteredSlice {
    ptr: *const u8,
    len: usize,
}

impl Deref for RegisteredSlice {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr` points to the current thread's `WorkerIo::reg_buf`
        // (`REGISTERED_BUF_BYTES >= len`), exclusively leased via `reg_in_use = true`
        // until `Drop`, and `WorkerIo::reg_buf` lives until TLS teardown.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for RegisteredSlice {
    fn drop(&mut self) {
        let _ = WORKER_IO.try_with(|cell| {
            if let Ok(mut worker) = cell.try_borrow_mut() {
                worker.reg_in_use = false;
            }
        });
    }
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

fn submit_and_pop_read(api: &IoRingApi, ring: HIORING, done: usize) -> Result<usize, IoRingFailure> {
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
    Ok(cqe.information)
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
                IORING_BUFFER_REF::raw(out.as_mut_ptr().add(done).cast()),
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
        let got = submit_and_pop_read(api, ring, done)?;
        done = (done + got).min(out.len());
    }
    Ok(())
}

fn read_ioring_registered_chunked(
    api: &IoRingApi,
    ring: HIORING,
    handle: HANDLE,
    len: usize,
    offset: u64,
    max_chunk: usize,
) -> Result<(), IoRingFailure> {
    debug_assert!(len <= REGISTERED_BUF_BYTES);
    let step = max_chunk.clamp(1, REGISTERED_BUF_BYTES);
    let mut done = 0usize;
    while done < len {
        let want = (len - done).min(step) as u32;
        let at = offset + done as u64;
        // SAFETY: `handle` is open for the duration of this call; buffer index 0
        // was registered with `REGISTERED_BUF_BYTES >= done + want as usize` bytes,
        // and `Offset: done as u32` advances on any partial read.
        let build_hr = unsafe {
            (api.build_read)(
                ring,
                IORING_HANDLE_REF {
                    kind: IORING_REF_RAW,
                    handle,
                },
                IORING_BUFFER_REF::registered(0, done as u32),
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
        let got = submit_and_pop_read(api, ring, done)?;
        done = (done + got).min(len);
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

/// Reads `len` bytes (`<= REGISTERED_BUF_BYTES`) from `file` starting at `offset`
/// directly into the current worker thread's pre-registered `IoRing` buffer,
/// returning `Ok(None)` when `len > REGISTERED_BUF_BYTES`, when the registered
/// buffer is already leased on this thread, or when registered `IoRing` is
/// unavailable/disabled so the caller falls back seamlessly.
pub(super) fn try_read_registered_at(
    file: &std::fs::File,
    len: usize,
    offset: u64,
) -> std::io::Result<Option<RegisteredSlice>> {
    try_read_registered_chunked(file, len, offset, REGISTERED_BUF_BYTES)
}

fn try_read_registered_chunked(
    file: &std::fs::File,
    len: usize,
    offset: u64,
    max_chunk: usize,
) -> std::io::Result<Option<RegisteredSlice>> {
    if len > REGISTERED_BUF_BYTES {
        return Ok(None);
    }
    let handle = file.as_raw_handle() as HANDLE;
    WORKER_IO.with(|cell| {
        let mut worker = cell.borrow_mut();
        if worker.reg_in_use {
            return Ok(None);
        }
        let Some((api, ring, reg_buf)) = worker.ensure_registered_ring() else {
            return Ok(None);
        };
        if len > 0 {
            match read_ioring_registered_chunked(api, ring, handle, len, offset, max_chunk) {
                Ok(()) => {}
                Err(IoRingFailure::Io(err)) => return Err(err),
                Err(IoRingFailure::Fallback) => return Ok(None),
            }
        }
        worker.reg_in_use = true;
        Ok(Some(RegisteredSlice {
            ptr: reg_buf.cast_const(),
            len,
        }))
    })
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
pub(super) fn is_registered_on_current_thread() -> bool {
    WORKER_IO.with(|cell| cell.borrow_mut().ensure_registered_ring().is_some())
}

#[cfg(test)]
fn with_read_at<R>(
    file: &std::fs::File,
    offset: u64,
    len: usize,
    f: impl FnOnce(&[u8]) -> R,
) -> std::io::Result<R> {
    if let Some(slice) = try_read_registered_at(file, len, offset)? {
        return Ok(f(&slice));
    }
    let mut fallback = vec![0u8; len];
    read_exact_at(file, &mut fallback, offset)?;
    Ok(f(&fallback))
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

    #[test]
    fn registered_ioring_reads_partial_offsets_oversized_fallback_and_8_threads() {
        // 9 MiB fixture (> REGISTERED_BUF_BYTES = 8 MiB) so we test up to 8 MiB
        // registered reads, partial-chunk `Offset` advancement, EOF, and > 8 MiB fallback.
        const TOTAL: usize = REGISTERED_BUF_BYTES + (1 << 20);
        let payload: Vec<u8> = (0..TOTAL)
            .map(|i| ((i.wrapping_mul(131) ^ (i >> 9) ^ (i >> 17)) & 0xFF) as u8)
            .collect();
        let (path, file) = temp_test_file("registered-ioring.pak", &payload);

        let expect_registered = IoRingApi::get()
            .is_some_and(|api| api.build_register_buffers.is_some() && ioring_registered_enabled());

        // 1. Unaligned offset + length read directly into registered buffer.
        let reg = try_read_registered_at(&file, 65_537, 17_777).unwrap();
        if expect_registered {
            let slice = reg.expect("Win11 IoRing must register 8 MiB worker buffer");
            assert_eq!(&*slice, &payload[17_777..17_777 + 65_537]);
            // While `slice` is alive (`reg_in_use == true`), a nested attempt
            // returns `Ok(None)` without aliasing `reg_buf` or panicking on `RefCell`.
            assert!(try_read_registered_at(&file, 128, 0).unwrap().is_none());
            assert_eq!(&*slice, &payload[17_777..17_777 + 65_537]);
        }

        // 2. Zero-length read and exact 8 MiB boundary read.
        if expect_registered {
            let empty = try_read_registered_at(&file, 0, 1234).unwrap().unwrap();
            assert!(empty.is_empty());
            drop(empty);

            let full = try_read_registered_at(&file, REGISTERED_BUF_BYTES, 513)
                .unwrap()
                .unwrap();
            assert_eq!(&*full, &payload[513..513 + REGISTERED_BUF_BYTES]);
        }

        // 3. Multi-chunk / partial-read retry path advancing `IORING_REGISTERED_BUFFER.Offset`.
        let chunked = try_read_registered_chunked(&file, 32_768, 9_999, 777).unwrap();
        if expect_registered {
            let slice = chunked.expect("chunked registered read must succeed");
            assert_eq!(&*slice, &payload[9_999..9_999 + 32_768]);
        }

        // 4. EOF error reporting through registered buffer path.
        if expect_registered {
            let err = match try_read_registered_at(&file, 8192, (TOTAL - 1024) as u64) {
                Ok(_) => panic!("registered read past EOF must fail"),
                Err(err) => err,
            };
            assert_eq!(err.raw_os_error(), Some(ERROR_HANDLE_EOF as i32));
        }

        // 5. > 8 MiB read returns `Ok(None)` from `try_read_registered_at` and
        // falls back cleanly through `with_read_at`.
        assert!(
            try_read_registered_at(&file, REGISTERED_BUF_BYTES + 4096, 0)
                .unwrap()
                .is_none()
        );
        with_read_at(&file, 1024, REGISTERED_BUF_BYTES + 4096, |bytes| {
            assert_eq!(bytes, &payload[1024..1024 + REGISTERED_BUF_BYTES + 4096]);
        })
        .unwrap();

        // 6. 8-thread concurrent registered IoRing reads + clean TLS teardown
        // (`CloseIoRing` before `VirtualFree`).
        let file = Arc::new(file);
        let payload = Arc::new(payload);
        std::thread::scope(|s| {
            for t in 0..8usize {
                let file = Arc::clone(&file);
                let payload = Arc::clone(&payload);
                s.spawn(move || {
                    for step in 0..48usize {
                        let len = 4096 + ((t * 521 + step * 3_331) % 65_536);
                        let off = (t * 1_009 + step * 131_071) % (payload.len() - len);
                        with_read_at(&file, off as u64, len, |bytes| {
                            assert_eq!(bytes, &payload[off..off + len]);
                        })
                        .unwrap();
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
