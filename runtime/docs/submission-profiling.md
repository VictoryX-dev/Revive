# Submission and mapping profiling

The preserved G0 diagnostics include a five-second window ending at
22:05:39.659096 UTC on November 30. It recorded 3,761.6 ms of accumulated
guard-lock waits across 32,708 acquisitions, 769.4 ms across 137,701
VirtualProtect calls, 381.8 ms across 50,553 write-watch and virtual-memory
queries, and 1,219.2 ms across 63,228 holds of the remap lock. These are
thread totals and can overlap. The earlier G0 and D5 bootstrap long frames
took 401 and 399 ms respectively, each with 29,460 mappings. The map lock
was held for 216.4 and 214.1 ms in those frames. Treat the bootstrap burst
and ongoing guard contention as separate workloads.

`scripts/run-regression.ps1 -Benchmark` exercises both settings of the
existing renderer port 6 guard path. The fixture verifies concurrent writes
across three overlapping 64 KiB-aligned views with eight writers and a
fourth transient view. In a separate fast-profile run, all five samples for
each setting passed.

| Median across five samples | Guard port off | Guard port on |
| --- | ---: | ---: |
| Wall time | 21.514 ms | 13.702 ms |
| Aggregate guard-lock wait | 78.217 ms | 33.211 ms |
| Aggregate protection-change time | 4.051 ms | 7.923 ms |
| Write-watch queries | 290 | 6 |
| Aggregate remap-lock hold | 6.059 ms | 5.399 ms |

The same runner can compare existing ExecuteIndirect submission strategies
with GPU timestamp queries. On the RX 9070 XT, the first synthetic run
recorded 3.17 ms GPU time and 0.52 ms CPU list recording for the old
windows-of-32 path, versus 1.74 ms and 0.18 ms for windows of 32 with the
current barriers. Each number is a median of nine frames with 3,200
one-record synthetic draws.

The guard benchmark supports reproducing contention at the existing guard
lock with the guard port disabled. The next controlled comparison should
vary writer count and measure time per acquisition while preserving the
alias/remap assertions and matching the protection and query counts. Keep
the current default and two-phase map creation. These runs give no title FPS
measurement, and they do not establish presentation or residency behavior.
