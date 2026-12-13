# The CI checks, runnable locally exactly as .github/workflows/ci.yml runs them.
#
#   scripts\ci.ps1 -Step fmt                # cargo fmt --check (gated packages fail the step)
#   scripts\ci.ps1 -Step clippy             # cargo clippy -D warnings on the gated packages
#   scripts\ci.ps1 -Step test               # cargo test --workspace (CPU and WARP tests)
#   scripts\ci.ps1 -Step test-diagnostics   # the same with --all-features, one thread
#   scripts\ci.ps1 -Step launcher           # both launchers (launcher/, launcher-web/): build and tests
#
# What is gated and which tests are skipped come from .github/ci-exceptions.psd1
# (the one exception file); each run prints them. GPU hardware fixtures are
# #[ignore]d in the source and never run here (docs/DEVELOPMENT.md).
# Output is also written to -LogDir\<step>.log. Exit code: cargo's (0 = pass).
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateSet('fmt', 'clippy', 'test', 'test-diagnostics', 'launcher')]
    [string]$Step,
    [string]$LogDir
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $LogDir) { $LogDir = Join-Path $root 'logs' }
New-Item -ItemType Directory -Force $LogDir | Out-Null
$log = Join-Path (Resolve-Path $LogDir) "$Step.log"
$exceptions = Import-PowerShellDataFile (Join-Path $root '.github\ci-exceptions.psd1')

function Write-Summary([string[]]$lines) {
    $lines | ForEach-Object { Write-Host $_ }
    if ($env:GITHUB_STEP_SUMMARY) { Add-Content -Encoding utf8 $env:GITHUB_STEP_SUMMARY ($lines -join "`n") }
}
# Runs a command line in a folder through cmd (cargo writes progress to
# stderr, which Windows PowerShell 5.1 would turn into errors), into the log.
function Invoke-Cargo([string]$dir, [string]$line) {
    Write-Host "> ($dir) $line" -ForegroundColor Cyan
    Add-Content -Encoding utf8 $log "> ($dir) $line"
    Push-Location (Join-Path $root $dir)
    try {
        cmd /c "$line 2>&1" | Tee-Object -FilePath $log -Append | Out-Host
        return $LASTEXITCODE
    } finally { Pop-Location }
}
function Get-Members {
    $meta = cmd /c "cargo metadata --format-version 1 --no-deps --locked --manifest-path `"$root\runtime\Cargo.toml`" 2>nul" | ConvertFrom-Json
    if (-not $meta) { throw 'cargo metadata failed for runtime\' }
    @($meta.packages | ForEach-Object name | Sort-Object)
}
function Get-SkipArgs([string]$suite) {
    $skipped = @($exceptions.Quarantine | Where-Object { $_.Suites -contains $suite })
    $lines = @("### Quarantined tests ($suite): $($skipped.Count), skipped by exact name (.github/ci-exceptions.psd1)", '')
    if ($skipped) {
        $lines += '| Test | Kind | Reason |', '| :--- | :--- | :--- |'
        $lines += $skipped | ForEach-Object { "| ``$($_.Name)`` | $($_.Kind) | $($_.Reason) |" }
    }
    Write-Summary $lines
    $skipArgs = "--exact"
    foreach ($s in $skipped) { $skipArgs += " --skip $($s.Name)" }
    $skipArgs
}

Set-Content -Encoding utf8 $log "scripts\ci.ps1 -Step $Step, $(Get-Date -Format s)"
$code = 0
switch ($Step) {
    'fmt' {
        $members = Get-Members
        $gated = @($exceptions.FmtGated)
        $unknown = $gated | Where-Object { $members -notcontains $_ }
        if ($unknown) { throw "ci-exceptions.psd1 FmtGated names packages the workspace lacks: $($unknown -join ', ')" }
        $code = Invoke-Cargo 'runtime' ("cargo fmt --check " + (($gated | ForEach-Object { "-p $_" }) -join ' '))
        # The rest: reported, not gated.
        $lines = @('### cargo fmt: packages not gated yet', '', '| Package | Files that differ |', '| :--- | ---: |')
        foreach ($p in $members | Where-Object { $gated -notcontains $_ }) {
            Push-Location (Join-Path $root 'runtime')
            $files = @(cmd /c "cargo fmt --check -p $p 2>nul" | Where-Object { $_ -like 'Diff in *' } | ForEach-Object { ($_ -replace '^Diff in (.*?):\d+:$', '$1') } | Sort-Object -Unique)
            Pop-Location
            $lines += "| $p | $($files.Count) |"
        }
        Push-Location (Join-Path $root 'launcher')
        $files = @(cmd /c 'cargo fmt --check 2>nul' | Where-Object { $_ -like 'Diff in *' } | ForEach-Object { ($_ -replace '^Diff in (.*?):\d+:$', '$1') } | Sort-Object -Unique)
        Pop-Location
        $lines += "| launcher (victoryx) | $($files.Count) |"
        Write-Summary $lines
    }
    'clippy' {
        $members = Get-Members
        $gated = @($exceptions.ClippyGated)
        $unknown = $gated | Where-Object { $members -notcontains $_ }
        if ($unknown) { throw "ci-exceptions.psd1 ClippyGated names packages the workspace lacks: $($unknown -join ', ')" }
        # `-D warnings` would also apply to the workspace crates a gated package
        # depends on, so clippy runs once over the workspace and the step fails
        # on any warning in a gated package's own files.
        $meta = cmd /c "cargo metadata --format-version 1 --no-deps --locked --manifest-path `"$root\runtime\Cargo.toml`" 2>nul" | ConvertFrom-Json
        $runtimeDir = (Join-Path $root 'runtime') + '\'
        $dirs = @{}
        foreach ($p in $meta.packages) {
            $dirs[$p.name] = (Split-Path $p.manifest_path -Parent).Substring($runtimeDir.Length) + '\'
        }
        Write-Summary @("### Clippy gates: $($gated -join ', ')", "Not gated yet (warnings remain): $((@($members | Where-Object { $gated -notcontains $_ }) + 'launcher') -join ', ')")
        foreach ($features in '', '--all-features') {
            $before = (Get-Content $log).Count
            $code = Invoke-Cargo 'runtime' "cargo clippy --locked --workspace --all-targets $features --message-format short"
            if ($code -ne 0) { break }
            $lines = @(Get-Content $log | Select-Object -Skip $before)
            $hits = @($lines | Where-Object { $_ -match '^(.+?):\d+:\d+: (warning|error)' } | Where-Object {
                $file = ($_ -split ':\d+:\d+: ')[0]
                $gated | Where-Object { $file.StartsWith($dirs[$_], [StringComparison]::OrdinalIgnoreCase) }
            })
            $byCrate = $lines | Where-Object { $_ -match '^warning: `([^`]+)` \(.*\) generated (\d+) warning' } | ForEach-Object { "$($Matches[1]): $($Matches[2])" }
            Write-Summary (@("#### clippy $(if ($features) { $features } else { '(default features)' }): $($hits.Count) warnings in gated packages", '') + @($byCrate | ForEach-Object { "- $_" }))
            if ($hits.Count -gt 0) {
                $hits | ForEach-Object { Write-Host $_ -ForegroundColor Red }
                $code = 1
                break
            }
        }
    }
    'test' {
        $skip = Get-SkipArgs 'default'
        $code = Invoke-Cargo 'runtime' "cargo test --workspace --locked --no-fail-fast -- $skip"
    }
    'test-diagnostics' {
        $skip = Get-SkipArgs 'diagnostics'
        $code = Invoke-Cargo 'runtime' "cargo test --workspace --all-features --locked --no-fail-fast -- --test-threads=1 $skip"
    }
    'launcher' {
        # launcher-web compiles launcher/'s modules through #[path], so a launcher change can
        # break it; both are built and tested here.
        $code = 0
        foreach ($dir in 'launcher', 'launcher-web') {
            $c = Invoke-Cargo $dir 'cargo build --locked'
            if ($c -eq 0) { $c = Invoke-Cargo $dir 'cargo test --locked --no-fail-fast' }
            if ($c -ne 0 -and $code -eq 0) { $code = $c }
        }
    }
}
Write-Host "scripts\ci.ps1 -Step ${Step}: exit $code (log: $log)"
exit $code
