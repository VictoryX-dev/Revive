# Provisions and updates the official Project ReVIve community server on Fluxer (fluxer.app).
#
# Idempotent: existing roles, categories and channels are matched by name instead of duplicated.
# Secrets are read from parameters or environment variables and are never written to tracked files.
#
# Usage:
#   # Preview the full blueprint locally without calling the Fluxer API:
#   .\scripts\fluxer-setup.ps1 -DryRun
#
#   # Provision an existing Fluxer server where your bot has Administrator permissions:
#   $env:FLUXER_BOT_TOKEN = '<bot-token-from-web.fluxer.app>'
#   .\scripts\fluxer-setup.ps1 -GuildId '<guild-id>' -CreateWebhooks -UpdateExisting
#
#   # If the bot is only in one server, -GuildId can be omitted (auto-detected):
#   .\scripts\fluxer-setup.ps1 -CreateWebhooks -UpdateExisting
[CmdletBinding()]
param(
    [string]$BotToken = $env:FLUXER_BOT_TOKEN,
    [string]$GuildId = $env:FLUXER_GUILD_ID,
    [string]$ApiBase = 'https://api.fluxer.app/v1',
    [string]$InviteDomain = 'https://fluxer.gg',
    [string]$ServerName = '',
    [switch]$CreateGuild,
    [switch]$UpdateExisting,
    [switch]$RefreshPosts,
    [switch]$CreateWebhooks,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
$ApiBase = $ApiBase.TrimEnd('/')
$InviteDomain = $InviteDomain.TrimEnd('/')
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

# Standard 64-bit permission bit flags (serialized as decimal strings for Fluxer REST payloads).
$Perm = @{
    CREATE_INSTANT_INVITE = ([uint64]1 -shl 0)
    KICK_MEMBERS          = ([uint64]1 -shl 1)
    BAN_MEMBERS           = ([uint64]1 -shl 2)
    ADMINISTRATOR         = ([uint64]1 -shl 3)
    MANAGE_CHANNELS       = ([uint64]1 -shl 4)
    MANAGE_GUILD          = ([uint64]1 -shl 5)
    ADD_REACTIONS         = ([uint64]1 -shl 6)
    VIEW_AUDIT_LOG        = ([uint64]1 -shl 7)
    STREAM                = ([uint64]1 -shl 9)
    VIEW_CHANNEL          = ([uint64]1 -shl 10)
    SEND_MESSAGES         = ([uint64]1 -shl 11)
    MANAGE_MESSAGES       = ([uint64]1 -shl 13)
    EMBED_LINKS           = ([uint64]1 -shl 14)
    ATTACH_FILES          = ([uint64]1 -shl 15)
    READ_MESSAGE_HISTORY  = ([uint64]1 -shl 16)
    MENTION_EVERYONE      = ([uint64]1 -shl 17)
    USE_EXTERNAL_EMOJIS   = ([uint64]1 -shl 18)
    CONNECT               = ([uint64]1 -shl 20)
    SPEAK                 = ([uint64]1 -shl 21)
    MUTE_MEMBERS          = ([uint64]1 -shl 22)
    DEAFEN_MEMBERS        = ([uint64]1 -shl 23)
    MOVE_MEMBERS          = ([uint64]1 -shl 24)
    USE_VAD               = ([uint64]1 -shl 25)
    CHANGE_NICKNAME       = ([uint64]1 -shl 26)
    MANAGE_NICKNAMES      = ([uint64]1 -shl 27)
    MANAGE_ROLES          = ([uint64]1 -shl 28)
    MANAGE_WEBHOOKS       = ([uint64]1 -shl 29)
    MANAGE_THREADS        = ([uint64]1 -shl 34)
    CREATE_PUBLIC_THREADS = ([uint64]1 -shl 35)
    SEND_IN_THREADS       = ([uint64]1 -shl 38)
    MODERATE_MEMBERS      = ([uint64]1 -shl 40)
}

function Join-Perms([string[]]$Names) {
    [uint64]$bits = 0
    foreach ($n in $Names) {
        if (-not $Perm.ContainsKey($n)) { throw "Unknown permission flag: $n" }
        $bits = $bits -bor $Perm[$n]
    }
    return $bits.ToString()
}

$EveryonePerms = Join-Perms @(
    'CREATE_INSTANT_INVITE', 'ADD_REACTIONS', 'STREAM', 'VIEW_CHANNEL',
    'SEND_MESSAGES', 'EMBED_LINKS', 'ATTACH_FILES', 'READ_MESSAGE_HISTORY',
    'USE_EXTERNAL_EMOJIS', 'CONNECT', 'SPEAK', 'USE_VAD', 'CHANGE_NICKNAME',
    'CREATE_PUBLIC_THREADS', 'SEND_IN_THREADS'
)

$ModPerms = Join-Perms @(
    'KICK_MEMBERS', 'BAN_MEMBERS', 'VIEW_AUDIT_LOG', 'VIEW_CHANNEL',
    'SEND_MESSAGES', 'MANAGE_MESSAGES', 'EMBED_LINKS', 'ATTACH_FILES',
    'READ_MESSAGE_HISTORY', 'MANAGE_NICKNAMES', 'MUTE_MEMBERS',
    'DEAFEN_MEMBERS', 'MOVE_MEMBERS', 'MANAGE_THREADS', 'MODERATE_MEMBERS'
)

$BotPerms = Join-Perms @(
    'VIEW_CHANNEL', 'SEND_MESSAGES', 'MANAGE_MESSAGES', 'EMBED_LINKS',
    'ATTACH_FILES', 'READ_MESSAGE_HISTORY', 'MANAGE_ROLES', 'MANAGE_CHANNELS',
    'MANAGE_WEBHOOKS', 'MANAGE_THREADS'
)

# Role hierarchy (top to bottom; matching ReVIve's crimson/green/amber visual identity).
$RoleBlueprint = @(
    @{ Name = 'Maintainer';       Color = 0xFF1A27; Hoist = $true;  Mentionable = $false; Perms = (Join-Perms @('ADMINISTRATOR')) }
    @{ Name = 'Moderator';        Color = 0xE11D48; Hoist = $true;  Mentionable = $true;  Perms = $ModPerms }
    @{ Name = 'ReVIve Bot';       Color = 0x94A3B8; Hoist = $false; Mentionable = $false; Perms = $BotPerms }
    @{ Name = 'Core Contributor'; Color = 0x22A06B; Hoist = $true;  Mentionable = $false; Perms = $EveryonePerms }
    @{ Name = 'Hardware Tester';  Color = 0xF59E0B; Hoist = $true;  Mentionable = $false; Perms = $EveryonePerms }
    @{ Name = 'Release Ping';     Color = 0xFF4D58; Hoist = $false; Mentionable = $true;  Perms = '0' }
    @{ Name = 'Dev Build Ping';   Color = 0x38BDF8; Hoist = $false; Mentionable = $true;  Perms = '0' }
)

# Channel types: 0 = GUILD_TEXT, 2 = GUILD_VOICE, 4 = GUILD_CATEGORY, 5 = GUILD_ANNOUNCEMENT, 15 = GUILD_FORUM
$CategoryBlueprint = @(
    @{
        Name = 'INFORMATION'
        Access = 'ReadOnly'
        Channels = @(
            @{ Name = 'rules'; Aliases = @('welcome-and-rules', 'welcome'); Type = 0; FallbackType = 0; Topic = 'Official rules, zero-piracy policy, Code of Conduct, and Project ReVIve links.' }
            @{ Name = 'announcements';      Type = 5; FallbackType = 0; Topic = 'Major milestones, engineering updates, and community announcements.' }
            @{ Name = 'releases';           Type = 5; FallbackType = 0; Topic = 'Automated GitHub release notifications for Stable (vX.Y.Z) and dev pre-release (.msi / .zip) builds.' }
            @{ Name = 'faq-and-quickstart'; Type = 0; FallbackType = 0; Topic = 'System requirements, .msi installation, first-start pipeline warm-up, F9/F10 shortcuts, and log reporting.' }
        )
    }
    @{
        Name = 'COMMUNITY'
        Access = 'Public'
        Channels = @(
            @{ Name = 'general';    Type = 0; FallbackType = 0; Topic = 'General discussion about Project ReVIve (formerly VictoryX) and Windows runtime compatibility.' }
            @{ Name = 'showcase';   Type = 0; FallbackType = 0; Topic = 'Gameplay screenshots, F9 performance HUD captures, and frame-pacing clips. No proprietary files.' }
            @{ Name = 'benchmarks'; Type = 0; FallbackType = 0; Topic = 'Structured VICTORYX_BENCH 7-scene results, 1% lows, FSR/DLSS comparisons, and hardware specs.' }
        )
    }
    @{
        Name = 'SUPPORT & TESTING'
        Access = 'Public'
        Channels = @(
            @{ Name = 'help-and-troubleshooting'; Type = 15; FallbackType = 0; Topic = 'Setup help, Fix Problems toggles, pipeline warm-up, and input. Attach Zip logs for a report (never game files).' }
            @{ Name = 'bug-reports';              Type = 0;  FallbackType = 0; Topic = 'Defect triage alongside GitHub Issues. Include build version, hardware specs, and run log. Never upload dumps or game binaries.' }
            @{ Name = 'hardware-validation';      Type = 0;  FallbackType = 0; Topic = 'Structured gameplay testing across AMD Radeon, NVIDIA GeForce, and Intel CPU configurations.' }
        )
    }
    @{
        Name = 'DEVELOPMENT'
        Access = 'Public'
        Channels = @(
            @{ Name = 'runtime-dev';            Type = 0; FallbackType = 0; Topic = 'Rust runtime internals: vx-loader, vx-hle, memory/pager, IoRing DirectStorage, libdeflate, and CPU hot paths.' }
            @{ Name = 'gpu-and-shaders';        Type = 0; FallbackType = 0; Topic = 'vx-gpu & vx-shader: Direct3D 12.X translation, DXR 1.1 ray tracing, replacement HLSL/DXIL, packed LZ4 pipelines, present queue.' }
            @{ Name = 'launcher-and-packaging'; Type = 0; FallbackType = 0; Topic = 'revive.exe desktop launcher (egui/eframe), WiX v5 .msi installer, in-launcher self-updater, and CI.' }
            @{ Name = 'github-feed';            Type = 0; FallbackType = 0; Topic = 'Automated GitHub commits, pull requests, and CI notifications.'; Access = 'ReadOnly' }
        )
    }
    @{
        Name = 'VOICE'
        Access = 'PublicVoice'
        Channels = @(
            @{ Name = 'General Voice';   Type = 2; FallbackType = 2; Topic = '' }
            @{ Name = 'Dev & Profiling'; Type = 2; FallbackType = 2; Topic = '' }
        )
    }
    @{
        Name = 'STAFF'
        Access = 'StaffOnly'
        Channels = @(
            @{ Name = 'staff-chat'; Type = 0; FallbackType = 0; Topic = 'Maintainer and moderator coordination.' }
            @{ Name = 'mod-logs';   Type = 0; FallbackType = 0; Topic = 'Moderation events and automated safety alerts.' }
        )
    }
)

$EmDash = [char]0x2014
$Ellipsis = [char]0x2026
$Star = [char]0x2605
$Arrow = [char]0x2192
$MidDot = [char]0x00B7
$EnDash = [char]0x2013

$WelcomeEmbeds = @(
    @{
        title = "Project ReVIve $EmDash Official Fluxer Community"
        description = (
            'Welcome to **Project ReVIve** (formerly **VictoryX**), an experimental open-source compatibility runtime written in Rust that executes compatible Xbox Series x86-64 title code natively on Windows with Direct3D 12 translation.',
            '',
            '**Native execution. Accurate rendering. Modern performance.**'
        ) -join "`n"
        url = 'https://github.com/VictoryX-dev/Revive'
        color = 0xFF1A27
        fields = @(
            @{
                name = 'Official Links'
                value = (
                    '- **GitHub Repository:** https://github.com/VictoryX-dev/Revive',
                    '- **Latest Releases (`.msi` & `.zip`):** https://github.com/VictoryX-dev/Revive/releases',
                    '- **Telegram Updates Channel:** https://t.me/victoryx_updates',
                    '- **Code of Conduct:** https://github.com/VictoryX-dev/Revive/blob/main/CODE_OF_CONDUCT.md'
                ) -join "`n"
                inline = $false
            }
        )
    }
    @{
        title = 'Community Rules & Strict Clean-Room Policy'
        description = 'ReVIve is an independent, unofficial software research project licensed under **GPL-3.0-or-later**. Participation in this server requires strict compliance with the rules below:'
        color = 0xE11D48
        fields = @(
            @{
                name = '1. Zero Tolerance for Piracy & Proprietary Material'
                value = 'Do **not** share, link to, request, or discuss where to obtain pirated games, dumps, title executables, console firmware, console SDKs, encryption keys, or pre-built shader/pipeline caches (`*.bin`, `*.cache`). Violations result in an immediate permanent ban.'
                inline = $false
            }
            @{
                name = '2. Safe Log & Bug Reporting Only'
                value = "When asking for help, use the launcher's **Fix Problems $Arrow Zip logs for a report** button (which scrubs your Windows user and PC name) or attach ``run-$Ellipsis.log`` and screenshots. **Never** attach ``.dmp``/``.mdmp`` process minidumps or game binaries."
                inline = $false
            }
            @{
                name = '3. Honest, Evidence-Based Technical Claims'
                value = 'Distinguish confirmed gameplay measurements from synthetic fixtures, experimental `VICTORYX_*` switches, and engineering targets. Always include your CPU, GPU, driver version, RAM, and ReVIve build tag when reporting benchmarks or issues.'
                inline = $false
            }
            @{
                name = '4. Respect & Constructive Engineering (Contributor Covenant 2.1)'
                value = 'Treat fellow community members and contributors with empathy and respect. Harassment, personal attacks, trolling, and spam are not tolerated.'
                inline = $false
            }
            @{
                name = '5. Keep Channels On-Topic'
                value = 'Use `#help-and-troubleshooting` for setup support, `#benchmarks` for performance runs, and GitHub Issues for reproducible defects.'
                inline = $false
            }
        )
        footer = @{ text = "Project ReVIve $MidDot Independent open-source compatibility research" }
    }
)

$FaqEmbeds = @(
    @{
        title = 'Quickstart & System Requirements'
        description = 'Everything you need for your first run with **Project ReVIve**:'
        color = 0x22A06B
        fields = @(
            @{
                name = 'System Requirements'
                value = (
                    '- **OS:** Windows 10 (1909+) or Windows 11 x64',
                    '- **CPU:** x86-64 with **AVX2** (`x86-64-v3`)',
                    '- **GPU:** Direct3D 12 with **Shader Model 6.6** & **mesh shaders** (DXR 1.1 for ray tracing)',
                    '- **RAM:** 16 GB min (with SSD page file enabled); **32 GB** recommended',
                    "- **VRAM:** 16 GB+ for Series X profile; 8${EnDash}12 GB for Series S profile (auto-selected)",
                    '- **Storage:** SSD + ~6 GB free on `C:` for `%LOCALAPPDATA%\VictoryX\game\cache`'
                ) -join "`n"
                inline = $false
            }
            @{
                name = 'Installation & First-Start Pipeline Warm-Up'
                value = (
                    "1. Download the newest **``ReVIve-AMD-$Ellipsis.msi``** from [GitHub Releases](https://github.com/VictoryX-dev/Revive/releases) and run it (installs per-user, no admin rights required).",
                    '2. Open **ReVIve**, select your local dump''s main executable in the walkthrough, and click **PLAY GAME**.',
                    "3. **First start takes ~6${EnDash}15 minutes** while ReVIve compiles and packs ~76,000 pipelines into ``%LOCALAPPDATA%\VictoryX\game\cache`` (``VICBLOB2`` LZ4 pack) so gameplay has zero shader-compile stutters. Subsequent launches take seconds!"
                ) -join "`n"
                inline = $false
            }
            @{
                name = 'In-Game Shortcuts & Launcher Presets'
                value = (
                    '- **`F9`** -- Toggle Performance HUD (`Shift+F9` cycles presets: minimal, compact, standard, detailed, benchmark, custom)',
                    '- **`F10`** -- In-game ReVIve settings menu',
                    "- **$Star Best preset** (in Launcher) -- Selects FSR Ultra Quality (or DLSS on NVIDIA), sharpening ``0.3``, Anti-Lag 2 / Reflex, and balanced pacing."
                ) -join "`n"
                inline = $false
            }
            @{
                name = 'How to Ask for Help Properly'
                value = "Open the ReVIve launcher $Arrow **Fix Problems** $Arrow click **Zip logs for a report**, then attach that ``.zip`` (alongside your GPU/CPU/driver details and a screenshot if visual) in ``#help-and-troubleshooting``."
                inline = $false
            }
        )
        footer = @{ text = 'Launcher self-updates automatically when new .msi builds publish on GitHub Releases.' }
    }
)

if ($DryRun) {
    Write-Host "=== Project ReVIve Fluxer Server Blueprint (DRY RUN) ===" -ForegroundColor Cyan
    Write-Host "API Base      : $ApiBase"
    Write-Host "Server Name   : $ServerName"
    Write-Host "Icon Asset    : $(Join-Path $RepoRoot 'assets\revive-logo.png')"
    Write-Host "Banner Asset  : $(Join-Path $RepoRoot 'assets\revive-banner.jpg')"
    Write-Host "`nRoles ($($RoleBlueprint.Count)):" -ForegroundColor Yellow
    foreach ($r in $RoleBlueprint) {
        Write-Host ("  - {0,-18} #{1:X6}  Hoist={2,-5} Mentionable={3,-5} Perms={4}" -f $r.Name, $r.Color, $r.Hoist, $r.Mentionable, $r.Perms)
    }
    Write-Host "  - @everyone          (default)                     Perms=$EveryonePerms"
    Write-Host "`nCategories & Channels:" -ForegroundColor Yellow
    foreach ($cat in $CategoryBlueprint) {
        Write-Host "  [$($cat.Name)] (Access: $($cat.Access))" -ForegroundColor Green
        foreach ($ch in $cat.Channels) {
            $acc = if ($ch.Access) { $ch.Access } else { $cat.Access }
            Write-Host ("    - #{0,-26} Type={1} (Fallback={2}) Access={3}" -f $ch.Name, $ch.Type, $ch.FallbackType, $acc)
        }
    }
    Write-Host "`nPinned Embeds : $($WelcomeEmbeds.Count) in #welcome-and-rules, $($FaqEmbeds.Count) in #faq-and-quickstart"
    Write-Host "Dry run complete. Set `$env:FLUXER_BOT_TOKEN and run without -DryRun to provision." -ForegroundColor Cyan
    exit 0
}

if (-not $BotToken) {
    throw 'Missing Fluxer token. Pass -BotToken or set $env:FLUXER_BOT_TOKEN (from https://web.fluxer.app Developer Portal).'
}

$AuthHeader = if ($BotToken -match '^(Bot|Bearer)\s+') { $BotToken } else { "Bot $BotToken" }

function Invoke-FluxerApi {
    param(
        [Parameter(Mandatory)][ValidateSet('GET', 'POST', 'PATCH', 'PUT', 'DELETE')][string]$Method,
        [Parameter(Mandatory)][string]$Path,
        [object]$Body = $null
    )
    $uri = "$ApiBase/$($Path.TrimStart('/'))"
    $headers = @{
        'Authorization' = $AuthHeader
        'User-Agent'    = 'ProjectReVIve-Setup (https://github.com/VictoryX-dev/Revive, 1.0)'
    }
    $attempt = 0
    while ($true) {
        $attempt++
        try {
            $res = if ($null -ne $Body) {
                $json = ConvertTo-Json $Body -Depth 12 -Compress
                $bytes = [System.Text.Encoding]::UTF8.GetBytes($json)
                Invoke-RestMethod -Method $Method -Uri $uri -Headers $headers -ContentType 'application/json; charset=utf-8' -Body $bytes
            } else {
                Invoke-RestMethod -Method $Method -Uri $uri -Headers $headers
            }
            if ($res -is [System.Array]) {
                foreach ($item in $res) { Write-Output $item }
                return
            }
            return $res
        } catch {
            $resp = $_.Exception.Response
            $status = if ($resp) { [int]$resp.StatusCode } else { 0 }
            $detail = ''
            if ($resp) {
                try {
                    $stream = $resp.GetResponseStream()
                    if ($stream) {
                        $reader = New-Object System.IO.StreamReader($stream)
                        $detail = $reader.ReadToEnd()
                    }
                } catch {}
            }
            if ($status -eq 429 -and $attempt -le 5) {
                $waitSec = 2.0
                if ($detail) {
                    try {
                        $rl = $detail | ConvertFrom-Json
                        if ($rl.retry_after) { $waitSec = [double]$rl.retry_after + 0.25 }
                    } catch {}
                }
                Write-Host "  Rate-limited (429) on $Method $Path; sleeping ${waitSec}s..." -ForegroundColor DarkYellow
                Start-Sleep -Milliseconds ([int]($waitSec * 1000))
                continue
            }
            throw "Fluxer API $Method $Path failed (HTTP $status): $($_.Exception.Message) $detail"
        }
    }
}

function Convert-FileToDataUri([string]$FilePath, [string]$Mime) {
    if (-not (Test-Path -LiteralPath $FilePath)) { return $null }
    $b64 = [Convert]::ToBase64String([IO.File]::ReadAllBytes($FilePath))
    return "data:$Mime;base64,$b64"
}

$me = Invoke-FluxerApi -Method GET -Path '/users/@me'
Write-Host "Authenticated on Fluxer as: $($me.username) (ID: $($me.id))" -ForegroundColor Cyan

if (-not $GuildId) {
    if ($CreateGuild) {
        Write-Host "Creating new Fluxer server '$ServerName'..." -ForegroundColor Cyan
        $iconUri = Convert-FileToDataUri (Join-Path $RepoRoot 'assets\revive-logo.png') 'image/png'
        $createPayload = @{ name = $ServerName }
        if ($iconUri) { $createPayload.icon = $iconUri }
        $created = Invoke-FluxerApi -Method POST -Path '/guilds' -Body $createPayload
        $GuildId = [string]$created.id
        Write-Host "Created server '$($created.name)' (ID: $GuildId)" -ForegroundColor Green
    } else {
        $guilds = @(Invoke-FluxerApi -Method GET -Path '/users/@me/guilds')
        if ($guilds.Count -eq 0) {
            $rawToken = ($BotToken -replace '^(Bot|Bearer)\s+', '').Trim()
            $appId = ($rawToken -split '\.')[0]
            $invHint = if ($appId -match '^\d+$') {
                "`nInvite it first by opening:`n  https://fluxer.com/oauth2/authorize?client_id=$appId&scope=bot&permissions=8"
            } else { '' }
            throw "This bot is not in any Fluxer server yet.$invHint"
        } elseif ($guilds.Count -eq 1) {
            $GuildId = [string]$guilds[0].id
            Write-Host "Auto-selected server '$($guilds[0].name)' (ID: $GuildId)" -ForegroundColor Cyan
        } else {
            $match = @($guilds | Where-Object { $_.name -match 'ReVIve|VictoryX' })
            if ($match.Count -eq 1) {
                $GuildId = [string]$match[0].id
                Write-Host "Auto-selected matching server '$($match[0].name)' (ID: $GuildId)" -ForegroundColor Cyan
            } else {
                $list = ($guilds | ForEach-Object { "  - $($_.name): $($_.id)" }) -join "`n"
                throw "Multiple Fluxer servers found. Re-run with -GuildId <id>:`n$list"
            }
        }
    }
}

# 1. Update server branding & baseline notification settings
try {
    $guild = Invoke-FluxerApi -Method GET -Path "/guilds/$GuildId"
} catch {
    $rawToken = ($BotToken -replace '^(Bot|Bearer)\s+', '').Trim()
    $appId = ($rawToken -split '\.')[0]
    $invHint = if ($appId -match '^\d+$') {
        "`nInvite the bot to server $GuildId first:`n  https://fluxer.com/oauth2/authorize?client_id=$appId&scope=bot&permissions=8&guild_id=$GuildId"
    } else { '' }
    throw "Cannot access server $GuildId ($($_.Exception.Message)).$invHint"
}
Write-Host "Configuring server '$($guild.name)' ($GuildId)..." -ForegroundColor Cyan

$iconData = Convert-FileToDataUri (Join-Path $RepoRoot 'assets\revive-logo.png') 'image/png'
$bannerData = Convert-FileToDataUri (Join-Path $RepoRoot 'assets\revive-banner.jpg') 'image/jpeg'

$guildPatch = @{
    default_message_notifications = 1
}
if ($ServerName) {
    $guildPatch.name = $ServerName
}
if ($iconData -and (-not $guild.icon -or $UpdateExisting)) {
    $guildPatch.icon = $iconData
}
try {
    $guild = Invoke-FluxerApi -Method PATCH -Path "/guilds/$GuildId" -Body $guildPatch
    Write-Host "  Updated server name, default notifications (@mentions only), and icon." -ForegroundColor Green
} catch {
    Write-Host "  Warning: Could not apply full server metadata patch ($($_.Exception.Message)). Continuing..." -ForegroundColor Yellow
}

if ($bannerData -and (-not $guild.banner -or $UpdateExisting)) {
    try {
        Invoke-FluxerApi -Method PATCH -Path "/guilds/$GuildId" -Body @{ banner = $bannerData } | Out-Null
        Write-Host "  Uploaded server banner (assets/revive-banner.jpg)." -ForegroundColor Green
    } catch {
        Write-Host "  Note: Server banner upload skipped (may require server boost/feature flag on hosted Fluxer)." -ForegroundColor DarkYellow
    }
}

# 2. Configure @everyone and custom roles
$existingRoles = @(Invoke-FluxerApi -Method GET -Path "/guilds/$GuildId/roles")
$roleIds = @{}

$everyoneRole = $existingRoles | Where-Object { [string]$_.id -eq [string]$GuildId -or $_.name -eq '@everyone' } | Select-Object -First 1
if ($everyoneRole) {
    $roleIds['@everyone'] = [string]$everyoneRole.id
    try {
        Invoke-FluxerApi -Method PATCH -Path "/guilds/$GuildId/roles/$($everyoneRole.id)" -Body @{ permissions = $EveryonePerms } | Out-Null
        Write-Host "  Updated @everyone base permissions (disabled @everyone/@here pings)." -ForegroundColor Green
    } catch {
        Write-Host "  Warning: Could not patch @everyone role: $($_.Exception.Message)" -ForegroundColor Yellow
    }
} else {
    $roleIds['@everyone'] = [string]$GuildId
}

foreach ($rb in $RoleBlueprint) {
    $found = $existingRoles | Where-Object { $_.name -ieq $rb.Name } | Select-Object -First 1
    $payload = @{
        name        = $rb.Name
        color       = $rb.Color
        hoist       = $rb.Hoist
        mentionable = $rb.Mentionable
        permissions = $rb.Perms
    }
    if ($found) {
        $roleIds[$rb.Name] = [string]$found.id
        if ($UpdateExisting) {
            try {
                Invoke-FluxerApi -Method PATCH -Path "/guilds/$GuildId/roles/$($found.id)" -Body $payload | Out-Null
                Write-Host "  Updated role: $($rb.Name) ($($found.id))" -ForegroundColor Green
            } catch {
                Write-Host "  Warning: Could not update role '$($rb.Name)' (may sit above bot's role in hierarchy): $($_.Exception.Message)" -ForegroundColor Yellow
            }
        } else {
            Write-Host "  Role exists : $($rb.Name) ($($found.id))" -ForegroundColor Gray
        }
    } else {
        $createdRole = Invoke-FluxerApi -Method POST -Path "/guilds/$GuildId/roles" -Body $payload
        $roleIds[$rb.Name] = [string]$createdRole.id
        Write-Host "  Created role: $($rb.Name) ($($createdRole.id))" -ForegroundColor Green
    }
}

function Get-PermissionOverwrites([string]$AccessMode) {
    $evId = $roleIds['@everyone']
    $staffAllow = Join-Perms @('VIEW_CHANNEL', 'SEND_MESSAGES', 'MANAGE_MESSAGES', 'EMBED_LINKS', 'ATTACH_FILES', 'READ_MESSAGE_HISTORY', 'MANAGE_THREADS', 'CONNECT', 'SPEAK')
    switch ($AccessMode) {
        'ReadOnly' {
            $ow = @(
                @{
                    id    = $evId
                    type  = 0
                    allow = (Join-Perms @('VIEW_CHANNEL', 'READ_MESSAGE_HISTORY', 'ADD_REACTIONS'))
                    deny  = (Join-Perms @('SEND_MESSAGES', 'CREATE_PUBLIC_THREADS', 'SEND_IN_THREADS'))
                }
            )
            foreach ($rName in @('Maintainer', 'Moderator', 'ReVIve Bot')) {
                if ($roleIds[$rName]) {
                    $ow += @{ id = $roleIds[$rName]; type = 0; allow = $staffAllow; deny = '0' }
                }
            }
            return ,$ow
        }
        'StaffOnly' {
            $ow = @(
                @{
                    id    = $evId
                    type  = 0
                    allow = '0'
                    deny  = (Join-Perms @('VIEW_CHANNEL'))
                }
            )
            foreach ($rName in @('Maintainer', 'Moderator', 'ReVIve Bot')) {
                if ($roleIds[$rName]) {
                    $ow += @{ id = $roleIds[$rName]; type = 0; allow = $staffAllow; deny = '0' }
                }
            }
            return ,$ow
        }
        default {
            return ,@()
        }
    }
}

# 3. Create categories and channels
$existingChannels = @(Invoke-FluxerApi -Method GET -Path "/guilds/$GuildId/channels")
$channelMap = @{}

# Remove default uncategorized boilerplate channel ONLY if unused? No — keep existing channels safe; reuse by name!
$catPos = 0
foreach ($cat in $CategoryBlueprint) {
    $catPos++
    $catOverwrites = Get-PermissionOverwrites $cat.Access
    $foundCat = $existingChannels | Where-Object { [int]$_.type -eq 4 -and $_.name -ieq $cat.Name } | Select-Object -First 1
    if ($foundCat) {
        $catId = [string]$foundCat.id
        if ($UpdateExisting) {
            Invoke-FluxerApi -Method PATCH -Path "/channels/$catId" -Body @{
                name                  = $cat.Name
                position              = $catPos
                permission_overwrites = $catOverwrites
            } | Out-Null
        }
        Write-Host "  Category exists : [$($cat.Name)] ($catId)" -ForegroundColor Gray
    } else {
        $createdCat = Invoke-FluxerApi -Method POST -Path "/guilds/$GuildId/channels" -Body @{
            name                  = $cat.Name
            type                  = 4
            position              = $catPos
            permission_overwrites = $catOverwrites
        }
        $catId = [string]$createdCat.id
        Write-Host "  Created category: [$($cat.Name)] ($catId)" -ForegroundColor Green
    }

    $chPos = 0
    foreach ($ch in $cat.Channels) {
        $chPos++
        $access = if ($ch.Access) { $ch.Access } else { $cat.Access }
        $chOverwrites = Get-PermissionOverwrites $access
        $namesToMatch = @($ch.Name)
        if ($ch.Aliases) { $namesToMatch += $ch.Aliases }
        $foundCh = $existingChannels | Where-Object { [int]$_.type -ne 4 -and ($namesToMatch -icontains $_.name) } | Select-Object -First 1
        if ($foundCh) {
            $chId = [string]$foundCh.id
            $channelMap[$ch.Name] = $chId
            if ($UpdateExisting) {
                $patchBody = @{
                    parent_id             = $catId
                    position              = $chPos
                    permission_overwrites = $chOverwrites
                }
                if ($ch.Topic) { $patchBody.topic = $ch.Topic }
                Invoke-FluxerApi -Method PATCH -Path "/channels/$chId" -Body $patchBody | Out-Null
                Write-Host "    Updated channel: #$($ch.Name) ($chId)" -ForegroundColor Green
            } else {
                Write-Host "    Channel exists : #$($ch.Name) ($chId)" -ForegroundColor Gray
            }
        } else {
            $createBody = @{
                name                  = $ch.Name
                type                  = $ch.Type
                parent_id             = $catId
                position              = $chPos
                permission_overwrites = $chOverwrites
            }
            if ($ch.Topic) { $createBody.topic = $ch.Topic }
            try {
                $createdCh = Invoke-FluxerApi -Method POST -Path "/guilds/$GuildId/channels" -Body $createBody
            } catch {
                if ($ch.Type -ne $ch.FallbackType) {
                    Write-Host "    Channel type $($ch.Type) unsupported for #$($ch.Name); falling back to type $($ch.FallbackType)..." -ForegroundColor DarkYellow
                    $createBody.type = $ch.FallbackType
                    $createdCh = Invoke-FluxerApi -Method POST -Path "/guilds/$GuildId/channels" -Body $createBody
                } else {
                    throw
                }
            }
            $chId = [string]$createdCh.id
            $channelMap[$ch.Name] = $chId
            Write-Host "    Created channel: #$($ch.Name) ($chId)" -ForegroundColor Green
        }
    }
}

# Point guild rules_channel_id & system_channel_id at #rules / #general when supported
if ($channelMap['rules'] -and $channelMap['general']) {
    try {
        Invoke-FluxerApi -Method PATCH -Path "/guilds/$GuildId" -Body @{
            rules_channel_id  = $channelMap['rules']
            system_channel_id = $channelMap['general']
        } | Out-Null
    } catch {}
}

# 4. Post & pin Welcome/Rules and FAQ embeds (idempotent)
function Publish-PinnedEmbed([string]$ChannelName, [array]$Embeds, [string]$MarkerTitle) {
    $cid = $channelMap[$ChannelName]
    if (-not $cid) { return }
    $recent = @()
    try { $recent = @(Invoke-FluxerApi -Method GET -Path "/channels/$cid/messages?limit=20") } catch {}
    $already = $recent | Where-Object {
        $_.embeds -and @($_.embeds | Where-Object { $_.title -eq $MarkerTitle }).Count -gt 0
    } | Select-Object -First 1

    if ($already -and -not $RefreshPosts) {
        Write-Host "  Pinned guide already present in #$ChannelName (message $($already.id)); skipping." -ForegroundColor Gray
        return
    }
    if ($already -and $RefreshPosts) {
        Invoke-FluxerApi -Method PATCH -Path "/channels/$cid/messages/$($already.id)" -Body @{ embeds = $Embeds } | Out-Null
        Write-Host "  Refreshed pinned guide in #$ChannelName (message $($already.id))." -ForegroundColor Green
        return
    }
    $msg = Invoke-FluxerApi -Method POST -Path "/channels/$cid/messages" -Body @{ embeds = $Embeds }
    try {
        Invoke-FluxerApi -Method PUT -Path "/channels/$cid/pins/$($msg.id)" | Out-Null
    } catch {}
    Write-Host "  Posted and pinned guide in #$ChannelName (message $($msg.id))." -ForegroundColor Green
}

Publish-PinnedEmbed -ChannelName 'rules' -Embeds $WelcomeEmbeds -MarkerTitle "Project ReVIve $EmDash Official Fluxer Community"
Publish-PinnedEmbed -ChannelName 'faq-and-quickstart' -Embeds $FaqEmbeds -MarkerTitle 'Quickstart & System Requirements'

# 5. Ensure a permanent (never-expiring) invite link on #rules
$inviteUrl = $null
$welcomeId = $channelMap['rules']
if ($welcomeId) {
    $existingInvites = @()
    try { $existingInvites = @(Invoke-FluxerApi -Method GET -Path "/channels/$welcomeId/invites") } catch {}
    $permInvite = $existingInvites | Where-Object { [int]$_.max_age -eq 0 -and [int]$_.max_uses -eq 0 } | Select-Object -First 1
    if (-not $permInvite) {
        $permInvite = Invoke-FluxerApi -Method POST -Path "/channels/$welcomeId/invites" -Body @{
            max_age  = 0
            max_uses = 0
            unique   = $false
        }
    }
    if ($permInvite -and $permInvite.code) {
        $inviteUrl = "$InviteDomain/$($permInvite.code)"
    }
}

# 6. Optionally create webhooks for #releases and #github-feed
$webhookSummary = @()
if ($CreateWebhooks) {
    foreach ($whSpec in @(
        @{ Channel = 'releases';    Name = 'ReVIve Releases'; Secret = 'FLUXER_RELEASE_WEBHOOK_URL' }
        @{ Channel = 'github-feed'; Name = 'ReVIve GitHub';   Secret = 'FLUXER_GITHUB_WEBHOOK_URL' }
    )) {
        $cid = $channelMap[$whSpec.Channel]
        if (-not $cid) { continue }
        $existingWh = @()
        try { $existingWh = @(Invoke-FluxerApi -Method GET -Path "/channels/$cid/webhooks") } catch {}
        $wh = $existingWh | Where-Object { $_.name -eq $whSpec.Name -and $_.token } | Select-Object -First 1
        if (-not $wh) {
            $wh = Invoke-FluxerApi -Method POST -Path "/channels/$cid/webhooks" -Body @{
                name   = $whSpec.Name
                avatar = $iconData
            }
        }
        if ($wh -and $wh.id -and $wh.token) {
            $whUrl = "$ApiBase/webhooks/$($wh.id)/$($wh.token)"
            $webhookSummary += [pscustomobject]@{
                Channel = "#$($whSpec.Channel)"
                Secret  = $whSpec.Secret
                Url     = $whUrl
            }
        }
    }
}

Write-Host "`n=== Project ReVIve Fluxer Setup Complete ===" -ForegroundColor Cyan
Write-Host "Guild ID          : $GuildId"
if ($inviteUrl) {
    Write-Host "Permanent Invite  : $inviteUrl" -ForegroundColor Green
}
if ($roleIds['Release Ping']) {
    Write-Host "Release Ping Role : $($roleIds['Release Ping'])  (GitHub repo variable: FLUXER_RELEASE_PING_ROLE_ID)"
}
if ($roleIds['Dev Build Ping']) {
    Write-Host "Dev Ping Role     : $($roleIds['Dev Build Ping'])  (GitHub repo variable: FLUXER_DEV_PING_ROLE_ID)"
}
if ($webhookSummary.Count -gt 0) {
    Write-Host "`nGitHub Actions Repository Secrets (do NOT commit these URLs):" -ForegroundColor Yellow
    foreach ($w in $webhookSummary) {
        Write-Host "  $($w.Secret) ($($w.Channel)):"
        Write-Host "    $($w.Url)"
    }
}
