# Cache experiments on Windows

Five independent experiments ran on a Ryzen 9 9950X3D on December 28, 2026.
They isolate cache operations. No FPS estimate follows from these timings.
Other jobs were active on this PC. Use the small differences only to choose
what to investigate next.

## Sequential reads and Windows memory

Each measurement ran in a new process with a 96 MiB synthetic file. Each
method read the same bytes and produced the same checksum. The table shows
medians over 15 trials in rotating order after one warm-up per method.
Memory figures are increases over process startup while the input is live.

| Method | Read and hash | Private commit | Working set | Page faults |
| --- | ---: | ---: | ---: | ---: |
| Preallocated full read | 32.49 ms | 96.19 MiB | 96.05 MiB | 24,638 |
| Read-only mapping | 41.62 ms | 0.19 MiB | 96.05 MiB | 24,637 |
| 64 KiB chunks | 22.93 ms | 0.07 MiB | 0.11 MiB | 28 |

A second run took 31.98, 41.21 and 22.61 ms respectively. The chunked
reader was about 29% faster than the full read. These are warm-file results.
Page-fault counters include soft faults. They cannot establish disk traffic.
Windows accounts for private commit separately from physical memory. See
[process memory counters](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-process_memory_counters_ex),
[file caching](https://learn.microsoft.com/en-us/windows/win32/fileio/file-caching)
and [page files](https://learn.microsoft.com/en-us/troubleshoot/windows-client/performance/introduction-to-the-page-file).
No system page file or global cache settings changed.

The runtime source now reads the shader store through a 64 KiB buffer.
The smaller pipeline list stays in memory. The reader keeps the containers
named by that list, then releases the original bytes as shaders resolve.
Startup still checks the full fingerprint including incomplete tails.
Offline preparation omits save-only indexes and fingerprints. It still
validates record lengths and matches container hashes. The 64 KiB figure
describes the input buffer only. A real catalogue needs memory for records,
resolved shaders and the index. These source changes postdate the preview.

## Windows section allocation

[section_probe.py](../runtime/tools/frame-report/section_probe.py) creates
one anonymous 96 MiB section and two views. The whole-section method uses
`SEC_COMMIT`. The others use `SEC_RESERVE` and commit the used prefix in
one call or in 64 KiB steps. A write to each used 64 KiB slice was checked
through the second view. There are 15 rotating trials per row after warm-up.
Timings include section creation, mapping and commit calls from Python.
They exclude the verification loop and time spent reading counters.

| Used | Allocation | Change in system commit | Setup and commit |
| ---: | --- | ---: | ---: |
| 24 MiB | Whole | 96.00 MiB | 9.8 µs |
| 24 MiB | Reserved, one call | 24.62 MiB | 96.5 µs |
| 24 MiB | Reserved, 64 KiB calls | 24.44 MiB | 407.2 µs |
| 48 MiB | Whole | 96.00 MiB | 10.5 µs |
| 48 MiB | Reserved, one call | 48.75 MiB | 187.0 µs |
| 48 MiB | Reserved, 64 KiB calls | 47.81 MiB | 807.2 µs |
| 96 MiB | Whole | 96.00 MiB | 8.2 µs |
| 96 MiB | Reserved, one call | 96.62 MiB | 368.9 µs |
| 96 MiB | Reserved, 64 KiB calls | 95.62 MiB | 1,595.0 µs |

A second pass at 24 MiB measured 96.00, 24.57 and 24.38 MiB. The
[commit counter](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-performance_information)
covers the entire machine and varies with unrelated activity. It measures
backing commitments. It says nothing about bytes written to a page file.
The experiment follows the Windows
[section allocation rules](https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-createfilemappingw).

The new `REVIVE_PHYSICAL_SEC_RESERVE=1` experiment is off by default.
On native Windows it uses the runtime's existing commit-on-map path for
ordinary sections of at least 1 GiB. Smaller sections and the separate alias
pool retain their policies. The threshold is a conservative test choice.
When joining adjacent views, the source requests backing only for the
new pages. A failed commit triggers an attempt to restore the previous
neighbouring views. That recovery still needs a Windows integration test.
Deferral can move work and allocation failures into gameplay, and offers
little saving once all pages have been committed. Compare peak system
commit, mapping times and long frame intervals on the same route before
considering broader use. No Windows settings change.

## Packed indexes

Two runs compared loaders on 84,000 synthetic 32-byte index entries. Each
loader agreed on the map and valid file ends, including a separate damaged
file with overlaps, a bad CRC and a torn tail. These are the second run's
median times. An uncached open before each read attempted to evict the file's
cached pages. Hardware caches can still be warm.

| Method | Warm | After eviction attempt |
| --- | ---: | ---: |
| 64 KiB chunks | 1.86 ms | 3.05 ms |
| 256 KiB chunks | 1.83 ms | 3.16 ms |
| 1 MiB chunks with sequential hint | 1.93 ms | 2.63 ms |
| Full read with sequential hint | 2.08 ms | 3.20 ms |
| Read-only mapping | 2.21 ms | 4.92 ms |

Keep the existing 64 KiB index reader. A larger buffer buys less than a
millisecond here. The synthetic CRC and system allocator differ from the
runtime. Results at 500,000 records varied substantially between runs.

## Manifest keys

The key benchmark used 83,900 synthetic keys, half hits and half misses,
one pinned thread and five runs of 41 shuffled rounds on x86-64-v3. The
median lookup took 37.8 ns for a string and 12.3 ns for an already packed
16-byte key. An Fx set used 5,961,616 versus 2,228,240 live bytes and
83,916 versus 16 allocations. The production manifest already stores
packed keys. The new source also packs keys in the shared pipeline map
and the offline preparation deduplication set. The stored text keys and
filenames remain unchanged. The standalone set numbers are not an
allocation count for the whole application.

The scalar lowercase decoder took 85.4 ns per key, the auto-vectorized
loop 1.36 ns and hand-written AVX2 1.23 ns. All agreed on the generated
inputs and all 128 ASCII values in each of 32 positions. The runtime
source now uses the safe loop. It retains the lowercase-only format. Its
potential benefit is milliseconds during startup. The measured executable
predates this source edit.

## Shader record compression

The codec experiment sampled 64 MiB from 16 disjoint regions of a local
copy of a shader catalogue with 19,054 entries. A 112 KiB dictionary used
separate records. The ratio divides original bytes by stored bytes, including
an index and any dictionary. Each codec passed a byte-for-byte round trip.
Decoding is in-memory and single-threaded. Timings use the best of five
passes with 20,000 random record probes or 3,000 chunk probes.

| Method | Ratio | Decode MB/s | Random access p95 |
| --- | ---: | ---: | ---: |
| Raw record | 0.998 | 77,468 | 0.5 µs |
| LZ4 record | 1.057 | 16,137 | 1.6 µs |
| LZ4 64 KiB | 1.124 | 12,944 | 12.4 µs |
| LZ4 1 MiB | 1.150 | 19,344 | 149 µs |
| Zstandard level 3 record | 1.088 | 7,473 | 2.5 µs |
| Zstandard level 3 record with dictionary | 1.136 | 10,116 | 2.3 µs |
| Zstandard level 3 at 1 MiB | 1.204 | 14,814 | 187 µs |
| DEFLATE level 6 record | 1.094 | 658 | 43.5 µs |

Keep individual records accessible. Zstandard with a dictionary saved
about 12% of the sample, but introduces a dependency and dictionary
versioning. Large chunks required decoding unrelated records on a random
miss. Disk latency, allocation and decoded chunk reuse were outside this
experiment. No change was made to the raw catalogue or the existing LZ4
pipeline packs.

For comparison, see [LZ4 block independence](https://github.com/lz4/lz4/blob/dev/doc/lz4_Frame_format.md),
[Zstandard dictionary training](https://github.com/facebook/zstd/blob/dev/README.md)
and [Fossilize's per-entry storage](https://github.com/ValveSoftware/Fossilize/blob/master/fossilize_db.cpp).

## Changing shader profiles

The RX 9070 XT preview started with a VXSH2 pack of 19,348 shader records.
Each trial used its own copy of this pack and the same recorded inputs.
Both shader trials ran full offline preparation before the same moving
Series X route at 2560 × 1440 with native AA, full textures, ray tracing
and a 60 FPS cap. Frame generation was off.

| Preview configuration | Records appended | Identical to original | Repeated data bytes | Other data bytes |
| --- | ---: | ---: | ---: | ---: |
| Default, same starting cache | 3 | 0 | 0 | 109,289 |
| Four compute program overrides | 19,350 | 19,344 | 607,611,825 | 322,376 |
| Global compute Wave32 | 19,349 | 18,817 | 602,291,954 | 5,643,535 |

The four overrides selected `nohoistwide` for `5d31643ffcd84085`,
`e5008781a83e9e6d` and `8a7b68076089f7a8`, and `balancedrematwide` for
`39f0e9aeb156a61c`. Just four shared pipeline keys mapped to different
driver blobs. The preview included the full override string in every
translation key, so changes to individual programs repeated work across
the pack. The [growth checker](../runtime/tools/frame-report/README.md#measure-duplicate-shader-writes)
compares complete encoded records and excludes index bytes.

The source now keys each packed shader on its own resolved profile.
The whole-pipeline manifest additionally tracks the parsed override map
so edits to the same `@file` invalidate the preparation shortcut.
Wave32 remains a global setting. These measurements describe the original
executable. To measure savings, first warm the new executable with default
settings, then repeat the trials from copies of that new cache. The build
change itself invalidates existing translations.

## Pixel shader input signatures

A separate read-only [probe](../runtime/tools/frame-report/README.md#inspect-pixel-shader-input-signatures)
scanned all 256 folders of a local legacy shader cache twice. Both scans
found 135,208 files, 84,773 skipped records, 50,435 supported VSH2 pixel
records and no invalid records among those checked.

| Quantity | Full pixel DXIL | Exact ISG1 input signature |
| --- | ---: | ---: |
| Distinct byte sequences | 21,992 | 1,861 |
| Total bytes across the same 50,435 records | 1,689,060,349 | 18,370,243 |

Of the 21,992 distinct programs, 21,964 shared an input signature with
at least one other program. The largest group contained 1,829 programs.
The probe uses SHA-256 to count distinct byte sequences. The byte totals
include duplicate records.

For a mesh shader that needs its outputs reduced, the new link key includes
the exact pixel input signature, including component masks. On this sample
those signatures account for 98.91% fewer pixel-side bytes than the full
programs. A match also requires the same mesh program, binding mode and
decision about whether to narrow the pixel stage. An unchanged replacement
shader keeps its declared input mask. When re-emitting both stages the
linker can use the narrower set of components the pixel shader reads.
Pixel programs remain separate. The scan measures neither the number of
actual mesh/pixel pairs nor the cost of extracting signatures, cache hit
rate, disk savings, load time or FPS. Those require a runtime replay.
