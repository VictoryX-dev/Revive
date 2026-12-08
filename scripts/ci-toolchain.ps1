# Installs the Rust toolchain runtime/rust-toolchain.toml pins (channel,
# components, target) and makes it the toolchain of the following workflow
# steps for both workspaces (the launcher has no toolchain file of its own).
# Locally, rustup reads runtime/rust-toolchain.toml by itself.
#
# Optional -Components overrides the components from rust-toolchain.toml
# (pass 'none' to install no extra components, e.g. for test/build jobs that
# do not run rustfmt or clippy).
param(
    [string[]]$Components
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

# On ephemeral GitHub-hosted Windows runners, Defender real-time scanning on
# rustup/cargo/rustc/link/dxc writes adds substantial I/O overhead. Best-effort.
if ($env:GITHUB_ACTIONS -eq 'true') {
    try {
        $paths = @($root, $env:RUNNER_TEMP, "$env:USERPROFILE\.cargo", "$env:USERPROFILE\.rustup", "$env:USERPROFILE\.nuget") |
            Where-Object { $_ }
        Add-MpPreference -ExclusionPath $paths -ErrorAction SilentlyContinue
        Set-MpPreference -DisableRealtimeMonitoring $true -ErrorAction SilentlyContinue
    } catch {}
}

$file = Join-Path $root 'runtime\rust-toolchain.toml'
$text = [IO.File]::ReadAllText($file)
$channel = [regex]::Match($text, '(?m)^channel\s*=\s*"([^"]+)"').Groups[1].Value
if (-not $channel) { throw "no channel in $file" }
$list = { param($key) @([regex]::Matches([regex]::Match($text, "(?m)^$key\s*=\s*\[([^\]]*)\]").Groups[1].Value, '"([^"]+)"') | ForEach-Object { $_.Groups[1].Value }) }
if ($PSBoundParameters.ContainsKey('Components')) {
    $wantComponents = @($Components | Where-Object { $_ -and $_ -ne 'none' })
} else {
    $wantComponents = & $list 'components'
}
$targets = & $list 'targets'

# Fast path: if the pinned toolchain and requested components are already present
# (for example, restored from actions/cache), skip downloading them again.
$ready = $false
cmd /c "rustc +$channel -V >nul 2>nul"
if ($LASTEXITCODE -eq 0) {
    $ready = $true
    foreach ($c in $wantComponents) {
        if ($c -eq 'rustfmt') { cmd /c "cargo +$channel fmt --version >nul 2>nul" }
        elseif ($c -eq 'clippy') { cmd /c "cargo +$channel clippy --version >nul 2>nul" }
        if ($LASTEXITCODE -ne 0) { $ready = $false; break }
    }
}

if (-not $ready) {
    $cmd = "rustup toolchain install $channel --profile minimal --no-self-update"
    if ($wantComponents) { $cmd += ' --component ' + ($wantComponents -join ',') }
    if ($targets) { $cmd += ' --target ' + ($targets -join ',') }
    Write-Host "> $cmd"
    cmd /c "$cmd 2>&1"
    if ($LASTEXITCODE -ne 0) { throw "rustup failed ($LASTEXITCODE)" }
} else {
    Write-Host "Toolchain $channel (components: $(if ($wantComponents) { $wantComponents -join ',' } else { 'none' })) already present; skipping rustup install."
}
if ($env:GITHUB_ENV) { Add-Content -Encoding utf8 $env:GITHUB_ENV "RUSTUP_TOOLCHAIN=$channel" }
cmd /c "rustc +$channel -V"
