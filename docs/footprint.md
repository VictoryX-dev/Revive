# Dependency footprint

What the runtime's third-party features cost, and which ones were switched off.
Measured 2026-12-28 on Windows 11, Rust 1.98.1, `x86_64-pc-windows-msvc`.

## Change

Three workspace dependencies in `runtime/Cargo.toml` now select only the features the runtime uses.
The GPU crate also dropped its unused dependency on the local `vx-pipeline` crate.
That crate stays in the workspace with its tests. All dependency versions are unchanged.

| Dependency | Feature removed | Why it is not needed |
| :--- | :--- | :--- |
| `tracing-subscriber` | `ansi` | Runtime logs mostly end up in files. The launcher already strips colour on its piped path (`strip_ansi`), but `spawn_detached` (`launcher/src/process.rs`) sends stderr straight to the log file, escapes included. |
| `tracing-subscriber` | `tracing-log` | Forwards records from the `log` crate, which nothing else in the built runtime uses. (The lock file still lists both: `tracy-client` names them, through `loom`, only for `cfg(loom)` builds.) |
| `tracing` | `attributes` | Provides `#[instrument]`, which the runtime never uses. |
| `clap` | `color` | Only styles `--help` and argument errors. Their text is unchanged. |

Terminal logs, `--help` and argument errors now use plain text.
To get log colour back, add `"ansi"` to `tracing-subscriber`'s features.

## Measurements

| | Before | After |
| :--- | ---: | ---: |
| Packages in `runtime/Cargo.lock` | 111 | 102 |
| Packages in the `victory` tree (normal + build, Windows) | 92 | 78 |
| Probe executable | 1,421,824 B | 1,372,160 B (-49,664 B) |
| Log written by the probe, 200,000 lines | 34,488,890 B | 21,488,890 B (-38%) |
| Probe time per log line, median of 7 runs | 3.30 us | 2.89 us |

The probe is a small program outside the repository. It uses the runtime's own `logging.rs`,
its locked versions, release profile (fat LTO, one codegen unit) and compiler flags, and a
two-option `clap` parser. Removing colour from `clap` saved 32,768 bytes in the probe,
`ansi` saved 9,728 and `tracing-log` saved 7,168. Dropping `attributes` removed a macro
crate from the build with no effect on the executable size.

Colour costs 33 bytes per log line plus 16 per field. The probe's line has two fields (65 bytes).
With the escapes and timestamps removed, the logs before and after are identical.

## Limits

- These measurements isolate the logging and argument parser. The full runtime also changed in other ways.
- Launcher sessions on the piped path already stored plain logs, so their files stay the same size and
  the runtime just stops producing bytes the launcher discards. Detached and redirected runs do shrink.
- The timing was taken while other builds were running, and the runs overlap (2.79-3.13 us after,
  2.86-3.89 us before). The timing difference is inconclusive. The runtime logs little at
  `info`, so no frame-time gain is claimed.
- Memory use was not measured, and no saving is claimed.

## Looked at and left alone

- **`env-filter`** brings in `regex-automata`, but `REVIVE_LOG` and `RUST_LOG` depend on its syntax.
  Replacing it needs a code change.
- **`blake3`, `iced-x86`, `object`, `zlib-rs`, `libdeflate-sys`, `lz4_flex`, `mimalloc`** already have
  no optional default beyond `std`, or have their defaults switched off.
## Source changes since the measured build

- **Tauri**. The web launcher now excludes the unused `dynamic-acl` feature.
  The static capabilities remain in place. The project does not call
  `add_capability`. Check the explicit feature list against the defaults
  when upgrading Tauri. The size of the permission manifest in the build
  inputs cannot predict the savings in a linked executable.
- **Banner images**. The launcher uses the resized banner for the small,
  blurred background. This avoids another pass over a large input image,
  lets the original go before blurring and avoids cloning small banners.
  The main banner and icon retain their original encoding settings.
- Both changes need an executable comparison. The table above measures
  earlier changes only.

## Alternative libraries considered

| Candidate | Decision and reason |
| --- | --- |
| Direct `wry` and `tao` | Keep Tauri for now. A switch would need replacement command handling, capability enforcement, window events and packaging. Compare launcher size and idle memory before committing to that work. |
| Windows Imaging Component | Keep `image` for now. Test the same JPEG and transparent PNG fixtures, worst-case decode memory and first-paint time before taking on a Windows-specific backend. |
| A custom logging subscriber | Keep the current filters. A smaller subscriber must still handle users’ target-specific diagnostic directives and preserve log parsing. |
| `lexopt` | Keep `clap`. Help, validation and command conflicts are material to users. Argument parsing runs at startup only. |
| A shared `libdeflate` decoder | Investigate further. The shader path must handle unknown output sizes and bounded expansion. The existing codecs have different fallback behavior. |
| Zstandard with a trained dictionary | Keep direct access to shader records and the existing LZ4 pipeline packs. See the [random-read measurements](cache-benchmarks.md#shader-record-compression). |

## Sources

The locked versions document their features in
[tracing-subscriber 0.3.23](https://docs.rs/crate/tracing-subscriber/0.3.23/features),
[tracing 0.1.44](https://docs.rs/crate/tracing/0.1.44/features),
[clap 4.6.9](https://docs.rs/crate/clap/4.6.9/features).
