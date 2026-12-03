# Installs the Rust toolchain runtime/rust-toolchain.toml pins (channel,
# components, target) and makes it the toolchain of the following workflow
# steps for both workspaces (the launcher has no toolchain file of its own).
# Locally, rustup reads runtime/rust-toolchain.toml by itself.
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$file = Join-Path $root 'runtime\rust-toolchain.toml'
$text = [IO.File]::ReadAllText($file)
$channel = [regex]::Match($text, '(?m)^channel\s*=\s*"([^"]+)"').Groups[1].Value
if (-not $channel) { throw "no channel in $file" }
$list = { param($key) @([regex]::Matches([regex]::Match($text, "(?m)^$key\s*=\s*\[([^\]]*)\]").Groups[1].Value, '"([^"]+)"') | ForEach-Object { $_.Groups[1].Value }) }
$components = & $list 'components'
$targets = & $list 'targets'
$cmd = "rustup toolchain install $channel --profile minimal --no-self-update"
if ($components) { $cmd += ' --component ' + ($components -join ',') }
if ($targets) { $cmd += ' --target ' + ($targets -join ',') }
Write-Host "> $cmd"
cmd /c "$cmd 2>&1"
if ($LASTEXITCODE -ne 0) { throw "rustup failed ($LASTEXITCODE)" }
if ($env:GITHUB_ENV) { Add-Content -Encoding utf8 $env:GITHUB_ENV "RUSTUP_TOOLCHAIN=$channel" }
cmd /c "rustc +$channel -V"
