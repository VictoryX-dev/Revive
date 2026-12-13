# Development build: the runtime with the `fast` profile (release code,
# thin-local LTO, 64 codegen units, incremental) into a reused folder, for trying a change in
# the game without a commit. Not for sharing or definitive benchmarks: those are
# scripts\package.ps1's (thin LTO, one codegen unit, the exact source).
#
#   scripts\dev-build.ps1                 # dist\dev        (runtime + launcher, launcher-web's revive.exe)
#   scripts\dev-build.ps1 -Diag           # dist\dev-diag   (--features diagnostics)
#
# What it does:
# - builds `victory` (revive-runtime.exe) with `--profile fast` (or `diag` with -Diag; each has its
#   own folder under cargo's target directory, so switching does not evict the
#   other), and the launcher (launcher-web, the one the packages ship: `cargo build --release`:
#   a no-op when it did not change); CARGO_TARGET_DIR and [build] target-dir are honoured;
# - fails, and leaves no runnable revive-runtime.exe in the folder, when a binary is
#   missing or the runtime does not say it was built as this build
#   (`revive-runtime build-info`: commit label, profile, features);
# - names the build after the source it was built from: `dev <hash>` or
#   `dev <hash>-dirty` (uncommitted changes under runtime\, launcher\ or launcher-web\), shown
#   in the overlay and the log (runinfo), and written to BUILD.txt;
# - copies into the folder only files that differ (by size and content);
#   FidelityFX and D3D12 Agility SDK DLLs only when missing or different, so
#   they are not copied again each time;
# - checks that revive-runtime.exe exports the D3D12SDKVersion the shipped
#   D3D12Core.dll has;
# - on a failed build, renames the folder's revive-runtime.exe to revive-runtime.exe.stale
#   and writes FAILED into BUILD.txt, so an old binary is not run by mistake.
#
# No source archive, no ZIP. Shader and pipeline caches live under
# %LOCALAPPDATA%\VictoryX\cache and are not touched.
param(
    [switch]$Diag,
    # A profile of runtime\Cargo.toml (fast; another only to try one).
    [string]$Profile = 'fast',
    [string]$Out,
    # AMD's FidelityFX DLLs and the unpacked Agility SDK; only needed while the
    # folder does not have them yet.
    [string]$FidelityFxDir = $env:VICTORYX_FIDELITYFX_DIR,
    [string]$AgilitySdkDir = $env:VICTORYX_AGILITY_SDK,
    # The compiled replacement shaders to copy: by default the build's own
    # (runtime\target\shader-replace, written by apps\victory\build.rs); a
    # release package's shader-replace folder takes their place when given.
    [string]$ShaderReplaceDir,
    [switch]$NoLauncher
)
$ErrorActionPreference = 'Stop'
$root = Resolve-Path (Join-Path $PSScriptRoot '..')
Set-Location $root
. (Join-Path $PSScriptRoot 'pe-exports.ps1')
$started = [Diagnostics.Stopwatch]::StartNew()

# Diagnostics builds use the `diag` profile (`fast` with its own folder).
if ($Diag -and $Profile -ne 'fast') { throw "-Diag builds use the diag profile (fast settings); drop -Profile $Profile" }
$cargoProfile = if ($Diag) { 'diag' } else { $Profile }
if (-not $Out) { $Out = Join-Path $root ($(if ($Diag) { 'dist\dev-diag' } else { 'dist\dev' })) }
New-Item -ItemType Directory -Force $Out, "$Out\fidelityfx", "$Out\D3D12" | Out-Null

# What the build is made from.
$hash = git rev-parse --short HEAD
$dirty = [bool](git status --porcelain --untracked-files=normal -- runtime launcher launcher-web)
$label = "$hash$(if ($dirty) { '-dirty' })$(if ($Diag) { '-diag' })"
# The overlay's build line: only apps\victory reads these (runinfo is told at
# start), so a new label relinks the executable and recompiles nothing else.
$env:VICTORYX_VERSION = 'dev'
$env:VICTORYX_COMMIT = $label

function Fail([string]$why) {
    $exe = Join-Path $Out 'revive-runtime.exe'
    if (Test-Path $exe) { Move-Item -Force $exe "$exe.stale" }
    Set-Content -Encoding utf8 (Join-Path $Out 'BUILD.txt') "FAILED $(Get-Date -Format s): $why"
    throw $why
}

$features = if ($Diag) { '--features diagnostics' } else { '' }
Push-Location runtime
cmd /c "cargo build --locked --profile $cargoProfile -p victory $features 2>&1"
$code = $LASTEXITCODE
Pop-Location
if ($code -ne 0) { Fail "runtime build failed (profile $cargoProfile)" }
if (-not $NoLauncher) {
    Push-Location launcher-web
    cmd /c 'cargo build --release 2>&1'
    $code = $LASTEXITCODE
    Pop-Location
    if ($code -ne 0) { Fail 'launcher build failed' }
}

# Copies `from` to `to` when `to` is missing or differs. The same size and
# time (a copy keeps the time) is taken as the same file without reading it;
# otherwise the contents decide.
function Copy-Changed([string]$from, [string]$to) {
    if (-not (Test-Path $from)) { throw "missing $from" }
    if (Test-Path $to) {
        $a = Get-Item $from; $b = Get-Item $to
        if ($a.Length -eq $b.Length -and $a.LastWriteTimeUtc -eq $b.LastWriteTimeUtc) { return $false }
        if ($a.Length -eq $b.Length -and (Get-FileHash $from).Hash -eq (Get-FileHash $to).Hash) {
            $b.LastWriteTimeUtc = $a.LastWriteTimeUtc
            return $false
        }
    }
    try { Copy-Item -Force $from $to } catch { Fail "could not replace ${to} (in use? close the launcher or the game running from that folder): $($_.Exception.Message)" }
    return $true
}

# Where cargo put them (CARGO_TARGET_DIR and [build] target-dir honoured).
function Get-TargetDir([string]$workspace) {
    $manifest = Join-Path $root "$workspace\Cargo.toml"
    $meta = cmd /c "cargo metadata --format-version 1 --no-deps --manifest-path `"$manifest`" 2>nul" | ConvertFrom-Json
    if (-not $meta.target_directory) { Fail "cargo metadata gave no target directory for $workspace" }
    $meta.target_directory
}
$built = Join-Path (Get-TargetDir 'runtime') $cargoProfile
$runtimeExe = Join-Path $built 'revive-runtime.exe'
$launcherExe = Join-Path (Get-TargetDir 'launcher-web') 'release\revive.exe'
foreach ($e in @($runtimeExe, (Join-Path $built 'revive-runtime.pdb')) + $(if ($NoLauncher) { @() } else { @($launcherExe) })) {
    if (-not (Test-Path $e)) { Fail "the build left no $e" }
}
# The runtime must say it is this build (its build line), not an older one.
$info = @{}
cmd /c "`"$runtimeExe`" build-info 2>nul" | ForEach-Object { $k, $v = $_ -split '=', 2; if ($k) { $info[$k] = $v } }
$wanted = [ordered]@{ commit = $label; profile = $cargoProfile; features = $(if ($Diag) { 'diagnostics' } else { 'none' }) }
foreach ($k in $wanted.Keys) {
    if ($info[$k] -ne $wanted[$k]) { Fail "$runtimeExe says $k=$($info[$k]), not $($wanted[$k])" }
}
$copied = @()
foreach ($f in 'revive-runtime.exe', 'revive-runtime.pdb') {
    if (Copy-Changed (Join-Path $built $f) (Join-Path $Out $f)) { $copied += $f }
}
Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $Out 'revive-runtime.exe.stale')
# The names before the rename (VictoryX's): a folder built earlier would keep offering them.
$oldNames = @('victory.exe', 'victory.pdb', 'victory.exe.stale') + $(if ($NoLauncher) { @() } else { @('victoryx.exe') })
foreach ($f in $oldNames) { Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $Out $f) }
# The runtime does not start without its replacement shaders (shader-replace\ beside it).
$shaderFrom = if ($ShaderReplaceDir) { $ShaderReplaceDir } else { Join-Path $root 'runtime\target\shader-replace' }
if (-not (Test-Path $shaderFrom)) { Fail "no compiled replacement shaders in $shaderFrom (the build compiles them with dxc; or pass -ShaderReplaceDir)" }
$shaderFrom = (Get-Item -LiteralPath $shaderFrom).FullName.TrimEnd('\')
foreach ($f in Get-ChildItem -LiteralPath $shaderFrom -Recurse -File) {
    $rel = $f.FullName.Substring($shaderFrom.Length + 1)
    $to = Join-Path $Out "shader-replace\$rel"
    New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null
    if (Copy-Changed $f.FullName $to) { $copied += "shader-replace\$rel" }
}
if (-not $NoLauncher -and (Copy-Changed $launcherExe (Join-Path $Out 'revive.exe'))) { $copied += 'revive.exe' }

# Runtime dependencies, from the SDK folders when given; kept when present.
$dlls = 'amd_fidelityfx_loader_dx12.dll', 'amd_fidelityfx_upscaler_dx12.dll',
        'amd_fidelityfx_framegeneration_dx12.dll', 'amd_fidelityfx_denoiser_dx12.dll'
foreach ($d in $dlls) {
    $to = Join-Path $Out "fidelityfx\$d"
    if ($FidelityFxDir -and (Test-Path (Join-Path $FidelityFxDir $d)) -and (Copy-Changed (Join-Path $FidelityFxDir $d) $to)) { $copied += "fidelityfx\$d" }
    if (-not (Test-Path $to)) { Write-Warning "fidelityfx\$d is missing: pass -FidelityFxDir once" }
}
$core = Join-Path $Out 'D3D12\D3D12Core.dll'
$agilityCore = if ($AgilitySdkDir) { Join-Path $AgilitySdkDir 'build\native\bin\x64\D3D12Core.dll' }
if ($agilityCore -and (Test-Path $agilityCore) -and (Copy-Changed $agilityCore $core)) { $copied += 'D3D12\D3D12Core.dll' }
if (Test-Path $core) {
    $shipped = Get-PeExportU32 $core 'D3D12SDKVersion'
    $exported = Get-PeExportU32 (Join-Path $Out 'revive-runtime.exe') 'D3D12SDKVersion'
    if ($exported -ne $shipped) { Fail "revive-runtime.exe exports D3D12SDKVersion $exported, D3D12\D3D12Core.dll is $shipped" }
} else {
    Write-Warning 'D3D12\D3D12Core.dll is missing: pass -AgilitySdkDir once (Windows 10 needs it)'
}

$exeHash = (Get-FileHash (Join-Path $Out 'revive-runtime.exe')).Hash.Substring(0, 12)
$info = @(
    "Project ReVIve development build: dev $label"
    "source       $(git rev-parse HEAD)$(if ($dirty) { ' with uncommitted changes under runtime\, launcher\ or launcher-web\' })"
    "profile      $cargoProfile$(if ($Diag) { ' (--features diagnostics)' })"
    "built        $(Get-Date -Format s)"
    "revive-runtime.exe sha256 $exeHash..."
    'Not a release: definitive benchmarks and shared packages come from scripts\package.ps1.'
)
Set-Content -Encoding utf8 (Join-Path $Out 'BUILD.txt') $info
$info | ForEach-Object { $_ }
"copied       $(if ($copied) { $copied -join ', ' } else { 'nothing (unchanged)' })"
"folder       $Out"
"took         {0:N1} s" -f $started.Elapsed.TotalSeconds
