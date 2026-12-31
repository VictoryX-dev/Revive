//! `compile-shader-pack`: compiles the programs a title created on this
//! machine into the shader pack the replacement layer reads
//! (`vx_gpu::shader_replace::pack`, `shader-pack.bin`), without running the
//! title.
//!
//! The pipelines' folder holds every container the title made a shader of
//! (`created-shaders.bin`) and, beside them, the pipelines and which of those
//! drew. The command decodes each container's program, leaves out those a
//! pack must not hold, orders the rest so that the costliest come first, and
//! for the first `--top` of them that the translator can write as HLSL:
//!
//! 1. writes the program as HLSL from its whole container, which keeps the
//!    rules the translator has for single programs and the stage's signatures
//!    (`vx_shader::emit::translate_aot_hlsl_container`);
//! 2. compiles it twice with dxc, for the portable view heap and for the wide
//!    one (`-DHEAP_SLOTS=2097152`);
//! 3. puts each build in place of the program's translation as the layer
//!    would (`pack::placed`) and makes a pipeline of it on the host.
//!
//! A program any step fails for is left out: the title then runs its
//! translation, as it does without a pack. The pack is written beside its
//! final name and renamed, so a reader never sees half a file, and it is all
//! of this run's selection. Verified blocks for the same translator and host
//! are reused without running dxc or making their pipelines again.
//!
//! Left out before anything is compiled:
//!
//! - a program with a file of its own in the replacement folder, which the
//!   layer runs whatever a pack holds;
//! - a program pinned to a no-hoist translation.
//!
//! The pipeline catalogue only affects ranking and paired validation. A masked
//! pixel stage is translated from its original container independently of the
//! pack, so even a program with no recorded pipelines can supply the base PSO.
//!
//! What a launcher reads is on standard output, a line each, flushed:
//! `PACK progress <done> <total>`, `PACK stats <elapsed ms> <packed> <skipped>
//! <refused> <bytes>` and `PACK done <packed> <total> <path>`, or `PACK error
//! <why>` when the command fails, after `PACK empty` when what failed is that
//! no shader is recorded. A program is skipped when no build of it
//! was made (no HLSL for it, dxc failed) and refused when a build was made
//! and the layer or the host does not take it. `cancel` on standard input
//! stops the command at once with nothing written: its compilers are ended
//! and its scratch folder removed before the launcher, which gives a stopped
//! command a moment and then ends it, has to. Everything else goes to the log.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use vx_gpu::shader_replace::{self, pack};
use vx_shader::emit::host::{self, Host};
use vx_shader::emit::{self, HostShader};
use vx_shader::{Container, FourCC, HwStage, NativeProgram, native_programs};

/// How many programs a run compiles when `--top` says nothing.
pub const DEFAULT_TOP: usize = 512;

/// What the command line asks for.
#[derive(Debug, Default)]
pub struct Options {
    /// The cache folder (`--cache-dir`); the configured one without it.
    pub cache_dir: Option<PathBuf>,
    /// The pipelines' folder (`--pipelines-dir`); without it the one the
    /// environment names, else the cache's `pipelines`.
    pub pipelines_dir: Option<PathBuf>,
    /// The compiler (`--dxc`); looked for without it ([`DxcSearch`]).
    pub dxc: Option<PathBuf>,
    /// How many programs to compile, the costliest first; 0 for all.
    pub top: usize,
    /// How many programs are compiled at once; one a core without it.
    pub jobs: Option<NonZeroUsize>,
    /// A card-times report whose times order the programs (`--card-times`).
    pub card_times: Option<PathBuf>,
    /// The pack's path (`--output`); `shader-pack.bin` in the cache folder
    /// without it, where the layer looks first.
    pub output: Option<PathBuf>,
}

/// The containers of the shaders the title created (`pipeline::created`).
const SHADERS_FILE: &str = "created-shaders.bin";
const SHADERS_TAG: &[u8; 8] = b"VICPSHD1";

/// The containers of a shader catalogue: after the tag, each behind its
/// length. A file of another kind holds none, and the record a writer was cut
/// off in ends the reading, as it does for the layer.
fn containers(data: &[u8]) -> Vec<&[u8]> {
    let Some(mut rest) = data.strip_prefix(SHADERS_TAG.as_slice()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    while let Some((length, after)) = rest.split_first_chunk::<4>() {
        let Some(container) = after.get(..u32::from_le_bytes(*length) as usize) else {
            break;
        };
        out.push(container);
        rest = &after[container.len()..];
    }
    out
}

/// The hash the layer names a container's program by: the first eight bytes
/// of the container's BLAKE3, the sixteen digits of a replacement's file name.
fn hash_of(container: &[u8]) -> u64 {
    u64::from_be_bytes(
        blake3::hash(container).as_bytes()[..8]
            .try_into()
            .expect("8 bytes"),
    )
}

/// The program of a container that its translation is of: the first vertex,
/// pixel, compute or mesh program, as `vx_shader::emit::translate` takes it.
fn program(container: &[u8]) -> Result<NativeProgram, String> {
    let parsed = Container::parse(container).map_err(|e| e.to_string())?;
    let part = parsed.part(FourCC::DXIL).ok_or("no DXIL part")?;
    native_programs(part.data)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms
            )
        })
        .ok_or_else(|| "no vertex, pixel, compute or mesh program".to_owned())
}

/// What a program costs the host's compiler and its waves, for the order
/// without measured times: the bytes of its code by the registers it keeps
/// live (`vgprs`), so that of two programs as long the one under more register
/// pressure comes first, and one that uses no register still counts its code.
fn weight(code: usize, vgprs: u16) -> u64 {
    code as u64 * (u64::from(vgprs) + 16)
}

/// A container's program as the layer names it and its [`weight`]; none for a
/// container without a program of a stage the layer replaces.
fn decoded(container: &[u8]) -> Option<(u64, u8, u64)> {
    let program = program(container).ok()?;
    let stage = shader_replace::stage_name(program.stage).and_then(pack::stage_id)?;
    Some((
        hash_of(container),
        stage,
        weight(program.code.len(), program.vgprs),
    ))
}

/// A program a pack can hold, with what orders it among the others.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Candidate<'a> {
    hash: u64,
    stage: u8,
    container: &'a [u8],
    /// The GPU time a card-times report gives it, in milliseconds; zero
    /// without a report or a row of its own.
    ms: f64,
    used: pack::Use,
    weight: u64,
}

impl Candidate<'_> {
    fn key(&self) -> (u64, u8) {
        (self.hash, self.stage)
    }

    /// The program as a replacement's file names it: `<hash>.<stage>`.
    fn name(&self) -> String {
        format!(
            "{:016x}.{}",
            self.hash,
            pack::stage_of(self.stage).unwrap_or("stage")
        )
    }
}

/// Measured time always wins, then drawn programs ahead of speculative ones,
/// then [`weight`] across all stages (keeping heavy geometry shaders alongside
/// acyclic promoted pixel and compute shaders), then broader pipeline coverage.
fn hotter(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    b.ms.total_cmp(&a.ms)
        .then((b.used.drawn > 0).cmp(&(a.used.drawn > 0)))
        .then(b.weight.cmp(&a.weight))
        .then(b.used.pipelines.cmp(&a.used.pipelines))
        .then(a.key().cmp(&b.key()))
}

/// The candidates in the order of [`hotter`].
fn ranked(mut candidates: Vec<Candidate>) -> Vec<Candidate> {
    candidates.sort_by(hotter);
    candidates
}

/// The most candidates asked at once whether they can be written as HLSL.
const ASKED_AT_ONCE: usize = 64;

/// The first `top` of `ranked` that `emits`, in their order, and how many
/// ahead of the last of them do not: the programs the compiler is run for. A
/// `top` of zero takes all without asking (each is asked when it is compiled).
///
/// The translator does not write every program as HLSL (a stage it has no
/// form for, an operation it declines), and one it does not would take the
/// place of one it does. Candidates are asked a few at a time, as many as are
/// still wanted and at least one a worker, so that a run for the costliest
/// few does not translate the whole catalogue; which are taken depends on
/// neither that number nor the workers. Once `stop` says so (the command was
/// cancelled) no further candidate is asked, and what is returned is of no
/// use.
fn first_emittable<T: Copy + Sync>(
    threads: usize,
    ranked: &[T],
    top: usize,
    emits: impl Fn(&T) -> bool + Sync,
    stop: impl Fn() -> bool + Sync,
) -> (Vec<T>, usize) {
    if top == 0 {
        return (ranked.to_vec(), 0);
    }
    let mut taken = Vec::with_capacity(top.min(ranked.len()));
    let (mut passed, mut at) = (0, 0);
    while taken.len() < top && at < ranked.len() && !stop() {
        let most = ASKED_AT_ONCE.max(threads);
        let some = (top - taken.len()).clamp(threads.max(1), most);
        let some = &ranked[at..ranked.len().min(at + some)];
        at += some.len();
        let can = across(threads, some, || (), |(), item| !stop() && emits(item));
        for (item, can) in some.iter().zip(can) {
            if taken.len() == top {
                break;
            }
            if can {
                taken.push(*item);
            } else {
                passed += 1;
            }
        }
    }
    (taken, passed)
}

/// Maximum generated HLSL source bytes eligible for AOT DXC `-O3` packing on
/// compute and pixel stages. Larger structured/switch lifts tend to trigger
/// multi-megabyte loop-unroll expansion in DXC and multi-minute driver PSO
/// compilation stalls.
const MAX_AOT_HLSL_BYTES: usize = 320 * 1024;

/// Maximum generated HLSL source bytes eligible for AOT DXC `-O3` packing on
/// vertex (`vs_6_6`) and mesh (`ms_6_6`) stages. Straight-line / bounded mesh
/// lifts (e.g. multi-attribute skinning / geometry meshlets) routinely exceed
/// 320 KiB of HLSL text while compiling under [`DXC_LIMIT`] to compact `<128 KiB`
/// DXIL containers still gated by [`MAX_PACKED_DXIL_BYTES`].
const MAX_AOT_VS_MS_HLSL_BYTES: usize = 1280 * 1024;

/// Maximum compiled DXIL container bytes accepted into `shader-pack.bin`.
/// Keeps multi-megabyte DXC `-O3` unroll explosions out of driver PSO creation
/// and GPU instruction caches.
const MAX_PACKED_DXIL_BYTES: usize = 256 * 1024;

/// Whether the translator writes a candidate's program as eligible AOT HLSL:
/// - Compute and pixel programs must stay within [`MAX_AOT_HLSL_BYTES`], have
///   zero `t252` / `t253` raw descriptor-table fallback (where DXC `-O3` would
///   lose `vx-shader`'s SGPR first-lane descriptor scalarization), and be
///   acyclic (`!aot.hlsl.contains("[loop] while")`) so DXC `-O3` cannot hoist
///   live values across loop back-edges or state-machine switches (preserving
///   `vx-shader`'s cross-block VGPR rematerialization on RDNA 4 `wave64`).
/// - Vertex (`vs_6_6`) and mesh (`ms_6_6`) programs do not emit `heap_first_lane`
///   scalarization and mesh shaders cap root parameters at 28 DWORDs (retaining
///   `t252` alongside promoted SRVs), so they allow `t252` / `t253` up to
///   [`MAX_AOT_VS_MS_HLSL_BYTES`].
fn aot_eligible(aot: &emit::AotHlslProgram) -> bool {
    if matches!(aot.profile, "vs_6_6" | "ms_6_6") {
        aot.hlsl.len() <= MAX_AOT_VS_MS_HLSL_BYTES
    } else {
        aot.hlsl.len() <= MAX_AOT_HLSL_BYTES
            && !aot.hlsl.contains("register(t252")
            && !aot.hlsl.contains("register(t253")
            && !aot.hlsl.contains("[loop] while")
    }
}

fn emits(job: &Candidate) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        emit::translate_aot_hlsl_container(job.container).is_ok_and(|aot| aot_eligible(&aot))
    }))
    .unwrap_or(false)
}

/// Select before splitting hits from misses so cached work consumes the same
/// budget as new work. Drop blocks for programs that fell out of the selection.
fn select_jobs<'a>(
    threads: usize,
    ranked: &[Candidate<'a>],
    top: usize,
    mut reusable: HashMap<(u64, u8), pack::Packed>,
) -> (Vec<Candidate<'a>>, Vec<pack::Packed>, usize) {
    let (mut jobs, passed) = first_emittable(
        threads,
        ranked,
        top,
        |job| reusable.contains_key(&job.key()) || emits(job),
        cancelled,
    );
    let mut entries = Vec::new();
    jobs.retain(|job| match reusable.remove(&job.key()) {
        Some(entry) => {
            entries.push(entry);
            false
        }
        None => true,
    });
    (jobs, entries, passed)
}

/// The GPU time a card-times report (`REVIVE_CARD_TIMES_FILE`) gives each
/// program, in milliseconds, summed over its rows and the file's reports. A
/// row is the time, two more numbers and a name with tabs between; the name
/// says its programs each as a stage's name and the sixteen digits of the
/// hash (`draws: vertex <hash> + pixel <hash>`, `compute <hash>`,
/// `<name> [<stage> <hash>]`). Lines of another shape say nothing.
fn card_times(text: &str) -> HashMap<(u64, u8), f64> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let mut fields = line.splitn(4, '\t');
        let Some(ms) = fields
            .next()
            .and_then(|field| field.trim().parse::<f64>().ok())
        else {
            continue;
        };
        let Some(name) = fields.nth(2) else { continue };
        if !ms.is_finite() || ms <= 0.0 {
            continue;
        }
        let mut words = name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .peekable();
        while let Some(word) = words.next() {
            let Some(stage) = pack::stage_id(word) else {
                continue;
            };
            let hash = words
                .peek()
                .filter(|digits| digits.len() == 16)
                .and_then(|digits| u64::from_str_radix(digits, 16).ok());
            if let Some(hash) = hash {
                *out.entry((hash, stage)).or_insert(0.0) += ms;
            }
        }
    }
    out
}

/// The pipelines' folder of cache folder `cache`: the one the environment
/// names (`named`, `REVIVE_PIPELINE_CACHE_DIR`), as for a run, else the
/// cache's `pipelines`.
fn pipelines_dir(cache: &Path, named: Option<&OsStr>) -> PathBuf {
    vx_core::config::pipelines_override(named, None)
        .map_or_else(|| cache.join("pipelines"), |(dir, _)| dir)
}

/// The compiler's file name.
const DXC_NAME: &str = if cfg!(windows) { "dxc.exe" } else { "dxc" };

/// Where the compiler is looked for, in the order of the fields: the first
/// place that has one gives it.
#[derive(Debug, Default)]
struct DxcSearch {
    /// `--dxc`: this file or the command stops, nowhere else is looked.
    named: Option<PathBuf>,
    /// `DXC`, a file or a name on the path, as the build's script reads it.
    env: Option<PathBuf>,
    /// The folder of this program, where a package puts its compiler.
    beside: Option<PathBuf>,
    /// The `bin` folders of installed Windows SDKs; the newest version with a
    /// 64-bit compiler is taken.
    kits: Vec<PathBuf>,
    /// `PATH`.
    path: Option<OsString>,
}

impl DxcSearch {
    /// The search of this process, with what `--dxc` named.
    fn of_process(named: Option<&Path>) -> Self {
        let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        Self {
            named: named.map(Path::to_owned),
            env: set("DXC").map(PathBuf::from),
            beside: std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_owned)),
            kits: ["ProgramFiles(x86)", "ProgramFiles"]
                .into_iter()
                .filter_map(set)
                .map(|root| {
                    PathBuf::from(root)
                        .join("Windows Kits")
                        .join("10")
                        .join("bin")
                })
                .collect(),
            path: set("PATH"),
        }
    }

    /// The file `name` in the first folder of the path that has it.
    fn on_path(&self, name: &OsStr) -> Option<PathBuf> {
        std::env::split_paths(self.path.as_deref()?)
            .map(|dir| dir.join(name))
            .find(|file| file.is_file())
    }

    /// The compiler, or what to do to have one.
    fn find(&self) -> Result<PathBuf, String> {
        if let Some(named) = &self.named {
            return if named.is_file() {
                Ok(if named.components().count() == 1 {
                    std::env::current_dir()
                        .map(|cwd| cwd.join(named))
                        .unwrap_or_else(|_| PathBuf::from(".").join(named))
                } else {
                    named.clone()
                })
            } else {
                Err(format!("No dxc compiler at {} (--dxc).", named.display()))
            };
        }
        if let Some(env) = &self.env {
            if env.is_file() {
                return Ok(env.clone());
            }
            // A bare name, as `DXC=dxc`: the path's.
            let bare = env.components().count() == 1;
            let found = bare
                .then(|| {
                    self.on_path(env.as_os_str())
                        .or_else(|| self.on_path(env.with_extension("exe").as_os_str()))
                })
                .flatten();
            if let Some(found) = found {
                return Ok(found);
            }
            tracing::warn!(
                "shader pack: DXC names {}, which is no file; looking elsewhere",
                env.display()
            );
        }
        if let Some(beside) = self
            .beside
            .as_ref()
            .map(|dir| dir.join(DXC_NAME))
            .filter(|file| file.is_file())
        {
            return Ok(beside);
        }
        if let Some((_, kit)) = self
            .kits
            .iter()
            .filter_map(|bin| newest_kit(bin))
            .max_by(|a, b| a.0.cmp(&b.0))
        {
            return Ok(kit);
        }
        self.on_path(OsStr::new(DXC_NAME)).ok_or_else(|| {
            format!(
                "No dxc compiler found. Name one with --dxc <path> or DXC, put {DXC_NAME} beside this program, \
                 or install the Windows SDK."
            )
        })
    }
}

/// The 64-bit compiler of the newest SDK version under a Windows SDK's `bin`
/// folder, with that version: the folders are named by version (`10.0.x.y`),
/// compared number by number and not as text.
fn newest_kit(bin: &Path) -> Option<(Vec<u32>, PathBuf)> {
    std::fs::read_dir(bin)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let version = name
                .split('.')
                .map(|number| number.parse().ok())
                .collect::<Option<Vec<u32>>>()?;
            let compiler = entry.path().join("x64").join(DXC_NAME);
            (version.first() == Some(&10) && compiler.is_file()).then_some((version, compiler))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
}

/// The compiler's arguments for one build of `source` into `to`: the target
/// profile, entry `main`, HLSL 2021, full optimisation with IEEE strictness
/// (`-Gis`: no fast-math flags, so a product with zero and a signed zero stay
/// as the console computes them, as for the folder's replacements), warnings
/// as errors (`-WX`: the translator's HLSL compiles without one, so a warning
/// is a source it did not mean and the program is left out), and no
/// reflection, which the layer does not read. The wide build is the same
/// source with the heap's size defined.
fn dxc_args(profile: &str, wide: bool, source: &Path, to: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "-nologo",
        "-T",
        profile,
        "-E",
        "main",
        "-HV",
        "2021",
        "-O3",
        "-Gis",
        "-WX",
        "-Qstrip_reflect",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    if wide {
        args.push(format!("-DHEAP_SLOTS={}", pack::WIDE_HEAP_SLOTS).into());
    }
    args.push("-Fo".into());
    args.push(to.into());
    args.push(source.into());
    args
}

/// Whether dxc target `profile` is one of the stage: `vs_6_6` for a vertex
/// program and so on. Anything else is not handed to the compiler.
fn profile_fits(profile: &str, stage: u8) -> bool {
    let prefix = match pack::stage_of(stage) {
        Some("vertex") => "vs_",
        Some("pixel") => "ps_",
        Some("compute") => "cs_",
        Some("mesh") => "ms_",
        _ => return false,
    };
    profile.strip_prefix(prefix).is_some_and(|version| {
        !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit() || b == b'_')
    })
}

/// How long one run of the compiler may take. Programs that exceed this
/// per-invocation budget are skipped cleanly so a single pathological CFG
/// cannot stall warm-up for minutes.
const DXC_LIMIT: Duration = Duration::from_secs(45);

/// Set when the launcher asked the command to stop (`cancel` on standard
/// input): no further program is begun and the running compilers are ended.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// Set once atomic pack writing begins so a late `cancel` on stdin does not
/// tear down the final rename or misreport a completed write.
static WRITING: AtomicBool = AtomicBool::new(false);

fn cancelled() -> bool {
    CANCEL.load(Ordering::SeqCst)
}

/// The compilers running now, each counted from before it starts until it has
/// ended: [`stop_now`] leaves once there is none.
static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// One compiler in [`RUNNING`].
struct Running;

impl Running {
    fn begin() -> Self {
        RUNNING.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The first line of what a compiler said that says anything, cut to a
/// length a log line takes.
fn first_line(said: &str) -> String {
    said.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("it said nothing")
        .chars()
        .take(240)
        .collect()
}

/// Runs the compiler with `args`, its errors kept in `log`. Ends it when it
/// runs past `limit` or the command is cancelled.
fn compile(dxc: &Path, args: &[OsString], log: &Path, limit: Duration) -> Result<(), String> {
    let errors = std::fs::File::create(log).map_err(|e| format!("{}: {e}", log.display()))?;
    let mut command = Command::new(dxc);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(errors);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // CREATE_NO_WINDOW: no console window comes up beside a launcher for each run.
        command.creation_flags(0x0800_0000);
    }
    // Counted, then asked: either this sees the cancel and starts nothing, or the cancel sees
    // this one running and waits for its end.
    let _running = Running::begin();
    if cancelled() {
        return Err("cancelled".to_owned());
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("dxc ({}) did not start: {e}", dxc.display()))?;
    let started = Instant::now();
    let status = loop {
        let stop = match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if cancelled() => "cancelled".to_owned(),
            Ok(None) if started.elapsed() > limit => format!("dxc ran past {} s", limit.as_secs()),
            Ok(None) => {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            Err(e) => format!("dxc: {e}"),
        };
        let _ = child.kill();
        let _ = child.wait();
        return Err(stop);
    };
    if status.success() {
        return Ok(());
    }
    let said = std::fs::read(log).unwrap_or_default();
    let code = status
        .code()
        .map_or_else(|| "no code".to_owned(), |code| format!("code {code}"));
    Err(format!(
        "dxc failed ({code}): {}",
        first_line(&String::from_utf8_lossy(&said))
    ))
}

/// The folder the compiler's sources and outputs are in while the command
/// runs: one a process, under the temporary folder, removed at the end.
struct Scratch(PathBuf);

/// What the scratch folders are named by, before the process number.
const SCRATCH_PREFIX: &str = "victoryx-shader-pack-";

/// How long a scratch folder nothing writes to is left: a run adds and removes
/// files in its own all the time, so one this old is of a run that was ended
/// from outside before it could remove it.
const SCRATCH_KEPT: Duration = Duration::from_secs(24 * 60 * 60);

/// Removes the scratch folders under `temp` that nothing has changed for
/// `kept`: megabytes of HLSL a run could not take with it.
fn sweep(temp: &Path, kept: Duration) {
    let Ok(entries) = std::fs::read_dir(temp) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(SCRATCH_PREFIX));
        let idle = entry
            .metadata()
            .ok()
            .filter(|meta| meta.is_dir())
            .and_then(|meta| meta.modified().ok())
            .and_then(|at| at.elapsed().ok());
        if ours && idle.is_some_and(|idle| idle >= kept) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

impl Scratch {
    fn new() -> std::io::Result<Self> {
        let temp = std::env::temp_dir();
        sweep(&temp, SCRATCH_KEPT);
        Self::at(temp.join(format!("{SCRATCH_PREFIX}{}", std::process::id())))
    }

    /// An empty folder at `dir`: what a process of the same number left there
    /// goes first.
    fn at(dir: PathBuf) -> std::io::Result<Self> {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The scratch folder, for [`device_failed`] and [`stop_now`], which end the
/// process where it stands.
static SCRATCH: OnceLock<PathBuf> = OnceLock::new();

/// Said when the command was cancelled.
const CANCELLED: &str = "Cancelled. No pack was written.";

/// Ends a cancelled command now: the workers end their compilers as soon as
/// they see the cancel, this waits for those (a moment at most), removes the
/// scratch folder, says so and leaves. The translations in flight are not
/// waited for: nothing interrupts one, the largest take seconds, and the
/// launcher ends a command that is still there a moment after it asked,
/// which would leave the folder and the compilers behind.
///
/// Whoever comes second (the listener and the command's own thread can both
/// see the cancel) waits here for the first to leave.
fn stop_now() -> ! {
    static LEAVING: Mutex<()> = Mutex::new(());
    let _first = LEAVING.lock().unwrap_or_else(|e| e.into_inner());
    let asked = Instant::now();
    while RUNNING.load(Ordering::SeqCst) != 0 && asked.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(2));
    }
    if let Some(dir) = SCRATCH.get() {
        let _ = std::fs::remove_dir_all(dir);
    }
    say(&format!("PACK error {CANCELLED}"));
    vx_core::stdio::finish();
    std::process::exit(1)
}

/// How the reason of a program the translator does not write as HLSL begins.
const NO_HLSL: &str = "no HLSL";

/// What became of one program.
#[derive(Debug)]
enum Outcome {
    Packed(pack::Packed),
    /// No build of it was made: why.
    Skipped(String),
    /// A build was made and is not one the title can run: why.
    Refused(String),
}

/// The counts the last lines give.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Tally {
    packed: usize,
    skipped: usize,
    refused: usize,
}

/// Representative partner shaders recorded in `created-pipelines.bin` (`VICPSOS1`)
/// for hardware graphics / mesh D3D12 PSO verification during pack compilation.
const PIPELINES_FILE: &str = "created-pipelines.bin";
const PIPELINES_TAG: &[u8; 8] = b"VICPSOS1";
const MAX_PAIRED_CHECKS: usize = 2;

/// Parses `created-pipelines.bin` (`VICPSOS1`) and returns up to
/// [`MAX_PAIRED_CHECKS`] unique paired `(partner_hash, partner_pack_stage)`
/// records for each `(hash, pack_stage)` appearing in a vertex+pixel or
/// mesh+pixel pipeline.
fn paired_partners(bytes: &[u8]) -> HashMap<(u64, u8), Vec<(u64, u8)>> {
    let mut out: HashMap<(u64, u8), Vec<(u64, u8)>> = HashMap::new();
    let Some(mut rest) = bytes.strip_prefix(PIPELINES_TAG.as_slice()) else {
        return out;
    };
    let [Some(vs_id), Some(ps_id), Some(ms_id)] =
        [pack::stage_id("vertex"), pack::stage_id("pixel"), pack::stage_id("mesh")]
    else {
        return out;
    };
    let map_cat_stage = |cat_stage: u8| match cat_stage {
        0 => Some(vs_id),
        1 => Some(ps_id),
        7 => Some(ms_id),
        _ => None,
    };
    let mut add_pair = |a: (u64, u8), b: (u64, u8)| {
        let list = out.entry(a).or_default();
        if list.len() < MAX_PAIRED_CHECKS && !list.contains(&b) {
            list.push(b);
        }
    };
    while let Some((len, after)) = rest.split_first_chunk::<4>() {
        let Some((body, after)) = after.split_at_checked(u32::from_le_bytes(*len) as usize) else {
            break;
        };
        rest = after;
        let Some((&count, mut shaders)) = body.split_first() else {
            continue;
        };
        let need = usize::from(count).saturating_mul(9);
        if shaders.len() <= need {
            // A valid record always carries the stream byte after its shader list.
            continue;
        }
        let mut geom: Option<(u64, u8)> = None;
        let mut pixel: Option<(u64, u8)> = None;
        let mut ok = true;
        for _ in 0..count {
            let Some((&cat_stage, after_stage)) = shaders.split_first() else {
                ok = false;
                break;
            };
            let Some((hash_bytes, after_hash)) = after_stage.split_first_chunk::<8>() else {
                ok = false;
                break;
            };
            shaders = after_hash;
            let hash = u64::from_le_bytes(*hash_bytes);
            if let Some(pack_stage) = map_cat_stage(cat_stage) {
                if pack_stage == ps_id {
                    pixel = Some((hash, ps_id));
                } else {
                    geom = Some((hash, pack_stage));
                }
            }
        }
        if ok && let (Some(g), Some(p)) = (geom, pixel) {
            add_pair(g, p);
            add_pair(p, g);
        }
    }
    out
}

/// Shared, lazily populated cache of partner stage translations for hardware
/// paired-PSO checks against `created-pipelines.bin`.
#[derive(Default)]
struct PairedStages<'a> {
    partners: HashMap<(u64, u8), Vec<(u64, u8)>>,
    containers: HashMap<(u64, u8), &'a [u8]>,
    /// Cached `(plain, lists)` translations for partner shaders so each partner
    /// is translated at most once across all worker threads.
    translated: Mutex<HashMap<(u64, u8), Option<Arc<Vec<HostShader>>>>>,
}

impl<'a> PairedStages<'a> {
    fn load(pipelines_dir: &Path, containers: &HashMap<(u64, u8), &'a [u8]>) -> Self {
        let partners = std::fs::read(pipelines_dir.join(PIPELINES_FILE))
            .map(|bytes| paired_partners(&bytes))
            .unwrap_or_default();
        if partners.is_empty() {
            return Self::default();
        }
        let needed: HashSet<(u64, u8)> = partners
            .values()
            .flatten()
            .copied()
            .filter(|k| containers.contains_key(k))
            .collect();
        let kept = needed
            .into_iter()
            .filter_map(|k| containers.get(&k).map(|&c| (k, c)))
            .collect();
        Self {
            partners,
            containers: kept,
            translated: Mutex::new(HashMap::new()),
        }
    }

    fn variants(&self, key: (u64, u8)) -> Option<Arc<Vec<HostShader>>> {
        if let Some(cached) = self
            .translated
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        {
            return cached;
        }
        let container = self.containers.get(&key).copied();
        let built = container.and_then(|raw| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut out = Vec::with_capacity(2);
                if let Ok(plain) = emit::translate(raw) {
                    out.push(plain);
                }
                if let Ok(lists) = emit::translate_with_lists(raw) {
                    out.push(lists);
                }
                (!out.is_empty()).then(|| Arc::new(out))
            }))
            .ok()
            .flatten()
        });
        let mut guard = self.translated.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry(key).or_insert_with(|| built.clone()).clone()
    }
}

/// Hardware D3D12 PSO creation for a real `(geometry_stage, pixel_stage)` pair.
fn paired_pipeline_of(
    device: &Host,
    shader: &HostShader,
    partner: &HostShader,
) -> Result<(), String> {
    match (shader.stage, partner.stage) {
        (HwStage::Vs, HwStage::Ps) => device.pipeline(shader, partner).map(drop),
        (HwStage::Ms, HwStage::Ps) => device.mesh_pipeline(shader, partner).map(drop),
        (HwStage::Ps, HwStage::Vs) => device.pipeline(partner, shader).map(drop),
        (HwStage::Ps, HwStage::Ms) => device.mesh_pipeline(partner, shader).map(drop),
        _ => Ok(()),
    }
}

/// A pipeline of `shader` alone on the host, with a stub for the stage it
/// needs beside it: what `translate --pipelines` makes of a translation.
fn pipeline_of(device: &Host, stub_ps: &HostShader, shader: &HostShader) -> Result<(), String> {
    match shader.stage {
        HwStage::Vs => device.pipeline(shader, stub_ps).map(drop),
        HwStage::Cs => device.compute_pipeline(shader).map(drop),
        HwStage::Ms => device.mesh_pipeline(shader, stub_ps).map(drop),
        _ => host::stub_vs(shader).and_then(|vs| device.pipeline(&vs, shader).map(drop)),
    }
}

/// One program from its container to its entry: HLSL, the two builds, the
/// layer's checks of them and a pipeline of each on the host. `device` is the
/// worker's device with a stub pixel shader, if it has one.
fn build(
    job: &Candidate,
    dxc: &Path,
    scratch: &Path,
    device: Option<&(Host, HostShader)>,
    paired: Option<&PairedStages<'_>>,
) -> Outcome {
    let aot = match emit::translate_aot_hlsl_container(job.container) {
        Ok(aot) => aot,
        Err(why) => return Outcome::Skipped(format!("{NO_HLSL}: {why}")),
    };
    if !aot_eligible(&aot) {
        return Outcome::Skipped(format!(
            "{NO_HLSL}: looped control flow, unpromoted t252/t253 raw table, or exceeds HLSL budget"
        ));
    }
    if !profile_fits(aot.profile, job.stage) {
        return Outcome::Skipped(format!(
            "{NO_HLSL}: profile {} is not of its stage",
            aot.profile
        ));
    }
    // The translation the builds stand in for, before the compiler is run for nothing.
    let lists = match emit::translate_with_lists(job.container) {
        Ok(lists) => lists,
        Err(e) => return Outcome::Skipped(format!("no translation: {e}")),
    };
    let plain = match lists.stage {
        HwStage::Cs => None,
        _ => match emit::translate(job.container) {
            Ok(plain) => Some(plain.root_dwords()),
            Err(e) => return Outcome::Skipped(format!("no translation: {e}")),
        },
    };
    let name = job.name();
    let file = |ending: &str| scratch.join(format!("{name}.{ending}"));
    let (source, log) = (file("hlsl"), file("log"));
    let outputs = [file("portable.dxil"), file("wide.dxil")];
    let compiled = std::fs::write(&source, &aot.hlsl)
        .map_err(|e| format!("{}: {e}", source.display()))
        .and_then(|()| {
            let mut builds = Vec::with_capacity(2);
            for (wide, to) in [false, true].into_iter().zip(&outputs) {
                compile(
                    dxc,
                    &dxc_args(aot.profile, wide, &source, to),
                    &log,
                    DXC_LIMIT,
                )?;
                builds.push(
                    std::fs::read(to).map_err(|e| format!("dxc wrote no {}: {e}", to.display()))?,
                );
            }
            Ok(builds)
        });
    for path in [&source, &log].into_iter().chain(&outputs) {
        let _ = std::fs::remove_file(path);
    }
    let [raw_1m, raw_2m]: [Vec<u8>; 2] = match compiled.map(TryInto::try_into) {
        Ok(Ok(builds)) => builds,
        Ok(Err(_)) => return Outcome::Skipped("dxc: not two builds".to_owned()),
        Err(why) => return Outcome::Skipped(why),
    };
    let dxil_1m = match emit::align_aot_signatures(&raw_1m, &lists.dxil) {
        Ok(aligned) => aligned,
        Err(why) => return Outcome::Refused(format!("portable build: signature alignment: {why}")),
    };
    let dxil_2m = match emit::align_aot_signatures(&raw_2m, &lists.dxil) {
        Ok(aligned) => aligned,
        Err(why) => return Outcome::Refused(format!("wide build: signature alignment: {why}")),
    };
    let max_dxil = dxil_1m.len().max(dxil_2m.len());
    if max_dxil > MAX_PACKED_DXIL_BYTES
        || (max_dxil > 128 * 1024 && max_dxil > lists.dxil.len().saturating_mul(2))
    {
        return Outcome::Skipped(format!(
            "dxil size: {max_dxil} bytes exceeds pack I-cache/driver budget (translated {} bytes)",
            lists.dxil.len()
        ));
    }
    let entry = pack::Entry {
        hash: job.hash,
        stage: job.stage,
        dxil_1m,
        dxil_2m,
        cbvs: aot.cbvs,
        srvs: aot.srvs,
        tsrvs: aot.tsrvs,
        tuavs: aot.tuavs,
    };
    let placed = match pack::placed(&entry, &lists, plain) {
        Ok(placed) => placed,
        Err(why) => return Outcome::Refused(why),
    };
    let Some((device, stub_ps)) = device else {
        return Outcome::Refused("pipeline: no device to make one on".to_owned());
    };
    for (name, shader) in ["portable", "wide"].into_iter().zip(&placed) {
        if let Err(why) = pipeline_of(device, stub_ps, shader) {
            // Whether the host makes one of the translation says whose fault it is; the
            // build stays out either way, since nothing showed that it runs.
            return Outcome::Refused(match pipeline_of(device, stub_ps, &lists) {
                Ok(()) => format!("pipeline: the host refuses the {name} build: {why}"),
                Err(_) => format!(
                    "pipeline: none is made of the program alone, the {name} build is untried: {why}"
                ),
            });
        }
    }
    if let Some(paired) = paired
        && let Some(partners) = paired.partners.get(&(job.hash, job.stage))
    {
        for &(partner_hash, partner_stage) in partners {
            let Some(variants) = paired.variants((partner_hash, partner_stage)) else {
                continue;
            };
            // Pick a partner variant (`plain` first, else `lists`) with which the
            // baseline translation links and fits the D3D12 64-DWORD root signature.
            let Some(partner) = variants
                .iter()
                .find(|p| paired_pipeline_of(device, &lists, p).is_ok())
            else {
                continue;
            };
            for (name, shader) in ["portable", "wide"].into_iter().zip(&placed) {
                if let Err(why) = paired_pipeline_of(device, shader, partner) {
                    let pstage = pack::stage_of(partner_stage).unwrap_or("stage");
                    return Outcome::Refused(format!(
                        "paired pipeline ({partner_hash:016x}.{pstage}): the host refuses the {name} build: {why}"
                    ));
                }
            }
        }
    }
    match entry.pack() {
        Ok(packed) => Outcome::Packed(packed),
        Err(why) => Outcome::Refused(why),
    }
}

/// `each` of every item on `threads` workers, in the items' order; `state`
/// makes what a worker keeps between its items, on the worker's own thread.
fn across<T: Sync, S, R: Send>(
    threads: usize,
    items: &[T],
    state: impl Fn() -> S + Sync,
    each: impl Fn(&mut S, &T) -> R + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let mut out: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads.clamp(1, items.len().max(1)))
            .map(|_| {
                scope.spawn(|| {
                    let mut state = state();
                    let mut mine = Vec::new();
                    loop {
                        let at = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(at) else { break };
                        mine.push((at, each(&mut state, item)));
                    }
                    mine
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("a worker panicked"))
            .collect()
    });
    out.sort_unstable_by_key(|&(at, _)| at);
    out.into_iter().map(|(_, result)| result).collect()
}

/// A line for the launcher, out at once.
fn say(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

/// Said before the error when no shader is recorded: nothing went wrong, the
/// title has yet to be played.
const EMPTY_LINE: &str = "PACK empty";

fn progress_line(done: usize, total: usize) -> String {
    format!("PACK progress {done} {total}")
}

fn stats_line(elapsed_ms: u128, tally: Tally, bytes: u64) -> String {
    format!(
        "PACK stats {elapsed_ms} {} {} {} {bytes}",
        tally.packed, tally.skipped, tally.refused
    )
}

fn done_line(packed: usize, total: usize, output: &Path) -> String {
    format!("PACK done {packed} {total} {}", output.display())
}

/// The line a failed command ends with: why, on one line.
pub fn error_line(error: &anyhow::Error) -> String {
    format!("PACK error {error:#}").replace(['\r', '\n'], " ")
}

/// What a lost graphics device does to the command: says so and ends it. No
/// pack is written, the one that was there stays.
fn device_failed(why: &str) -> ! {
    CANCEL.store(true, Ordering::SeqCst);
    let asked = Instant::now();
    while RUNNING.load(Ordering::SeqCst) != 0 && asked.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(2));
    }
    let detail: String = why
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(240)
        .collect();
    say(&format!(
        "PACK error Graphics device failure while compiling. {detail}"
    ));
    if let Some(dir) = SCRATCH.get() {
        let _ = std::fs::remove_dir_all(dir);
    }
    vx_core::stdio::finish();
    std::process::exit(1)
}

/// The part of a reason that programs share, for counting them: up to its
/// first colon, after the build it is of.
fn kind_of(why: &str) -> &str {
    let why = ["portable build: ", "wide build: "]
        .iter()
        .find_map(|build| why.strip_prefix(build))
        .unwrap_or(why);
    why.split(':').next().unwrap_or(why).trim()
}

/// Compiles the pack. See the module's text.
pub fn run(options: Options) -> Result<()> {
    let started = Instant::now();
    say(&progress_line(0, 0));
    let cache = match &options.cache_dir {
        Some(dir) => dir.clone(),
        None => vx_core::Config::load()?.cache_dir,
    };
    let pipelines = options.pipelines_dir.clone().unwrap_or_else(|| {
        pipelines_dir(
            &cache,
            std::env::var_os("REVIVE_PIPELINE_CACHE_DIR").as_deref(),
        )
    });
    let output = options
        .output
        .clone()
        .unwrap_or_else(|| cache.join(pack::FILE_NAME));
    let file = pipelines.join(SHADERS_FILE);
    let data = match std::fs::read(&file) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            say(EMPTY_LINE);
            anyhow::bail!(
                "No shader catalogue in {}. Play once to record shaders.",
                pipelines.display()
            )
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    let containers = containers(&data);
    if containers.is_empty() {
        say(EMPTY_LINE);
        anyhow::bail!(
            "The shader catalogue in {} holds no shader. Play once to record shaders.",
            pipelines.display()
        );
    }
    let times = match &options.card_times {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            card_times(&text)
        }
        None => HashMap::new(),
    };
    // The folder's files first, then the device: the translations, and the identity the pack
    // is tied to, are this host's from here on.
    shader_replace::open().map_err(anyhow::Error::msg)?;
    vx_gpu::on_failure(device_failed);
    anyhow::ensure!(
        pack::host_ready(),
        "No Direct3D 12 device. The pack is compiled for this machine's GPU and checked on it."
    );
    let abi = pack::translator_abi();
    let catalogue = pack::catalogue(&pipelines)
        .with_context(|| format!("reading the pipeline catalogue in {}", pipelines.display()))?;
    let threads = options.jobs.map_or_else(
        || std::thread::available_parallelism().map_or(4, NonZeroUsize::get),
        NonZeroUsize::get,
    );

    let programs = across(
        threads,
        &containers,
        || (),
        |(), container| decoded(container),
    );
    let mut seen = HashSet::new();
    let mut by_key: HashMap<(u64, u8), &[u8]> = HashMap::new();
    let (mut pinned, mut loose) = (0, 0);
    let mut candidates = Vec::new();
    for (&container, program) in containers.iter().zip(programs) {
        let Some((hash, stage, weight)) = program else {
            continue;
        };
        if !seen.insert((hash, stage)) {
            continue;
        }
        by_key.insert((hash, stage), container);
        // Shaders explicitly pinned to `NoHoist` / `NoHoistWide` in `vx-shader`
        // avoid loop-invariant hoisting to protect hot-loop VGPR pressure.
        if emit::is_no_hoist_pinned(hash) {
            pinned += 1;
            continue;
        }
        if pack::covered(hash, stage) {
            loose += 1;
            continue;
        }
        let ms = times.get(&(hash, stage)).copied().unwrap_or(0.0);
        candidates.push(Candidate {
            hash,
            stage,
            container,
            ms,
            used: catalogue.of(hash, stage),
            weight,
        });
    }
    let (programs, fit) = (seen.len(), candidates.len());
    tracing::info!(
        "shader pack: {} containers, {programs} programs, {fit} a pack can hold ({loose} have a file of their own, {pinned} pinned no-hoist)",
        containers.len(),
    );
    let _ = std::thread::Builder::new()
        .name("pack-cancel".into())
        .spawn(|| {
            for line in std::io::stdin().lines() {
                match line {
                    Ok(line) if line.trim() == "cancel" => {
                        if !WRITING.load(Ordering::SeqCst) {
                            CANCEL.store(true, Ordering::SeqCst);
                            stop_now()
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        });
    let ranked = ranked(candidates);
    let reusable = if output.is_file() {
        pack::read_reusable(&output, &abi)
    } else {
        HashMap::new()
    };
    let (jobs, mut entries, passed) = select_jobs(threads, &ranked, options.top, reusable);
    if cancelled() {
        stop_now();
    }
    let reused = entries.len();
    let total = reused + jobs.len();
    tracing::info!(
        "shader pack: selected {total}, reusing {reused}, passed over {passed} without eligible HLSL"
    );
    say(&progress_line(reused, total));

    let outcomes = if jobs.is_empty() {
        Vec::new()
    } else {
        let dxc = DxcSearch::of_process(options.dxc.as_deref())
            .find()
            .map_err(anyhow::Error::msg)?;
        let paired = PairedStages::load(&pipelines, &by_key);
        compile_jobs(&jobs, threads, &dxc, &paired, reused)?
    };
    if cancelled() {
        stop_now();
    }

    let mut tally = Tally {
        packed: reused,
        ..Tally::default()
    };
    let mut kinds: BTreeMap<(&str, String), usize> = BTreeMap::new();
    for outcome in outcomes {
        match outcome {
            Outcome::Packed(packed) => {
                tally.packed += 1;
                entries.push(packed);
            }
            Outcome::Skipped(why) => {
                tally.skipped += 1;
                *kinds
                    .entry(("skipped", kind_of(&why).to_owned()))
                    .or_default() += 1;
            }
            Outcome::Refused(why) => {
                tally.refused += 1;
                *kinds
                    .entry(("refused", kind_of(&why).to_owned()))
                    .or_default() += 1;
            }
        }
    }
    for ((what, kind), count) in &kinds {
        tracing::info!("shader pack: {count} {what} ({kind})");
    }
    if let Some(parent) = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).with_context(|| format!("making {}", parent.display()))?;
    }
    WRITING.store(true, Ordering::SeqCst);
    if cancelled() {
        stop_now();
    }
    let bytes = pack::write(&output, &abi, entries).map_err(anyhow::Error::msg)?;
    say(&stats_line(started.elapsed().as_millis(), tally, bytes));
    say(&done_line(tally.packed, total, &output));
    Ok(())
}

fn compile_jobs(
    jobs: &[Candidate],
    threads: usize,
    dxc: &Path,
    paired: &PairedStages<'_>,
    reused: usize,
) -> Result<Vec<Outcome>> {
    let total = reused + jobs.len();
    tracing::info!(
        "shader pack: compiling {} with {} on {threads} workers",
        jobs.len(),
        dxc.display()
    );
    let scratch = Scratch::new().context("making the folder the compiler works in")?;
    let _ = SCRATCH.set(scratch.0.clone());
    let done = Mutex::new(reused);
    Ok(across(
        threads,
        jobs,
        || Host::new().ok().map(|device| (device, host::stub_ps())),
        |device, job| {
            if cancelled() {
                return Outcome::Skipped("cancelled".to_owned());
            }
            // One program the translator or the emitter cannot stand costs that program, not the run.
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                build(job, dxc, &scratch.0, device.as_ref(), Some(paired))
            }))
            .unwrap_or_else(|_| Outcome::Skipped("panic: see the lines before".to_owned()));
            // Said as it happens: a long run shows what it leaves out while it goes on.
            let name = job.name();
            match &outcome {
                Outcome::Packed(_) => {}
                // A program without HLSL is the usual case of a run for all of them: counted
                // at the end, not said one by one.
                Outcome::Skipped(why) if kind_of(why) == NO_HLSL => {}
                Outcome::Skipped(why) => tracing::info!("shader pack: {name} skipped: {why}"),
                Outcome::Refused(why) => tracing::info!("shader pack: {name} refused: {why}"),
            }
            let mut done = done.lock().unwrap_or_else(|e| e.into_inner());
            *done += 1;
            say(&progress_line(*done, total));
            outcome
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty folder of the test's own under the temporary folder.
    fn folder(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("vx-shader-pack-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn catalogue_of(containers: &[&[u8]]) -> Vec<u8> {
        let mut data = SHADERS_TAG.to_vec();
        for container in containers {
            data.extend_from_slice(&(container.len() as u32).to_le_bytes());
            data.extend_from_slice(container);
        }
        data
    }

    #[test]
    fn the_shader_catalogue_reads_whole_records_only() {
        let data = catalogue_of(&[b"first", b"", b"third one"]);
        assert_eq!(containers(&data), [&b"first"[..], b"", b"third one"]);
        // A writer cut off in the last record, in its length or its bytes: what is whole stays.
        for cut in 1..=b"third one".len() + 3 {
            assert_eq!(
                containers(&data[..data.len() - cut]),
                [&b"first"[..], b""],
                "cut {cut}"
            );
        }
        // Another file, an empty one and a tag alone hold nothing.
        assert!(containers(b"VICPSOS1\x05\0\0\0first").is_empty());
        assert!(containers(b"").is_empty());
        assert!(containers(SHADERS_TAG).is_empty());
        // A length past the end is no record, and does not take the reader past it.
        let mut long = catalogue_of(&[b"first"]);
        long.extend_from_slice(&u32::MAX.to_le_bytes());
        long.extend_from_slice(b"rest");
        assert_eq!(containers(&long), [&b"first"[..]]);
    }

    #[test]
    fn a_program_is_named_as_a_replacement_file_is() {
        let container = b"a container";
        let digits = &blake3::hash(container).to_hex()[..16];
        assert_eq!(format!("{:016x}", hash_of(container)), *digits);
        // No program in what is no container: nothing to compile, and no panic.
        assert!(program(container).is_err());
        assert_eq!(decoded(container), None);
        assert_eq!(decoded(b""), None);
    }

    fn candidate(hash: u64, ms: f64, drawn: u32, weight: u64) -> Candidate<'static> {
        Candidate {
            hash,
            stage: 2,
            container: b"",
            ms,
            used: pack::Use {
                drawn,
                pipelines: drawn,
                quad: false,
            },
            weight,
        }
    }

    #[test]
    fn measured_time_then_usage_then_weight_orders_the_programs() {
        let candidates = vec![
            candidate(1, 0.0, 0, 900),
            candidate(2, 0.0, 3, 100),
            candidate(3, 0.5, 0, 1),
            candidate(4, 0.0, 1, 500),
            candidate(5, 2.0, 0, 1),
            candidate(6, 0.0, 0, 900),
        ];
        let order = |top| {
            first_emittable(2, &ranked(candidates.clone()), top, |_| true, || false)
                .0
                .iter()
                .map(|c| c.hash)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(0), [5, 3, 4, 2, 1, 6]);
        assert_eq!(order(3), [5, 3, 4]);
        assert_eq!(order(1), [5]);
        assert_eq!(order(99), [5, 3, 4, 2, 1, 6]);
        // The order does not depend on the catalogue's.
        let mut reversed = candidates.clone();
        reversed.reverse();
        assert_eq!(ranked(reversed), ranked(candidates));
    }

    #[test]
    fn the_costliest_programs_with_hlsl_are_taken_whatever_the_workers() {
        assert_eq!(DEFAULT_TOP, 512);
        let items: Vec<u32> = (0..1000).collect();
        // Every third has no HLSL, and none of the first hundred.
        let emits = |item: &u32| *item >= 100 && !item.is_multiple_of(3);
        let expected: Vec<u32> = items.iter().copied().filter(|item| emits(item)).collect();
        for threads in [1, 4, 33] {
            for top in [1, 7, 64, 65, 200, DEFAULT_TOP] {
                let asked = AtomicUsize::new(0);
                let counted = |item: &u32| {
                    asked.fetch_add(1, Ordering::Relaxed);
                    emits(item)
                };
                let (taken, passed) = first_emittable(threads, &items, top, counted, || false);
                assert_eq!(taken, expected[..top], "{threads} workers, top {top}");
                // Those ahead of the last taken that have none, and no later one.
                let last = *taken.last().unwrap();
                assert_eq!(passed, (0..last).filter(|item| !emits(item)).count());
                // Not the whole catalogue: no more than the few past the last taken.
                let asked = asked.load(Ordering::Relaxed);
                assert!(
                    asked as u32 > last && asked <= last as usize + ASKED_AT_ONCE,
                    "{asked}"
                );
            }
        }
        // Fewer with HLSL than asked for: all of them. None: nothing, and nothing compiled.
        let (taken, passed) = first_emittable(4, &items, 5000, emits, || false);
        assert_eq!(
            (taken.len(), passed),
            (expected.len(), items.len() - expected.len())
        );
        assert_eq!(
            first_emittable(4, &items, 10, |_| false, || false),
            (Vec::new(), items.len())
        );
        assert_eq!(
            first_emittable(4, &[] as &[u32], 10, emits, || false),
            (Vec::new(), 0)
        );
        // Every program: none is asked here, each says when it is compiled.
        let all = first_emittable(4, &items, 0, |_| panic!("asked"), || false);
        assert_eq!(all, (items.clone(), 0));
        // A cancelled command asks no more.
        let asked = AtomicUsize::new(0);
        let stop = || asked.load(Ordering::Relaxed) > 0;
        let counted = |item: &u32| {
            asked.fetch_add(1, Ordering::Relaxed);
            emits(item)
        };
        let (taken, _) = first_emittable(4, &items, 500, counted, stop);
        let asked = asked.load(Ordering::Relaxed);
        assert!(taken.is_empty() && (1..=4).contains(&asked), "{asked}");
        // A few wanted: no more are asked at once than that, or one a worker.
        let asked = AtomicUsize::new(0);
        let counted = |_: &u32| {
            asked.fetch_add(1, Ordering::Relaxed);
            true
        };
        assert_eq!(
            first_emittable(4, &items, 12, counted, || false).0,
            items[..12]
        );
        assert_eq!(asked.load(Ordering::Relaxed), 12);
        asked.store(0, Ordering::Relaxed);
        assert_eq!(
            first_emittable(16, &items, 3, counted, || false).0,
            items[..3]
        );
        assert_eq!(asked.load(Ordering::Relaxed), 16);
    }

    #[test]
    fn weight_grows_with_code_and_registers() {
        // A program without a register still weighs its code.
        assert!(weight(1000, 0) > 0);
        assert_eq!(weight(0, 64), 0);
        assert!(weight(1000, 64) > weight(1000, 8));
        assert!(weight(2000, 8) > weight(1000, 8));
        // The largest program a container holds does not overflow it.
        assert!(weight(u32::MAX as usize, u16::MAX) > weight(u32::MAX as usize, u16::MAX - 1));
    }

    #[test]
    fn drawn_weight_keeps_heavy_geometry_alongside_acyclic_pixel_and_compute() {
        let stage = |name| pack::stage_id(name).unwrap();
        let mesh = Candidate {
            stage: stage("mesh"),
            ..candidate(1, 0.0, 3, u64::MAX)
        };
        let measured = Candidate {
            stage: stage("vertex"),
            ..candidate(2, 0.01, 0, 1)
        };
        let compute = candidate(3, 0.0, 1, 100);
        let pixel = Candidate {
            stage: stage("pixel"),
            used: pack::Use {
                pipelines: 2,
                drawn: 1,
                quad: true,
            },
            ..candidate(4, 0.0, 1, 1)
        };
        let unlisted = Candidate {
            stage: pixel.stage,
            ..candidate(5, 0.0, 0, 1)
        };
        assert_eq!(
            ranked(vec![mesh, compute, measured, unlisted, pixel]),
            [measured, mesh, compute, pixel, unlisted],
        );
    }

    #[test]
    fn reuse_counts_toward_top_and_only_misses_reach_the_compiler() {
        let pixel = Candidate {
            stage: pack::stage_id("pixel").unwrap(),
            ..candidate(1, 0.0, 0, 1)
        };
        let quad = Candidate {
            hash: 2,
            used: pack::Use {
                pipelines: 1,
                drawn: 1,
                quad: true,
            },
            ..pixel
        };
        let miss = candidate(1, 0.0, 1, 1); // same hash, different stage
        let cached = |c: Candidate| {
            pack::Entry {
                hash: c.hash,
                stage: c.stage,
                dxil_1m: vec![1],
                dxil_2m: vec![2],
                cbvs: String::new(),
                srvs: String::new(),
                tsrvs: String::new(),
                tuavs: String::new(),
            }
            .pack()
            .unwrap()
        };
        let hits = HashMap::from([(quad.key(), cached(quad)), (pixel.key(), cached(pixel))]);
        let ranked = [miss, quad, pixel];
        // Empty test containers cannot emit. A verified hit needs no translation.
        let (jobs, entries, passed) = select_jobs(1, &ranked, 1, hits.clone());
        assert!(jobs.is_empty());
        assert_eq!(passed, 1);
        assert_eq!(
            pack::encode(&[0; 32], entries),
            pack::encode(&[0; 32], vec![cached(quad)])
        );
        let (jobs, entries, passed) = select_jobs(2, &ranked, 0, hits);
        assert_eq!(jobs, [miss]);
        assert_eq!((entries.len(), passed), (2, 0));
    }

    #[test]
    fn card_times_are_summed_by_program() {
        let [vertex, pixel, compute, mesh] =
            ["vertex", "pixel", "compute", "mesh"].map(|s| pack::stage_id(s).unwrap());
        let text = "# report 1, 600 frames\n\
            1.50000\t3.000\t0.2000\tdraws: vertex 00000000000000aa + pixel 00000000000000bb\n\
            0.25000\t1.000\t0.1000\tcompute 00000000000000cc\n\
            0.12500\t1.000\t0.1000\tshadow pass [mesh 00000000000000dd]\n\
            # report 2, 600 frames\n\
            0.50000\t3.000\t0.2000\tdraws: vertex 00000000000000aa + pixel 00000000000000ee\n\
            0.75000\t1.000\t0.1000\tpresent\n\
            nonsense\tx\ty\tcompute 00000000000000cc\n\
            -1.0\t1.000\t0.1000\tcompute 00000000000000cc\n\
            inf\t1.000\t0.1000\tcompute 00000000000000cc\n\
            0.5\t1.000\tcompute 00000000000000cc\n\
            0.5\t1.000\t0.1000\tcompute 00cc\n\
            0.5\t1.000\t0.1000\tcompute zz000000000000cc\n\
            0.5\t1.000\t0.1000\thull 00000000000000ff\n";
        let times = card_times(text);
        assert_eq!(times.len(), 5, "{times:?}");
        assert_eq!(times[&(0xaa, vertex)], 2.0);
        assert_eq!(times[&(0xbb, pixel)], 1.5);
        assert_eq!(times[&(0xee, pixel)], 0.5);
        assert_eq!(times[&(0xcc, compute)], 0.25);
        assert_eq!(times[&(0xdd, mesh)], 0.125);
        assert!(card_times("").is_empty());
    }

    #[test]
    fn the_pipelines_folder_is_the_runs() {
        let cache = Path::new("cache");
        assert_eq!(pipelines_dir(cache, None), cache.join("pipelines"));
        assert_eq!(
            pipelines_dir(cache, Some(OsStr::new(""))),
            cache.join("pipelines")
        );
        assert_eq!(
            pipelines_dir(cache, Some(OsStr::new(" \"elsewhere\" "))),
            Path::new("elsewhere")
        );
    }

    #[test]
    fn the_compiler_gets_the_layers_flags() {
        let text = |args: Vec<OsString>| {
            args.iter()
                .map(|a| a.to_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let (source, to) = (Path::new("in.hlsl"), Path::new("out.dxil"));
        assert_eq!(
            text(dxc_args("cs_6_6", false, source, to)),
            [
                "-nologo",
                "-T",
                "cs_6_6",
                "-E",
                "main",
                "-HV",
                "2021",
                "-O3",
                "-Gis",
                "-WX",
                "-Qstrip_reflect",
                "-Fo",
                "out.dxil",
                "in.hlsl"
            ]
        );
        assert_eq!(
            text(dxc_args("ps_6_6", true, source, to)),
            [
                "-nologo",
                "-T",
                "ps_6_6",
                "-E",
                "main",
                "-HV",
                "2021",
                "-O3",
                "-Gis",
                "-WX",
                "-Qstrip_reflect",
                "-DHEAP_SLOTS=2097152",
                "-Fo",
                "out.dxil",
                "in.hlsl"
            ]
        );
    }

    #[test]
    fn a_profile_is_of_its_stage() {
        let [vertex, pixel, compute, mesh] =
            ["vertex", "pixel", "compute", "mesh"].map(|s| pack::stage_id(s).unwrap());
        for (profile, stage) in [
            ("vs_6_6", vertex),
            ("ps_6_6", pixel),
            ("cs_6_6", compute),
            ("ms_6_6", mesh),
            ("cs_6_8", compute),
        ] {
            assert!(profile_fits(profile, stage), "{profile}");
        }
        assert!(!profile_fits("ps_6_6", vertex));
        assert!(!profile_fits("cs_6_6", pixel));
        assert!(!profile_fits("cs_", compute));
        assert!(!profile_fits("cs_6_6 -Od", compute));
        assert!(!profile_fits("lib_6_6", compute));
        assert!(!profile_fits("cs_6_6", 9));
    }

    fn compiler_in(dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let file = dir.join(DXC_NAME);
        std::fs::write(&file, b"").unwrap();
        file
    }

    #[test]
    fn the_newest_sdk_is_the_greatest_version_number() {
        let bin = folder("kits");
        assert_eq!(newest_kit(&bin), None);
        assert_eq!(newest_kit(&bin.join("absent")), None);
        compiler_in(&bin.join("10.0.9.0").join("x64"));
        let newest = compiler_in(&bin.join("10.0.22621.0").join("x64"));
        compiler_in(&bin.join("10.0.19041.0").join("x64"));
        // No 64-bit compiler, another product's folder, a name that is no version: not taken.
        compiler_in(&bin.join("10.0.99999.0").join("arm64"));
        compiler_in(&bin.join("11.0.1.0").join("x64"));
        compiler_in(&bin.join("x64"));
        compiler_in(&bin.join("10.0.next").join("x64"));
        assert_eq!(newest_kit(&bin), Some((vec![10, 0, 22621, 0], newest)));
        std::fs::remove_dir_all(bin).unwrap();
    }

    #[test]
    fn the_compiler_is_looked_for_in_order() {
        let root = folder("search");
        let named = compiler_in(&root.join("named"));
        let env = compiler_in(&root.join("env"));
        let beside = compiler_in(&root.join("beside"));
        let old = root.join("old kit");
        compiler_in(&old.join("10.0.19041.0").join("x64"));
        let new = root.join("new kit");
        let kit = compiler_in(&new.join("10.0.26100.0").join("x64"));
        let on_path = compiler_in(&root.join("path b"));
        let path = std::env::join_paths([root.join("path a"), root.join("path b")]).unwrap();
        let all = || DxcSearch {
            named: Some(named.clone()),
            env: Some(env.clone()),
            beside: Some(root.join("beside")),
            kits: vec![old.clone(), root.join("no kit"), new.clone()],
            path: Some(path.clone()),
        };
        assert_eq!(all().find(), Ok(named.clone()));
        assert_eq!(
            DxcSearch {
                named: None,
                ..all()
            }
            .find(),
            Ok(env.clone())
        );
        assert_eq!(
            DxcSearch {
                named: None,
                env: None,
                ..all()
            }
            .find(),
            Ok(beside.clone())
        );
        assert_eq!(
            DxcSearch {
                named: None,
                env: None,
                beside: None,
                ..all()
            }
            .find(),
            Ok(kit.clone())
        );
        let path_only = || DxcSearch {
            path: Some(path.clone()),
            ..DxcSearch::default()
        };
        assert_eq!(path_only().find(), Ok(on_path.clone()));
        // A compiler named on the command line that is not there stops the command: no other is
        // taken in its place.
        let missing = DxcSearch {
            named: Some(root.join("missing").join(DXC_NAME)),
            ..all()
        }
        .find()
        .unwrap_err();
        assert!(missing.contains("--dxc"), "{missing}");
        // The environment's may be a name on the path, with or without its ending; one that is
        // nowhere is passed over.
        assert_eq!(
            DxcSearch {
                env: Some(DXC_NAME.into()),
                ..path_only()
            }
            .find(),
            Ok(on_path.clone())
        );
        if cfg!(windows) {
            assert_eq!(
                DxcSearch {
                    env: Some("dxc".into()),
                    ..path_only()
                }
                .find(),
                Ok(on_path.clone())
            );
        }
        assert_eq!(
            DxcSearch {
                named: None,
                env: Some(root.join("gone")),
                ..all()
            }
            .find(),
            Ok(beside)
        );
        // Nothing anywhere: the error says what to do.
        let none = DxcSearch {
            beside: Some(root.join("empty")),
            kits: vec![root.join("no kit")],
            ..DxcSearch::default()
        };
        let why = none.find().unwrap_err();
        assert!(
            why.contains("--dxc") && why.contains("DXC") && why.contains("Windows SDK"),
            "{why}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_compiler_that_does_not_start_is_an_error_and_no_panic() {
        let dir = folder("compile");
        let log = dir.join("it.log");
        let why = compile(
            &dir.join("absent").join(DXC_NAME),
            &[],
            &log,
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(why.contains("did not start"), "{why}");
        // A log that cannot be made is said too.
        let why = compile(
            &dir.join(DXC_NAME),
            &[],
            &dir.join("absent").join("it.log"),
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(why.contains("it.log"), "{why}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_compiler_that_fails_or_runs_on_is_ended_with_its_reason() {
        let dir = folder("runs");
        let log = dir.join("it.log");
        let shell = PathBuf::from(
            std::env::var_os("ComSpec").expect("ComSpec names the command interpreter"),
        );
        let args = |line: &str| ["/d", "/c", line].map(OsString::from);
        assert_eq!(
            compile(&shell, &args("exit 0"), &log, Duration::from_secs(30)),
            Ok(())
        );
        let why = compile(
            &shell,
            &args("echo first error 1>&2 & echo second 1>&2 & exit 3"),
            &log,
            Duration::from_secs(30),
        )
        .unwrap_err();
        assert_eq!(why, "dxc failed (code 3): first error");
        let why = compile(&shell, &args("exit 5"), &log, Duration::from_secs(30)).unwrap_err();
        assert_eq!(why, "dxc failed (code 5): it said nothing");
        // One that does not end is stopped at the limit: the process itself, so that nothing of
        // it holds the folder afterwards.
        let waits = shell.with_file_name("ping.exe");
        let started = Instant::now();
        let why = compile(
            &waits,
            &["-n", "60", "127.0.0.1"].map(OsString::from),
            &log,
            Duration::from_millis(300),
        )
        .unwrap_err();
        assert!(why.starts_with("dxc ran past"), "{why}");
        assert!(started.elapsed() < Duration::from_secs(30));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_first_line_that_says_something_is_the_reason() {
        assert_eq!(
            first_line("\r\n  \r\nin.hlsl:3:1: error: no\r\nmore"),
            "in.hlsl:3:1: error: no"
        );
        assert_eq!(first_line(""), "it said nothing");
        assert_eq!(first_line(&"x".repeat(1000)).len(), 240);
        assert_eq!(kind_of("no HLSL: opcode 7"), "no HLSL");
        assert_eq!(kind_of("cancelled"), "cancelled");
        assert_eq!(
            kind_of("dxc failed (code 1): in.hlsl:3:1: error: no"),
            "dxc failed (code 1)"
        );
        assert_eq!(
            kind_of("wide build: ISG1: 0 elements, the translation's has 3"),
            "ISG1"
        );
        assert_eq!(
            kind_of("portable build: the layer refuses it"),
            "the layer refuses it"
        );
    }

    #[test]
    fn the_scratch_folder_goes_with_the_command() {
        let dir = folder("scratch").join("inner");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("left by another run"), b"x").unwrap();
        let scratch = Scratch::at(dir.clone()).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::write(dir.join("a.hlsl"), b"x").unwrap();
        drop(scratch);
        assert!(!dir.exists());
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn scratch_folders_left_behind_are_swept_once_idle() {
        let temp = folder("sweep");
        let ours = temp.join(format!("{SCRATCH_PREFIX}123"));
        let other = temp.join("another-programs-folder");
        let file = temp.join(format!("{SCRATCH_PREFIX}a-file"));
        std::fs::create_dir_all(ours.join("inner")).unwrap();
        std::fs::write(ours.join("inner").join("a.hlsl"), b"x").unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(&file, b"x").unwrap();
        // Written to a moment ago, as a running command's is: it stays.
        sweep(&temp, SCRATCH_KEPT);
        assert!(ours.join("inner").join("a.hlsl").is_file());
        // Idle for as long as asked: it goes with what is in it, and nothing else does.
        sweep(&temp, Duration::ZERO);
        assert!(!ours.exists());
        assert!(other.is_dir() && file.is_file());
        // No such folder to look in: nothing to do.
        sweep(&temp.join("absent"), Duration::ZERO);
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn workers_give_their_results_in_the_items_order() {
        let items: Vec<u32> = (0..500).collect();
        for threads in [1, 3, 64] {
            let states = AtomicUsize::new(0);
            let doubled = across(
                threads,
                &items,
                || states.fetch_add(1, Ordering::Relaxed),
                |_, item| {
                    if item % 7 == 0 {
                        std::thread::yield_now();
                    }
                    item * 2
                },
            );
            assert_eq!(
                doubled,
                items.iter().map(|item| item * 2).collect::<Vec<_>>()
            );
            // A state a worker, made on it, never more workers than asked for.
            assert!((1..=threads).contains(&states.load(Ordering::Relaxed)));
        }
        assert!(across(8, &[] as &[u32], || (), |(), item| *item).is_empty());
    }

    #[test]
    fn the_lines_are_the_launchers() {
        assert_eq!(EMPTY_LINE, "PACK empty");
        assert_eq!(progress_line(0, 0), "PACK progress 0 0");
        assert_eq!(progress_line(17, 256), "PACK progress 17 256");
        let tally = Tally {
            packed: 200,
            skipped: 50,
            refused: 6,
        };
        assert_eq!(
            stats_line(123_456, tally, 7_654_321),
            "PACK stats 123456 200 50 6 7654321"
        );
        let output = Path::new("cache folder").join("shader-pack.bin");
        assert_eq!(
            done_line(200, 256, &output),
            format!("PACK done 200 256 {}", output.display())
        );
        let error = anyhow::anyhow!("line one\r\nline two").context("reading it");
        assert_eq!(
            error_line(&error),
            "PACK error reading it: line one  line two"
        );
    }

    #[test]
    fn vertex_and_mesh_aot_eligibility_allows_slot_tables_within_stage_budget() {
        let prog = |profile: &'static str, hlsl: String| emit::AotHlslProgram {
            profile,
            hlsl,
            cbvs: String::new(),
            srvs: String::new(),
            tsrvs: String::new(),
            tuavs: String::new(),
        };
        let with_t252 = "ByteAddressBuffer slot_tables : register(t252, space1);".to_owned();
        let with_loop = "    [loop] while (true) {\n        break;\n    }\n".to_owned();
        // Compute & pixel reject raw t252/t253 fallback, reject `[loop] while`, and cap at 320 KiB.
        assert!(!aot_eligible(&prog("cs_6_6", with_t252.clone())));
        assert!(!aot_eligible(&prog("ps_6_6", with_t252.clone())));
        assert!(!aot_eligible(&prog("cs_6_6", with_loop.clone())));
        assert!(!aot_eligible(&prog("ps_6_6", with_loop.clone())));
        assert!(aot_eligible(&prog("cs_6_6", "x".repeat(MAX_AOT_HLSL_BYTES))));
        assert!(!aot_eligible(&prog("cs_6_6", "x".repeat(MAX_AOT_HLSL_BYTES + 1))));

        // Vertex & mesh allow t252/t253 and structured loops up to MAX_AOT_VS_MS_HLSL_BYTES (1280 KiB).
        assert!(aot_eligible(&prog("vs_6_6", with_t252.clone())));
        assert!(aot_eligible(&prog("ms_6_6", with_t252)));
        assert!(aot_eligible(&prog("ms_6_6", with_loop)));
        assert!(aot_eligible(&prog("ms_6_6", "x".repeat(MAX_AOT_VS_MS_HLSL_BYTES))));
        assert!(!aot_eligible(&prog("ms_6_6", "x".repeat(MAX_AOT_VS_MS_HLSL_BYTES + 1))));
    }

    #[test]
    fn paired_partners_extracts_unique_vertex_and_mesh_pixel_pairs() {
        let [vs, ps, ms] = ["vertex", "pixel", "mesh"].map(|s| pack::stage_id(s).unwrap());
        let mut bytes = PIPELINES_TAG.to_vec();
        let mut push_record = |shaders: &[(u8, u64)]| {
            let mut body = vec![shaders.len() as u8];
            for &(cat_stage, hash) in shaders {
                body.push(cat_stage);
                body.extend_from_slice(&hash.to_le_bytes());
            }
            body.push(0); // stream flag
            bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&body);
        };
        // VS 0x10 paired with PS 0x20 (twice -> deduplicated), PS 0x21, PS 0x22 (capped at 2).
        push_record(&[(0, 0x10), (1, 0x20)]);
        push_record(&[(0, 0x10), (1, 0x20)]);
        push_record(&[(0, 0x10), (1, 0x21)]);
        push_record(&[(0, 0x10), (1, 0x22)]);
        // MS 0x30 paired with PS 0x20, plus a depth-only MS 0x31 with no pixel shader.
        push_record(&[(7, 0x30), (1, 0x20)]);
        push_record(&[(7, 0x31)]);
        // Truncated trailing record is ignored safely.
        bytes.extend_from_slice(&999u32.to_le_bytes());
        bytes.extend_from_slice(&[2, 0]);

        let map = paired_partners(&bytes);
        assert_eq!(map[&(0x10, vs)], vec![(0x20, ps), (0x21, ps)]);
        assert_eq!(map[&(0x30, ms)], vec![(0x20, ps)]);
        assert_eq!(map[&(0x20, ps)], vec![(0x10, vs), (0x30, ms)]);
        assert!(!map.contains_key(&(0x31, ms)));
        assert!(paired_partners(b"NOT_PSOS").is_empty());
    }
}
