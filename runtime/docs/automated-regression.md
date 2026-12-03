# Offline rendering regression tests

Run the selected synthetic fixtures from the repository root with PowerShell 7
and the local Rust, Windows SDK and Cargo dependency cache. Supply installed SDK
directories when the development build needs to copy their DLLs.

```powershell
pwsh -NoProfile -File scripts/run-regression.ps1 -FidelityFxDir $fidelityFx -AgilitySdkDir $agility
```

The script builds the diagnostics executable with the fast development workflow
and compiles the tests with Cargo's `fast` profile. The development build and
test execution use the running worktree's own Cargo target. Each run has a
fresh directory under `%LOCALAPPDATA%\VictoryX\regressions` for the
executable, generated config, cache, data, logs and images. Cargo runs offline.
Victory environment switches are cleared in each child before the selected
configuration is applied. Use `-Adapter` to set the executable's
`VICTORY_D3D12_ADAPTER`. Some standalone shader and replay fixtures select their
own D3D12 devices and report unavailable capabilities in their logs.
Pass `-PcDxc` to select an installed PC compiler outside the default SDK
path. The optional console-to-PC compiler comparison also requires
`-ConsoleDxc` with an installed console compiler. The runner reports that
comparison as an optional skip when either compiler is unavailable. The
generated mesh fixture still runs independently.

| Area | Coverage |
| --- | --- |
| Texture formats and layouts | BC footprints, generated compressed blocks, reference vs optimized decode, odd-size tiled mip chains, texture arrays, guard bytes and pitch padding |
| Descriptors and mapping | Slot replacement, queue membership and reuse, remapped texture slots, sparse copies and mapping-generation invalidation |
| Uploads and visibility | Asynchronous copy success and failure signaling, shadow refresh/writeback order, GPU and CPU reads across fences |
| Resource aliasing | Placed textures at one heap offset with explicit barriers, changed descriptors and GPU readback through replay |
| Card-step replay | Gated GPU writes feed a stage-2 buffer copy and constant-buffer descriptor. Readback checks those constants and the restored descriptor when the closed recording replays with a CPU fill. |
| Geometry | Exact translated index and vertex fetch values on D3D12, packed UNORM attributes, GPU-written vertices consumed by a later graphics submission, GPU-produced indirect arguments, and raster readback from translated vertex and mesh shaders |
| Color capture | GPU compositor readback compared with known RGBA values and saved as a three-pixel PNG |

The manifest records the revision and dirty state, SHA-256 and build metadata
for the executable, isolated environment, actual config output location, test
counts, fixture skip messages and per-stage wall time. The runner stops on
timeouts and detected process crashes. A skipped device path can appear in
a passing Rust suite. Check the manifest and fixture logs before interpreting
GPU coverage.

Use `-Benchmark` for the existing ExecuteIndirect comparison and five samples
per guarded-alias setting. The two mapping settings run in separate processes
with identical synthetic work. Per-thread lock and syscall timings overlap.
Use the median wall time for a comparable workload, and the per-operation
counts and timings to choose a follow-up profile. Bootstrap, title streaming,
driver pressure and swap-chain backpressure require separate measurement.

On the experimental DXR branch, `-NativeDxr` additionally runs the standalone
native BLAS, TLAS and RayQuery probes with and without BLAS compaction. The
generated inputs cover a small subset of traversal and keep the title renderer
out of the test. The GPU-written vertex case exercises replay and D3D12's
input assembler. Translated geometry through runtime shadow mappings and
descriptor generations needs a dedicated fixture. The regression scenarios
and evidence for the suspended visual investigation are in [the raster
baseline](raster-regression-baseline.md).
