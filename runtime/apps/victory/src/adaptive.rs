//! Hardware-adaptive engine & runtime parameter pairing (`REVIVE_ADAPTIVE_HARDWARE`,
//! on by default; `0`/`off` disables all adaptive tuning).
//!
//! Probes the host PC's actual CPU topology, console ISA support (`SSE4a`,
//! `CLZERO`, `MWAITX`, `AVX-512`), system RAM & commit headroom, and primary
//! DXGI hardware GPU VRAM / budget / ReBAR hints without prematurely creating a
//! D3D12 device before `reserve_low4g_cushion()`, classifies the machine into
//! deterministic [`HardwareProfile`] tiers, and pairs verified engine/runtime
//! parameters ONLY where the user has not set an environment variable or
//! explicit `settings.ini` option — preserving 100% stock console visual
//! fidelity.
//!
//! ### Verified Adaptive Pairings (when unset by user)
//! - **`REVIVE_JOBPOOL_SCALE`**: scales parallel-for batch contexts from `4` to
//!   `8` on `>= 12C` + `>= 32 GiB RAM` hosts (and `12` on `>= 16C` + `>= 48 GiB`
//!   hosts) so expanded worker/subrender threads never exhaust batch contexts.
//! - **`REVIVE_PAGER_WARM_MB`**: raises the committed chunk warm LIFO pool from
//!   `512 MiB` to `1024 MiB` on `>= 48 GiB RAM` hosts (still dynamically clamped
//!   down by `vx_gpu::pager` if commit headroom ever drops).
//! - **`REVIVE_TEXTURES_FOR_SCREEN`**: pairs `auto` screen-output streaming
//!   distance matching on `>= 16 GiB VRAM` + `>= 32 GiB RAM` discrete GPUs
//!   (guarded live by `vx_gpu::finer_textures`'s 768 MiB headroom requirement
//!   and instant pressure/refusal drop), while keeping `<= 12 GiB` cards off.
//! - **Per-frame texture mip upgrade convergence (`REVIVE_TEX_UPGRADES_PER_FRAME` /
//!   `settings_block + 0x560` -> `+0x6849848`)**: on byte-verified retail `1.0.2.1`
//!   with `>= 16 GiB VRAM` + `>= 32 GiB RAM`, raises the untouched stock console
//!   cap (`5` upgrades/frame) to `10` (`16+ GiB VRAM`) or `20` (`24+ GiB VRAM` +
//!   `48+ GiB RAM`) while honoring any `settings.ini` or live F10 menu choice.

use std::path::Path;
use std::sync::OnceLock;

/// Master switch gating all hardware-adaptive tuning (`1`/`on` default, `0`/`off` disables).
pub const SWITCH: &str = "REVIVE_ADAPTIVE_HARDWARE";

/// Optional override for the adaptive per-frame texture mip-upgrade cap
/// (`1..=40`; `0`/`off`/`default` keeps the stock console cap of `5`).
pub const SWITCH_TEX_UPGRADES: &str = "REVIVE_TEX_UPGRADES_PER_FRAME";

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

/// Stock console value of `texture_upgrades_a_frame` (`settings_block + 0x560`,
/// `system + 0x110`, written to `g_max_tex_upgrades_per_frame` at `+0x6849848`).
const STOCK_TEX_UPGRADES_PER_FRAME: u32 = 5;

/// Retail `1.0.2.1` RVA in `frame_settings_apply_system_q` (`+0x22434A0`) where
/// `mov eax, [rsi + 0x110]` (`8B 86 10 01 00 00`, 6 bytes) loads `block + 0x560`
/// right before storing `eax` to `g_max_tex_upgrades_per_frame` (`+0x6849848`).
const TEX_UPGRADES_LOAD_RVA: usize = 0x0224_3645;
const TEX_UPGRADES_LOAD_BYTES: [u8; 6] = [0x8B, 0x86, 0x10, 0x01, 0x00, 0x00];

/// Companion retail `1.0.2.1` writer & reader sites verified before placing the
/// `+0x2243645` call stub so a mismatched binary fails closed without touching code.
const TEX_UPGRADES_SITES: &[(usize, &[u8])] = &[
    (TEX_UPGRADES_LOAD_RVA, &TEX_UPGRADES_LOAD_BYTES),
    // `mov [rip + 0x046061F7], eax` -> `+0x06849848` (`g_max_tex_upgrades_per_frame`)
    (0x0224_364B, &[0x89, 0x05, 0xF7, 0x61, 0x60, 0x04]),
    // Streamer mip-upgrade gate 1: `cmp eax, [rip + 0x04645F18]` -> `+0x06849848`
    (0x0220_392A, &[0x3B, 0x05, 0x18, 0x5F, 0x64, 0x04]),
    // Streamer mip-upgrade gate 2: `cmp eax, [rip + 0x04645EBC]` -> `+0x06849848`
    (0x0220_3986, &[0x3B, 0x05, 0xBC, 0x5E, 0x64, 0x04]),
];

/// Host x86-64 processor vendor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuVendor {
    Amd,
    Intel,
    Other,
}

impl CpuVendor {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Amd => "amd",
            Self::Intel => "intel",
            Self::Other => "other",
        }
    }
}

/// Primary hardware GPU PCI vendor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Other(u32),
    Unknown,
}

impl GpuVendor {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nvidia => "nvidia",
            Self::Amd => "amd",
            Self::Intel => "intel",
            Self::Other(_) => "other",
            Self::Unknown => "unknown",
        }
    }
}

/// Host CPU-visible VRAM (`D3D12_HEAP_TYPE_GPU_UPLOAD` / Resizable BAR) status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebarStatus {
    /// Windows 11 24H2+ (build >= 26100, WDDM 3.2) or confirmed `GPU_UPLOAD` support.
    Wddm32GpuUploadCapable,
    /// Explicit `REVIVE_CVV=1` NVAPI CPU-Visible VRAM opt-in active.
    NvapiCvvOptIn,
    /// Integrated unified-memory architecture (CPU & GPU share physical DRAM).
    UnifiedMemory,
    /// Pre-24H2 Windows or status deferred until D3D12 device creation after low-4G reservation.
    DeferredToDeviceInit,
}

impl RebarStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wddm32GpuUploadCapable => "wddm32_gpu_upload_capable",
            Self::NvapiCvvOptIn => "nvapi_cvv_opt_in",
            Self::UnifiedMemory => "uma",
            Self::DeferredToDeviceInit => "deferred_to_device_init",
        }
    }
}

/// Physical CPU core tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CpuCoreTier {
    /// `<= 6` physical cores (entry 4C/6C desktops and laptops).
    UpTo6,
    /// `7..=11` physical cores (8C console-equivalent desktops).
    Eight,
    /// `12..=15` physical cores (12C/14C high-core desktops).
    TwelvePlus,
    /// `>= 16` physical cores (16C/24C+ enthusiast desktops & workstations).
    SixteenPlus,
}

impl CpuCoreTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UpTo6 => "<=6C",
            Self::Eight => "8C",
            Self::TwelvePlus => "12C+",
            Self::SixteenPlus => "16C+",
        }
    }
}

/// Host physical RAM tier (with firmware-reserve tolerance for real DIMM capacities).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RamTier {
    /// `<= 16 GiB` installed (`< 20 GiB` usable physical RAM).
    UpTo16GiB,
    /// `24..=32 GiB` installed (`20 GiB .. < 44 GiB` usable physical RAM).
    Mid24To32GiB,
    /// `>= 48 GiB` installed (`>= 44 GiB` usable physical RAM: 48/64/96/128 GiB).
    High48PlusGiB,
}

impl RamTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UpTo16GiB => "<=16GiB",
            Self::Mid24To32GiB => "24..32GiB",
            Self::High48PlusGiB => ">=48GiB",
        }
    }
}

/// Primary GPU dedicated VRAM tier (with VBIOS carveout tolerance).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GpuVramTier {
    /// `<= 8 GiB` dedicated VRAM (`< 9.5 GiB`) or integrated UMA GPU: VRAM-constrained.
    Constrained8GiB,
    /// `10..=12 GiB` dedicated VRAM (`9.5 GiB .. < 15 GiB`): console-equivalent.
    ConsoleEquivalent10To12GiB,
    /// `16..=20 GiB` dedicated VRAM (`15 GiB .. < 23 GiB`): high-VRAM PC.
    High16PlusGiB,
    /// `>= 24 GiB` dedicated VRAM (`>= 23 GiB`): enthusiast high-VRAM PC.
    Enthusiast24PlusGiB,
}

impl GpuVramTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Constrained8GiB => "<=8GiB",
            Self::ConsoleEquivalent10To12GiB => "10..12GiB",
            Self::High16PlusGiB => "16+GiB",
            Self::Enthusiast24PlusGiB => "24+GiB",
        }
    }
}

/// Raw host hardware measurements fed into [`HardwareProfile::classify`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCapabilities {
    pub cpu_vendor: CpuVendor,
    pub physical_cores: usize,
    pub logical_cores: usize,
    pub has_sse4a: bool,
    pub has_clzero: bool,
    pub has_mwaitx: bool,
    pub has_avx512: bool,
    pub total_ram_bytes: u64,
    pub avail_commit_bytes: u64,
    pub gpu_vendor: GpuVendor,
    pub dedicated_vram_bytes: u64,
    pub dxgi_budget_bytes: Option<u64>,
    pub is_uma: bool,
    pub rebar_status: RebarStatus,
}

/// Classified hardware profile tiers derived purely from [`HostCapabilities`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardwareProfile {
    pub cpu_vendor: CpuVendor,
    pub cpu_tier: CpuCoreTier,
    pub physical_cores: usize,
    pub logical_cores: usize,
    pub has_sse4a: bool,
    pub has_clzero: bool,
    pub has_mwaitx: bool,
    pub has_avx512: bool,
    pub ram_tier: RamTier,
    /// True when usable physical RAM is `>= 28 GiB` (i.e. `32 GiB` or larger DIMM kit,
    /// distinguishing `32 GiB` from `24 GiB` within [`RamTier::Mid24To32GiB`]).
    pub has_32gib_class_ram: bool,
    pub vram_tier: GpuVramTier,
    pub gpu_vendor: GpuVendor,
    pub is_uma: bool,
    pub rebar_status: RebarStatus,
}

/// Snapshot of explicit user overrides (environment variables, CLI budgets, and
/// `settings.ini` entries). Rule #1: any explicit user setting wins unconditionally.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UserOverrides {
    pub adaptive_enabled: bool,
    pub jobpool_scale_set: bool,
    pub pager_warm_mb_set: bool,
    pub textures_for_screen_set: bool,
    /// `None`: `REVIVE_TEX_UPGRADES_PER_FRAME` unset;
    /// `Some(None)`: explicitly set to `0`/`off`/`default` (force stock `5`);
    /// `Some(Some(n))`: explicitly set to `n` (`1..=40`).
    pub tex_upgrades_env: Option<Option<u32>>,
    /// True when `settings.ini` explicitly sets `texture_upgrades_a_frame` (or
    /// legacy `max_tex_upgrades_per_frame`) to a non-`default` value.
    pub tex_upgrades_in_settings_ini: bool,
    pub asked_stream_budget_bytes: Option<u64>,
    pub asked_card_budget_bytes: Option<u64>,
    pub dxgi_budget_bytes: Option<u64>,
}

/// Computed, side-effect-free adaptive engine & runtime parameter pairing plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptivePlan {
    pub profile: HardwareProfile,
    pub enabled: bool,
    /// Adaptive `REVIVE_JOBPOOL_SCALE` to apply when unset (`8` on `12C+/32GiB+`,
    /// `12` on `16C+/48GiB+`, `None` keeps default `4` or user override).
    pub jobpool_scale: Option<u32>,
    /// Adaptive `REVIVE_PAGER_WARM_MB` to apply when unset (`1024` MiB on `>= 48 GiB`
    /// RAM with healthy commit headroom, `None` keeps default `128`/`512` MiB).
    pub pager_warm_mb: Option<u32>,
    /// Whether to set `REVIVE_TEXTURES_FOR_SCREEN=auto` when unset (`true` only on
    /// `>= 16 GiB` discrete VRAM + `>= 32 GiB` RAM without restrictive budget caps).
    pub enable_screen_textures: bool,
    /// Adaptive per-frame texture mip-upgrade cap (`10` on `16+ GiB VRAM / 32+ GiB RAM`,
    /// `20` on `24+ GiB VRAM / 48+ GiB RAM`; `None` keeps stock `5` or user setting).
    pub tex_upgrades_per_frame: Option<u32>,
    /// True when host CPU lacks SSE4a (`insertq`/`extrq` handled via 1024-site native SSE2 JIT thunks).
    pub intel_sse4a_jit_active: bool,
    /// True when host CPU lacks `CLZERO` (`zeroing.rs` native large-object clearing active).
    pub native_clzero_clearing_active: bool,
    /// True when host CPU lacks `MWAITX` (`fence_poll.rs` pre-boot `nop`/`pause` patch active).
    pub fence_mwaitx_patch_active: bool,
    /// True when `<= 8 GiB` VRAM tier relies on `vx_gpu::pager::lower_budget` protection.
    pub low_vram_stream_guard_active: bool,
}

impl HardwareProfile {
    /// Pure deterministic classifier mapping raw [`HostCapabilities`] into
    /// CPU, RAM, and GPU VRAM hardware tiers.
    pub fn classify(caps: &HostCapabilities) -> Self {
        let cpu_tier = match caps.physical_cores {
            0..=6 => CpuCoreTier::UpTo6,
            7..=11 => CpuCoreTier::Eight,
            12..=15 => CpuCoreTier::TwelvePlus,
            _ => CpuCoreTier::SixteenPlus,
        };

        let ram_tier = if caps.total_ram_bytes < 20 * GIB {
            RamTier::UpTo16GiB
        } else if caps.total_ram_bytes < 44 * GIB {
            RamTier::Mid24To32GiB
        } else {
            RamTier::High48PlusGiB
        };
        let has_32gib_class_ram = caps.total_ram_bytes >= 28 * GIB;

        let vram_tier = if caps.is_uma || caps.dedicated_vram_bytes < (9 * GIB + 512 * MIB) {
            GpuVramTier::Constrained8GiB
        } else if caps.dedicated_vram_bytes < 15 * GIB {
            GpuVramTier::ConsoleEquivalent10To12GiB
        } else if caps.dedicated_vram_bytes < 23 * GIB {
            GpuVramTier::High16PlusGiB
        } else {
            GpuVramTier::Enthusiast24PlusGiB
        };

        Self {
            cpu_vendor: caps.cpu_vendor,
            cpu_tier,
            physical_cores: caps.physical_cores,
            logical_cores: caps.logical_cores,
            has_sse4a: caps.has_sse4a,
            has_clzero: caps.has_clzero,
            has_mwaitx: caps.has_mwaitx,
            has_avx512: caps.has_avx512,
            ram_tier,
            has_32gib_class_ram,
            vram_tier,
            gpu_vendor: caps.gpu_vendor,
            is_uma: caps.is_uma,
            rebar_status: caps.rebar_status,
        }
    }

    /// Computes the safe, visual-parity-preserving [`AdaptivePlan`] for this
    /// hardware profile, strictly honoring every explicit user override.
    pub fn plan(&self, overrides: &UserOverrides) -> AdaptivePlan {
        let intel_sse4a_jit_active = !self.has_sse4a;
        let native_clzero_clearing_active = !self.has_clzero;
        let fence_mwaitx_patch_active = !self.has_mwaitx;
        let low_vram_stream_guard_active = self.vram_tier == GpuVramTier::Constrained8GiB;

        if !overrides.adaptive_enabled {
            return AdaptivePlan {
                profile: *self,
                enabled: false,
                jobpool_scale: None,
                pager_warm_mb: None,
                enable_screen_textures: false,
                tex_upgrades_per_frame: None,
                intel_sse4a_jit_active,
                native_clzero_clearing_active,
                fence_mwaitx_patch_active,
                low_vram_stream_guard_active,
            };
        }

        // 1. Parallel-for batch context pool scale (`REVIVE_JOBPOOL_SCALE`):
        // Default is 4; scale up to 8 on >= 12C + >= 32 GiB RAM, and 12 on >= 16C + >= 48 GiB RAM.
        let jobpool_scale = if overrides.jobpool_scale_set {
            None
        } else if self.cpu_tier == CpuCoreTier::SixteenPlus
            && self.ram_tier == RamTier::High48PlusGiB
        {
            Some(12)
        } else if self.cpu_tier >= CpuCoreTier::TwelvePlus && self.has_32gib_class_ram {
            Some(8)
        } else {
            None
        };

        // 2. Pager committed warm LIFO pool cap (`REVIVE_PAGER_WARM_MB`):
        // Raise from 512 MiB to 1024 MiB on >= 48 GiB RAM (`vx_gpu::pager` still
        // dynamically clamps to 128 MiB / 0 if OS commit headroom ever drops).
        let pager_warm_mb =
            if !overrides.pager_warm_mb_set && self.ram_tier == RamTier::High48PlusGiB {
                Some(1024)
            } else {
                None
            };

        // Check whether user or OS constrained the GPU budget below 16 GiB-class headroom.
        let vram_budget_unconstrained = overrides.asked_stream_budget_bytes.is_none()
            && overrides
                .asked_card_budget_bytes
                .is_none_or(|b| b >= 14 * GIB)
            && overrides.dxgi_budget_bytes.is_none_or(|b| b >= 13 * GIB);

        let high_vram_and_ram = !self.is_uma
            && self.vram_tier >= GpuVramTier::High16PlusGiB
            && self.has_32gib_class_ram
            && vram_budget_unconstrained;

        // 3. Screen-resolution texture streaming distance (`REVIVE_TEXTURES_FOR_SCREEN`):
        // Paired only on >= 16 GiB VRAM + >= 32 GiB RAM when unset by the user.
        let enable_screen_textures = !overrides.textures_for_screen_set && high_vram_and_ram;

        // 4. Per-frame texture mip-upgrade convergence cap (`settings_block + 0x560` -> `+0x6849848`):
        // Stock console is 5/frame. Explicit env or `settings.ini` always wins.
        let tex_upgrades_per_frame = match overrides.tex_upgrades_env {
            Some(None) => None,
            Some(Some(n)) => {
                let clamped = n.clamp(1, 40);
                (clamped != STOCK_TEX_UPGRADES_PER_FRAME).then_some(clamped)
            }
            None if overrides.tex_upgrades_in_settings_ini || !high_vram_and_ram => None,
            None if self.vram_tier == GpuVramTier::Enthusiast24PlusGiB
                && self.ram_tier == RamTier::High48PlusGiB =>
            {
                Some(20)
            }
            None => Some(10),
        };

        AdaptivePlan {
            profile: *self,
            enabled: true,
            jobpool_scale,
            pager_warm_mb,
            enable_screen_textures,
            tex_upgrades_per_frame,
            intel_sse4a_jit_active,
            native_clzero_clearing_active,
            fence_mwaitx_patch_active,
            low_vram_stream_guard_active,
        }
    }
}

/// Parses `REVIVE_TEX_UPGRADES_PER_FRAME`:
/// - `None` when unset or empty,
/// - `Some(None)` for `0`, `off`, `false`, `no`, or `default` (keep stock `5`),
/// - `Some(Some(n))` for a valid integer `1..=40` (values `> 40` clamp to `40`).
pub fn parse_tex_upgrades_env(raw: Option<&str>) -> Option<Option<u32>> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no" | "default"
    ) {
        return Some(None);
    }
    let n = trimmed.parse::<u32>().ok()?;
    (n >= 1).then_some(Some(n.min(40)))
}

/// Returns `true` if `settings.ini` text explicitly configures
/// `texture_upgrades_a_frame` (or legacy `max_tex_upgrades_per_frame`) to any
/// value other than `default`.
pub fn settings_ini_sets_tex_upgrades(ini_text: &str) -> bool {
    let mut explicitly_set = false;
    for line in ini_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with(';')
            || trimmed.starts_with('#')
            || trimmed.starts_with('[')
        {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.eq_ignore_ascii_case("texture_upgrades_a_frame")
            || key.eq_ignore_ascii_case("max_tex_upgrades_per_frame")
        {
            let val = val.trim();
            explicitly_set = !val.is_empty() && !val.eq_ignore_ascii_case("default");
        }
    }
    explicitly_set
}

/// Position-independent 19-byte x86-64 stub called in place of
/// `mov eax, [rsi + 0x110]` at retail `1.0.2.1` `+0x2243645`:
///
/// ```text
///     pushfq                      ; 9C (preserve RFLAGS)
///     mov eax, [rsi + 0x110]      ; 8B 86 10 01 00 00 (read block + 0x560)
///     cmp eax, 5                  ; 83 F8 05 (still at stock console default?)
///     jne keep                    ; 75 05 (live F10 or user setting: keep it!)
///     mov eax, adaptive_cap       ; B8 <imm32> (substitute adaptive cap)
/// keep:
///     popfq                       ; 9D (restore RFLAGS untouched)
///     ret                         ; C3
/// ```
pub fn tex_upgrades_stub(adaptive_cap: u32) -> [u8; 19] {
    let imm = adaptive_cap.to_le_bytes();
    [
        0x9C, // pushfq
        0x8B, 0x86, 0x10, 0x01, 0x00, 0x00, // mov eax, [rsi + 0x110]
        0x83, 0xF8, 0x05, // cmp eax, 5
        0x75, 0x05, // jne +5 (keep)
        0xB8, imm[0], imm[1], imm[2], imm[3], // mov eax, adaptive_cap
        0x9D,   // popfq
        0xC3,   // ret
    ]
}

/// Verifies all four retail `1.0.2.1` `texture_upgrades_a_frame` writer & reader
/// code sites before patching `+0x2243645`.
///
/// # Safety
/// `base..base + size` must be readable mapped image memory.
unsafe fn verify_tex_upgrades_sites(hash: &str, base: usize, size: usize) -> bool {
    if !hash.eq_ignore_ascii_case(RETAIL_BUILD) || base == 0 || base.checked_add(size).is_none() {
        return false;
    }
    for &(rva, expected) in TEX_UPGRADES_SITES {
        if rva.checked_add(expected.len()).is_none_or(|end| end > size) {
            return false;
        }
        // SAFETY: bounds checked against `size` above.
        let actual =
            unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if actual != expected {
            return false;
        }
    }
    true
}

/// Probes host CPU, system memory, and primary DXGI hardware GPU capabilities
/// without creating a D3D12 device (safe before `reserve_low4g_cushion()`).
pub fn probe_host_capabilities() -> HostCapabilities {
    let logical_cores = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1);
    let physical_cores = vx_hle::modules::placement::physical_core_count().unwrap_or(logical_cores);

    #[cfg(target_arch = "x86_64")]
    let (cpu_vendor, has_sse4a, has_clzero, has_mwaitx, has_avx512) = {
        let leaf0 = std::arch::x86_64::__cpuid(0);
        let mut vendor_bytes = [0u8; 12];
        vendor_bytes[0..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
        vendor_bytes[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
        vendor_bytes[8..12].copy_from_slice(&leaf0.ecx.to_le_bytes());
        let vendor = match &vendor_bytes {
            b"AuthenticAMD" => CpuVendor::Amd,
            b"GenuineIntel" => CpuVendor::Intel,
            _ => CpuVendor::Other,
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
        (CpuVendor::Other, false, false, false, false);

    let (
        total_ram_bytes,
        avail_commit_bytes,
        gpu_vendor,
        dedicated_vram_bytes,
        dxgi_budget_bytes,
        is_uma,
        wddm32_capable,
    ) = probe_os_and_dxgi();

    let rebar_status = if is_uma {
        RebarStatus::UnifiedMemory
    } else if vx_core::switch::on("REVIVE_CVV") {
        RebarStatus::NvapiCvvOptIn
    } else if wddm32_capable {
        RebarStatus::Wddm32GpuUploadCapable
    } else {
        RebarStatus::DeferredToDeviceInit
    };

    HostCapabilities {
        cpu_vendor,
        physical_cores,
        logical_cores,
        has_sse4a,
        has_clzero,
        has_mwaitx,
        has_avx512,
        total_ram_bytes,
        avail_commit_bytes,
        gpu_vendor,
        dedicated_vram_bytes,
        dxgi_budget_bytes,
        is_uma,
        rebar_status,
    }
}

#[cfg(windows)]
fn probe_os_and_dxgi() -> (u64, u64, GpuVendor, u64, Option<u64>, bool, bool) {
    use std::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwLength` initialized for `MEMORYSTATUSEX`.
    let (ram, commit) = if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 {
        (mem.ullTotalPhys, mem.ullAvailPageFile)
    } else {
        (0, 0)
    };

    // Check Windows build >= 26100 (Windows 11 24H2 / WDDM 3.2 `GPU_UPLOAD` capable) via `ntdll!RtlGetVersion`.
    #[repr(C)]
    struct OsVersionInfoW {
        os_version_info_size: u32,
        major_version: u32,
        minor_version: u32,
        build_number: u32,
        platform_id: u32,
        csd_version: [u16; 128],
    }
    let ntdll_wide: [u16; 10] = [
        b'n' as u16,
        b't' as u16,
        b'd' as u16,
        b'l' as u16,
        b'l' as u16,
        b'.' as u16,
        b'd' as u16,
        b'l' as u16,
        b'l' as u16,
        0,
    ];
    // SAFETY: `ntdll.dll` is permanently loaded; `RtlGetVersion` fills `OsVersionInfoW`.
    let wddm32_capable = unsafe {
        let ntdll = LoadLibraryW(ntdll_wide.as_ptr());
        if !ntdll.is_null()
            && let Some(p) = GetProcAddress(ntdll, c"RtlGetVersion".as_ptr().cast())
        {
            let rtl_get_version: unsafe extern "system" fn(*mut OsVersionInfoW) -> i32 =
                std::mem::transmute(p);
            let mut ver: OsVersionInfoW = std::mem::zeroed();
            ver.os_version_info_size = size_of::<OsVersionInfoW>() as u32;
            rtl_get_version(&mut ver) == 0 && ver.build_number >= 26_100
        } else {
            false
        }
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

    let mut gpu_vendor = GpuVendor::Unknown;
    let mut vram_bytes = 0u64;
    let mut budget_bytes = None;
    let mut is_uma = false;

    let dxgi_wide: [u16; 9] = [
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
    // SAFETY: read-only DXGI adapter enumeration via `dxgi.dll`.
    unsafe {
        let dxgi = LoadLibraryW(dxgi_wide.as_ptr());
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
                        if gpu_vendor == GpuVendor::Unknown || vram > vram_bytes {
                            gpu_vendor = match desc.vendor_id {
                                0x10DE => GpuVendor::Nvidia,
                                0x1002 => GpuVendor::Amd,
                                0x8086 => GpuVendor::Intel,
                                other => GpuVendor::Other(other),
                            };
                            vram_bytes = vram;
                            is_uma = vram < GIB && (desc.shared_system_memory as u64) >= 2 * GIB;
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
                                    budget_bytes = Some(info.budget);
                                }
                                release(adapter3);
                            }
                            if has_f6 && vram >= GIB {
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

    (
        ram,
        commit,
        gpu_vendor,
        vram_bytes,
        budget_bytes,
        is_uma,
        wddm32_capable,
    )
}

#[cfg(not(windows))]
fn probe_os_and_dxgi() -> (u64, u64, GpuVendor, u64, Option<u64>, bool, bool) {
    (0, 0, GpuVendor::Unknown, 0, None, false, false)
}

static CONFIGURED_PLAN: OnceLock<AdaptivePlan> = OnceLock::new();

fn read_user_overrides(
    caps: &HostCapabilities,
    settings_file: Option<&Path>,
    stream_budget_mb: Option<u64>,
    card_budget_mb: Option<u64>,
) -> UserOverrides {
    let tex_upgrades_in_settings_ini = settings_file
        .and_then(|p| std::fs::read_to_string(p).ok())
        .is_some_and(|text| settings_ini_sets_tex_upgrades(&text));

    UserOverrides {
        adaptive_enabled: vx_core::switch::on_unless_off(SWITCH),
        jobpool_scale_set: vx_core::env::var_os("REVIVE_JOBPOOL_SCALE").is_some(),
        pager_warm_mb_set: vx_core::env::var_os("REVIVE_PAGER_WARM_MB").is_some(),
        textures_for_screen_set: vx_core::env::var_os("REVIVE_TEXTURES_FOR_SCREEN").is_some(),
        tex_upgrades_env: parse_tex_upgrades_env(
            vx_core::env::var(SWITCH_TEX_UPGRADES).ok().as_deref(),
        ),
        tex_upgrades_in_settings_ini,
        asked_stream_budget_bytes: stream_budget_mb.map(|mb| mb << 20),
        asked_card_budget_bytes: card_budget_mb.map(|mb| mb << 20),
        dxgi_budget_bytes: caps.dxgi_budget_bytes,
    }
}

/// Probes host hardware once, applies safe pre-launch environment pairings for
/// parameters the user left unset, logs one concise `tracing::info!` summary,
/// and caches the resulting [`AdaptivePlan`].
///
/// May be called explicitly before title hook installation, or lazily by
/// [`install_title_hooks`].
pub fn configure_pre_launch(
    stream_budget_mb: Option<u64>,
    card_budget_mb: Option<u64>,
) -> AdaptivePlan {
    *CONFIGURED_PLAN.get_or_init(|| {
        let caps = probe_host_capabilities();
        let settings_path = vx_hle::runtime::title().settings_file();
        let overrides = read_user_overrides(
            &caps,
            Some(settings_path.as_path()),
            stream_budget_mb,
            card_budget_mb,
        );
        let profile = HardwareProfile::classify(&caps);
        let plan = profile.plan(&overrides);

        if !plan.enabled {
            tracing::info!(
                cpu = profile.cpu_vendor.as_str(),
                cpu_tier = profile.cpu_tier.as_str(),
                ram_tier = profile.ram_tier.as_str(),
                vram_tier = profile.vram_tier.as_str(),
                "adaptive hardware: disabled by REVIVE_ADAPTIVE_HARDWARE=0"
            );
            return plan;
        }

        // Apply unset environment pairings before hook installation (`screen_textures`,
        // `jobpool`, and `pager` read these switches when their installers run).
        // SAFETY: runs on the single startup thread before title threads exist.
        unsafe {
            if let Some(scale) = plan.jobpool_scale
                && vx_core::env::var_os("REVIVE_JOBPOOL_SCALE").is_none()
            {
                std::env::set_var("REVIVE_JOBPOOL_SCALE", scale.to_string());
            }
            if let Some(warm_mb) = plan.pager_warm_mb
                && vx_core::env::var_os("REVIVE_PAGER_WARM_MB").is_none()
            {
                std::env::set_var("REVIVE_PAGER_WARM_MB", warm_mb.to_string());
            }
            if plan.enable_screen_textures
                && vx_core::env::var_os("REVIVE_TEXTURES_FOR_SCREEN").is_none()
            {
                std::env::set_var("REVIVE_TEXTURES_FOR_SCREEN", "auto");
            }
        }

        tracing::info!(
            cpu = profile.cpu_vendor.as_str(),
            cores = format_args!("{}C/{}T ({})", profile.physical_cores, profile.logical_cores, profile.cpu_tier.as_str()),
            ram = format_args!("{} MiB ({})", caps.total_ram_bytes >> 20, profile.ram_tier.as_str()),
            gpu = profile.gpu_vendor.as_str(),
            vram = format_args!("{} MiB ({})", caps.dedicated_vram_bytes >> 20, profile.vram_tier.as_str()),
            rebar = profile.rebar_status.as_str(),
            avx512 = profile.has_avx512,
            intel_sse4a_jit = plan.intel_sse4a_jit_active,
            native_clzero = plan.native_clzero_clearing_active,
            fence_mwaitx_patch = plan.fence_mwaitx_patch_active,
            jobpool_scale = ?plan.jobpool_scale,
            pager_warm_mb = ?plan.pager_warm_mb,
            screen_textures = plan.enable_screen_textures,
            tex_upgrades_per_frame = ?plan.tex_upgrades_per_frame,
            low_vram_guard = plan.low_vram_stream_guard_active,
            "adaptive hardware: host profile paired (REVIVE_ADAPTIVE_HARDWARE=0 disables)"
        );

        plan
    })
}

/// Installs byte-verified title-image hooks for the active [`AdaptivePlan`]
/// (ensuring [`configure_pre_launch`] has run first with `stream_budget_mb`
/// and `card_budget_mb` if not already called).
///
/// Call on the main startup thread after `vx_hle::settings::load` and
/// `reserve_low4g_cushion()`, right before `crate::hooks::screen_textures::install`,
/// `crate::hooks::stream_pager`, `crate::jobpool::install`, and `spawn_main`.
pub fn install_title_hooks(
    blake3_hex: &str,
    base: usize,
    size: usize,
    stream_budget_mb: Option<u64>,
    card_budget_mb: Option<u64>,
) {
    let plan = configure_pre_launch(stream_budget_mb, card_budget_mb);
    if !plan.enabled {
        return;
    }
    let Some(cap) = plan.tex_upgrades_per_frame else {
        return;
    };
    let settings_path = vx_hle::runtime::title().settings_file();
    if std::fs::read_to_string(&settings_path)
        .ok()
        .is_some_and(|text| settings_ini_sets_tex_upgrades(&text))
        && vx_core::env::var_os(SWITCH_TEX_UPGRADES).is_none()
    {
        return;
    }
    // SAFETY: caller provides the mapped title image base and extent before any title thread starts.
    if !unsafe { verify_tex_upgrades_sites(blake3_hex, base, size) } {
        tracing::debug!(
            "adaptive hardware: skipping texture_upgrades_a_frame hook (non-retail or modified code)"
        );
        return;
    }
    let stub = tex_upgrades_stub(cap);
    // SAFETY: all 4 retail sites matched above; 6-byte `mov eax, [rsi + 0x110]` is a whole instruction.
    match unsafe {
        vx_loader::call_stub(
            base + TEX_UPGRADES_LOAD_RVA,
            &TEX_UPGRADES_LOAD_BYTES,
            &stub,
        )
    } {
        Ok(()) => tracing::info!(
            cap,
            stock = STOCK_TEX_UPGRADES_PER_FRAME,
            "adaptive hardware: per-frame texture mip-upgrade convergence raised (live F10 / settings.ini still overrides)"
        ),
        Err(e) => tracing::warn!(
            "adaptive hardware: texture_upgrades_a_frame hook at title+{TEX_UPGRADES_LOAD_RVA:#x} not placed: {e}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_caps(
        cpu_vendor: CpuVendor,
        physical_cores: usize,
        ram_gib: u64,
        vram_gib: u64,
        is_uma: bool,
    ) -> HostCapabilities {
        let amd = cpu_vendor == CpuVendor::Amd;
        HostCapabilities {
            cpu_vendor,
            physical_cores,
            logical_cores: physical_cores * 2,
            has_sse4a: amd,
            has_clzero: amd,
            has_mwaitx: amd,
            has_avx512: false,
            total_ram_bytes: ram_gib * GIB,
            avail_commit_bytes: (ram_gib + 8) * GIB,
            gpu_vendor: if is_uma {
                GpuVendor::Amd
            } else {
                GpuVendor::Nvidia
            },
            dedicated_vram_bytes: vram_gib * GIB,
            dxgi_budget_bytes: (!is_uma && vram_gib > 0).then(|| (vram_gib - 1) * GIB),
            is_uma,
            rebar_status: if is_uma {
                RebarStatus::UnifiedMemory
            } else {
                RebarStatus::Wddm32GpuUploadCapable
            },
        }
    }

    fn default_overrides(dxgi_budget_bytes: Option<u64>) -> UserOverrides {
        UserOverrides {
            adaptive_enabled: true,
            dxgi_budget_bytes,
            ..UserOverrides::default()
        }
    }

    #[test]
    fn classifies_cpu_ram_and_vram_tiers_including_firmware_and_vbios_carveouts() {
        // 1. Entry 6C Intel + 15.6 GiB usable RAM + 7.8 GiB VBIOS-carved 8 GiB GPU.
        let mut intel_6c = sample_caps(CpuVendor::Intel, 6, 16, 8, false);
        intel_6c.total_ram_bytes = 15 * GIB + 600 * MIB;
        intel_6c.dedicated_vram_bytes = 7 * GIB + 850 * MIB;
        let p = HardwareProfile::classify(&intel_6c);
        assert_eq!(p.cpu_vendor, CpuVendor::Intel);
        assert_eq!(p.cpu_tier, CpuCoreTier::UpTo6);
        assert!(!p.has_sse4a && !p.has_clzero && !p.has_mwaitx);
        assert_eq!(p.ram_tier, RamTier::UpTo16GiB);
        assert!(!p.has_32gib_class_ram);
        assert_eq!(p.vram_tier, GpuVramTier::Constrained8GiB);

        // 2. Console-equivalent 8C AMD + 24 GiB RAM + 12 GiB GPU.
        let mut amd_8c = sample_caps(CpuVendor::Amd, 8, 24, 12, false);
        amd_8c.total_ram_bytes = 23 * GIB + 700 * MIB;
        amd_8c.dedicated_vram_bytes = 11 * GIB + 800 * MIB;
        let p = HardwareProfile::classify(&amd_8c);
        assert_eq!(p.cpu_tier, CpuCoreTier::Eight);
        assert!(p.has_sse4a && p.has_clzero && p.has_mwaitx);
        assert_eq!(p.ram_tier, RamTier::Mid24To32GiB);
        assert!(
            !p.has_32gib_class_ram,
            "24 GiB must not trigger >= 32 GiB pairings"
        );
        assert_eq!(p.vram_tier, GpuVramTier::ConsoleEquivalent10To12GiB);

        // 3. High-end 12C Intel + 31.6 GiB usable (32 GiB kit) + 15.7 GiB VBIOS-carved 16 GiB GPU.
        let mut intel_12c = sample_caps(CpuVendor::Intel, 12, 32, 16, false);
        intel_12c.total_ram_bytes = 31 * GIB + 600 * MIB;
        intel_12c.dedicated_vram_bytes = 15 * GIB + 700 * MIB;
        let p = HardwareProfile::classify(&intel_12c);
        assert_eq!(p.cpu_tier, CpuCoreTier::TwelvePlus);
        assert_eq!(p.ram_tier, RamTier::Mid24To32GiB);
        assert!(
            p.has_32gib_class_ram,
            "31.6 GiB usable is a 32 GiB desktop kit"
        );
        assert_eq!(p.vram_tier, GpuVramTier::High16PlusGiB);

        // 4. Enthusiast 16C AMD Zen 4/5 (AVX-512) + 63.5 GiB usable (64 GiB kit) + 23.6 GiB (24 GiB GPU).
        let mut amd_16c = sample_caps(CpuVendor::Amd, 16, 64, 24, false);
        amd_16c.has_avx512 = true;
        amd_16c.total_ram_bytes = 63 * GIB + 512 * MIB;
        amd_16c.dedicated_vram_bytes = 23 * GIB + 600 * MIB;
        let p = HardwareProfile::classify(&amd_16c);
        assert_eq!(p.cpu_tier, CpuCoreTier::SixteenPlus);
        assert!(p.has_avx512);
        assert_eq!(p.ram_tier, RamTier::High48PlusGiB);
        assert!(p.has_32gib_class_ram);
        assert_eq!(p.vram_tier, GpuVramTier::Enthusiast24PlusGiB);

        // 5. UMA APU stays in Constrained8GiB regardless of reported carveout.
        let uma = sample_caps(CpuVendor::Amd, 8, 32, 2, true);
        let p_uma = HardwareProfile::classify(&uma);
        assert_eq!(p_uma.vram_tier, GpuVramTier::Constrained8GiB);
        assert_eq!(p_uma.rebar_status, RebarStatus::UnifiedMemory);
    }

    #[test]
    fn adaptive_planner_scales_high_end_and_protects_constrained_gpus() {
        // 1. 6C Intel / 16 GiB RAM / 8 GiB VRAM:
        // Protected! No jobpool inflation, no screen_textures, stock 5 tex upgrades, Intel ISA flags true.
        let c_low = sample_caps(CpuVendor::Intel, 6, 16, 8, false);
        let p_low = HardwareProfile::classify(&c_low);
        let plan_low = p_low.plan(&default_overrides(c_low.dxgi_budget_bytes));
        assert!(plan_low.enabled);
        assert_eq!(plan_low.jobpool_scale, None);
        assert_eq!(plan_low.pager_warm_mb, None);
        assert!(!plan_low.enable_screen_textures);
        assert_eq!(plan_low.tex_upgrades_per_frame, None);
        assert!(plan_low.intel_sse4a_jit_active);
        assert!(plan_low.native_clzero_clearing_active);
        assert!(plan_low.fence_mwaitx_patch_active);
        assert!(plan_low.low_vram_stream_guard_active);

        // 2. 8C AMD / 32 GiB RAM / 10 GiB & 12 GiB VRAM:
        // Console-equivalent GPUs stay protected from extra VRAM demand!
        for vram in [10u64, 12] {
            let c_mid = sample_caps(CpuVendor::Amd, 8, 32, vram, false);
            let plan_mid =
                HardwareProfile::classify(&c_mid).plan(&default_overrides(c_mid.dxgi_budget_bytes));
            assert_eq!(plan_mid.jobpool_scale, None);
            assert!(!plan_mid.enable_screen_textures);
            assert_eq!(plan_mid.tex_upgrades_per_frame, None);
            assert!(!plan_mid.intel_sse4a_jit_active);
            assert!(!plan_mid.low_vram_stream_guard_active);
        }

        // 3. 12C Intel / 32 GiB RAM / 16 GiB VRAM:
        // Pairs jobpool_scale=8, screen_textures=true, tex_upgrades=10!
        let c_high = sample_caps(CpuVendor::Intel, 12, 32, 16, false);
        let plan_high =
            HardwareProfile::classify(&c_high).plan(&default_overrides(c_high.dxgi_budget_bytes));
        assert_eq!(plan_high.jobpool_scale, Some(8));
        assert_eq!(plan_high.pager_warm_mb, None);
        assert!(plan_high.enable_screen_textures);
        assert_eq!(plan_high.tex_upgrades_per_frame, Some(10));
        assert!(plan_high.intel_sse4a_jit_active);

        // 4. 16C AMD / 64 GiB RAM / 24 GiB VRAM:
        // Pairs jobpool_scale=12, pager_warm_mb=1024, screen_textures=true, tex_upgrades=20!
        let c_enth = sample_caps(CpuVendor::Amd, 16, 64, 24, false);
        let plan_enth =
            HardwareProfile::classify(&c_enth).plan(&default_overrides(c_enth.dxgi_budget_bytes));
        assert_eq!(plan_enth.jobpool_scale, Some(12));
        assert_eq!(plan_enth.pager_warm_mb, Some(1024));
        assert!(plan_enth.enable_screen_textures);
        assert_eq!(plan_enth.tex_upgrades_per_frame, Some(20));
    }

    #[test]
    fn rule_one_never_overrides_explicit_env_cli_budgets_or_settings_ini() {
        let c_enth = sample_caps(CpuVendor::Amd, 16, 64, 24, false);
        let prof = HardwareProfile::classify(&c_enth);

        // Kill switch `REVIVE_ADAPTIVE_HARDWARE=0` disables everything.
        let off = prof.plan(&UserOverrides {
            adaptive_enabled: false,
            dxgi_budget_bytes: c_enth.dxgi_budget_bytes,
            ..UserOverrides::default()
        });
        assert!(!off.enabled);
        assert_eq!(off.jobpool_scale, None);
        assert_eq!(off.pager_warm_mb, None);
        assert!(!off.enable_screen_textures);
        assert_eq!(off.tex_upgrades_per_frame, None);

        // User env / `settings.ini` flags suppress each corresponding adaptive override.
        let user_fixed = prof.plan(&UserOverrides {
            adaptive_enabled: true,
            jobpool_scale_set: true,
            pager_warm_mb_set: true,
            textures_for_screen_set: true,
            tex_upgrades_in_settings_ini: true,
            dxgi_budget_bytes: c_enth.dxgi_budget_bytes,
            ..UserOverrides::default()
        });
        assert_eq!(user_fixed.jobpool_scale, None);
        assert_eq!(user_fixed.pager_warm_mb, None);
        assert!(!user_fixed.enable_screen_textures);
        assert_eq!(user_fixed.tex_upgrades_per_frame, None);

        // Explicit `--card-budget 8192` or `--stream-budget 2048` on a 24 GiB GPU disables high-VRAM streamer boosts.
        let card_capped = prof.plan(&UserOverrides {
            adaptive_enabled: true,
            asked_card_budget_bytes: Some(8 * GIB),
            dxgi_budget_bytes: c_enth.dxgi_budget_bytes,
            ..UserOverrides::default()
        });
        assert!(!card_capped.enable_screen_textures);
        assert_eq!(card_capped.tex_upgrades_per_frame, None);

        let stream_capped = prof.plan(&UserOverrides {
            adaptive_enabled: true,
            asked_stream_budget_bytes: Some(2 * GIB),
            dxgi_budget_bytes: c_enth.dxgi_budget_bytes,
            ..UserOverrides::default()
        });
        assert!(!stream_capped.enable_screen_textures);
        assert_eq!(stream_capped.tex_upgrades_per_frame, None);

        // Explicit `REVIVE_TEX_UPGRADES_PER_FRAME` values are honored or turned off cleanly.
        assert_eq!(parse_tex_upgrades_env(None), None);
        assert_eq!(parse_tex_upgrades_env(Some("  ")), None);
        for off_w in ["0", "off", "OFF", "false", "no", "default"] {
            assert_eq!(parse_tex_upgrades_env(Some(off_w)), Some(None));
        }
        assert_eq!(parse_tex_upgrades_env(Some("15")), Some(Some(15)));
        assert_eq!(parse_tex_upgrades_env(Some("100")), Some(Some(40)));
    }

    #[test]
    fn settings_ini_parser_detects_explicit_current_and_legacy_keys() {
        assert!(!settings_ini_sets_tex_upgrades(""));
        assert!(!settings_ini_sets_tex_upgrades(
            "; Project ReVIve settings (schema = 1)\n[untested]\ntexture_upgrades_a_frame = default\n"
        ));
        assert!(!settings_ini_sets_tex_upgrades(
            "; texture_upgrades_a_frame = 20\n# max_tex_upgrades_per_frame = 10\n"
        ));
        assert!(settings_ini_sets_tex_upgrades(
            "[untested]\ntexture_upgrades_a_frame = 5\n"
        ));
        assert!(settings_ini_sets_tex_upgrades(
            "[untested]\nmax_tex_upgrades_per_frame = 20\n"
        ));
        // Later reset to `default` clears an earlier duplicate line.
        assert!(!settings_ini_sets_tex_upgrades(
            "max_tex_upgrades_per_frame = 10\ntexture_upgrades_a_frame = default\n"
        ));
    }

    #[test]
    fn retail_site_verification_checks_hash_bounds_and_all_four_sites() {
        let min_size = 0x0224_3660usize;
        let mut fake = vec![0u8; min_size];
        for &(rva, bytes) in TEX_UPGRADES_SITES {
            fake[rva..rva + bytes.len()].copy_from_slice(bytes);
        }
        let base = fake.as_ptr() as usize;

        // SAFETY: `fake` spans `0..min_size`.
        unsafe {
            assert!(verify_tex_upgrades_sites(RETAIL_BUILD, base, min_size));
            assert!(!verify_tex_upgrades_sites(
                &RETAIL_BUILD[..32],
                base,
                min_size
            ));
            assert!(!verify_tex_upgrades_sites(
                RETAIL_BUILD,
                base,
                TEX_UPGRADES_LOAD_RVA + 3
            ));
        }

        // Corrupt 1 byte in one of the reader sites (`+0x2203986`): must fail closed!
        fake[0x0220_3986 + 2] ^= 0xFF;
        // SAFETY: `fake` spans `0..min_size`.
        assert!(!unsafe { verify_tex_upgrades_sites(RETAIL_BUILD, base, min_size) });
    }

    #[test]
    fn tex_upgrades_stub_decodes_cleanly_and_executes_preserving_flags_and_f10_choices() {
        use iced_x86::{Decoder, DecoderOptions, Mnemonic};

        let code = tex_upgrades_stub(10);
        let ip = 0x7FF0_0000_0000u64;
        let insns: Vec<_> = Decoder::with_ip(64, &code, ip, DecoderOptions::NONE)
            .iter()
            .collect();
        let mnems: Vec<_> = insns.iter().map(|i| i.mnemonic()).collect();
        assert!(insns.iter().all(|i| !i.is_invalid()));
        assert_eq!(
            mnems,
            [
                Mnemonic::Pushfq,
                Mnemonic::Mov,
                Mnemonic::Cmp,
                Mnemonic::Jne,
                Mnemonic::Mov,
                Mnemonic::Popfq,
                Mnemonic::Ret,
            ]
        );
        assert_eq!(insns[3].near_branch_target(), insns[5].ip());

        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            use windows_sys::Win32::System::Memory::{
                MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE,
                VirtualAlloc, VirtualFree, VirtualProtect,
            };

            const ARITH_FLAGS: u64 =
                (1 << 0) | (1 << 2) | (1 << 4) | (1 << 6) | (1 << 7) | (1 << 11);

            // SAFETY: private 4 KiB page transitioned RW -> RX and freed below.
            let page = unsafe {
                VirtualAlloc(
                    std::ptr::null(),
                    4096,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            } as *mut u8;
            assert!(!page.is_null());

            for cap in [10u32, 20] {
                let stub = tex_upgrades_stub(cap);
                let mut old = 0u32;
                // SAFETY: writing 19-byte stub and marking RX.
                unsafe {
                    assert_ne!(
                        VirtualProtect(page.cast(), 4096, PAGE_READWRITE, &mut old),
                        0
                    );
                    std::ptr::copy_nonoverlapping(stub.as_ptr(), page, stub.len());
                    assert_ne!(
                        VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old),
                        0
                    );
                }

                let mut sys_block = vec![0u8; 0x200];
                for &(block_val, expected_eax) in &[
                    (5i32, cap), // Stock console default (5) -> upgraded to adaptive cap!
                    (1, 1),      // User F10 / settings.ini choice 1 -> preserved!
                    (2, 2),      // User F10 / settings.ini choice 2 -> preserved!
                    (20, 20),    // User F10 / settings.ini choice 20 -> preserved!
                    (40, 40),    // User F10 / settings.ini choice 40 -> preserved!
                ] {
                    sys_block[0x110..0x114].copy_from_slice(&block_val.to_le_bytes());
                    for set_flags in [false, true] {
                        let mask: u64 = if set_flags { ARITH_FLAGS } else { 0 };
                        let clear: u64 = !ARITH_FLAGS;
                        let mut eax_out: u32;
                        let mut rsi_io = sys_block.as_ptr() as usize;
                        let (fi, fo, ri, ro): (u64, u64, u64, u64);
                        // SAFETY: executing our 19-byte RX stub with `rsi` pointing to `sys_block`.
                        unsafe {
                            std::arch::asm!(
                                "pushfq",
                                "and qword ptr [rsp], {clear}",
                                "or qword ptr [rsp], {mask}",
                                "popfq",
                                "pushfq",
                                "pop {fi}",
                                "mov {ri}, rsp",
                                "call {stub}",
                                "mov {ro}, rsp",
                                "pushfq",
                                "pop {fo}",
                                stub = in(reg) page,
                                clear = in(reg) clear,
                                mask = in(reg) mask,
                                fi = lateout(reg) fi,
                                fo = lateout(reg) fo,
                                ri = lateout(reg) ri,
                                ro = lateout(reg) ro,
                                inout("rsi") rsi_io,
                                out("eax") eax_out,
                            );
                        }
                        assert_eq!(eax_out, expected_eax, "cap={cap} block_val={block_val}");
                        assert_eq!(rsi_io, sys_block.as_ptr() as usize, "RSI altered");
                        assert_eq!(fo, fi, "RFLAGS altered");
                        assert_eq!(ro, ri, "RSP altered");
                    }
                }
            }

            // SAFETY: free test page.
            unsafe { VirtualFree(page.cast(), 0, MEM_RELEASE) };
        }
    }

    #[cfg(windows)]
    #[test]
    fn live_host_probe_populates_valid_cpu_and_memory_capabilities() {
        let caps = probe_host_capabilities();
        assert!(caps.physical_cores >= 1);
        assert!(caps.logical_cores >= caps.physical_cores);
        assert!(caps.total_ram_bytes >= 1 << 30);
        let profile = HardwareProfile::classify(&caps);
        let plan = profile.plan(&default_overrides(caps.dxgi_budget_bytes));
        assert!(plan.enabled);
    }
}
