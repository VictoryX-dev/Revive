# Posts a GitHub Release notification embed to the Project ReVIve Fluxer #releases webhook.
#
# Invoked by .github/workflows/release.yml after publish-release.ps1 succeeds,
# when secrets.FLUXER_RELEASE_WEBHOOK_URL is configured.
#
# Usage:
#   .\scripts\notify-fluxer-release.ps1 -Tag <tag> -Sha <commit> -Channel dev|stable -PackageDir out\release
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Tag,
    [Parameter(Mandatory)][string]$Sha,
    [Parameter(Mandatory)][ValidateSet('dev', 'stable')][string]$Channel,
    [Parameter(Mandatory)][string]$PackageDir,
    [string]$Repository = $env:GITHUB_REPOSITORY,
    [string]$WebhookUrl = $env:FLUXER_RELEASE_WEBHOOK_URL,
    [string]$PingRoleId = '',
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
if (-not $WebhookUrl -and -not $DryRun) {
    Write-Host 'notify-fluxer-release: FLUXER_RELEASE_WEBHOOK_URL is not set; skipping Fluxer notification.'
    exit 0
}
if (-not $Repository) { $Repository = 'VictoryX-dev/Revive' }

$ServerUrl = if ($env:GITHUB_SERVER_URL) { $env:GITHUB_SERVER_URL.TrimEnd('/') } else { 'https://github.com' }
$RepoUrl = "$ServerUrl/$Repository"
$ReleaseUrl = "$RepoUrl/releases/tag/$Tag"
$ShortSha = if ($Sha.Length -ge 7) { $Sha.Substring(0, 7) } else { $Sha }
$CommitUrl = "$RepoUrl/commit/$Sha"

$MsiFile = Get-ChildItem -LiteralPath $PackageDir -Filter '*.msi' -File -ErrorAction SilentlyContinue | Select-Object -First 1
$ZipFile = Get-ChildItem -LiteralPath $PackageDir -Filter '*.zip' -File -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -notmatch 'diagnostic|^source-' } | Select-Object -First 1

$Downloads = @()
if ($MsiFile) {
    $Downloads += "- **Windows Installer (`.msi`):** [$($MsiFile.Name)]($RepoUrl/releases/download/$Tag/$($MsiFile.Name))"
}
if ($ZipFile) {
    $Downloads += "- **Portable Archive (`.zip`):** [$($ZipFile.Name)]($RepoUrl/releases/download/$Tag/$($ZipFile.Name))"
}
$Downloads += "- **All Assets & Checksums:** [GitHub Release Page]($ReleaseUrl)"

# Pull merged PR lines between the previous tag on the same channel and HEAD when available.
$ChangeLines = @()
try {
    $pattern = if ($Channel -eq 'dev') { '^dev-' } else { '^v\d+\.\d+\.\d+$' }
    if (Get-Command gh -ErrorAction SilentlyContinue) {
        $relJson = gh release list --repo $Repository --limit 50 --json tagName,isPrerelease,isDraft,publishedAt 2>$null
        if ($LASTEXITCODE -eq 0 -and $relJson) {
            $rels = $relJson | ConvertFrom-Json
            $prev = $rels | Where-Object {
                -not $_.isDraft -and $_.tagName -match $pattern -and $_.tagName -ne $Tag -and $_.isPrerelease -eq ($Channel -eq 'dev')
            } | Sort-Object { [DateTime]$_.publishedAt } -Descending | Select-Object -First 1
            if ($prev) {
                $range = "$($prev.tagName)..$Sha"
                $subjects = @(git log --first-parent --format='- %s' $range 2>$null | Select-Object -First 10)
                if ($subjects.Count -gt 0) { $ChangeLines = $subjects }
            }
        }
    }
} catch {}

if ($ChangeLines.Count -eq 0) {
    $oldEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    git rev-parse -q --verify "$Sha^{commit}" *> $null
    if ($LASTEXITCODE -eq 0) {
        $ChangeLines = @(git log -n 5 --first-parent --format='- %s' $Sha 2>$null)
    }
    $ErrorActionPreference = $oldEap
}
$ChangesSummary = if ($ChangeLines.Count -gt 0) { ($ChangeLines -join "`n") } else { "See [full release notes]($ReleaseUrl) on GitHub." }
if ($ChangesSummary.Length -gt 950) {
    $ChangesSummary = $ChangesSummary.Substring(0, 947) + '...'
}

$IsStable = ($Channel -eq 'stable')
$Title = if ($IsStable) { "Project ReVIve $Tag (Stable Release)" } else { "Project ReVIve Development Build $Tag" }
$Color = if ($IsStable) { 0x22A06B } else { 0xFF1A27 }
$Desc = if ($IsStable) {
    "A new **maintainer-approved stable release** of Project ReVIve is now available. Existing users can also update in place via the launcher's **UPDATE** button."
} else {
    'A new **automated development pre-release** built from `main` after passing CI is now available. Experimental switches remain off by default.'
}

$MidDot = [char]0x00B7
$Fields = @(
    @{
        name   = 'Downloads'
        value  = ($Downloads -join "`n")
        inline = $false
    }
    @{
        name   = 'Recent Changes'
        value  = $ChangesSummary
        inline = $false
    }
    @{
        name   = 'Channel'
        value  = $(if ($IsStable) { 'Stable (`main`)' } else { 'Development Pre-release' })
        inline = $true
    }
    @{
        name   = 'Commit'
        value  = "[``$ShortSha``]($CommitUrl)"
        inline = $true
    }
)

$ContentText = ''
if ($PingRoleId -and $PingRoleId -match '^\d+$') {
    $ContentText = "<@&$PingRoleId>"
}

$Payload = @{
    username = 'Project ReVIve Releases'
    embeds   = @(
        @{
            title       = $Title
            url         = $ReleaseUrl
            description = $Desc
            color       = $Color
            fields      = $Fields
            timestamp   = ([DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ'))
            footer      = @{
                text = "Project ReVIve $MidDot Xbox Series Compatibility Runtime for Windows"
            }
        }
    )
}
if ($ContentText) { $Payload.content = $ContentText }

$JsonBody = ConvertTo-Json $Payload -Depth 10 -Compress
if ($DryRun) {
    Write-Host "=== Fluxer Release Webhook Payload (DRY RUN) ===" -ForegroundColor Cyan
    Write-Host (ConvertTo-Json $Payload -Depth 10)
    exit 0
}

$Utf8Bytes = [System.Text.Encoding]::UTF8.GetBytes($JsonBody)
Invoke-RestMethod -Method POST -Uri $WebhookUrl -ContentType 'application/json; charset=utf-8' -Body $Utf8Bytes | Out-Null
Write-Host "notify-fluxer-release: posted $Tag ($Channel) to Fluxer."
