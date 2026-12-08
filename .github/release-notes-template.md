<div align="center">

# V I C T O R Y X

### {{TITLE}}

![Build](https://img.shields.io/badge/Build-{{BADGE_VERSION}}-E21224?style=for-the-badge)
![Channel](https://img.shields.io/badge/Channel-{{BADGE_CHANNEL}}-{{CHANNEL_COLOUR}}?style=for-the-badge)
![Platform](https://img.shields.io/badge/Platform-Windows%20x64-E21224?style=for-the-badge)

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
| `VictoryX-AMD-{{STEM}}.msi` | Windows Installer package (recommended; per-user install with shortcuts, Apps integration, and launcher self-updates) |
| `VictoryX-AMD-{{STEM}}.zip` | Release build (portable archive) |
| `VictoryX-AMD-diagnostic-{{STEM}}.zip` | Diagnostics build (more logging and debugging switches; slower) |

{{THIRD_PARTY}}

### SHA-256 checksums

```
{{CHECKSUMS}}
```

Verify on Windows: `Get-FileHash <file> -Algorithm SHA256`.

No game files, console firmware or keys are included or ever distributed. VictoryX is licensed under the GNU General Public License v3.0 or later; each package carries the licence, the notices and the exact source of the build.
