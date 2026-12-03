# Writes release notes from .github/release-notes-template.md.
#
#   scripts\release-notes.ps1 -Version <v> -Channel dev|stable -PackageDir out\release `
#       -Out notes.md [-PreviousTag <tag>] [-Repository owner/name]
#
# Changes: the titles of the pull requests merged between -PreviousTag and
# HEAD (through the GitHub API with `gh`, read only, when -Repository is
# given; otherwise the commit subjects). Known issues: a link to
# docs/KNOWN_ISSUES.md at the release's commit. Hardware validation: docs/hardware-validation/<version>.md
# when present; otherwise the notes say that none was run for this build.
# Hosted runners never run GPU hardware fixtures, so nothing here claims it.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][ValidateSet('dev', 'stable')][string]$Channel,
    [Parameter(Mandatory)][string]$PackageDir,
    [Parameter(Mandatory)][string]$Out,
    [string]$PreviousTag,
    [string]$Repository = $env:GITHUB_REPOSITORY
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
$sha = (git rev-parse HEAD).Trim()
$short = $sha.Substring(0, 7)
$server = if ($env:GITHUB_SERVER_URL) { $env:GITHUB_SERVER_URL } else { 'https://github.com' }

# Changes.
$range = if ($PreviousTag) { "$PreviousTag..HEAD" } else { 'HEAD' }
$commits = @(git rev-list --first-parent $range)
if ($LASTEXITCODE -ne 0) { throw "git rev-list $range failed" }
$changes = @()
if ($Repository -and (Get-Command gh -ErrorAction SilentlyContinue)) {
    $seen = @{}
    foreach ($c in $commits) {
        $prs = gh api "repos/$Repository/commits/$c/pulls" --jq '.[] | select(.merged_at != null) | "\(.number)\t\(.title)"' 2>$null
        foreach ($p in @($prs)) {
            if (-not $p) { continue }
            $n, $t = $p -split "`t", 2
            if ($seen[$n]) { continue }
            $seen[$n] = $true
            $changes += "- $t (#$n)"
        }
    }
}
# Commit subjects only for a local trial: published notes list merged pull
# request titles, which were reviewed as public text.
if (-not $changes -and -not $Repository) {
    $changes = @(git log --first-parent --format='- %s' $range | Select-Object -First 200)
}
$changesText = if (-not $PreviousTag) { "First $Channel release.`n`n" + ($changes -join "`n") } else { "Since ``$PreviousTag``:`n`n" + ($changes -join "`n") }
if (-not $changes) { $changesText = $(if ($PreviousTag) { "No pull requests merged since ``$PreviousTag``." } else { 'First release from the public repository.' }) }

$known = Join-Path $root 'docs\KNOWN_ISSUES.md'
$knownText = if ((Test-Path $known) -and $Repository) { "Open defects and bottlenecks, with the evidence for each: [docs/KNOWN_ISSUES.md]($server/$Repository/blob/$sha/docs/KNOWN_ISSUES.md)." }
             elseif (Test-Path $known) { 'Open defects and bottlenecks, with the evidence for each: `docs/KNOWN_ISSUES.md`.' }
             else { "See the open issues labelled ``known issue`` in the repository." }
$hw = Join-Path $root "docs\hardware-validation\$Version.md"
$hwText = if (Test-Path $hw) { ([IO.File]::ReadAllText($hw)).Trim() } else {
    "$([char]::ConvertFromUtf32(0x1F7E1)) **Not available for this build.** GPU hardware fixtures run only on maintainers' hardware (docs/DEVELOPMENT.md, ""GPU hardware fixtures""); hosted CI runs CPU and software-renderer tests only."
}

$sums = Join-Path $PackageDir 'SHA256SUMS.txt'
if (-not (Test-Path $sums)) { throw "no $sums" }
$checksums = ([IO.File]::ReadAllText($sums)).Trim()
$stem = [regex]::Match($checksums, 'VictoryX-AMD-(?!diagnostic-)(\S+)\.zip').Groups[1].Value
$third = 'Third-party runtime binaries: each package''s `THIRD-PARTY-BINARIES.txt` says which are included, with their licences beside them.'
# The toolchain runtime/rust-toolchain.toml pins (rustup reads it there).
Push-Location (Join-Path $root 'runtime'); $compiler = (cmd /c 'rustc -V 2>nul'); Pop-Location

$notes = [IO.File]::ReadAllText((Join-Path $root '.github\release-notes-template.md'))
$values = [ordered]@{
    TITLE = $(if ($Channel -eq 'stable') { "Release $Version" } else { "Development pre-release $Version" })
    BADGE_VERSION = ($Version -replace '-', '--')
    BADGE_CHANNEL = $(if ($Channel -eq 'stable') { 'Stable' } else { 'Pre--release' })
    CHANNEL_COLOUR = $(if ($Channel -eq 'stable') { '22A06B' } else { 'F59E0B' })
    CHANNEL_NOTE = $(if ($Channel -eq 'stable') { '> **Stable release**, approved by a maintainer.' } else { '> [!WARNING]' + "`n" + '> **Development pre-release**, built automatically from `main` after CI passed. Experimental: switches that are off by default are not measured in gameplay. Not a stable release.' })
    VERSION = $Version
    COMMIT_SHORT = $short
    COMMIT_URL = "$server/$Repository/commit/$sha"
    RUN_ID = $env:GITHUB_RUN_ID
    RUN_URL = "$server/$Repository/actions/runs/$($env:GITHUB_RUN_ID)"
    COMPILER = $compiler
    CHANGES = $changesText
    KNOWN_ISSUES = $knownText
    HARDWARE_VALIDATION = $hwText
    STEM = $stem
    THIRD_PARTY = $third
    CHECKSUMS = $checksums
}
foreach ($k in $values.Keys) { $notes = $notes.Replace("{{$k}}", [string]$values[$k]) }
if ($notes -match '\{\{[A-Z_]+\}\}') { throw "release-notes-template.md has a placeholder this script does not fill: $($Matches[0])" }
[IO.File]::WriteAllText($Out, $notes, (New-Object Text.UTF8Encoding $false))
Write-Host "release notes: $Out"
