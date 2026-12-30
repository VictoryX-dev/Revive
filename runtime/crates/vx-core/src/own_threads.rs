//! The ids of this process's threads, asked of this process alone.
//!
//! A Toolhelp snapshot (`CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)`) lists
//! every thread of every process on the PC, mapping and unmapping a kernel
//! section across the walk: on a busy Windows desktop that costs >10,000 page
//! faults under the process address-space lock, stalling title threads that
//! touch new memory. Walking our own process directly via `NtGetNextThread`
//! allocates nothing and incurs zero page faults.
//!
//! `REVIVE_OWN_THREADS` (default on): when set to `0`/`off` or where the host
//! does not export `NtGetNextThread`, [`each`] returns `false` so callers fall
//! back to a Toolhelp snapshot.

use std::sync::OnceLock;

/// Whether threads are enumerated via `NtGetNextThread` (`REVIVE_OWN_THREADS`, default on).
fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on_unless_off("REVIVE_OWN_THREADS");
        tracing::info!(
            on,
            "threads: this process's are asked of it alone (REVIVE_OWN_THREADS)"
        );
        on
    })
}

/// Calls `see` with the id of each running thread of this process, including
/// the caller's, in unspecified order. Returns `false` when disabled or
/// unavailable so the caller can fall back to a Toolhelp snapshot. Allocates
/// nothing itself.
pub fn each(see: impl FnMut(u32)) -> bool {
    wanted() && walk(see)
}

/// [`each`] collected into a vector, or `None` when [`each`] returns `false`.
pub fn ids() -> Option<Vec<u32>> {
    let mut ids = Vec::with_capacity(256);
    each(|id| ids.push(id)).then_some(ids)
}

#[cfg(windows)]
fn walk(mut see: impl FnMut(u32)) -> bool {
    use std::ffi::c_void;

    type Handle = *mut c_void;
    type HModule = *mut c_void;
    type FarProc = Option<unsafe extern "system" fn() -> isize>;
    type NtGetNextThread =
        unsafe extern "system" fn(Handle, Handle, u32, u32, u32, *mut Handle) -> i32;

    const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x0800;
    const THREAD_SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_OBJECT_0: u32 = 0;
    const NO_MORE_ENTRIES: i32 = 0x8000_001Au32 as i32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CloseHandle(object: Handle) -> i32;
        fn GetCurrentProcess() -> Handle;
        fn GetModuleHandleA(module_name: *const u8) -> HModule;
        fn GetProcAddress(module: HModule, proc_name: *const u8) -> FarProc;
        fn GetThreadId(thread: Handle) -> u32;
        fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    }

    static NEXT: OnceLock<Option<NtGetNextThread>> = OnceLock::new();
    let Some(next_thread) = *NEXT.get_or_init(|| {
        // SAFETY: NUL-terminated names; `ntdll.dll` stays mapped for the life of the process,
        // and its `NtGetNextThread` export has the exact signature above.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            if ntdll.is_null() {
                return None;
            }
            let found = GetProcAddress(ntdll, c"NtGetNextThread".as_ptr().cast())?;
            Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, NtGetNextThread>(
                found,
            ))
        }
    }) else {
        return false;
    };

    let mut at: Handle = std::ptr::null_mut();
    loop {
        let mut next: Handle = std::ptr::null_mut();
        // SAFETY: `GetCurrentProcess()` is the current process pseudo-handle; `at` is null or the
        // handle opened by the previous `NtGetNextThread` call, closed once here and never reused.
        let status = unsafe {
            let status = next_thread(
                GetCurrentProcess(),
                at,
                THREAD_QUERY_LIMITED_INFORMATION | THREAD_SYNCHRONIZE,
                0,
                0,
                &mut next,
            );
            if !at.is_null() {
                let _ = CloseHandle(at);
            }
            status
        };
        if status < 0 || next.is_null() {
            if !next.is_null() {
                // SAFETY: `next` is non-null on an unexpected status and is not carried forward.
                unsafe {
                    let _ = CloseHandle(next);
                }
            }
            return status == NO_MORE_ENTRIES;
        }
        // An ended thread remains in the process's kernel list while any handle to it stays open,
        // unlike a Toolhelp snapshot: skip signaled handles so callers never hold ended thread IDs.
        // SAFETY: `next` was opened with both `THREAD_SYNCHRONIZE` and `THREAD_QUERY_LIMITED_INFORMATION`.
        let (ended, id) =
            unsafe { (WaitForSingleObject(next, 0) == WAIT_OBJECT_0, GetThreadId(next)) };
        if !ended && id != 0 {
            see(id);
        }
        at = next;
    }
}

#[cfg(not(windows))]
fn walk(_: impl FnMut(u32)) -> bool {
    false
}

#[cfg(all(test, windows))]
mod tests {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
        fn GetThreadId(thread: *mut c_void) -> u32;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
    }

    fn listed() -> Vec<u32> {
        let mut ids = Vec::new();
        assert!(super::walk(|id| ids.push(id)), "Windows tells this process's threads");
        ids
    }

    #[test]
    fn a_thread_is_listed_while_it_runs_and_not_while_only_its_handle_is_held() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let other = std::thread::spawn(move || {
            let _ = wait.recv();
        });
        // SAFETY: plain queries; `other` holds its thread's handle.
        let (me, id) =
            unsafe { (GetCurrentThreadId(), GetThreadId(other.as_raw_handle().cast())) };
        let while_it_runs = listed();
        assert!(
            while_it_runs.contains(&me) && while_it_runs.contains(&id),
            "{me} and {id} in {while_it_runs:?}"
        );
        let mut once = while_it_runs.clone();
        once.sort_unstable();
        once.dedup();
        assert_eq!(once.len(), while_it_runs.len(), "each once");
        drop(go);
        // SAFETY: waits for the thread whose handle `other` still holds afterwards.
        unsafe {
            let _ = WaitForSingleObject(other.as_raw_handle().cast(), 10_000);
        }
        assert!(!listed().contains(&id), "ended, its handle still open");
        other.join().unwrap();
    }
}
