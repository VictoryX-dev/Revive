//! Official first-party vendor SDK & DLL downloader and SHA-256 verifier.
//!
//! Keeps the repository and packaged installer free of third-party vendor binaries: downloads run
//! only on the user's PC on explicit click, streaming over Windows' built-in WinHTTP stack
//! (honoring system proxy settings and following HTTPS redirects) from each vendor's official
//! GitHub / NuGet release and verifying every file against its pinned FIPS 180-4 SHA-256 digest
//! in an isolated staging folder before committing atomically to the target directory.
//!
//! One download is not a vendor's: the MFG Unlocker, offered on NVIDIA RTX 20 and RTX 30 cards
//! only, is an unofficial mod, taken from its author's GitHub release with the same checks.

use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::process::Wake;

/// Supported first-party vendor SDK bundles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SdkKind {
    Dlss,
    Xess,
    FidelityFx,
    Agility,
    Sdl3,
}

impl SdkKind {
    pub const ALL: [SdkKind; 5] = [Self::Dlss, Self::Xess, Self::FidelityFx, Self::Agility, Self::Sdl3];

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dlss" | "dlss4" => Some(Self::Dlss),
            "xess" | "xess3" => Some(Self::Xess),
            "fidelityfx" | "fsr" | "ffx" => Some(Self::FidelityFx),
            "agility" | "d3d12" | "d3d12-agility" => Some(Self::Agility),
            "sdl3" | "sdl" => Some(Self::Sdl3),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Dlss => "dlss",
            Self::Xess => "xess",
            Self::FidelityFx => "fidelityfx",
            Self::Agility => "agility",
            Self::Sdl3 => "sdl3",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Dlss => "NVIDIA DLSS 4",
            Self::Xess => "Intel XeSS",
            Self::FidelityFx => "AMD FidelityFX",
            Self::Agility => "Microsoft D3D12 Agility SDK",
            Self::Sdl3 => "SDL3",
        }
    }

    pub fn version(self) -> &'static str {
        match self {
            Self::Dlss => "v310.9.16",
            Self::Xess => "v3.0.2",
            Self::FidelityFx => "v2.4.0",
            Self::Agility => "v1.620.2",
            Self::Sdl3 => "v3.4.22",
        }
    }

    pub fn toast_name(self) -> &'static str {
        match self {
            Self::Dlss => "NVIDIA DLSS 4 (v310.9.16)",
            Self::Xess => "Intel XeSS SDK (v3.0.2)",
            Self::FidelityFx => "AMD FidelityFX SDK (v2.4.0)",
            Self::Agility => "Microsoft D3D12 Agility SDK (v1.620.2)",
            Self::Sdl3 => "SDL3 (v3.4.22)",
        }
    }

    pub fn features(self) -> &'static str {
        match self {
            Self::Dlss => "SR + FG + Transformer Ray Reconstruction",
            Self::Xess => "XeSS + XeFG + XeLL",
            Self::FidelityFx => "FSR 4 / 3.1 + Frame Generation + Ray Regeneration",
            Self::Agility => "D3D12Core.dll runtime",
            Self::Sdl3 => "Gamepad, audio & windowing",
        }
    }

    pub fn install_label(self) -> &'static str {
        match self {
            Self::Dlss => "Install DLSS 4",
            Self::Xess => "Install XeSS 3",
            Self::FidelityFx => "Install FidelityFX",
            Self::Agility => "Install Agility SDK",
            Self::Sdl3 => "Install SDL3",
        }
    }

    pub fn vendor(self) -> &'static str {
        match self {
            Self::Dlss => "nvidia",
            Self::Xess => "intel",
            Self::FidelityFx => "amd",
            Self::Agility => "microsoft",
            Self::Sdl3 => "sdl",
        }
    }

    pub fn is_upscaler(self) -> bool {
        matches!(self, Self::Dlss | Self::Xess | Self::FidelityFx)
    }

    /// Subfolder name for SDKs that support `<runtime_dir>\<sub_dir>` and
    /// `%LOCALAPPDATA%\ReVIve\sdk\<sub_dir>` fallback.
    pub fn fallback_subdir(self) -> Option<&'static str> {
        match self {
            Self::Dlss => Some("dlss"),
            Self::Xess => Some("xess"),
            Self::FidelityFx => Some("fidelityfx"),
            Self::Agility | Self::Sdl3 => None,
        }
    }

    pub fn source_label(self) -> &'static str {
        match self {
            Self::Dlss => "NVIDIA/DLSS (v310.9.16)",
            Self::Xess => "intel/xess (v3.0.2)",
            Self::FidelityFx => "GPUOpen FidelityFX-SDK (v2.4.0)",
            Self::Agility => "NuGet Microsoft.Direct3D.D3D12 (1.620.2)",
            Self::Sdl3 => "libsdl-org/SDL (release-3.4.22)",
        }
    }

    pub fn source_url(self) -> &'static str {
        match self {
            Self::Dlss => "https://github.com/NVIDIA/DLSS/tree/v310.9.16",
            Self::Xess => "https://github.com/intel/xess/releases/tag/v3.0.2",
            Self::FidelityFx => "https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/v2.4.0",
            Self::Agility => "https://www.nuget.org/packages/Microsoft.Direct3D.D3D12/1.620.2",
            Self::Sdl3 => "https://github.com/libsdl-org/SDL/releases/tag/release-3.4.22",
        }
    }

    pub fn required_dlls(self) -> &'static [&'static str] {
        match self {
            Self::Dlss => &["nvngx_dlss.dll", "nvngx_dlssd.dll", "nvngx_dlssg.dll"],
            Self::Xess => &["libxess.dll", "libxess_fg.dll", "libxell.dll"],
            Self::FidelityFx => &[
                "amd_fidelityfx_loader_dx12.dll",
                "amd_fidelityfx_upscaler_dx12.dll",
                "amd_fidelityfx_framegeneration_dx12.dll",
                "amd_fidelityfx_denoiser_dx12.dll",
            ],
            Self::Agility => &["D3D12Core.dll"],
            Self::Sdl3 => &["SDL3.dll"],
        }
    }

    pub fn bundle(self) -> &'static BundleSpec {
        match self {
            Self::Dlss => &DLSS_BUNDLE,
            Self::Xess => &XESS_BUNDLE,
            Self::FidelityFx => &FIDELITYFX_BUNDLE,
            Self::Agility => &AGILITY_BUNDLE,
            Self::Sdl3 => &SDL3_BUNDLE,
        }
    }
}

/// One directly downloaded raw file from an official HTTPS release tag.
#[derive(Clone, Copy, Debug)]
pub struct DirectFile {
    pub url: &'static str,
    pub target_name: &'static str,
    pub size: Option<u64>,
    pub sha256: &'static str,
}

/// One file extracted from an official `.zip` / `.nupkg` archive, matched by filename + SHA-256.
#[derive(Clone, Copy, Debug)]
pub struct ArchiveFile {
    pub archive_name: &'static str,
    pub target_name: &'static str,
    pub size: Option<u64>,
    pub sha256: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub enum BundleSource {
    DirectFiles(&'static [DirectFile]),
    ZipArchive {
        url: &'static str,
        label: &'static str,
        files: &'static [ArchiveFile],
    },
}

#[derive(Clone, Copy, Debug)]
pub struct BundleSpec {
    #[allow(dead_code)]
    pub kind: SdkKind,
    pub source: BundleSource,
}

static DLSS_BUNDLE: BundleSpec = BundleSpec {
    kind: SdkKind::Dlss,
    source: BundleSource::DirectFiles(&[
        DirectFile {
            url: "https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/Windows_x86_64/rel/nvngx_dlss.dll",
            target_name: "nvngx_dlss.dll",
            size: Some(58_956_912),
            sha256: "d00b5b0ab29c3ca101b70c3a5ecb3a01b7ef33766a3383a28a18623083e6123e",
        },
        DirectFile {
            url: "https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/Windows_x86_64/rel/nvngx_dlssd.dll",
            target_name: "nvngx_dlssd.dll",
            size: Some(48_343_664),
            sha256: "b49435ae346f227feafe7bbe937d88277ea0ee7323975ec06488f377fdb46cee",
        },
        DirectFile {
            url: "https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/Windows_x86_64/rel/nvngx_dlssg.dll",
            target_name: "nvngx_dlssg.dll",
            size: Some(7_506_544),
            sha256: "8d59d49b36410dd6b62fef2503a5871d347415bd85d943fa0848563a95dd50c7",
        },
        DirectFile {
            url: "https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/LICENSE.txt",
            target_name: "LICENSE-NVIDIA-DLSS.txt",
            size: Some(26_620),
            sha256: "d4216e39ebef5f9b50a6712ebb37beeb5379862a67733a9999c651f21592aaf0",
        },
    ]),
};

static XESS_BUNDLE: BundleSpec = BundleSpec {
    kind: SdkKind::Xess,
    source: BundleSource::ZipArchive {
        url: "https://github.com/intel/xess/releases/download/v3.0.2/XeSS_SDK_3.0.2.zip",
        label: "XeSS_SDK_3.0.2.zip",
        files: &[
            ArchiveFile {
                archive_name: "libxess.dll",
                target_name: "libxess.dll",
                size: Some(77_795_704),
                sha256: "251659dd84a3e84de67c886a4186e01f3eca49b00641906fe38bb6b807e5d5b7",
            },
            ArchiveFile {
                archive_name: "libxess_fg.dll",
                target_name: "libxess_fg.dll",
                size: Some(22_957_432),
                sha256: "ec5e0c65e075570c6ede72618bb666d0be0c2e10b2ea9762c0fe8cb8e375ab27",
            },
            ArchiveFile {
                archive_name: "libxell.dll",
                target_name: "libxell.dll",
                size: Some(415_368),
                sha256: "d2030dcd694fda8f2ec7e044b13e6db8f0b56d4ba9113a5efad334e3f3ded8c7",
            },
            ArchiveFile {
                archive_name: "LICENSE.txt",
                target_name: "LICENSE-Intel-XeSS.txt",
                size: Some(4_194),
                sha256: "784be42c39a4a4d03cf85d88e15e59d75828fca773ce45b8dbfffbd7eaf208df",
            },
        ],
    },
};

static FIDELITYFX_BUNDLE: BundleSpec = BundleSpec {
    kind: SdkKind::FidelityFx,
    source: BundleSource::DirectFiles(&[
        DirectFile {
            url: "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX/signedbin/amd_fidelityfx_loader_dx12.dll",
            target_name: "amd_fidelityfx_loader_dx12.dll",
            size: None,
            sha256: "e2191d3c0828be45eb8affd4e3ec0378f2293adc345b772a7170edcf3b021ecb",
        },
        DirectFile {
            url: "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX/signedbin/amd_fidelityfx_upscaler_dx12.dll",
            target_name: "amd_fidelityfx_upscaler_dx12.dll",
            size: None,
            sha256: "aad4fccccb29084a655f9a4f9f613bd22c8c03fb4a0f8840148cc6543b4ccace",
        },
        DirectFile {
            url: "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX/signedbin/amd_fidelityfx_framegeneration_dx12.dll",
            target_name: "amd_fidelityfx_framegeneration_dx12.dll",
            size: None,
            sha256: "e6843252f58b0341a0d80f6a20bc0d840643ee95bc48c22cac08745344577bb6",
        },
        DirectFile {
            url: "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX/signedbin/amd_fidelityfx_denoiser_dx12.dll",
            target_name: "amd_fidelityfx_denoiser_dx12.dll",
            size: None,
            sha256: "4ca5182d5c8a855441e0c82673716e4776f9afcfadfdb4225d2fc6113b0f853c",
        },
        DirectFile {
            url: "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX/docs/license.md",
            target_name: "LICENSE-AMD-FidelityFX.md",
            size: None,
            sha256: "32357259b965d6a8001e9e508ba60eda6034027c5923a7d226ffbaff813c2bfb",
        },
    ]),
};

static AGILITY_BUNDLE: BundleSpec = BundleSpec {
    kind: SdkKind::Agility,
    source: BundleSource::ZipArchive {
        url: "https://www.nuget.org/api/v2/package/Microsoft.Direct3D.D3D12/1.620.2",
        label: "Microsoft.Direct3D.D3D12.1.620.2.nupkg",
        files: &[
            ArchiveFile {
                archive_name: "D3D12Core.dll",
                target_name: "D3D12Core.dll",
                size: None,
                sha256: "70a6d47d335b4a15180544c01a35b84474522a369dc582d85fe057313a3aeaa0",
            },
            ArchiveFile {
                archive_name: "LICENSE.txt",
                target_name: "LICENSE-Microsoft-D3D12-Agility-SDK.txt",
                size: None,
                sha256: "c30b054818f141f016901bbb6260069bed3bdb0ee30bbad52f389258ec1a50af",
            },
        ],
    },
};

static SDL3_BUNDLE: BundleSpec = BundleSpec {
    kind: SdkKind::Sdl3,
    source: BundleSource::ZipArchive {
        url: "https://github.com/libsdl-org/SDL/releases/download/release-3.4.22/SDL3-3.4.22-win32-x64.zip",
        label: "SDL3-3.4.22-win32-x64.zip",
        files: &[
            ArchiveFile {
                archive_name: "SDL3.dll",
                target_name: "SDL3.dll",
                size: None,
                sha256: "6cffcf8abea2d0368ac7685e1e9bdf02a4f8d02bc33f623801f5898de70c9aa1",
            },
            ArchiveFile {
                archive_name: "LICENSE.txt",
                target_name: "LICENSE-SDL3.txt",
                size: None,
                sha256: "1c040b8271b37e5076359f8fd54240e371114112924d2df81ef87c7d6a1dfdfd",
            },
        ],
    },
};

// ---------------------------------------------------------------------------
// Optional one-click official AMD GPU Services (AGS 6.3.1, MIT) bundle.
//
// Official public release archive:
// https://github.com/GPUOpen-LibrariesAndSDKs/AGS_SDK/archive/refs/tags/v6.3.1.zip
// (verified archive SHA-256: 46d5390997144516a919f63925c4584e2160305e81ee6fb3007149b7926daa75).

pub const AGS_ID: &str = "ags";
pub const AGS_NAME: &str = "AMD GPU Services (AGS)";
pub const AGS_VERSION: &str = "v6.3.1";
pub const AGS_TOAST_NAME: &str = "AMD GPU Services (AGS) (v6.3.1)";
pub const AGS_FEATURES: &str = "Native Radeon DX12 device & shader intrinsics";
pub const AGS_INSTALL_LABEL: &str = "Install AMD AGS";
pub const AGS_VENDOR: &str = "amd";
pub const AGS_SUBDIR: &str = "ags";
pub const AGS_SOURCE_LABEL: &str = "GPUOpen AGS_SDK (v6.3.1)";
pub const AGS_SOURCE_URL: &str = "https://github.com/GPUOpen-LibrariesAndSDKs/AGS_SDK/releases/tag/v6.3.1";
pub const AGS_REQUIRED_DLLS: &[&str] = &["amd_ags_x64.dll"];

pub static AGS_BUNDLE_SOURCE: BundleSource = BundleSource::ZipArchive {
    url: "https://github.com/GPUOpen-LibrariesAndSDKs/AGS_SDK/archive/refs/tags/v6.3.1.zip",
    label: "AGS_SDK-6.3.1.zip",
    files: &[
        ArchiveFile {
            archive_name: "amd_ags_x64.dll",
            target_name: "amd_ags_x64.dll",
            size: Some(179_472),
            sha256: "482b241ea855fdd59aaa7687c385ce4165b5340857e6a0e6d15ba27ecb65ee70",
        },
        ArchiveFile {
            archive_name: "LICENSE.txt",
            target_name: "LICENSE-AMD-AGS.txt",
            size: Some(1_094),
            sha256: "23a6e8fc35de67d8c703134a6539736317438a5d9f90ab9ca9d04236ebf6ac81",
        },
    ],
};

pub fn is_ags_id(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "ags" | "amd-ags" | "amd_ags" | "ags6"
    )
}

// ---------------------------------------------------------------------------
// Optional one-click DLSS frame generation unlock for NVIDIA RTX 20 and RTX 30 cards: the
// unofficial MFG Unlocker (MIT) and NVIDIA's Streamline (MIT), which it works through. The
// runtime unlocks RTX 40 itself (`vx-gpu`'s `mfg.rs`), and RTX 50 needs no unlock.

pub const FG_ID: &str = "fg-unlock";
pub const FG_NAME: &str = "MFG Unlocker";

/// Where `revive-runtime.exe` looks for the unlocker, and the names it takes.
pub const FG_UNLOCKER_SUBDIR: &str = "mfg";
const FG_UNLOCKER_NAMES: &[&str] = &["winmm.dll", "MFGUnlocker.dll"];
pub const FG_STREAMLINE_SUBDIR: &str = "streamline";
const FG_STREAMLINE_DLLS: &[&str] = &[
    "sl.interposer.dll",
    "sl.common.dll",
    "sl.dlss_g.dll",
    "sl.reflex.dll",
    "sl.pcl.dll",
];

static FG_UNLOCKER_LICENSE: BundleSource = BundleSource::DirectFiles(&[DirectFile {
    url: "https://raw.githubusercontent.com/dashdogy/MFG-Unlocker/v1.8.2/LICENSE",
    target_name: "LICENSE-MFG-Unlocker.txt",
    size: Some(1_071),
    sha256: "433da96087fd9b91afd44c6350ca92da53167c9636a0a71e428f71036d8c372f",
}]);

static FG_UNLOCKER: BundleSource = BundleSource::ZipArchive {
    url: "https://github.com/dashdogy/MFG-Unlocker/releases/download/v1.8.2/MFGUnlocker-v1.8.2.zip",
    label: "MFGUnlocker-v1.8.2.zip",
    files: &[ArchiveFile {
        archive_name: "MFGUnlocker.dll",
        target_name: "winmm.dll",
        size: Some(20_100_096),
        sha256: "b61d7f8441a369b2b2c795b73ed4a17d2ca379ed26ab48f45bd31c50a442089a",
    }],
};

static FG_STREAMLINE: BundleSource = BundleSource::ZipArchive {
    url: "https://github.com/NVIDIA-RTX/Streamline/releases/download/v2.14.16/streamline-sdk-v2.14.16.zip",
    label: "streamline-sdk-v2.14.16.zip",
    files: &[
        ArchiveFile {
            archive_name: "sl.interposer.dll",
            target_name: "sl.interposer.dll",
            size: Some(652_928),
            sha256: "b1d7395aebd7b9722841d64dcf7433680020b6a8e421f851c16d5ba0c2182edf",
        },
        ArchiveFile {
            archive_name: "sl.common.dll",
            target_name: "sl.common.dll",
            size: Some(843_904),
            sha256: "38eea3b4209afc455636ea372b5933d65fcc13becec6c84d101dcfc4d8648f75",
        },
        ArchiveFile {
            archive_name: "sl.dlss_g.dll",
            target_name: "sl.dlss_g.dll",
            size: Some(637_056),
            sha256: "3ed9538df724993bea8a050195a6a78b9c8c8a566d5b05ade477aab3c390e90f",
        },
        ArchiveFile {
            archive_name: "sl.reflex.dll",
            target_name: "sl.reflex.dll",
            size: Some(388_736),
            sha256: "443577e869352436ff7ec8f4d9c90418d3e95368436ce219261e0f4f07a38122",
        },
        ArchiveFile {
            archive_name: "sl.pcl.dll",
            target_name: "sl.pcl.dll",
            size: Some(360_064),
            sha256: "5698c38e722318681f215c9fe68e45b9bedd51378acc699d8eee26e961e57770",
        },
        ArchiveFile {
            archive_name: "license.txt",
            target_name: "LICENSE-NVIDIA-Streamline.txt",
            size: Some(1_591),
            sha256: "7b6f23e7d6f3ad6292f9308d2b42cdc3d82ae4e9b2abb55f230279d83bedd43d",
        },
    ],
};

/// Whether the card is one DLSS frame generation needs the external unlocker on: an NVIDIA
/// RTX 20 or RTX 30 (a GTX 16 has no DLSS).
pub fn needs_fg_unlock(gpu: Option<&crate::hw::GpuInfo>) -> bool {
    gpu.is_some_and(|g| {
        g.vendor_id == crate::hw::VENDOR_NVIDIA
            && matches!(
                g.family,
                crate::hw::GpuFamily::NvidiaAmpere | crate::hw::GpuFamily::NvidiaTuring
            )
            && g.name.to_ascii_lowercase().contains("rtx")
    })
}

/// Which of the two are there, as the runtime looks for them: (unlocker, Streamline).
pub fn fg_unlock_present(runtime_dir: &Path, local_appdata: &Path) -> (bool, bool) {
    let revive = local_appdata.join("ReVIve");
    let unlocker = [
        runtime_dir.join(FG_UNLOCKER_SUBDIR),
        revive.join("mfg"),
        revive.join("mfg-unlocker"),
    ]
    .iter()
    .any(|dir| FG_UNLOCKER_NAMES.iter().any(|name| dir.join(name).is_file()));
    let streamline = [FG_STREAMLINE_SUBDIR, "dlss"]
        .iter()
        .map(|sub| runtime_dir.join(sub))
        .find(|dir| dir.join(FG_STREAMLINE_DLLS[0]).is_file())
        .is_some_and(|dir| FG_STREAMLINE_DLLS.iter().all(|name| dir.join(name).is_file()));
    (unlocker, streamline)
}

/// The unlock's entry in the list of SDK downloads (`Core::sdk_bundles_view`), on the cards that
/// need it ([`needs_fg_unlock`]). `confirm` is asked before anything is downloaded.
pub fn fg_bundle_view(runtime_dir: Option<&Path>, local_appdata: &Path, blocked: Option<&str>) -> serde_json::Value {
    let (unlocker, streamline) = runtime_dir.map_or((false, false), |rt| fg_unlock_present(rt, local_appdata));
    let blocked = blocked.or(runtime_dir.is_none().then_some("revive-runtime.exe was not found."));
    serde_json::json!({
        "kind": FG_ID,
        "name": FG_NAME,
        "version": "v1.8.2",
        "title": "MFG Unlocker v1.8.2 + NVIDIA Streamline v2.14.16",
        "features": "RTX 20 / 30 frame generation, unofficial",
        "install_label": "Install MFG Unlocker",
        "confirm": {
            "title": "Install MFG Unlocker?",
            "text": "This downloads about 283 MB from GitHub: MFG Unlocker v1.8.2 and NVIDIA Streamline v2.14.16. MFG Unlocker is an unofficial mod, made neither by NVIDIA nor by ReVIve: it changes NVIDIA's frame generation while the game runs, and can cause crashes or a wrong picture. It goes into the mfg and streamline folders beside revive-runtime.exe. Do not copy it into games with anti-cheat.",
            "yes": "Download and install",
        },
        "vendor": "nvidia",
        "source": "GitHub: dashdogy/MFG-Unlocker, NVIDIA-RTX/Streamline",
        "upscaler": true,
        "relevant": true,
        "recommended": false,
        "installed": unlocker && streamline,
        "partial": false,
        "can_install": blocked.is_none(),
        "blocked_reason": blocked,
        "target_dir": runtime_dir.map(|p| p.display().to_string()),
        "uses_fallback": false,
    })
}

/// What is still to be downloaded, each with its folder beside `revive-runtime.exe`: the only
/// place the runtime looks for Streamline in, so there is no other folder to fall back to.
fn fg_steps(runtime_dir: &Path, local_appdata: &Path) -> Result<Vec<(BundleSource, TargetResolution)>, String> {
    let (unlocker, streamline) = fg_unlock_present(runtime_dir, local_appdata);
    let mut steps = Vec::new();
    for (there, sub, sources) in [
        (
            unlocker,
            FG_UNLOCKER_SUBDIR,
            &[FG_UNLOCKER_LICENSE, FG_UNLOCKER][..],
        ),
        (streamline, FG_STREAMLINE_SUBDIR, &[FG_STREAMLINE][..]),
    ] {
        if there {
            continue;
        }
        let dir = runtime_dir.join(sub);
        if !can_write_dir(&dir) {
            return Err(format!("Cannot write to {}.", dir.display()));
        }
        steps.extend(sources.iter().map(|&source| {
            let target = TargetResolution {
                dir: dir.clone(),
                used_fallback: false,
            };
            (source, target)
        }));
    }
    Ok(steps)
}

// ---------------------------------------------------------------------------
// Self-contained FIPS 180-4 SHA-256 implementation.

const SHA256_H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
    0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
    0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
    0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
    0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
    0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: SHA256_H0,
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().unwrap();
            Self::compress(&mut self.state, block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub fn finalize_hex(self) -> String {
        hex_lower(&self.finalize())
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..(i + 1) * 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

#[allow(dead_code)]
pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

pub fn sha256_file(path: &Path) -> std::io::Result<(String, u64)> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 128 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hasher.finalize_hex(), total))
}

// ---------------------------------------------------------------------------
// Target directory resolution & writability checks.

const LOCK_WAITS_MS: [u64; 4] = [100, 250, 500, 1000];

fn is_file_lock(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33 | 1224))
}

fn retry_locked<T>(waits: &[u64], mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for ms in waits {
        match op() {
            Err(e) if is_file_lock(&e) => std::thread::sleep(Duration::from_millis(*ms)),
            done => return done,
        }
    }
    op()
}

fn unique_suffix(prefix: &str, suffix: &str) -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{prefix}-{}-{nanos}{suffix}", std::process::id())
}

/// `%LOCALAPPDATA%\ReVIve\sdk\<sub_dir>` fallback root for DLSS, XeSS, and FidelityFX.
pub fn fallback_sdk_dir(local_appdata: &Path, kind: SdkKind) -> Option<PathBuf> {
    kind.fallback_subdir()
        .map(|sub| local_appdata.join("ReVIve").join("sdk").join(sub))
}

/// Checks whether `dir` (or its nearest existing ancestor directory, without creating `dir` as a
/// side effect) accepts creating a file.
pub fn can_write_dir(dir: &Path) -> bool {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        if d.exists() {
            if !d.is_dir() {
                return false;
            }
            let probe = d.join(unique_suffix(".revive-sdk-probe", ".tmp"));
            return match std::fs::File::create_new(&probe) {
                Ok(file) => {
                    drop(file);
                    let _ = retry_locked(&LOCK_WAITS_MS, || std::fs::remove_file(&probe));
                    true
                }
                Err(_) => false,
            };
        }
        cur = d.parent();
    }
    false
}

/// Resolved destination folder for an SDK bundle installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetResolution {
    pub dir: PathBuf,
    pub used_fallback: bool,
}

/// Resolves the installation folder for `kind`:
/// - `Dlss` / `Xess` / `FidelityFx`: prefers `<runtime_dir>\<sub_dir>` when `runtime_dir` exists
///   and is writable (or an explicit custom override different from fallback when writable), else
///   falls back to `%LOCALAPPDATA%\ReVIve\sdk\<sub_dir>`.
/// - `Agility`: `<runtime_dir>\D3D12\` (requires writable `runtime_dir`).
/// - `Sdl3`: `<runtime_dir>\` (requires writable `runtime_dir`).
pub fn resolve_target_dir(
    kind: SdkKind,
    runtime_dir: Option<&Path>,
    local_appdata: &Path,
    configured_dir: Option<&Path>,
) -> Result<TargetResolution, String> {
    let valid_runtime = runtime_dir.filter(|d| d.is_dir());
    match kind {
        SdkKind::Dlss | SdkKind::Xess | SdkKind::FidelityFx => {
            let sub = kind.fallback_subdir().unwrap();
            let fallback = fallback_sdk_dir(local_appdata, kind).unwrap();
            if let Some(custom) = configured_dir.filter(|p| !p.as_os_str().is_empty())
                && custom != fallback.as_path()
                && can_write_dir(custom)
            {
                return Ok(TargetResolution {
                    dir: custom.to_path_buf(),
                    used_fallback: false,
                });
            }
            if let Some(rt) = valid_runtime {
                let primary = rt.join(sub);
                if can_write_dir(&primary) {
                    return Ok(TargetResolution {
                        dir: primary,
                        used_fallback: false,
                    });
                }
            }
            if can_write_dir(&fallback) {
                Ok(TargetResolution {
                    dir: fallback,
                    used_fallback: true,
                })
            } else {
                Err(format!(
                    "Cannot write to {} or fallback folder {}.",
                    valid_runtime
                        .map(|r| r.join(sub).display().to_string())
                        .unwrap_or_else(|| "the runtime folder".to_owned()),
                    fallback.display()
                ))
            }
        }
        SdkKind::Agility => {
            let rt = valid_runtime.ok_or_else(|| {
                "revive-runtime.exe folder was not found. Pick revive-runtime.exe in Tools > Advanced first.".to_owned()
            })?;
            let dir = rt.join("D3D12");
            if !can_write_dir(&dir) {
                return Err(format!(
                    "Windows does not allow writing to {}. Move ReVIve to a writable folder first.",
                    dir.display()
                ));
            }
            Ok(TargetResolution {
                dir,
                used_fallback: false,
            })
        }
        SdkKind::Sdl3 => {
            let rt = valid_runtime.ok_or_else(|| {
                "revive-runtime.exe folder was not found. Pick revive-runtime.exe in Tools > Advanced first.".to_owned()
            })?;
            if !can_write_dir(rt) {
                return Err(format!(
                    "Windows does not allow writing to {}. Move ReVIve to a writable folder first.",
                    rt.display()
                ));
            }
            Ok(TargetResolution {
                dir: rt.to_path_buf(),
                used_fallback: false,
            })
        }
    }
}

/// Inspects which required DLLs of `kind` are currently present in `active_dir`.
pub fn inspect_installed(kind: SdkKind, active_dir: Option<&Path>) -> (Vec<&'static str>, Vec<&'static str>) {
    inspect_dll_list(kind.required_dlls(), active_dir)
}

fn inspect_dll_list(
    required: &'static [&'static str],
    active_dir: Option<&Path>,
) -> (Vec<&'static str>, Vec<&'static str>) {
    let mut present = Vec::new();
    let mut missing = Vec::new();
    for &dll in required {
        if active_dir.is_some_and(|d| d.join(dll).is_file()) {
            present.push(dll);
        } else {
            missing.push(dll);
        }
    }
    (present, missing)
}

/// `%LOCALAPPDATA%\ReVIve\sdk\ags` fallback folder for AMD GPU Services (AGS 6.3.1).
pub fn fallback_ags_dir(local_appdata: &Path) -> PathBuf {
    local_appdata.join("ReVIve").join("sdk").join(AGS_SUBDIR)
}

/// Discovers the folder containing an installed `amd_ags_x64.dll` along the runtime's search order:
/// `configured_dir` -> `<runtime_dir>` -> `<runtime_dir>\ags` -> `<runtime_dir>\fidelityfx` ->
/// `%LOCALAPPDATA%\ReVIve\sdk\ags`.
pub fn discover_ags_dir(
    runtime_dir: Option<&Path>,
    local_appdata: &Path,
    configured_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(custom) = configured_dir.filter(|p| !p.as_os_str().is_empty()) {
        if custom.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")) && custom.is_file() {
            return custom.parent().map(Path::to_path_buf);
        }
        if custom.join("amd_ags_x64.dll").is_file() {
            return Some(custom.to_path_buf());
        }
    }
    if let Some(rt) = runtime_dir.filter(|d| d.is_dir()) {
        for candidate in [rt.to_path_buf(), rt.join(AGS_SUBDIR), rt.join("fidelityfx")] {
            if candidate.join("amd_ags_x64.dll").is_file() {
                return Some(candidate);
            }
        }
    }
    let fb = fallback_ags_dir(local_appdata);
    fb.join("amd_ags_x64.dll").is_file().then_some(fb)
}

/// Resolves the destination folder for AMD GPU Services (AGS 6.3.1):
/// prefers `<runtime_dir>\ags` when writable (or an explicit custom directory override),
/// falling back to `%LOCALAPPDATA%\ReVIve\sdk\ags`.
pub fn resolve_ags_target_dir(
    runtime_dir: Option<&Path>,
    local_appdata: &Path,
    configured_dir: Option<&Path>,
) -> Result<TargetResolution, String> {
    let valid_runtime = runtime_dir.filter(|d| d.is_dir());
    let fallback = fallback_ags_dir(local_appdata);
    if let Some(custom) = configured_dir.filter(|p| !p.as_os_str().is_empty()) {
        let dir = if custom.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")) {
            custom.parent().unwrap_or(custom)
        } else {
            custom
        };
        if dir != fallback.as_path() && can_write_dir(dir) {
            return Ok(TargetResolution {
                dir: dir.to_path_buf(),
                used_fallback: false,
            });
        }
    }
    if let Some(rt) = valid_runtime {
        let primary = rt.join(AGS_SUBDIR);
        if can_write_dir(&primary) {
            return Ok(TargetResolution {
                dir: primary,
                used_fallback: false,
            });
        }
    }
    if can_write_dir(&fallback) {
        Ok(TargetResolution {
            dir: fallback,
            used_fallback: true,
        })
    } else {
        Err(format!(
            "Cannot write to {} or fallback folder {}.",
            valid_runtime
                .map(|r| r.join(AGS_SUBDIR).display().to_string())
                .unwrap_or_else(|| "the runtime folder".to_owned()),
            fallback.display()
        ))
    }
}

pub fn inspect_ags_installed(active_dir: Option<&Path>) -> (Vec<&'static str>, Vec<&'static str>) {
    inspect_dll_list(AGS_REQUIRED_DLLS, active_dir)
}

pub fn ags_bundle_view(
    runtime_dir: Option<&Path>,
    local_appdata: &Path,
    configured_dir: Option<&Path>,
    vendor_id: u32,
    all_cards: bool,
    global_blocked: Option<&str>,
) -> Value {
    let active_dir = discover_ags_dir(runtime_dir, local_appdata, configured_dir);
    let (present, missing) = inspect_ags_installed(active_dir.as_deref());
    let installed = missing.is_empty();
    let partial = !installed && !present.is_empty();
    let target_res = resolve_ags_target_dir(runtime_dir, local_appdata, configured_dir);
    let (target_dir, uses_fallback, target_err) = match target_res {
        Ok(res) => (Some(res.dir.display().to_string()), res.used_fallback, None),
        Err(err) => (None, false, Some(err)),
    };
    let installed_in_fallback = active_dir
        .as_ref()
        .is_some_and(|d| *d == fallback_ags_dir(local_appdata));
    let relevant = vendor_id == 0x1002 || vendor_id == 0 || all_cards;
    let recommended = vendor_id == 0x1002;
    let blocked_reason = global_blocked.map(str::to_owned).or_else(|| target_err.clone());
    json!({
        "kind": AGS_ID,
        "name": AGS_NAME,
        "version": AGS_VERSION,
        "title": format!("{AGS_NAME} {AGS_VERSION}"),
        "features": AGS_FEATURES,
        "install_label": AGS_INSTALL_LABEL,
        "vendor": AGS_VENDOR,
        "source": AGS_SOURCE_LABEL,
        "source_url": AGS_SOURCE_URL,
        "upscaler": false,
        "relevant": relevant,
        "recommended": recommended,
        "installed": installed,
        "partial": partial,
        "can_install": blocked_reason.is_none(),
        "blocked_reason": blocked_reason,
        "active_dir": active_dir.as_ref().map(|p| p.display().to_string()),
        "target_dir": target_dir,
        "uses_fallback": if installed { installed_in_fallback } else { uses_fallback },
        "required_dlls": AGS_REQUIRED_DLLS,
        "present_dlls": present,
        "missing_dlls": missing,
    })
}

// ---------------------------------------------------------------------------
// Background downloader, archive extractor, and verifier.

#[derive(Clone, Debug)]
pub struct SdkJobSnapshot {
    pub active: bool,
    pub kind: Option<SdkKind>,
    pub kind_id: Option<&'static str>,
    pub phase: &'static str,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub pct: Option<f64>,
    pub files_done: usize,
    pub files_total: usize,
    pub step_label: String,
    pub error: Option<String>,
}

impl Default for SdkJobSnapshot {
    fn default() -> Self {
        Self {
            active: false,
            kind: None,
            kind_id: None,
            phase: "idle",
            bytes_done: 0,
            bytes_total: 0,
            pct: None,
            files_done: 0,
            files_total: 0,
            step_label: String::new(),
            error: None,
        }
    }
}

impl SdkJobSnapshot {
    pub fn to_json(&self) -> Value {
        json!({
            "active": self.active,
            "kind": self.kind_id.or_else(|| self.kind.map(SdkKind::id)),
            "phase": self.phase,
            "bytes_done": self.bytes_done,
            "bytes_total": self.bytes_total,
            "pct": self.pct,
            "files_done": self.files_done,
            "files_total": self.files_total,
            "step_label": self.step_label,
            "error": self.error,
        })
    }
}

#[derive(Clone, Debug)]
pub enum SdkOutcome {
    Installed {
        kind: SdkKind,
        target_dir: PathBuf,
        used_fallback: bool,
    },
    Cancelled {
        kind: SdkKind,
    },
    Failed {
        kind: SdkKind,
        error: String,
    },
}

#[derive(Clone, Debug)]
pub enum AgsOutcome {
    Installed { target_dir: PathBuf, used_fallback: bool },
    Cancelled,
    Failed { error: String },
}

/// How an installation of the frame generation unlock ended.
#[derive(Clone, Debug)]
pub enum FgOutcome {
    Installed,
    Cancelled,
    Failed { error: String },
}

#[derive(Default)]
struct SharedState {
    job: SdkJobSnapshot,
    completed: Option<SdkOutcome>,
    ags_completed: Option<AgsOutcome>,
    fg_completed: Option<FgOutcome>,
    active_cancel: Option<Arc<AtomicBool>>,
}

#[derive(Clone, Default)]
pub struct SdkInstaller {
    inner: Arc<Mutex<SharedState>>,
}

impl Drop for SdkInstaller {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl SdkInstaller {
    pub fn is_active(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).job.active
    }

    pub fn snapshot(&self) -> SdkJobSnapshot {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).job.clone()
    }

    pub fn poll_completed(&self) -> Option<SdkOutcome> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).completed.take()
    }

    pub fn poll_ags_completed(&self) -> Option<AgsOutcome> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ags_completed
            .take()
    }

    pub fn poll_fg_completed(&self) -> Option<FgOutcome> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fg_completed
            .take()
    }

    #[cfg(test)]
    pub(crate) fn inject_completed_for_test(&self, outcome: SdkOutcome) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).completed = Some(outcome);
    }

    pub fn cancel(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(flag) = &guard.active_cancel {
            flag.store(true, Ordering::Release);
        }
        if guard.job.active {
            guard.job.step_label = "Cancelling…".into();
        }
    }

    pub fn start(&self, kind: SdkKind, target: TargetResolution, wake: Wake) -> Result<(), String> {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.job.active {
                return Err("Another SDK download is already in progress.".into());
            }
            check_unlocked_dlls(&target.dir, kind.required_dlls())?;
            let files_total = match kind.bundle().source {
                BundleSource::DirectFiles(files) => files.len(),
                BundleSource::ZipArchive { files, .. } => files.len(),
            };
            let bytes_total = match kind.bundle().source {
                BundleSource::DirectFiles(files) if files.iter().all(|f| f.size.is_some()) => {
                    files.iter().filter_map(|f| f.size).sum()
                }
                _ => 0,
            };
            guard.completed = None;
            guard.active_cancel = Some(cancel.clone());
            guard.job = SdkJobSnapshot {
                active: true,
                kind: Some(kind),
                kind_id: Some(kind.id()),
                phase: "downloading",
                bytes_done: 0,
                bytes_total,
                pct: Some(0.0),
                files_done: 0,
                files_total,
                step_label: format!("Connecting to {}…", kind.source_label()),
                error: None,
            };
        }

        let inner = self.inner.clone();
        let thread_wake = wake.clone();
        std::thread::spawn(move || {
            let res = run_source_job(kind.id(), kind.bundle().source, &target, &inner, &cancel, &thread_wake);
            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.active_cancel = None;
            match res {
                Ok(()) => {
                    guard.job.active = false;
                    guard.job.phase = "done";
                    guard.job.pct = Some(100.0);
                    guard.job.step_label = format!("Installed {}", kind.toast_name());
                    guard.job.error = None;
                    guard.completed = Some(SdkOutcome::Installed {
                        kind,
                        target_dir: target.dir,
                        used_fallback: target.used_fallback,
                    });
                }
                Err(JobError::Cancelled) => {
                    guard.job.active = false;
                    guard.job.phase = "cancelled";
                    guard.job.pct = None;
                    guard.job.step_label = "Download cancelled.".into();
                    guard.job.error = None;
                    guard.completed = Some(SdkOutcome::Cancelled { kind });
                }
                Err(JobError::Failed(err)) => {
                    guard.job.active = false;
                    guard.job.phase = "failed";
                    guard.job.pct = None;
                    guard.job.step_label = "Installation failed.".into();
                    guard.job.error = Some(err.clone());
                    guard.completed = Some(SdkOutcome::Failed { kind, error: err });
                }
            }
            drop(guard);
            thread_wake();
        });

        wake();
        Ok(())
    }

    /// Starts a one-click SHA-256-verified installation of official AMD GPU Services (AGS 6.3.1).
    pub fn start_ags(&self, target: TargetResolution, wake: Wake) -> Result<(), String> {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.job.active {
                return Err("Another SDK download is already in progress.".into());
            }
            check_unlocked_dlls(&target.dir, AGS_REQUIRED_DLLS)?;
            let files_total = match AGS_BUNDLE_SOURCE {
                BundleSource::DirectFiles(files) => files.len(),
                BundleSource::ZipArchive { files, .. } => files.len(),
            };
            guard.ags_completed = None;
            guard.active_cancel = Some(cancel.clone());
            guard.job = SdkJobSnapshot {
                active: true,
                kind: None,
                kind_id: Some(AGS_ID),
                phase: "downloading",
                bytes_done: 0,
                bytes_total: 0,
                pct: Some(0.0),
                files_done: 0,
                files_total,
                step_label: format!("Connecting to {AGS_SOURCE_LABEL}…"),
                error: None,
            };
        }

        let inner = self.inner.clone();
        let thread_wake = wake.clone();
        std::thread::spawn(move || {
            let res = run_source_job(AGS_ID, AGS_BUNDLE_SOURCE, &target, &inner, &cancel, &thread_wake);
            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.active_cancel = None;
            match res {
                Ok(()) => {
                    guard.job.active = false;
                    guard.job.phase = "done";
                    guard.job.pct = Some(100.0);
                    guard.job.step_label = format!("Installed {AGS_TOAST_NAME}");
                    guard.job.error = None;
                    guard.ags_completed = Some(AgsOutcome::Installed {
                        target_dir: target.dir,
                        used_fallback: target.used_fallback,
                    });
                }
                Err(JobError::Cancelled) => {
                    guard.job.active = false;
                    guard.job.phase = "cancelled";
                    guard.job.pct = None;
                    guard.job.step_label = "Download cancelled.".into();
                    guard.job.error = None;
                    guard.ags_completed = Some(AgsOutcome::Cancelled);
                }
                Err(JobError::Failed(err)) => {
                    guard.job.active = false;
                    guard.job.phase = "failed";
                    guard.job.pct = None;
                    guard.job.step_label = "Installation failed.".into();
                    guard.job.error = Some(err.clone());
                    guard.ags_completed = Some(AgsOutcome::Failed { error: err });
                }
            }
            drop(guard);
            thread_wake();
        });

        wake();
        Ok(())
    }

    /// Starts the one-click SHA-256-verified installation of what DLSS frame generation needs on
    /// RTX 20 and RTX 30 cards: what of the two is missing, one after the other.
    pub fn start_fg_unlock(&self, runtime_dir: &Path, local_appdata: &Path, wake: Wake) -> Result<(), String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let steps;
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.job.active {
                return Err("Another SDK download is already in progress.".into());
            }
            steps = fg_steps(runtime_dir, local_appdata)?;
            if steps.is_empty() {
                return Err(format!("{FG_NAME} is already installed."));
            }
            check_unlocked_dlls(&runtime_dir.join(FG_UNLOCKER_SUBDIR), FG_UNLOCKER_NAMES)?;
            check_unlocked_dlls(&runtime_dir.join(FG_STREAMLINE_SUBDIR), FG_STREAMLINE_DLLS)?;
            guard.fg_completed = None;
            guard.active_cancel = Some(cancel.clone());
            guard.job = SdkJobSnapshot {
                active: true,
                kind_id: Some(FG_ID),
                phase: "downloading",
                pct: Some(0.0),
                step_label: "Connecting to GitHub…".into(),
                ..Default::default()
            };
        }

        let inner = self.inner.clone();
        let thread_wake = wake.clone();
        std::thread::spawn(move || {
            let res = steps
                .iter()
                .try_for_each(|(source, target)| run_source_job(FG_ID, *source, target, &inner, &cancel, &thread_wake));
            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.active_cancel = None;
            guard.job.active = false;
            let (phase, label, error, outcome) = match res {
                Ok(()) => ("done", format!("Installed {FG_NAME}"), None, FgOutcome::Installed),
                Err(JobError::Cancelled) => ("cancelled", "Download cancelled.".into(), None, FgOutcome::Cancelled),
                Err(JobError::Failed(error)) => (
                    "failed",
                    "Installation failed.".into(),
                    Some(error.clone()),
                    FgOutcome::Failed { error },
                ),
            };
            guard.job.phase = phase;
            guard.job.pct = (phase == "done").then_some(100.0);
            guard.job.step_label = label;
            guard.job.error = error;
            guard.fg_completed = Some(outcome);
            drop(guard);
            thread_wake();
        });

        wake();
        Ok(())
    }
}

enum JobError {
    Cancelled,
    Failed(String),
}

impl From<String> for JobError {
    fn from(s: String) -> Self {
        JobError::Failed(s)
    }
}

/// Automatically removes the temporary staging directory on completion, error, or cancellation.
struct StagingDir(PathBuf);

impl StagingDir {
    fn create(bundle_id: &str) -> Result<Self, JobError> {
        let dir = std::env::temp_dir().join(unique_suffix(&format!("ReVIve-sdk-{bundle_id}"), ""));
        std::fs::create_dir_all(&dir)
            .map_err(|e| JobError::Failed(format!("Could not create temp staging folder {}: {e}", dir.display())))?;
        Ok(Self(dir))
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Ensures no existing target DLL is locked open by another process before starting a download.
fn check_unlocked_dlls(target_dir: &Path, dlls: &[&str]) -> Result<(), String> {
    if !target_dir.is_dir() {
        return Ok(());
    }
    for &dll in dlls {
        let p = target_dir.join(dll);
        if !p.is_file() {
            continue;
        }
        if let Err(e) = retry_locked(&LOCK_WAITS_MS, || std::fs::OpenOptions::new().write(true).open(&p))
            && is_file_lock(&e)
        {
            return Err(format!(
                "{} is currently in use. Close the game and any program using it, then try again.",
                p.display()
            ));
        }
    }
    Ok(())
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), JobError> {
    if cancel.load(Ordering::Acquire) {
        Err(JobError::Cancelled)
    } else {
        Ok(())
    }
}

fn update_job(inner: &Arc<Mutex<SharedState>>, f: impl FnOnce(&mut SdkJobSnapshot)) {
    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard.job);
}

fn run_source_job(
    bundle_id: &str,
    source: BundleSource,
    target: &TargetResolution,
    inner: &Arc<Mutex<SharedState>>,
    cancel: &AtomicBool,
    wake: &Wake,
) -> Result<(), JobError> {
    check_cancel(cancel)?;
    let staging = StagingDir::create(bundle_id)?;
    let verified_dir = staging.0.join("verified");
    std::fs::create_dir_all(&verified_dir)
        .map_err(|e| JobError::Failed(format!("Could not create staging folder: {e}")))?;

    let mut staged_files: Vec<(&'static str, PathBuf)> = Vec::new();

    match source {
        BundleSource::DirectFiles(files) => {
            let total_files = files.len();
            let preknown_total: Option<u64> = files
                .iter()
                .all(|f| f.size.is_some())
                .then(|| files.iter().filter_map(|f| f.size).sum());
            let mut completed_bytes = 0u64;

            for (idx, spec) in files.iter().enumerate() {
                check_cancel(cancel)?;
                let dest = verified_dir.join(spec.target_name);
                let step = format!("Downloading {} ({}/{})…", spec.target_name, idx + 1, total_files);
                update_job(inner, |j| {
                    j.phase = "downloading";
                    j.files_done = idx;
                    j.step_label = step.clone();
                });
                wake();

                let mut last_wake = Instant::now();
                let downloaded_len = download_https_to_file(spec.url, &dest, cancel, |file_done, server_total| {
                    let done = completed_bytes + file_done;
                    let (bytes_total, pct) = if let Some(sum) = preknown_total {
                        let p = if sum > 0 {
                            (done as f64 / sum as f64 * 100.0).clamp(0.0, 100.0)
                        } else {
                            0.0
                        };
                        (sum, Some(p))
                    } else if let Some(ft) = server_total.filter(|&n| n > 0) {
                        let file_frac = (file_done as f64 / ft as f64).clamp(0.0, 1.0);
                        let overall = ((idx as f64 + file_frac) / total_files as f64 * 100.0).clamp(0.0, 100.0);
                        let total = if idx + 1 == total_files {
                            completed_bytes + ft
                        } else {
                            0
                        };
                        (total, Some(overall))
                    } else {
                        let overall = (idx as f64 / total_files as f64 * 100.0).clamp(0.0, 100.0);
                        (0, Some(overall))
                    };
                    update_job(inner, |j| {
                        j.bytes_done = done;
                        j.bytes_total = bytes_total;
                        j.pct = pct;
                    });
                    if last_wake.elapsed() >= Duration::from_millis(110) {
                        last_wake = Instant::now();
                        wake();
                    }
                })?;

                check_cancel(cancel)?;
                update_job(inner, |j| {
                    j.phase = "verifying";
                    j.step_label = format!("Verifying SHA-256 of {}…", spec.target_name);
                });
                wake();

                verify_staged_file(&dest, spec.target_name, spec.size, spec.sha256)?;
                completed_bytes += downloaded_len;
                update_job(inner, |j| {
                    j.files_done = idx + 1;
                    j.bytes_done = completed_bytes;
                });
                staged_files.push((spec.target_name, dest));
            }
        }
        BundleSource::ZipArchive { url, label, files } => {
            let download_dir = staging.0.join("download");
            let extract_dir = staging.0.join("extract");
            std::fs::create_dir_all(&download_dir)
                .and_then(|()| std::fs::create_dir_all(&extract_dir))
                .map_err(|e| JobError::Failed(format!("Could not prepare archive folders: {e}")))?;
            // Always use a `.zip` filename so both System32\tar.exe and Expand-Archive accept NuGet `.nupkg` archives.
            let archive_path = download_dir.join("bundle.zip");

            update_job(inner, |j| {
                j.phase = "downloading";
                j.step_label = format!("Downloading {label}…");
            });
            wake();

            let mut last_wake = Instant::now();
            download_https_to_file(url, &archive_path, cancel, |done, server_total| {
                let total = server_total.unwrap_or(0);
                let pct = (total > 0).then(|| (done as f64 / total as f64 * 100.0).clamp(0.0, 100.0));
                update_job(inner, |j| {
                    j.bytes_done = done;
                    j.bytes_total = total;
                    j.pct = pct;
                });
                if last_wake.elapsed() >= Duration::from_millis(110) {
                    last_wake = Instant::now();
                    wake();
                }
            })?;

            check_cancel(cancel)?;
            update_job(inner, |j| {
                j.phase = "extracting";
                j.pct = None;
                j.step_label = format!("Extracting {label}…");
            });
            wake();

            extract_zip_archive(&archive_path, &extract_dir, cancel)?;

            for (idx, spec) in files.iter().enumerate() {
                check_cancel(cancel)?;
                update_job(inner, |j| {
                    j.phase = "verifying";
                    j.files_done = idx;
                    j.pct = Some((idx as f64 / files.len() as f64 * 100.0).clamp(0.0, 100.0));
                    j.step_label = format!("Verifying SHA-256 of {}…", spec.target_name);
                });
                wake();

                let found = find_verified_in_tree(&extract_dir, spec.archive_name, spec.size, spec.sha256)?;
                let staged = verified_dir.join(spec.target_name);
                std::fs::copy(&found, &staged)
                    .map_err(|e| JobError::Failed(format!("Could not stage verified {}: {e}", spec.target_name)))?;
                verify_staged_file(&staged, spec.target_name, spec.size, spec.sha256)?;
                update_job(inner, |j| {
                    j.files_done = idx + 1;
                });
                staged_files.push((spec.target_name, staged));
            }
        }
    }

    check_cancel(cancel)?;
    update_job(inner, |j| {
        j.phase = "installing";
        j.pct = Some(100.0);
        j.step_label = format!("Installing into {}…", target.dir.display());
    });
    wake();

    commit_verified_files(&staged_files, &target.dir, cancel)?;
    Ok(())
}

/// Verifies a staged file on disk against its optional byte count and mandatory SHA-256 digest.
pub fn verify_staged_file(
    path: &Path,
    display_name: &str,
    expected_size: Option<u64>,
    expected_sha256: &str,
) -> Result<(), String> {
    let (actual_hash, actual_len) =
        sha256_file(path).map_err(|e| format!("Could not read {display_name} for verification: {e}"))?;
    if let Some(exp_len) = expected_size
        && actual_len != exp_len
    {
        return Err(format!(
            "Size mismatch for {display_name}: expected {exp_len} B, got {actual_len} B. Nothing was installed."
        ));
    }
    if !actual_hash.eq_ignore_ascii_case(expected_sha256) {
        return Err(format!(
            "SHA-256 mismatch for {display_name}: expected {expected_sha256}, got {actual_hash}. Nothing was installed."
        ));
    }
    Ok(())
}

/// Recursively searches `root` for a file named `source_name` (case-insensitive) whose byte size
/// (when pinned) and SHA-256 digest match `expected_sha256`. Handles multi-architecture NuGet and
/// SDK archives that carry several files with the same filename (`D3D12Core.dll`, `LICENSE.txt`).
pub fn find_verified_in_tree(
    root: &Path,
    source_name: &str,
    expected_size: Option<u64>,
    expected_sha256: &str,
) -> Result<PathBuf, String> {
    let mut stack = vec![root.to_path_buf()];
    let mut candidates = Vec::new();
    while let Some(dir) = stack.pop() {
        let rd =
            std::fs::read_dir(&dir).map_err(|e| format!("Could not read extracted folder {}: {e}", dir.display()))?;
        for entry in rd {
            let entry = entry.map_err(|e| format!("Could not inspect extracted entry: {e}"))?;
            let ft = entry
                .file_type()
                .map_err(|e| format!("Could not read entry type: {e}"))?;
            let path = entry.path();
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(source_name))
            {
                candidates.push(path);
            }
        }
    }
    // Sort deterministically so repeated runs inspect archive paths in stable order.
    candidates.sort();
    if candidates.is_empty() {
        return Err(format!(
            "{source_name} was not found in the downloaded vendor archive. Nothing was installed."
        ));
    }

    let mut last_mismatch = String::new();
    for candidate in candidates {
        let (hash, len) =
            sha256_file(&candidate).map_err(|e| format!("Could not hash extracted {}: {e}", candidate.display()))?;
        if let Some(exp_len) = expected_size
            && len != exp_len
        {
            last_mismatch = format!("size {len} B (expected {exp_len} B), sha256 {hash}");
            continue;
        }
        if hash.eq_ignore_ascii_case(expected_sha256) {
            return Ok(candidate);
        }
        last_mismatch = format!("sha256 {hash}");
    }
    Err(format!(
        "SHA-256 verification failed for {source_name} (expected {expected_sha256}, found {last_mismatch}). Nothing was installed."
    ))
}

/// Extracts `zip_path` into `dest_dir` via `C:\Windows\System32\tar.exe -xf <zip> -C <dest_dir>`
/// (`CREATE_NO_WINDOW`), with a PowerShell `Expand-Archive` fallback.
fn extract_zip_archive(zip_path: &Path, dest_dir: &Path, cancel: &AtomicBool) -> Result<(), JobError> {
    check_cancel(cancel)?;
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| JobError::Failed(format!("Could not create extraction folder: {e}")))?;

    let system_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let tar_exe = system_root.join("System32").join("tar.exe");
    let tar_bin = if tar_exe.is_file() {
        tar_exe
    } else {
        PathBuf::from(r"C:\Windows\System32\tar.exe")
    };

    if run_cancellable_command(
        {
            let mut cmd = Command::new(&tar_bin);
            cmd.arg("-xf").arg(zip_path).arg("-C").arg(dest_dir);
            configure_headless(&mut cmd);
            cmd
        },
        cancel,
    )?
    .is_ok()
    {
        return Ok(());
    }

    check_cancel(cancel)?;
    let _ = std::fs::remove_dir_all(dest_dir);
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| JobError::Failed(format!("Could not reset extraction folder: {e}")))?;

    let mut ps = Command::new("powershell.exe");
    ps.args([
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        "$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'; Expand-Archive -LiteralPath $env:REVIVE_SDK_ZIP -DestinationPath $env:REVIVE_SDK_OUT -Force",
    ])
    .env("REVIVE_SDK_ZIP", zip_path)
    .env("REVIVE_SDK_OUT", dest_dir);
    configure_headless(&mut ps);

    match run_cancellable_command(ps, cancel)? {
        Ok(()) => Ok(()),
        Err(why) => Err(JobError::Failed(format!("Could not extract vendor archive: {why}"))),
    }
}

fn configure_headless(cmd: &mut Command) {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Runs `cmd` while polling `cancel`; returns `Err(JobError::Cancelled)` immediately if cancelled,
/// or `Ok(Ok(()))` on exit code 0, or `Ok(Err(reason))` if the command failed to spawn or exited non-zero.
fn run_cancellable_command(mut cmd: Command, cancel: &AtomicBool) -> Result<Result<(), String>, JobError> {
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Ok(Err(e.to_string())),
    };
    loop {
        if cancel.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(JobError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(Ok(()))
                } else {
                    Ok(Err(format!("exit status {status}")))
                };
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(35)),
            Err(e) => return Ok(Err(e.to_string())),
        }
    }
}

/// Copies each verified staged file into `target_dir` under a temporary sibling name on the same
/// volume, flushes it, and atomically renames it over the final filename.
fn commit_verified_files(
    staged_files: &[(&'static str, PathBuf)],
    target_dir: &Path,
    cancel: &AtomicBool,
) -> Result<(), JobError> {
    std::fs::create_dir_all(target_dir).map_err(|e| {
        JobError::Failed(format!(
            "Could not create destination folder {}: {e}",
            target_dir.display()
        ))
    })?;

    for (target_name, src) in staged_files {
        check_cancel(cancel)?;
        let tmp_name = unique_suffix(&format!(".{target_name}.revive-tmp"), "");
        let tmp_dst = target_dir.join(tmp_name);
        let final_dst = target_dir.join(target_name);

        if let Err(e) = copy_and_sync(src, &tmp_dst) {
            let _ = std::fs::remove_file(&tmp_dst);
            return Err(JobError::Failed(format!(
                "Could not write {} into {}: {e}",
                target_name,
                target_dir.display()
            )));
        }

        if let Err(e) = retry_locked(&LOCK_WAITS_MS, || std::fs::rename(&tmp_dst, &final_dst)) {
            let _ = std::fs::remove_file(&tmp_dst);
            return Err(JobError::Failed(format!(
                "Could not install {} into {} ({e}). Close the game if it is running, then try again.",
                target_name,
                target_dir.display()
            )));
        }
    }
    Ok(())
}

fn copy_and_sync(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut reader = std::fs::File::open(src)?;
    let out = std::fs::File::create_new(dst)?;
    let mut writer = BufWriter::new(out);
    std::io::copy(&mut reader, &mut writer)?;
    writer.flush()?;
    let file = writer.into_inner().map_err(|e| e.into_error())?;
    file.sync_data()
}

fn download_https_to_file(
    url: &str,
    dest: &Path,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<u64, JobError> {
    let file = std::fs::File::create(dest)
        .map_err(|e| JobError::Failed(format!("Could not create download file {}: {e}", dest.display())))?;
    let mut writer = BufWriter::new(file);
    let mut done = 0u64;
    let mut write_err: Option<std::io::Error> = None;

    let res = http::get_https(url, cancel, |chunk, total| {
        if let Err(e) = writer.write_all(chunk) {
            write_err = Some(e);
            return false;
        }
        done += chunk.len() as u64;
        on_progress(done, total);
        true
    });

    match res {
        Err(http::HttpError::Cancelled) => {
            drop(writer);
            let _ = std::fs::remove_file(dest);
            return Err(JobError::Cancelled);
        }
        Err(http::HttpError::Failed(msg)) => {
            drop(writer);
            let _ = std::fs::remove_file(dest);
            return Err(JobError::Failed(msg));
        }
        Ok(()) => {}
    }

    if let Some(e) = write_err {
        drop(writer);
        let _ = std::fs::remove_file(dest);
        return Err(JobError::Failed(format!("Failed writing {}: {e}", dest.display())));
    }
    writer
        .flush()
        .map_err(|e| JobError::Failed(format!("Failed flushing {}: {e}", dest.display())))?;
    Ok(done)
}

#[cfg(windows)]
mod http {
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
        WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle,
        WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetTimeouts,
    };
    use windows::core::PCWSTR;

    pub enum HttpError {
        Cancelled,
        Failed(String),
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    struct Handle(*mut core::ffi::c_void);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: valid WinHTTP handle owned uniquely by `Handle`.
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    /// Streams an `https://` URL over WinHTTP, honoring system proxy configuration, following
    /// HTTPS redirects, and checking `cancel` before and after every network chunk.
    pub fn get_https(
        url: &str,
        cancel: &AtomicBool,
        mut sink: impl FnMut(&[u8], Option<u64>) -> bool,
    ) -> Result<(), HttpError> {
        if cancel.load(Ordering::Acquire) {
            return Err(HttpError::Cancelled);
        }
        let Some(rest) = url.strip_prefix("https://") else {
            return Err(HttpError::Failed(format!("Refusing non-HTTPS URL: {url}")));
        };
        let (host_port, path) = rest
            .split_once('/')
            .map_or((rest, "/".to_owned()), |(h, p)| (h, format!("/{p}")));
        let (host, port) = match host_port.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
                let parsed = p
                    .parse::<u16>()
                    .map_err(|_| HttpError::Failed(format!("Invalid HTTPS port in {url}")))?;
                (h, parsed)
            }
            _ => (host_port, 443),
        };
        if host.is_empty() {
            return Err(HttpError::Failed(format!("Missing host in URL: {url}")));
        }

        let agent = wide("ReVIve-Launcher");
        let host_w = wide(host);
        let path_w = wide(&path);
        let method = wide("GET");

        // SAFETY: NUL-terminated UTF-16 buffers outlive each WinHTTP call; RAII `Handle` closes handles.
        unsafe {
            let session = Handle(WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ));
            if session.0.is_null() {
                return Err(HttpError::Failed(format!(
                    "WinHTTP did not start: {}",
                    std::io::Error::last_os_error()
                )));
            }
            let _ = WinHttpSetTimeouts(session.0, 15_000, 20_000, 30_000, 120_000);

            let connect = Handle(WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0));
            if connect.0.is_null() {
                return Err(HttpError::Failed(format!(
                    "Could not connect to {host}: {}",
                    std::io::Error::last_os_error()
                )));
            }

            let request = Handle(WinHttpOpenRequest(
                connect.0,
                PCWSTR(method.as_ptr()),
                PCWSTR(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_OPEN_REQUEST_FLAGS(WINHTTP_FLAG_SECURE.0),
            ));
            if request.0.is_null() {
                return Err(HttpError::Failed(format!(
                    "Could not open HTTPS request to {host}: {}",
                    std::io::Error::last_os_error()
                )));
            }

            if cancel.load(Ordering::Acquire) {
                return Err(HttpError::Cancelled);
            }

            let headers: Vec<u16> = "Accept: application/octet-stream, */*\r\n".encode_utf16().collect();
            WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0)
                .map_err(|e| HttpError::Failed(format!("{host} did not answer: {e}")))?;
            if cancel.load(Ordering::Acquire) {
                return Err(HttpError::Cancelled);
            }
            WinHttpReceiveResponse(request.0, std::ptr::null_mut())
                .map_err(|e| HttpError::Failed(format!("{host} did not respond: {e}")))?;

            let mut status = 0u32;
            let mut status_len = 4u32;
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&mut status as *mut u32).cast()),
                &mut status_len,
                std::ptr::null_mut(),
            )
            .map_err(|e| HttpError::Failed(format!("Could not read HTTP status from {host}: {e}")))?;

            if status != 200 {
                return Err(HttpError::Failed(format!("{host} returned HTTP {status} for {path}")));
            }

            let total = query_content_length_u64(request.0);
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(HttpError::Cancelled);
                }
                let mut read = 0u32;
                WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)
                    .map_err(|e| HttpError::Failed(format!("Download from {host} interrupted: {e}")))?;
                if cancel.load(Ordering::Acquire) {
                    return Err(HttpError::Cancelled);
                }
                if read == 0 {
                    return Ok(());
                }
                if !sink(&buf[..read as usize], total) {
                    return if cancel.load(Ordering::Acquire) {
                        Err(HttpError::Cancelled)
                    } else {
                        Ok(())
                    };
                }
            }
        }
    }

    unsafe fn query_content_length_u64(request: *mut core::ffi::c_void) -> Option<u64> {
        let mut wide_buf = [0u16; 32];
        let mut byte_len = (wide_buf.len() * 2) as u32;
        // SAFETY: `wide_buf` is valid writable memory of `byte_len` bytes.
        if unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_CONTENT_LENGTH,
                PCWSTR::null(),
                Some(wide_buf.as_mut_ptr().cast()),
                &mut byte_len,
                std::ptr::null_mut(),
            )
        }
        .is_ok()
        {
            let units = (byte_len as usize / 2).min(wide_buf.len());
            let s = String::from_utf16_lossy(&wide_buf[..units]);
            if let Ok(n) = s.trim_matches('\0').trim().parse::<u64>() {
                return Some(n);
            }
        }
        None
    }
}

#[cfg(not(windows))]
mod http {
    use std::sync::atomic::AtomicBool;

    pub enum HttpError {
        Cancelled,
        Failed(String),
    }

    pub fn get_https(
        _url: &str,
        _cancel: &AtomicBool,
        _sink: impl FnMut(&[u8], Option<u64>) -> bool,
    ) -> Result<(), HttpError> {
        Err(HttpError::Failed(
            "Vendor SDK downloads are supported on Windows only.".into(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Unit tests.

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let p = std::env::temp_dir().join(unique_suffix(&format!("revive-sdk-test-{label}"), ""));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn fips_180_4_sha256_vectors_and_streaming_boundaries() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_bytes(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        // 1,000,000 'a' bytes fed in irregular chunk sizes across 64-byte block boundaries.
        let mut streaming = Sha256::new();
        let mut remaining = 1_000_000usize;
        let mut step = 1usize;
        let chunk = [b'a'; 257];
        while remaining > 0 {
            let take = remaining.min((step % 257).max(1));
            streaming.update(&chunk[..take]);
            remaining -= take;
            step = step.wrapping_mul(31).wrapping_add(7);
        }
        assert_eq!(
            streaming.finalize_hex(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );

        let dir = TempDir::new("sha-file");
        let file = dir.0.join("sample.bin");
        std::fs::write(&file, b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq").unwrap();
        verify_staged_file(
            &file,
            "sample.bin",
            Some(56),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        )
        .unwrap();
        assert!(
            verify_staged_file(
                &file,
                "sample.bin",
                Some(57),
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            )
            .unwrap_err()
            .contains("Size mismatch")
        );
        assert!(
            verify_staged_file(
                &file,
                "sample.bin",
                Some(56),
                "0000000000000000000000000000000000000000000000000000000000000000",
            )
            .unwrap_err()
            .contains("SHA-256 mismatch")
        );
    }

    #[test]
    fn sdk_kind_parse_and_round_trip() {
        for kind in SdkKind::ALL {
            assert_eq!(SdkKind::parse(kind.id()), Some(kind));
            assert_eq!(SdkKind::parse(&kind.id().to_ascii_uppercase()), Some(kind));
            assert_eq!(SdkKind::parse(&format!("  {}  ", kind.id())), Some(kind));
        }
        assert_eq!(SdkKind::parse("fsr"), Some(SdkKind::FidelityFx));
        assert_eq!(SdkKind::parse("dlss4"), Some(SdkKind::Dlss));
        assert_eq!(SdkKind::parse("xess3"), Some(SdkKind::Xess));
        assert_eq!(SdkKind::parse("d3d12"), Some(SdkKind::Agility));
        assert_eq!(SdkKind::parse("sdl"), Some(SdkKind::Sdl3));
        assert_eq!(SdkKind::parse(""), None);
        assert_eq!(SdkKind::parse("unknown"), None);
        assert!(is_ags_id("ags") && is_ags_id("AMD-AGS") && is_ags_id(" amd_ags "));
        assert!(!is_ags_id("fidelityfx") && !is_ags_id(""));
    }

    #[test]
    fn ags_bundle_manifest_and_target_resolution_are_verified() {
        assert!(AGS_SOURCE_URL.starts_with("https://github.com/GPUOpen-LibrariesAndSDKs/AGS_SDK/"));
        let BundleSource::ZipArchive { url, label, files } = AGS_BUNDLE_SOURCE else {
            panic!("expected ZipArchive for AGS 6.3.1");
        };
        assert_eq!(
            url,
            "https://github.com/GPUOpen-LibrariesAndSDKs/AGS_SDK/archive/refs/tags/v6.3.1.zip"
        );
        assert_eq!(label, "AGS_SDK-6.3.1.zip");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].target_name, "amd_ags_x64.dll");
        assert_eq!(files[0].size, Some(179_472));
        assert_eq!(
            files[0].sha256,
            "482b241ea855fdd59aaa7687c385ce4165b5340857e6a0e6d15ba27ecb65ee70"
        );
        assert_eq!(files[1].target_name, "LICENSE-AMD-AGS.txt");
        assert_eq!(files[1].size, Some(1_094));
        assert_eq!(
            files[1].sha256,
            "23a6e8fc35de67d8c703134a6539736317438a5d9f90ab9ca9d04236ebf6ac81"
        );

        let root = TempDir::new("ags-resolve");
        let rt = root.0.join("runtime-pkg");
        let appdata = root.0.join("LocalAppData");
        std::fs::create_dir_all(&rt).unwrap();
        std::fs::create_dir_all(&appdata).unwrap();

        let primary = resolve_ags_target_dir(Some(&rt), &appdata, None).unwrap();
        assert_eq!(
            primary,
            TargetResolution {
                dir: rt.join("ags"),
                used_fallback: false
            }
        );
        let fb = resolve_ags_target_dir(None, &appdata, None).unwrap();
        assert_eq!(
            fb,
            TargetResolution {
                dir: appdata.join("ReVIve").join("sdk").join("ags"),
                used_fallback: true
            }
        );

        let view_uninstalled = ags_bundle_view(Some(&rt), &appdata, None, 0x1002, false, None);
        assert_eq!(view_uninstalled["kind"], "ags");
        assert_eq!(view_uninstalled["vendor"], "amd");
        assert_eq!(view_uninstalled["installed"], false);
        assert_eq!(view_uninstalled["recommended"], true);
        assert_eq!(view_uninstalled["can_install"], true);

        std::fs::create_dir_all(rt.join("ags")).unwrap();
        std::fs::write(rt.join("ags").join("amd_ags_x64.dll"), b"dll").unwrap();
        let view_installed = ags_bundle_view(Some(&rt), &appdata, None, 0x1002, false, None);
        assert_eq!(view_installed["installed"], true);
        assert_eq!(view_installed["uses_fallback"], false);
    }

    #[test]
    fn frame_generation_unlock_is_for_rtx_20_and_30_only() {
        let needs = |vendor_id: u32, name: &str| {
            needs_fg_unlock(Some(&crate::hw::GpuInfo {
                vendor_id,
                family: crate::hw::gpu_family(vendor_id, 0, name),
                name: name.into(),
                ..Default::default()
            }))
        };
        assert!(needs(0x10DE, "NVIDIA GeForce RTX 3080 Ti"));
        assert!(needs(0x10DE, "NVIDIA GeForce RTX 2070 SUPER"));
        assert!(!needs(0x10DE, "NVIDIA GeForce GTX 1660 Ti"));
        assert!(!needs(0x10DE, "NVIDIA GeForce RTX 4070"));
        assert!(!needs(0x10DE, "NVIDIA GeForce RTX 5070 Ti"));
        assert!(!needs(0x1002, "AMD Radeon RX 9070 XT"));
        assert!(!needs(0x8086, "Intel(R) Arc(TM) B580 Graphics"));
        assert!(!needs_fg_unlock(None));
    }

    #[test]
    fn frame_generation_unlock_downloads_only_what_is_missing_from_its_own_pages() {
        let root = TempDir::new("fg-unlock");
        let (rt, appdata) = (root.0.join("runtime-pkg"), root.0.join("LocalAppData"));
        std::fs::create_dir_all(&rt).unwrap();
        std::fs::create_dir_all(&appdata).unwrap();
        assert_eq!(fg_unlock_present(&rt, &appdata), (false, false));

        let steps = fg_steps(&rt, &appdata).unwrap();
        assert_eq!(steps.len(), 3);
        let hex = |h: &str| h.len() == 64 && h.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'));
        let mut streamline = Vec::new();
        for (source, target) in &steps {
            let unlocker = target.dir == rt.join("mfg");
            assert!(unlocker || target.dir == rt.join("streamline"));
            let urls: Vec<&str> = match source {
                BundleSource::DirectFiles(files) => {
                    assert!(files.iter().all(|f| hex(f.sha256) && f.size.is_some()));
                    files.iter().map(|f| f.url).collect()
                }
                BundleSource::ZipArchive { url, files, .. } => {
                    assert!(files.iter().all(|f| hex(f.sha256) && f.size.is_some()));
                    if !unlocker {
                        streamline.extend(files.iter().map(|f| f.target_name));
                    }
                    vec![*url]
                }
            };
            for url in urls {
                let from: &[&str] = if unlocker {
                    &[
                        "https://github.com/dashdogy/MFG-Unlocker/releases/download/v1.8.2/",
                        "https://raw.githubusercontent.com/dashdogy/MFG-Unlocker/v1.8.2/",
                    ]
                } else {
                    &["https://github.com/NVIDIA-RTX/Streamline/releases/download/v2.14.16/"]
                };
                assert!(from.iter().any(|f| url.starts_with(f)), "{url}");
            }
        }
        assert!(FG_STREAMLINE_DLLS.iter().all(|dll| streamline.contains(dll)));

        std::fs::create_dir_all(rt.join("mfg")).unwrap();
        std::fs::write(rt.join("mfg").join("winmm.dll"), b"dll").unwrap();
        assert_eq!(fg_unlock_present(&rt, &appdata), (true, false));
        assert_eq!(fg_steps(&rt, &appdata).unwrap().len(), 1);

        std::fs::create_dir_all(rt.join("streamline")).unwrap();
        for dll in FG_STREAMLINE_DLLS {
            assert_eq!(fg_unlock_present(&rt, &appdata), (true, false), "before {dll}");
            std::fs::write(rt.join("streamline").join(dll), b"dll").unwrap();
        }
        assert_eq!(fg_unlock_present(&rt, &appdata), (true, true));
        assert!(fg_steps(&rt, &appdata).unwrap().is_empty());

        let view = fg_bundle_view(Some(&rt), &appdata, None);
        assert_eq!((&view["installed"], &view["can_install"]), (&true.into(), &true.into()));
        assert!(view["confirm"]["text"].as_str().unwrap().contains("unofficial mod"));
        let view = fg_bundle_view(Some(&rt), &appdata, Some("the game runs"));
        assert_eq!((&view["can_install"], &view["blocked_reason"]), (&false.into(), &"the game runs".into()));
    }

    /// Downloads both for real (about 283 MB): run it by hand when a version changes.
    #[test]
    #[ignore = "downloads 283 MB"]
    fn frame_generation_unlock_installs_from_the_real_pages() {
        let root = TempDir::new("fg-unlock-real");
        let (rt, appdata) = (root.0.join("runtime-pkg"), root.0.join("LocalAppData"));
        std::fs::create_dir_all(&rt).unwrap();
        let installer = SdkInstaller::default();
        installer.start_fg_unlock(&rt, &appdata, Arc::new(|| {})).unwrap();
        while installer.is_active() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let outcome = installer.poll_fg_completed();
        assert!(matches!(outcome, Some(FgOutcome::Installed)), "{outcome:?}");
        assert_eq!(fg_unlock_present(&rt, &appdata), (true, true));
        assert!(rt.join("mfg").join("LICENSE-MFG-Unlocker.txt").is_file());
        assert!(rt.join("streamline").join("LICENSE-NVIDIA-Streamline.txt").is_file());
    }

    #[test]
    fn bundle_manifests_have_64_lowercase_hex_hashes_and_first_party_https_urls() {
        let valid_sha256 = |h: &str| h.len() == 64 && h.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'));
        let valid_target_name =
            |name: &str| !name.is_empty() && !name.contains('/') && !name.contains('\\') && !name.contains("..");

        for kind in SdkKind::ALL {
            let bundle = kind.bundle();
            assert_eq!(bundle.kind, kind);
            assert!(kind.source_url().starts_with("https://"), "{kind:?}");
            let mut targets = std::collections::BTreeSet::new();

            match bundle.source {
                BundleSource::DirectFiles(files) => {
                    assert!(!files.is_empty(), "{kind:?}");
                    for f in files {
                        assert!(f.url.starts_with("https://"), "{} url {}", kind.id(), f.url);
                        assert!(valid_sha256(f.sha256), "{} hash {}", kind.id(), f.sha256);
                        assert!(valid_target_name(f.target_name), "{}", f.target_name);
                        assert!(targets.insert(f.target_name), "duplicate target {}", f.target_name);
                        if let Some(sz) = f.size {
                            assert!(sz > 0, "{} zero size", f.target_name);
                        }
                    }
                }
                BundleSource::ZipArchive { url, label, files } => {
                    assert!(url.starts_with("https://"), "{} url {url}", kind.id());
                    assert!(!label.is_empty());
                    assert!(!files.is_empty(), "{kind:?}");
                    for f in files {
                        assert!(!f.archive_name.is_empty());
                        assert!(valid_sha256(f.sha256), "{} hash {}", kind.id(), f.sha256);
                        assert!(valid_target_name(f.target_name), "{}", f.target_name);
                        assert!(targets.insert(f.target_name), "duplicate target {}", f.target_name);
                        if let Some(sz) = f.size {
                            assert!(sz > 0, "{} zero size", f.target_name);
                        }
                    }
                }
            }

            // Every required runtime DLL for `installed` detection must be produced by the bundle.
            for &dll in kind.required_dlls() {
                assert!(
                    targets.contains(dll),
                    "{} required dll {dll} missing from bundle targets",
                    kind.id()
                );
            }
        }
    }

    #[test]
    fn target_directory_resolution_uses_runtime_dir_or_appdata_fallback() {
        let root = TempDir::new("resolve");
        let rt = root.0.join("runtime-pkg");
        let appdata = root.0.join("LocalAppData");
        std::fs::create_dir_all(&rt).unwrap();
        std::fs::create_dir_all(&appdata).unwrap();

        // Writable runtime_dir: all 5 resolve inside runtime_dir without creating subfolders prematurely.
        let dlss = resolve_target_dir(SdkKind::Dlss, Some(&rt), &appdata, None).unwrap();
        assert_eq!(
            dlss,
            TargetResolution {
                dir: rt.join("dlss"),
                used_fallback: false
            }
        );
        assert!(!rt.join("dlss").exists(), "probing must not create empty dlss folder");

        let xess = resolve_target_dir(SdkKind::Xess, Some(&rt), &appdata, None).unwrap();
        assert_eq!(
            xess,
            TargetResolution {
                dir: rt.join("xess"),
                used_fallback: false
            }
        );

        let ffx = resolve_target_dir(SdkKind::FidelityFx, Some(&rt), &appdata, None).unwrap();
        assert_eq!(
            ffx,
            TargetResolution {
                dir: rt.join("fidelityfx"),
                used_fallback: false
            }
        );

        let agility = resolve_target_dir(SdkKind::Agility, Some(&rt), &appdata, None).unwrap();
        assert_eq!(
            agility,
            TargetResolution {
                dir: rt.join("D3D12"),
                used_fallback: false
            }
        );

        let sdl = resolve_target_dir(SdkKind::Sdl3, Some(&rt), &appdata, None).unwrap();
        assert_eq!(
            sdl,
            TargetResolution {
                dir: rt.clone(),
                used_fallback: false
            }
        );

        // Missing runtime_dir: upscaler SDKs fall back to %LOCALAPPDATA%\ReVIve\sdk\<sub_dir>;
        // Agility and SDL3 require runtime_dir.
        for (kind, sub) in [
            (SdkKind::Dlss, "dlss"),
            (SdkKind::Xess, "xess"),
            (SdkKind::FidelityFx, "fidelityfx"),
        ] {
            let res = resolve_target_dir(kind, None, &appdata, None).unwrap();
            assert!(res.used_fallback);
            assert_eq!(res.dir, appdata.join("ReVIve").join("sdk").join(sub));
        }
        assert!(resolve_target_dir(SdkKind::Agility, None, &appdata, None).is_err());
        assert!(resolve_target_dir(SdkKind::Sdl3, None, &appdata, None).is_err());

        // Read-only / write-denied runtime_dir on Windows: upscaler SDKs fall back to AppData;
        // Agility and SDL3 refuse cleanly.
        #[cfg(windows)]
        {
            let ro = root.0.join("readonly-pkg");
            std::fs::create_dir_all(&ro).unwrap();
            let icacls = |args: &[&str]| {
                let out = Command::new("icacls").arg(&ro).args(args).output().unwrap();
                assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
            };
            icacls(&["/deny", "*S-1-1-0:(WD)"]);
            let res_dlss = resolve_target_dir(SdkKind::Dlss, Some(&ro), &appdata, None);
            let res_agility = resolve_target_dir(SdkKind::Agility, Some(&ro), &appdata, None);
            let res_sdl = resolve_target_dir(SdkKind::Sdl3, Some(&ro), &appdata, None);
            icacls(&["/remove:d", "*S-1-1-0"]);

            let res_dlss = res_dlss.unwrap();
            assert!(res_dlss.used_fallback);
            assert_eq!(res_dlss.dir, appdata.join("ReVIve").join("sdk").join("dlss"));
            assert!(res_agility.is_err());
            assert!(res_sdl.is_err());
        }
    }

    #[test]
    fn archive_extraction_and_tree_verification_selects_matching_digest() {
        // Build a valid stored .zip containing two files named `D3D12Core.dll` (arm64 vs x64)
        // and verify `extract_zip_archive` + `find_verified_in_tree` picks only the matching SHA-256.
        let root = TempDir::new("zip");
        let arm64_bytes = b"arm64-binary-payload";
        let x64_bytes = b"x64-verified-binary-payload";
        let x64_sha = sha256_bytes(x64_bytes);

        let zip_bytes = build_stored_zip(&[
            ("build/native/bin/arm64/D3D12Core.dll", arm64_bytes),
            ("build/native/bin/x64/D3D12Core.dll", x64_bytes),
        ]);
        let zip_path = root.0.join("pkg.zip");
        std::fs::write(&zip_path, zip_bytes).unwrap();

        let extract_dir = root.0.join("extracted");
        let cancel = AtomicBool::new(false);
        extract_zip_archive(&zip_path, &extract_dir, &cancel).ok().unwrap();

        let matched =
            find_verified_in_tree(&extract_dir, "D3D12Core.dll", Some(x64_bytes.len() as u64), &x64_sha).unwrap();
        assert_eq!(std::fs::read(&matched).unwrap(), x64_bytes);

        // Wrong expected hash is rejected even when filename exists.
        assert!(
            find_verified_in_tree(
                &extract_dir,
                "D3D12Core.dll",
                None,
                "1111111111111111111111111111111111111111111111111111111111111111",
            )
            .is_err()
        );
    }

    fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name, data) in entries {
            let crc = crate::shot::crc32(data);
            let offset = out.len() as u32;
            let nb = name.as_bytes();
            let write_hdr = |sig: u32, is_central: bool| {
                let mut h = Vec::new();
                h.extend_from_slice(&sig.to_le_bytes());
                if is_central {
                    h.extend_from_slice(&20u16.to_le_bytes());
                }
                h.extend_from_slice(&20u16.to_le_bytes());
                h.extend_from_slice(&0x0800u16.to_le_bytes());
                h.extend_from_slice(&0u16.to_le_bytes());
                h.extend_from_slice(&0u16.to_le_bytes());
                h.extend_from_slice(&0x21u16.to_le_bytes());
                h.extend_from_slice(&crc.to_le_bytes());
                h.extend_from_slice(&(data.len() as u32).to_le_bytes());
                h.extend_from_slice(&(data.len() as u32).to_le_bytes());
                h.extend_from_slice(&(nb.len() as u16).to_le_bytes());
                h.extend_from_slice(&0u16.to_le_bytes());
                if is_central {
                    h.extend_from_slice(&0u16.to_le_bytes());
                    h.extend_from_slice(&0u16.to_le_bytes());
                    h.extend_from_slice(&0u16.to_le_bytes());
                    h.extend_from_slice(&0u32.to_le_bytes());
                    h.extend_from_slice(&offset.to_le_bytes());
                }
                h.extend_from_slice(nb);
                h
            };
            out.extend(write_hdr(0x0403_4b50, false));
            out.extend_from_slice(data);
            central.extend(write_hdr(0x0201_4b50, true));
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }
}
