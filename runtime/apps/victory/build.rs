//! Exports the two data symbols the D3D12 loader reads to pick the Agility
//! SDK's runtime (`src/agility.rs`), and compiles the replacement shaders.
//!
//! The replacement shaders (`shaders/replace/`, its `README.md`) are loaded
//! by the layer from `target/shader-replace/`, compiled. They are compiled
//! here so that no build of the program leaves them out or behind their
//! sources: each `<16 hex>.<stage>.hlsl` into `<16 hex>.<stage>.dxil` when
//! that is missing or older than the source or than any include (`*.hlsli`,
//! `*.h` under `shaders/`); and a `.views` or `.interface` file beside a
//! source is copied beside the output. A file that fails, or is misnamed,
//! fails the build.
//!
//! The compiler is dxc: the one `DXC` names, else on a Windows host the
//! newest of the Windows Kits, else `dxc` on the path. Flags: `-O3` (dxc's
//! default, stated); validation on, which also writes the container's hash
//! (native D3D12 refuses a container without one outside developer mode);
//! `-Qstrip_reflect` drops the reflection part, which no runtime reads;
//! `-Qstrip_debug` defensively ensures no debug container section is emitted
//! (without `-Zi`/`-Zs`, current SDK 10.0.26100 emits none, keeping `.dxil`
//! outputs byte-for-byte identical). With the `diagnostics` feature, a
//! source that names `REVIVE_RT_COUNTS` gets it defined, which keeps its
//! ray-tracing counters (only that build reads them); the build kind those
//! sources were last made for is written into the folder itself, as
//! `rt-counts.txt` (`diagnostics` or `release`), so the folder carries it
//! wherever it is copied: packaging checks it against the package's kind,
//! and the diagnostics build says the counters are missing instead of
//! reporting zeros (`vx-gpu` `shader_replace::counters_compiled_out`).
//!
//! The script runs again when anything under `shaders/` changes, and when
//! the output folder does: a compiled file taken out of it (to see a fault
//! go with a replacement) is put back by the next build. A build that
//! wrote into that folder is therefore followed by one more run of the
//! script, which writes nothing.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

#[path = "build_support/shader_sources.rs"]
mod shader_sources;
use shader_sources::source_files;

/// The cargo profile this build is made with (the folder above `build` in
/// `OUT_DIR`, `<target>/<profile>/build/<crate>/out`) and the compiler's
/// version, for `build-info` (ReVIve's scripts/package.ps1 checks them).
fn identify() {
    println!("cargo:rerun-if-env-changed=REVIVE_VERSION");
    println!("cargo:rerun-if-env-changed=REVIVE_COMMIT");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    let profile = out
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "build"))
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=REVIVE_BUILD_PROFILE={profile}");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let version = Command::new(rustc)
        .arg("-V")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=REVIVE_RUSTC={version}");
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    identify();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
        // A `winmm.dll` proxy beside the program is loaded by `mods::load_all`,
        // not while Windows starts the process: mods that read the host's
        // name then see `REVIVE_HOST_NAME` (`src/host_name.rs`).
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:winmm.dll");
        // Windows reads `D3D12SDKVersion` when `d3d12.dll` is loaded: on
        // its first use, after `agility::choose` set it in `main`.
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:d3d12.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    replacements();
}

/// A replacement's stage names and dxc's target profiles.
const STAGES: [(&str, &str); 4] = [("compute", "cs_6_6"), ("pixel", "ps_6_6"), ("vertex", "vs_6_6"), ("mesh", "ms_6_6")];

/// The target profile of a file named `<16 hex>.<stage>` (without its
/// extension); `None` for any other name.
fn profile(name: &str) -> Option<&'static str> {
    let (hash, stage) = name.split_once('.')?;
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    STAGES.iter().find(|(s, _)| *s == stage).map(|(_, p)| *p)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The newest include under `dir`, by modification time.
fn newest_include(dir: &Path, newest: &mut Option<SystemTime>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            newest_include(&path, newest);
        } else if matches!(path.extension().and_then(|e| e.to_str()), Some("hlsli" | "h")) {
            *newest = (*newest).max(modified(&path));
        }
    }
}

fn dxc() -> PathBuf {
    if let Some(named) = std::env::var_os("DXC").filter(|d| !d.is_empty()) {
        return named.into();
    }
    #[cfg(windows)]
    {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
            .into_iter()
            .flatten()
            .flatten()
            .map(|version| version.path().join("x64").join("dxc.exe"))
            .filter(|exe| exe.is_file())
            .collect();
        found.sort();
        if let Some(newest) = found.pop() {
            return newest;
        }
    }
    "dxc".into()
}

/// The dxc release packages are compiled with (`scripts/fetch-third-party.ps1`).
const RELEASE_DXC: &str = "1.8.2502";

/// Track the actual compiler and validator. Switching DXC used to leave
/// fresh-looking containers produced by the previous toolchain in place.
fn compiler_version(dxc: &Path) -> Option<String> {
    let run = Command::new(dxc).arg("--version").output().ok()?;
    let version = String::from_utf8_lossy(&run.stdout).trim().to_owned();
    (run.status.success() && !version.is_empty()).then_some(version)
}

fn warn_unless_release_dxc(dxc: &Path, version: Option<&str>) {
    match version {
        Some(line) if line.contains(RELEASE_DXC) => {}
        Some(line) => println!(
            "cargo:warning=replacement shaders compiled by {} ({line}), not the release's dxc \
             {RELEASE_DXC}; for release containers set DXC to the pinned compiler",
            dxc.display()
        ),
        None => println!(
            "cargo:warning=replacement shaders compiled by {}, which did not tell its version \
             (the release's is dxc {RELEASE_DXC})",
            dxc.display()
        ),
    }
}

/// One file compiled; written beside the output and renamed, so a reader
/// never sees half a file, and on failure the old output stays.
fn compile(
    dxc: &Path,
    from: &Path,
    to: &Path,
    profile: &str,
    heap_size: Option<u32>,
    opt_flag: &str,
    rt_counts: bool,
) -> Result<(), String> {
    let part = to.with_extension("dxil.part");
    let mut command = Command::new(dxc);
    // `-Gis` (IEEE strictness) prevents dxc `-O3` from attaching LLVM `fast`
    // (`nnan ninf nsz`) flags to float ops in replacement shaders, preserving
    // console `v_mul_legacy_f32` (`0 * Inf/NaN -> 0`) and signed-zero guards.
    command.args([
        "-nologo",
        "-T",
        profile,
        "-E",
        "main",
        "-HV",
        "2021",
        opt_flag,
        "-Gis",
        "-Qstrip_reflect",
        "-Qstrip_debug",
    ]);
    if let Some(size) = heap_size {
        // No -validator-version pin: dxc 1.8 (the current Windows SDK) rejects
        // 1.9, and the DXIL it emits is what every existing replacement uses.
        command.arg(format!("-DREVIVE_VIEW_HEAP_SIZE={size}u"));
    }
    if rt_counts {
        command.arg("-DREVIVE_RT_COUNTS=1");
    }
    let run = command
        .arg(from)
        .arg("-Fo")
        .arg(&part)
        .output()
        .map_err(|e| format!("dxc ({}) did not start: {e}; name the compiler in DXC", dxc.display()))?;
    if !run.status.success() {
        return Err(format!("{}:\n{}", from.display(), String::from_utf8_lossy(&run.stderr)));
    }
    std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))
}

/// How many dxc runs go at once. Large sources need no serial pass: dxc peaks
/// near 260 MB on the largest (3 MiB) source and near 110 MB on
/// `191ecaed66eea3b1`, so the default four workers stay near 1 GB. (#249 is the
/// driver's compiler at runtime, not dxc.)
fn parallel_jobs() -> usize {
    if let Ok(val) = std::env::var("REVIVE_DXC_JOBS")
        && let Ok(n) = val.trim().parse::<usize>()
    {
        return n.clamp(1, 16);
    }
    std::thread::available_parallelism().map_or(2, |n| n.get().min(4))
}

fn replacements() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let shaders = repo.join("shaders");
    let sources = shaders.join("replace");
    let out = repo.join("target").join("shader-replace");
    println!("cargo:rerun-if-changed={}", shaders.display());
    println!("cargo:rerun-if-changed={}", out.display());
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rerun-if-env-changed=REVIVE_DXC_JOBS");
    let mut files = source_files(&sources).unwrap_or_else(|e| {
        panic!(
            "{e}; include `shaders/replace` (also in sparse checkouts); refusing incomplete build"
        )
    });
    files.sort();
    std::fs::create_dir_all(&out).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    let mut include = None;
    newest_include(&shaders, &mut include);
    let mut failed: Vec<String> = Vec::new();
    // The diagnostics build's replacements keep their ray-tracing counters (`rt_count`,
    // `REVIVE_RT_COUNTS`), which only it reads; others compile them out. Both kinds of
    // build write the same folder, so the kind the counting ones were last made for is kept
    // in it (`rt-counts.txt`, shipped with the folder), and a change remakes them.
    let rt_counts = std::env::var_os("CARGO_FEATURE_DIAGNOSTICS").is_some();
    let counts_stamp = out.join("rt-counts.txt");
    let counts_word = if rt_counts { "diagnostics" } else { "release" };
    let counts_changed = std::fs::read_to_string(&counts_stamp).ok().as_deref().map(str::trim) != Some(counts_word);
    let compiler = dxc();
    let mut toolchain = String::new();
    if let Some(dir) = compiler.parent() {
        for component in [&compiler, &dir.join("dxcompiler.dll"), &dir.join("dxil.dll")] {
            if let Some(time) = modified(component) {
                println!("cargo:rerun-if-changed={}", component.display());
                toolchain.push_str(&format!("\n{} {time:?}", component.display()));
            }
        }
    }
    let version = compiler_version(&compiler);
    // Outside the directory copied to packages. Never ship local paths.
    let stamp = repo.join("target/shader-replace-dxc.txt");
    let recipe = shader_sources::recipe_id(include_str!("build.rs"));
    let identity = version.as_ref().map(|v| format!("{}\n{v}{toolchain}\n{recipe}", compiler.display())).unwrap_or_default();
    let compiler_changed = !shader_sources::same_compiler(&stamp, &identity);
    let mut jobs: Vec<(&Path, PathBuf, &'static str, Option<u32>, &'static str, bool)> = Vec::new();
    for path in &files {
        let (Some(name), Some(kind)) =
            (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str()))
        else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface" | "cbvs" | "srvs" | "tsrvs" | "tuavs") {
            continue;
        }
        let Some(profile) = profile(name) else {
            failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}", path.display()));
            continue;
        };
        let from = modified(path);
        if kind != "hlsl" {
            let to = out.join(format!("{name}.{kind}"));
            if modified(&to) < from
                && let Err(e) = std::fs::copy(path, &to)
            {
                failed.push(format!("{}: {e}", to.display()));
            }
            continue;
        }
        let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let uses_layout = source.lines().any(|line| line.trim() == "#include \"view_heap_layout.hlsli\"");
        let needs_nvidia_od = name == "191ecaed66eea3b1.compute";
        let counts = source.contains("REVIVE_RT_COUNTS");
        let variants: Vec<(PathBuf, Option<u32>, &str)> = [
            (out.clone(), uses_layout.then_some(1_000_000), "-O3"),
            (out.join("heap-2097152"), uses_layout.then_some(2_097_152), "-O3"),
        ]
        .into_iter()
        .chain(needs_nvidia_od.then(|| (out.join("nvidia-od"), uses_layout.then_some(1_000_000), "-Od")))
        .chain((needs_nvidia_od && uses_layout).then(|| {
            (out.join("nvidia-od").join("heap-2097152"), Some(2_097_152), "-Od")
        }))
        .collect();
        for (dir, heap_size, opt_flag) in variants {
            std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
            let to = dir.join(format!("{name}.dxil"));
            if !compiler_changed && !(counts && counts_changed)
                && modified(&to).is_some_and(|made| Some(made) >= from && Some(made) >= include)
            {
                continue;
            }
            jobs.push((path.as_path(), to, profile, heap_size, opt_flag, counts && rt_counts));
        }
    }
    if !jobs.is_empty() {
        warn_unless_release_dxc(&compiler, version.as_deref());
        // A failed switch must not leave the previous identity on mixed output.
        if compiler_changed && stamp.exists() {
            std::fs::remove_file(&stamp).expect("invalidate the replacement compiler stamp");
        }
        if counts_changed && counts_stamp.exists() {
            std::fs::remove_file(&counts_stamp).expect("invalidate the replacement diagnostics stamp");
        }
        // Every job runs in the pool (see `parallel_jobs`), largest first, so
        // the longest compiles never start last and run alone.
        jobs.sort_by_cached_key(|(from, ..)| std::cmp::Reverse(std::fs::metadata(from).map_or(0, |m| m.len())));
        let workers = parallel_jobs().min(jobs.len());
        let next = AtomicUsize::new(0);
        let compile_failed = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&(from, ref to, profile, heap_size, opt_flag, counts)) = jobs.get(index) else {
                            break;
                        };
                        if let Err(e) = compile(&compiler, from, to, profile, heap_size, opt_flag, counts) {
                            compile_failed.lock().unwrap().push((index, e));
                        }
                    }
                });
            }
        });
        let mut compile_failed = compile_failed.into_inner().unwrap();
        compile_failed.sort_by_key(|(index, _)| *index);
        failed.extend(compile_failed.into_iter().map(|(_, e)| e));
    }
    assert!(failed.is_empty(), "replacement shaders:\n{}", failed.join("\n"));
    if compiler_changed && !identity.is_empty() {
        std::fs::write(&stamp, identity).expect("record the replacement compiler");
    }
    if counts_changed {
        std::fs::write(&counts_stamp, counts_word).unwrap_or_else(|e| panic!("{}: {e}", counts_stamp.display()));
    }
}
