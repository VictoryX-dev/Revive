//! The D3D12 Agility SDK: the two exports that make Windows load the newer
//! D3D12 runtime the package ships in `D3D12\` beside `victory.exe`.
//!
//! The in-box `d3d12.dll` reads `D3D12SDKVersion` and `D3D12SDKPath` from
//! the process's exe when the first device is made. If the declared version
//! is newer than its own, it loads `D3D12Core.dll` from that path (relative
//! to the exe) and checks the DLL is that version; otherwise it keeps its
//! own. Windows 10's in-box runtime refuses directly indexed descriptor
//! heaps (shader model 6.6), so without these every host pipeline is
//! refused there; on a current Windows 11 the in-box runtime may already be
//! as new, and then it is used as before.
//!
//! A newer version declared with no `D3D12Core.dll` at the path makes every
//! device fail (`D3D12_ERROR_INVALID_REDIST`), so [`declare`] takes the
//! version back to 0 (the in-box runtime) before any D3D12 call when the
//! DLL is not there: a build run from `target\` without it behaves as before.
//!
//! An exe does not export a `#[no_mangle]` item on its own: `build.rs`
//! passes `/EXPORT:<name>,DATA` for both, which also keeps them through
//! LTO and the linker's dead-code stripping. `scripts/package.ps1` checks
//! that the shipped `D3D12Core.dll` exports the same version.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// The SDK version of the shipped `D3D12Core.dll` (Agility SDK 1.620.2).
/// Change it only together with the DLL the package copies.
pub const SDK_VERSION: u32 = 620;

/// Read by the D3D12 runtime as a `UINT`; an atomic has its layout and
/// lets [`declare`] change it before the runtime reads it.
#[unsafe(no_mangle)]
#[used]
#[allow(non_upper_case_globals)]
pub static D3D12SDKVersion: AtomicU32 = AtomicU32::new(SDK_VERSION);

/// A UTF-8 C string, exported as a pointer (`const char*`), as the runtime
/// reads it.
#[unsafe(no_mangle)]
#[used]
#[allow(non_upper_case_globals)]
pub static D3D12SDKPath: &[u8; 9] = b".\\D3D12\\\0";

/// The Agility SDK runtime beside the exe, where `D3D12SDKPath` points.
fn shipped() -> Option<PathBuf> {
    let core = std::env::current_exe()
        .ok()?
        .parent()?
        .join("D3D12")
        .join("D3D12Core.dll");
    core.is_file().then_some(core)
}

/// Run first, before anything calls into D3D12: keeps the declared version
/// only when its `D3D12Core.dll` is there.
pub fn declare() {
    if shipped().is_none() {
        D3D12SDKVersion.store(0, Ordering::Relaxed);
        tracing::debug!(
            "no D3D12\\D3D12Core.dll beside victory.exe: the in-box D3D12 runtime is used \
             (Windows 10's refuses every host pipeline)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_is_a_relative_nul_terminated_folder() {
        assert_eq!(D3D12SDKPath.last(), Some(&0));
        let path = std::str::from_utf8(&D3D12SDKPath[..D3D12SDKPath.len() - 1]).unwrap();
        assert_eq!(path, ".\\D3D12\\");
    }

    #[test]
    fn the_version_is_a_plain_u32() {
        assert_eq!(size_of::<AtomicU32>(), size_of::<u32>());
        assert_eq!(align_of::<AtomicU32>(), align_of::<u32>());
    }
}
