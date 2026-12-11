<div align="center">

# R E V I V E

### Fluxer Community Server Blueprint & Operations

![Fluxer](https://img.shields.io/badge/Platform-Fluxer%20(fluxer.app)-FF1A27?style=for-the-badge)
![Policy](https://img.shields.io/badge/Policy-Zero%20Piracy%20%2F%20Clean%20Room-22A06B?style=for-the-badge)

</div>

This guide documents the architecture, automated provisioning, GitHub Actions release webhook integration, and moderation bot for Project ReVIve's official community server on **[Fluxer](https://fluxer.app)**.

---

## 1. Server Blueprint

### Visual identity & defaults
- **Server Name:** `Revive - Official Community` (`1580205246834016256`)
- **Official Invite:** **[https://fluxer.gg/yTRJDFQ7](https://fluxer.gg/yTRJDFQ7)** (pinned in [`scripts/restricted/fluxer-official.txt`](../scripts/restricted/fluxer-official.txt))
- **Server Icon:** [`assets/revive-logo.png`](../assets/revive-logo.png)
- **Server Banner:** [`assets/revive-banner.jpg`](../assets/revive-banner.jpg)
- **Default Notifications:** Only `@mentions` (`@everyone` / `@here` disabled for regular members)

### Role hierarchy

| Role | Hex Color | Hoisted | Mentionable | Purpose |
| :--- | :---: | :---: | :---: | :--- |
| **Maintainer** | `#FF1A27` | Yes | No | Core project maintainers (`ADMINISTRATOR`). |
| **Moderator** | `#E11D48` | Yes | Yes | Enforces the [Code of Conduct](../CODE_OF_CONDUCT.md) and clean-room anti-piracy rules. |
| **ReVIve Bot** | `#94A3B8` | No | No | Automation role for server provisioning, webhooks, and attachment guardrails. |
| **Core Contributor** | `#22A06B` | Yes | No | Contributors with merged engineering pull requests. |
| **Hardware Tester** | `#F59E0B` | Yes | No | Verified testers contributing structured logs and `VICTORYX_BENCH` runs across AMD, NVIDIA, and Intel hardware. |
| **Release Ping** | `#FF4D58` | No | Yes | Opt-in ping role for maintainer-approved Stable (`vX.Y.Z`) releases. |
| **Dev Build Ping** | `#38BDF8` | No | Yes | Opt-in ping role for automated `dev-…` pre-releases from `main`. |

### Channel layout

| Category | Channel | Access | Purpose |
| :--- | :--- | :---: | :--- |
| **INFORMATION** | `#welcome-and-rules` | Read-only | Pinned welcome card, zero-piracy policy, Code of Conduct, and official links. |
| | `#announcements` | Read-only | Major milestones, architecture updates, and community notices. |
| | `#releases` | Read-only | Automated GitHub Actions release feed (`.msi` / `.zip` links + changelog). |
| | `#faq-and-quickstart` | Read-only | System requirements, `.msi` setup, 6–15 min pipeline warm-up, `F9`/`F10`, safe log reporting. |
| **COMMUNITY** | `#general` | Public | General discussion around Project ReVIve and Windows compatibility translation. |
| | `#showcase` | Public | In-game screenshots, `F9` performance HUD captures, and frame-pacing clips. |
| | `#benchmarks` | Public | Structured `VICTORYX_BENCH` 7-scene runs, 1% lows, and FSR/DLSS comparisons. |
| **SUPPORT & TESTING** | `#help-and-troubleshooting` | Public (Forum/Text) | Setup help, Fix Problems toggles, input, and anonymized `Zip logs for a report`. |
| | `#bug-reports` | Public | Defect triage alongside GitHub Issues (build tag + hardware specs + `run-….log`). |
| | `#hardware-validation` | Public | Testing coordination for AMD Radeon, NVIDIA GeForce, and Intel CPU configurations. |
| **DEVELOPMENT** | `#runtime-dev` | Public | `vx-loader`, `vx-hle`, memory/pager, `IoRing` DirectStorage, `libdeflate`, Rust hot paths. |
| | `#gpu-and-shaders` | Public | `vx-gpu`, `vx-shader`, D3D12.X, DXR 1.1, replacement HLSL/DXIL, LZ4 `VICBLOB2` cache, present queue. |
| | `#launcher-and-packaging` | Public | `revive.exe` (`egui`/`eframe`), WiX v5 `.msi` installer, self-updater, CI. |
| | `#github-feed` | Read-only | Optional GitHub repository commit / PR / CI stream. |
| **VOICE** | `General Voice` | Public Voice | Community voice & screen sharing. |
| | `Dev & Profiling` | Public Voice | Pair debugging, PIX, and Tracy GPU profiling sessions. |
| **STAFF** | `#staff-chat` | Staff-only | Maintainer & moderator coordination. |
| | `#mod-logs` | Staff-only | Moderation audit trail and blocked-attachment alerts. |

---

## 2. Automated Provisioning (`scripts/fluxer-setup.ps1`)

### Step 1 — Create the server & bot on `web.fluxer.app`
1. Sign in at **[https://web.fluxer.app](https://web.fluxer.app)** and create a new community server named **`Project ReVIve`**.
2. Open the **Fluxer Developer Portal** (User Settings / Applications on `web.fluxer.app`), create an application named **`ReVIve Bot`**, and copy its **Client ID** and **Bot Token**.
3. Invite **`ReVIve Bot`** to your **`Project ReVIve`** server with `Administrator` permissions (`permissions=8`):
   ```text
   https://web.fluxer.app/oauth2/authorize?client_id=<YOUR_CLIENT_ID>&scope=bot&permissions=8
   ```

### Step 2 — Run the idempotent setup script
Preview the blueprint first if desired:

```powershell
.\scripts\fluxer-setup.ps1 -DryRun
```

Then provision roles, categories, channels, permission overwrites, server icon/banner, pinned rules/FAQ embeds, permanent invite link (`https://fluxer.gg/<code>`), and webhooks in one run:

```powershell
$env:FLUXER_BOT_TOKEN = "<your-bot-token>"
.\scripts\fluxer-setup.ps1 -CreateWebhooks -UpdateExisting
```

*(If the bot is only in one server, `-GuildId` is auto-detected; otherwise pass `-GuildId "<guild-id>"`.)*

---

## 3. GitHub Actions Release Announcements

[`.github/workflows/release.yml`](../.github/workflows/release.yml) runs [`scripts/notify-fluxer-release.ps1`](../scripts/notify-fluxer-release.ps1) at the end of both `publish-prerelease` and `publish-stable`.

To activate automatic `#releases` embeds on GitHub:
1. Copy the `FLUXER_RELEASE_WEBHOOK_URL` printed by `scripts/fluxer-setup.ps1 -CreateWebhooks`.
2. In GitHub, open **Settings → Secrets and variables → Actions → New repository secret**:
   - **Name:** `FLUXER_RELEASE_WEBHOOK_URL`
   - **Secret:** `https://api.fluxer.app/v1/webhooks/<id>/<token>`
3. *(Optional)* Under **Variables**, add:
   - `FLUXER_RELEASE_PING_ROLE_ID` — Role ID printed for `Release Ping` (pinged on Stable `vX.Y.Z` releases)
   - `FLUXER_DEV_PING_ROLE_ID` — Role ID printed for `Dev Build Ping` (pinged on `dev-…` pre-releases)

If `FLUXER_RELEASE_WEBHOOK_URL` is unset, the workflow skips the step cleanly. Notifications run with `continue-on-error: true` so external chat downtime never blocks a release.

---

## 4. Running the Community & Guardrail Bot

See [`tools/fluxer-bot/README.md`](../tools/fluxer-bot/README.md) to host the persistent `@fluxerjs/core` helper bot (`!quickstart`, `!reqs`, `!logs`, `!hud`, `!latest`, `!notify`, and automatic clean-room attachment filtering).
