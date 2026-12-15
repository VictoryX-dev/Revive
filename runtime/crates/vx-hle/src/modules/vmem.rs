//! Title `VirtualFree` hook (`api-ms-win-core-memory-*`, `kernel32.dll`,
//! `kernelbase.dll`): refuses stale title releases that overlap live pages of
//! the layer's global allocator (`crate::hostheap`), and forwards safe releases
//! to `xmem` reservation tracking when `VICTORYX_TITLE_MEMORY=title` is active
//! (adapted from `skuza-oss/vodka` `#2116`, GPL-3.0-or-later).
#![allow(non_snake_case)]

use std::ffi::c_void;

use crate::modules::files::host;
use crate::{HleModule, hle_export};

/// `ERROR_INVALID_ADDRESS`.
const ERROR_INVALID_ADDRESS: u32 = 487;

/// Captures up to four stack frames for logging a refused stale `VirtualFree`.
fn caller() -> String {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
        let mut frames = [std::ptr::null_mut(); 4];
        // SAFETY: fills at most `frames.len()` return addresses.
        let n = unsafe {
            RtlCaptureStackBackTrace(
                1,
                frames.len() as u32,
                frames.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        frames[..usize::from(n)]
            .iter()
            .map(|&f| vx_loader::locate(f as usize))
            .collect::<Vec<_>>()
            .join(" <- ")
    }
    #[cfg(not(windows))]
    {
        String::from("?")
    }
}

pub extern "system" fn VirtualFree(address: *mut c_void, size: usize, kind: u32) -> i32 {
    if crate::hostheap::touches(address as usize, size, kind) {
        crate::hostheap::refused(address as usize, size, kind, &caller());
        #[cfg(windows)]
        // SAFETY: sets this thread's Win32 last error as the host API would.
        unsafe {
            windows_sys::Win32::Foundation::SetLastError(ERROR_INVALID_ADDRESS);
        }
        return 0;
    }
    if super::xmem::report_title_memory() {
        return super::xmem::title_virtual_free(address, size, kind);
    }
    host!("kernel32.dll", "VirtualFree": extern "system" fn(*mut c_void, usize, u32) -> i32)(
        address, size, kind,
    )
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "vmem",
        dlls: &["api-ms-win-core-memory-*", "kernel32.dll", "kernelbase.dll"],
        exports: vec![hle_export!(VirtualFree)],
    }
}
