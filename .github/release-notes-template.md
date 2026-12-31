<div align="center">

# R E V I V E

### {{TITLE}}

![Build](https://img.shields.io/badge/Build-{{BADGE_VERSION}}-FF1A27?style=for-the-badge)
![Channel](https://img.shields.io/badge/Channel-{{BADGE_CHANNEL}}-{{CHANNEL_COLOUR}}?style=for-the-badge)
![Platform](https://img.shields.io/badge/Platform-Windows%20x64-FF1A27?style=for-the-badge)

</div>

{{CHANNEL_NOTE}}

## Build revision

| | |
| :--- | :--- |
| Version | `{{VERSION}}` |
| Commit | [`{{COMMIT_SHORT}}`]({{COMMIT_URL}}) |
| Built by | [workflow run {{RUN_ID}}]({{RUN_URL}}) |
| Compiler | {{COMPILER}} |

## Changes

{{CHANGES}}

## Known issues

{{KNOWN_ISSUES}}

## Supported hardware

| Component | Requirement |
| :--- | :--- |
| OS | Windows 10 (1909 or later, updated) or Windows 11, x64 |
| CPU | x86-64 with AVX2 |
| GPU | Direct3D 12 with Shader Model 6.6 and mesh shaders |
| RAM | 32 GB (64 GB is more comfortable) |

🟢 Validated: AMD RDNA 4 on the reference system. 🟡 Expected to work, wider validation needed: other AMD and NVIDIA GPUs. ⚪ Not validated: Intel GPUs.

## Hardware validation

{{HARDWARE_VALIDATION}}

## Packages

| File | Contents |
| :--- | :--- |
| `ReVIve-AMD-{{STEM}}.msi` | Windows Installer package (recommended; per-user install with shortcuts, Apps integration, and launcher self-updates) |
| `ReVIve-AMD-{{STEM}}.zip` | Release build (portable archive) |
| `ReVIve-AMD-diagnostic-{{STEM}}.zip` | Diagnostics build (more logging and debugging switches; slower) |

Coming from an earlier VictoryX install: the `.msi` installs over it and replaces it, shortcuts included (the launcher is `revive.exe`, the runtime `revive-runtime.exe`). User data, logs, backups, mods, and the shader/pipeline cache now live in isolated `%LOCALAPPDATA%\ReVIve\{data,cache,logs,backups,mods,sdk}` folders; on first launch ReVIve safely migrates earlier saves and any ReVIve-only `revive-cache` from `%LOCALAPPDATA%\VictoryX` without touching shared files used by other forks.

{{THIRD_PARTY}}

### SHA-256 checksums

```
{{CHECKSUMS}}
```

Verify on Windows: `Get-FileHash <file> -Algorithm SHA256`.

No game files, console firmware or keys are included or ever distributed. Project ReVIve is licensed under the GNU General Public License v3.0 or later; each package carries the licence, the notices and the exact source of the build.
