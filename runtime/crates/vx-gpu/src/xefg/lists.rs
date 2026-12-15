//! XeFG's interpolation on a dedicated high-priority compute queue (default;
//! `VICTORYX_XEFG_QUEUE=graphics` keeps it on the graphics queue): re-types
//! known `libxess_fg.dll` interpolation command allocators and lists from
//! `DIRECT` to `COMPUTE` while leaving upload and present lists `DIRECT`.
//!
//! Ported from `larpcity/larp#4487` (`xefg_lists.rs`, GPL-3.0-or-later),
//! cutting XeFG 2x per-real-frame GPU cost from ~3.7 ms to ~2.0 ms by
//! overlapping compute interpolation with the next frame on the graphics queue.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_FLAGS, D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_LIST_TYPE_COMPUTE,
    D3D12_COMMAND_LIST_TYPE_DIRECT, ID3D12Device, ID3D12Device4,
};
use windows::core::{GUID, HRESULT, Interface};

/// A known build of `libxess_fg.dll` (matched by PE `TimeDateStamp` and
/// `SizeOfImage`) and the call-site offsets inside its image that allocate
/// command allocators and command lists submitted on the interpolation queue.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Build {
    pub(crate) stamp: u32,
    pub(crate) image: u32,
    pub(crate) name: &'static str,
    pub(crate) sites: &'static [usize],
}

pub(crate) const KNOWN: &[Build] = &[Build {
    stamp: 0x69cb_0f4d,
    image: 0x015e_d000,
    name: "libxess_fg.dll 1.3.1.78 (XeSS SDK 3.0.2)",
    // List 0x20a3e8 with allocators 0x20a2e2; list and allocators 0x20fb32.
    sites: &[0x20_a3e8, 0x20_a2e2, 0x20_fb32],
}];

pub(crate) fn known(stamp: u32, image: u32) -> Option<&'static Build> {
    KNOWN.iter().find(|build| build.stamp == stamp && build.image == image)
}

/// Retypes `DIRECT` allocators/lists originating from a known interpolation
/// site to `COMPUTE`, leaving all other callers and types untouched.
#[inline]
pub(crate) fn retyped(ty: D3D12_COMMAND_LIST_TYPE, site: usize, sites: &[usize]) -> D3D12_COMMAND_LIST_TYPE {
    if ty == D3D12_COMMAND_LIST_TYPE_DIRECT && sites.contains(&site) {
        D3D12_COMMAND_LIST_TYPE_COMPUTE
    } else {
        ty
    }
}

type MakeAllocator =
    unsafe extern "system" fn(*mut c_void, D3D12_COMMAND_LIST_TYPE, *const GUID, *mut *mut c_void) -> HRESULT;
type MakeList = unsafe extern "system" fn(
    *mut c_void,
    u32,
    D3D12_COMMAND_LIST_TYPE,
    *mut c_void,
    *mut c_void,
    *const GUID,
    *mut *mut c_void,
) -> HRESULT;
type MakeList1 = unsafe extern "system" fn(
    *mut c_void,
    u32,
    D3D12_COMMAND_LIST_TYPE,
    D3D12_COMMAND_LIST_FLAGS,
    *const GUID,
    *mut *mut c_void,
) -> HRESULT;

static ALLOCATOR: AtomicUsize = AtomicUsize::new(0);
static LIST: AtomicUsize = AtomicUsize::new(0);
static LIST1: AtomicUsize = AtomicUsize::new(0);
/// `libxess_fg.dll`'s image bounds `[start, end)`.
static XESS: (AtomicUsize, AtomicUsize) = (AtomicUsize::new(0), AtomicUsize::new(0));
static SITES: OnceLock<&'static [usize]> = OnceLock::new();
/// Whether lists from known XeFG sites are currently being retyped.
static ON: AtomicBool = AtomicBool::new(false);

/// Hooks the host device's command-allocator/list creation once and enables
/// compute-queue retyping when the loaded `libxess_fg.dll` matches [`KNOWN`].
pub(crate) fn start(device: &ID3D12Device) -> bool {
    static HOOKED: OnceLock<bool> = OnceLock::new();
    // SAFETY: `libxess_fg.dll` is loaded and `device` is the live host D3D12 device.
    let hooked = *HOOKED.get_or_init(|| unsafe { find_xess() && hook(device) });
    if hooked {
        ON.store(true, Ordering::Release);
    }
    hooked
}

/// Disables retyping if compute-queue creation fails and falls back to graphics.
pub(crate) fn stop() {
    ON.store(false, Ordering::Release);
}

/// # Safety
/// Reads the loaded `libxess_fg.dll` PE header from the process address space
/// returned by `GetModuleHandleW`.
unsafe fn find_xess() -> bool {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let name: Vec<u16> = "libxess_fg.dll\0".encode_utf16().collect();
    // SAFETY: NUL-terminated UTF-16 module name.
    let base = unsafe { GetModuleHandleW(name.as_ptr()) } as usize;
    if base == 0 {
        return false;
    }
    let pe = (base + 0x3c) as *const u32;
    // SAFETY: `base` is a loaded PE image header mapped by Windows.
    let pe_off = unsafe { pe.read_unaligned() } as usize;
    if pe_off > 0x4000 {
        return false;
    }
    // SAFETY: standard PE32+ header fields (`Signature`, `TimeDateStamp`, `SizeOfImage`).
    let (sig, stamp, image) = unsafe {
        let sig = ((base + pe_off) as *const u32).read_unaligned();
        let stamp = ((base + pe_off + 8) as *const u32).read_unaligned();
        let image = ((base + pe_off + 0x50) as *const u32).read_unaligned();
        (sig, stamp, image)
    };
    if sig != 0x0000_4550 {
        return false;
    }
    let Some(build) = known(stamp, image) else {
        tracing::info!(
            stamp = format_args!("{stamp:#x}"),
            image = format_args!("{image:#x}"),
            "XeFG: libxess_fg.dll build not in compute-queue table; staying on graphics queue"
        );
        return false;
    };
    XESS.0.store(base, Ordering::Release);
    XESS.1.store(base.saturating_add(image as usize), Ordering::Release);
    let _ = SITES.set(build.sites);
    tracing::info!(build = build.name, "XeFG: matched compute-queue retyping build");
    true
}

/// # Safety
/// Patches live `ID3D12Device` / `ID3D12Device4` COM vtable slots in place while
/// preserving originals in atomics; must run once before concurrent XeFG setup.
unsafe fn hook(device: &ID3D12Device) -> bool {
    let table = device.vtable();
    // SAFETY: live COM vtable slots; original pointers are saved before overwriting.
    unsafe {
        let device4 = device.cast::<ID3D12Device4>().ok();
        patch(
            &raw const table.CreateCommandAllocator as *mut usize,
            allocator as *const () as usize,
            &ALLOCATOR,
        ) && patch(
            &raw const table.CreateCommandList as *mut usize,
            list as *const () as usize,
            &LIST,
        ) && device4.is_none_or(|d4| {
            patch(
                &raw const d4.vtable().CreateCommandList1 as *mut usize,
                list1 as *const () as usize,
                &LIST1,
            )
        })
    }
}

/// # Safety
/// `slot` must point to a valid, aligned COM vtable entry in the process address
/// space; its page protection is restored before returning.
unsafe fn patch(slot: *mut usize, hook: usize, keep: &AtomicUsize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    let mut old = 0;
    // SAFETY: aligned 8-byte vtable slot on a live COM object; original preserved before write.
    unsafe {
        if VirtualProtect(slot as *const c_void, size_of::<usize>(), PAGE_READWRITE, &mut old) == 0 {
            tracing::warn!("XeFG: a vtable slot could not be made writable; staying on graphics queue");
            return false;
        }
        let original = slot.read_volatile();
        if original != hook {
            keep.store(original, Ordering::Release);
            slot.write_volatile(hook);
        }
        VirtualProtect(slot as *const c_void, size_of::<usize>(), old, &mut old);
    }
    true
}

fn for_caller(ty: D3D12_COMMAND_LIST_TYPE) -> D3D12_COMMAND_LIST_TYPE {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    if ty != D3D12_COMMAND_LIST_TYPE_DIRECT || !ON.load(Ordering::Acquire) {
        return ty;
    }
    let (start, end) = (XESS.0.load(Ordering::Acquire), XESS.1.load(Ordering::Acquire));
    let mut frames = [null_mut::<c_void>(); 16];
    // SAFETY: valid stack array of 16 frame pointers.
    let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), null_mut()) };
    let site = frames[..usize::from(n)]
        .iter()
        .map(|&f| f as usize)
        .find(|f| (start..end).contains(f));
    site.map_or(ty, |site| retyped(ty, site - start, SITES.get().copied().unwrap_or_default()))
}

/// # Safety
/// COM vtable trampoline for `ID3D12Device::CreateCommandAllocator`; arguments
/// must satisfy the D3D12 COM ABI and `ALLOCATOR` must hold the original entry.
unsafe extern "system" fn allocator(
    this: *mut c_void,
    ty: D3D12_COMMAND_LIST_TYPE,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    let ty = for_caller(ty);
    // SAFETY: saved original vtable method pointer.
    unsafe { std::mem::transmute::<usize, MakeAllocator>(ALLOCATOR.load(Ordering::Acquire))(this, ty, iid, out) }
}

/// # Safety
/// COM vtable trampoline for `ID3D12Device::CreateCommandList`; arguments must
/// satisfy the D3D12 COM ABI and `LIST` must hold the original entry.
unsafe extern "system" fn list(
    this: *mut c_void,
    mask: u32,
    ty: D3D12_COMMAND_LIST_TYPE,
    alloc: *mut c_void,
    state: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    let ty = for_caller(ty);
    // SAFETY: saved original vtable method pointer.
    unsafe {
        std::mem::transmute::<usize, MakeList>(LIST.load(Ordering::Acquire))(this, mask, ty, alloc, state, iid, out)
    }
}

/// # Safety
/// COM vtable trampoline for `ID3D12Device4::CreateCommandList1`; arguments must
/// satisfy the D3D12 COM ABI and `LIST1` must hold the original entry.
unsafe extern "system" fn list1(
    this: *mut c_void,
    mask: u32,
    ty: D3D12_COMMAND_LIST_TYPE,
    flags: D3D12_COMMAND_LIST_FLAGS,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    let ty = for_caller(ty);
    // SAFETY: saved original vtable method pointer.
    unsafe {
        std::mem::transmute::<usize, MakeList1>(LIST1.load(Ordering::Acquire))(this, mask, ty, flags, iid, out)
    }
}

#[cfg(test)]
mod tests {
    use super::{KNOWN, known, retyped};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_COPY, D3D12_COMMAND_LIST_TYPE_DIRECT,
    };

    #[test]
    fn only_direct_lists_from_known_places_become_compute() {
        let sites = KNOWN[0].sites;
        assert_eq!(retyped(D3D12_COMMAND_LIST_TYPE_DIRECT, 0x20_a3e8, sites), D3D12_COMMAND_LIST_TYPE_COMPUTE);
        assert_eq!(retyped(D3D12_COMMAND_LIST_TYPE_DIRECT, 0x20_fb32, sites), D3D12_COMMAND_LIST_TYPE_COMPUTE);
        assert_eq!(retyped(D3D12_COMMAND_LIST_TYPE_DIRECT, 0x1d_349f, sites), D3D12_COMMAND_LIST_TYPE_DIRECT);
        assert_eq!(retyped(D3D12_COMMAND_LIST_TYPE_DIRECT, 0x21_e6bf, sites), D3D12_COMMAND_LIST_TYPE_DIRECT);
        assert_eq!(retyped(D3D12_COMMAND_LIST_TYPE_COPY, 0x20_a3e8, sites), D3D12_COMMAND_LIST_TYPE_COPY);
    }

    #[test]
    fn only_a_known_build_is_retyped() {
        assert_eq!(known(0x69cb_0f4d, 0x015e_d000).map(|b| b.sites.len()), Some(3));
        assert!(known(0x69cb_0f4d, 0x015e_e000).is_none());
        assert!(known(0x69cb_0f4e, 0x015e_d000).is_none());
    }
}
