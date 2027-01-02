use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

#[cfg(windows)]
type CacheWriters = (std::fs::File, Option<std::fs::File>);

/// Both cache writers resume from offsets read at startup. Hold the files
/// through worker shutdown so another process cannot reuse stale offsets.
#[cfg(windows)]
fn cache_writers(shaders: &Path, pipelines: &Path) -> Result<CacheWriters> {
    use std::os::windows::fs::OpenOptionsExt;
    let claim = |dir: &Path| {
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(dir.join(".revive-writer.lock"))
            .with_context(|| format!("Cannot claim the cache in {}. Close other game or preparation processes and check folder permissions.", dir.display()))
    };
    let shader_lock = claim(shaders)?;
    // A pipeline override can name the shader folder (including via a junction).
    // Only check aliases on a failed second claim. Never ignore a conflict in
    // a distinct directory or a failure to identify either directory.
    match claim(pipelines) {
        Ok(lock) => Ok((shader_lock, Some(lock))),
        Err(error) => match (shaders.canonicalize(), pipelines.canonicalize()) {
            (Ok(a), Ok(b)) if a == b => Ok((shader_lock, None)),
            _ => Err(error),
        },
    }
}

// The workers are process-wide and may still drain writes after a timeout.
// Leave the handles to Windows, which closes them after thread shutdown.
#[cfg(windows)]
fn hold_writer_locks(shaders: &Path, pipelines: &Path) -> Result<()> {
    static WRITERS: std::sync::OnceLock<CacheWriters> = std::sync::OnceLock::new();
    WRITERS
        .set(cache_writers(shaders, pipelines)?)
        .map_err(|_| anyhow::anyhow!("Cache writers are already configured in this process."))
}

#[cfg(all(test, windows))]
#[test]
fn shared_caches_allow_only_one_writer() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("revive-lock-test-{}-{unique}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let [a, b, c] = ["shaders", "pipelines", "other"].map(|name| dir.join(name));
    for d in [&a, &b, &c] {
        std::fs::create_dir(d).unwrap();
    }
    let guard = cache_writers(&a, &b).unwrap();
    assert!(cache_writers(&a, &c).is_err());
    assert!(cache_writers(&c, &b).is_err());
    drop(guard);
    let alias = b.join("..").join("shaders");
    let shared = cache_writers(&a, &alias).unwrap();
    assert!(shared.1.is_none());
    assert!(cache_writers(&c, &a).is_err());
    drop(shared);
    drop(cache_writers(&a, &a).unwrap());
    drop(cache_writers(&a, &b).unwrap());
    for d in [a, b, c] {
        std::fs::remove_file(d.join(".revive-writer.lock")).unwrap();
        std::fs::remove_dir(d).unwrap();
    }
    std::fs::remove_dir(dir).unwrap();
}

/// Replay the local catalogue in a dedicated process. No game code, mods,
/// display window or saved game is needed for D3D12 pipeline creation.
pub fn prepare_pipelines(exe: &Path, drawn_only: bool) -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use vx_hle::modules::d3d12x;
    static CANCEL: AtomicBool = AtomicBool::new(false);
    let started = std::time::Instant::now();
    println!("PREPARE progress 0 0");
    anyhow::ensure!(exe.is_file(), "Choose an existing game executable.");
    vx_hle::modules::placement::opt_out_ecoqos();
    // SAFETY: Windows serializes environment changes. No GPU workers yet.
    // By default also visit the driver cache. An explicit opt-out
    // permits the manifest to skip matching undrawn graphics.
    #[cfg(windows)]
    unsafe {
        std::env::set_var("REVIVE_PRELOAD", "1");
        if !std::env::var("REVIVE_WARM_FROM_BLOBS").is_ok_and(|v| matches!(v.trim(), "0" | "off")) {
            std::env::set_var("REVIVE_WARM_FROM_BLOBS", "1");
        }
        std::env::remove_var("REVIVE_FG_BACKEND");
    }
    let cfg = vx_core::Config::load()?;
    let folder = exe.parent().unwrap_or(Path::new("."));
    let manifest = std::fs::read_to_string(folder.join("MicrosoftGame.config")).unwrap_or_default();
    let title = vx_hle::runtime::Title::from_manifest(&manifest);
    let settings = cfg.data_dir.join(format!("{:08X}", title.id)).join("settings.ini");
    let pipelines = pipelines_dir(&cfg, &settings)?;
    if !pipelines.join("created-pipelines.bin").is_file() || !pipelines.join("created-shaders.bin").is_file() {
        println!("PREPARE empty");
        anyhow::bail!("No pipeline catalogue. Import an earlier cache or play once to record pipelines.");
    }
    let shaders = cfg.cache_subdir("shaders")?;
    #[cfg(windows)]
    hold_writer_locks(&shaders, &pipelines)?;
    // This command skips normal settings startup. Resolve the saved choice
    // before device creation, where an explicit environment override wins.
    vx_gpu::bounced_light::ask(vx_hle::settings::chosen_bounced_light(&settings));
    d3d12x::configure_graphics_pipeline_residency(false);
    d3d12x::use_shader_cache(shaders, pipelines);
    d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    vx_gpu::on_failure(|why| {
        let detail = why.lines().next().unwrap_or_default().chars().take(240).collect::<String>();
        println!("PREPARE error Graphics device failure during preparation. {detail}");
        vx_core::stdio::finish();
        std::process::exit(1)
    });
    std::thread::Builder::new().name("prepare-cancel".into()).spawn(|| {
        for line in std::io::stdin().lines() {
            match line {
                Ok(s) if s.trim() == "cancel" => {
                    CANCEL.store(true, Ordering::Release);
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    })?;
    let (done, skipped) = vx_gpu::pipeline::prepare_known(drawn_only, &CANCEL, |done, total| {
        println!("PREPARE progress {done} {total}");
    }).map_err(anyhow::Error::msg)?;
    if done == 0 {
        println!("PREPARE empty");
        anyhow::bail!("No usable pipeline records. Import an earlier cache or play once.");
    }
    // Older launchers ignore this optional line. Only the unchanged done
    // line and a successful child exit can complete a preparation job.
    let elapsed_ms = started.elapsed().as_millis();
    let [loaded, made, passed, hits, misses, shared] = vx_gpu::pipeline::preparation_counts();
    println!("PREPARE stats {elapsed_ms} {loaded} {made} {passed} {hits} {misses} {shared}");
    println!("PREPARE done {done} {done} {skipped}");
    Ok(())
}

pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Option<Console>,
    stream_budget: Option<u64>,
    card_budget: Option<u64>,
    title_args: &[String],
) -> Result<()> {
    use std::sync::Arc;
    use vx_hle::{HleResolver, HostPolicy};
    use vx_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    // Opt out of Windows 11 EcoQoS throttling (`REVIVE_ECOQOS=1` keeps default).
    vx_hle::modules::placement::opt_out_ecoqos();
    // A title that relaunched itself: the old process must be gone first.
    vx_hle::modules::lifecycle::wait_for_previous();
    let cfg = vx_core::Config::load()?;
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let prepared = vx_loader::prepare(&original)?;
    let hash = prepared.original_hash.to_hex();
    let build = vx_game::identify(&hash);
    match build {
        Some(build) => println!("build          {} ({hash})", build.label),
        None => println!("build          unknown ({hash})"),
    }

    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = vx_hle::runtime::Title::from_manifest(&manifest);
    if execute {
        crate::virage::prepare_session(&cfg, title.id);
    }
    let settings = cfg.data_dir.join(format!("{:08X}", title.id)).join("settings.ini");
    let keep = vx_hle::settings::layer_value(&settings, "keep_graphics_pipelines");
    let keep_env = std::env::var_os("REVIVE_KEEP_GRAPHICS_PIPELINES");
    vx_hle::modules::d3d12x::configure_graphics_pipeline_residency(keep_graphics_pipelines(
        keep_env.as_deref(),
        keep.as_deref(),
    ));
    let images = cfg.cache_subdir("images")?;
    if execute {
        let shaders = cfg.cache_subdir("shaders")?;
        let pipelines = pipelines_dir(&cfg, &settings)?;
        #[cfg(windows)]
        hold_writer_locks(&shaders, &pipelines)?;
        vx_hle::modules::d3d12x::use_shader_cache(shaders, pipelines);
        // Opening the decoded store starts a writer and can reset an old index.
        vx_hle::modules::dstorage::use_cache(cfg.cache_subdir("dstorage")?);
    }
    // Our replacement shaders, before the title starts.
    vx_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    let image = vx_loader::load(&prepared, &images)?;
    // The title's watchdog is fed while a draw or dispatch waits for its
    // pipeline (`vx_gpu::pipeline`, "wait for every pipeline").
    if let Some(heartbeat) = vx_loader::watchdog_heartbeat(image.base(), &prepared.original_hash) {
        vx_hle::modules::d3d12x::feed_watchdog_at(heartbeat);
    }
    quiet_title_watchdog(image.base(), &prepared.original_hash);
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: one run's memory map).
    drop(prepared);
    vx_hle::runtime::set_main_image(image.base());
    vx_hle::runtime::set_image_path(image.base(), exe);
    vx_hle::modules::kernel::set_title_args(exe, title_args);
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
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    vx_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    vx_hle::modules::files::mount_at('T', &temp);
    vx_hle::runtime::set_title(vx_hle::runtime::Title { storage, ..title });
    // The command line's console, else the one chosen in the settings menu
    // (kept beside the settings file), else Series X.
    let chosen = vx_hle::settings::chosen_console(&vx_hle::runtime::title().settings_file());
    vx_hle::settings::console_from_command_line(console.is_some());
    let console = console.unwrap_or(if chosen == Some(true) { Console::SeriesS } else { Console::SeriesX });
    vx_hle::console::set(match console {
        Console::SeriesX => vx_hle::console::Console::SeriesX,
        Console::SeriesS => vx_hle::console::Console::SeriesS,
    });
    println!("console        {}", vx_hle::console::current().name());
    vx_hle::cardmem::ask(card_budget.map(|mb| mb << 20));
    let dlls = vx_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        vx_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    // The title's Bink exports go through the movie skipper when
    // REVIVE_SKIP_BINK / REVIVE_SKIP_INTRO ask for it (bound as before otherwise).
    let with_dlls = vx_hle::modules::bink::SkipMovies { inner: &with_dlls };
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
    show(&exe_name, image.bind_imports(&with_dlls, policy)?);
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    // Native PlayStation button prompts (Cross / Circle / Square / Triangle / L1-R2 / Touchpad)
    // and PC Keyboard key-cap prompts:
    //   REVIVE_PROMPTS=auto (default), chosen once at start:
    //     REVIVE_CONTROLS=mnk                      -> keyboard key caps
    //     a DualSense/DS4 pad is connected       -> PlayStation prompts
    //     REVIVE_CONTROLS=pad, or an XInput pad    -> stock Xbox prompts
    //     no controller at all                   -> keyboard key caps
    //   REVIVE_PROMPTS=playstation|ps|dualsense: force PlayStation prompts
    //   REVIVE_PROMPTS=keys|keycaps|keyboard|kb: force PC keyboard key-cap prompts
    //   REVIVE_PROMPTS=xbox: keep stock Xbox prompts
    // The settings file first: mouse and keyboard is a setting of the title's (`darner_mouse`,
    // the launcher's Controls tab and F10), and `auto` asks whether it is on.
    vx_hle::settings::load(vx_hle::runtime::title().settings_file());
    let stream_budget = crate::virage::configure_run(&cfg, &settings, stream_budget);
    {
        let style = match prompts_asked(std::env::var_os("REVIVE_PROMPTS").as_deref()) {
            PromptsAsked::Auto => auto_prompt_style(),
            PromptsAsked::Xbox => None,
            PromptsAsked::Forced(style) => Some(style),
        };
        if let Some(style) = style {
            let label = match style {
                vx_game::prompts::Style::PlayStation => "PlayStation symbols",
                vx_game::prompts::Style::KeyCaps => "Keyboard key caps",
            };
            
            if style == vx_game::prompts::Style::KeyCaps
                && vx_hle::modules::gameinput::mouse::mnk_enabled()
            {
                vx_game::prompts::use_bound_keys(
                    vx_hle::modules::gameinput::mouse::bound_keys(),
                );
            }
            
            if let Some(b) = build {
                match unsafe { vx_game::prompts::hook::install(&image, b.key_prompts, style) } {
                    Ok(()) => println!("prompts        {label}: hook placed"),
                    Err(refused) => println!("prompts        {label}: {refused}"),
                }
            }
        }
        vx_hle::modules::gameinput::install_dualsense_triggers();
    }
    // Reserve a virtual-only cushion below 4 GiB before the host D3D12 device
    // (e.g. AMD `amdxc64.dll`) is created, so the title's 32-bit descriptor
    // heap reservation always fits.
    vx_hle::modules::xmem::reserve_low4g_cushion();
    // Release DualSense adaptive triggers and stop pad rumble if `run` returns
    // normally or unwinds after startup.
    struct PadReleaseGuard;
    impl Drop for PadReleaseGuard {
        fn drop(&mut self) {
            vx_hle::modules::gameinput::shutdown();
        }
    }
    let _pad_release = PadReleaseGuard;
    // Which processors title threads run on, before anything starts one.
    vx_hle::modules::placement::start();
    // (The settings file was loaded above, before the button prompts, and so before the hooks that read it.)
    let native_taa = apply_native_taa(
        std::env::var_os("REVIVE_NATIVE_TAA").as_deref(),
        vx_hle::settings::menu_value(&settings, "native_taa").as_deref(),
        || check_native_taa(
            console,
            vx_hle::settings::requested_resolution(),
            !vx_hle::dlss::off_requested(),
            vx_hle::settings::title_taa_disabled(),
        ),
        // SAFETY: this is the mapped title before its startup. The hook
        // checks the original hash, image extent and stock scale first.
        || unsafe { crate::hooks::native_taa(&hash, image.base(), image.info().size_of_image as usize) },
    )?;
    if native_taa {
        println!("resolution     native TAA active at 2560x1440 (title temporal resolve, scale 1.0)");
    }
    if let Some(res) = vx_hle::settings::requested_resolution() {
        let series_s = matches!(console, Console::SeriesS);
        if is_ultrawide_resolution(res.0, res.1) {
            let legacy = if vx_hle::modules::d3d12x::virtual_hud() {
                anyhow::ensure!(!series_s, "experimental virtual HUD requires Series X");
                let size = vx_hle::modules::d3d12x::selected_virtual_size(res)
                    .context("HUD dimensions exceed supported texture limits")?;
                crate::hud_virtual::install(image.base(), &hash, &original, res)?;
                size
            } else {
                (3840, 2160)
            };
            // SAFETY: the mapped image is live and no title thread has started.
            unsafe { crate::hooks::ultrawide_output(&hash, image.base(), series_s, res, legacy)? };
            let _ = vx_core::NATIVE_OUTPUT.set(res);
            println!("resolution     native SDR display mode {}x{}", res.0, res.1);
        } else {
            crate::hooks::ui_pool_for_resolution(&hash, image.base(), series_s, res);
        }
    } else if matches!(console, Console::SeriesS) {
        vx_hle::modules::d3d12x::set_default_present_cap(1920, 1080);
    }
    drop(original);
    vx_loader::report_crashes();
    vx_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    vx_hle::modules::kernel::report_host_aborts();
    vx_hle::runtime::use_console_timers();
    // Every thread's stack when the title stops for good (the stall observer).
    vx_hle::modules::d3d12x::stacks_at_stall(vx_loader::dump_stacks);
    // Where the title's threads are once a stall passes 5 s.
    vx_hle::modules::d3d12x::title_samples_at_stall(vx_loader::sample_title_threads);
    // Where the processor's time goes (`REVIVE_CPU_SAMPLES`).
    vx_loader::sample_cpu();
    #[cfg(feature = "diagnostics")]
    diagnostics();
    // Before any hook: it aims the title's instructions at moved arrays, and a detour's copy of some would not follow.
    crate::subrender::recording_threads(&hash, image.base());
    bvh_builder(&image, &hash)?;
    // SAFETY: original hash, mapped retail sites checked by each installer.
    // No title thread runs yet. The builder's hook state is final.
    unsafe {
        let size = image.info().size_of_image as usize;
        crate::hooks::ray_scene::install(&hash, image.base(), size)?;
        crate::adaptive::install_title_hooks(&hash, image.base(), size, stream_budget, card_budget);
        crate::hooks::screen_textures::install(&hash, image.base(), size);
    }
    crate::hooks::constant_uploads(&hash, image.base());
    crate::zeroing::install(&hash, image.base());
    crate::hooks::audio_mix_unlock(&hash, image.base());
    crate::hooks::capacities(&hash, image.base());
    crate::pieces::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::stream_pager(&hash, image.base(), stream_budget.map(|mb| mb << 20)).map_err(anyhow::Error::msg)?;
    crate::mips::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::streamed_final(&hash, image.base());
    // SAFETY: the title image is mapped and no title thread has started.
    unsafe { vx_hle::water_order::install(&hash, image.base(), image.info().size_of_image as usize) };
    crate::hooks::render_phases(&hash, image.base());
    crate::hooks::render_phases_create(&hash, image.base());
    crate::hooks::phase_queue_room(&hash, image.base());
    crate::hooks::reflex(&hash, image.base());
    crate::hooks::global_tables(&hash, image.base());
    crate::hooks::descriptor_tables(&hash, image.base());
    crate::hooks::wcheap_final(&hash, image.base());
    dlss(&hash, &image, native_taa)?;
    if vx_hle::modules::d3d12x::virtual_hud()
        && let Some(mode) = vx_game::hooks::hooks(&hash).and_then(|hooks| hooks.upscaler_mode)
        && let Some(&output) = vx_core::NATIVE_OUTPUT.get()
        && crate::hooks::frame_reset_for_hud(image.base(), &mode)
    {
        crate::hud_virtual::configure_live(image.base(), image.base() + mode.reset_request, output);
    }
    crate::hooks::view_pool_free(&hash, image.base());
    crate::hooks::stream_band_choice(&hash, image.base());
    crate::hooks::settings(&hash, image.base());
    crate::hooks::first_person(&hash, image.base());
    crate::hooks::heat_mirage(&hash, image.base());
    crate::hooks::turn_limit(&hash, image.base());
    crate::hooks::rain_height_range(&hash, image.base());
    // The mouse on the world map (build 1.0.2.1 only), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { vx_hle::mapmouse::install(image.base()) };
    crate::copyback::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    #[cfg(feature = "diagnostics")]
    crate::hooks::mip_counts(&hash, image.base());
    #[cfg(feature = "diagnostics")]
    crate::hooks::speech(&hash, image.base());
    crate::hooks::video_planes(&hash, image.base());
    crate::heap_events::heap_events(&hash, image.base());
    // batch B3: the title's crash guards; each compares the bytes it changes and refuses another build.
    crate::record_room::install(&hash, image.base());
    crate::poolfull::install(&hash, image.base());
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { vx_hle::crashguard::install(&hash, image.base()) };
    // SAFETY: as above.
    unsafe { vx_hle::crashguard::install_sr_destroy(&hash, image.base()) };
    crate::jobpool::install(&hash, image.base());
    // SAFETY: the mapped title image of that size; no title thread runs yet.
    unsafe { vx_hle::recguard::install(&hash, image.base(), image.info().size_of_image as usize) };
    crate::constheap::install(&hash, image.base());
    crate::vehpool::install(&hash, image.base(), image.info().size_of_image as usize);
    crate::spinfix::install(&hash, image.base());
    // Room for twice the things of the world made in full (`REVIVE_OBJECT_ROOM`), and the
    // places where the title ends or stands still over what its code does not look at
    // (`REVIVE_TITLE_ENDS`). Build 1.0.2.1 only; each compares the code it goes by first.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { crate::object_room::install(&hash, image.base()) };
    // SAFETY: as above.
    unsafe { crate::title_ends::install(&hash, image.base()) };
    // Native AVX-512 / AVX2 software occlusion rasterizers (`REVIVE_OCCLUSION_RASTER`,
    // on by default) and plain-store GPU batch-list 32-bit fill (`REVIVE_BATCH_LIST_FILL`,
    // on by default). Build 1.0.2.1 only; every byte is compared first.
    {
        let size = image.info().size_of_image as usize;
        // SAFETY: the mapped title image; no title thread runs yet.
        unsafe { crate::occlusion_raster::install(&hash, image.base(), size) };
        // SAFETY: as above.
        unsafe { crate::batch_list_fill::install(&hash, image.base(), size) };
    }
    // Mistakes of the title's own mission scripts (`REVIVE_FIX_*`, all off by default),
    // before the title loads a script.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { crate::script_fixes::install(&hash, image.base(), image.info().size_of_image as usize) };
    // Direct 1:1 mouse camera (`REVIVE_MOUSE_CAMERA=direct`), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { vx_hle::mousehook::install(image.base()) };
    // Keyboard driving and the vehicle camera auto-center switch (both opt-in).
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { vx_hle::vehicle::install(&hash, image.base()) };
    // Waking the title's job workers at its main thread's task-graph joins
    // (`REVIVE_JOIN_WAKE`, auto-on at 12+ logical threads; 0 disables).
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { vx_hle::joinwake::install(&hash, image.base()) };
    // The title's thread priorities retuned (`REVIVE_TITLE_PRIO=lmb`, off by
    // default), on the known build only.
    vx_hle::modules::placement::title_prio::install(&hash, image.base());
    // NVIDIA cards: the driver's command memory taken ahead, its background work ended.
    vx_gpu::ready_for_play();
    // The render thread's fence poll asleep on the fence instead of spinning
    // `Sleep(0)` (`REVIVE_FENCE_POLL_SLEEP`, on by default; `0` leaves `Sleep(0)`);
    // every byte is compared first.
    if vx_gpu::fence::poll_sleep() {
        let size = image.info().size_of_image as usize;
        // Its sleeps on the fence are counted where its `Sleep(0)` is
        // (`REVIVE_CARD_TIMES`), so the time at the fence compares.
        vx_gpu::fence::set_poll_place(vx_loader::fence_poll::SLEEP_PLACE);
        // SAFETY: the mapped title image; no title thread runs yet.
        unsafe { vx_loader::fence_poll::install(image.base(), size, vx_gpu::fence::wait_polled) };
    } else {
        tracing::info!(
            "fence poll (REVIVE_FENCE_POLL_SLEEP=0): left spinning Sleep(0) as the title ships it"
        );
    }
    // Opt-in user-space SysDependency WaitOnAddress futex (`REVIVE_JOB_FUTEX=1`),
    // installed after `joinwake` so both compose cleanly.
    crate::hooks::job_futex(&hash, image.base());
    // The benchmark harness (`REVIVE_BENCH`, `REVIVE_BENCH_COORDS`; nothing of
    // it without them): the title's task-queue function calls ours first,
    // after every hook of ReVIve's (it compares the function's first bytes
    // and leaves anything else alone), then the harness's thread starts.
    #[cfg(all(windows, target_arch = "x86_64"))]
    if vx_hle::bench::enabled() {
        crate::hooks::benchmark_camera_source(&hash, image.base());
        let size = image.info().size_of_image as usize;
        let hook: extern "system" fn(i32, usize) = vx_hle::title_queue_hook;
        // SAFETY: the image stays mapped and nothing of it has run yet; the
        // hook is a function of ours of that signature that does not unwind.
        unsafe { vx_loader::queue_hook::apply_logged(image.base(), size, hook as usize) };
        vx_hle::bench::start(image.base());
    }
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    vx_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    crate::virage::on_title_ready(&image);
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls, vx_hle::modules::placement::title_thread)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    println!("title exited with {code}");
    Ok(())
}

/// The folder compiled pipelines are kept in: `REVIVE_PIPELINE_CACHE_DIR`,
/// else `pipeline_cache_dir` of the title's settings file (read here, before
/// the title starts), else the cache's `pipelines`. A folder asked for that
/// is inside the source tree or cannot be made is said once, and the
/// cache's is used.
fn pipelines_dir(cfg: &vx_core::Config, settings: &Path) -> Result<std::path::PathBuf> {
    use vx_core::config::{PipelinesFrom, cache_dir_at, pipelines_override};
    let setting = vx_hle::settings::layer_value(settings, "pipeline_cache_dir");
    let env = std::env::var_os("REVIVE_PIPELINE_CACHE_DIR");
    if let Some((dir, from)) = pipelines_override(env.as_deref(), setting.as_deref()) {
        let by = match from {
            PipelinesFrom::Env => "REVIVE_PIPELINE_CACHE_DIR".to_owned(),
            PipelinesFrom::Settings => format!("pipeline_cache_dir in {}", settings.display()),
        };
        match cache_dir_at(&dir) {
            Ok(dir) => {
                let fixed = from == PipelinesFrom::Env && pipelines_override(None, setting.as_deref()).is_some();
                println!(
                    "pipelines      kept in {} (from {by}){}",
                    dir.display(),
                    if fixed { "; fixed by the environment: pipeline_cache_dir (REVIVE_PIPELINE_CACHE_DIR)" } else { "" }
                );
                return Ok(dir);
            }
            Err(e) => tracing::warn!(
                "pipeline cache: {} (from {by}) cannot be used ({e:#}); the cache's pipelines folder is used",
                dir.display()
            ),
        }
    }
    cfg.cache_subdir("pipelines")
}

/// Whether warmed graphics pipelines stay resident: `REVIVE_KEEP_GRAPHICS_PIPELINES`
/// when set, else `keep_graphics_pipelines` in settings.ini. The variable is read
/// trimmed, as `REVIVE_PRELOAD` is: cmd's `set REVIVE_KEEP_GRAPHICS_PIPELINES=1 && ...`
/// leaves `1 `, which was read as off with no word. Any value but `0` or `1` is
/// still off, and is now said.
fn keep_graphics_pipelines(env: Option<&std::ffi::OsStr>, setting: Option<&str>) -> bool {
    let Some(value) = env else {
        return setting == Some("on");
    };
    match value.to_str().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => {
            tracing::warn!(
                value = ?value,
                "REVIVE_KEEP_GRAPHICS_PIPELINES: not 0 or 1, graphics pipelines are not kept resident"
            );
            false
        }
    }
}

#[cfg(test)]
mod pipeline_residency_tests {
    use super::keep_graphics_pipelines;
    use std::ffi::OsStr;

    #[test]
    fn residency_is_opt_in_and_environment_overrides_the_settings_file() {
        assert!(!keep_graphics_pipelines(None, None));
        assert!(!keep_graphics_pipelines(None, Some("default")));
        assert!(!keep_graphics_pipelines(None, Some("off")));
        assert!(keep_graphics_pipelines(None, Some("on")));
        assert!(keep_graphics_pipelines(Some(OsStr::new("1")), Some("off")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("0")), Some("on")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("invalid")), Some("on")));
    }

    #[test]
    fn the_environment_value_is_read_trimmed() {
        // cmd's `set NAME=1 && revive-runtime ...` keeps the space before `&&`.
        assert!(keep_graphics_pipelines(Some(OsStr::new("1 ")), None));
        assert!(keep_graphics_pipelines(Some(OsStr::new(" 1\t")), Some("off")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("0 ")), Some("on")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("")), Some("on")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("11")), None));
    }
}

/// The title's calls into the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`) go to `vx_gpu::bvh`, which answers the prebuild with the host's
/// sizes and the build, rehydrate and copy calls with host structures alone (the prebuild with
/// the DLL's own when the host has no ray tracing), and the title's structure memory is the
/// layer's buffers (`crate::hooks::bvh_memory`). Only if all four imports are there and both
/// memory functions are detoured; else no import is touched (a detour placed runs the function
/// as it was), and nothing builds the title's structures.
fn bvh_builder(image: &vx_loader::LoadedImage, hash: &str) -> Result<()> {
    use vx_hle::bvh;
    const DLL: &str = "xboxbvhbuilder";
    const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@";
    let imports = [
        (PREBUILD, bvh::prebuild as *const () as usize),
        ("?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::build as *const () as usize),
        ("?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::rehydrate as *const () as usize),
        ("?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@", bvh::copy as *const () as usize),
    ];
    // All four first: one missing, or bound to nothing (the prebuild's is called without host
    // ray tracing), leaves every slot as it was.
    let bound = |symbol: &str| image.bound_import(DLL, symbol).is_some_and(|(_, at)| at != 0);
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| !bound(symbol)) {
        tracing::warn!("hook: none for the ray-tracing structure builder: no bound import {missing}");
        return Ok(());
    }
    if !crate::hooks::bvh_memory(hash, image.base()) {
        tracing::warn!("hook: none for the ray-tracing structure builder: its structure memory's functions are not detoured");
        return Ok(());
    }
    let mut console_prebuild = 0;
    for (symbol, entry) in imports {
        let original = image.hook_import(DLL, symbol, entry)?;
        if symbol == PREBUILD {
            console_prebuild = original.unwrap_or(0);
        }
        tracing::debug!("hook: {symbol} (host ray tracing)");
    }
    bvh::now_hooked(console_prebuild);
    Ok(())
}

/// Unless `REVIVE_UPSCALER=off` (or `0`): the title's FidelityFX upscaler is answered
/// by DLSS, FSR or DittoSR (`vx_gpu::dlss`, `vx_gpu::fsr`): the four
/// FidelityFX imports go to the layer and the title's upscaler pick is
/// detoured to the FidelityFX path. Everything is checked first (the build's
/// hooks, the imports, NGX, AMD's runtime and DittoSR's on the host device);
/// each one missing is said, and with none the title is left as it is.
fn dlss(hash: &str, image: &vx_loader::LoadedImage, native_taa: bool) -> Result<()> {
    use vx_hle::dlss;
    const DLL: &str = "amd_fidelityfx_loader_xbox";
    let mode = vx_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode);
    if native_taa || !dlss::wanted() {
        // A saved Off normally permits a live switch. This run's scene
        // scale is fixed, so keep the title path until the next launch.
        if native_taa {
            dlss::not_used("native TAA is active until restart");
        }
        if let Some(mode) = mode {
            crate::hooks::upscaler_mode_pick_only(image.base(), &mode);
        }
        return Ok(());
    }
    let not_used = |why: &str| {
        println!("dlss           not used: {why}");
        dlss::not_used(why);
        if let Some(mode) = mode {
            crate::hooks::upscaler_mode_pick_only(image.base(), &mode);
        }
    };
    let Some(mode) = mode else {
        println!("dlss           not used: no hooks for this build (the upscaler's pick)");
        dlss::not_used("no hooks for this build (the upscaler's pick)");
        return Ok(());
    };
    let imports = [
        ("ffxCreateContext", dlss::create_context as *const () as usize),
        ("ffxDestroyContext", dlss::destroy_context as *const () as usize),
        ("ffxDispatch", dlss::dispatch as *const () as usize),
        ("ffxQuery", dlss::query as *const () as usize),
    ];
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| image.bound_import(DLL, symbol).is_none()) {
        not_used(&format!("no import {missing}"));
        return Ok(());
    }
    // Each upscaler readied by itself: one missing leaves the other.
    let mut ready = false;
    let (amd, ditto) = (vx_hle::ffx::Library::Amd, vx_hle::ffx::Library::Ditto);
    for (upscaler, name, prepared) in [
        (dlss::DLSS, "DLSS", dlss::prepare()),
        (dlss::FSR, "FSR", vx_hle::fsr::prepare(amd)),
        (dlss::DITTO, "DittoSR", vx_hle::fsr::prepare(ditto)),
        (dlss::XESS, "XeSS", vx_hle::xess::prepare()),
    ] {
        match prepared {
            Ok(line) => {
                println!("dlss           {name}: {line}");
                ready = true;
            }
            Err(why) => {
                println!("dlss           {name} not there: {why}");
                dlss::missing(upscaler, &why);
            }
        }
    }
    if !ready {
        not_used("neither DLSS, FSR, DittoSR nor XeSS is there");
        return Ok(());
    }
    // The imports first: only the FidelityFX path calls them, and it is not
    // taken until the pick is detoured. The console's FidelityFX code is
    // never called.
    for (symbol, entry) in imports {
        image.hook_import(DLL, symbol, entry)?;
        tracing::debug!("hook: {symbol} (REVIVE_UPSCALER)");
    }
    if crate::hooks::upscaler_mode(image.base(), &mode) {
        // Frame generation goes by the upscaler dispatch's inputs.
        crate::hooks::camera_source(hash, image.base());
        // Each generator's answer: NGX's where DLSS's prepare made it
        // ready, AMD's where its runtime loads (`vx_hle::ffx::prepare`).
        for line in vx_hle::dlssfg::prepare() {
            println!("dlss           {line}");
        }
    }
    Ok(())
}

/// The debugging aids (README): scheduled stack dumps.
#[cfg(feature = "diagnostics")]
fn diagnostics() {
    vx_loader::dump_stacks_on_schedule();
    vx_hle::modules::audio::timing_probe();
}

/// DLLs the host or our runtime provide are never taken from the title.
fn title_dll(host: &vx_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !vx_hle::registry().iter().any(|m| m.serves(dll))
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
struct LateDlls {
    host: vx_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: vx_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, vx_loader::LoadedImage)>>,
    lock: LoaderLock,
}

impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, vx_loader::BindReport),
    ) -> Result<Option<usize>> {
        use vx_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = vx_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = vx_hle::HleResolver::new(self.host.clone());
                let old = vx_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = vx_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                // As at startup: Bink imports of DLLs loaded later too.
                let resolver = vx_hle::modules::bink::SkipMovies { inner: &resolver };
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
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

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
        // Released on every path out of `hold`, including a panicking `f`:
        // otherwise a panic inside a DLL load leaves the count at 1 and the
        // owner at a dead thread, and every later `hold` waits forever.
        struct Release<'a>(&'a LoaderLock);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                let mut owner = self.0.owner.lock().unwrap_or_else(|e| e.into_inner());
                owner.1 -= 1;
                if owner.1 == 0 {
                    owner.0 = None;
                    self.0.free.notify_one();
                }
            }
        }
        let _release = Release(self);
        f()
    }
}

#[cfg(test)]
mod loader_lock_tests {
    use super::LoaderLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    /// A panicking closure inside `hold` must not leak the lock: later
    /// `hold`s from other threads must still get in (pre-fix they hang,
    /// because the owner stays `Some(dead thread)` and the count at 1).
    #[test]
    fn hold_releases_the_lock_when_the_closure_panics() {
        let lock = Arc::new(LoaderLock::default());
        let panicked = {
            let lock = lock.clone();
            // Keep the panic message out of the test log.
            let hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(|_| {}));
            let result = std::thread::spawn(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lock.hold(|| panic!("dll load failed"))))
            })
            .join()
            .expect("the worker thread itself must not panic");
            std::panic::set_hook(hook);
            result
        };
        assert!(panicked.is_err(), "the panic must propagate out of hold");

        let counter = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let worker = {
            let lock = lock.clone();
            let counter = counter.clone();
            std::thread::spawn(move || {
                lock.hold(|| {
                    counter.fetch_add(1, Ordering::SeqCst);
                });
                let _ = tx.send(());
            })
        };
        // Fail rather than hang if the lock leaked.
        assert!(
            rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "hold() deadlocked after a panicking load"
        );
        assert_eq!(counter.load(Ordering::SeqCst), 1);
        let _ = worker.join();
    }
}

/// What `REVIVE_PROMPTS` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptsAsked {
    /// `auto`, and unset, empty or unknown: chosen at start.
    Auto,
    /// `xbox`: the title's own prompts.
    Xbox,
    /// `playstation` (`ps`, `dualsense`) or `keys` (`keycaps`, `keyboard`, `kb`).
    Forced(vx_game::prompts::Style),
}

/// `REVIVE_PROMPTS`, as [`vx_core::switch::word`] reads it.
fn prompts_asked(value: Option<&std::ffi::OsStr>) -> PromptsAsked {
    use vx_game::prompts::Style;
    let words = [
        "auto",
        "playstation",
        "ps",
        "dualsense",
        "keys",
        "keycaps",
        "keyboard",
        "kb",
        "xbox",
    ];
    match vx_core::switch::word_in("REVIVE_PROMPTS", value, &words) {
        Some("xbox") => PromptsAsked::Xbox,
        Some("playstation" | "ps" | "dualsense") => PromptsAsked::Forced(Style::PlayStation),
        Some("keys" | "keycaps" | "keyboard" | "kb") => PromptsAsked::Forced(Style::KeyCaps),
        _ => PromptsAsked::Auto,
    }
}

/// The prompt style `REVIVE_PROMPTS=auto` picks, once at start: key caps when
/// mouse & keyboard is asked for (`REVIVE_CONTROLS=mnk`) or no controller is
/// connected, PlayStation symbols for a DualSense/DS4, else the stock Xbox
/// prompts (`None`).
fn auto_prompt_style() -> Option<vx_game::prompts::Style> {
    use vx_hle::modules::gameinput::{self, mouse::ControlsMode};
    let mode = gameinput::mouse::controls_mode();
    let style = pick_prompt_style(
        mode,
        gameinput::playstation_pad_present,
        gameinput::xinput_pad_present,
    );
    tracing::info!(
        controls = match mode {
            ControlsMode::Mnk => "mnk",
            ControlsMode::Pad => "pad",
            ControlsMode::Auto => "auto",
        },
        style = match style {
            Some(vx_game::prompts::Style::KeyCaps) => "key caps",
            Some(vx_game::prompts::Style::PlayStation) => "PlayStation",
            None => "Xbox",
        },
        "prompts: REVIVE_PROMPTS=auto picked the button style"
    );
    style
}

/// [`auto_prompt_style`]'s choice; the pad checks are asked only when needed
/// (an empty XInput slot is slow to answer).
fn pick_prompt_style(
    mode: vx_hle::modules::gameinput::mouse::ControlsMode,
    playstation_pad: impl FnOnce() -> bool,
    xinput_pad: impl FnOnce() -> bool,
) -> Option<vx_game::prompts::Style> {
    use vx_game::prompts::Style;
    use vx_hle::modules::gameinput::mouse::ControlsMode;
    if mode == ControlsMode::Mnk {
        Some(Style::KeyCaps)
    } else if playstation_pad() {
        Some(Style::PlayStation)
    } else if mode == ControlsMode::Pad || xinput_pad() {
        None
    } else {
        Some(Style::KeyCaps)
    }
}

#[cfg(test)]
mod prompt_style_tests {
    use super::{PromptsAsked, pick_prompt_style, prompts_asked};
    use vx_game::prompts::Style;
    use vx_hle::modules::gameinput::mouse::ControlsMode;
    use std::ffi::OsStr;

    #[test]
    fn prompts_variable_maps_each_word_to_its_style() {
        let asked = |v: &str| prompts_asked(Some(OsStr::new(v)));
        assert_eq!(prompts_asked(None), PromptsAsked::Auto, "unset");
        assert_eq!(asked("auto"), PromptsAsked::Auto);
        assert_eq!(asked("xbox"), PromptsAsked::Xbox);
        for v in ["playstation", "ps", "dualsense", " PS "] {
            assert_eq!(asked(v), PromptsAsked::Forced(Style::PlayStation), "{v:?}");
        }
        for v in ["keys", "keycaps", "keyboard", "kb", "Keys\r"] {
            assert_eq!(asked(v), PromptsAsked::Forced(Style::KeyCaps), "{v:?}");
        }
    }

    #[test]
    fn prompts_variable_reads_empty_and_unknown_as_auto() {
        for v in ["", "key", "playstation5", "1"] {
            let asked = prompts_asked(Some(OsStr::new(v)));
            assert_eq!(asked, PromptsAsked::Auto, "{v:?}");
        }
    }

    #[test]
    fn mouse_and_keyboard_asked_for_shows_key_caps_even_with_pads() {
        assert_eq!(pick_prompt_style(ControlsMode::Mnk, || true, || true), Some(Style::KeyCaps));
    }

    #[test]
    fn playstation_pad_shows_playstation_symbols() {
        assert_eq!(pick_prompt_style(ControlsMode::Auto, || true, || false), Some(Style::PlayStation));
        assert_eq!(pick_prompt_style(ControlsMode::Pad, || true, || false), Some(Style::PlayStation));
    }

    #[test]
    fn xbox_pad_or_pad_mode_keeps_xbox_prompts() {
        assert_eq!(pick_prompt_style(ControlsMode::Auto, || false, || true), None);
        assert_eq!(pick_prompt_style(ControlsMode::Pad, || false, || false), None);
    }

    #[test]
    fn no_controller_shows_key_caps() {
        assert_eq!(pick_prompt_style(ControlsMode::Auto, || false, || false), Some(Style::KeyCaps));
    }

    #[test]
    fn mnk_never_asks_about_pads() {
        let style = pick_prompt_style(
            ControlsMode::Mnk,
            || panic!("PlayStation check asked"),
            || panic!("XInput check asked"),
        );
        assert_eq!(style, Some(Style::KeyCaps));
    }
}

/// The start options chosen in the settings menu (its own file beside the
/// title's settings file, `vx_hle::settings`): each variable the
/// environment does not set is set from it, each budget the command line
/// does not give is taken from it. Run before the advisor, mods and title.
pub fn menu_choices(exe: &Path, stream: Option<u64>, card: Option<u64>) -> (Option<u64>, Option<u64>) {
    let Ok(cfg) = vx_core::Config::load() else { return (stream, card) };
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    let manifest = std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = vx_hle::runtime::Title::from_manifest(&manifest);
    let Ok(storage) = cfg.data_subdir(&format!("{:08X}/storage", title.id)) else { return (stream, card) };
    let settings = storage.with_file_name("settings.ini");
    let value = |key: &str| vx_hle::settings::menu_value(&settings, key);
    let vars: [(&str, &'static str, fn(&str) -> Option<&'static str>); 22] = [
        ("mesh_count", "REVIVE_MESH_COUNT", mesh_count_choice),
        ("controls", "REVIVE_CONTROLS", |v| match v {
            "mnk" => Some("mnk"),
            "pad" => Some("pad"),
            _ => None,
        }),
        ("prompts", "REVIVE_PROMPTS", |v| match v {
            "xbox" => Some("xbox"),
            "playstation" => Some("playstation"),
            "keys" => Some("keys"),
            _ => None,
        }),
        ("ds_triggers", "REVIVE_DS_TRIGGERS", |v| match v {
            "0" => Some("0"),
            "1" => Some("1"),
            _ => None,
        }),
        ("ds_trigger_strength", "REVIVE_DS_TRIGGER_STRENGTH", |v| match v {
            "medium" => Some("medium"),
            "weak" => Some("weak"),
            "off" => Some("off"),
            _ => None,
        }),
        ("ds_lightbar", "REVIVE_DS_LIGHTBAR", |v| match v {
            "off" => Some("off"),
            "blue" => Some("blue"),
            "red" => Some("red"),
            "amber" => Some("amber"),
            "magenta" => Some("magenta"),
            "white" => Some("white"),
            _ => None,
        }),
        ("ds_haptics", "REVIVE_DS_HAPTICS", |v| match v {
            "0" => Some("0"),
            "1" => Some("1"),
            _ => None,
        }),
        ("haptics_gain", "REVIVE_HAPTICS_GAIN_DB", |v| match v {
            "0" => Some("0"),
            "4" => Some("4"),
            "6" => Some("6"),
            "8" => Some("8"),
            "10" => Some("10"),
            "12" => Some("12"),
            "14" => Some("14"),
            _ => None,
        }),
        ("mfg_unlocker", "REVIVE_MFG_UNLOCKER", |v| (v == "1").then_some("1")),
        ("fg_backend", "REVIVE_FG_BACKEND", |v| (v == "streamline").then_some("streamline")),
        ("mip_bias", "REVIVE_MIP_BIAS", |v| match v {
            "auto" => Some("auto"),
            "auto-soft" => Some("auto-soft"),
            "-0.5" => Some("-0.5"),
            "-1.0" => Some("-1.0"),
            _ => None,
        }),
        ("fsr_version", "REVIVE_FSR_VERSION", |v| match v {
            "4" => Some("4"),
            "3.1" => Some("3.1"),
            "2.3" => Some("2.3"),
            _ => None,
        }),
        ("xefg_queue", "REVIVE_XEFG_QUEUE", |v| (v == "graphics").then_some("graphics")),
        ("perf_overlay", "REVIVE_PERF_OVERLAY", |v| match v {
            "mini" => Some("mini"),
            "1" | "medium" => Some("medium"),
            _ => None,
        }),
        ("advisor", "REVIVE_NO_ADVISOR", |v| (v == "0").then_some("1")),
        ("stretch", "REVIVE_STRETCH", |v| (v == "1").then_some("1")),
        ("display_mode", "REVIVE_DISPLAY_MODE", |v| (v == "borderless").then_some("borderless")),
        ("panel_corner", "REVIVE_PANEL_CORNER", |v| match v {
            "top-right" => Some("top-right"),
            "bottom-left" => Some("bottom-left"),
            "bottom-right" => Some("bottom-right"),
            _ => None,
        }),
        ("panel_opacity", "REVIVE_PANEL_OPACITY", |v| match v {
            "0" => Some("0"),
            "25" => Some("25"),
            "75" => Some("75"),
            "100" => Some("100"),
            _ => None,
        }),
        ("panel_small_detail", "REVIVE_PANEL_SMALL_DETAIL", |v| (v == "0").then_some("0")),
        ("panel_scale", "REVIVE_PANEL_SCALE", |v| match v {
            "50" => Some("50"),
            "60" => Some("60"),
            "70" => Some("70"),
            "80" => Some("80"),
            "90" => Some("90"),
            "110" => Some("110"),
            "120" => Some("120"),
            "130" => Some("130"),
            "140" => Some("140"),
            "150" => Some("150"),
            _ => None,
        }),
        ("panel_color", "REVIVE_PANEL_COLOR", |v| match v {
            "plum" => Some("plum"),
            "graphite" => Some("graphite"),
            "navy" => Some("navy"),
            "petrol" => Some("petrol"),
            "forest" => Some("forest"),
            "wine" => Some("wine"),
            "violet" => Some("violet"),
            "brown" => Some("brown"),
            "midnight" => Some("midnight"),
            _ => None,
        }),
    ];
    for (key, var, to) in vars {
        if std::env::var_os(var).is_some() {
            continue;
        }
        if let Some(to) = value(key).as_deref().and_then(to) {
            // SAFETY: at the start, before any thread of ours reads the environment.
            unsafe { std::env::set_var(var, to) };
            vx_hle::settings::set_by_menu(var);
            println!("settings       menu: {var}={to}");
        }
    }
    // The mission fixes: each off unless the menu's file has it on.
    for (key, var) in crate::script_fixes::FIXES {
        if std::env::var_os(var).is_none() && value(key).as_deref() == Some("1") {
            // SAFETY: at the start, before any thread of ours reads the environment.
            unsafe { std::env::set_var(var, "1") };
            vx_hle::settings::set_by_menu(var);
            println!("settings       menu: {var}=1");
        }
    }
    hud_from_menu(&value);
    let budget = |key: &str| value(key).and_then(|v| crate::parse_budget_mb(&v).ok());
    (stream.or_else(|| budget("stream_budget")), card.or_else(|| budget("card_budget")))
}
/// The performance HUD's options in the menu's file (`hud_preset = ...` and the rest,
/// `vx_gpu::overlay::hud::config::KEYS`), given to the HUD as one variable, `REVIVE_HUD`
/// (`preset=...;anchor=...`), unless the environment sets it.
fn hud_from_menu(value: &dyn Fn(&str) -> Option<String>) {
    if std::env::var_os("REVIVE_HUD").is_some() {
        return;
    }
    let spec = hud_spec(|key| value(&format!("hud_{key}")));
    if spec.is_empty() {
        return;
    }
    // SAFETY: at the start, before any thread of ours reads the environment.
    unsafe { std::env::set_var("REVIVE_HUD", &spec) };
    vx_hle::settings::set_by_menu("REVIVE_HUD");
    println!("settings       menu: REVIVE_HUD={spec}");
}

/// The `REVIVE_HUD` value of the HUD's options `value` gives (by their keys without `hud_`):
/// each set one as `key=value`, `;` between.
fn hud_spec(value: impl Fn(&str) -> Option<String>) -> String {
    vx_gpu::overlay::hud::config::KEYS
        .iter()
        .filter_map(|key| {
            let v = value(key)?;
            let v = v.trim();
            (!v.is_empty() && !v.contains(['=', ';'])).then(|| format!("{key}={v}"))
        })
        .collect::<Vec<_>>()
        .join(";")
}

#[cfg(test)]
#[test]
fn the_huds_menu_keys_become_one_variable_the_hud_reads() {
    let menu = |key: &str| match key {
        "preset" => Some("benchmark".to_owned()),
        "anchor" => Some(" bottom-right ".to_owned()),
        "widgets" => Some("fps,graph,clock".to_owned()),
        "theme" => Some(String::new()),
        "accent" => Some("bad;value".to_owned()),
        _ => None,
    };
    let spec = hud_spec(menu);
    assert_eq!(spec, "preset=benchmark;widgets=fps,graph,clock;anchor=bottom-right");
    let mut c = vx_gpu::overlay::hud::config::Config::default();
    assert_eq!(c.apply_spec(&spec), ["preset", "widgets", "anchor"]);
    assert_eq!(c.anchor, vx_gpu::overlay::hud::config::Anchor::BottomRight);
}

/// `REVIVE_TITLE_WATCHDOG=0`: the title's watchdog is told to quit. It ends
/// the process when its heartbeat has not changed for 30 one-second ticks,
/// by writing to address 0 (`+0x23cf683`, which reads as a crash); ReVIve
/// feeds the heartbeat while a draw waits for its pipeline, but a stall
/// elsewhere (stream-in, a long driver call) still trips it. In
/// VIctory-NVIDIA every run on an RTX 5060 Laptop that ended at
/// `+0x23cf683` had stood 30 s with its frames stopped first. The flag is
/// set again every half second, as the title may clear it while it starts.
/// Off by default: with it a real hang stays a hang instead of ending.
fn quiet_title_watchdog(base: usize, hash: &blake3::Hash) {
    if !std::env::var("REVIVE_TITLE_WATCHDOG").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    let Some(flag) = vx_loader::watchdog_quit_flag(base, hash) else {
        eprintln!("REVIVE_TITLE_WATCHDOG=0: the title's watchdog is not where it is in 1.0.2.1; left alone");
        return;
    };
    eprintln!("REVIVE_TITLE_WATCHDOG=0: the title's 30 s watchdog is told to quit");
    let started = std::thread::Builder::new().name("vx-watchdog-off".to_owned()).spawn(move || loop {
        // SAFETY: a byte of the image's writable data (the flag the
        // watchdog reads), found by `watchdog_quit_flag`.
        let byte = unsafe { &*(flag as *const std::sync::atomic::AtomicU8) };
        byte.fetch_or(1, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(500));
    });
    if let Err(error) = started {
        eprintln!("REVIVE_TITLE_WATCHDOG=0: the title's watchdog could not be told to quit: {error}");
    }
}

fn mesh_count_choice(value: &str) -> Option<&'static str> {
    match value {
        "off" => Some("0"),
        "heap" => Some("heap"),
        "all" => Some("1"),
        _ => None, // Auto checks eligibility at the point of execution.
    }
}

// Saved preferences can outlive a display, preset or build. Only an explicit
// environment request is strict. An actual write failure always propagates.
fn apply_native_taa(
    override_value: Option<&std::ffi::OsStr>,
    saved: Option<&str>,
    check: impl FnOnce() -> Result<()>,
    apply: impl FnOnce() -> Result<bool>,
) -> Result<bool> {
    if !override_value.map_or(saved == Some("on"), |v| v == "1") {
        return Ok(false);
    }
    let reason = match check() {
        Err(err) => err,
        Ok(()) if apply()? => return Ok(true),
        Ok(()) => anyhow::anyhow!("native TAA requires the original retail temporal scale"),
    };
    if override_value.is_some() {
        return Err(reason);
    }
    tracing::warn!("settings: skipping saved native TAA for this run: {reason}");
    Ok(false)
}

// Limit the initial comparison to a verified display mode. The wide path
// already sets the temporal scale and must never be patched a second time.
fn check_native_taa(console: Console, output: Option<(u32, u32)>, pc_upscaler: bool, taa_disabled: bool) -> Result<()> {
    anyhow::ensure!(!pc_upscaler, "native TAA requires Upscaler Off");
    anyhow::ensure!(!taa_disabled, "native TAA requires temporal anti-aliasing enabled or at default");
    anyhow::ensure!(
        console == Console::SeriesX && output == Some((2560, 1440)),
        "native TAA is experimental on Series X at 2560x1440 only"
    );
    Ok(())
}

#[test]
fn saved_mesh_count_choices_match_runtime_overrides() {
    for (choice, expected) in [("auto", None), ("off", Some("0")), ("heap", Some("heap")), ("all", Some("1"))] {
        assert_eq!(mesh_count_choice(choice), expected);
    }
}

#[test]
fn native_taa_precedence_and_compatibility() {
    use std::ffi::OsStr;
    let on = Some(OsStr::new("1"));
    let saved = Some("on");
    let unsupported = || anyhow::bail!("unsupported display");
    assert!(!apply_native_taa(None, None, || panic!(), || panic!()).unwrap());
    assert!(!apply_native_taa(Some(OsStr::new("0")), saved, || panic!(), || panic!()).unwrap());
    assert!(apply_native_taa(on, Some("off"), || Ok(()), || Ok(true)).unwrap());
    assert!(apply_native_taa(None, saved, || Ok(()), || Ok(true)).unwrap());
    assert!(!apply_native_taa(None, saved, unsupported, || panic!()).unwrap());
    assert!(apply_native_taa(on, saved, unsupported, || panic!()).is_err());
    assert!(!apply_native_taa(None, saved, || Ok(()), || Ok(false)).unwrap());
    assert!(apply_native_taa(on, saved, || Ok(()), || Ok(false)).is_err());
    assert!(apply_native_taa(None, saved, || Ok(()), || anyhow::bail!("write failed")).is_err());
}

#[test]
fn native_taa_requires_a_supported_output_and_no_pc_upscaler() {
    let output = Some((2560, 1440));
    assert!(check_native_taa(Console::SeriesX, output, false, false).is_ok());
    assert!(check_native_taa(Console::SeriesX, output, false, true).is_err());
    assert!(check_native_taa(Console::SeriesS, output, false, false).is_err());
    assert!(check_native_taa(Console::SeriesX, output, true, false).is_err());
    for unsupported in [None, Some((3840, 2160)), Some((3440, 1440))] {
        assert!(check_native_taa(Console::SeriesX, unsupported, false, false).is_err());
    }
}

/// True when `(w, h)` is wider than 16:9 (beyond tiny integer-rounding slack
/// such as 1366x768) and at least 1280x720, routing the output through native
/// ultrawide SDR mode plus virtual 16:9 HUD composition while leaving 16:9,
/// 16:10, and 4:3 resolutions on the standard output path.
pub(crate) fn is_ultrawide_resolution(w: u32, h: u32) -> bool {
    w >= 1280 && h >= 720 && u64::from(w) * 9 > u64::from(h) * 16 + 16
}

#[cfg(test)]
mod ultrawide_resolution_tests {
    use super::is_ultrawide_resolution;

    #[test]
    fn ultrawide_resolution_matrix_unlocks_21_9_24_10_and_32_9_only() {
        for &(w, h) in &[
            (2560, 1080),
            (3440, 1440),
            (3840, 1600),
            (3840, 1080),
            (5120, 1440),
            (5120, 2160),
            (7680, 2160),
        ] {
            assert!(is_ultrawide_resolution(w, h), "expected {w}x{h} to be ultrawide");
        }

        for &(w, h) in &[
            // Standard 16:9 (including 1366x768 rounding)
            (1280, 720),
            (1366, 768),
            (1664, 936),
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
            // 16:10
            (1920, 1200),
            (2560, 1600),
            (3840, 2400),
            // 4:3 / 5:4
            (1280, 960),
            (1280, 1024),
            (1600, 1200),
            // Below minimum dimensions
            (0, 0),
            (1280, 540),
            (1024, 432),
        ] {
            assert!(!is_ultrawide_resolution(w, h), "expected {w}x{h} NOT to be ultrawide");
        }
    }
}
