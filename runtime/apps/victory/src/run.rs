use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

#[cfg(windows)]
#[path = "fsr_4k.rs"]
pub(crate) mod fsr_4k;

#[cfg(any(windows, test))]
const SKIP_CPU_CHECK_ENV: &str = "VICTORY_SKIP_CPU_CHECK";

#[cfg(any(windows, test))]
fn skip_cpu_check(value: Option<&str>) -> bool {
    value == Some("1")
}

#[cfg(any(windows, test))]
fn check_cpu_features_with(has_avx2: bool, skip_env: Option<&str>) -> Result<()> {
    if has_avx2 || skip_cpu_check(skip_env) {
        return Ok(());
    }
    anyhow::bail!(
        "this CPU does not support AVX2, which Xbox Series titles require; \
         set {SKIP_CPU_CHECK_ENV}=1 to bypass this check (for example under CPU emulation such as Intel SDE)"
    );
}

/// Pre-flight check before executing title code: Xbox Series binaries are
/// compiled for Zen 2 and require AVX2.
#[cfg(windows)]
fn check_cpu_features() -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let has_avx2 = true;
    let skip = std::env::var(SKIP_CPU_CHECK_ENV).ok();
    check_cpu_features_with(has_avx2, skip.as_deref())
}

/// `VICTORY_SKIP_INTRO=1`: the title's startup videos (Bink) are hurried to
/// their end until it draws its world (`victory_gpu::world_entered`); the
/// videos of the game (cutscenes) play as they are. Nothing of the title's
/// files is touched: its imports `BinkWait` (wait for the next frame's time;
/// 0 here, none) and `BinkNextFrame` (after the real call, the frame number
/// is set to the video's last) from `Bink2Scarlett.dll` are bound to these.
/// From RAZDA4A-XEN (crossducking, GPL-3.0-or-later, dev branch,
/// apps/victory/src/run.rs `skip_intro`), as it is there.
#[cfg(windows)]
mod skip_intro {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use victory_loader::{ImportResolver, Provenance, Resolution};
    use victory_pe::ImportSymbol;

    const BINK_DLL: &str = "Bink2Scarlett.dll";
    // Bink 2's handle: +0x00 width, +0x04 height, +0x08 frames, +0x0C the
    // frame number (u32 each).
    const OFF_FRAMES: usize = 0x08;
    const OFF_FRAME_NUM: usize = 0x0C;

    static REAL_WAIT: AtomicUsize = AtomicUsize::new(0);
    static REAL_NEXT_FRAME: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn enabled() -> bool {
        std::env::var_os("VICTORY_SKIP_INTRO").is_some_and(|v| v == "1")
    }

    unsafe extern "system" fn bink_wait_hook(bink: *mut u8) -> i32 {
        if !victory_hle::world_entered() {
            return 0;
        }
        let f = REAL_WAIT.load(Ordering::Acquire);
        if f == 0 {
            return 0;
        }
        // SAFETY: the resolved export `Bink2Scarlett.dll!BinkWait`.
        let real: unsafe extern "system" fn(*mut u8) -> i32 = unsafe { std::mem::transmute(f) };
        // SAFETY: the title's own call, passed on.
        unsafe { real(bink) }
    }

    unsafe extern "system" fn bink_next_frame_hook(bink: *mut u8) {
        let f = REAL_NEXT_FRAME.load(Ordering::Acquire);
        if f != 0 {
            // SAFETY: the resolved export `Bink2Scarlett.dll!BinkNextFrame`.
            let real: unsafe extern "system" fn(*mut u8) = unsafe { std::mem::transmute(f) };
            // SAFETY: the title's own call, passed on.
            unsafe { real(bink) };
        }
        if victory_hle::world_entered() || bink.is_null() {
            return;
        }
        // SAFETY: a live Bink handle, whose frames (+0x08) and frame number
        // (+0x0C) are u32s.
        unsafe {
            let frames = bink.add(OFF_FRAMES).cast::<u32>().read();
            let frame_num = bink.add(OFF_FRAME_NUM).cast::<u32>();
            let now = frame_num.read();
            if (2..=100_000).contains(&frames) && now < frames {
                frame_num.write(frames);
                tracing::info!(frames, from = now, "skip intro: a startup video hurried to its end (VICTORY_SKIP_INTRO=1)");
            }
        }
    }

    /// Binds `BinkWait` and `BinkNextFrame` to the hooks above when on.
    pub(super) struct SkipIntroResolver<'a> {
        pub(super) inner: &'a dyn ImportResolver,
        pub(super) active: bool,
    }

    impl ImportResolver for SkipIntroResolver<'_> {
        fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
            let resolved = self.inner.resolve(dll, symbol);
            if !self.active || !dll.eq_ignore_ascii_case(BINK_DLL) {
                return resolved;
            }
            let Resolution::Found { address, .. } = resolved else {
                return resolved;
            };
            let ImportSymbol::Name { name, .. } = symbol else {
                return resolved;
            };
            let (real, hook) = match name.as_str() {
                "BinkWait" => (&REAL_WAIT, bink_wait_hook as *const () as usize),
                "BinkNextFrame" => (&REAL_NEXT_FRAME, bink_next_frame_hook as *const () as usize),
                _ => return resolved,
            };
            real.store(address, Ordering::Release);
            Resolution::Found {
                address: hook,
                provenance: Provenance::Hle,
            }
        }
    }
}

#[cfg(windows)]
pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
) -> Result<()> {
    use std::sync::Arc;
    use victory_hle::{HleResolver, HostPolicy};
    use victory_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    // Which binary runs, first in the run's log (`Vdev <hash>[-dirty]` for
    // scripts/dev-build.ps1, `V<version> <hash>` for packages, `DEV` for a
    // plain cargo build).
    tracing::info!(build = victory_hle::build_line(), exe = %std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default(), "victory build");
    if execute {
        check_cpu_features()?;
    }
    // A title that relaunched itself: the old process must be gone first.
    victory_hle::modules::lifecycle::wait_for_previous();
    let cfg = victory_core::Config::load()?;
    // PC FSR (VICTORY_FSR with VICTORY_FSR_OUTPUT, or VICTORY_FSR_4K; on
    // Series S VICTORY_FSR alone, at the title's own output): every
    // combination it cannot do stops here, before anything is loaded.
    let series_s = matches!(console, Console::SeriesS);
    // NVIDIA DLSS and DLSS Frame Generation through Streamline (VICTORY_DLSS,
    // VICTORY_FRAMEGEN; off by default). Both ride on the FSR profile: DLSS
    // takes its upscalings, frame generation is fed from them. Without an
    // FSR preset, VICTORY_DLSS_MODE names it (quality; native for frame
    // generation alone).
    let streamline = victory_hle::streamline::Asked::from_env().map_err(anyhow::Error::msg)?;
    if streamline.any() {
        prefer_fsr_preset_for_dlss(&streamline)?;
    }
    let fsr = fsr_4k::FsrProfile::requested(series_s)?;
    if fsr.is_none() && fsr_4k::frame_generation_requested()?.is_some() {
        tracing::warn!("FidelityFX frame generation is off: VICTORY_FSR_FG needs the PC upscaler (VICTORY_FSR or VICTORY_FSR_4K)");
    }
    // A/B switches of the upscaling's jitter, motion-vector scale and
    // provider (VICTORY_FSR_JITTER, VICTORY_FSR_MV, VICTORY_FSR_PROVIDER).
    let (temporal, provider) = fsr_4k::temporal_requested()?;
    // Ray Regeneration's inputs are not verified (the reference preview's
    // trace names the view at (0, 464) the stencil plane, the light one
    // side of a temporal history): `1` keeps the title's denoiser and says
    // why; `unverified` runs the denoiser on them anyway, to check them.
    let ray_regeneration = fsr_4k::ray_regeneration_requested()?;
    if ray_regeneration == fsr_4k::RayRegeneration::Requested {
        tracing::warn!("FidelityFX Ray Regeneration was requested. The title's denoiser remains active because the first-pass lighting, material, motion and camera inputs are unverified (VICTORY_FSR_RR=unverified runs it on them anyway; VICTORY_RR_TRACE=1 in a diagnostics build traces the bindings)");
    }
    let ray_regeneration = ray_regeneration == fsr_4k::RayRegeneration::Unverified;
    if ray_regeneration && fsr.is_none() {
        tracing::warn!("FidelityFX Ray Regeneration is off: VICTORY_FSR_RR needs the PC upscaler's motion vectors (VICTORY_FSR or VICTORY_FSR_4K)");
    } else if ray_regeneration && !fsr_4k::ray_tracing_requested() {
        tracing::warn!("FidelityFX Ray Regeneration is off: VICTORY_FSR_RR denoises the title's rays, which need VICTORY_BVH_BUILDER=1");
    }
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let mut prepared = victory_loader::prepare(&original)?;
    let hash = prepared.original_hash.to_hex();
    match victory_game::identify(&hash) {
        Some(build) => println!("build          {} ({hash})", build.label),
        None => println!("build          unknown ({hash})"),
    }

    let images = cfg.cache_subdir("images")?;
    victory_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let image = if let Some(profile) = fsr {
        // The same image patch on either console (the title's FidelityFX
        // path, renderer 7, is its Series S one); on Series S the output
        // stays the title's own.
        fsr_4k::prepare_fsr(&mut prepared, profile)?;
        match (profile.output, profile.render_size()) {
            (Some([w, h]), Some([rw, rh])) => {
                println!("fsr            {} renders {rw}x{rh}, FidelityFX upscales to {w}x{h}", profile.preset.name())
            }
            _ => println!(
                "fsr            {} on Series S: the title's own output, rendered at it x {:.3}{}; FidelityFX upscales to it",
                profile.preset.name(),
                profile.preset.render_scale(),
                if profile.preset == fsr_4k::FsrPreset::Quality { " (the console's own scale)" } else { "" }
            ),
        }
        let dir = cfg.fidelityfx_dir.as_deref().context(
            "FSR requires amd_fidelityfx_upscaler_dx12.dll. Set VICTORY_FIDELITYFX_DIR or [paths].fidelityfx_dir to its folder.",
        )?;
        // Streamline before the host device is made (the PC upscaler's load
        // makes it): frame generation makes its queue through Streamline's
        // device proxy. Anything missing is said and the run goes on with FSR.
        if streamline.any() {
            match victory_hle::streamline::init(&streamline) {
                Ok(what) => println!("streamline     {what}"),
                Err(why) => tracing::warn!("DLSS and DLSS Frame Generation are off: {why}; FSR and our present run as before"),
            }
        }
        // Select the provider before the first lookup builds the import registry.
        victory_hle::modules::fidelityfx::set_temporal(temporal);
        victory_hle::modules::fidelityfx::use_host_dir_with(dir, provider)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("loading the PC FSR upscaler from {}", dir.display()))?;
        // Frame generation (VICTORY_FSR_FG=1, `debug` also draws the
        // provider's tear and pacing lines; off by default): AMD's PC
        // frame generation from the same folder, fed from each upscaling.
        // Whatever goes wrong with it is said once and the run goes on
        // without it.
        if streamline.framegen && victory_hle::streamline::framegen_ready() {
            println!("frame gen      DLSS Frame Generation (Streamline), {}x", streamline.framegen_x);
        }
        // (Not beside DLSS Frame Generation: one frame generation a present.)
        match fsr_4k::frame_generation_requested()? {
            Some(_) if victory_hle::streamline::framegen_ready() => {
                tracing::warn!("FidelityFX frame generation is off: DLSS Frame Generation runs (VICTORY_FRAMEGEN=1)")
            }
            Some(debug) => match victory_hle::modules::fidelityfx::use_frame_generation(dir, debug) {
                Ok(offered) => println!("frame gen      FidelityFX frame generation on (offered: {offered})"),
                Err(why) => tracing::warn!("FidelityFX frame generation is off: {why}; the run goes on without it"),
            },
            None => {}
        }
        // Ray Regeneration on unverified inputs (VICTORY_FSR_RR=unverified,
        // with VICTORY_BVH_BUILDER=1): AMD's PC ray denoiser from the same
        // folder. Whatever goes wrong with it is said once and the run goes
        // on without it.
        if ray_regeneration && fsr_4k::ray_tracing_requested() {
            match victory_hle::modules::fidelityfx::use_ray_regeneration(dir) {
                Ok(offered) => println!("ray regen      FidelityFX Ray Regeneration on UNVERIFIED inputs (offered: {offered})"),
                Err(why) => tracing::warn!("FidelityFX Ray Regeneration is off: {why}; the run goes on without it"),
            }
        }
        // The console reports a 4K television whatever the output: the
        // title's output is its settings' size (set at load below), as with
        // VICTORY_OUTPUT. SAFETY: Windows supports setting the environment
        // across threads. No title code has run or queried DXGI yet.
        unsafe { std::env::set_var("VICTORY_DISPLAY_MODE", "3840x2160") };
        // The image depends on the preset only (the Series X 4K SDR
        // frontend); the output size is written at load.
        let cache = cfg.cache_subdir(&format!("images/fsr-{}-4k-sdr", profile.preset.name()))?;
        victory_loader::load(&prepared, &cache)?
    } else {
        victory_loader::load(&prepared, &images)?
    };
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: run 65's memory map).
    let image_name = prepared.file_name();
    drop(prepared);
    drop(original);
    victory_hle::runtime::set_main_image(image.base());
    victory_hle::runtime::set_image_path(image.base(), exe);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = victory_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    victory_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    victory_hle::modules::files::mount_at('T', &temp);
    victory_hle::runtime::set_title(victory_hle::runtime::Title { storage, ..title });
    victory_hle::console::set(match console {
        Console::SeriesX => victory_hle::console::Console::SeriesX,
        Console::SeriesS => victory_hle::console::Console::SeriesS,
    });
    println!("console        {}", victory_hle::console::current().name());
    memory_profile(victory_hle::console::current());
    let dlls = victory_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        victory_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }
    let imported: Vec<&str> = image
        .info()
        .imports
        .iter()
        .map(|m| m.dll.as_str())
        .collect();
    let mapped: Vec<&str> = dlls.iter().map(|(name, _)| name.as_str()).collect();
    let absent = absent_title_dlls(&imported, &mapped, &wanted);
    if !absent.is_empty() {
        let message = format!(
            "{} not in {}, and neither the host nor VIctory provides {}: the package is \
             incomplete; copy every file of the package next to the executable",
            absent.join(", "),
            title_dir.display(),
            if absent.len() == 1 { "it" } else { "them" },
        );
        println!("missing dlls   {message}");
        // None of their imports can be bound, so the title stops at its first
        // call into one (Grand Theft Auto VI 1.0.2.1 at +0x2237178 during
        // System Init, #930) with nothing saying why. Stubs only if asked for.
        if execute && matches!(unimplemented, Unimplemented::Trap) {
            anyhow::bail!(
                "the title's own DLLs are missing: {message} (`--unimplemented zero` runs it anyway)"
            );
        }
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    let skip_intro = skip_intro::enabled();
    if skip_intro {
        tracing::info!("skip intro: the startup videos are hurried to their end (VICTORY_SKIP_INTRO=1)");
    }
    let exe_resolver = skip_intro::SkipIntroResolver {
        inner: &with_dlls,
        active: skip_intro,
    };
    let report = if execute && victory_hle::bvh_capture::enabled() {
        image.bind_imports(&victory_hle::bvh_capture::WithBvhCapture { inner: &exe_resolver }, policy)?
    } else {
        image.bind_imports(&exe_resolver, policy)?
    };
    show(&exe_name, report);
    if execute {
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped, and nothing of it has run yet.
        unsafe { victory_loader::write_sites::apply_asked(&image_name, image.base(), size) };
    }
    // Renderer port #2 (VICTORY_PORT_DESCRIPTORS=1): the title's stores of
    // descriptor records tell the layer their slots.
    #[cfg(windows)]
    if execute && victory_hle::port_descriptors::on() {
        use victory_loader::descriptor_sites::{Hooked, SITES, apply};
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped, nothing of it has run yet, and the
        // marks are a static.
        let done = unsafe { apply(image.base(), size, victory_hle::port_descriptors::marks_address(), &SITES) };
        let patched = done.iter().filter(|d| **d == Hooked::Done).count();
        println!("renderer port 2: {patched} of {} descriptor record stores of the title patched", SITES.len());
        victory_hle::port_descriptors::hooked(image.base(), size, patched);
    }
    // The frame rate (VICTORY_FRAME_INTERVAL_MS, off without it): our frame
    // clock ticks at that interval (victory-gpu), and the title is given
    // the matching rate in place of its setting's 30 (VICTORY_TITLE_FPS
    // overrides it; `off` leaves the title alone).
    #[cfg(windows)]
    if execute && let Some(ms) = victory_loader::frame_rate::asked_interval_ms() {
        use victory_loader::frame_rate::{Patched, SITES, apply, title_interval_us, title_rate};
        let asked = std::env::var("VICTORY_TITLE_FPS").ok();
        match title_rate(ms, asked.as_deref()) {
            Some(rate) => {
                let size = image.info().size_of_image as usize;
                // SAFETY: the image stays mapped and nothing of it has run yet.
                let done = unsafe { apply(image.base(), size, rate, &SITES) };
                let patched = done.iter().filter(|d| **d == Patched::Done).count();
                println!(
                    "frame rate: our clock {ms} ms; the title's rate {rate} ({patched} of {} reads of its setting patched; it asks for {} us at 60 Hz)",
                    SITES.len(),
                    title_interval_us(rate, false)
                );
            }
            None => println!("frame rate: our clock {ms} ms; the title's own rate (30) left as it is"),
        }
    }
    // The output size and render scale (VICTORY_OUTPUT, VICTORY_RENDER_SCALE,
    // VICTORY_UPSCALER; each off without it). With FSR, the output size of
    // its profile; the preset sets the render scale.
    #[cfg(windows)]
    if execute {
        let size = image.info().size_of_image as usize;
        match fsr {
            // SAFETY: the image stays mapped and nothing of it has run yet.
            Some(profile) => unsafe { fsr_4k::apply_output(image.base(), size, profile)? },
            // SAFETY: as above.
            None => unsafe { victory_loader::resolution::apply_asked(image.base(), size) },
        }
    }
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    victory_loader::report_crashes();
    victory_loader::set_before_thread_shutdown(|| {
        victory_hle::finish_frame_samples();
        victory_hle::known_pipelines::flush();
    });
    victory_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    victory_hle::runtime::use_console_timers();
    #[cfg(feature = "diagnostics")]
    diagnostics(&image, &cfg);
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    victory_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // Where threads run (`VICTORY_CPU_PLACEMENT`): decided and logged before
    // the title's first thread.
    #[cfg(windows)]
    victory_hle::placement::init();
    let frame_samples = victory_hle::start_frame_samples();
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls)? };
    // The title's main thread is what a frame waits for (the V-Cache complex
    // of an X3D processor, where `VICTORY_CPU_PLACEMENT` places threads).
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        victory_hle::placement::title_main(main.as_raw_handle() as usize);
    }
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    drop(frame_samples);
    victory_hle::known_pipelines::flush();
    println!("title exited with {code}");
    Ok(())
}

/// The debugging aids (README): scheduled stack dumps, watched values and
/// memory saved on a crash.
#[cfg(all(windows, feature = "diagnostics"))]
fn diagnostics(image: &victory_loader::LoadedImage, cfg: &victory_core::Config) {
    victory_loader::dump_stacks_on_schedule();
    victory_loader::profile_on_schedule(victory_hle::frame_phase);
    victory_hle::modules::audio::capture::start();
    watch(image.base(), image.info().size_of_image as usize);
    timers(image.base(), image.info().size_of_image as usize);
    poke(image.base(), image.info().size_of_image as usize);
    // Debugging aid: `VICTORY_CRASH_SAVE=<rva>:<len>,...` (hex) writes those
    // title ranges to `crash-<rva>.bin` in the cache dir on a crash.
    let size = image.info().size_of_image as usize;
    let ranges = std::env::var("VICTORY_CRASH_SAVE").unwrap_or_default();
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    victory_loader::save_on_crash(
        ranges
            .split(',')
            .filter_map(|r| r.split_once(':'))
            .filter_map(|(rva, len)| Some((hex(rva)?, hex(len)?)))
            .filter(|&(rva, len)| rva.checked_add(len).is_some_and(|end| end <= size))
            .map(|(rva, len)| {
                let file = cfg.cache_dir.join(format!("crash-{rva:x}.bin"));
                (image.base() + rva, len, file)
            })
            .collect(),
    );
}

/// Debugging aid: `VICTORY_WATCH=<rva>,...` (hex) logs the u32 at each
/// title+rva whenever it changes, polled every 5 ms (an engine's state, say).
#[cfg(all(windows, feature = "diagnostics"))]
fn watch(base: usize, size: usize) {
    let Ok(list) = std::env::var("VICTORY_WATCH") else {
        return;
    };
    let rvas: Vec<usize> = list
        .split(',')
        .filter_map(|r| usize::from_str_radix(r.trim().trim_start_matches("0x"), 16).ok())
        .filter(|&rva| rva + 4 <= size)
        .collect();
    std::thread::spawn(move || {
        let mut seen = vec![None; rvas.len()];
        loop {
            for (&rva, seen) in rvas.iter().zip(&mut seen) {
                // SAFETY: four bytes inside the mapped image, checked above.
                let value = unsafe { ((base + rva) as *const u32).read_volatile() };
                if *seen != Some(value) {
                    eprintln!("VIctory: title+{rva:#x} = {value:#x}");
                    *seen = Some(value);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
}

/// Debugging aid: `VICTORY_TIMER_LOG=1` logs the title's timers once a
/// second (`victory_loader::frame_rate`): its frame time and limiter flag,
/// and each timer's two times, step in seconds and in milliseconds. Whether
/// game time keeps to the wall clock at any frame rate is read from these.
#[cfg(all(windows, feature = "diagnostics"))]
fn timers(base: usize, size: usize) {
    use victory_loader::frame_rate::{FRAME_US, LIMITER_ON, TIMERS};
    if std::env::var("VICTORY_TIMER_LOG").ok().as_deref() != Some("1") {
        return;
    }
    if TIMERS.iter().chain([&FRAME_US, &LIMITER_ON]).any(|&rva| rva + 0x14 > size) {
        return;
    }
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let u32_at = |rva: usize| {
            // SAFETY: inside the mapped image (checked above), title data.
            unsafe { ((base + rva) as *const u32).read_volatile() }
        };
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let timers: Vec<String> = TIMERS
                .iter()
                .map(|&t| {
                    let step = f32::from_bits(u32_at(t + 0xc));
                    format!("{} {} {step:.4} {}", u32_at(t), u32_at(t + 4), u32_at(t + 0x10))
                })
                .collect();
            eprintln!(
                "VIctory: the title's timers at {} ms: frame_us {} limiter {} frames {}; timers (time ms, frames, step s, step ms): {}",
                start.elapsed().as_millis(),
                u32_at(FRAME_US),
                u32_at(LIMITER_ON) & 0xff,
                victory_hle::frames_begun(),
                timers.join(" | ")
            );
        }
    });
}

/// Debugging aid: `VICTORY_POKE=<rva>:<byte>,...` (hex) writes the byte at
/// each title+rva twice a second. A title that ends itself when its main
/// loop has not ticked for a while (Grand Theft Auto VI: 30 s) runs on
/// through slower frames with its tick flag poked. The address must be
/// writable title data.
#[cfg(all(windows, feature = "diagnostics"))]
fn poke(base: usize, size: usize) {
    let Ok(list) = std::env::var("VICTORY_POKE") else {
        return;
    };
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let pokes: Vec<(usize, u8)> = list
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .filter_map(|(rva, byte)| Some((hex(rva)?, u8::try_from(hex(byte)?).ok()?)))
        .filter(|&(rva, _)| rva < size)
        .collect();
    std::thread::spawn(move || {
        loop {
            for &(rva, byte) in &pokes {
                // SAFETY: a byte inside the mapped image, checked above.
                unsafe { ((base + rva) as *mut u8).write_volatile(byte) };
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

/// The memory switches a run reads, for the `memory profile` line.
#[cfg(any(windows, test))]
const MEMORY_SWITCHES: [&str; 9] = [
    "VICTORY_MEM_BUDGET",
    "VICTORY_RESIDENCY",
    "VICTORY_TITLE_TRIM",
    "VICTORY_WINDOWS_BAR_MB",
    "VICTORY_SNAPSHOT_POOL_MB",
    "VICTORY_LEVELS_ON_DEMAND",
    "VICTORY_TEXTURE_MAX",
    "VICTORY_TEXTURE_ROOM_PERCENT",
    "VICTORY_CARD_BUFFERS_MIN_KB",
];

/// The `memory profile` line: the console's title memory (what the title
/// sizes its own pools for: Series S about 7.6 GB, Series X 13.5 GB) and
/// the memory switches as set. The PC's RAM and the card's budgets follow
/// in `memory budgets` once the device is made, what is used in `memory
/// breakdown` every `VICTORY_MEM_LINE_S`.
#[cfg(any(windows, test))]
fn memory_profile_line(console: victory_hle::console::Console, get: impl Fn(&str) -> Option<String>) -> String {
    let (gpu_optimal, standard) = console.title_memory();
    let switches: Vec<String> = MEMORY_SWITCHES
        .iter()
        .map(|name| format!("{}={}", name.trim_start_matches("VICTORY_"), get(name).unwrap_or_else(|| "unset".into())))
        .collect();
    format!(
        "memory profile {}: title memory {} MiB ({} GPU-optimal + {} standard); {}",
        console.name(),
        (gpu_optimal + standard) >> 20,
        gpu_optimal >> 20,
        standard >> 20,
        switches.join(" ")
    )
}

#[cfg(windows)]
fn memory_profile(console: victory_hle::console::Console) {
    let line = memory_profile_line(console, |name| std::env::var(name).ok());
    println!("{line}");
    tracing::info!("{line}");
}

/// DLLs the host or our runtime provide are never taken from the title.
#[cfg(windows)]
fn title_dll(host: &victory_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !victory_hle::registry().iter().any(|m| m.serves(dll))
}

/// The DLLs among `imported` (the main image's static imports) that must
/// come from the title's folder (`wanted`) but were not mapped from it:
/// none of their imports can be bound. Each named once, case ignored.
#[cfg(any(windows, test))]
fn absent_title_dlls(
    imported: &[&str],
    mapped: &[&str],
    wanted: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut absent: Vec<String> = Vec::new();
    for &dll in imported {
        let known = |list: &[&str]| list.iter().any(|m| m.eq_ignore_ascii_case(dll));
        if wanted(dll) && !known(mapped) && !absent.iter().any(|a| a.eq_ignore_ascii_case(dll)) {
            absent.push(dll.to_owned());
        }
    }
    absent
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
#[cfg(windows)]
struct LateDlls {
    host: victory_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: victory_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, victory_loader::LoadedImage)>>,
    lock: LoaderLock,
}

#[cfg(windows)]
impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, victory_loader::BindReport),
    ) -> Result<Option<usize>> {
        use victory_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = victory_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = victory_hle::HleResolver::new(self.host.clone());
                let old = victory_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = victory_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[cfg(windows)]
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

#[cfg(windows)]
impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}

/// With DLSS or DLSS Frame Generation asked and no FSR preset set
/// (`VICTORY_FSR`, `VICTORY_FSR_4K`), the preset of `VICTORY_DLSS_MODE`
/// (quality; native for frame generation alone): the FSR profile patches the
/// title's renderer to that scale, and DLSS takes its upscalings. A set
/// preset stays (DLSS's mode then follows the sizes it gives).
fn prefer_fsr_preset_for_dlss(asked: &victory_hle::streamline::Asked) -> Result<()> {
    let set = |name: &str| {
        std::env::var(name).is_ok_and(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "" | "0" | "off"))
    };
    if set("VICTORY_FSR") || set("VICTORY_FSR_4K") {
        if std::env::var("VICTORY_DLSS_MODE").is_ok_and(|v| !v.trim().is_empty()) {
            tracing::warn!("VICTORY_DLSS_MODE is not used: the FSR preset (VICTORY_FSR) sets the render scale, and DLSS's mode follows it");
        }
        return Ok(());
    }
    let mode_named = std::env::var("VICTORY_DLSS_MODE").is_ok_and(|v| !v.trim().is_empty());
    let preset = if asked.dlss || mode_named { asked.mode.fsr_preset() } else { Some("native") };
    let preset = preset.context("VICTORY_DLSS_MODE=ultraperformance has no FSR preset of its scale: use dlaa, quality, balanced or performance")?;
    // SAFETY: no title code has run yet; Windows supports setting the
    // environment across threads.
    unsafe { std::env::set_var("VICTORY_FSR", preset) };
    println!("dlss           no FSR preset set: VICTORY_FSR={preset} (VICTORY_DLSS_MODE={})", asked.mode.name());
    Ok(())
}

#[cfg(test)]
mod absent_tests {
    use super::absent_title_dlls;

    #[test]
    fn title_dlls_missing_from_the_folder_are_named_once() {
        // The host provides kernel32, our runtime d3d12_xs; the rest are the
        // title's own (#930: the four DLLs beside the executable missing).
        let wanted = |dll: &str| {
            !["KERNEL32.dll", "d3d12_xs.dll"]
                .iter()
                .any(|h| h.eq_ignore_ascii_case(dll))
        };
        let imported = [
            "KERNEL32.dll",
            "d3d12_xs.dll",
            "XboxBvhBuilder.dll",
            "MSVCP140.dll",
            "Bink2Scarlett.dll",
            "xboxbvhbuilder.dll",
        ];
        let mapped = ["msvcp140.dll"];
        assert_eq!(
            absent_title_dlls(&imported, &mapped, &wanted),
            ["XboxBvhBuilder.dll", "Bink2Scarlett.dll"]
        );
    }

    #[test]
    fn a_complete_package_has_nothing_absent() {
        let wanted = |dll: &str| dll.starts_with("Title");
        assert!(absent_title_dlls(&["Title.dll", "Host.dll"], &["TITLE.DLL"], &wanted).is_empty());
        assert!(absent_title_dlls(&[], &[], &wanted).is_empty());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::sync::{Arc, Mutex};

    #[test]
    fn loader_lock_is_reentrant_and_exclusive() {
        let lock = Arc::new(super::LoaderLock::default());
        assert_eq!(lock.hold(|| lock.hold(|| 7)), 7);
        let order = Arc::new(Mutex::new(Vec::new()));
        let other = lock.hold(|| {
            let (theirs, their_order) = (lock.clone(), order.clone());
            let other = std::thread::spawn(move || {
                theirs.hold(|| their_order.lock().unwrap().push(2));
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            order.lock().unwrap().push(1);
            other
        });
        other.join().unwrap();
        assert_eq!(*order.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn cpu_feature_check_matches_host() {
        let skip = std::env::var(super::SKIP_CPU_CHECK_ENV).ok();
        #[cfg(target_arch = "x86_64")]
        let expected_ok =
            std::arch::is_x86_feature_detected!("avx2") || skip.as_deref() == Some("1");
        #[cfg(not(target_arch = "x86_64"))]
        let expected_ok = true;
        assert_eq!(super::check_cpu_features().is_ok(), expected_ok);
    }
}

#[cfg(test)]
mod cpu_check_tests {
    use super::{SKIP_CPU_CHECK_ENV, check_cpu_features_with, memory_profile_line};

    #[test]
    fn avx2_present_passes() {
        assert!(check_cpu_features_with(true, None).is_ok());
        assert!(check_cpu_features_with(true, Some("0")).is_ok());
        assert!(check_cpu_features_with(true, Some("1")).is_ok());
    }

    #[test]
    fn avx2_missing_fails_with_clear_error() {
        for skip in [None, Some(""), Some("0"), Some("true")] {
            let err = check_cpu_features_with(false, skip).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("AVX2"), "unexpected error: {msg}");
            assert!(msg.contains("Xbox Series"), "unexpected error: {msg}");
            assert!(msg.contains(SKIP_CPU_CHECK_ENV), "unexpected error: {msg}");
        }
    }

    #[test]
    fn skip_env_var_bypasses_missing_avx2() {
        assert!(check_cpu_features_with(false, Some("1")).is_ok());
    }

    #[test]
    fn memory_profile_names_the_consoles_title_memory_and_the_switches() {
        use victory_hle::console::Console;
        let line = memory_profile_line(Console::SeriesS, |name| {
            (name == "VICTORY_WINDOWS_BAR_MB").then(|| "0".to_owned())
        });
        assert!(line.starts_with("memory profile Xbox Series S: title memory 7776 MiB (0 GPU-optimal + 7776 standard)"), "{line}");
        assert!(line.contains("WINDOWS_BAR_MB=0") && line.contains("MEM_BUDGET=unset"), "{line}");
        let line = memory_profile_line(Console::SeriesX, |_| None);
        assert!(line.contains("title memory 13824 MiB (10240 GPU-optimal + 3584 standard)"), "{line}");
    }
}

#[cfg(not(windows))]
pub fn run(_: &Path, _: Unimplemented, _: bool, _: bool, _: Console) -> Result<()> {
    anyhow::bail!("running titles requires Windows")
}
