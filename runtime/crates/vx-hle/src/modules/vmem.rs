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

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_DECOMMIT, MEM_FREE, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION,
        PAGE_READWRITE, VirtualAlloc, VirtualQuery,
    };

    fn state_of(address: *const c_void) -> u32 {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let got = unsafe {
            VirtualQuery(
                address,
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        assert_ne!(got, 0, "VirtualQuery({address:p})");
        info.State
    }

    #[test]
    fn module_declares_the_memory_dlls_and_exports_virtual_free() {
        let m = module();
        assert_eq!(m.name, "vmem");
        assert_eq!(
            m.dlls,
            &["api-ms-win-core-memory-*", "kernel32.dll", "kernelbase.dll"]
        );
        assert_eq!(m.exports.len(), 1);
        assert_eq!(m.exports[0].name, "VirtualFree");
        assert_eq!(m.exports[0].address, VirtualFree as *const () as usize);
    }

    #[test]
    fn virtual_free_forwards_untracked_addresses_to_the_host() {
        // NULL with MEM_RELEASE answers whatever the host's own call answers.
        let host_null = unsafe {
            windows_sys::Win32::System::Memory::VirtualFree(std::ptr::null_mut(), 0, MEM_RELEASE)
        };
        assert_eq!(
            VirtualFree(std::ptr::null_mut(), 0, MEM_RELEASE),
            host_null,
            "VirtualFree(NULL)"
        );

        // Two pages the host allocates: decommit the first, release the reservation.
        let base = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                2 * 4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        assert!(!base.is_null(), "VirtualAlloc");
        unsafe { base.cast::<u8>().write(0x5a) };
        assert_eq!(state_of(base), MEM_COMMIT);

        assert_eq!(
            VirtualFree(base, 4096, MEM_DECOMMIT),
            1,
            "decommit the first page"
        );
        assert_eq!(state_of(base), MEM_RESERVE);
        assert_eq!(
            state_of(unsafe { base.cast::<u8>().add(4096).cast() }),
            MEM_COMMIT
        );

        assert_eq!(
            VirtualFree(base, 0, MEM_RELEASE),
            1,
            "release the reservation"
        );
        assert_eq!(state_of(base), MEM_FREE);

        // An address that was never allocated fails like the host call, with its error.
        unsafe { SetLastError(0) };
        assert_eq!(
            VirtualFree(0x1000 as *mut c_void, 0, MEM_RELEASE),
            0,
            "VirtualFree on an unallocated address"
        );
        assert_eq!(unsafe { GetLastError() }, ERROR_INVALID_ADDRESS);
    }
}
