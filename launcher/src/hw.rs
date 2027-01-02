//! Hardware detection: pure data out.
//!
//! [`detect`] asks Windows (DXGI, `GetLogicalProcessorInformationEx`,
//! `GlobalMemoryStatusEx`, `EnumDisplaySettingsW`, CPUID); everything that
//! interprets the answers (GPU family, iGPU, adapter choice, V-Cache CCD) is a
//! pure function over plain structs so that it can be unit-tested with
//! synthetic machines.

use serde::{Deserialize, Serialize};

pub const GIB: u64 = 1 << 30;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HardwareInfo {
    pub gpus: Vec<GpuInfo>,
    /// Index into `gpus` of the adapter the launcher picks (see [`select_gpu`]).
    pub selected_gpu: Option<usize>,
    pub cpu: CpuInfo,
    pub memory: MemoryInfo,
    pub monitor: Option<MonitorInfo>,
}

impl HardwareInfo {
    pub fn gpu(&self) -> Option<&GpuInfo> {
        self.selected_gpu.and_then(|i| self.gpus.get(i))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GpuInfo {
    /// Zero-based index in `IDXGIFactory1::EnumAdapters1` order: what the
    /// runtime's `VICTORY_D3D12_ADAPTER` matches a number against.
    pub dxgi_index: u32,
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub dedicated_vram: u64,
    pub shared_memory: u64,
    pub software: bool,
    pub integrated: bool,
    /// Position in `EnumAdapterByGpuPreference(HIGH_PERFORMANCE)` order.
    pub high_performance_rank: Option<u32>,
    /// User-mode driver version, `a.b.c.d`.
    pub driver_version: Option<String>,
    pub family: GpuFamily,
    /// D3D12 `ARCHITECTURE1.UMA`: the GPU shares system memory (an APU). Probed
    /// for AMD adapters only; false when the probe fails or is skipped.
    #[serde(default)]
    pub uma: bool,
}

impl GpuInfo {
    /// An NVIDIA RTX card: the ones DLSS runs on (a GTX has no cores for it).
    pub fn is_rtx(&self) -> bool {
        self.vendor_id == VENDOR_NVIDIA && self.name.to_ascii_lowercase().contains("rtx")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GpuFamily {
    AmdRdna4,
    AmdRdna3,
    AmdRdna2,
    AmdOther,
    NvidiaBlackwell,
    NvidiaAda,
    NvidiaAmpere,
    NvidiaTuring,
    NvidiaOther,
    IntelArc,
    IntelOther,
    Microsoft,
    #[default]
    Unknown,
}

impl GpuFamily {
    pub fn label(self) -> &'static str {
        match self {
            Self::AmdRdna4 => "AMD RDNA 4",
            Self::AmdRdna3 => "AMD RDNA 3",
            Self::AmdRdna2 => "AMD RDNA 2",
            Self::AmdOther => "AMD (older)",
            Self::NvidiaBlackwell => "NVIDIA Blackwell",
            Self::NvidiaAda => "NVIDIA Ada",
            Self::NvidiaAmpere => "NVIDIA Ampere",
            Self::NvidiaTuring => "NVIDIA Turing",
            Self::NvidiaOther => "NVIDIA",
            Self::IntelArc => "Intel Arc",
            Self::IntelOther => "Intel",
            Self::Microsoft => "Microsoft (software)",
            Self::Unknown => "unknown",
        }
    }

    /// AMD's SDK offers FSR 4 for RDNA 4 only; the runtime falls back to FSR 3.1 elsewhere.
    pub fn fsr4_eligible(self) -> bool {
        self == Self::AmdRdna4
    }

    pub fn fsr_label(self) -> &'static str {
        if self.fsr4_eligible() {
            "FSR 4.1.2"
        } else {
            "FSR 3.1 (fallback)"
        }
    }
}

pub const VENDOR_AMD: u32 = 0x1002;

/// Strix Halo (Ryzen AI Max, Radeon 8050S/8060S): the one APU class whose
/// unified memory is big and fast enough to size as a Series X. Its device id
/// and names as neon-agi/tequila `3b383a4` gives them (`amdgen.rs`).
pub fn is_strix_halo(vendor: u32, device: u32, name: &str) -> bool {
    vendor == VENDOR_AMD && (device == 0x1586 || name.contains("8060S") || name.contains("8050S"))
}

/// Whether the process runs under Wine/Proton (Steam Deck): `ntdll.dll` exports
/// `wine_get_version`. Cached.
#[cfg(windows)]
pub fn on_wine() -> bool {
    use std::sync::OnceLock;
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::core::{s, w};
    static WINE: OnceLock<bool> = OnceLock::new();
    *WINE.get_or_init(|| {
        // SAFETY: ntdll is loaded in every Windows process; the lookup is by a constant name.
        unsafe { GetModuleHandleW(w!("ntdll.dll")).is_ok_and(|h| GetProcAddress(h, s!("wine_get_version")).is_some()) }
    })
}

#[cfg(not(windows))]
pub fn on_wine() -> bool {
    false
}

/// Unified-memory sizing applies to AMD APUs on native Windows only (Intel
/// iGPUs and Proton/Steam Deck keep today's sizing).
pub fn uma_in_scope(gpu: &GpuInfo) -> bool {
    uma_in_scope_on(gpu, on_wine())
}

pub fn uma_in_scope_on(gpu: &GpuInfo, wine: bool) -> bool {
    gpu.uma && gpu.vendor_id == VENDOR_AMD && !wine
}

/// The memory a unified-memory GPU can use, from its BIOS carveout (`dedicated`)
/// and the shared system memory (`shared`): the larger of the carveout and
/// 12 GiB, bounded by the carveout plus half the shared pool (so below 12 GiB
/// where that is less). 0 (no cap) when `shared` is unknown.
///
/// Must stay identical to `uma_budget_cap` in `runtime/crates/vx-gpu/src/cardmem.rs`
/// (the launcher cannot depend on vx-gpu): both sides size from the same figure.
/// Ported from neon-agi/tequila `3b383a4` (GPL-3.0-or-later).
pub fn uma_budget_cap(dedicated: u64, shared: u64) -> u64 {
    if shared == 0 {
        return 0;
    }
    dedicated.max(12 * GIB).min(dedicated.saturating_add(shared / 2))
}

/// The memory the console and stream budget are sized from.
pub fn sizing_memory(gpu: &GpuInfo) -> u64 {
    sizing_memory_on(gpu, on_wine())
}

pub fn sizing_memory_on(gpu: &GpuInfo, wine: bool) -> u64 {
    if !uma_in_scope_on(gpu, wine) {
        return gpu.dedicated_vram;
    }
    match uma_budget_cap(gpu.dedicated_vram, gpu.shared_memory) {
        0 => gpu.dedicated_vram,
        cap => cap,
    }
}
pub const VENDOR_NVIDIA: u32 = 0x10DE;
pub const VENDOR_INTEL: u32 = 0x8086;
pub const VENDOR_MICROSOFT: u32 = 0x1414;

/// The GPU family from PCI vendor and device id, with the marketing name as a fallback.
pub fn gpu_family(vendor: u32, device: u32, name: &str) -> GpuFamily {
    let n = name.to_ascii_lowercase();
    match vendor {
        VENDOR_AMD => {
            // Navi 4x (RX 9000): 0x75xx. Navi 3x (RX 7000): 0x744x-0x74ff.
            // Navi 2x (RX 6000): 0x73A0-0x73FF; below it in 0x73xx are Navi 1x (RX 5000,
            // RDNA 1: 0x7310-0x731F Navi 10, 0x7340-0x734F Navi 14, 0x7360-0x736F Navi 12),
            // which have no mesh shaders. Integrated RDNA 2/3 parts (0x15xx, 0x16xx) are
            // classified by name further down; Strix Halo (0x1586) as RDNA 3.
            match device {
                0x7500..=0x75FF => GpuFamily::AmdRdna4,
                0x7440..=0x74FF => GpuFamily::AmdRdna3,
                0x73A0..=0x73FF => GpuFamily::AmdRdna2,
                0x7310..=0x739F => GpuFamily::AmdOther,
                // Strix Halo (Radeon 8050S/8060S) is RDNA 3.5, with mesh shaders.
                _ if is_strix_halo(vendor, device, name) => GpuFamily::AmdRdna3,
                _ if n.contains("rx 5") => GpuFamily::AmdOther,
                _ if n.contains("rx 9") => GpuFamily::AmdRdna4,
                _ if n.contains("rx 7") => GpuFamily::AmdRdna3,
                _ if n.contains("rx 6") => GpuFamily::AmdRdna2,
                // Ryzen 7000/9000 desktop iGPU (Raphael / Granite Ridge) is RDNA 2.
                0x164E | 0x13C0 => GpuFamily::AmdRdna2,
                _ => GpuFamily::AmdOther,
            }
        }
        VENDOR_NVIDIA => {
            if n.contains("rtx 50") || n.contains("rtx pro") {
                GpuFamily::NvidiaBlackwell
            } else if n.contains("rtx 40") || n.contains(" ada") {
                GpuFamily::NvidiaAda
            } else if n.contains("rtx 30") || n.contains("rtx a") {
                GpuFamily::NvidiaAmpere
            } else if n.contains("rtx 20") || n.contains("gtx 16") {
                GpuFamily::NvidiaTuring
            } else {
                GpuFamily::NvidiaOther
            }
        }
        VENDOR_INTEL => {
            if n.contains("arc") {
                GpuFamily::IntelArc
            } else {
                GpuFamily::IntelOther
            }
        }
        VENDOR_MICROSOFT => GpuFamily::Microsoft,
        _ => GpuFamily::Unknown,
    }
}

/// Is this an integrated GPU? DXGI has no flag for it; an iGPU has little or
/// no dedicated memory (a carve-out of up to ~2 GB), and AMD/Intel iGPUs have
/// generic names ("AMD Radeon(TM) Graphics", "Intel(R) UHD Graphics").
pub fn looks_integrated(vendor: u32, name: &str, dedicated_vram: u64) -> bool {
    let n = name.to_ascii_lowercase();
    let generic_name = match vendor {
        VENDOR_AMD => {
            !(n.contains(" rx ")
                || n.contains("pro w")
                || n.contains("instinct")
                || n.contains("vega 56")
                || n.contains("vega 64"))
                && (n.contains("graphics") || n.contains("vega"))
        }
        VENDOR_INTEL => !n.contains("arc") && (n.contains("uhd") || n.contains("iris") || n.contains("hd graphics")),
        _ => false,
    };
    generic_name || (vendor != VENDOR_NVIDIA && dedicated_vram < 2 * GIB && vendor != VENDOR_MICROSOFT)
}

/// The adapter whose UMA fact is probed: the selected one, only when it is AMD, not
/// software, and integrated-looking or Strix Halo.
pub fn probe_target(gpus: &[GpuInfo], selected: Option<usize>) -> Option<usize> {
    let i = selected?;
    let g = gpus.get(i)?;
    (g.vendor_id == VENDOR_AMD && !g.software && (g.integrated || is_strix_halo(g.vendor_id, g.device_id, &g.name)))
        .then_some(i)
}

/// The adapter to run on: never a software adapter; a discrete card when
/// there is one; most dedicated VRAM first, then the system's high-performance order.
pub fn select_gpu(gpus: &[GpuInfo]) -> Option<usize> {
    let hardware: Vec<usize> = (0..gpus.len()).filter(|&i| !gpus[i].software).collect();
    let discrete: Vec<usize> = hardware.iter().copied().filter(|&i| !gpus[i].integrated).collect();
    let pool = if discrete.is_empty() { hardware } else { discrete };
    pool.into_iter().max_by(|&a, &b| {
        let (ga, gb) = (&gpus[a], &gpus[b]);
        ga.dedicated_vram.cmp(&gb.dedicated_vram).then_with(|| {
            // Lower rank = more preferred.
            let ra = ga.high_performance_rank.unwrap_or(u32::MAX);
            let rb = gb.high_performance_rank.unwrap_or(u32::MAX);
            rb.cmp(&ra)
        })
    })
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CpuInfo {
    pub name: String,
    pub physical_cores: u32,
    pub logical_processors: u32,
    /// One entry per L3 cache: which logical processors share it.
    pub l3: Vec<L3Cache>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct L3Cache {
    pub size_bytes: u64,
    /// Global logical-processor numbers (group * 64 + bit).
    pub logical: Vec<u32>,
}

/// Where the big L3 is on an AMD X3D part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VCache {
    pub size_bytes: u64,
    pub logical: Vec<u32>,
    /// Two or more L3s of different sizes (9950X3D/7950X3D): thread placement matters.
    pub asymmetric: bool,
}

impl CpuInfo {
    pub fn is_x3d_name(&self) -> bool {
        self.name.to_ascii_uppercase().contains("X3D")
    }

    /// The V-Cache CCD: on a part with L3s of different sizes, the largest;
    /// on a single-CCD X3D part (by name), the one L3.
    pub fn vcache(&self) -> Option<VCache> {
        let biggest = self.l3.iter().max_by_key(|c| c.size_bytes)?;
        let smallest = self.l3.iter().map(|c| c.size_bytes).min().unwrap_or(0);
        let asymmetric = self.l3.len() >= 2 && biggest.size_bytes > smallest.saturating_mul(3) / 2;
        if asymmetric || (self.is_x3d_name() && biggest.size_bytes >= 64 << 20) {
            Some(VCache {
                size_bytes: biggest.size_bytes,
                logical: biggest.logical.clone(),
                asymmetric,
            })
        } else {
            None
        }
    }
}

/// `0-7,16-23` from a sorted list of numbers.
pub fn ranges(list: &[u32]) -> String {
    let mut out = Vec::new();
    let mut i = 0;
    while i < list.len() {
        let start = list[i];
        let mut end = start;
        while i + 1 < list.len() && list[i + 1] == end + 1 {
            i += 1;
            end = list[i];
        }
        out.push(if start == end {
            format!("{start}")
        } else {
            format!("{start}-{end}")
        });
        i += 1;
    }
    out.join(",")
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct MemoryInfo {
    pub total_bytes: u64,
    pub available_bytes: u64,
    /// The commit limit (RAM and page files) and what is left of it, at
    /// the look (`ullTotalPageFile`, `ullAvailPageFile`); 0: not known.
    #[serde(default)]
    pub commit_limit_bytes: u64,
    #[serde(default)]
    pub commit_free_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

pub fn gib(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / GIB as f64)
}

/// A human-readable summary (for `--print-profile` and the GUI).
pub fn summary(hw: &HardwareInfo) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    for g in &hw.gpus {
        let picked = hw.selected_gpu.is_some_and(|i| hw.gpus[i].dxgi_index == g.dxgi_index);
        let mut kind = Vec::new();
        if g.software {
            kind.push("software");
        }
        if g.integrated {
            kind.push("integrated");
        } else if !g.software {
            kind.push("discrete");
        }
        rows.push((
            format!("{} GPU {}", if picked { "*" } else { " " }, g.dxgi_index),
            format!(
                "{} [{:04X}:{:04X}] {} VRAM, {}, {}{}{}",
                g.name,
                g.vendor_id,
                g.device_id,
                gib(g.dedicated_vram),
                kind.join("/"),
                g.family.label(),
                g.high_performance_rank
                    .map(|r| format!(", high-perf rank {r}"))
                    .unwrap_or_default(),
                g.driver_version
                    .as_deref()
                    .map(|d| format!(", driver {d}"))
                    .unwrap_or_default()
            ),
        ));
    }
    if hw.gpu().is_some_and(|g| g.uma) {
        rows.push(("  Memory".into(), "Unified memory (APU)".into()));
    }
    let c = &hw.cpu;
    rows.push((
        "  CPU".into(),
        format!(
            "{} ({} cores / {} threads)",
            c.name, c.physical_cores, c.logical_processors
        ),
    ));
    for (i, l3) in c.l3.iter().enumerate() {
        rows.push((
            format!("  L3 #{i}"),
            format!("{} MB shared by LP {}", l3.size_bytes >> 20, ranges(&l3.logical)),
        ));
    }
    match c.vcache() {
        Some(v) => rows.push((
            "  V-Cache".into(),
            format!(
                "{} MB on LP {}{}",
                v.size_bytes >> 20,
                ranges(&v.logical),
                if v.asymmetric {
                    " (asymmetric: one CCD has it)"
                } else {
                    ""
                }
            ),
        )),
        None => rows.push(("  V-Cache".into(), "none".into())),
    }
    rows.push((
        "  RAM".into(),
        format!(
            "{} total, {} available",
            gib(hw.memory.total_bytes),
            gib(hw.memory.available_bytes)
        ),
    ));
    match hw.monitor {
        Some(m) => rows.push((
            "  Monitor".into(),
            format!("{}x{} @ {} Hz (primary)", m.width, m.height, m.refresh_hz),
        )),
        None => rows.push(("  Monitor".into(), "unknown".into())),
    }
    rows
}

// ---------------------------------------------------------------------------
// Windows queries.

#[cfg(windows)]
pub fn detect() -> HardwareInfo {
    let mut gpus = win::gpus();
    let selected_gpu = select_gpu(&gpus);
    // The UMA probe creates a D3D12 device (~85 ms), so it runs once, for the adapter
    // `select_gpu` picks only (the launcher has no manual GPU pick); every other adapter
    // keeps `uma = false`: today's behaviour.
    if let Some(i) = probe_target(&gpus, selected_gpu) {
        gpus[i].uma = win::probe_uma_at(gpus[i].dxgi_index);
    }
    HardwareInfo {
        selected_gpu,
        gpus,
        cpu: win::cpu(),
        memory: win::memory(),
        monitor: win::monitor(),
    }
}

#[cfg(not(windows))]
pub fn detect() -> HardwareInfo {
    HardwareInfo::default()
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    use windows::Win32::System::SystemInformation::*;
    use windows::core::{Interface, PCWSTR};

    /// D3D12 `ARCHITECTURE1.UMA` of `adapter`; any failure is "not UMA". Skipped
    /// under Wine, where the D3D12 device is vkd3d's and the sizing stays as before.
    fn probe_uma(adapter: &IDXGIAdapter1) -> bool {
        if on_wine() {
            return false;
        }
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: device creation on a live adapter, then a plain feature query into a sized struct.
        unsafe {
            if D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_11_0, &mut device).is_err() {
                return false;
            }
            let Some(device) = device else { return false };
            let mut arch = D3D12_FEATURE_DATA_ARCHITECTURE1::default();
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_ARCHITECTURE1,
                    (&raw mut arch).cast(),
                    std::mem::size_of::<D3D12_FEATURE_DATA_ARCHITECTURE1>() as u32,
                )
                .is_ok()
                && arch.UMA.as_bool()
        }
    }

    /// The UMA fact of the adapter at `dxgi_index` (re-opened by index); false on any failure.
    pub fn probe_uma_at(dxgi_index: u32) -> bool {
        // SAFETY: plain DXGI factory and adapter query.
        unsafe {
            CreateDXGIFactory1::<IDXGIFactory1>()
                .and_then(|f| f.EnumAdapters1(dxgi_index))
                .is_ok_and(|a| probe_uma(&a))
        }
    }

    pub fn gpus() -> Vec<GpuInfo> {
        let mut out = Vec::new();
        // SAFETY: plain DXGI factory and adapter queries.
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
                return out;
            };
            let mut index = 0;
            while let Ok(adapter) = factory.EnumAdapters1(index) {
                if let Ok(desc) = adapter.GetDesc1() {
                    let name = String::from_utf16_lossy(&desc.Description)
                        .trim_end_matches('\0')
                        .trim()
                        .to_owned();
                    let software = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0
                        || (desc.VendorId == VENDOR_MICROSOFT && desc.DeviceId == 0x8C);
                    let dedicated = desc.DedicatedVideoMemory as u64;
                    let driver_version = adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok().map(|v| {
                        let v = v as u64;
                        format!(
                            "{}.{}.{}.{}",
                            v >> 48,
                            (v >> 32) & 0xFFFF,
                            (v >> 16) & 0xFFFF,
                            v & 0xFFFF
                        )
                    });
                    let integrated = !software && looks_integrated(desc.VendorId, &name, dedicated);
                    out.push(GpuInfo {
                        dxgi_index: index,
                        family: gpu_family(desc.VendorId, desc.DeviceId, &name),
                        integrated,
                        name,
                        vendor_id: desc.VendorId,
                        device_id: desc.DeviceId,
                        dedicated_vram: dedicated,
                        shared_memory: desc.SharedSystemMemory as u64,
                        software,
                        high_performance_rank: None,
                        driver_version,
                        uma: false,
                    });
                }
                index += 1;
            }
            // The system's high-performance order, matched back by LUID.
            if let Ok(f6) = factory.cast::<IDXGIFactory6>() {
                let mut rank = 0;
                while let Ok(adapter) =
                    f6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(rank, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
                {
                    if let Ok(desc) = adapter.GetDesc1() {
                        let luid = desc.AdapterLuid;
                        let mut i = 0;
                        while let Ok(a) = factory.EnumAdapters1(i) {
                            if let Ok(d) = a.GetDesc1()
                                && d.AdapterLuid.LowPart == luid.LowPart
                                && d.AdapterLuid.HighPart == luid.HighPart
                                && let Some(g) = out.iter_mut().find(|g| g.dxgi_index == i)
                                && g.high_performance_rank.is_none()
                            {
                                g.high_performance_rank = Some(rank);
                            }
                            i += 1;
                        }
                    }
                    rank += 1;
                }
            }
        }
        out
    }

    fn cpu_brand() -> String {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::__cpuid;
            // SAFETY: CPUID is available on every x86-64 processor.
            let max = __cpuid(0x8000_0000).eax;
            if max >= 0x8000_0004 {
                let mut bytes = Vec::with_capacity(48);
                for leaf in 0x8000_0002u32..=0x8000_0004 {
                    let r = __cpuid(leaf);
                    for reg in [r.eax, r.ebx, r.ecx, r.edx] {
                        bytes.extend_from_slice(&reg.to_le_bytes());
                    }
                }
                return String::from_utf8_lossy(&bytes)
                    .trim_matches(char::from(0))
                    .trim()
                    .to_owned();
            }
        }
        "unknown CPU".to_owned()
    }

    /// Every record of one relationship kind, as raw bytes per record.
    fn records(kind: LOGICAL_PROCESSOR_RELATIONSHIP) -> Vec<Vec<u8>> {
        let mut len = 0u32;
        // SAFETY: the first call asks for the size; the second fills a buffer of that size.
        unsafe {
            let _ = GetLogicalProcessorInformationEx(kind, None, &mut len);
            if len == 0 {
                return Vec::new();
            }
            // u64 storage keeps the records 8-byte aligned.
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            let ptr = buf.as_mut_ptr().cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>();
            if GetLogicalProcessorInformationEx(kind, Some(ptr), &mut len).is_err() {
                return Vec::new();
            }
            let bytes = std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), len as usize);
            let mut out = Vec::new();
            let mut at = 0usize;
            while at + 8 <= bytes.len() {
                let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
                if size == 0 || at + size > bytes.len() {
                    break;
                }
                out.push(bytes[at..at + size].to_vec());
                at += size;
            }
            out
        }
    }

    fn mask_bits(group: u16, mask: usize) -> impl Iterator<Item = u32> {
        (0..usize::BITS)
            .filter(move |b| mask & (1usize << b) != 0)
            .map(move |b| group as u32 * 64 + b)
    }

    pub fn cpu() -> CpuInfo {
        let mut info = CpuInfo {
            name: cpu_brand(),
            ..Default::default()
        };
        // Cores: one record each; its GroupMask names its logical processors.
        for rec in records(RelationProcessorCore) {
            // SAFETY: the record is at least a SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX header + processor body.
            let r = unsafe { std::ptr::read_unaligned(rec.as_ptr().cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()) };
            // SAFETY: the union member matches the relationship asked for.
            let p = unsafe { r.Anonymous.Processor };
            info.physical_cores += 1;
            let m = p.GroupMask[0];
            info.logical_processors += m.Mask.count_ones();
        }
        for rec in records(RelationCache) {
            // SAFETY: as above, with the cache body.
            let r = unsafe { std::ptr::read_unaligned(rec.as_ptr().cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()) };
            // SAFETY: the union member matches the relationship asked for.
            let c = unsafe { r.Anonymous.Cache };
            if c.Level != 3 {
                continue;
            }
            let mut logical = Vec::new();
            let count = c.GroupCount.max(1) as usize;
            // GroupMasks is a variable-length array at the end of the record.
            let header = std::mem::offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Anonymous);
            let masks_at = header + std::mem::offset_of!(CACHE_RELATIONSHIP, Anonymous);
            let step = std::mem::size_of::<GROUP_AFFINITY>();
            for k in 0..count {
                let at = masks_at + k * step;
                if at + step > rec.len() {
                    break;
                }
                // SAFETY: bounds checked against the record's size just above.
                let g = unsafe { std::ptr::read_unaligned(rec[at..].as_ptr().cast::<GROUP_AFFINITY>()) };
                logical.extend(mask_bits(g.Group, g.Mask));
            }
            logical.sort_unstable();
            info.l3.push(L3Cache {
                size_bytes: c.CacheSize as u64,
                logical,
            });
        }
        info.l3.sort_by_key(|c| c.logical.first().copied().unwrap_or(0));
        if info.logical_processors == 0 {
            info.logical_processors = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
        }
        info
    }

    pub fn memory() -> MemoryInfo {
        let mut s = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: a correctly sized structure with dwLength set.
        if unsafe { GlobalMemoryStatusEx(&mut s) }.is_ok() {
            MemoryInfo {
                total_bytes: s.ullTotalPhys,
                available_bytes: s.ullAvailPhys,
                commit_limit_bytes: s.ullTotalPageFile,
                commit_free_bytes: s.ullAvailPageFile,
            }
        } else {
            MemoryInfo::default()
        }
    }

    pub fn monitor() -> Option<MonitorInfo> {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        // SAFETY: a null device name is the current (primary) display; the structure is sized.
        let ok = unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool();
        (ok && dm.dmPelsWidth > 0).then_some(MonitorInfo {
            width: dm.dmPelsWidth,
            height: dm.dmPelsHeight,
            refresh_hz: dm.dmDisplayFrequency,
        })
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn gpu(index: u32, name: &str, vendor: u32, device: u32, vram_gib: f64, rank: Option<u32>) -> GpuInfo {
        let dedicated = (vram_gib * GIB as f64) as u64;
        GpuInfo {
            dxgi_index: index,
            name: name.into(),
            vendor_id: vendor,
            device_id: device,
            dedicated_vram: dedicated,
            shared_memory: 16 * GIB,
            software: vendor == VENDOR_MICROSOFT,
            integrated: vendor != VENDOR_MICROSOFT && looks_integrated(vendor, name, dedicated),
            high_performance_rank: rank,
            driver_version: Some("32.0.21025.1024".into()),
            family: gpu_family(vendor, device, name),
            uma: false,
        }
    }

    /// The owner's PC: RX 9070 XT + Granite Ridge iGPU + WARP, 9950X3D, 31.2 GB.
    pub fn owner_pc() -> HardwareInfo {
        let gpus = vec![
            gpu(0, "AMD Radeon RX 9070 XT", VENDOR_AMD, 0x7550, 15.9, Some(0)),
            gpu(1, "AMD Radeon(TM) Graphics", VENDOR_AMD, 0x13C0, 0.5, Some(1)),
            gpu(2, "Microsoft Basic Render Driver", VENDOR_MICROSOFT, 0x8C, 0.0, None),
        ];
        HardwareInfo {
            selected_gpu: select_gpu(&gpus),
            gpus,
            cpu: CpuInfo {
                name: "AMD Ryzen 9 9950X3D 16-Core Processor".into(),
                physical_cores: 16,
                logical_processors: 32,
                l3: vec![
                    L3Cache {
                        size_bytes: 96 << 20,
                        logical: (0..16).collect(),
                    },
                    L3Cache {
                        size_bytes: 32 << 20,
                        logical: (16..32).collect(),
                    },
                ],
            },
            memory: MemoryInfo {
                total_bytes: (31.2 * GIB as f64) as u64,
                available_bytes: 18 * GIB,
                ..Default::default()
            },
            monitor: Some(MonitorInfo {
                width: 2560,
                height: 1440,
                refresh_hz: 165,
            }),
        }
    }

    #[test]
    fn families_from_ids() {
        assert_eq!(
            gpu_family(VENDOR_AMD, 0x7550, "AMD Radeon RX 9070 XT"),
            GpuFamily::AmdRdna4
        );
        assert_eq!(
            gpu_family(VENDOR_AMD, 0x7590, "AMD Radeon RX 9060 XT"),
            GpuFamily::AmdRdna4
        );
        assert_eq!(
            gpu_family(VENDOR_AMD, 0x744C, "AMD Radeon RX 7900 XTX"),
            GpuFamily::AmdRdna3
        );
        assert_eq!(
            gpu_family(VENDOR_AMD, 0x73DF, "AMD Radeon RX 6700 XT"),
            GpuFamily::AmdRdna2
        );
        // RDNA 1 shares 0x73xx with RDNA 2.
        assert_eq!(
            gpu_family(VENDOR_AMD, 0x731F, "AMD Radeon RX 5700 XT"),
            GpuFamily::AmdOther
        );
        assert_eq!(
            gpu_family(VENDOR_AMD, 0x7340, "AMD Radeon RX 5500 XT"),
            GpuFamily::AmdOther
        );
        assert_eq!(
            gpu_family(VENDOR_NVIDIA, 0x2204, "NVIDIA GeForce RTX 3090"),
            GpuFamily::NvidiaAmpere
        );
        assert_eq!(
            gpu_family(VENDOR_NVIDIA, 0x2786, "NVIDIA GeForce RTX 4070"),
            GpuFamily::NvidiaAda
        );
        assert_eq!(
            gpu_family(VENDOR_INTEL, 0xE20B, "Intel(R) Arc(TM) B580 Graphics"),
            GpuFamily::IntelArc
        );
        assert!(GpuFamily::AmdRdna4.fsr4_eligible());
        assert!(!GpuFamily::AmdRdna3.fsr4_eligible());
        // The low-end cards the Series S profile is for.
        assert_eq!(
            gpu_family(VENDOR_AMD, 0x73FF, "AMD Radeon RX 6600"),
            GpuFamily::AmdRdna2
        );
        assert_eq!(
            gpu_family(VENDOR_AMD, 0x7480, "AMD Radeon RX 7600"),
            GpuFamily::AmdRdna3
        );
        assert_eq!(
            gpu_family(VENDOR_NVIDIA, 0x2882, "NVIDIA GeForce RTX 4060"),
            GpuFamily::NvidiaAda
        );
        assert_eq!(
            gpu_family(VENDOR_INTEL, 0x56A1, "Intel(R) Arc(TM) A750 Graphics"),
            GpuFamily::IntelArc
        );
        assert_eq!(
            gpu_family(VENDOR_NVIDIA, 0x1E87, "NVIDIA GeForce RTX 2080"),
            GpuFamily::NvidiaTuring
        );
    }

    #[test]
    fn igpu_is_recognised_and_discrete_card_wins() {
        let hw = owner_pc();
        assert!(hw.gpus[1].integrated);
        assert!(!hw.gpus[0].integrated);
        assert!(hw.gpus[2].software);
        assert_eq!(hw.gpu().unwrap().name, "AMD Radeon RX 9070 XT");
    }

    #[test]
    fn discrete_wins_even_when_enumerated_after_the_igpu() {
        let gpus = vec![
            gpu(0, "AMD Radeon(TM) Graphics", VENDOR_AMD, 0x164E, 0.5, Some(1)),
            gpu(1, "NVIDIA GeForce RTX 4070", VENDOR_NVIDIA, 0x2786, 12.0, Some(0)),
        ];
        assert_eq!(select_gpu(&gpus), Some(1));
    }

    #[test]
    fn only_an_igpu_is_still_selected_but_never_software() {
        let gpus = vec![
            gpu(0, "Microsoft Basic Render Driver", VENDOR_MICROSOFT, 0x8C, 0.0, None),
            gpu(1, "Intel(R) UHD Graphics 770", VENDOR_INTEL, 0x4680, 0.1, Some(0)),
        ];
        assert_eq!(select_gpu(&gpus), Some(1));
        assert_eq!(select_gpu(&gpus[..1]), None);
    }

    #[test]
    fn vcache_ccd_found_on_9950x3d() {
        let v = owner_pc().cpu.vcache().unwrap();
        assert!(v.asymmetric);
        assert_eq!(v.size_bytes, 96 << 20);
        assert_eq!(ranges(&v.logical), "0-15");
        assert_eq!(ranges(&[0, 1, 2, 5, 7, 8]), "0-2,5,7-8");
    }

    #[test]
    fn no_vcache_on_symmetric_non_x3d() {
        let cpu = CpuInfo {
            name: "AMD Ryzen 9 9950X 16-Core Processor".into(),
            physical_cores: 16,
            logical_processors: 32,
            l3: vec![
                L3Cache {
                    size_bytes: 32 << 20,
                    logical: (0..16).collect(),
                },
                L3Cache {
                    size_bytes: 32 << 20,
                    logical: (16..32).collect(),
                },
            ],
        };
        assert!(cpu.vcache().is_none());
        let single = CpuInfo {
            name: "AMD Ryzen 7 9800X3D 8-Core Processor".into(),
            physical_cores: 8,
            logical_processors: 16,
            l3: vec![L3Cache {
                size_bytes: 96 << 20,
                logical: (0..16).collect(),
            }],
        };
        let v = single.vcache().unwrap();
        assert!(!v.asymmetric);
    }

    pub fn apu(name: &str, device: u32, dedicated_mb: u64, shared_mb: u64, uma: bool) -> GpuInfo {
        let mut g = gpu(0, name, VENDOR_AMD, device, 0.0, Some(0));
        g.dedicated_vram = dedicated_mb << 20;
        g.shared_memory = shared_mb << 20;
        g.uma = uma;
        g.integrated = true;
        g
    }

    #[test]
    fn strix_halo_is_recognised_by_id_or_name() {
        assert!(is_strix_halo(0x1002, 0x1586, "AMD Radeon(TM) 8060S Graphics"));
        assert!(is_strix_halo(0x1002, 0x0000, "AMD Radeon(TM) 8050S Graphics"));
        assert!(!is_strix_halo(0x1002, 0x15BF, "AMD Radeon(TM) 780M Graphics"));
        assert!(!is_strix_halo(VENDOR_NVIDIA, 0x1586, "AMD Radeon(TM) 8060S Graphics"));
    }

    #[test]
    fn uma_budget_cap_matches_the_runtime() {
        const MB: u64 = 1 << 20;
        assert_eq!(uma_budget_cap(8014 * MB, 12107 * MB), 12288 * MB);
        assert_eq!(uma_budget_cap(16384 * MB, 8192 * MB), 16384 * MB);
        assert_eq!(uma_budget_cap(4096 * MB, 6144 * MB), 7168 * MB);
        // No shared figure: no answer, the caller keeps the dedicated size.
        assert_eq!(uma_budget_cap(512 * MB, 0), 0);
        assert_eq!(uma_budget_cap(0, 0), 0);
        // Saturates as the runtime's does.
        assert_eq!(uma_budget_cap(u64::MAX, 2), u64::MAX);
    }

    #[test]
    fn strix_halo_is_rdna_3_and_other_families_are_unchanged() {
        assert_eq!(gpu_family(VENDOR_AMD, 0x1586, "AMD Radeon(TM) 8060S Graphics"), GpuFamily::AmdRdna3);
        assert_eq!(gpu_family(VENDOR_AMD, 0x1586, "AMD Radeon(TM) Graphics"), GpuFamily::AmdRdna3);
        assert_eq!(gpu_family(VENDOR_AMD, 0x0000, "AMD Radeon(TM) 8050S Graphics"), GpuFamily::AmdRdna3);
        // Not Strix Halo: as before.
        assert_eq!(gpu_family(VENDOR_AMD, 0x15BF, "AMD Radeon(TM) 780M Graphics"), GpuFamily::AmdOther);
        assert_eq!(gpu_family(VENDOR_AMD, 0x164E, "AMD Radeon(TM) Graphics"), GpuFamily::AmdRdna2);
        assert_eq!(gpu_family(VENDOR_AMD, 0x731F, "AMD Radeon RX 5700 XT"), GpuFamily::AmdOther);
        assert_eq!(gpu_family(VENDOR_AMD, 0x747E, "AMD Radeon RX 7800 XT"), GpuFamily::AmdRdna3);
        assert_eq!(gpu_family(VENDOR_AMD, 0x7550, "AMD Radeon RX 9070 XT"), GpuFamily::AmdRdna4);
        assert_eq!(gpu_family(VENDOR_NVIDIA, 0x1586, "NVIDIA GeForce RTX 4070"), GpuFamily::NvidiaAda);
    }

    #[test]
    fn uma_scope_is_amd_native_only() {
        let strix = apu("AMD Radeon(TM) 8060S Graphics", 0x1586, 8014, 12107, true);
        assert!(uma_in_scope_on(&strix, false));
        // An APU under Wine/Proton (Steam Deck) keeps today's sizing.
        assert!(!uma_in_scope_on(&strix, true));
        assert_eq!(sizing_memory_on(&strix, true), strix.dedicated_vram);
        // Probe said discrete / failed.
        let no_uma = GpuInfo { uma: false, ..strix.clone() };
        assert!(!uma_in_scope_on(&no_uma, false));
        assert_eq!(sizing_memory_on(&no_uma, false), no_uma.dedicated_vram);
        // Intel iGPUs are out of scope even if they report UMA.
        let intel = GpuInfo { vendor_id: VENDOR_INTEL, ..strix.clone() };
        assert!(!uma_in_scope_on(&intel, false));
        // No shared figure: dedicated size.
        let no_shared = GpuInfo { shared_memory: 0, ..strix.clone() };
        assert_eq!(sizing_memory_on(&no_shared, false), no_shared.dedicated_vram);
        assert_eq!(sizing_memory_on(&strix, false), 12288 << 20);
    }

    #[test]
    fn only_the_selected_integrated_amd_adapter_is_probed() {
        // Discrete selected (owner's PC, iGPU present): nothing probed.
        let pc = owner_pc();
        assert_eq!(probe_target(&pc.gpus, pc.selected_gpu), None);
        // AMD iGPU alone.
        let igpu = vec![apu("AMD Radeon(TM) 780M Graphics", 0x15BF, 512, 16384, false)];
        assert_eq!(probe_target(&igpu, select_gpu(&igpu)), Some(0));
        // Intel iGPU.
        let intel = vec![gpu(0, "Intel(R) UHD Graphics 770", VENDOR_INTEL, 0x4680, 0.1, Some(0))];
        assert_eq!(probe_target(&intel, select_gpu(&intel)), None);
        assert_eq!(probe_target(&igpu, None), None);
    }

    #[test]
    fn summary_shows_memory_type_only_for_uma() {
        let mut hw = owner_pc();
        assert!(!summary(&hw).iter().any(|(k, _)| k == "  Memory"));
        hw.gpus[0].uma = true;
        assert!(summary(&hw).iter().any(|(k, v)| k == "  Memory" && v == "Unified memory (APU)"));
        // Fits `--print-profile`'s key column (`{k:<10}`).
        assert!(summary(&hw).iter().all(|(k, _)| k.len() <= 10));
    }
}
