<#
.SYNOPSIS
  Scripted A/B harness for the TEQUILA port: micro-benchmarks and offline shader translation.

.DESCRIPTION
  -Suite micro      Runs `cargo test -p <crate> --lib <test> -- --ignored --nocapture` once per
                    -Tests entry (`crate::test_name`), -Runs times each, and collects the
                    `BENCH <label> <value> <unit>` lines the bench tests print. Reports median and
                    p95 (nearest rank) per label.
  -Suite translate  Builds `victory` in a base worktree (-BaseRef) and in the current tree, then
                    for VICTORYX_HOST_MAX_WAVE 32 and 64 runs
                    `revive-runtime translate --jobs 8 <GamePath>` -Runs times. Reports wall-time
                    median and total emitted DXIL bytes, base vs head. -CountOps adds a
                    case-sensitive substring count per op name over all dumped files (of the
                    binary containers: it counts declarations, not calls; empty entries are
                    skipped).
                    -Disasm <path to dxc.exe> disassembles (`dxc -dumpbin`) a sample of
                    -DisasmSample dumped files per wave (-DisasmSample only has an effect with
                    -Disasm), the same file names in base and head (the names both trees dumped,
                    sorted, spread evenly), and counts the lines that call
                    `@dx.op.rawBufferLoad` and the components those calls load (their masks'
                    bits: a component is 32 bits for the i32/f32 loads the translator emits).
                    -Disasm wants a path to the dxc.exe file (a full path is best; a relative one
                    is resolved against the current directory, a bare name is NOT looked up on
                    PATH). The script throws when no file name is common to both trees, or when
                    dxc fails on more than half of a tree's sample (naming the last failing exit
                    code).

  Base worktree (translate): one per base commit and per repository, at
  $env:TEMP\revive-bench-base-<base sha, 12 chars>-<hash of the repository's git dir>. A lock file
  beside it (<worktree>.lock, held open for the run) keeps two runs from using it at once. A
  worktree that is already there is reused only when it belongs to this repository (same git
  common dir), is at the base commit and `git status --porcelain` is empty; otherwise the script
  throws. It is left in place after the run (the next run with the same base reuses its build);
  -RemoveBase removes it at the end, or by hand:
      git -C <repo> worktree remove --force <path>

  Target directories: the head tree builds into CARGO_TARGET_DIR when that is set (relative to
  runtime\), else into what `cargo metadata` reports for it; the base tree builds into its own
  directory (CARGO_TARGET_DIR + "-bench-base-<sha>" when set), so base and head never share an
  exe. The script throws if both would resolve to the same directory.
  The replacement shaders build.rs compiles into <tree>\runtime\target\shader-replace are handed
  to each exe through VICTORYX_SHADER_REPLACE (unless the caller has set that variable).

  Numbers from this script are NOT gameplay numbers. Evidence classes:
  "synthetic micro-benchmark" (micro) and "offline translate" (translate).
  Only -Profile release (Fat LTO) numbers are definitive.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts/bench-tequila-port.ps1 `
    -Suite micro -Tests "vx-gpu::changed_runs_avx2_vs_avx512_bench" -Runs 5
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][ValidateSet('micro', 'translate')][string]$Suite,
    [string[]]$Tests = @(),
    [int]$Runs = 5,
    [string]$GamePath = '',
    [string]$BaseRef = 'main',
    [string]$Out = '',
    [string]$Profile = 'release',
    [string[]]$CountOps = @(),
    [string]$Disasm = '',
    [int]$DisasmSample = 200,
    [switch]$RemoveBase
)

$ErrorActionPreference = 'Stop'
if ($Runs -lt 1) { throw '-Runs must be at least 1.' }
if ($Disasm -ne '') {
    if (-not (Test-Path -LiteralPath $Disasm -PathType Leaf)) { throw "-Disasm '$Disasm' is not a file." }
    # (The full path: a relative one would be looked up on PATH by the call operator.)
    $Disasm = (Resolve-Path -LiteralPath $Disasm).ProviderPath
}
elseif ($PSBoundParameters.ContainsKey('DisasmSample')) {
    Write-Warning '-DisasmSample has no effect without -Disasm <path to dxc.exe>.'
}
if ($DisasmSample -lt 1) { throw '-DisasmSample must be at least 1.' }
# An empty op name would match at every position and never advance the scan.
$CountOps = @($CountOps | Where-Object { -not [string]::IsNullOrEmpty($_) })

$repo = (& git -C $PSScriptRoot rev-parse --show-toplevel).Trim()
$runtimeDir = Join-Path $repo 'runtime'
$headSha = (& git -C $repo rev-parse --short HEAD).Trim()
# The head label says so when the working tree differs from that commit (modified, staged or
# untracked files): the numbers are then not the commit's.
$headLabel = $headSha
if (@(& git -C $repo status --porcelain).Count -gt 0) { $headLabel = "$headSha+dirty" }

# The cargo profile directory under the target directory: `dev` and `test` build into debug,
# `bench` into release, any other profile into the directory of its own name.
function Get-ProfileDir {
    switch ($Profile) {
        'dev' { return 'debug' }
        'test' { return 'debug' }
        'bench' { return 'release' }
        default { return $Profile }
    }
}

function Get-ProfileArgs {
    if ($Profile -eq 'release') { return @('--release') }
    return @('--profile', $Profile)
}

function Get-Median([double[]]$v) {
    $s = @($v | Sort-Object)
    $n = $s.Count
    if ($n -eq 0) { return [double]::NaN }
    if ($n % 2 -eq 1) { return $s[($n - 1) / 2] }
    return ($s[$n / 2 - 1] + $s[$n / 2]) / 2
}

# Nearest rank: the smallest value with at least 95 % of the samples at or below it.
function Get-P95([double[]]$v) {
    $s = @($v | Sort-Object)
    $n = $s.Count
    if ($n -eq 0) { return [double]::NaN }
    $rank = [int][math]::Ceiling(0.95 * $n)
    if ($rank -lt 1) { $rank = 1 }
    return $s[$rank - 1]
}

function Format-Num([double]$x) {
    return $x.ToString('0.###', [System.Globalization.CultureInfo]::InvariantCulture)
}

function Get-Header([string]$evidence) {
    $cpu = (Get-CimInstance Win32_Processor | Select-Object -First 1).Name.Trim()
    $gpu = (@(Get-CimInstance Win32_VideoController | ForEach-Object { $_.Name }) -join ', ')
    $line = "Evidence class: $evidence | CPU: $cpu | GPU: $gpu | profile: $Profile | runs: $Runs | head: $headLabel"
    if ($Profile -ne 'release') {
        $line += "`n`nWARNING: profile '$Profile' is not the release profile; these numbers are not definitive."
    }
    return $line
}

function Write-Report([string]$text) {
    Write-Output $text
    if ($Out -ne '') {
        Set-Content -LiteralPath $Out -Value $text -Encoding UTF8
        Write-Output "`n(written to $Out)"
    }
}

# ---------------------------------------------------------------------------------------------
function Invoke-Micro {
    if ($Tests.Count -eq 0) { throw '-Suite micro needs -Tests "crate::test_name" [...]' }
    $samples = [ordered]@{}   # label -> @{ unit; values }
    foreach ($entry in $Tests) {
        $idx = $entry.IndexOf('::')
        if ($idx -lt 1 -or $idx -ge $entry.Length - 2) { throw "Bad -Tests entry '$entry' (want crate::test_name)." }
        $crate = $entry.Substring(0, $idx)
        $test = $entry.Substring($idx + 2)
        Push-Location $runtimeDir
        try {
            for ($i = 1; $i -le $Runs; $i++) {
                Write-Host "[micro] $entry run $i/$Runs"
                $args2 = @('test') + (Get-ProfileArgs) + @('-p', $crate, '--lib', $test, '--', '--ignored', '--nocapture')
                $prev = $ErrorActionPreference
                $ErrorActionPreference = 'Continue'
                $lines = & cargo @args2 2>&1 | ForEach-Object { "$_" }
                $code = $LASTEXITCODE
                $ErrorActionPreference = $prev
                if ($code -ne 0) {
                    $lines | Select-Object -Last 40 | ForEach-Object { Write-Host $_ }
                    throw "cargo test failed for $entry (exit $code)."
                }
                foreach ($l in $lines) {
                    if ($l -match '^\s*BENCH\s+(\S+)\s+(\S+)\s+(\S+)\s*$') {
                        $label = $Matches[1]; $val = 0.0
                        if (-not [double]::TryParse($Matches[2], [System.Globalization.NumberStyles]::Float,
                                [System.Globalization.CultureInfo]::InvariantCulture, [ref]$val)) { continue }
                        if (-not $samples.Contains($label)) { $samples[$label] = @{ unit = $Matches[3]; values = New-Object System.Collections.Generic.List[double] } }
                        $samples[$label].values.Add($val)
                    }
                }
            }
        }
        finally { Pop-Location }
    }

    $sb = New-Object System.Text.StringBuilder
    [void]$sb.AppendLine((Get-Header 'synthetic micro-benchmark'))
    [void]$sb.AppendLine()
    if ($samples.Count -eq 0) {
        [void]$sb.AppendLine('no BENCH lines')
    }
    else {
        [void]$sb.AppendLine('| label | unit | samples | median | p95 |')
        [void]$sb.AppendLine('|---|---|---|---|---|')
        foreach ($label in $samples.Keys) {
            $v = $samples[$label].values.ToArray()
            [void]$sb.AppendLine("| $label | $($samples[$label].unit) | $($v.Count) | $(Format-Num (Get-Median $v)) | $(Format-Num (Get-P95 $v)) |")
        }
    }
    Write-Report $sb.ToString().TrimEnd()
}

# ---------------------------------------------------------------------------------------------
# The target directory a tree builds into. With CARGO_TARGET_DIR set (relative paths are
# relative to runtime\, where cargo runs): the head tree uses it, the base tree a sibling of
# its own (suffixed with the base sha), so the two never share an exe. Without it: what
# `cargo metadata` reports for the tree (its own runtime\target unless a cargo config says
# otherwise).
function Get-TargetDir([string]$tree, [string]$baseSuffix) {
    $fromEnv = $env:CARGO_TARGET_DIR
    if (-not [string]::IsNullOrEmpty($fromEnv)) {
        $rooted = if ([System.IO.Path]::IsPathRooted($fromEnv)) { $fromEnv } else { Join-Path $runtimeDir $fromEnv }
        $full = [System.IO.Path]::GetFullPath($rooted)
        if ($baseSuffix -ne '') { $full = $full.TrimEnd('\') + "-bench-base-$baseSuffix" }
        return $full
    }
    $manifest = Join-Path $tree 'runtime\Cargo.toml'
    Push-Location (Join-Path $tree 'runtime')
    try {
        $json = cmd /c "cargo metadata --format-version 1 --no-deps --manifest-path `"$manifest`" 2>nul"
        if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed for $tree (exit $LASTEXITCODE)." }
    }
    finally { Pop-Location }
    $meta = ($json -join "`n") | ConvertFrom-Json
    if (-not $meta.target_directory) { throw "cargo metadata gave no target directory for $tree." }
    return [System.IO.Path]::GetFullPath([string]$meta.target_directory)
}

function Build-Victory([string]$tree, [string]$targetDir) {
    Write-Host "[translate] building victory ($Profile) in $tree (target dir $targetDir)"
    Push-Location (Join-Path $tree 'runtime')
    try {
        $prev = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        & cargo build @(Get-ProfileArgs) -p victory --target-dir $targetDir 2>&1 | ForEach-Object { Write-Host "$_" }
        $code = $LASTEXITCODE
        $ErrorActionPreference = $prev
        if ($code -ne 0) { throw "cargo build failed in $tree (exit $code)." }
    }
    finally { Pop-Location }
    $exe = Join-Path $targetDir "$(Get-ProfileDir)\revive-runtime.exe"
    if (-not (Test-Path -LiteralPath $exe)) { throw "Built binary not found: $exe" }
    return $exe
}

# Runs a native command with stderr discarded; Stop would turn any stderr line into a
# terminating error in Windows PowerShell 5.1. Returns the exit code.
function Invoke-Quiet([string]$exe, [string[]]$exeArgs) {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $exe @exeArgs 2>&1 | Out-Null
        return $LASTEXITCODE
    }
    finally { $ErrorActionPreference = $prev }
}

# The file names both dump directories hold, sorted (ordinal), at most $count of them spread
# evenly (index floor(k * n / count)); and how many names only one of the two holds.
function Get-DisasmSample([string]$baseDump, [string]$headDump, [int]$count) {
    $headNames = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::Ordinal)
    foreach ($f in @(Get-ChildItem -LiteralPath $headDump -File -Filter '*.dxil')) { [void]$headNames.Add($f.Name) }
    $both = New-Object 'System.Collections.Generic.List[string]'
    $onlyBase = 0
    foreach ($f in @(Get-ChildItem -LiteralPath $baseDump -File -Filter '*.dxil')) {
        if ($headNames.Contains($f.Name)) { $both.Add($f.Name) } else { $onlyBase++ }
    }
    $names = $both.ToArray()
    [Array]::Sort($names, [StringComparer]::Ordinal)
    $n = $names.Count
    $take = [math]::Min($count, $n)
    $out = New-Object 'System.Collections.Generic.List[string]'
    for ($k = 0; $k -lt $take; $k++) { $out.Add($names[[int][math]::Floor([double]$k * $n / $take)]) }
    return @{ names = $out.ToArray(); onlyBase = $onlyBase; onlyHead = $headNames.Count - $n }
}

# `dxc -dumpbin` of each sampled file: the lines that call `@dx.op.rawBufferLoad`, the
# components they load (the bits of each call's mask, its `i8` argument) and the files dxc
# could not read. Throws when dxc fails on more than half of the sample (all of it included).
function Measure-RawLoads([string]$dump, [string[]]$names, [int]$wave) {
    $calls = 0; $components = 0; $failed = 0; $lastFailCode = $null
    foreach ($name in $names) {
        $prev = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        # (A call that does not start leaves $LASTEXITCODE as it was: $null is a failure.)
        $global:LASTEXITCODE = $null
        $lines = @()
        try {
            $lines = & $Disasm -dumpbin (Join-Path $dump $name) 2>$null
            $code = $LASTEXITCODE
        }
        catch { $code = $null }
        finally { $ErrorActionPreference = $prev }
        if ($null -eq $code -or $code -ne 0) { $failed++; $lastFailCode = $code; continue }
        foreach ($l in $lines) {
            $t = "$l"
            if ($t.Contains('call ') -and $t.Contains('@dx.op.rawBufferLoad')) {
                $calls++
                if ($t -match ',\s*i8\s+(-?\d+),\s*i32\s+-?\d+\)') {
                    $mask = [int]$Matches[1] -band 0xF
                    for ($b = 0; $b -lt 4; $b++) { if (($mask -shr $b) -band 1) { $components++ } }
                }
            }
        }
    }
    if ($names.Count -gt 0 -and $failed * 2 -gt $names.Count) {
        $shown = if ($null -eq $lastFailCode) { 'none (dxc did not start)' } else { "$lastFailCode" }
        throw "dxc -dumpbin failed on $failed of $($names.Count) sampled file(s) in $dump (wave $wave); last failing exit code: $shown; dxc: $Disasm"
    }
    return @{ calls = $calls; components = $components; failed = $failed; files = $names.Count }
}

function Measure-Translate([string]$exe, [int]$wave, [string]$game, [string]$tree, [string]$shaders) {
    $env:VICTORYX_HOST_MAX_WAVE = "$wave"
    # build.rs compiles the replacement shaders into <tree>\runtime\target\shader-replace whatever
    # the target directory is; the exe looks for them beside its own target directory, so name
    # them for it (unless the caller chose VICTORYX_SHADER_REPLACE, 0/off included).
    if ($null -eq $script:callerShaderReplace -and $shaders -ne '' -and (Test-Path -LiteralPath $shaders)) {
        $env:VICTORYX_SHADER_REPLACE = $shaders
    }
    $env:VICTORYX_EMIT_DUMP = $null
    Remove-Item Env:VICTORYX_EMIT_DUMP -ErrorAction SilentlyContinue
    $times = New-Object System.Collections.Generic.List[double]
    for ($i = 1; $i -le $Runs; $i++) {
        $code = 0
        $t = Measure-Command { $code = Invoke-Quiet $exe @('translate', '--jobs', '8', $game) }
        if ($code -ne 0) { throw "translate failed (exit $code) for $tree tree, wave $wave, timed run $i." }
        $times.Add($t.TotalSeconds)
    }
    # One more run with the dump on, to count the emitted DXIL.
    $dump = Join-Path ([System.IO.Path]::GetTempPath()) ("revive-bench-dump-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $dump | Out-Null
    $keep = $false
    try {
        $env:VICTORYX_EMIT_DUMP = $dump
        $code = Invoke-Quiet $exe @('translate', '--jobs', '8', '--list', $game)
        if ($code -ne 0) { throw "translate --list failed (exit $code) for $tree tree, wave $wave, dump run." }
        $files = @(Get-ChildItem -Path $dump -File -Filter '*.dxil')
        $bytes = ($files | Measure-Object -Property Length -Sum).Sum
        if ($null -eq $bytes) { $bytes = 0 }
        $ops = @{}
        foreach ($op in $CountOps) {
            $n = 0
            foreach ($f in $files) {
                $text = [System.Text.Encoding]::GetEncoding(28591).GetString([System.IO.File]::ReadAllBytes($f.FullName))
                $pos = 0
                while (($pos = $text.IndexOf($op, $pos, [System.StringComparison]::Ordinal)) -ge 0) { $n++; $pos += $op.Length }
            }
            $ops[$op] = $n
        }
        # (-Disasm: the caller samples both trees' dumps, then removes them.)
        $keep = $Disasm -ne ''
    }
    finally {
        Remove-Item Env:VICTORYX_EMIT_DUMP -ErrorAction SilentlyContinue
        if (-not $keep) { Remove-Item -Recurse -Force -LiteralPath $dump -ErrorAction SilentlyContinue }
    }
    $kept = if ($keep) { $dump } else { '' }
    return @{ median = (Get-Median $times.ToArray()); bytes = [double]$bytes; files = $files.Count; ops = $ops; dump = $kept }
}

function Format-Delta([double]$base, [double]$head) {
    if ($base -eq 0) { return 'n/a' }
    return ((($head - $base) / $base) * 100).ToString('+0.00;-0.00;0.00', [System.Globalization.CultureInfo]::InvariantCulture) + ' %'
}

function Invoke-Translate {
    if ($GamePath -eq '') { throw '-Suite translate needs -GamePath <dir> (an explicit path to translate).' }
    if (-not (Test-Path -LiteralPath $GamePath)) { throw "-GamePath '$GamePath' does not exist." }

    # The base commit, resolved now: the worktree path is per commit, so a run on another base
    # (or from another checkout) never touches this one's tree.
    $baseFull = (& git -C $repo rev-parse --verify --quiet "$BaseRef^{commit}")
    if ($LASTEXITCODE -ne 0 -or -not $baseFull) { throw "-BaseRef '$BaseRef' is not a commit in $repo." }
    $baseFull = "$baseFull".Trim()
    $baseSha = $baseFull.Substring(0, 12)
    $ourCommon = Get-CommonDir $repo
    $repoKey = Get-ShortHash $ourCommon.ToLowerInvariant()
    $baseTree = Join-Path $env:TEMP "revive-bench-base-$baseSha-$repoKey"
    $lockPath = "$baseTree.lock"

    $lock = $null
    try {
        $lock = Open-BenchLock $lockPath $baseTree
        if (Test-Path -LiteralPath (Join-Path $baseTree '.git')) {
            if ((Get-CommonDir $baseTree) -ne $ourCommon) {
                throw "$baseTree belongs to another repository (git dir $(Get-CommonDir $baseTree), not $ourCommon); move or remove it yourself."
            }
            $at = (& git -C $baseTree rev-parse HEAD).Trim()
            if ($at -ne $baseFull) {
                throw "$baseTree is at $at, not at $baseFull; remove it (git -C `"$repo`" worktree remove --force `"$baseTree`")."
            }
            $dirty = @(& git -C $baseTree status --porcelain)
            if ($dirty.Count -gt 0) {
                throw "$baseTree has $($dirty.Count) changed/untracked path(s) (first: $($dirty[0])); an A/B base must be clean. Remove it: git -C `"$repo`" worktree remove --force `"$baseTree`""
            }
            Write-Host "[translate] reusing base worktree $baseTree"
        }
        elseif (Test-Path -LiteralPath $baseTree) {
            throw "$baseTree exists but is not a git worktree; remove it yourself or move it."
        }
        else {
            & git -C $repo worktree add --detach $baseTree $baseFull
            if ($LASTEXITCODE -ne 0) { throw "git worktree add failed for $BaseRef." }
        }
        Invoke-TranslateRuns $baseTree $baseSha
    }
    finally {
        # (-RemoveBase also removes it when the run failed.)
        # (Only while this run holds the lock: another run may be using the tree otherwise.)
        if ($null -eq $lock) { }
        elseif ($RemoveBase -and (Test-Path -LiteralPath $baseTree)) {
            Write-Host "[translate] removing base worktree $baseTree"
            & git -C $repo worktree remove --force $baseTree
            if ($LASTEXITCODE -ne 0) { Write-Warning "git worktree remove failed for $baseTree." }
        }
        elseif (Test-Path -LiteralPath $baseTree) {
            Write-Host "[translate] base worktree kept at $baseTree; remove it with: git -C `"$repo`" worktree remove --force `"$baseTree`""
        }
        if ($null -ne $lock) { $lock.Dispose(); Remove-Item -LiteralPath $lockPath -Force -ErrorAction SilentlyContinue }
    }
}

# The absolute git common dir of a work tree (the same for a repository's main tree and all its
# worktrees), with forward slashes folded to backslashes.
function Get-CommonDir([string]$tree) {
    $d = (& git -C $tree rev-parse --git-common-dir).Trim()
    if (-not [System.IO.Path]::IsPathRooted($d)) { $d = Join-Path $tree $d }
    return [System.IO.Path]::GetFullPath($d).TrimEnd('\')
}

function Get-ShortHash([string]$text) {
    $sha = [System.Security.Cryptography.SHA1]::Create()
    try { $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($text)) }
    finally { $sha.Dispose() }
    return (($bytes | Select-Object -First 4 | ForEach-Object { $_.ToString('x2') }) -join '')
}

# Holds <worktree>.lock open without sharing for the run; a second run for the same base commit
# of the same repository fails here instead of building into the first one's tree.
function Open-BenchLock([string]$lockPath, [string]$baseTree) {
    try {
        return [System.IO.File]::Open($lockPath, [System.IO.FileMode]::OpenOrCreate,
            [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
    }
    catch [System.IO.IOException] {
        throw "another bench run holds $lockPath (it is using $baseTree); wait for it, or delete the lock if no run is active."
    }
}

function Invoke-TranslateRuns([string]$baseTree, [string]$baseSha) {
    $baseTarget = Get-TargetDir $baseTree $baseSha
    $headTarget = Get-TargetDir $repo ''
    if ($baseTarget.TrimEnd('\') -ieq $headTarget.TrimEnd('\')) {
        throw "base and head would both build into $headTarget (a cargo config sets one target directory); the A/B would compare an exe with itself."
    }
    $baseExe = Build-Victory $baseTree $baseTarget
    $headExe = Build-Victory $repo $headTarget

    $sb = New-Object System.Text.StringBuilder
    [void]$sb.AppendLine((Get-Header 'offline translate'))
    [void]$sb.AppendLine()
    [void]$sb.AppendLine("Base: $BaseRef ($baseSha), head: $headLabel. Wall time is the median of $Runs run(s) of translate --jobs 8; DXIL bytes are the summed size of the VICTORYX_EMIT_DUMP files from one --list run.")
    [void]$sb.AppendLine()
    [void]$sb.AppendLine('| wave | metric | base | head | delta |')
    [void]$sb.AppendLine('|---|---|---|---|---|')
    $saved = $env:VICTORYX_HOST_MAX_WAVE
    $savedDump = $env:VICTORYX_EMIT_DUMP
    $script:callerShaderReplace = $env:VICTORYX_SHADER_REPLACE
    try {
        foreach ($wave in 32, 64) {
            $b = Measure-Translate $baseExe $wave $GamePath "base" (Join-Path $baseTree 'runtime\target\shader-replace')
            $h = $null
            try {
                $h = Measure-Translate $headExe $wave $GamePath "head" (Join-Path $repo 'runtime\target\shader-replace')
                if ($Disasm -ne '') {
                    $sample = Get-DisasmSample $b.dump $h.dump $DisasmSample
                    $names = $sample.names
                    Write-Host "[translate] wave ${wave}: $($sample.onlyBase) dumped file name(s) only in base, $($sample.onlyHead) only in head"
                    if ($names.Count -eq 0) { throw "no dumped file name is common to base and head at wave $wave" }
                    Write-Host "[translate] disassembling $($names.Count) file(s) per tree, wave $wave"
                    $rb = Measure-RawLoads $b.dump $names $wave
                    $rh = Measure-RawLoads $h.dump $names $wave
                }
            }
            finally {
                foreach ($d in @($b.dump, $(if ($null -ne $h) { $h.dump } else { '' }))) {
                    if ($d -ne '') { Remove-Item -Recurse -Force -LiteralPath $d -ErrorAction SilentlyContinue }
                }
            }
            [void]$sb.AppendLine("| $wave | wall time median (s) | $(Format-Num $b.median) | $(Format-Num $h.median) | $(Format-Delta $b.median $h.median) |")
            [void]$sb.AppendLine("| $wave | DXIL bytes | $($b.bytes) | $($h.bytes) | $(Format-Delta $b.bytes $h.bytes) |")
            [void]$sb.AppendLine("| $wave | DXIL files | $($b.files) | $($h.files) | $(Format-Delta $b.files $h.files) |")
            foreach ($op in $CountOps) {
                [void]$sb.AppendLine("| $wave | count of '$op' | $($b.ops[$op]) | $($h.ops[$op]) | $(Format-Delta $b.ops[$op] $h.ops[$op]) |")
            }
            if ($Disasm -ne '') {
                $sampleNote = "sample of $($rb.files) file(s)"
                [void]$sb.AppendLine("| $wave | rawBufferLoad calls ($sampleNote) | $($rb.calls) | $($rh.calls) | $(Format-Delta $rb.calls $rh.calls) |")
                [void]$sb.AppendLine("| $wave | rawBufferLoad components ($sampleNote) | $($rb.components) | $($rh.components) | $(Format-Delta $rb.components $rh.components) |")
                [void]$sb.AppendLine("| $wave | files dxc could not read ($sampleNote) | $($rb.failed) | $($rh.failed) | |")
            }
        }
    }
    finally {
        if ($null -eq $saved) { Remove-Item Env:VICTORYX_HOST_MAX_WAVE -ErrorAction SilentlyContinue }
        else { $env:VICTORYX_HOST_MAX_WAVE = $saved }
        # (Measure-Translate clears it for the timed runs and points it at a dump dir for one.)
        if ($null -eq $script:callerShaderReplace) { Remove-Item Env:VICTORYX_SHADER_REPLACE -ErrorAction SilentlyContinue }
        if ($null -eq $savedDump) { Remove-Item Env:VICTORYX_EMIT_DUMP -ErrorAction SilentlyContinue }
        else { $env:VICTORYX_EMIT_DUMP = $savedDump }
    }
    Write-Report $sb.ToString().TrimEnd()
}

if ($Suite -eq 'micro') { Invoke-Micro } else { Invoke-Translate }
