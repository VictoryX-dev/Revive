# Obtains the third-party runtime binaries and build tools a release package
# needs, from their publishers, and lays them out as scripts\package.ps1 expects:
#   <OutDir>\fidelityfx\  the four AMD FidelityFX DLLs and LICENSE-AMD-FidelityFX.md
#   <OutDir>\agility\     the unpacked Microsoft.Direct3D.D3D12 NuGet package
#   <OutDir>\sdl3\        SDL3.dll and LICENSE.txt from the official SDL3 win32-x64 release
#   <OutDir>\dxc\         dxc.exe, dxcompiler.dll, dxil.dll and LICENSE-DXC.txt (pinned DirectXShaderCompiler)
# Every file is checked against packaging\third-party.txt (SHA-256) before it
# is used; package.ps1 then checks the Authenticode signatures (AMD, Microsoft)
# and the Agility SDK version. Nothing is kept in the repository.
#
#   scripts\fetch-third-party.ps1 -OutDir third-party `
#       -FidelityFxUrl <AMD FidelityFX SDK release archive URL> -AgilityVersion 1.620.2
#
# Sources (also the defaults from the environment, for workflows):
#   -FidelityFxUrl   $env:FIDELITYFX_SDK_URL: the AMD FidelityFX SDK release
#                    archive (a .zip) from AMD's GPUOpen GitHub releases. No
#                    default: the owner sets the repository variable.
#   -AgilityVersion  $env:AGILITY_SDK_VERSION, default 1.620.2: the
#                    Microsoft.Direct3D.D3D12 package from nuget.org.
#   -SdlVersion      $env:SDL3_VERSION, default 3.4.22: the official SDL3
#                    win32-x64 release from libsdl-org/SDL.
#   -DxcUrl          $env:DXC_URL, default Microsoft DirectXShaderCompiler
#                    v1.8.2502 (dxc_2025_02_20.zip).
# Prints the folders/paths; with $env:GITHUB_OUTPUT also as step outputs
# fidelityfx_dir, agility_dir, sdl_dir, dxc_dir and dxc_exe. Exit 1 on any failure.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutDir,
    [string]$FidelityFxUrl = $env:FIDELITYFX_SDK_URL,
    [string]$AgilityVersion = $(if ($env:AGILITY_SDK_VERSION) { $env:AGILITY_SDK_VERSION } else { '1.620.2' }),
    [string]$SdlVersion = $(if ($env:SDL3_VERSION) { $env:SDL3_VERSION } else { '3.4.22' }),
    [string]$DxcUrl = $(if ($env:DXC_URL) { $env:DXC_URL } else { 'https://github.com/microsoft/DirectXShaderCompiler/releases/download/v1.8.2502/dxc_2025_02_20.zip' })
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

$pins = @{}
foreach ($line in Get-Content -Encoding UTF8 (Join-Path $root 'packaging\third-party.txt')) {
    if ($line -match '^\s*(#|$)') { continue }
    $f = [regex]::Split($line.Trim(), '\s{2,}|\t')
    if ($f.Count -ne 3 -or $f[2] -notmatch '^[0-9a-f]{64}$') { throw "packaging\third-party.txt: malformed line: $line" }
    $pins["$($f[0])/$($f[1])"] = $f[2]
}
function Get-Pinned([string]$component, [string]$dir, [string]$file) {
    $found = @(Get-ChildItem -LiteralPath $dir -Recurse -File -Filter $file)
    $want = $pins["$component/$file"]
    if (-not $want) { throw "packaging\third-party.txt pins no $component/$file" }
    $match = @($found | Where-Object { (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower() -eq $want })
    if ($match.Count -eq 0) {
        throw "$component/${file}: $($found.Count) found in the download, none with the pinned SHA-256 (packaging\third-party.txt)"
    }
    $match[0].FullName
}

New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$work = Join-Path $OutDir 'download'
New-Item -ItemType Directory -Force $work | Out-Null

# AMD FidelityFX SDK.
if (-not $FidelityFxUrl) { throw 'no FidelityFX SDK source: pass -FidelityFxUrl or set FIDELITYFX_SDK_URL (the repository variable; docs/DEVELOPMENT.md)' }
if ($FidelityFxUrl -notmatch '^https://github\.com/GPUOpen-LibrariesAndSDKs/') { throw "the FidelityFX SDK must come from AMD's GPUOpen GitHub organisation, not $FidelityFxUrl" }
$ffxZip = Join-Path $work 'fidelityfx-sdk.zip'
Invoke-WebRequest -UseBasicParsing -Uri $FidelityFxUrl -OutFile $ffxZip
$ffxRaw = Join-Path $work 'fidelityfx-sdk'
Expand-Archive -LiteralPath $ffxZip -DestinationPath $ffxRaw -Force
$ffx = Join-Path $OutDir 'fidelityfx'
New-Item -ItemType Directory -Force $ffx | Out-Null
foreach ($d in 'amd_fidelityfx_loader_dx12.dll', 'amd_fidelityfx_upscaler_dx12.dll', 'amd_fidelityfx_framegeneration_dx12.dll', 'amd_fidelityfx_denoiser_dx12.dll') {
    Copy-Item (Get-Pinned 'fidelityfx' $ffxRaw $d) (Join-Path $ffx $d)
}
Copy-Item (Get-Pinned 'fidelityfx' $ffxRaw 'license.md') (Join-Path $ffx 'LICENSE-AMD-FidelityFX.md')

# Microsoft D3D12 Agility SDK (a NuGet package is a ZIP).
if ($AgilityVersion -notmatch '^\d+\.\d+\.\d+$') { throw "bad Agility SDK version $AgilityVersion" }
$nupkg = Join-Path $work "microsoft.direct3d.d3d12.$AgilityVersion.zip"
Invoke-WebRequest -UseBasicParsing -Uri "https://www.nuget.org/api/v2/package/Microsoft.Direct3D.D3D12/$AgilityVersion" -OutFile $nupkg
$agility = Join-Path $OutDir 'agility'
Expand-Archive -LiteralPath $nupkg -DestinationPath $agility -Force
[void](Get-Pinned 'agility' (Join-Path $agility 'build\native\bin\x64') 'D3D12Core.dll')
[void](Get-Pinned 'agility' $agility 'LICENSE.txt')

# SDL3 (official win32-x64 release from libsdl-org/SDL).
if ($SdlVersion -notmatch '^\d+\.\d+\.\d+$') { throw "bad SDL3 version $SdlVersion" }
$sdlZip = Join-Path $work "SDL3-$SdlVersion-win32-x64.zip"
Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/libsdl-org/SDL/releases/download/release-$SdlVersion/SDL3-$SdlVersion-win32-x64.zip" -OutFile $sdlZip
$sdlRaw = Join-Path $work 'sdl3'
Expand-Archive -LiteralPath $sdlZip -DestinationPath $sdlRaw -Force
$sdl = Join-Path $OutDir 'sdl3'
New-Item -ItemType Directory -Force $sdl | Out-Null
Copy-Item (Get-Pinned 'sdl3' $sdlRaw 'SDL3.dll') (Join-Path $sdl 'SDL3.dll')
Copy-Item (Get-Pinned 'sdl3' $sdlRaw 'LICENSE.txt') (Join-Path $sdl 'LICENSE.txt')

# Microsoft DirectXShaderCompiler (pinned dxc 1.8.2502 for replacement shaders).
if ($DxcUrl -notmatch '^https://github\.com/microsoft/DirectXShaderCompiler/') {
    throw "DXC must come from Microsoft's DirectXShaderCompiler GitHub repository, not $DxcUrl"
}
$dxcZip = Join-Path $work 'dxc.zip'
Invoke-WebRequest -UseBasicParsing -Uri $DxcUrl -OutFile $dxcZip
$dxcRaw = Join-Path $work 'dxc'
Expand-Archive -LiteralPath $dxcZip -DestinationPath $dxcRaw -Force
$dxc = Join-Path $OutDir 'dxc'
New-Item -ItemType Directory -Force $dxc | Out-Null
$dxcBin = Join-Path $dxcRaw 'bin\x64'
foreach ($f in 'dxc.exe', 'dxcompiler.dll', 'dxil.dll') {
    Copy-Item (Get-Pinned 'dxc' $dxcBin $f) (Join-Path $dxc $f)
}
Copy-Item (Get-Pinned 'dxc' $dxcRaw 'LICENSE-LLVM.txt') (Join-Path $dxc 'LICENSE-DXC.txt')
$dxcExe = Join-Path $dxc 'dxc.exe'

Remove-Item -Recurse -Force $work
"fidelityfx_dir=$ffx"
"agility_dir=$agility"
"sdl_dir=$sdl"
"dxc_dir=$dxc"
"dxc_exe=$dxcExe"
if ($env:GITHUB_OUTPUT) {
    Add-Content -Encoding utf8 $env:GITHUB_OUTPUT "fidelityfx_dir=$ffx"
    Add-Content -Encoding utf8 $env:GITHUB_OUTPUT "agility_dir=$agility"
    Add-Content -Encoding utf8 $env:GITHUB_OUTPUT "sdl_dir=$sdl"
    Add-Content -Encoding utf8 $env:GITHUB_OUTPUT "dxc_dir=$dxc"
    Add-Content -Encoding utf8 $env:GITHUB_OUTPUT "dxc_exe=$dxcExe"
}
