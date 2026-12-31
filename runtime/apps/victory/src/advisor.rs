//! Startup hardware & driver health advisor for `revive-runtime`.
//!
//! Checks (read-only, sub-millisecond, no admin required):
//! 1. Whether an NVIDIA GPU still has the default 512 MiB shader heap (`0x001ABC0F`),
//!    which can cause `0x887A0005` Device Lost crashes.
//! 2. Whether desktop RAM is running below its SMBIOS rated speed (XMP/EXPO off).
//! 3. Whether Windows virtual-memory commit headroom (`ullAvailPageFile`) is critically
//!    low (`< 10 GiB`, e.g. disabled or undersized pagefile on a 16 GiB PC).
//! 4. Whether a discrete GPU has `< 8 GiB` dedicated VRAM, where `--console series-s`
//!    or `texture_detail = 1 level down` avoids local VRAM oversubscription.
//! 5. Emits one concise `tracing::info!` hardware capability snapshot for run logs.
//!
//! Set `REVIVE_NO_ADVISOR=1` to silence.

/// Minimum recommended available Windows commit headroom (`10 GiB`): the title,
/// shader compiler, and host D3D12 driver commit ~18–22 GiB during gameplay.
const MIN_RECOMMENDED_AVAIL_COMMIT_BYTES: u64 = 10 << 30;

/// Discrete VRAM threshold (`7.5 GiB`, below 8 GiB-class cards) below which
/// Series S budgets or coarser streamed mips are recommended.
const CONSTRAINED_DISCRETE_VRAM_BYTES: u64 = (7 << 30) + (512 << 20);

#[cfg(windows)]
pub fn check(heap: Option<&crate::nvprofile::HeapRead>, own: Option<&str>) {
    let quiet = std::env::var("REVIVE_NO_ADVISOR").is_ok_and(|v| v.trim() == "1");

    let snap = probe_advisor_snapshot();
    tracing::info!(
        cpu_vendor = snap.cpu_vendor,
        physical_cores = snap.physical_cores,
        logical_threads = snap.logical_threads,
        sse4a = snap.has_sse4a,
        clzero = snap.has_clzero,
        mwaitx = snap.has_mwaitx,
        avx512 = snap.has_avx512,
        ram_mib = snap.total_phys_bytes >> 20,
        avail_commit_mib = snap.avail_commit_bytes >> 20,
        gpu_vendor = snap.gpu_vendor,
        vram_mib = snap.dedicated_vram_bytes >> 20,
        dxgi_budget_mib = snap.dxgi_budget_bytes.map(|b| b >> 20),
        uma = snap.is_uma,
        "advisor: host hardware capability snapshot"
    );

    if quiet {
        return;
    }

    // 1. NVIDIA shader heap check
    if let Some(heap) = heap.filter(|read| read.mb.is_none_or(|mb| mb < 1024)) {
        if let Some(mb) = heap.mb.filter(|&mb| mb != 512) {
            eprintln!("[advisor] NVIDIA shader heap is {mb} MiB (below 1024 MiB).");
        } else {
            eprintln!("{}", vx_core::i18n::text("advisor.nv_heap_warn"));
        }
        eprintln!("{}", heap_fix(own, &heap.target));
    }

    // 2. SMBIOS Type 17 RAM speed vs rated speed check (XMP/EXPO off detection)
    if let Some((configured, rated)) = check_ram_below_rated() {
        eprintln!(
            "{}",
            vx_core::i18n::format("advisor.ram_below_rated", &[&configured, &rated])
        );
    }

    // 3. Windows commit / pagefile headroom check
    if let Some((avail_mib, phys_mib)) =
        check_low_commit_headroom(snap.total_phys_bytes, snap.avail_commit_bytes)
    {
        eprintln!(
            "[advisor] Available Windows virtual-memory commit headroom is low ({avail_mib} MiB available on {phys_mib} MiB RAM). \
             Enable a system-managed Windows pagefile so streaming and shader compilation do not hit out-of-memory errors."
        );
    }

    // 4. Below-8 GiB discrete VRAM check
    if let Some(vram_mib) = check_constrained_vram(snap.dedicated_vram_bytes, snap.is_uma) {
        eprintln!(
            "[advisor] Discrete GPU has {vram_mib} MiB dedicated VRAM (below 8 GiB). \
             Use `--console series-s` or set Texture detail to `1 level down` (F10) to prevent VRAM oversubscription."
        );
    }
}

/// Returns `Some((avail_commit_mib, total_phys_mib))` when available Windows
/// commit charge is below [`MIN_RECOMMENDED_AVAIL_COMMIT_BYTES`].
fn check_low_commit_headroom(total_phys_bytes: u64, avail_commit_bytes: u64) -> Option<(u64, u64)> {
    if total_phys_bytes == 0
        || avail_commit_bytes == 0
        || avail_commit_bytes >= MIN_RECOMMENDED_AVAIL_COMMIT_BYTES
    {
        return None;
    }
    Some((avail_commit_bytes >> 20, total_phys_bytes >> 20))
}

/// Returns `Some(dedicated_vram_mib)` when a discrete (non-UMA) GPU has less
/// than 8 GiB-class dedicated VRAM (`< 7.5 GiB`).
fn check_constrained_vram(dedicated_vram_bytes: u64, is_uma: bool) -> Option<u64> {
    if is_uma
        || dedicated_vram_bytes == 0
        || dedicated_vram_bytes >= CONSTRAINED_DISCRETE_VRAM_BYTES
    {
        return None;
    }
    Some(dedicated_vram_bytes >> 20)
}

#[cfg(windows)]
struct AdvisorSnapshot {
    cpu_vendor: &'static str,
    physical_cores: usize,
    logical_threads: usize,
    has_sse4a: bool,
    has_clzero: bool,
    has_mwaitx: bool,
    has_avx512: bool,
    total_phys_bytes: u64,
    avail_commit_bytes: u64,
    gpu_vendor: &'static str,
    dedicated_vram_bytes: u64,
    dxgi_budget_bytes: Option<u64>,
    is_uma: bool,
}

#[cfg(windows)]
fn probe_advisor_snapshot() -> AdvisorSnapshot {
    use std::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let logical_threads = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1);
    let physical_cores =
        vx_hle::modules::placement::physical_core_count().unwrap_or(logical_threads);

    #[cfg(target_arch = "x86_64")]
    let (cpu_vendor, has_sse4a, has_clzero, has_mwaitx, has_avx512) = {
        let leaf0 = std::arch::x86_64::__cpuid(0);
        let mut vendor_bytes = [0u8; 12];
        vendor_bytes[0..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
        vendor_bytes[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
        vendor_bytes[8..12].copy_from_slice(&leaf0.ecx.to_le_bytes());
        let vendor = match &vendor_bytes {
            b"AuthenticAMD" => "amd",
            b"GenuineIntel" => "intel",
            _ => "other",
        };
        let max_ext = std::arch::x86_64::__cpuid(0x8000_0000).eax;
        let ext1_ecx = if max_ext >= 0x8000_0001 {
            std::arch::x86_64::__cpuid(0x8000_0001).ecx
        } else {
            0
        };
        let sse4a = (ext1_ecx & (1 << 6)) != 0;
        let mwaitx = (ext1_ecx & (1 << 29)) != 0;
        let clzero =
            max_ext >= 0x8000_0008 && (std::arch::x86_64::__cpuid(0x8000_0008).ebx & 1) != 0;
        let avx512 = std::arch::is_x86_feature_detected!("avx512f")
            && std::arch::is_x86_feature_detected!("avx512vl")
            && std::arch::is_x86_feature_detected!("avx512bw");
        (vendor, sse4a, clzero, mwaitx, avx512)
    };
    #[cfg(not(target_arch = "x86_64"))]
    let (cpu_vendor, has_sse4a, has_clzero, has_mwaitx, has_avx512) =
        ("other", false, false, false, false);

    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwLength` matches `MEMORYSTATUSEX`.
    let (total_phys_bytes, avail_commit_bytes) = if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 {
        (mem.ullTotalPhys, mem.ullAvailPageFile)
    } else {
        (0, 0)
    };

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

    #[repr(C)]
    struct DxgiQueryVideoMemoryInfo {
        budget: u64,
        current_usage: u64,
        available_for_reservation: u64,
        current_reservation: u64,
    }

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

    let mut gpu_vendor = "unknown";
    let mut dedicated_vram_bytes = 0u64;
    let mut dxgi_budget_bytes = None;
    let mut is_uma = false;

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
    // SAFETY: read-only DXGI adapter enumeration via system `dxgi.dll`.
    unsafe {
        let dxgi = LoadLibraryW(wide.as_ptr());
        if !dxgi.is_null()
            && let Some(proc) = GetProcAddress(dxgi, c"CreateDXGIFactory1".as_ptr().cast())
        {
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
                let f: unsafe extern "system" fn(
                    *mut c_void,
                    *const Guid,
                    *mut *mut c_void,
                ) -> i32 = std::mem::transmute(vfn(obj, 0));
                f(obj, iid, out)
            };

            let mut factory1: *mut c_void = std::ptr::null_mut();
            if create_factory(&IID_FACTORY1, &mut factory1) >= 0 && !factory1.is_null() {
                let mut factory6: *mut c_void = std::ptr::null_mut();
                let has_f6 = qi(factory1, &IID_FACTORY6, &mut factory6) >= 0 && !factory6.is_null();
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
                        enum_pref(factory6, idx, 2, &IID_ADAPTER1, &mut adapter)
                    } else {
                        let enum1: unsafe extern "system" fn(
                            *mut c_void,
                            u32,
                            *mut *mut c_void,
                        ) -> i32 = std::mem::transmute(vfn(factory1, 12));
                        enum1(factory1, idx, &mut adapter)
                    };
                    if hr < 0 || adapter.is_null() {
                        break;
                    }
                    let mut desc: DxgiAdapterDesc1 = std::mem::zeroed();
                    let get_desc1: unsafe extern "system" fn(
                        *mut c_void,
                        *mut DxgiAdapterDesc1,
                    ) -> i32 = std::mem::transmute(vfn(adapter, 10));
                    if get_desc1(adapter, &mut desc) >= 0
                        && desc.vendor_id != 0
                        && desc.vendor_id != 0x1414
                        && (desc.flags & 2) == 0
                    {
                        let vram = desc.dedicated_video_memory as u64;
                        if gpu_vendor == "unknown" || vram > dedicated_vram_bytes {
                            gpu_vendor = match desc.vendor_id {
                                0x10DE => "nvidia",
                                0x1002 => "amd",
                                0x8086 => "intel",
                                _ => "other",
                            };
                            dedicated_vram_bytes = vram;
                            is_uma = vram < (1 << 30) && desc.shared_system_memory >= (2 << 30);
                            let mut adapter3: *mut c_void = std::ptr::null_mut();
                            if qi(adapter, &IID_ADAPTER3, &mut adapter3) >= 0 && !adapter3.is_null()
                            {
                                let mut info: DxgiQueryVideoMemoryInfo = std::mem::zeroed();
                                let query_mem: unsafe extern "system" fn(
                                    *mut c_void,
                                    u32,
                                    u32,
                                    *mut DxgiQueryVideoMemoryInfo,
                                )
                                    -> i32 = std::mem::transmute(vfn(adapter3, 14));
                                if query_mem(adapter3, 0, 0, &mut info) >= 0 && info.budget > 0 {
                                    dxgi_budget_bytes = Some(info.budget);
                                }
                                release(adapter3);
                            }
                            if has_f6 && vram >= (1 << 30) {
                                release(adapter);
                                break;
                            }
                        }
                    }
                    release(adapter);
                }
                release(factory6);
                release(factory1);
            }
        }
    }

    AdvisorSnapshot {
        cpu_vendor,
        physical_cores,
        logical_threads,
        has_sse4a,
        has_clzero,
        has_mwaitx,
        has_avx512,
        total_phys_bytes,
        avail_commit_bytes,
        gpu_vendor,
        dedicated_vram_bytes,
        dxgi_budget_bytes,
        is_uma,
    }
}

#[cfg(windows)]
fn heap_fix(own: Option<&str>, target: &crate::nvprofile::HeapTarget) -> String {
    use crate::nvprofile::HeapTarget;

    if *target == HeapTarget::ByPath {
        return "[advisor] The executable path resolves differently from its basename. Check the path in NVIDIA Profile Inspector.".to_owned();
    }

    let exe = own.unwrap_or(r".\revive-runtime.exe");
    let exe = if exe
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || r"\:/._-".contains(c))
    {
        exe.to_owned()
    } else {
        format!(
            "& '{}'",
            exe.replace('\'', "''")
                .replace('\u{2018}', "\u{2018}\u{2018}")
                .replace('\u{2019}', "\u{2019}\u{2019}")
        )
    };
    let command = format!("{exe} nv-profile --mb 2048 --isolate-dxcache");
    match target {
        HeapTarget::Ours => format!("[advisor] Run from an Administrator PowerShell: {command}"),
        HeapTarget::Existing(name) => format!(
            "[advisor] This executable belongs to NVIDIA profile {name:?}. Reassign it in NVIDIA Profile Inspector, \
             or update the shared profile from an Administrator PowerShell using {command} --allow-existing-profile"
        ),
        HeapTarget::ByPath => unreachable!("handled above"),
    }
}

/// Reads SMBIOS Type 17 (Memory Device) tables via `GetSystemFirmwareTable('RSMB', 0)`.
/// Returns `Some((configured_mts, rated_mts))` if any populated DIMM is running
/// meaningfully below its rated speed (e.g., 2133 vs 3200 MT/s).
#[cfg(windows)]
fn check_ram_below_rated() -> Option<(u16, u16)> {
    const RSMB: u32 = u32::from_be_bytes(*b"RSMB");
    unsafe extern "system" {
        fn GetSystemFirmwareTable(provider: u32, id: u32, buf: *mut u8, size: u32) -> u32;
    }
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) };
    if !(16..=4 * 1024 * 1024).contains(&size) {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let got = unsafe { GetSystemFirmwareTable(RSMB, 0, buf.as_mut_ptr(), size) };
    if got < 16 || got > size {
        return None;
    }
    // RawSMBIOSData header is 8 bytes; table data starts at offset 8.
    parse_smbios_ram_below_rated(&buf[8..got as usize])
}

/// Parses raw SMBIOS table bytes (after the 8-byte `RawSMBIOSData` header)
/// for Type 17 (Memory Device) entries running meaningfully below their rated
/// speed.
fn parse_smbios_ram_below_rated(data: &[u8]) -> Option<(u16, u16)> {
    let mut i = 0usize;
    let mut worst: Option<(u16, u16)> = None;
    while i + 4 <= data.len() {
        let kind = data[i];
        let len = data[i + 1] as usize;
        if len < 4 || i + len > data.len() {
            break;
        }
        // SMBIOS Type 17: Memory Device
        // Offset 0x0C: Size (u16; 0 = empty slot, 0xFFFF = unknown)
        // Offset 0x15: Speed (rated MT/s, u16)
        // Offset 0x20: Configured Memory Speed (MT/s, u16, SMBIOS 2.7+)
        if kind == 17 && len >= 0x22 {
            let mem_size = u16::from_le_bytes([data[i + 0x0C], data[i + 0x0D]]);
            let rated = u16::from_le_bytes([data[i + 0x15], data[i + 0x16]]);
            let configured = u16::from_le_bytes([data[i + 0x20], data[i + 0x21]]);
            if mem_size != 0
                && mem_size != 0xFFFF
                && (2400..20000).contains(&rated)
                && configured >= 1600
                && configured.saturating_add(200) < rated
            {
                worst = Some(match worst {
                    Some((c, r)) if c <= configured => (c, r),
                    _ => (configured, rated),
                });
            }
        }
        // Advance past formatted area + double-NUL string section.
        let mut j = i + len;
        let mut terminated = false;
        while j + 1 < data.len() {
            if data[j] == 0 && data[j + 1] == 0 {
                j += 2;
                terminated = true;
                break;
            }
            j += 1;
        }
        if !terminated {
            break;
        }
        i = j;
    }
    worst
}

#[cfg(test)]
mod tests {
    use super::{check_constrained_vram, check_low_commit_headroom, parse_smbios_ram_below_rated};

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;

    fn type17(mem_size: u16, rated: u16, configured: u16, strings: &[u8]) -> Vec<u8> {
        let mut t = vec![0u8; 0x28];
        t[0] = 17;
        t[1] = t.len() as u8;
        t[0x0C..0x0E].copy_from_slice(&mem_size.to_le_bytes());
        t[0x15..0x17].copy_from_slice(&rated.to_le_bytes());
        t[0x20..0x22].copy_from_slice(&configured.to_le_bytes());
        if strings.is_empty() {
            t.extend_from_slice(&[0, 0]);
        } else {
            t.extend_from_slice(strings);
            t.push(0);
        }
        t
    }

    #[test]
    fn detects_xmp_off_and_picks_slowest_populated_dimm() {
        let mut table = Vec::new();
        table.extend_from_slice(&[0, 8, 0, 0, 0, 0, 0, 0]);
        table.extend_from_slice(b"BIOS\0\0");
        table.extend_from_slice(&type17(16384, 3200, 3200, b"DIMM_A1\0"));
        assert_eq!(parse_smbios_ram_below_rated(&table), None);

        table.extend_from_slice(&type17(16384, 3600, 2666, b"DIMM_A2\0"));
        table.extend_from_slice(&type17(16384, 3200, 2133, b"DIMM_B2\0"));
        assert_eq!(parse_smbios_ram_below_rated(&table), Some((2133, 3200)));
    }

    #[test]
    fn ignores_empty_and_unknown_size_slots() {
        let mut table = Vec::new();
        table.extend_from_slice(&type17(0, 3200, 2133, &[]));
        table.extend_from_slice(&type17(0xFFFF, 3200, 2133, &[]));
        assert_eq!(parse_smbios_ram_below_rated(&table), None);
    }

    #[test]
    fn ignores_out_of_range_configured_speeds_without_overflowing() {
        for configured in [u16::MAX - 100, u16::MAX] {
            let table = type17(16384, 3200, configured, &[]);
            assert_eq!(parse_smbios_ram_below_rated(&table), None);
        }
    }

    #[test]
    fn handles_truncated_and_malformed_tables_without_panicking() {
        assert_eq!(parse_smbios_ram_below_rated(&[]), None);
        assert_eq!(parse_smbios_ram_below_rated(&[17, 2, 0, 0]), None);
        assert_eq!(parse_smbios_ram_below_rated(&[17, 0x28, 0, 0, 0, 0]), None);
        let mut unterminated = type17(16384, 3200, 2133, &[]);
        unterminated.pop();
        assert_eq!(
            parse_smbios_ram_below_rated(&unterminated),
            Some((2133, 3200))
        );
    }

    #[test]
    fn commit_headroom_and_vram_advisors_flag_only_genuinely_constrained_hosts() {
        // Healthy >= 10 GiB available commit headroom produces no warning.
        assert_eq!(check_low_commit_headroom(16 * GIB, 10 * GIB), None);
        assert_eq!(check_low_commit_headroom(32 * GIB, 24 * GIB), None);
        assert_eq!(check_low_commit_headroom(0, 4 * GIB), None);
        assert_eq!(check_low_commit_headroom(16 * GIB, 0), None);
        // Disabled/undersized pagefile (< 10 GiB available commit) warns with MiB figures.
        assert_eq!(
            check_low_commit_headroom(16 * GIB, 6 * GIB),
            Some((6 * 1024, 16 * 1024))
        );

        // 8 GiB-class (even VBIOS-carved 7.8 GiB), 12 GiB, 16 GiB, and UMA produce no discrete VRAM warning.
        assert_eq!(check_constrained_vram(8 * GIB - 200 * MIB, false), None);
        assert_eq!(check_constrained_vram(12 * GIB, false), None);
        assert_eq!(check_constrained_vram(512 * MIB, true), None);
        assert_eq!(check_constrained_vram(0, false), None);
        // 6 GiB discrete card triggers the Series S / texture_detail advisory.
        assert_eq!(check_constrained_vram(6 * GIB, false), Some(6 * 1024));
    }
}

#[cfg(all(test, windows))]
#[test]
fn heap_advice_matches_the_driver_lookup() {
    use crate::nvprofile::HeapTarget;

    let path = Some(r"C:\My Games\O'Neil\revive-runtime.exe");
    let ours = heap_fix(path, &HeapTarget::Ours);
    assert!(ours.ends_with(
        r"& 'C:\My Games\O''Neil\revive-runtime.exe' nv-profile --mb 2048 --isolate-dxcache"
    ));
    let existing = heap_fix(path, &HeapTarget::Existing("Other Game".to_owned()));
    assert!(existing.contains("Other Game"));
    assert!(existing.ends_with("--allow-existing-profile"));
    assert!(!heap_fix(path, &HeapTarget::ByPath).contains("nv-profile"));
}
