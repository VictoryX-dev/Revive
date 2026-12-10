# Publishes a GitHub release from validated packages: used by
# .github/workflows/release.yml only (needs `gh` and a token that may write
# contents). Never run it from a workstation against the public repository.
#
#   scripts\publish-release.ps1 -Tag <tag> -Sha <commit> -Channel dev|stable -PackageDir out\release
#
# The tag: when it does not exist it is created at -Sha with the release.
# When it exists and points at -Sha (a re-run, or a pushed stable tag), the
# release is created or its assets and notes are replaced. When it points at
# another commit, nothing is changed and the script fails.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Tag,
    [Parameter(Mandatory)][string]$Sha,
    [Parameter(Mandatory)][ValidateSet('dev', 'stable')][string]$Channel,
    [Parameter(Mandatory)][string]$PackageDir,
    [string]$Repository = $env:GITHUB_REPOSITORY
)
$ErrorActionPreference = 'Stop'
if (-not $Repository) { throw 'no repository (GITHUB_REPOSITORY)' }
if ($Channel -eq 'dev' -and $Tag -notmatch '^dev-\d{4}\.\d{2}\.\d{2}-\d+-[0-9a-f]{7,12}$') { throw "not a development tag: $Tag" }
if ($Channel -eq 'stable' -and $Tag -notmatch '^v\d+\.\d+\.\d+$') { throw "not a stable tag: $Tag" }
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root

# Does the tag exist, and where does it point?
git fetch --force --tags origin 2>$null
$existing = git rev-parse -q --verify "refs/tags/$Tag^{commit}" 2>$null
if ($existing) {
    if ($existing.Trim() -ne $Sha) {
        throw "tag $Tag exists and points at $($existing.Trim()), not ${Sha}: refusing to move it (delete it deliberately, or build a new version)"
    }
    Write-Host "tag $Tag exists at ${Sha}: the release is created or updated in place"
}

# The previous release of the same channel, for the change list.
$pattern = if ($Channel -eq 'dev') { '^dev-' } else { '^v\d+\.\d+\.\d+$' }
$releases = gh release list --repo $Repository --limit 200 --json tagName,isPrerelease,isDraft,publishedAt | ConvertFrom-Json
$previous = $releases | Where-Object { -not $_.isDraft -and $_.tagName -match $pattern -and $_.tagName -ne $Tag -and $_.isPrerelease -eq ($Channel -eq 'dev') } |
    Sort-Object { [DateTime]$_.publishedAt } -Descending | Select-Object -First 1
$prevArgs = @{}
if ($previous) {
    git rev-parse -q --verify "refs/tags/$($previous.tagName)^{commit}" | Out-Null
    if ($LASTEXITCODE -eq 0) { $prevArgs.PreviousTag = $previous.tagName }
}
$notes = Join-Path $env:RUNNER_TEMP 'release-notes.md'
& (Join-Path $PSScriptRoot 'release-notes.ps1') -Version $Tag -Channel $Channel -PackageDir $PackageDir -Out $notes -Repository $Repository @prevArgs

$assets = @(Get-ChildItem $PackageDir -File | Where-Object { $_.Name -match '\.zip$|\.msi$|\.sha256$|^SHA256SUMS\.txt$' } | ForEach-Object FullName)
if ($assets.Count -lt 3) { throw "too few assets in $PackageDir" }
$title = if ($Channel -eq 'dev') { "Project ReVIve development build $Tag" } else { "Project ReVIve $Tag" }
gh release view $Tag --repo $Repository *> $null
if ($LASTEXITCODE -eq 0) {
    gh release upload $Tag --repo $Repository --clobber @assets
    if ($LASTEXITCODE -ne 0) { throw 'uploading the assets failed' }
    gh release edit $Tag --repo $Repository --title $title --notes-file $notes
    if ($LASTEXITCODE -ne 0) { throw 'updating the release failed' }
} else {
    $flags = @('--title', $title, '--notes-file', $notes)
    if (-not $existing) { $flags += @('--target', $Sha) }
    if ($Channel -eq 'dev') { $flags += @('--prerelease', '--latest=false') } else { $flags += '--latest' }
    gh release create $Tag --repo $Repository @flags @assets
    if ($LASTEXITCODE -ne 0) { throw 'creating the release failed' }
}
Write-Host "published $Tag ($Channel) at $Sha"
