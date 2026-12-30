# Builds Project ReVIve release packages, the same way on a workstation and in
# GitHub Actions: version, packaging (scripts\package.ps1), checksums and
# validation.
#
#   scripts\build-release.ps1                                   # Release, dev version, run 0
#   scripts\build-release.ps1 -Configuration Both -OutDir out
#   scripts\build-release.ps1 -Configuration Both -RunNumber 42 `
#       -WithFidelityFx -FidelityFxDir <sdk> -WithAgilitySdk -AgilitySdkDir <nuget>
#
# Produces in -OutDir:
#   ReVIve-AMD-<version>.msi                   Release Windows Installer
#   ReVIve-AMD-<version>.zip                   Release (plain release build, portable)
#   ReVIve-AMD-diagnostic-<version>.zip        Diagnostic (--features diagnostics)
#   <artifact>.sha256 for each, and SHA256SUMS.txt over all of them
#   build-summary.txt                          what was built and checked
# The version defaults to dev-YYYY.MM.DD-<run>-<short commit> (UTC date of
# the commit, so a re-run of the same commit gives the same name); a version
# that does not already end in the commit gets -<commit> appended to the ZIP
# name. The runtime embeds the version and commit exactly as package.ps1
# does (VICTORYX_VERSION, VICTORYX_COMMIT; `revive-runtime build-info`).
#
# Validation (any failure stops the build with a non-zero exit code):
#   - the repository passes scripts\check-restricted.ps1 (denylist);
#   - every ZIP holds only what packaging\allowlist.txt allows, and its
#     unpacked content passes check-restricted.ps1 too (no machine paths in
#     the binaries, no restricted text);
#   - every ZIP's MANIFEST.txt checksums match its files.
# Third-party binaries (AMD FidelityFX, Microsoft Agility SDK) go in only
# with -WithFidelityFx / -WithAgilitySdk and their folders: how a build
# obtains them is described in docs/DEVELOPMENT.md. Without them the
# packages are built without them, and THIRD-PARTY-BINARIES.txt says so.
#
# Exit codes: 0 success, 1 a build or validation failure, 2 bad arguments.
[CmdletBinding()]
param(
    [ValidateSet('Release', 'Diagnostic', 'Both')]
    [string]$Configuration = 'Release',
    [string]$OutDir,
    [string]$Version,
    # The CI run number; 0 for a local build.
    [int]$RunNumber = 0,
    [switch]$WithFidelityFx,
    [string]$FidelityFxDir = $env:VICTORYX_FIDELITYFX_DIR,
    # The AMD FidelityFX SDK release the DLLs came from, for the manifest
    # (package.ps1 -SdkRelease; default: from the folder's name).
    [string]$FidelityFxRelease = $env:FIDELITYFX_SDK_RELEASE,
    [switch]$WithAgilitySdk,
    [string]$AgilitySdkDir = $env:VICTORYX_AGILITY_SDK,
    # ReVIve's compiled replacement shaders (package.ps1 -ShaderReplaceDir).
    [string]$ShaderReplaceDir = $env:VICTORYX_SHADER_REPLACE,
    # The Diagnostic package's own (default: -ShaderReplaceDir): a folder the diagnostics build
    # compiled (rt-counts.txt 'diagnostics'), whose replacements keep the ray-tracing counters
    # its report reads. A release folder works there too; the report then says it lacks them.
    [string]$DiagnosticShaderReplaceDir = $env:VICTORYX_SHADER_REPLACE_DIAGNOSTIC,
    # Microsoft's Visual C++ runtime DLLs beside revive-runtime.exe (package.ps1 -WithMsvcRuntime).
    [switch]$WithMsvcRuntime,
    # SDL3's gamepad library beside revive-runtime.exe (package.ps1 -WithSdl).
    [switch]$WithSdl,
    [string]$SdlDir = $env:VICTORYX_SDL_DIR,
    # Microsoft's DirectXShaderCompiler beside revive-runtime.exe (package.ps1 -WithDxc).
    [switch]$WithDxc,
    [string]$DxcDir = $env:VICTORYX_DXC_DIR,
    # Require the notice files (NOTICE, CREDITS.md, THIRD_PARTY_NOTICES.md) at
    # the repository root: for builds that publish.
    [switch]$RequireNotices,
    # Pass to check-restricted.ps1: fail when the private name rules were not
    # supplied (RESTRICTED_PATTERNS / RESTRICTED_TOKEN_SHA256).
    [switch]$RequirePrivateRules,
    # Report-only for the repository denylist scan (local trials on a tree
    # that is not clean yet). Never used by the workflows; the summary and
    # the console say so loudly. Package validation is never report-only.
    [switch]$RepositoryScanReportOnly,
    # Package what the last build left (package.ps1 -NoBuild).
    [switch]$NoBuild,
    # Only validate these existing ZIPs (allowlist, MANIFEST, content scan)
    # and exit: for artifacts handed from one job to another. The third-party
    # switches say what they are expected to hold.
    [string[]]$Validate
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
$started = [Diagnostics.Stopwatch]::StartNew()
$summary = New-Object System.Collections.Generic.List[string]

function Fail([string]$why, [int]$code = 1) {
    Write-Host "build-release: FAILED: $why" -ForegroundColor Red
    if ($OutDir -and (Test-Path $OutDir)) {
        $summary.Add("FAILED: $why")
        Set-Content -Encoding utf8 (Join-Path $OutDir 'build-summary.txt') $summary
    }
    exit $code
}
function Step([string]$what) { Write-Host "== $what" -ForegroundColor Cyan; $summary.Add($what) }

if (-not (Get-Command git -ErrorAction SilentlyContinue)) { Fail 'git is not on PATH' 2 }
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { Fail 'cargo is not on PATH' 2 }
# Validating existing packages needs no SDK folders: the switches then only say what a package is expected to carry.
if (-not $Validate -and $WithFidelityFx -and -not $FidelityFxDir) { Fail '-WithFidelityFx needs -FidelityFxDir (or VICTORYX_FIDELITYFX_DIR)' 2 }
if (-not $Validate -and $WithAgilitySdk -and -not $AgilitySdkDir) { Fail '-WithAgilitySdk needs -AgilitySdkDir (or VICTORYX_AGILITY_SDK)' 2 }
if (-not $Validate -and $WithSdl -and -not $SdlDir) { Fail '-WithSdl needs -SdlDir (or VICTORYX_SDL_DIR)' 2 }
if (-not $Validate -and $WithDxc -and -not $DxcDir) { Fail '-WithDxc needs -DxcDir (or VICTORYX_DXC_DIR)' 2 }
if ($RunNumber -lt 0) { Fail '-RunNumber must be 0 or more' 2 }

$commit = (git rev-parse --short HEAD).Trim()
if ($LASTEXITCODE -ne 0) { Fail 'not a git checkout' 2 }
if (-not $Version) {
    # The commit's own date (UTC): stable across re-runs of the same commit.
    $date = [DateTimeOffset]::FromUnixTimeSeconds([int64](git show -s --format=%ct HEAD)).UtcDateTime.ToString('yyyy.MM.dd')
    $Version = "dev-$date-$RunNumber-$commit"
}
if ($Version -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]*$') { Fail "version '$Version' may hold only letters, digits, '.', '_' and '-'" 2 }
$stem = if ($Version.EndsWith("-$commit")) { $Version } else { "$Version-$commit" }
if (-not $OutDir) { $OutDir = Join-Path $root 'out\release' }
New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$summary.Add("Project ReVIve build-release $Version (commit $(git rev-parse HEAD))")
$summary.Add("configuration $Configuration; started $([DateTime]::UtcNow.ToString('s'))Z")

$check = Join-Path $PSScriptRoot 'check-restricted.ps1'
$checkArgs = @()
if ($RequirePrivateRules) { $checkArgs += '-RequirePrivate' }

if (-not $Validate) {
    Step 'Repository denylist scan (scripts\check-restricted.ps1)'
    & powershell -NoProfile -ExecutionPolicy Bypass -File $check @checkArgs
    $code = $LASTEXITCODE
} else { $code = 0 }
if ($code -eq 2) { Fail 'the restricted-content check could not run' }
if ($code -ne 0) {
    if ($RepositoryScanReportOnly) {
        Write-Host 'build-release: the repository FAILS the restricted-content check; continuing only because -RepositoryScanReportOnly was given. These packages must not be published.' -ForegroundColor Yellow
        $summary.Add('REPOSITORY SCAN FAILED (report-only run): NOT FOR PUBLICATION')
    } else {
        Fail 'the repository holds restricted material (see the list above)'
    }
}

if ($RequireNotices) {
    $missing = @('NOTICE', 'CREDITS.md', 'THIRD_PARTY_NOTICES.md') | Where-Object { -not (Test-Path (Join-Path $root $_)) }
    if ($missing) { Fail "missing notice files at the repository root: $($missing -join ', ')" }
}

# The allowlist: exact relative paths, or "re:" followed by a regex for the
# whole relative path; "#" comments. Paths inside the package folder, with
# forward slashes.
$allowFile = Join-Path $root 'packaging\allowlist.txt'
if (-not (Test-Path $allowFile)) { Fail "no $allowFile" }
$exact = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
$patterns = @()
foreach ($line in Get-Content -Encoding UTF8 $allowFile) {
    $t = $line.Trim()
    if (-not $t -or $t.StartsWith('#')) { continue }
    if ($t.StartsWith('re:')) { $patterns += [regex]::new('^(?:' + $t.Substring(3) + ')$', 'IgnoreCase') }
    else { [void]$exact.Add($t) }
}

Add-Type -AssemblyName System.IO.Compression.FileSystem
function Test-Package([string]$zip, [bool]$expectFfx, [bool]$expectAgility, [bool]$expectMsvc, [bool]$expectSdl, [bool]$expectShaders, [bool]$expectDxc = $false) {
    $name = [IO.Path]::GetFileNameWithoutExtension($zip)
    $bad = @()
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        foreach ($e in $archive.Entries) {
            $full = $e.FullName
            if ($full.Contains('\')) { $bad += "$full (a backslash in the entry name)"; continue }
            if ($full.EndsWith('/')) { continue }
            $parts = $full.Split('/', 2)
            if ($parts.Count -ne 2 -or $parts[0] -ne $name) { $bad += "$full (outside the package folder $name/)"; continue }
            $rel = $parts[1]
            if ($exact.Contains($rel)) { continue }
            if ($patterns | Where-Object { $_.IsMatch($rel) }) { continue }
            $bad += $rel
        }
    } finally { $archive.Dispose() }
    if ($bad) { Fail "$([IO.Path]::GetFileName($zip)) holds files packaging\allowlist.txt does not allow: $($bad -join ', ')" }
    # Unpacked: what the package says it holds, and the content scan.
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("revive-validate-" + [Guid]::NewGuid().ToString('N'))
    try {
        [IO.Compression.ZipFile]::ExtractToDirectory($zip, $tmp)
        $dir = Join-Path $tmp $name
        foreach ($must in 'revive-runtime.exe', 'revive.exe', 'LICENSE.txt', 'READ-ME-FIRST.txt', 'MANIFEST.txt', 'THIRD-PARTY-BINARIES.txt', "source-$commit.zip") {
            if (-not (Test-Path (Join-Path $dir $must))) { Fail "$([IO.Path]::GetFileName($zip)) lacks $must" }
        }
        if ($expectFfx -ne (Test-Path (Join-Path $dir 'fidelityfx'))) { Fail "$([IO.Path]::GetFileName($zip)): FidelityFX DLLs present=$(-not $expectFfx), asked=$expectFfx" }
        if ($expectAgility -ne (Test-Path (Join-Path $dir 'D3D12'))) { Fail "$([IO.Path]::GetFileName($zip)): Agility SDK present=$(-not $expectAgility), asked=$expectAgility" }
        if ($expectMsvc -ne (Test-Path (Join-Path $dir 'vcruntime140.dll'))) { Fail "$([IO.Path]::GetFileName($zip)): MSVC runtime present=$(-not $expectMsvc), asked=$expectMsvc" }
        if ($expectSdl -ne (Test-Path (Join-Path $dir 'SDL3.dll'))) { Fail "$([IO.Path]::GetFileName($zip)): SDL3.dll present=$(-not $expectSdl), asked=$expectSdl" }
        if ($expectShaders -ne (Test-Path (Join-Path $dir 'shader-replace'))) { Fail "$([IO.Path]::GetFileName($zip)): shader-replace present=$(-not $expectShaders), asked=$expectShaders" }
        foreach ($dxcFile in 'dxc.exe', 'dxcompiler.dll', 'dxil.dll', 'LICENSE-DXC.txt') {
            if ($expectDxc -ne (Test-Path (Join-Path $dir $dxcFile))) {
                Fail "$([IO.Path]::GetFileName($zip)): $dxcFile present=$(-not $expectDxc), asked=$expectDxc"
            }
        }
        if ($expectFfx -and -not (Test-Path (Join-Path $dir 'fidelityfx\LICENSE-AMD-FidelityFX.md'))) { Fail 'the FidelityFX DLLs ship without their licence' }
        if ($expectAgility -and -not (Test-Path (Join-Path $dir 'D3D12\LICENSE-Microsoft-D3D12-Agility-SDK.txt'))) { Fail 'the Agility SDK ships without its licence' }
        if ($expectSdl -and -not (Test-Path (Join-Path $dir 'LICENSE-SDL3.txt'))) { Fail 'SDL3.dll ships without LICENSE-SDL3.txt' }
        # MANIFEST.txt's checksums against the files.
        $listed = 0
        foreach ($l in Get-Content -Encoding UTF8 (Join-Path $dir 'MANIFEST.txt')) {
            if ($l -notmatch '^([0-9a-f]{64})  (.+)$') { continue }
            $listed++
            $f = Join-Path $dir $Matches[2]
            if (-not (Test-Path $f)) { Fail "MANIFEST.txt lists $($Matches[2]), which is not in the package" }
            if ((Get-FileHash $f -Algorithm SHA256).Hash.ToLower() -ne $Matches[1]) { Fail "MANIFEST.txt's checksum of $($Matches[2]) does not match" }
        }
        if ($listed -eq 0) { Fail 'MANIFEST.txt lists no checksums' }
        # And every file the package holds is listed (MANIFEST.txt itself aside).
        $names = @(Get-Content -Encoding UTF8 (Join-Path $dir 'MANIFEST.txt') | Where-Object { $_ -match '^[0-9a-f]{64}  ' } | ForEach-Object { $_.Substring(66) })
        foreach ($f in Get-ChildItem $dir -Recurse -File) {
            $rel = $f.FullName.Substring((Get-Item $dir).FullName.Length + 1)
            if ($rel -ne 'MANIFEST.txt' -and $names -notcontains $rel) { Fail "$([IO.Path]::GetFileName($zip)) holds $rel, which MANIFEST.txt does not list" }
        }
        & powershell -NoProfile -ExecutionPolicy Bypass -File $check -Path $dir @checkArgs
        $code = $LASTEXITCODE
        if ($code -ne 0) { Fail "$([IO.Path]::GetFileName($zip)): the package content fails the restricted-content check (exit $code)" }
    } finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }
    $summary.Add("validated $([IO.Path]::GetFileName($zip)): allowlist, MANIFEST checksums, restricted-content scan")
}

$expectShaders = [bool]($ShaderReplaceDir -or $WithFidelityFx -or $WithAgilitySdk -or $WithMsvcRuntime)
if ($Validate) {
    foreach ($z in $Validate) {
        if (-not (Test-Path $z)) { Fail "no $z" 2 }
        $zc = [regex]::Match([IO.Path]::GetFileNameWithoutExtension($z), '-([0-9a-f]{7,12})$')
        if ($zc.Success) { $commit = $zc.Groups[1].Value }
        Step "Validate $(Split-Path $z -Leaf)"
        Test-Package (Resolve-Path $z).Path ([bool]$WithFidelityFx) ([bool]$WithAgilitySdk) ([bool]$WithMsvcRuntime) ([bool]$WithSdl) $expectShaders ([bool]$WithDxc)
    }
    $summary | ForEach-Object { $_ }
    exit 0
}

$configs = if ($Configuration -eq 'Both') { @('Release', 'Diagnostic') } else { @($Configuration) }
$zips = @()
$launcherBuilt = $false
foreach ($c in $configs) {
    $name = if ($c -eq 'Diagnostic') { "ReVIve-AMD-diagnostic-$stem" } else { "ReVIve-AMD-$stem" }
    $zip = Join-Path $OutDir "$name.zip"
    $msi = Join-Path $OutDir "$name.msi"
    if ((Test-Path $zip) -or (Test-Path $msi) -or (Test-Path (Join-Path $OutDir $name))) { Fail "$zip (or its folder/installer) exists already: use an empty -OutDir" }
    Step "Package $c as $name (scripts\package.ps1)"
    $pkg = @{ Version = $Version; Name = $name; OutDir = $OutDir }
    if ($c -eq 'Diagnostic') {
        $pkg.Diagnostic = $true
        # Only the Release build ships a .msi installer so the launcher updater never picks a diagnostic build.
        $pkg.NoMsi = $true
        if ($launcherBuilt) { $pkg.SkipLauncherBuild = $true }
    }
    if ($WithFidelityFx) { $pkg.WithFidelityFx = $true; $pkg.FidelityFxDir = $FidelityFxDir }
    if ($WithFidelityFx -and $FidelityFxRelease) { $pkg.SdkRelease = $FidelityFxRelease }
    if ($WithAgilitySdk) { $pkg.WithAgilitySdk = $true; $pkg.AgilitySdkDir = $AgilitySdkDir }
    if ($NoBuild) { $pkg.NoBuild = $true }
    $shaders = if ($c -eq 'Diagnostic' -and $DiagnosticShaderReplaceDir) { $DiagnosticShaderReplaceDir } else { $ShaderReplaceDir }
    if ($shaders) { $pkg.ShaderReplaceDir = $shaders }
    if ($WithMsvcRuntime) { $pkg.WithMsvcRuntime = $true }
    if ($WithSdl) { $pkg.WithSdl = $true; $pkg.SdlDir = $SdlDir }
    if ($WithDxc) { $pkg.WithDxc = $true; $pkg.DxcDir = $DxcDir }
    # Its own process: package.ps1 stops on the first error with 'Stop'.
    $argList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $PSScriptRoot 'package.ps1'))
    foreach ($k in $pkg.Keys) {
        if ($pkg[$k] -is [bool]) { $argList += "-$k" } else { $argList += "-$k"; $argList += $pkg[$k] }
    }
    & powershell @argList
    if ($LASTEXITCODE -ne 0) { Fail "packaging $c failed (scripts\package.ps1 exit $LASTEXITCODE)" }
    if (-not $NoBuild) { $launcherBuilt = $true }
    if (-not (Test-Path $zip)) { Fail "packaging $c left no $zip" }
    # The unzipped folder package.ps1 leaves beside the ZIP is not a release artifact.
    Remove-Item -Recurse -Force (Join-Path $OutDir $name)
    Step "Validate $name.zip"
    Test-Package $zip ([bool]$WithFidelityFx) ([bool]$WithAgilitySdk) ([bool]$WithMsvcRuntime) ([bool]$WithSdl) $expectShaders ([bool]$WithDxc)
    $sha = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
    Set-Content -Encoding ascii "$zip.sha256" "$sha  $name.zip"
    $zips += [pscustomobject]@{ Name = "$name.zip"; Sha = $sha; Bytes = (Get-Item $zip).Length }
    if ($c -eq 'Release') {
        if (-not (Test-Path $msi)) { Fail "packaging $c left no $msi" }
        $msiSha = (Get-FileHash $msi -Algorithm SHA256).Hash.ToLower()
        Set-Content -Encoding ascii "$msi.sha256" "$msiSha  $name.msi"
        $zips += [pscustomobject]@{ Name = "$name.msi"; Sha = $msiSha; Bytes = (Get-Item $msi).Length }
    }
}

Set-Content -Encoding ascii (Join-Path $OutDir 'SHA256SUMS.txt') ($zips | ForEach-Object { "$($_.Sha)  $($_.Name)" })
foreach ($z in $zips) { $summary.Add(('{0}  {1}  {2:N1} MB' -f $z.Sha, $z.Name, ($z.Bytes / 1MB))) }
$summary.Add(('took {0:N0} s' -f $started.Elapsed.TotalSeconds))
Set-Content -Encoding utf8 (Join-Path $OutDir 'build-summary.txt') $summary
# For a workflow: the version and the files, as step outputs.
if ($env:GITHUB_OUTPUT) {
    Add-Content -Encoding utf8 $env:GITHUB_OUTPUT "version=$Version"
    Add-Content -Encoding utf8 $env:GITHUB_OUTPUT "commit=$commit"
}
$summary | ForEach-Object { $_ }
exit 0
