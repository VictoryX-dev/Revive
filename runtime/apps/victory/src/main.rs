//! `revive-runtime` (Project ReVIve's runtime, `revive-runtime.exe`): the command-line front end.
//!
//! Every command reads the user's own files and writes only to stdout or to
//! the user's cache directory (outside the repository).

mod adaptive;
mod advisor;
mod agility;
mod batch_list_fill;
mod census;
mod constheap;
mod copyback;
mod heap_events;
mod hooks;
mod host_name;
mod hud_virtual;
mod inspect;
mod jobpool;
mod mips;
mod mods;
#[cfg(windows)]
mod nvprofile;
mod object_room;
mod occlusion_raster;
mod pieces;
mod pipe_relay;
mod poolfull;
mod record_room;
mod run;
mod script_fixes;
mod shader;
mod shader_pack;
mod spinfix;
mod subrender;
mod title_ends;
mod translate;
mod vehpool;
mod virage;
mod zeroing;
mod ziplogs;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

/// The process's allocator: mimalloc v3 (3.3.2, as the `mimalloc` crate
/// bundles it with its default features), whose per-thread heaps keep the
/// translation workers and the recording threads from queueing on the
/// system heap's locks. It replaces no `malloc`: only what goes through
/// Rust's global allocator comes from mimalloc (ours, and the blocks
/// `XMemAllocDefault` takes with `std::alloc::alloc`), while the title's
/// CRT `malloc`, `XMemVirtualAlloc`, the graphics runtime and the driver
/// keep the system's heaps and `VirtualAlloc`, and no block is freed by an
/// allocator other than its own. Its memory comes from `VirtualAlloc` with
/// no fixed address, only a hint from 2 TiB up that falls back to an
/// address the OS picks when that range is taken, so its blocks normally
/// lie above 2^40 as the system heap's do: the same exposure, not a
/// guarantee. Freed pages are scheduled for decommit once
/// `MIMALLOC_PURGE_DELAY` (1000 ms by default) has passed, and that expiry
/// is checked while the allocator runs or collects, so idle time alone
/// does not promise the memory back.
#[cfg(not(feature = "diagnostics"))]
#[global_allocator]
static HEAP: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// In diagnostics builds every block of ours is counted on its way to
/// mimalloc (`vx_gpu` `copystat`'s memory lines). Only this binary's own
/// `diagnostics` feature selects it: other binaries and the tests, and a
/// build that turns on just `vx-gpu/diagnostics` (feature unification
/// included), leave their allocator uncounted and those counters at zero.
#[cfg(feature = "diagnostics")]
#[global_allocator]
static HEAP: vx_gpu::Counting<mimalloc::MiMalloc> = vx_gpu::Counting(mimalloc::MiMalloc);

/// mimalloc v3 commit tuning (adapted from `skuza-oss/vodka` / upstream
/// mimalloc v3 tuning, GPL-3.0-or-later): purge freed pages after 200 ms instead
/// of v3's 1000 ms and commit page memory on demand to reduce private commit
/// charge by ~18-20% under multi-threaded allocation workloads.
/// Enum ids checked against `libmimalloc-sys` 0.1.49 `c_src/mimalloc/v3/include/mimalloc.h`:
/// `mi_option_purge_delay` = 15, `mi_option_page_commit_on_demand` = 40.
/// Recheck both when upgrading `libmimalloc-sys`.
#[cfg(windows)]
const MI_OPTION_PURGE_DELAY: i32 = 15;
#[cfg(windows)]
const MI_OPTION_PAGE_COMMIT_ON_DEMAND: i32 = 40;

#[cfg(windows)]
unsafe extern "C" {
    // Exported by the mimalloc v3 library linked by the `mimalloc` crate.
    fn mi_option_set_default(option: i32, value: std::ffi::c_long);
    // mimalloc v3 O(1) page-map query: safe for any pointer without dereferencing it.
    fn mi_is_in_heap_region(p: *const std::ffi::c_void) -> bool;
}

/// Applies mimalloc v3 default commit/purge tuning (`MIMALLOC_*` env vars still win).
#[cfg(windows)]
fn tune_allocator() {
    // SAFETY: valid mimalloc v3 `mi_option_t` enum ids checked against mimalloc.h.
    unsafe {
        mi_option_set_default(MI_OPTION_PURGE_DELAY, 200);
        mi_option_set_default(MI_OPTION_PAGE_COMMIT_ON_DEMAND, 1);
    }
}

/// Allocator page-map predicate for `vx_hle::hostheap` so stale title
/// `VirtualFree` calls cannot release live Rust allocator pages.
#[cfg(windows)]
fn in_our_heap(p: *const std::ffi::c_void) -> bool {
    // SAFETY: queries mimalloc's page map without reading `*p`.
    unsafe { mi_is_in_heap_region(p) }
}

#[derive(Parser)]
#[command(
    name = "revive-runtime",
    version,
    about = "Run an Xbox Series title natively on Windows"
)]
struct Cli {
    /// Display language (e.g. en, de, fr, es, pl, pt-BR, ru, tr, zh-CN, zh-TW, auto).
    #[arg(long, global = true, value_name = "TAG")]
    lang: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Prepare previously recorded pipelines on the current GPU without running the title.
    PreparePipelines {
        /// Title path for finding its manifest and settings. The image is never loaded.
        exe: PathBuf,
        /// Limit preparation to pipelines used by earlier draws or dispatches.
        #[arg(long)]
        drawn_only: bool,
    },
    /// Compile the recorded shaders that cost the GPU most into a shader pack (`shader-pack.bin`)
    /// for this machine, without running the title. The replacement layer reads the pack at the
    /// next start (`REVIVE_SHADER_PACK`).
    CompileShaderPack {
        /// The cache folder: its `pipelines` catalogue is read and the pack is written into it
        /// (default: the configured cache, `REVIVE_CACHE_DIR`).
        #[arg(long, value_name = "DIR")]
        cache_dir: Option<PathBuf>,
        /// The pipelines folder holding the catalogue (default: `REVIVE_PIPELINE_CACHE_DIR`,
        /// else `pipelines` in the cache folder).
        #[arg(long, value_name = "DIR")]
        pipelines_dir: Option<PathBuf>,
        /// The dxc compiler (default: `DXC`, then dxc.exe beside this program, the newest Windows
        /// SDK's, the one on the path).
        #[arg(long, value_name = "PATH")]
        dxc: Option<PathBuf>,
        /// How many programs to compile, the costliest first; 0 for all of them.
        #[arg(long, value_name = "N", default_value_t = shader_pack::DEFAULT_TOP)]
        top: usize,
        /// Compile every program, as `--top 0`.
        #[arg(long, conflicts_with = "top")]
        all: bool,
        /// Programs compiled at once (default: every logical core).
        #[arg(long, value_name = "N")]
        jobs: Option<std::num::NonZeroUsize>,
        /// A card-times report (`REVIVE_CARD_TIMES_FILE`) whose measured times order the programs.
        #[arg(long, value_name = "PATH")]
        card_times: Option<PathBuf>,
        /// Where the pack is written (default: `shader-pack.bin` in the cache folder).
        #[arg(long, value_name = "PATH")]
        output: Option<PathBuf>,
    },
    /// Summarise one PE image: headers, sections, imports, TLS, build id.
    Inspect {
        file: PathBuf,
        /// List every imported function.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate the imports of every PE image under the given paths and
    /// show which ones our runtime covers. Defaults to the game directory
    /// (`REVIVE_GAME_DIR`).
    Census {
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
    },
    /// List the `dll!export` pairs an import library describes.
    LibExports {
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// Find shader containers in files or directories (also inside engine
    /// archives, if uncompressed) and report their layout.
    ShaderInfo {
        paths: Vec<PathBuf>,
        /// Print one line per container found.
        #[arg(long)]
        verbose: bool,
        /// Also list the decoded native instructions (implies --verbose).
        #[arg(long)]
        disasm: bool,
    },
    /// Run every shader found (containers, SGD5 files) through the
    /// translator and report what it cannot handle yet.
    Translate {
        paths: Vec<PathBuf>,
        /// Check emitted DXIL with dxil.dll's validator (`REVIVE_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        validate: bool,
        /// Also create a host D3D12 pipeline for each emitted shader.
        #[arg(long)]
        pipelines: bool,
        /// Print one line per program and outcome.
        #[arg(long)]
        list: bool,
        /// Also count (`--counts`), per program hash, what later translator changes could act on: lane
        /// reads at a computed lane of the reader's own quad, pixel programs whose only
        /// discard is the watchdog's, user-data dwords declared but not read, and the wave
        /// votes and nested selects `REVIVE_EXEC_CLEANUP` would fold. What is emitted
        /// does not change.
        #[arg(long)]
        counts: bool,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<std::num::NonZeroUsize>,
    },
    /// Prepare, map and bind a title executable; with --execute, run it.
    Run {
        exe: PathBuf,
        /// What unimplemented imports do when called.
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        /// Disable host pass-through (everything must be implemented by us).
        #[arg(long)]
        strict: bool,
        /// Actually start the title. Without it, stop after binding.
        #[arg(long)]
        execute: bool,
        /// The console model the title sees (device type, memory). Without
        /// it, the one chosen in the settings menu, else Series X.
        #[arg(long, value_enum)]
        console: Option<Console>,
        /// The title's budget for streamed memory (texture levels and
        /// geometry) in MB, in place of the one it sets for the console it
        /// sees: for a card with less memory than that console. Lower
        /// only; the title drops levels to fit.
        #[arg(long, value_name = "MB", value_parser = parse_budget_mb)]
        stream_budget: Option<u64>,
        /// The budget of the card's memory the layer goes by, in MB, in
        /// place of the system's where it is lower: for a card other
        /// programs share, or to run as a smaller card.
        #[arg(long, value_name = "MB", value_parser = parse_budget_mb)]
        card_budget: Option<u64>,
        /// Arguments for the title, after `--` (it reads the whole command
        /// line; a title that relaunches itself passes some).
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    /// Show the paths the environment gives (`REVIVE_GAME_DIR`,
    /// `REVIVE_CACHE_DIR`, `REVIVE_DATA_DIR`) and check them.
    Config,
    /// Bundle the latest logs and settings into a `.zip` with the Windows
    /// username stripped out for safe bug reports.
    ZipLogs,
    /// Inspect or set the NVIDIA shader heap and per-profile DXCache.
    #[cfg(windows)]
    NvProfile {
        /// Set the shader heap to 1024 or 2048 MiB (requires Administrator).
        #[arg(long, value_name = "MB")]
        mb: Option<u32>,
        /// Remove the "ReVIve (shader heap)" profile, and "VictoryX (shader heap)" from before the
        /// rename (requires Administrator).
        #[arg(long, conflicts_with_all = ["mb", "exes", "isolate_dxcache", "dxcache_dir", "dxcache_mb", "allow_existing_profile"])]
        remove: bool,
        /// Put DXCache in <cache>/nv-dxcache with an unlimited cap by default.
        #[arg(long, conflicts_with = "dxcache_dir")]
        isolate_dxcache: bool,
        /// Put DXCache in a dedicated absolute local directory.
        #[arg(long, value_name = "DIR")]
        dxcache_dir: Option<PathBuf>,
        /// DXCache cap in MiB (4096 to 1048576), or unlimited.
        #[arg(long, value_name = "MB|unlimited", value_parser = nvprofile::parse_dxcache_mb)]
        dxcache_mb: Option<u32>,
        /// Permit writes to any existing NVIDIA profiles that already own the requested executables.
        #[arg(long)]
        allow_existing_profile: bool,
        /// Extra executable names or absolute paths to look up. Registration uses basenames.
        #[arg(long = "exe", value_name = "EXE")]
        exes: Vec<String>,
    },
    /// What this executable was built from, one `key=value` a line: version,
    /// commit, cargo profile, features, compiler (ReVIve's scripts/package.ps1
    /// checks it).
    BuildInfo,
}

#[derive(Clone, Copy, ValueEnum)]
enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Console {
    SeriesX,
    SeriesS,
}

const MAX_BUDGET_MB: u64 = 1_048_576;

fn parse_budget_mb(value: &str) -> Result<u64, String> {
    let mb = value
        .parse::<u64>()
        .map_err(|_| format!("budget must be a positive integer in MB (1..={MAX_BUDGET_MB})"))?;
    if (1..=MAX_BUDGET_MB).contains(&mb) {
        Ok(mb)
    } else {
        Err(format!(
            "budget must be a positive integer in MB (1..={MAX_BUDGET_MB})"
        ))
    }
}

fn main() -> Result<()> {
    // SAFETY: very first statement of `main`, before `pipe_relay` or any other
    // thread exists in this process, so mutating the process environment to
    // promote legacy `VICTORYX_*` variables into `REVIVE_*` cannot race.
    unsafe { vx_core::env::promote_legacy_process_env() };
    // Before anything prints: output survives a launcher that has gone
    // (`REVIVE_PIPE_RELAY`, `pipe_relay.rs`). Kept to the end of `main`.
    #[cfg(windows)]
    let _pipes = pipe_relay::install();
    #[cfg(windows)]
    tune_allocator();
    agility::choose();
    vx_core::logging::init();
    #[cfg(windows)]
    vx_hle::hostheap::set_check(in_our_heap);
    vx_tracy::thread_name("vx-main");
    vx_tracy::wait_for_profiler();
    // For `--version`, `--help` and a wrong argument clap prints and ends the
    // process itself: the relay ends first, so its line reaches the pipe.
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            #[cfg(windows)]
            drop(_pipes);
            e.exit()
        }
    };
    vx_core::i18n::initialize(cli.lang.as_deref());
    match cli.command {
        Command::PreparePipelines { exe, drawn_only } => {
            if let Err(e) = run::prepare_pipelines(&exe, drawn_only) {
                println!("PREPARE error {e}");
                return Err(e);
            }
            Ok(())
        }
        Command::CompileShaderPack {
            cache_dir,
            pipelines_dir,
            dxc,
            top,
            all,
            jobs,
            card_times,
            output,
        } => {
            let options = shader_pack::Options {
                cache_dir,
                pipelines_dir,
                dxc,
                top: if all { 0 } else { top },
                jobs,
                card_times,
                output,
            };
            if let Err(e) = shader_pack::run(options) {
                println!("{}", shader_pack::error_line(&e));
                return Err(e);
            }
            Ok(())
        }
        Command::Inspect {
            file,
            imports,
            exports,
        } => inspect::run(&file, imports, exports),
        Command::Census {
            paths,
            strict,
            missing,
        } => census::run(paths, strict, missing),
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list),
        Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        } => shader::run(paths, verbose || disasm, disasm),
        Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            counts,
            jobs,
        } => {
            // `REVIVE_VIEW_LIMIT=<null slot>`: translate as on a host whose view heap is capped
            // there, with the end of the title's slots that follows from it.
            if let Some(n) = view_limit_from_env(std::env::var("REVIVE_VIEW_LIMIT").ok().as_deref()) {
                vx_hle::translate_as_host(n);
            }
            translate::run(paths, validate, pipelines, list, counts, jobs.map(std::num::NonZeroUsize::get))
        }
        Command::Run {
            exe,
            unimplemented,
            strict,
            execute,
            console,
            stream_budget,
            card_budget,
            title_args,
        } => {
            // Save the real profile name, then apply the mod alias before
            // querying the driver. Loading `nvapi64.dll` can pull in a
            // `winmm.dll` proxy beside revive-runtime.exe as its own dependency.
            // A proxy or mod reads the process' name once, in its
            // `DllMain`, so `REVIVE_HOST_NAME` (see `host_name::apply`) has to
            // be in place by then, or a patch gated on that name stays off.
            #[cfg(windows)]
            let own = nvprofile::own_path();
            let host = execute.then(host_name::apply);
            #[cfg(windows)]
            let nvidia = own.as_deref().and_then(nvprofile::query_heap);
            #[cfg(windows)]
            let heap = nvidia.as_ref().map(|read| read.mb);
            #[cfg(not(windows))]
            let heap = None;
            vx_hle::settings::shader_heap_is(heap);
            // The start options chosen in the settings menu, where the
            // environment and the command line leave them.
            let (stream_budget, card_budget) = run::menu_choices(&exe, stream_budget, card_budget);
            if let Some(host) = host {
                #[cfg(windows)]
                advisor::check(nvidia.as_ref(), own.as_deref());
                mods::load_all(host);
            }
            run::run(
                &exe,
                unimplemented,
                strict,
                execute,
                console,
                stream_budget,
                card_budget,
                &title_args,
            )
        }
        Command::Config => show_config(),
        Command::BuildInfo => {
            println!("version={}", option_env!("REVIVE_VERSION").unwrap_or(""));
            println!("commit={}", option_env!("REVIVE_COMMIT").unwrap_or(""));
            println!("profile={}", env!("REVIVE_BUILD_PROFILE"));
            println!("features={}", if cfg!(feature = "diagnostics") { "diagnostics" } else { "none" });
            println!("rustc={}", env!("REVIVE_RUSTC"));
            Ok(())
        }
        Command::ZipLogs => ziplogs::run(),
        #[cfg(windows)]
        Command::NvProfile {
            mb,
            remove,
            isolate_dxcache,
            dxcache_dir,
            dxcache_mb,
            allow_existing_profile,
            exes,
        } => {
            if remove {
                nvprofile::remove()
            } else if mb.is_some()
                || isolate_dxcache
                || dxcache_dir.is_some()
                || dxcache_mb.is_some()
                || allow_existing_profile
            {
                let dxcache_dir = if isolate_dxcache {
                    Some(std::path::absolute(vx_core::Config::load()?.cache_dir.join("nv-dxcache"))?)
                } else {
                    dxcache_dir
                };
                let options = nvprofile::InstallOptions {
                    heap_mb: mb,
                    dxcache_dir,
                    dxcache_mb,
                    allow_existing_profile,
                };
                nvprofile::install(&options, &exes)
            } else {
                nvprofile::status(&exes)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{describe_game_dir, parse_budget_mb, Cli, Command};
    use clap::Parser;

    #[test]
    fn budget_parser_accepts_positive_values_without_shift_overflow() {
        assert_eq!(parse_budget_mb("1").unwrap(), 1);
        assert_eq!(parse_budget_mb("1048576").unwrap(), 1_048_576);
        assert!(parse_budget_mb("0").is_err());
        assert!(parse_budget_mb("1048577").is_err());
        assert!(parse_budget_mb("18446744073709551615").is_err());
    }

    #[test]
    fn run_budgets_reject_zero_and_values_above_one_tib() {
        for option in ["--stream-budget", "--card-budget"] {
            for value in ["0", "1048577"] {
                let parsed = Cli::try_parse_from(["victory", "run", "game.exe", option, value]);
                assert!(parsed.is_err(), "{option} {value} should be rejected");
            }
        }
        assert!(Cli::try_parse_from([
            "victory",
            "run",
            "game.exe",
            "--stream-budget",
            "1048576",
            "--card-budget",
            "1"
        ])
        .is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn nv_profile_remove_rejects_install_and_executable_arguments() {
        for args in [["--mb", "1024"], ["--exe", "other.exe"]] {
            let parsed = Cli::try_parse_from(["victory", "nv-profile", "--remove", args[0], args[1]]);
            assert_eq!(
                parsed.err().unwrap().kind(),
                clap::error::ErrorKind::ArgumentConflict
            );
        }
        for arg in [
            &["--isolate-dxcache"][..],
            &["--dxcache-dir", r"C:\cache"][..],
            &["--dxcache-mb", "unlimited"][..],
            &["--allow-existing-profile"][..],
        ] {
            let parsed = Cli::try_parse_from(["victory", "nv-profile", "--remove"].into_iter().chain(arg.iter().copied()));
            assert_eq!(parsed.err().unwrap().kind(), clap::error::ErrorKind::ArgumentConflict);
        }
        assert!(Cli::try_parse_from(["victory", "nv-profile", "--remove"]).is_ok());
        assert!(
            Cli::try_parse_from(["victory", "nv-profile", "--mb", "1024", "--exe", "other.exe"])
                .is_ok()
        );
    }

    #[cfg(windows)]
    #[test]
    fn nv_profile_parses_isolation_and_explicit_shared_profile_writes() {
        let cli = Cli::try_parse_from([
            "revive-runtime", "nv-profile", "--mb", "2048", "--isolate-dxcache",
            "--dxcache-mb", "unlimited", "--allow-existing-profile",
        ]).unwrap();
        assert!(matches!(
            cli.command,
            Command::NvProfile {
                mb: Some(2048), isolate_dxcache: true, dxcache_mb: Some(u32::MAX),
                allow_existing_profile: true, ..
            }
        ));
        let parsed = Cli::try_parse_from([
            "revive-runtime", "nv-profile", "--isolate-dxcache", "--dxcache-dir", r"C:\cache",
        ]);
        assert_eq!(parsed.err().unwrap().kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn config_distinguishes_a_game_file_from_its_directory() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        assert_eq!(describe_game_dir(Some(dir)), dir.display().to_string());
        assert!(describe_game_dir(Some(&dir.join("Cargo.toml"))).contains("expected a directory"));
    }
}

fn describe_game_dir(path: Option<&std::path::Path>) -> String {
    match path {
        Some(p) if p.is_dir() => p.display().to_string(),
        Some(p) if p.is_file() => format!("{}  (expected a directory, got a file)", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    }
}

fn show_config() -> Result<()> {
    let cfg = vx_core::Config::load()?;
    let game = describe_game_dir(cfg.game_dir.as_deref());
    let tag = vx_core::i18n::language();
    let lang_name = vx_core::i18n::language_name(tag).unwrap_or(tag);
    println!("language    : {tag} ({lang_name})");
    println!("game_dir    : {game}");
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for p in cfg.game_dir.iter().chain([&cfg.cache_dir, &cfg.data_dir]) {
        if let Err(e) = vx_core::ensure_outside_repo(p) {
            println!("POLICY VIOLATION: {e}");
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn offline_preparation_cannot_execute_the_title() {
    let args = ["victory", "prepare-pipelines", "game.exe", "--drawn-only"];
    assert!(matches!(Cli::try_parse_from(args).unwrap().command, Command::PreparePipelines { drawn_only: true, .. }));
    assert!(Cli::try_parse_from(["victory", "prepare-pipelines", "game.exe", "--execute"]).is_err());
}

#[test]
fn translate_requires_a_positive_worker_count() {
    let zero = Cli::try_parse_from(["victory", "translate", "--jobs", "0"]);
    assert_eq!(zero.err().unwrap().kind(), clap::error::ErrorKind::ValueValidation);
    assert!(Cli::try_parse_from(["victory", "translate", "--jobs", "1"]).is_ok());
    assert!(Cli::try_parse_from(["victory", "translate"]).is_ok());
}

#[test]
fn shader_pack_compilation_takes_what_the_launcher_passes() {
    use clap::error::ErrorKind;
    let parse = |args: &[&str]| Cli::try_parse_from(["victory", "compile-shader-pack"].iter().chain(args).copied());
    // Nothing given: the costliest programs, every core, the configured cache.
    let Ok(Command::CompileShaderPack {
        cache_dir: None,
        pipelines_dir: None,
        dxc: None,
        top: shader_pack::DEFAULT_TOP,
        all: false,
        jobs: None,
        card_times: None,
        output: None,
    }) = parse(&[]).map(|cli| cli.command)
    else {
        panic!("the defaults");
    };
    let args = ["--cache-dir", "cache", "--dxc", "tools/dxc.exe", "--top", "64", "--jobs", "8"];
    let Ok(Command::CompileShaderPack { cache_dir, dxc, top: 64, all: false, jobs, .. }) = parse(&args).map(|cli| cli.command)
    else {
        panic!("the launcher's arguments");
    };
    assert_eq!(cache_dir.as_deref(), Some(std::path::Path::new("cache")));
    assert_eq!(dxc.as_deref(), Some(std::path::Path::new("tools/dxc.exe")));
    assert_eq!(jobs.map(std::num::NonZeroUsize::get), Some(8));
    assert!(matches!(parse(&["--top", "0"]).map(|cli| cli.command), Ok(Command::CompileShaderPack { top: 0, .. })));
    assert!(matches!(parse(&["--all"]).map(|cli| cli.command), Ok(Command::CompileShaderPack { all: true, .. })));
    let kind = |args: &[&str]| parse(args).err().map(|e| e.kind());
    assert_eq!(kind(&["--all", "--top", "8"]), Some(ErrorKind::ArgumentConflict));
    assert_eq!(kind(&["--jobs", "0"]), Some(ErrorKind::ValueValidation));
    assert_eq!(kind(&["--top", "many"]), Some(ErrorKind::ValueValidation));
    // No title is named and none can be run.
    assert_eq!(kind(&["title.exe"]), Some(ErrorKind::UnknownArgument));
    assert_eq!(kind(&["--execute"]), Some(ErrorKind::UnknownArgument));
}

/// Paths given on the command line, or the game directory (`REVIVE_GAME_DIR`).
pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    use anyhow::Context;

    let paths = if paths.is_empty() {
        vec![vx_core::Config::load()?.game_dir.context("no paths given and REVIVE_GAME_DIR is not set")?]
    } else {
        paths
    };
    for root in &paths {
        std::fs::metadata(root).with_context(|| format!("opening scan root {}", root.display()))?;
    }
    Ok(paths)
}

#[cfg(test)]
#[test]
fn scans_report_a_missing_root_even_when_another_exists() {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let missing = file.join("missing");
    assert!(default_paths(vec![file.clone()]).is_ok());
    let err = default_paths(vec![file, missing.clone()]).unwrap_err();
    assert!(err.to_string().contains(&*missing.to_string_lossy()));
}

/// Parses the diagnostic null-slot override. Trim shell-added whitespace, as other VICTORYX switches do.
fn view_limit_from_env(value: Option<&str>) -> Option<u32> {
    value.and_then(|value| value.trim().parse().ok())
}

#[cfg(test)]
mod view_limit_tests {
    use super::view_limit_from_env;

    #[test]
    fn view_limit_accepts_shell_whitespace() {
        assert_eq!(view_limit_from_env(Some(" 1024 ")), Some(1024));
        assert_eq!(view_limit_from_env(Some("1024 ")), Some(1024));
        assert_eq!(view_limit_from_env(Some("\t1024\n")), Some(1024));
    }

    #[test]
    fn view_limit_ignores_missing_or_invalid_values() {
        for value in [None, Some(""), Some("   "), Some("abc"), Some("4294967296")] {
            assert_eq!(view_limit_from_env(value), None, "{value:?}");
        }
    }
}
