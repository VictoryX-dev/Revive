//! `victory`: the command-line front end.
//!
//! Every command reads the user's own files and writes only to stdout or to
//! the user's cache directory (outside the repository).

#[cfg(windows)]
mod agility;
mod bvh_check;
mod census;
mod inspect;
#[cfg(all(windows, feature = "diagnostics"))]
mod replay;
mod run;
mod shader;
mod translate;
#[cfg(windows)]
mod verify;
#[cfg(windows)]
mod warm;

use std::num::NonZeroUsize;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "victory",
    version,
    about = "Run an Xbox Series title natively on Windows"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Command {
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
    /// show which ones our runtime covers. Defaults to the configured
    /// game and test-title directories.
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
        /// Print one line per container found and show why paths were skipped.
        #[arg(short, long)]
        verbose: bool,
        /// Also list the decoded native instructions (implies --verbose).
        #[arg(long)]
        disasm: bool,
    },
    /// Run every shader found (containers, SGD5 files) through the
    /// translator and report what it cannot handle yet.
    ///
    /// VICTORY_HOST_WAVE overrides the host wave width, including with --warm.
    /// VICTORY_HOST_MAX_WAVE is a compatibility alias. When both values are
    /// valid, VICTORY_HOST_WAVE takes precedence. Zero means unknown width.
    /// For ordinary translation, VICTORY_HOST_RDNA=1 selects RDNA float settings.
    Translate {
        paths: Vec<PathBuf>,
        /// Check emitted DXIL with dxil.dll's validator (`VICTORY_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        validate: bool,
        /// Also create a host D3D12 pipeline for each emitted shader.
        #[arg(long)]
        pipelines: bool,
        /// Print one line per program and outcome.
        #[arg(long)]
        list: bool,
        /// Worker threads (default: every logical core).
        #[arg(long, value_parser = parse_jobs)]
        jobs: Option<usize>,
        /// Warm the run's shader cache: a file of shader hashes (the 16
        /// hex digits a run's log names a shader by, anywhere in a line);
        /// the containers with those hashes are translated into the
        /// cache and nothing else is done. Set `VICTORY_HOST_WAVE` and
        /// `VICTORY_VIEW_LIMIT` to what the run's log says of the host.
        #[arg(long)]
        warm: Option<PathBuf>,
    },
    /// Translate every shader found (as `translate` finds them) into the
    /// shader cache, so that no run has to: a few minutes, once per version
    /// of the translator. Translations an earlier build of the same version
    /// cached are made again, and those that came out different counted.
    /// In diagnostics builds, VICTORY_LOG=debug shows skipped paths.
    Shaders {
        paths: Vec<PathBuf>,
        /// Worker threads (default: every logical core).
        #[arg(long, value_parser = parse_jobs)]
        jobs: Option<usize>,
        /// Also write every shader that does not translate to this file,
        /// one line each: hash, where it was found, why.
        #[arg(long)]
        list: Option<PathBuf>,
    },
    /// Make the host pipelines of every pipeline the title ever created
    /// (runs with `VICTORY_PIPELINE_BOOK=1` write them down), so that the
    /// driver's cache on disk has them before a run needs one: once per change
    /// of the translator or the driver. Goes on where it was stopped.
    ///
    /// Pipelines that crash or hang the compiler are listed in `warm-bad.txt`
    /// with the current fingerprint and retried automatically after a driver
    /// or translator change. Set `VICTORY_WARM_BAD=0` to ignore `warm-bad.txt`
    /// for this invocation.
    #[cfg(windows)]
    Warm {
        /// Processes at once (default: two thirds of the logical cores).
        #[arg(long, value_parser = parse_jobs)]
        jobs: Option<usize>,
        /// At most this many pipelines.
        #[arg(long)]
        limit: Option<usize>,
        /// Retry pipelines already made or listed in `warm-bad.txt` too.
        #[arg(long)]
        again: bool,
        /// Only the pipelines earlier runs drew with.
        #[arg(long)]
        used: bool,
        /// Everything a run could ask for: the book's shaders translated
        /// into the store, every pipeline of the book made (driver cache)
        /// and put into the host pipeline library the runs load from, our
        /// own passes compiled; ends with `verify-store`'s report. Lines
        /// `progress <shaders|pipelines|library|own> <done> <total>` follow
        /// the work. Run it with the same `VICTORY_...` switches as the runs.
        #[arg(long)]
        all: bool,
        /// Leave out the pass that puts the pipelines into the host pipeline
        /// library (only the driver's cache is filled, as before).
        #[arg(long, conflicts_with = "all")]
        no_library: bool,
        /// (What the processes it starts are given.)
        #[arg(long, hide = true)]
        these: Option<String>,
        /// (What the library processes it starts are given.)
        #[arg(long, hide = true)]
        library_these: Option<String>,
        /// (With `--these`: the translation variant to make them from, for
        /// the fallback pass.)
        #[arg(long, hide = true)]
        variant: Option<String>,
    },
    /// How much of what a run can ask for is ready ahead of it: shaders
    /// translated of those known (the archives as `victory shaders` found
    /// them, and the pipeline book's), pipelines in the host pipeline library
    /// of those the book knows, passes of our own compiled, and misses
    /// earlier `VICTORY_PREBUILT_ONLY` runs recorded. Ends with one line
    /// `coverage key=value ...` (`ready=yes|no`); exits 0 when ready, 2 when
    /// not. Run it with the same `VICTORY_...` switches as the runs: they are
    /// part of the translations' key.
    #[cfg(windows)]
    VerifyStore,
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
        /// The console model the title sees (device type, memory).
        #[arg(long, value_enum, default_value_t = Console::SeriesX)]
        console: Console,
        /// Arguments for the title, after `--` (it reads the whole command
        /// line; a title that relaunches itself passes some).
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    /// Check that AMD's PC frame generation works on this PC, without the
    /// title: loads `amd_fidelityfx_framegeneration_dx12.dll` from the
    /// folder (default: `VICTORY_FIDELITYFX_DIR` / `[paths].fidelityfx_dir`),
    /// makes its swap chain on a throwaway window and its context on the
    /// GPU, shows some frames with depth and motion vectors at about 30 a
    /// second through the same calls a run makes (`VICTORY_FSR_FG`), counts
    /// the generated pictures, and destroys it all again.
    #[cfg(windows)]
    FsrFgProbe {
        dir: Option<PathBuf>,
        /// Frames the title side presents (about 30 a second).
        #[arg(long, default_value_t = 90)]
        frames: u32,
        /// The display size (swap chain and frame-generation context), one
        /// of the title's output modes as `VICTORY_FSR_OUTPUT` takes them.
        #[arg(long, default_value = "1280x720")]
        output: String,
        /// The FSR preset whose render size (depth and motion vectors) the
        /// frames have: native, quality, balanced or performance.
        #[arg(long, default_value = "native")]
        preset: String,
    },
    /// Check that NVIDIA DLSS (and DLSS Frame Generation) work on this PC
    /// through Streamline, without the title: loads `sl.interposer.dll` from
    /// `VICTORY_STREAMLINE_DIR` (signature checked, no downloads), hands it a
    /// device of its own, says what this GPU supports, runs DLSS three times
    /// on stand-in textures at `VICTORY_DLSS_MODE`'s render size and, with
    /// `--present`, shows 180 frames in a window with frame generation on
    /// stand-in depth and motion vectors, then shuts Streamline down.
    #[cfg(windows)]
    DlssCheck {
        /// The output size DLSS upscales to (and the window's).
        #[arg(long, default_value = "2560x1440")]
        output: String,
        /// Also present with DLSS Frame Generation (RTX 40 or later).
        #[arg(long)]
        present: bool,
    },
    /// Validate AMD Ray Regeneration independently of the title using a synthetic
    /// indirect diffuse signal, GPU timestamps, and image error against a known reference.
    #[cfg(windows)]
    FsrRrProbe {
        dir: Option<PathBuf>,
        /// Frames to denoise.
        #[arg(long, default_value_t = 60)]
        frames: u32,
        /// Disable AMD provider validation and the D3D12 debug layer for timing.
        #[arg(long)]
        unchecked: bool,
    },
    /// Look through the arenas a run wrote out (`VICTORY_MEMORY_DUMP=<folder>`
    /// and a file `go` there, diagnostics builds) for ray-tracing structures
    /// that are not right: overlapping places, pointers outside their
    /// structure, boxes and instance transforms that are not numbers,
    /// instances naming a bottom level that is not there.
    BvhCheck { dir: PathBuf },
    /// What this executable was built from, one `key=value` a line: version,
    /// commit, cargo profile, features, compiler (scripts/package.ps1 and
    /// scripts/dev-build.ps1 check it before shipping or using a build).
    BuildInfo,
    /// Probe DXR on the renderer's selected hardware adapter without loading a title.
    #[cfg(windows)]
    DxrCapabilities,
    /// Run a captured frame's GPU work again (diagnostics builds; see
    /// docs/replay.md).
    #[cfg(all(windows, feature = "diagnostics"))]
    Replay(replay::Replay),
    /// Show the resolved configuration and check it.
    Config,
}

#[derive(Clone, Copy, ValueEnum)]
enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, ValueEnum)]
enum Console {
    SeriesX,
    SeriesS,
}

fn parse_jobs(value: &str) -> Result<usize, &'static str> {
    value
        .parse::<NonZeroUsize>()
        .map(NonZeroUsize::get)
        .map_err(|_| "expected a worker count of 1 or more")
}

fn main() -> Result<()> {
    // The build line (scripts/package.ps1, scripts/dev-build.ps1): read here,
    // where a new commit recompiles only this crate.
    victory_hle::set_build(option_env!("VICTORYX_VERSION"), option_env!("VICTORYX_COMMIT"));
    victory_core::logging::init("info");
    // Before any D3D12 call: the Agility SDK runtime only where it is.
    #[cfg(windows)]
    agility::declare();
    // The audio recorder `run` starts for `VICTORY_AUDIO_CAPTURE`.
    #[cfg(all(windows, feature = "diagnostics"))]
    if victory_hle::modules::audio::capture::child() {
        return Ok(());
    }
    let cli = Cli::parse();
    match cli.command {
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
            jobs,
            warm,
        } => {
            // `VICTORY_VIEW_LIMIT=<null slot>`: translate as on a host whose view heap is capped
            if let Some(n) = std::env::var("VICTORY_VIEW_LIMIT").ok().and_then(|v| v.parse().ok()) {
                victory_shader::emit::set_view_heap_limit(n);
            }
            let wave = translate::host_wave::select(
                std::env::var_os("VICTORY_HOST_WAVE").as_deref(),
                std::env::var_os("VICTORY_HOST_MAX_WAVE").as_deref(),
                |message| eprintln!("{message}"),
            );
            if let Some(file) = warm {
                return translate::warm(paths, &file, jobs, wave);
            }
            translate::run(paths, validate, pipelines, list, jobs, wave)
        }
        Command::Shaders { paths, jobs, list } => translate::precompile(paths, jobs, list),
        #[cfg(windows)]
        Command::Warm { jobs, limit, again, used, all, no_library, these, library_these, variant } => warm::run(warm::Options {
            jobs,
            limit,
            again,
            used,
            all,
            no_library,
            these,
            library_these,
            variant,
        }),
        #[cfg(windows)]
        Command::VerifyStore => {
            let ready = verify::report(true)?;
            std::process::exit(if ready { 0 } else { 2 })
        }
        Command::Run {
            exe,
            unimplemented,
            strict,
            execute,
            console,
            title_args,
        } => {
            victory_hle::runtime::set_title_args(title_args);
            run::run(&exe, unimplemented, strict, execute, console)
        }
        #[cfg(all(windows, feature = "diagnostics"))]
        Command::Replay(options) => replay::run(options),
        #[cfg(windows)]
        Command::FsrFgProbe { dir, frames, output, preset } => {
            use anyhow::Context;
            let (w, h) = victory_loader::resolution::parse_output(&output).with_context(|| {
                format!("--output {output}: expected one of the title's output modes (1920x1080, 2560x1440, 3840x2160, 1280x720, 1664x936)")
            })?;
            let preset = run::fsr_4k::FsrPreset::from_name(&preset.trim().to_ascii_lowercase())
                .with_context(|| format!("--preset {preset}: expected native, quality, balanced or performance"))?;
            let render = preset.render_size([w, h]);
            let dir = match dir {
                Some(dir) => dir,
                None => victory_core::Config::load()?
                    .fidelityfx_dir
                    .context("give the folder, or set VICTORY_FIDELITYFX_DIR or [paths].fidelityfx_dir")?,
            };
            println!("folder         {}", dir.display());
            println!("sizes          {} renders {}x{}, display {w}x{h}", preset.name(), render[0], render[1]);
            let lines = victory_hle::framegen::probe(&dir, frames, [w, h], render).map_err(anyhow::Error::msg)?;
            for line in lines {
                println!("{line}");
            }
            println!("frame generation works on this PC");
            Ok(())
        }
        #[cfg(windows)]
        Command::DlssCheck { output, present } => {
            use anyhow::Context;
            let (w, h) = victory_loader::resolution::parse_output(&output).with_context(|| {
                format!("--output {output}: expected one of the title's output modes (1920x1080, 2560x1440, 3840x2160, 1280x720, 1664x936)")
            })?;
            let asked = victory_hle::streamline::Asked::from_env().map_err(anyhow::Error::msg)?;
            for line in victory_hle::streamline::check(&asked, [w, h], present) {
                println!("{line}");
            }
            Ok(())
        }
        #[cfg(windows)]
        Command::FsrRrProbe { dir, frames, unchecked } => {
            use anyhow::Context;
            let dir = match dir {
                Some(dir) => dir,
                None => victory_core::Config::load()?
                    .fidelityfx_dir
                    .context("give the folder, or set VICTORY_FIDELITYFX_DIR or [paths].fidelityfx_dir")?,
            };
            println!("folder         {}", dir.display());
            let lines = victory_hle::raygen::probe(&dir, frames, !unchecked).map_err(anyhow::Error::msg)?;
            for line in lines {
                println!("{line}");
            }
            println!("Synthetic Ray Regeneration validation passed");
            Ok(())
        }
        #[cfg(windows)]
        Command::DxrCapabilities => {
            let support = victory_hle::dxr_hardware_support();
            println!("native_dxr_hardware_supported={}", support.is_ok());
            match support {
                Ok(hardware) => {
                    println!("native_dxr_adapter={}", hardware.adapter);
                    println!("native_dxr_vendor_id=0x{:04x}", hardware.vendor_id);
                    println!("native_dxr_device_id=0x{:04x}", hardware.device_id);
                    println!("native_dxr_tier_raw={}", hardware.raytracing_tier);
                    println!("native_dxr_shader_model=0x{:02x}", hardware.shader_model);
                }
                Err(reason) => println!("native_dxr_hardware_reason={reason}"),
            }
            println!("native_dxr_backend_wired=false");
            println!("native_dxr_enabled=false");
            println!("title_rt_backend=translated_console_bvh");
            Ok(())
        }
        Command::BvhCheck { dir } => bvh_check::run(&dir),
        Command::BuildInfo => {
            println!("version={}", option_env!("VICTORYX_VERSION").unwrap_or(""));
            println!("commit={}", option_env!("VICTORYX_COMMIT").unwrap_or(""));
            println!("profile={}", env!("VICTORY_BUILD_PROFILE"));
            println!("features={}", if cfg!(feature = "diagnostics") { "diagnostics" } else { "none" });
            println!("rustc={}", env!("VICTORY_RUSTC"));
            Ok(())
        }
        Command::Config => show_config(),
    }
}

fn show_config() -> Result<()> {
    let cfg = victory_core::Config::load()?;
    let status = |p: &Option<PathBuf>| match p {
        Some(p) if p.exists() => format!("{}", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    };
    println!(
        "config file : {}",
        cfg.source
            .as_ref()
            .map_or("(none)".into(), |p| p.display().to_string())
    );
    println!("game_dir    : {}", status(&cfg.game_dir));
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for t in &cfg.test_titles {
        println!("test_title  : {}", status(&Some(t.clone())));
    }
    check_policy(
        cfg.game_dir
            .iter()
            .chain(&cfg.test_titles)
            .chain([&cfg.cache_dir, &cfg.data_dir]),
    )
}

/// Each path that breaks the repository rule, on stderr; an error (so a
/// non-zero exit) when there is one, as the commands that use them stop.
fn check_policy<'a>(paths: impl IntoIterator<Item = &'a PathBuf>) -> Result<()> {
    let mut violations = 0;
    for p in paths {
        if let Err(e) = victory_core::ensure_outside_repo(p) {
            eprintln!("POLICY VIOLATION: {e}");
            violations += 1;
        }
    }
    anyhow::ensure!(violations == 0, "{violations} policy violation(s)");
    Ok(())
}

/// Paths given on the command line, or the configured game + test titles.
pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if !paths.is_empty() {
        return Ok(paths);
    }
    let cfg = victory_core::Config::load()?;
    let all: Vec<PathBuf> = cfg.game_dir.into_iter().chain(cfg.test_titles).collect();
    anyhow::ensure!(
        !all.is_empty(),
        "no paths given and none configured (see victory.example.toml)"
    );
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn dxr_capabilities_requires_no_title_path() {
        let cli = Cli::try_parse_from(["victory", "dxr-capabilities"]).unwrap();
        assert!(matches!(cli.command, Command::DxrCapabilities));
    }

    #[test]
    fn config_check_fails_on_a_path_inside_the_repo() {
        let outside = tempfile::tempdir().unwrap();
        let outside = outside.path().to_path_buf();
        let inside = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("cache");
        assert!(check_policy([&outside]).is_ok());
        let err = check_policy([&outside, &inside, &inside]).unwrap_err();
        assert_eq!(err.to_string(), "2 policy violation(s)");
    }
}
