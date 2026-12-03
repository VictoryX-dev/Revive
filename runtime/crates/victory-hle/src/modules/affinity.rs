//! The title's thread affinity: `SetThreadAffinityMask`,
//! `SetThreadGroupAffinity`, `SetThreadIdealProcessor(Ex)`,
//! `SetProcessAffinityMask` and the getters that tell what was set.
//!
//! Before, nothing here answered for them, so the title's imports of them
//! went straight to Windows (`imports bound` counted them under `host`), and
//! a title that pins its threads to console cores 0-7 pinned them to logical
//! processors 0-7. What becomes of each call is `VICTORY_TITLE_AFFINITY`'s
//! (`keep`, `free`, `spread`: `victory_gpu::title_affinity`); every first call
//! from a call site with a value is logged, with a summary a minute.
//!
//! Ported from crossducking/RAZDA4A-XEN 49cd123bed and 4aa59e69a3, GPL-3.0.
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;

use victory_gpu::title_affinity::{self as policy, GroupAffinity, ProcessorNumber, Site};

use crate::{HleModule, hle_export};

/// The return address into the title: our caller's caller. Called straight
/// from the exported functions, never inlined, so that frame 2 is the title's.
#[inline(never)]
fn site() -> Site {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let mut frame = [std::ptr::null_mut(); 1];
    // SAFETY: fills at most one return address.
    let n = unsafe { RtlCaptureStackBackTrace(2, 1, frame.as_mut_ptr(), std::ptr::null_mut()) };
    let address = if n == 1 { frame[0] as usize } else { 0 };
    Site {
        address,
        locate: victory_loader::locate,
    }
}

pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    policy::set_thread_affinity_mask(thread, mask, site())
}

pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    policy::set_thread_group_affinity(thread, affinity, previous, site())
}

pub extern "system" fn GetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *mut GroupAffinity,
) -> i32 {
    policy::get_thread_group_affinity(thread, affinity)
}

pub extern "system" fn SetThreadIdealProcessor(thread: *mut c_void, ideal: u32) -> u32 {
    policy::set_thread_ideal_processor(thread, ideal, site())
}

pub extern "system" fn SetThreadIdealProcessorEx(
    thread: *mut c_void,
    ideal: *const ProcessorNumber,
    previous: *mut ProcessorNumber,
) -> i32 {
    policy::set_thread_ideal_processor_ex(thread, ideal, previous, site())
}

pub extern "system" fn GetThreadIdealProcessorEx(
    thread: *mut c_void,
    ideal: *mut ProcessorNumber,
) -> i32 {
    policy::get_thread_ideal_processor_ex(thread, ideal)
}

pub extern "system" fn SetProcessAffinityMask(process: *mut c_void, mask: usize) -> i32 {
    policy::set_process_affinity_mask(process, mask, site())
}

pub extern "system" fn GetProcessAffinityMask(
    process: *mut c_void,
    mask: *mut usize,
    system: *mut usize,
) -> i32 {
    policy::get_process_affinity_mask(process, mask, system)
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "affinity",
        // Where Windows has them: kernel32 and kernelbase, and the API sets
        // a console title links against.
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processthreads-*",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-kernel32-legacy-*",
        ],
        exports: vec![
            hle_export!(SetThreadAffinityMask),
            hle_export!(SetThreadGroupAffinity),
            hle_export!(GetThreadGroupAffinity),
            hle_export!(SetThreadIdealProcessor),
            hle_export!(SetThreadIdealProcessorEx),
            hle_export!(GetThreadIdealProcessorEx),
            hle_export!(SetProcessAffinityMask),
            hle_export!(GetProcessAffinityMask),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title's imports of these, from kernel32 or an API set, and its
    /// lookups by name, are ours.
    #[test]
    fn the_title_binds_ours() {
        for dll in [
            "kernel32.dll",
            "KERNELBASE.dll",
            "api-ms-win-core-processthreads-l1-1-0.dll",
            "api-ms-win-core-processthreads-l1-1-3.dll",
            "api-ms-win-core-processtopology-l1-1-0.dll",
            "api-ms-win-core-processtopology-obsolete-l1-1-0.dll",
        ] {
            for (name, ours) in [
                (
                    "SetThreadAffinityMask",
                    SetThreadAffinityMask as *const () as usize,
                ),
                (
                    "SetThreadGroupAffinity",
                    SetThreadGroupAffinity as *const () as usize,
                ),
                (
                    "GetThreadGroupAffinity",
                    GetThreadGroupAffinity as *const () as usize,
                ),
                (
                    "SetThreadIdealProcessor",
                    SetThreadIdealProcessor as *const () as usize,
                ),
                (
                    "SetThreadIdealProcessorEx",
                    SetThreadIdealProcessorEx as *const () as usize,
                ),
                (
                    "GetThreadIdealProcessorEx",
                    GetThreadIdealProcessorEx as *const () as usize,
                ),
                (
                    "SetProcessAffinityMask",
                    SetProcessAffinityMask as *const () as usize,
                ),
                (
                    "GetProcessAffinityMask",
                    GetProcessAffinityMask as *const () as usize,
                ),
            ] {
                assert_eq!(
                    crate::registry::lookup(dll, name),
                    Some(ours),
                    "{dll}!{name}"
                );
            }
        }
        // A name looked up on the host's kernel32 gets ours too.
        let kernel32 = super::super::kernel::GetModuleHandleW(
            "kernel32.dll\0".encode_utf16().collect::<Vec<_>>().as_ptr(),
        );
        assert_eq!(
            super::super::kernel::GetProcAddress(kernel32, c"SetThreadAffinityMask".as_ptr().cast())
                as usize,
            SetThreadAffinityMask as *const () as usize
        );
    }

    /// Through the exports (`keep` unless the variable says otherwise): the
    /// previous mask is the thread's, a bad one fails as on Windows.
    #[test]
    fn the_exports_answer_as_windows() {
        std::thread::spawn(|| {
            use windows_sys::Win32::System::Threading::GetCurrentThread;
            // SAFETY: the calling thread's pseudo handle.
            let thread = unsafe { GetCurrentThread() };
            let mut now = GroupAffinity::default();
            assert_eq!(GetThreadGroupAffinity(thread, &mut now), 1);
            let low = 1usize << now.Mask.trailing_zeros();
            assert_eq!(SetThreadAffinityMask(thread, low), now.Mask);
            assert_eq!(SetThreadAffinityMask(thread, now.Mask), low);
            assert_eq!(SetThreadAffinityMask(thread, 0), 0);
            // SAFETY: reads this thread's last error.
            assert_eq!(
                unsafe { windows_sys::Win32::Foundation::GetLastError() },
                87
            );
            assert_ne!(SetThreadIdealProcessor(thread, 64), u32::MAX);
            let (mut process, mut system) = (0usize, 0usize);
            assert_eq!(
                GetProcessAffinityMask(-1isize as *mut c_void, &mut process, &mut system),
                1
            );
            assert_ne!(process, 0);
        })
        .join()
        .unwrap();
    }
}
