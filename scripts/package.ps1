# Builds a shareable Project ReVIve package: <OutDir>\<Name>\, <OutDir>\<Name>.zip, and the
# Windows Installer package <OutDir>\<Name>.msi (built with WiX Toolset v5 via dotnet).
#
#   scripts\package.ps1 -Version 1.0                                  # no third-party binaries
#   scripts\package.ps1 -Version 1.0 -WithFidelityFx -FidelityFxDir <sdk> `
#                        -WithAgilitySdk -AgilitySdkDir <nuget>       # with them, and their notices
#   scripts\package.ps1 -Version 1.0 -Diagnostic                      # --features diagnostics
#
# scripts\build-release.ps1 calls this for releases (names, checksums, validation);
# this script is the one packaging procedure.
#
# It contains the launcher (revive.exe, built from launcher-web/: the web-UI launcher; the egui
# launcher in launcher/ stays in the source as a fallback and is not shipped), the runtime, a
# guide, the licence and notices, and
# the exact source (the GPL requires the source to go with a shared build).
# Third-party runtime binaries go in only when asked for with a switch:
# -WithFidelityFx: AMD's signed FidelityFX DLLs from -FidelityFxDir into
#   fidelityfx\ unchanged, with AMD's licence file;
# -WithAgilitySdk: Microsoft's D3D12 Agility SDK runtime (D3D12Core.dll, from the
#   unpacked Microsoft.Direct3D.D3D12 NuGet package in -AgilitySdkDir or
#   $env:VICTORYX_AGILITY_SDK) into D3D12\ with Microsoft's licence: Windows 10's
#   in-box D3D12 runtime refuses every pipeline without it, and revive-runtime.exe
#   exports D3D12SDKVersion/D3D12SDKPath so Windows loads it from there;
# -WithDxc: Microsoft's pinned DirectXShaderCompiler 1.8.2502 (dxc.exe,
#   dxcompiler.dll, dxil.dll) and LICENSE-DXC.txt beside revive-runtime.exe so
#   ahead-of-time shader-pack compilation works without a Windows SDK install.
# Without them the runtime still starts: without D3D12\D3D12Core.dll it uses the
# in-box D3D12 runtime (agility.rs), which a current Windows 11 may provide;
# FSR needs the FidelityFX DLLs and says so when they are missing.
# THIRD-PARTY-BINARIES.txt in the package says which are in it.
# No game files, nothing derived from the game, and no AMD or Microsoft DLLs ever
# go into the repository itself.
param(
    [string]$Version = '1.0',
    # The package's folder and ZIP name (default ReVIve-AMD-<Version>-<commit>).
    [string]$Name,
    # Where the package goes (default dist\ at the repository root).
    [string]$OutDir,
    # The runtime with --features diagnostics (a plain release build otherwise).
    [switch]$Diagnostic,
    [switch]$WithFidelityFx,
    [string]$FidelityFxDir = $env:VICTORYX_FIDELITYFX_DIR,
    # AMD's SDK release the DLLs came from (default: from a folder named like
    # FidelityFX-SDK-2.4.0); the DLLs' own file versions differ from it.
    [string]$SdkRelease,
    [switch]$WithAgilitySdk,
    # The unpacked Microsoft.Direct3D.D3D12 NuGet package (the D3D12 Agility
    # SDK) whose version runtime\apps\victory\src\agility.rs declares.
    [string]$AgilitySdkDir = $env:VICTORYX_AGILITY_SDK,
    [switch]$NoBuild,
    # ReVIve's compiled replacement shaders (a shader-replace folder with its heap-2097152
    # subfolder), as shipped with the runtime release: they were made with dxc 1.8.2502,
    # and a build with another dxc gave containers the card hung on. Required.
    [string]$ShaderReplaceDir = $env:VICTORYX_SHADER_REPLACE,
    # Microsoft's Visual C++ runtime DLLs (msvcp140, vcruntime140, vcruntime140_1) the
    # runtime links to, from Visual Studio's redistributable folder (found when not given).
    [switch]$WithMsvcRuntime,
    [string]$MsvcRuntimeDir,
    # SDL3's gamepad library (SDL3.dll and its LICENSE.txt, from the official SDL release's
    # SDL3-<version>-win32-x64.zip): the runtime reads the pads XInput does not see through it
    # (Switch Pro, 8BitDo, generic; vx-hle gameinput/sdl.rs). PlayStation pads are read over
    # HID either way, for their adaptive triggers and light bar.
    [switch]$WithSdl,
    [string]$SdlDir = $env:VICTORYX_SDL_DIR,
    # Microsoft's DirectXShaderCompiler (dxc.exe, dxcompiler.dll, dxil.dll and LICENSE-DXC.txt,
    # pinned to v1.8.2502 in packaging\third-party.txt), placed beside revive-runtime.exe so the
    # launcher and `revive-runtime compile-shader-pack` discover dxc.exe automatically.
    [switch]$WithDxc,
    [string]$DxcDir = $env:VICTORYX_DXC_DIR,
    # Skip building the .msi installer (used for Diagnostic packages, which ship as ZIP only).
    [switch]$NoMsi,
    # Skip rebuilding the launcher (launcher-web; used when build-release.ps1 already built it in the Release pass).
    [switch]$SkipLauncherBuild
)
$ErrorActionPreference = 'Stop'
$root = Resolve-Path (Join-Path $PSScriptRoot '..')
Set-Location $root
. (Join-Path $PSScriptRoot 'pe-exports.ps1')

$dlls = 'amd_fidelityfx_loader_dx12.dll', 'amd_fidelityfx_upscaler_dx12.dll',
        'amd_fidelityfx_framegeneration_dx12.dll', 'amd_fidelityfx_denoiser_dx12.dll'
$ffxVersion = 'not included in this package'
if ($WithFidelityFx) {
    if (-not $FidelityFxDir) { throw '-WithFidelityFx needs -FidelityFxDir (or VICTORYX_FIDELITYFX_DIR): the folder with AMD''s signed FidelityFX DLLs and LICENSE-AMD-FidelityFX.md' }
    # AMD's DLLs: all four present, signed by AMD, plus AMD's license text.
    $license = Join-Path $FidelityFxDir 'LICENSE-AMD-FidelityFX.md'
    foreach ($d in $dlls) {
        $p = Join-Path $FidelityFxDir $d
        if (-not (Test-Path $p)) { throw "missing $p" }
        $sig = Get-AuthenticodeSignature $p
        if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'Advanced Micro Devices') {
            throw "$d is not validly signed by AMD ($($sig.Status))"
        }
    }
    if (-not (Test-Path $license)) {
        throw "missing $license (AMD's Kits/FidelityFX/docs/license.md from the same SDK release)"
    }
    if (-not $SdkRelease) {
        $leaf = Split-Path $FidelityFxDir -Leaf
        $SdkRelease = if ($leaf -match '(\d+\.\d+\.\d+)') { $Matches[1] } else { 'unknown' }
    }
    $up = (Get-Item (Join-Path $FidelityFxDir 'amd_fidelityfx_upscaler_dx12.dll')).VersionInfo.FileVersion
    $fg = (Get-Item (Join-Path $FidelityFxDir 'amd_fidelityfx_framegeneration_dx12.dll')).VersionInfo.FileVersion
    $ffxVersion = "v$SdkRelease; upscaler $up, frame generation $fg"
}

# The replacement shaders: a compiled container for every source, in both heap layouts.
# Without them (CI's dry run, which builds no third-party parts either) the package
# says so and the runtime does not start from it.
if ($ShaderReplaceDir) {
    $dxil = @(Get-ChildItem $ShaderReplaceDir -Filter *.dxil -File)
    $wide = @(Get-ChildItem (Join-Path $ShaderReplaceDir 'heap-2097152') -Filter *.dxil -File -ErrorAction SilentlyContinue)
    $sources = @(Get-ChildItem (Join-Path $root 'runtime\shaders\replace') -Filter *.hlsl -File)
    if ($dxil.Count -ne $sources.Count -or $wide.Count -ne $sources.Count) {
        throw "$ShaderReplaceDir has $($dxil.Count) + $($wide.Count) containers; runtime\shaders\replace has $($sources.Count) sources"
    }
    $shaderVersion = "$($dxil.Count) programs in both heap layouts, compiled by the runtime release (dxc 1.8.2502)"
    # The build kind they were compiled for (runtime\apps\victory\build.rs writes rt-counts.txt):
    # 'diagnostics' keeps the replacements' ray-tracing counters, 'release' compiles them out.
    # A folder without it predates the switch and counts. A mismatch is a warning, not a stop:
    # a diagnostics runtime with release replacements says in its report that it does not count
    # them, and a release runtime with counting ones only pays for counters nobody reads.
    $countsMarker = Join-Path $ShaderReplaceDir 'rt-counts.txt'
    $countsOut = (Test-Path $countsMarker) -and ((Get-Content -Raw $countsMarker).Trim() -eq 'release')
    if ($Diagnostic -and $countsOut) {
        Write-Warning "$ShaderReplaceDir was compiled for a release build (rt-counts.txt): this diagnostics package's report will not count the replacements' ray-tracing position reads; give the diagnostics build's folder (build-release.ps1 -DiagnosticShaderReplaceDir)"
    } elseif (-not $Diagnostic -and -not $countsOut) {
        Write-Warning "$ShaderReplaceDir keeps the replacements' ray-tracing counters (rt-counts.txt is not 'release'): this release package pays for counters only the diagnostics build reads"
    }
    $shaderVersion += if ($countsOut) { '; ray-tracing counters compiled out' } else { '; ray-tracing counters compiled in' }
} elseif ($WithFidelityFx -or $WithAgilitySdk -or $WithMsvcRuntime) {
    # A package with the third-party parts is one to ship: it must run.
    throw 'needs -ShaderReplaceDir (or VICTORYX_SHADER_REPLACE): a package to ship needs the compiled replacement shaders (only a check package, without the third-party parts, may leave them out)'
} else {
    Write-Warning 'no -ShaderReplaceDir (or VICTORYX_SHADER_REPLACE): a package without the compiled replacement shaders, for checking only'
    $shaderVersion = 'NOT INCLUDED (a package for checking only: the runtime needs them)'
}

$msvcVersion = 'not included in this package'
$msvcDlls = 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll'
if ($WithMsvcRuntime) {
    if (-not $MsvcRuntimeDir) {
        $MsvcRuntimeDir = Get-ChildItem 'C:\Program Files (x86)\Microsoft Visual Studio', 'C:\Program Files\Microsoft Visual Studio' -Recurse -Directory -Filter 'Microsoft.VC14*.CRT' -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\Redist\\MSVC\\[^\\]+\\x64\\' } | Sort-Object FullName -Descending |
            Select-Object -First 1 -ExpandProperty FullName
    }
    if (-not $MsvcRuntimeDir) { throw '-WithMsvcRuntime: no Visual C++ redistributable folder found; give -MsvcRuntimeDir' }
    foreach ($d in $msvcDlls) {
        $p = Join-Path $MsvcRuntimeDir $d
        if (-not (Test-Path $p)) { throw "missing $p" }
        $sig = Get-AuthenticodeSignature $p
        if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
            throw "$d is not validly signed by Microsoft ($($sig.Status))"
        }
    }
    $msvcVersion = (Get-Item (Join-Path $MsvcRuntimeDir 'vcruntime140.dll')).VersionInfo.ProductVersion
}

$sdlVersion = 'not included in this package'
if ($WithSdl) {
    if (-not $SdlDir) { throw '-WithSdl needs -SdlDir (or VICTORYX_SDL_DIR): the unpacked SDL3-<version>-win32-x64.zip with SDL3.dll and LICENSE.txt' }
    foreach ($f in 'SDL3.dll', 'LICENSE.txt') {
        if (-not (Test-Path (Join-Path $SdlDir $f))) { throw "missing $(Join-Path $SdlDir $f)" }
    }
    $sdlDll = Join-Path $SdlDir 'SDL3.dll'
    $sdlVersion = "$((Get-Item $sdlDll).VersionInfo.ProductVersion) (sha256 $((Get-FileHash $sdlDll -Algorithm SHA256).Hash.ToLower()))"
}

$dxcFiles = 'dxc.exe', 'dxcompiler.dll', 'dxil.dll'
$dxcVersion = 'not included in this package'
$dxcLicense = $null
if ($WithDxc) {
    if (-not $DxcDir) {
        throw '-WithDxc needs -DxcDir (or VICTORYX_DXC_DIR): the folder with pinned dxc.exe, dxcompiler.dll, dxil.dll and LICENSE-DXC.txt'
    }
    $dxcPins = @{}
    foreach ($line in Get-Content -Encoding UTF8 (Join-Path $root 'packaging\third-party.txt')) {
        if ($line -match '^\s*(#|$)') { continue }
        $f = [regex]::Split($line.Trim(), '\s{2,}|\t')
        if ($f.Count -ne 3 -or $f[2] -notmatch '^[0-9a-f]{64}$') {
            throw "packaging\third-party.txt: malformed line: $line"
        }
        if ($f[0] -eq 'dxc') { $dxcPins[$f[1]] = $f[2] }
    }
    foreach ($f in $dxcFiles) {
        $p = Join-Path $DxcDir $f
        if (-not (Test-Path -LiteralPath $p)) { throw "missing $p" }
        $want = $dxcPins[$f]
        if (-not $want) { throw "packaging\third-party.txt pins no dxc/$f" }
        $got = (Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash.ToLower()
        if ($got -ne $want) {
            throw "$f in $DxcDir has SHA-256 $got, expected $want (pinned in packaging\third-party.txt for dxc 1.8.2502)"
        }
        $sig = Get-AuthenticodeSignature -LiteralPath $p
        if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
            throw "$f is not validly signed by Microsoft ($($sig.Status))"
        }
    }
    $dxcLicense = @(
        (Join-Path $DxcDir 'LICENSE-DXC.txt'),
        (Join-Path $DxcDir 'LICENSE-LLVM.txt'),
        (Join-Path $DxcDir '..\..\LICENSE-LLVM.txt')
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if (-not $dxcLicense) {
        throw "missing $(Join-Path $DxcDir 'LICENSE-DXC.txt') (LLVM Release License from Microsoft DirectXShaderCompiler 1.8.2502)"
    }
    if ($dxcPins['LICENSE-LLVM.txt']) {
        $licGot = (Get-FileHash -LiteralPath $dxcLicense -Algorithm SHA256).Hash.ToLower()
        if ($licGot -ne $dxcPins['LICENSE-LLVM.txt']) {
            throw "$dxcLicense has SHA-256 $licGot, expected $($dxcPins['LICENSE-LLVM.txt']) (packaging\third-party.txt)"
        }
    }
    $dxcProdVer = (Get-Item -LiteralPath (Join-Path $DxcDir 'dxc.exe')).VersionInfo.ProductVersion
    $dxcVersion = "v1.8.2502, $dxcProdVer"
}

$agilityVersion = 'not included in this package'
if ($WithAgilitySdk) {
    # Microsoft's D3D12 Agility SDK runtime: signed by Microsoft, and the SDK
    # version revive-runtime.exe declares (D3D12SDKVersion), or Windows ignores it.
    if (-not $AgilitySdkDir) {
        throw '-WithAgilitySdk needs -AgilitySdkDir (the unpacked Microsoft.Direct3D.D3D12 NuGet package) or VICTORYX_AGILITY_SDK'
    }
    $agilityBin = Join-Path $AgilitySdkDir 'build\native\bin\x64'
    $agilityCore = Join-Path $agilityBin 'D3D12Core.dll'
    $agilityLicense = Join-Path $AgilitySdkDir 'LICENSE.txt'
    foreach ($p in $agilityCore, $agilityLicense) {
        if (-not (Test-Path $p)) { throw "missing $p (-AgilitySdkDir must be the unpacked Microsoft.Direct3D.D3D12 NuGet package)" }
    }
    $sig = Get-AuthenticodeSignature $agilityCore
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
        throw "D3D12Core.dll is not validly signed by Microsoft ($($sig.Status))"
    }
    $declared = Select-String -Path (Join-Path $root 'runtime\apps\victory\src\agility.rs') -Pattern 'pub static D3D12SDKVersion: (?:u32 = |AtomicU32 = AtomicU32::new\()(\d+)'
    if (-not $declared) { throw 'runtime\apps\victory\src\agility.rs declares no D3D12SDKVersion' }
    $declared = [uint32]$declared.Matches[0].Groups[1].Value
    # The DLL's own D3D12SDKVersion export, read from its export table (the file
    # is only read, never loaded): Get-PeExportU32.
    $shipped = Get-PeExportU32 $agilityCore 'D3D12SDKVersion'
    if ($shipped -ne $declared) {
        throw "D3D12Core.dll in $AgilitySdkDir is SDK version $shipped but revive-runtime.exe declares $declared (agility.rs): use the matching Agility SDK, or change SDK_VERSION with it"
    }
    $agilityVersion = "$((Get-Item $agilityCore).VersionInfo.ProductVersion -replace '^(\d+\.\d+\.\d+).*', '$1'), SDK version $shipped"
}

if (git status --porcelain --untracked-files=no -- launcher launcher-web runtime packaging scripts) {
    throw 'launcher/, launcher-web/, runtime/, packaging/ or scripts/ has uncommitted changes: commit first, so the source matches the build'
}
# Untracked notes don't change the build; untracked source files would.
$untracked = git ls-files --others --exclude-standard -- launcher launcher-web runtime packaging scripts |
    Where-Object { $_ -match '\.(rs|toml|lock|ps1|hlsl|wgsl|wxs|wixproj|rtf|json|html|css|js|png|jpg)$' }
if ($untracked) {
    throw "untracked source files would change the build: $($untracked -join ', ')"
}
$hash = git rev-parse --short HEAD
# The in-game overlay's header shows them (runtime/crates/victory-gpu/src/runinfo.rs).
$env:VICTORYX_VERSION = $Version
$env:VICTORYX_COMMIT = $hash
# Where cargo put them (CARGO_TARGET_DIR and [build] target-dir honoured).
function Get-TargetDir([string]$workspace) {
    $manifest = Join-Path $root "$workspace\Cargo.toml"
    $meta = cmd /c "cargo metadata --format-version 1 --no-deps --manifest-path `"$manifest`" 2>nul" | ConvertFrom-Json
    if (-not $meta.target_directory) { throw "cargo metadata gave no target directory for $workspace" }
    $meta.target_directory
}
# The flags of <workspace>\.cargo\config.toml's [target.x86_64-pc-windows-msvc]
# rustflags (runtime\, launcher\ or launcher-web\: the static CRT): CARGO_ENCODED_RUSTFLAGS
# replaces them, so
# they are carried over.
function Get-ConfigRustflags([string]$workspace = 'runtime') {
    $config = Join-Path $root "$workspace\.cargo\config.toml"
    if (-not (Test-Path $config)) { return @() }
    $text = [IO.File]::ReadAllText($config)
    $m = [regex]::Match($text, '(?ms)^\[target\.x86_64-pc-windows-msvc\][^\[]*?^rustflags\s*=\s*\[(.*?)\]')
    if (-not $m.Success) { return @() }
    @([regex]::Matches($m.Groups[1].Value, '"([^"]*)"') | ForEach-Object { $_.Groups[1].Value })
}
# Release executables must not embed the builder's machine paths (panic
# locations and debug info name source files). Always on: the user's home,
# then (more specific, so they win: rustc applies the last matching prefix)
# the repository, cargo's and rustup's homes (registry and toolchain sources)
# and the target folder become neutral names; the linker writes only the
# PDB's file name into the executable. A path with a space survives because
# the flags are passed encoded (0x1f-separated).
function Set-Remap([string]$workspace, [string[]]$base) {
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
    # A list, not `@($base) +=`: with no base flags (a $null $base) PowerShell
    # joins the first += into one string and rustc gets a single bad remap.
    $flags = New-Object System.Collections.Generic.List[string]
    foreach ($b in @($base)) { if ($b) { $flags.Add($b) } }
    if ($env:USERPROFILE) { $flags.Add("--remap-path-prefix=$($env:USERPROFILE)=~") }
    $flags.Add("--remap-path-prefix=$root=revive")
    $flags.Add("--remap-path-prefix=$cargoHome=cargo")
    $flags.Add("--remap-path-prefix=$rustupHome=rustup")
    $flags.Add("--remap-path-prefix=$(Get-TargetDir $workspace)=target")
    $flags.Add('-Clink-arg=/PDBALTPATH:%_PDB%')
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
}

$features = if ($Diagnostic) { '--features diagnostics' } else { '' }
if (-not $NoBuild) {
    # cargo reports progress on stderr: Windows PowerShell 5.1 would turn that
    # into errors under 'Stop', so judge the builds by their exit codes.
    try {
        Set-Remap 'runtime' (Get-ConfigRustflags)
        Push-Location runtime; cmd /c "cargo build --release --locked -p victory $features 2>&1"; $code = $LASTEXITCODE; Pop-Location
        if ($code -ne 0) { throw 'runtime build failed' }
        if (-not $SkipLauncherBuild) {
            # The shipped launcher: launcher-web (Tauri, WebView2), its executable revive.exe.
            Set-Remap 'launcher-web' (Get-ConfigRustflags 'launcher-web')
            Push-Location launcher-web; cmd /c 'cargo build --release --locked 2>&1'; $code = $LASTEXITCODE; Pop-Location
            if ($code -ne 0) { throw 'launcher build failed' }
        }
    } finally {
        Remove-Item Env:\CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
    }
}
# The runtime (`cargo build -p victory`), revive-runtime.exe: the name the launcher starts,
# and the launcher, revive.exe (launcher-web's: the web-UI launcher).
$runtimeExe = Join-Path (Get-TargetDir 'runtime') 'release\revive-runtime.exe'
$launcherExe = Join-Path (Get-TargetDir 'launcher-web') 'release\revive.exe'
foreach ($e in $runtimeExe, $launcherExe) { if (-not (Test-Path $e)) { throw "missing ${e}: build it (without -NoBuild)" } }
# The runtime must be the one built from this revision, as a release build
# with the asked-for features: what it says it was built from (revive-runtime
# build-info), with -NoBuild too.
$info = @{}
cmd /c "`"$runtimeExe`" build-info 2>nul" | ForEach-Object { $k, $v = $_ -split '=', 2; if ($k) { $info[$k] = $v } }
$expected = [ordered]@{ version = $Version; commit = $hash; profile = 'release'; features = $(if ($Diagnostic) { 'diagnostics' } else { 'none' }) }
foreach ($k in $expected.Keys) {
    if ($info[$k] -ne $expected[$k]) {
        throw "$runtimeExe was built with $k=$($info[$k]); this package needs $k=$($expected[$k]): build it again (without -NoBuild)"
    }
}

if (-not $Name) { $Name = "ReVIve-AMD-$Version-$hash" }
if (-not $OutDir) { $OutDir = Join-Path $root 'dist' }
New-Item -ItemType Directory -Force $OutDir | Out-Null
$out = Join-Path (Resolve-Path $OutDir) $Name
if (Test-Path $out) { throw "$out exists already" }
if (Test-Path "$out.zip") { throw "$out.zip exists already" }
if (-not $NoMsi -and (Test-Path "$out.msi")) { throw "$out.msi exists already" }
New-Item -ItemType Directory -Force $out | Out-Null
# The long form of the path: MANIFEST.txt's relative names are cut from it.
$out = (Get-Item -LiteralPath $out).FullName

Copy-Item $runtimeExe "$out\revive-runtime.exe"
Copy-Item $launcherExe $out
if ($ShaderReplaceDir) { Copy-Item -Recurse $ShaderReplaceDir "$out\shader-replace" }
if ($WithMsvcRuntime) { foreach ($d in $msvcDlls) { Copy-Item (Join-Path $MsvcRuntimeDir $d) $out } }
if ($WithSdl) {
    Copy-Item (Join-Path $SdlDir 'SDL3.dll') $out
    Copy-Item (Join-Path $SdlDir 'LICENSE.txt') "$out\LICENSE-SDL3.txt"
}
if ($WithDxc) {
    foreach ($f in $dxcFiles) { Copy-Item -LiteralPath (Join-Path $DxcDir $f) -Destination $out }
    Copy-Item -LiteralPath $dxcLicense -Destination "$out\LICENSE-DXC.txt"
}
# The project's licence (the root LICENSE once it is there), and the notices
# and credits the repository carries.
$licence = @('LICENSE', 'runtime\LICENSE') | Where-Object { Test-Path (Join-Path $root $_) } | Select-Object -First 1
if (-not $licence) { throw 'no LICENSE at the repository root or in runtime\' }
Copy-Item (Join-Path $root $licence) "$out\LICENSE.txt"
$notices = @()
foreach ($n in 'NOTICE', 'CREDITS.md', 'THIRD_PARTY_NOTICES.md') {
    if (Test-Path (Join-Path $root $n)) { Copy-Item (Join-Path $root $n) $out; $notices += $n }
}
# The source the package is built from (audit\ holds development notes and benchmark tools, not build inputs).
git archive --format=zip -o "$out\source-$hash.zip" HEAD -- . ':(exclude)audit'
if ($WithFidelityFx) {
    New-Item -ItemType Directory -Force "$out\fidelityfx" | Out-Null
    foreach ($d in $dlls) { Copy-Item (Join-Path $FidelityFxDir $d) "$out\fidelityfx\" }
    Copy-Item $license "$out\fidelityfx\"
}
if ($WithAgilitySdk) {
    New-Item -ItemType Directory -Force "$out\D3D12" | Out-Null
    Copy-Item $agilityCore "$out\D3D12\"
    Copy-Item $agilityLicense "$out\D3D12\LICENSE-Microsoft-D3D12-Agility-SDK.txt"
    # The exe must declare what is shipped: read back from the built exe.
    $exported = Get-PeExportU32 "$out\revive-runtime.exe" 'D3D12SDKVersion'
    if ($exported -ne $shipped) { throw "revive-runtime.exe exports D3D12SDKVersion $exported, the package ships $shipped" }
}
$binaries = @(
    'Third-party runtime binaries in this package'
    ''
    "AMD FidelityFX DLLs (fidelityfx\)   : $(if ($WithFidelityFx) { "included, unchanged, $ffxVersion; licence: fidelityfx\LICENSE-AMD-FidelityFX.md" } else { 'NOT included. FSR upscaling and frame generation need them: put AMD''s signed amd_fidelityfx_*_dx12.dll files from the AMD FidelityFX SDK into a fidelityfx folder beside revive-runtime.exe.' })"
    "Microsoft Visual C++ runtime         : $(if ($WithMsvcRuntime) { "included, unchanged, $msvcVersion (msvcp140, vcruntime140, vcruntime140_1) from Visual Studio's redistributable folder" } else { 'NOT included: install the Microsoft Visual C++ 2015-2022 Redistributable (x64).' })"
    "SDL3 (SDL3.dll)                      : $(if ($WithSdl) { "included, unchanged, $sdlVersion, from the official SDL release; licence (zlib): LICENSE-SDL3.txt" } else { 'NOT included. The DualSense and DualShock 4 need it: put SDL3.dll from the official SDL3 win32-x64 release beside revive-runtime.exe.' })"
    "DirectXShaderCompiler (dxc.exe)      : $(if ($WithDxc) { "included, unchanged, $dxcVersion (dxc.exe, dxcompiler.dll, dxil.dll); licence (LLVM/UoI-NCSA): LICENSE-DXC.txt" } else { 'NOT included. Shader-pack compilation looks for dxc.exe beside revive-runtime.exe, in an installed Windows 10/11 SDK, or on PATH.' })"
    "Replacement shaders (shader-replace\): $shaderVersion, from runtime\shaders\replace (GPL-3.0-or-later)"
    "Microsoft D3D12 Agility SDK (D3D12\) : $(if ($WithAgilitySdk) { "included, unchanged, $agilityVersion; licence: D3D12\LICENSE-Microsoft-D3D12-Agility-SDK.txt" } else { 'NOT included. Without D3D12\D3D12Core.dll the in-box D3D12 runtime is used: a current Windows 11 may suffice; Windows 10 refuses every pipeline. Put D3D12Core.dll from the matching Microsoft.Direct3D.D3D12 NuGet package into a D3D12 folder beside revive-runtime.exe.' })"
)
Set-Content -Encoding utf8 "$out\THIRD-PARTY-BINARIES.txt" $binaries
$guide = [IO.File]::ReadAllText((Join-Path $root 'packaging\READ-ME-FIRST.txt'))
$guide = $guide.Replace('{HASH}', $hash).Replace('{FFX_VERSION}', $ffxVersion).Replace('{AGILITY_VERSION}', $agilityVersion)
[IO.File]::WriteAllText("$out\READ-ME-FIRST.txt", $guide)
# What the package is, for anyone checking it later: the source, how it was
# built, and the SHA-256 of every file in it.
$lines = @(
    "Project ReVIve package $Name"
    "source       $(git rev-parse HEAD)"
    "version      $($info.version)"
    "profile      $($info.profile)"
    "features     $($info.features)"
    "compiler     $($info.rustc)"
    "paths        remapped"
    "fidelityfx   $ffxVersion"
    "agility sdk  $agilityVersion"
    "msvc runtime $msvcVersion"
    "sdl3         $sdlVersion"
    "dxc          $dxcVersion"
    "shaders      $shaderVersion"
    "notices      $(if ($notices) { $notices -join ', ' } else { 'none in the repository yet' })"
    ''
    'sha256'
)
foreach ($f in Get-ChildItem $out -Recurse -File | Sort-Object FullName) {
    $lines += '{0}  {1}' -f (Get-FileHash $f.FullName -Algorithm SHA256).Hash.ToLower(), $f.FullName.Substring($out.Length + 1)
}
Set-Content -Encoding utf8 "$out\MANIFEST.txt" $lines

# Entry by entry, named with forward slashes: Windows PowerShell 5.1's
# Compress-Archive and its .NET Framework ZipFile.CreateFromDirectory write
# backslashes, which other unzip tools take literally.
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$zipStream = [IO.File]::Open("$out.zip", [IO.FileMode]::CreateNew)
$archive = New-Object IO.Compression.ZipArchive($zipStream, [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($f in Get-ChildItem $out -Recurse -File | Sort-Object FullName) {
        $entry = "$Name/" + $f.FullName.Substring($out.Length + 1).Replace('\', '/')
        [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $f.FullName, $entry, [IO.Compression.CompressionLevel]::Optimal)
    }
} finally {
    $archive.Dispose()
    $zipStream.Dispose()
}
Get-Item "$out.zip" | ForEach-Object { '{0}  {1:N1} MB' -f $_.FullName, ($_.Length / 1MB) }

# Standard Windows Installer (.msi) built from the staged package folder via WiX Toolset v5.
if (-not $NoMsi) {
    if (-not (Get-Command dotnet -ErrorAction SilentlyContinue)) {
        throw 'dotnet SDK is not on PATH (needed to build the .msi installer with WixToolset.Sdk; pass -NoMsi for ZIP only)'
    }
    # Windows Installer ProductVersion requires numeric Major.Minor.Build (Major/Minor <= 255, Build <= 65535).
    $msiVersion = '0.1.0'
    if ($Version -match '^v?(\d+)\.(\d+)\.(\d+)') {
        $msiVersion = '{0}.{1}.{2}' -f ([Math]::Min(255, [int]$Matches[1])), ([Math]::Min(255, [int]$Matches[2])), ([Math]::Min(65535, [int]$Matches[3]))
    } elseif ($Version -match '^v?(\d+)\.(\d+)$') {
        $msiVersion = '{0}.{1}.0' -f ([Math]::Min(255, [int]$Matches[1])), ([Math]::Min(255, [int]$Matches[2]))
    } elseif ($Version -match '^(?:dev-)?(\d{4})\.(\d{2})\.(\d{2})-(?:r)?(\d+)') {
        $yr = [Math]::Max(0, [Math]::Min(255, [int]$Matches[1] - 2000))
        $mo = [Math]::Min(255, [int]$Matches[2])
        $build = [Math]::Min(65535, ([int]$Matches[3] * 1000) + ([int]$Matches[4] % 1000))
        $msiVersion = "$yr.$mo.$build"
    }
    $wixProj = Join-Path $root 'packaging\msi\ReVIve.wixproj'
    $wixWork = Join-Path ([IO.Path]::GetTempPath()) ('revive-msi-' + [Guid]::NewGuid().ToString('N'))
    $wixOut = Join-Path $wixWork 'out'
    $wixObj = Join-Path $wixWork 'obj'
    try {
        New-Item -ItemType Directory -Force $wixOut, $wixObj | Out-Null
        $wixOutMsbuild = $wixOut.Replace('\', '/') + '/'
        $wixObjMsbuild = $wixObj.Replace('\', '/') + '/'
        $dotnetArgs = @(
            'build', $wixProj,
            '-c', 'Release',
            "-p:PayloadDir=$out",
            "-p:MsiVersion=$msiVersion",
            "-p:DisplayVersion=$Version",
            "-p:MsiOutputName=$Name",
            "-p:OutputPath=$wixOutMsbuild",
            "-p:BaseIntermediateOutputPath=$wixObjMsbuild"
        )
        & dotnet @dotnetArgs
        if ($LASTEXITCODE -ne 0) { throw "MSI build failed (dotnet build exit $LASTEXITCODE)" }
        $builtMsi = Join-Path $wixOut "$Name.msi"
        if (-not (Test-Path $builtMsi)) { throw "MSI build left no $builtMsi" }
        Move-Item -LiteralPath $builtMsi -Destination "$out.msi"
    } finally {
        Remove-Item -Recurse -Force $wixWork -ErrorAction SilentlyContinue
    }
    Get-Item "$out.msi" | ForEach-Object { '{0}  {1:N1} MB' -f $_.FullName, ($_.Length / 1MB) }
}
