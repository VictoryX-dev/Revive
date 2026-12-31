//! Redirect only the retail streamer's constant 1.0 load. Leave its alternative
//! mip-bias path and high-speed demotion intact. Adapted from Xiaohu 4.1.0,
//! following Darner and Tequila (GPL-3.0-or-later).
//!
//! Supports `REVIVE_TEXTURES_FOR_SCREEN=1|on|yes|true` (always on),
//! `0|off|no|false` (always off), and `auto` (adaptive: enabled only on
//! discrete GPUs with `>= 16 GiB` class VRAM and `>= 32 GiB` class host RAM
//! when `REVIVE_ADAPTIVE_HARDWARE` is active, protected at runtime by
//! `vx_gpu::finer_textures`'s dynamic VRAM headroom guard).

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

const FACTOR: usize = 0xB1_8F8C;
const LOAD: [u8; 8] = [0xC5, 0xFA, 0x10, 0x05, 0x44, 0xDF, 0x4A, 0x05]; // vmovss xmm0, [rip + disp32]

const GIB: u64 = 1 << 30;
/// Minimum dedicated VRAM for `REVIVE_TEXTURES_FOR_SCREEN=auto` (`16 GiB` class,
/// allowing up to 1 GiB VBIOS/firmware carveout).
const AUTO_MIN_VRAM_BYTES: u64 = 15 * GIB;
/// Minimum DXGI local video-memory budget for `REVIVE_TEXTURES_FOR_SCREEN=auto`.
const AUTO_MIN_BUDGET_BYTES: u64 = 13 * GIB;
/// Minimum host physical RAM for `REVIVE_TEXTURES_FOR_SCREEN=auto` (`32 GiB`
/// class, allowing firmware/hardware reserve carveout).
const AUTO_MIN_RAM_BYTES: u64 = 28 * GIB;

#[rustfmt::skip]
const SITES: &[(usize, &[u8])] = &[
    (0xB1_8F83, &[0x80, 0x3D, 0x66, 0xF8, 0x60, 0x06, 0, 0x74, 0x0A]),
    (FACTOR, &LOAD),
    (0x5FC_6ED8, &1.0f32.to_le_bytes()),
    (0xB1_8F94, &[0xEB, 0x17]),
    // Store the factor, square it and store the square.
    (0xB1_8FB5, &[0xC5, 0xFA, 0x11, 0x05, 0x7F, 0xF8, 0x60, 0x06, 0xC5, 0xFA,
                  0x59, 0xC0, 0xC5, 0xFA, 0x11, 0x05, 0x77, 0xF8, 0x60, 0x06]),
    (0x77_0C6D, &[0xC5, 0xFA, 0x59, 0x05, 0xCB, 0x7B, 0x9B, 0x06]), // scale *= square
];

fn redirected(at: usize, word: usize) -> Option<[u8; 8]> {
    let next = at.checked_add(LOAD.len())?;
    let disp = i32::try_from(word as i128 - next as i128).ok()?;
    let mut code = LOAD;
    code[4..].copy_from_slice(&disp.to_le_bytes());
    Some(code)
}

/// Pure policy deciding whether `screen_textures` should install for the parsed
/// `REVIVE_TEXTURES_FOR_SCREEN` switch word and probed host memory figures.
/// Unknown or unset words never opt in to an image patch.
pub(crate) fn should_enable(
    word: Option<&str>,
    adaptive_on: bool,
    dedicated_vram_bytes: u64,
    dxgi_budget_bytes: Option<u64>,
    total_ram_bytes: u64,
) -> bool {
    match word {
        Some("1" | "on" | "yes" | "true") => true,
        Some("0" | "off" | "no" | "false") | None => false,
        Some("auto") => {
            adaptive_on
                && dedicated_vram_bytes >= AUTO_MIN_VRAM_BYTES
                && dxgi_budget_bytes.is_none_or(|b| b >= AUTO_MIN_BUDGET_BYTES)
                && total_ram_bytes >= AUTO_MIN_RAM_BYTES
        }
        Some(_) => false,
    }
}

#[cfg(windows)]
fn probe_memory_for_auto() -> (u64, Option<u64>, u64) {
    use std::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        d1: u32,
        d2: u16,
        d3: u16,
        d4: [u8; 8],
    }

    #[repr(C)]
    struct DxgiAdapterDesc1 {
        description: [u16; 128],
        vendor_id: u32,
        device_id: u32,
        sub_sys_id: u32,
        revision: u32,
        dedicated_video_memory: usize,
        dedicated_system_memory: usize,
        shared_system_memory: usize,
        adapter_luid: [u32; 2],
        flags: u32,
    }
    const _: () = assert!(size_of::<DxgiAdapterDesc1>() == 0x138);

    #[repr(C)]
    struct DxgiQueryVideoMemoryInfo {
        budget: u64,
        current_usage: u64,
        available_for_reservation: u64,
        current_reservation: u64,
    }
    const _: () = assert!(size_of::<DxgiQueryVideoMemoryInfo>() == 32);

    const IID_FACTORY1: Guid = Guid {
        d1: 0x770a_ae78,
        d2: 0xf26f,
        d3: 0x4dba,
        d4: [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
    };
    const IID_FACTORY6: Guid = Guid {
        d1: 0xc1b6_694f,
        d2: 0xff09,
        d3: 0x44a9,
        d4: [0xb0, 0x3c, 0x77, 0x90, 0x0a, 0x0a, 0x1d, 0x17],
    };
    const IID_ADAPTER1: Guid = Guid {
        d1: 0x2903_8f61,
        d2: 0x3839,
        d3: 0x4626,
        d4: [0x91, 0xfd, 0x08, 0x68, 0x79, 0x01, 0x1a, 0x05],
    };
    const IID_ADAPTER3: Guid = Guid {
        d1: 0x6459_67a4,
        d2: 0x1392,
        d3: 0x4310,
        d4: [0xa7, 0x98, 0x80, 0x53, 0xce, 0x3e, 0x93, 0xfd],
    };
    const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;
    const DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE: u32 = 2;

    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwLength` is initialized for `MEMORYSTATUSEX`.
    let ram = if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 {
        mem.ullTotalPhys
    } else {
        0
    };

    let wide: [u16; 9] = [
        b'd' as u16,
        b'x' as u16,
        b'g' as u16,
        b'i' as u16,
        b'.' as u16,
        b'd' as u16,
        b'l' as u16,
        b'l' as u16,
        0,
    ];
    // SAFETY: loading system `dxgi.dll` and querying read-only adapter descriptors without creating a D3D12 device.
    unsafe {
        let dxgi = LoadLibraryW(wide.as_ptr());
        if dxgi.is_null() {
            return (0, None, ram);
        }
        let Some(proc) = GetProcAddress(dxgi, c"CreateDXGIFactory1".as_ptr().cast()) else {
            return (0, None, ram);
        };
        let create_factory: unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32 =
            std::mem::transmute(proc);

        let vfn = |obj: *mut c_void, slot: usize| -> *const () {
            let vtbl = *(obj as *const *const *const ());
            *vtbl.add(slot)
        };
        let release = |obj: *mut c_void| {
            if !obj.is_null() {
                let f: unsafe extern "system" fn(*mut c_void) -> u32 =
                    std::mem::transmute(vfn(obj, 2));
                f(obj);
            }
        };
        let qi = |obj: *mut c_void, iid: *const Guid, out: *mut *mut c_void| -> i32 {
            let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 =
                std::mem::transmute(vfn(obj, 0));
            f(obj, iid, out)
        };

        let mut factory1: *mut c_void = std::ptr::null_mut();
        if create_factory(&IID_FACTORY1, &mut factory1) < 0 || factory1.is_null() {
            return (0, None, ram);
        }
        let mut factory6: *mut c_void = std::ptr::null_mut();
        let has_f6 = qi(factory1, &IID_FACTORY6, &mut factory6) >= 0 && !factory6.is_null();

        let mut best_vram = 0u64;
        let mut best_budget = None;

        for idx in 0..16u32 {
            let mut adapter: *mut c_void = std::ptr::null_mut();
            let hr = if has_f6 {
                let enum_pref: unsafe extern "system" fn(
                    *mut c_void,
                    u32,
                    u32,
                    *const Guid,
                    *mut *mut c_void,
                ) -> i32 = std::mem::transmute(vfn(factory6, 29));
                enum_pref(
                    factory6,
                    idx,
                    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                    &IID_ADAPTER1,
                    &mut adapter,
                )
            } else {
                let enum1: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
                    std::mem::transmute(vfn(factory1, 12));
                enum1(factory1, idx, &mut adapter)
            };
            if hr < 0 || adapter.is_null() {
                break;
            }
            let mut desc: DxgiAdapterDesc1 = std::mem::zeroed();
            let get_desc1: unsafe extern "system" fn(*mut c_void, *mut DxgiAdapterDesc1) -> i32 =
                std::mem::transmute(vfn(adapter, 10));
            let ok = get_desc1(adapter, &mut desc) >= 0
                && desc.vendor_id != 0
                && desc.vendor_id != 0x1414
                && (desc.flags & DXGI_ADAPTER_FLAG_SOFTWARE) == 0;
            if ok && desc.dedicated_video_memory as u64 > best_vram {
                best_vram = desc.dedicated_video_memory as u64;
                let mut adapter3: *mut c_void = std::ptr::null_mut();
                if qi(adapter, &IID_ADAPTER3, &mut adapter3) >= 0 && !adapter3.is_null() {
                    let mut info: DxgiQueryVideoMemoryInfo = std::mem::zeroed();
                    let query_mem: unsafe extern "system" fn(
                        *mut c_void,
                        u32,
                        u32,
                        *mut DxgiQueryVideoMemoryInfo,
                    ) -> i32 = std::mem::transmute(vfn(adapter3, 14));
                    if query_mem(adapter3, 0, 0, &mut info) >= 0 && info.budget > 0 {
                        best_budget = Some(info.budget);
                    }
                    release(adapter3);
                }
                if has_f6 {
                    release(adapter);
                    break;
                }
            }
            release(adapter);
        }

        release(factory6);
        release(factory1);
        (best_vram, best_budget, ram)
    }
}

#[cfg(not(windows))]
fn probe_memory_for_auto() -> (u64, Option<u64>, u64) {
    (0, None, 0)
}

/// # Safety
/// The original hash and extent describe the mapped image at `base`.
/// The sites are readable in that build and no title thread has started.
pub(crate) unsafe fn install(hash: &str, base: usize, size: usize) {
    // Unknown values must never opt in to an image patch.
    let words = ["1", "on", "yes", "true", "0", "off", "no", "false", "auto"];
    let picked = vx_core::switch::word("REVIVE_TEXTURES_FOR_SCREEN", &words);
    let enabled = match picked {
        Some("auto") => {
            let adaptive_on = vx_core::switch::on_unless_off("REVIVE_ADAPTIVE_HARDWARE");
            let (vram, budget, ram) = probe_memory_for_auto();
            should_enable(picked, adaptive_on, vram, budget, ram)
        }
        other => should_enable(other, false, 0, None, 0),
    };
    if !enabled {
        return;
    }
    // SAFETY: all sites are readable in the identified retail image.
    if !unsafe { super::retail_sites(hash, base, size, SITES) } {
        tracing::warn!("screen textures: unknown build or changed code, skipping");
        return;
    }
    let at = base + FACTOR;
    let Ok(data) = vx_loader::near_data(at, 4) else {
        tracing::warn!("screen textures: no nearby storage");
        return;
    };
    let Some(new) = redirected(at, data) else {
        tracing::warn!("screen textures: data out of range");
        return;
    };
    // SAFETY: near_data gives a private, page-aligned, permanent allocation.
    // The title reads this aligned word as a single float on x86-64.
    let word = unsafe { &*(data as *const AtomicU32) };
    word.store(1.0f32.to_bits(), Relaxed);
    // SAFETY: same instruction, changing only its displacement. The loader
    // also checks the old bytes before writing. Publish only after success.
    match unsafe { vx_loader::patch(at, &LOAD, &new) } {
        Ok(()) => {
            vx_gpu::finer_textures::placed(word);
            tracing::info!(
                mode = picked.unwrap_or("1"),
                "screen textures: enabled with the card memory guard"
            );
        }
        Err(e) => tracing::warn!("screen textures: load unchanged: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn operand(at: usize, code: &[u8]) -> usize {
        let disp = i32::from_le_bytes(code[4..8].try_into().unwrap());
        (at + 8).wrapping_add_signed(disp as isize)
    }

    #[test]
    fn the_load_names_one_and_the_view_reads_the_square() {
        assert_eq!(operand(FACTOR, &LOAD), SITES[2].0);
        let (at, kept) = SITES[4];
        let squared = operand(at + 12, &kept[12..]);
        assert_eq!(operand(at, kept) + 4, squared);
        assert_eq!(operand(SITES[5].0, SITES[5].1), squared);
    }

    #[test]
    fn only_a_reachable_operand_can_replace_the_load() {
        let at = 0x1_4000_0000 + FACTOR;
        for delta in [i32::MIN, -16, 0, 16, i32::MAX] {
            let word = (at + 8usize).wrapping_add_signed(delta as isize);
            let new = redirected(at, word).unwrap();
            assert_eq!(new[..4], LOAD[..4]);
            assert_eq!(operand(at, &new), word);
        }
        assert_eq!(redirected(at, at + 8 + (1 << 31)), None);
        assert_eq!(redirected(at, at + 7 - (1 << 31)), None);
        assert_eq!(redirected(usize::MAX, at), None);
    }

    #[test]
    fn auto_mode_enables_only_on_16gib_vram_and_32gib_ram_when_adaptive_on() {
        // Explicit on words always enable, even on small cards.
        for w in ["1", "on", "yes", "true"] {
            assert!(should_enable(
                Some(w),
                false,
                8 * GIB,
                Some(7 * GIB),
                16 * GIB
            ));
        }
        // Explicit off words, None, and unknown words never enable.
        for w in [
            Some("0"),
            Some("off"),
            Some("no"),
            Some("false"),
            Some("bogus"),
            None,
        ] {
            assert!(!should_enable(w, true, 24 * GIB, Some(22 * GIB), 64 * GIB));
        }
        // Auto mode requires adaptive_on + >= 16 GiB-class VRAM (>= 15 GiB) + >= 13 GiB DXGI budget + >= 32 GiB-class RAM (>= 28 GiB).
        assert!(should_enable(
            Some("auto"),
            true,
            16 * GIB,
            Some(14 * GIB),
            32 * GIB - 512 * (1 << 20),
        ));
        assert!(should_enable(
            Some("auto"),
            true,
            (15 * GIB) + (512 << 20), // real VBIOS-carved 16 GiB card
            None,
            31 * GIB,
        ));
        // Disabled when adaptive hardware switch is off.
        assert!(!should_enable(
            Some("auto"),
            false,
            24 * GIB,
            Some(22 * GIB),
            64 * GIB
        ));
        // Protected on 8 GiB, 10 GiB, and 12 GiB cards.
        for vram_gib in [8u64, 10, 12] {
            assert!(!should_enable(
                Some("auto"),
                true,
                vram_gib * GIB,
                Some((vram_gib - 1) * GIB),
                64 * GIB,
            ));
        }
        // Protected on 16 GiB RAM hosts or when DXGI budget is constrained (< 13 GiB).
        assert!(!should_enable(
            Some("auto"),
            true,
            16 * GIB,
            Some(15 * GIB),
            16 * GIB
        ));
        assert!(!should_enable(
            Some("auto"),
            true,
            16 * GIB,
            Some(10 * GIB),
            32 * GIB
        ));
    }
}
