# Requires PowerShell 7. Runs only generated fixtures and no-title runtime commands.
[CmdletBinding()]
param(
    [string]$FidelityFxDir = $env:VICTORYX_FIDELITYFX_DIR,
    [string]$AgilitySdkDir = $env:VICTORYX_AGILITY_SDK,
    [string]$Adapter,
    [string]$PcDxc,
    [string]$ConsoleDxc,
    [switch]$NativeDxr,
    [switch]$Benchmark,
    [ValidateRange(60, 3600)]
    [int]$TimeoutSeconds = 600
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runtime = Join-Path $root 'runtime'
$runId = (Get-Date).ToUniversalTime().ToString('yyyyMMddTHHmmssfffZ') + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
$out = Join-Path $env:LOCALAPPDATA "VictoryX\regressions\$runId"
$build = Join-Path $out 'runtime'
$screens = Join-Path $out 'screens'
$config = Join-Path $out 'victory.toml'
$manifestFile = Join-Path $out 'manifest.json'

function Read-Git([string[]]$Arguments) {
    $result = & git -C $root @Arguments
    if ($LASTEXITCODE -ne 0) { throw "Git failed: $Arguments" }
    return $result
}

$worktrees = Read-Git @('worktree', 'list', '--porcelain')
foreach ($line in $worktrees) {
    if (!$line.StartsWith('worktree ')) { continue }
    $tree = [IO.Path]::GetFullPath($line.Substring(9)).TrimEnd('\', '/') + '\'
    if (($out + '\').StartsWith($tree, [StringComparison]::OrdinalIgnoreCase)) {
        throw "The regression output must be outside all Git worktrees: $out"
    }
}
for ($parent = [IO.DirectoryInfo]::new($out); $null -ne $parent; $parent = $parent.Parent) {
    if ($parent.Exists -and $parent.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
        throw "The regression output cannot go through a reparse point: $($parent.FullName)"
    }
}
New-Item -ItemType Directory -Path $screens, (Join-Path $out 'cache'), (Join-Path $out 'data') -Force | Out-Null
Set-Content -LiteralPath $config -Encoding utf8 -Value "[paths]`ntest_titles = []"

$childEnv = [ordered]@{
    CARGO_NET_OFFLINE = 'true'
    CARGO_TARGET_DIR = Join-Path $runtime 'target'
    VICTORY_CONFIG = $config
    VICTORY_CACHE_DIR = (Join-Path $out 'cache')
    VICTORY_DATA_DIR = (Join-Path $out 'data')
}
if ($Adapter) { $childEnv.VICTORY_D3D12_ADAPTER = $Adapter }
foreach ($compiler in @(
    @{ key = 'VICTORY_PC_DXC'; path = $PcDxc },
    @{ key = 'VICTORY_CONSOLE_DXC'; path = $ConsoleDxc }
)) {
    if (!$compiler.path) { continue }
    if (!(Test-Path -LiteralPath $compiler.path -PathType Leaf)) {
        throw "Cannot find the specified DXC: $($compiler.path)"
    }
    $childEnv[$compiler.key] = (Resolve-Path -LiteralPath $compiler.path).Path
}

$sourceStatus = @(Read-Git @('status', '--porcelain', '--untracked-files=normal'))
$report = [ordered]@{
    revision = Read-Git @('rev-parse', 'HEAD')
    branch = Read-Git @('rev-parse', '--abbrev-ref', 'HEAD')
    source_status = $sourceStatus
    started_utc = [DateTime]::UtcNow.ToString('o')
    scenario = 'Generated fixtures only'
    child_env = $childEnv
    timeout_seconds = $TimeoutSeconds
    build = $null
    steps = [Collections.Generic.List[object]]::new()
    status = 'running'
}

function Write-Manifest {
    $temp = "$manifestFile.tmp"
    $report | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $temp -Encoding utf8
    [IO.File]::Move($temp, $manifestFile, $true)
}

function Invoke-Stage(
    [string]$Name,
    [string]$Executable,
    [string[]]$Arguments,
    [string]$Directory = $runtime,
    [hashtable]$ExtraEnv = @{}
) {
    $stage = [ordered]@{
        name = $Name
        executable = $Executable
        arguments = $Arguments
        directory = $Directory
        environment = $ExtraEnv
        started_utc = [DateTime]::UtcNow.ToString('o')
        stdout = Join-Path $out "$Name.stdout.txt"
        stderr = Join-Path $out "$Name.stderr.txt"
        exit_code = $null
        status = 'running'
    }
    $report.steps.Add($stage)
    Write-Manifest

    $start = [Diagnostics.ProcessStartInfo]::new($Executable)
    $start.WorkingDirectory = $Directory
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($arg in $Arguments) { $start.ArgumentList.Add($arg) }
    foreach ($key in @($start.Environment.Keys)) {
        if ($key -like 'VICTORY_*' -or $key -like 'VICTORYX_*') {
            [void]$start.Environment.Remove($key)
        }
    }
    foreach ($key in $childEnv.Keys) { $start.Environment[$key] = $childEnv[$key] }
    foreach ($key in $ExtraEnv.Keys) { $start.Environment[$key] = $ExtraEnv[$key] }

    $timer = [Diagnostics.Stopwatch]::StartNew()
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $start
    $stdout = [IO.File]::Open($stage.stdout, 'CreateNew', 'Write', 'Read')
    $stderr = [IO.File]::Open($stage.stderr, 'CreateNew', 'Write', 'Read')
    try {
        if (!$process.Start()) { throw "Could not start $Executable" }
        $logs = @(
            $process.StandardOutput.BaseStream.CopyToAsync($stdout),
            $process.StandardError.BaseStream.CopyToAsync($stderr)
        )
        if (!$process.WaitForExit($TimeoutSeconds * 1000)) {
            $stage.status = 'timed-out'
            try { $process.Kill($true) } catch [InvalidOperationException] {
                if (!$process.HasExited) { throw }
            }
            [void]$process.WaitForExit(5000)
        }
        if (![Threading.Tasks.Task]::WaitAll([Threading.Tasks.Task[]]$logs, 5000)) {
            throw 'The process output streams did not close'
        }
        if ($process.HasExited) {
            $stage.exit_code = $process.ExitCode
            if ($stage.status -eq 'running') {
                $stage.status = if ($process.ExitCode -eq 0) {
                    'passed'
                } elseif ($process.ExitCode -lt 0) {
                    $stage.exit_code_hex = '0x{0:X8}' -f ([long]$process.ExitCode -band 0xffffffffL)
                    'crashed'
                } else {
                    'failed'
                }
            }
        }
    } catch {
        $stage.error = $_.Exception.Message
        if ($stage.status -eq 'running') { $stage.status = 'error' }
    } finally {
        $process.Dispose()
        $stdout.Dispose()
        $stderr.Dispose()
        $stage.elapsed_ms = $timer.ElapsedMilliseconds
        $stage.finished_utc = [DateTime]::UtcNow.ToString('o')
        Write-Manifest
    }
    Write-Host "$Name process $($stage.status) ($($stage.elapsed_ms) ms)"
    if ($stage.status -in @('crashed', 'timed-out', 'error')) {
        throw "Stopped on $Name $($stage.status). See $manifestFile"
    }
    return $stage
}

function Test-Rust([string]$Name, [string[]]$CargoArgs, [hashtable]$ExtraEnv = @{}) {
    $step = Invoke-Stage $Name 'cargo' (@('test', '--locked', '--profile', 'fast') + $CargoArgs) -ExtraEnv $ExtraEnv
    $rows = @(Select-String -LiteralPath $step.stdout -Pattern 'test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored')
    $step.test_results = @($rows | ForEach-Object { $_.Line.Trim() })
    $skipLines = @(Select-String -LiteralPath $step.stderr -Pattern '\bskipp?(ing|ed)\b|\bno .*device\b' |
        ForEach-Object { $_.Line.Trim() })
    if ($skipLines.Count) { $step.fixture_skips = $skipLines }
    if ($step.status -eq 'failed') {
        # Cargo can return 101 even when its test process crashed with NTSTATUS.
        $crash = Select-String -LiteralPath $step.stderr -Pattern 'process didn.t exit successfully:.*\(exit code: (0x[89a-f][0-9a-f]{7})'
        if ($crash) {
            $step.status = 'crashed'
            $step.test_exit_code_hex = @($crash.Matches)[0].Groups[1].Value
            Write-Manifest
            throw "Stopped on $Name test process crash. See $manifestFile"
        }
    }
    if ($step.status -eq 'passed' -and !($rows.Matches | Where-Object { [int]$_.Groups[2].Value -gt 0 })) {
        $step.status = 'no-tests'
    }
    if ($step.status -eq 'passed' -and $Name -eq 'mesh-translation' -and $skipLines -contains 'no console or PC compiler; skipped') {
        $step.status = 'optional-skip'
        Write-Host 'mesh-translation skipped because a console or PC DXC is missing'
    }
    Write-Manifest
    return $step
}

Write-Manifest
try {
    $buildArgs = @('-NoProfile', '-File', (Join-Path $PSScriptRoot 'dev-build.ps1'), '-Diag', '-NoLauncher', '-Out', $build)
    if ($FidelityFxDir) { $buildArgs += @('-FidelityFxDir', $FidelityFxDir) }
    if ($AgilitySdkDir) { $buildArgs += @('-AgilitySdkDir', $AgilitySdkDir) }
    $pwsh = (Get-Process -Id $PID).Path
    $built = Invoke-Stage 'build' $pwsh $buildArgs $root
    if ($built.status -ne 'passed') { throw "Development build failed. See $manifestFile" }

    $exe = Join-Path $build 'victory.exe'
    $info = Invoke-Stage 'build-info' $exe @('build-info') $build
    if ($info.status -ne 'passed') { throw 'The built executable rejected build-info' }
    $report.build = [ordered]@{
        sha256 = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
        info = Get-Content -LiteralPath $info.stdout
    }
    $null = Invoke-Stage 'config' $exe @('config') $build
    $null = Invoke-Stage 'dxr-capabilities' $exe @('dxr-capabilities') $build
    if ($NativeDxr) {
        $native = Invoke-Stage 'dxr-smoke' $exe @('dxr-smoke') $build
        $native.measurements = @(Get-Content -LiteralPath $native.stdout)
        if ($native.status -eq 'passed') {
            $compact = Invoke-Stage 'dxr-compaction' $exe @('dxr-smoke', '--compact') $build
            $compact.measurements = @(Get-Content -LiteralPath $compact.stdout)
        }
    }

    $testArgs = @('--', '--test-threads=1', '--nocapture')
    $gpu = @('-p', 'victory-gpu', '--features', 'diagnostics', '--lib')
    $shader = @('-p', 'victory-shader', '--features', 'host', '--lib')
    $null = Test-Rust 'formats' (@('-p', 'victory-formats', '--lib') + $testArgs)
    $null = Test-Rust 'descriptors' ($gpu + 'descriptor::host::tests::' + $testArgs)
    $null = Test-Rust 'descriptor-publication-revisions' ($gpu + 'descriptor::host::publication::tests::' + $testArgs)
    $null = Test-Rust 'descriptor-waiting-buffer-metadata' ($gpu + 'waiting_title_slot_publication_keeps_null_descriptor_and_metadata_coherent' + $testArgs + '--ignored') @{
        VICTORY_LATE_WAIT = '1'
        VICTORY_RELAY = '0'
    }
    $null = Test-Rust 'descriptor-detached-replay' ($gpu + 'detached_guest_recording_replays_before_reset' + $testArgs + '--ignored') @{
        VICTORY_DYNAMIC_SLOTS = '262144'
        VICTORY_LATE_WAIT = '1'
        VICTORY_RELAY = '0'
        VICTORY_ASYNC_SUBMIT = '0'
        VICTORY_THIN = '0'
        VICTORY_CUT_WAITS = '1'
        VICTORY_SPLIT_WAITS = '1'
        VICTORY_BURY_LAG = '0'
    }
    $null = Test-Rust 'descriptor-card-step-replay' ($gpu + 'detached_replay_restores_a_card_step_constant_descriptor' + $testArgs + '--ignored') @{
        VICTORY_DYNAMIC_SLOTS = '262144'
        VICTORY_LATE_WAIT = '3'
        VICTORY_RELAY = '2'
        VICTORY_RELAY_COPY = '1'
        VICTORY_CARD_STEPS = '2'
        VICTORY_ASYNC_SUBMIT = '0'
        VICTORY_THIN = '0'
        VICTORY_BURY_LAG = '0'
    }
    $null = Test-Rust 'descriptor-replay' ($gpu + 'attached_replay_retains_descriptor_table_until_reset' + $testArgs + '--ignored') @{
        VICTORY_DYNAMIC_SLOTS = '262144'
        VICTORY_LATE_WAIT = '0'
        VICTORY_RELAY = '0'
        VICTORY_BURY_LAG = '0'
    }
    $null = Test-Rust 'descriptor-split-parts' ($gpu + 'detached_parts_keep_shared_descriptor_tables' + $testArgs)
    $null = Test-Rust 'descriptor-pending' ($gpu + 'detached_submissions_keep_independent_tables_while_pending' + $testArgs + '--ignored') @{
        VICTORY_DYNAMIC_SLOTS = '262144'
        VICTORY_LATE_WAIT = '1'
        VICTORY_RELAY = '0'
        VICTORY_BURY_LAG = '0'
    }
    $directTexture = $gpu + 'descriptor::host::direct_texture_tests::directly_indexed_texture_flip_waits_for_runtime_fence_and_rejects_recycled_record' + $testArgs + @('--ignored', '--exact')
    $null = Test-Rust 'direct-bindless-show-after' $directTexture @{
        VICTORY_LATE_WAIT = '1'
        VICTORY_RELAY = '0'
        VICTORY_SHOW_AFTER = '1'
        VICTORY_KEEP_SHOWN = '0'
    }
    $null = Test-Rust 'direct-bindless-keep-shown' $directTexture @{
        VICTORY_LATE_WAIT = '1'
        VICTORY_RELAY = '0'
        VICTORY_SHOW_AFTER = '1'
        VICTORY_KEEP_SHOWN = '2'
    }
    $null = Test-Rust 'mapping' ($gpu + 'sparse_copies_preserve_islands_and_observe_remaps' + $testArgs)
    $null = Test-Rust 'texture-upload' ($gpu + 'texture::ahead::tests::' + $testArgs)
    $null = Test-Rust 'visibility' ($gpu + 'host::refresh_tests::' + $testArgs)
    $null = Test-Rust 'aliasing-and-geometry' (@('-p', 'victory-gpu', '--features', 'diagnostics', '--test', 'replay') + $testArgs)
    $null = Test-Rust 'mesh-translation' ($shader + 'translated_mesh_shaders_draw_as_pc_ones' + $testArgs)
    $null = Test-Rust 'mesh-edge-flags' ($shader + 'edge_flagged_triangles_draw_as_unflagged_ones' + $testArgs)
    $null = Test-Rust 'vertex-fetch' ($shader + 'vertex_fetch_tests::' + $testArgs)
    $png = Join-Path $screens 'display-planes.png'
    $compositor = Test-Rust 'compositor' ($gpu + 'composes_scaled_premultiplied_plane_on_gpu' + $testArgs) @{
        VICTORY_REGRESSION_PNG = $png
    }
    if (Test-Path -LiteralPath $png -PathType Leaf) {
        $compositor.capture = [ordered]@{
            path = $png
            sha256 = (Get-FileHash -LiteralPath $png -Algorithm SHA256).Hash
        }
    } elseif ($compositor.status -eq 'passed') {
        $compositor.status = 'capture-missing'
    }

    if ($Benchmark) {
        $benchArgs = $gpu + @('bench_indirect_draw_barriers', '--', '--ignored', '--test-threads=1', '--nocapture')
        $bench = Test-Rust 'indirect-benchmark' $benchArgs
        $bench.measurements = @(Select-String -LiteralPath $bench.stderr -Pattern '^indirect draw barriers on |GPU\s+(time|\d)' |
            ForEach-Object { $_.Line.Trim() })
        if ($bench.status -eq 'passed' -and $bench.measurements.Count -eq 0) {
            $bench.status = 'measurements-missing'
        }

        $guardsArgs = $gpu + @('guarded_alias_stress_cost', '--', '--ignored', '--test-threads=1', '--nocapture')
        foreach ($mode in '0', '1') {
            $guards = Test-Rust "mapping-benchmark-$mode" $guardsArgs @{
                VICTORY_PORT_GUARD = $mode
                VICTORY_SPIKES = '1'
            }
            $guards.measurements = @(Select-String -LiteralPath $guards.stdout -Pattern 'guarded aliases:|total_us=' |
                ForEach-Object { $_.Line.Trim() })
            $wall = @($guards.measurements | ForEach-Object {
                if ($_ -match "guarded aliases: port_guard=$mode sample=\d+ wall_us=(\d+)") {
                    [long]$Matches[1]
                }
            } | Sort-Object)
            if ($wall.Count -eq 5) { $guards.median_wall_us = $wall[2] }
            elseif ($guards.status -eq 'passed') { $guards.status = 'measurements-missing' }
        }
    }
    $report.status = if (@($report.steps | Where-Object { $_.status -notin @('passed', 'optional-skip') }).Count -eq 0) {
        'passed'
    } else {
        'failed'
    }
} catch {
    $report.status = 'stopped'
    $report.error = $_.Exception.Message
} finally {
    $report.finished_utc = [DateTime]::UtcNow.ToString('o')
    Write-Manifest
    Write-Host "Manifest: $manifestFile"
}
if ($report.status -ne 'passed') {
    if ($report.error) { Write-Host $report.error }
    exit 1
}
