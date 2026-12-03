//! VictoryX Launcher: `victoryx.exe` opens the GUI; `--print-profile`,
//! `--pretranslate` and `--launch` run headless.

mod addon;
mod app;
mod extra;
mod hw;
mod prebuild;
mod process;
mod profile;
mod session;
mod settings;
mod theme;

use std::process::ExitCode;

use prebuild::{Prebuild, RunnerState, State};
use session::HashCache;
use settings::UserSettings;

const USAGE: &str = "\
victoryx - VictoryX Launcher for the VIctory runtime

Usage:
  victoryx.exe                      open the launcher window
  victoryx.exe --print-profile      print detected hardware, the plan and the pre-build state
  victoryx.exe --pretranslate [--rebuild]
                                    run the native pre-build (shaders, pipelines, verify)
  victoryx.exe --launch [--force]   start the game with the plan (needs a complete
                                    pre-build unless --force)
Options:
  --console auto|series-x|series-s  with the three above: this console profile instead of the
                                    saved one (series-s: the low-end profile); not saved
  --cache-dir <folder>              with the three above: this shader and pipeline store instead
                                    of the saved one (e.g. a separate one to try Series S); not saved
  --no-auto-prebuild                GUI: do not start the pre-build by itself
  -h, --help                        this text

Settings: %LOCALAPPDATA%\\VictoryX\\launcher.toml, state: %LOCALAPPDATA%\\VictoryX\\state.json";

/// What the command line changes of the saved settings for one headless
/// command (never saved).
#[derive(Clone, Debug, Default, PartialEq)]
struct Overrides {
    console: Option<settings::ConsoleChoice>,
    cache_dir: Option<std::path::PathBuf>,
}

impl Overrides {
    fn apply(&self, mut user: UserSettings) -> UserSettings {
        if let Some(c) = self.console {
            user.console = c;
        }
        if let Some(d) = &self.cache_dir {
            user.cache_dir = Some(d.clone());
        }
        user
    }
}

/// The flags and the overrides, or what is wrong with the command line.
fn parse_args(args: &[String]) -> Result<(Vec<String>, Overrides), String> {
    let mut flags = Vec::new();
    let mut o = Overrides::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--print-profile" | "--pretranslate" | "--rebuild" | "--launch" | "--force" | "--no-auto-prebuild"
            | "-h" | "--help" => flags.push(a.clone()),
            "--console" => {
                let v = it.next().ok_or("--console needs auto, series-x or series-s")?;
                o.console = Some(
                    settings::ConsoleChoice::parse(v)
                        .ok_or_else(|| format!("--console {v}: expected auto, series-x or series-s"))?,
                );
            }
            "--cache-dir" => {
                let v = it.next().ok_or("--cache-dir needs a folder")?;
                o.cache_dir = Some(std::path::PathBuf::from(v));
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok((flags, o))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (flags, overrides) = match parse_args(&args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let has = |f: &str| flags.iter().any(|a| a == f);
    if overrides.cache_dir.is_none() {
        move_old_cache();
    }
    if has("-h") || has("--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if has("--print-profile") {
        return print_profile(&overrides);
    }
    if has("--pretranslate") {
        return pretranslate(has("--rebuild"), &overrides);
    }
    if has("--launch") {
        return launch(has("--force"), &overrides);
    }
    if overrides != Overrides::default() {
        eprintln!("--console and --cache-dir go with --print-profile, --pretranslate or --launch (the window saves its own choice)");
        return ExitCode::from(2);
    }
    hide_own_console();
    match app::run(!has("--no-auto-prebuild")) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("GUI failed: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The store of launchers before this one (`%LOCALAPPDATA%\victory\
/// cache-victoryx`) moves to VictoryX's own folder, once, with its pre-build
/// records: unless the user or the environment named a cache folder.
fn move_old_cache() {
    let user = UserSettings::load();
    if user.cache_dir.as_ref().is_some_and(|p| !p.as_os_str().is_empty())
        || std::env::var_os("VICTORY_CACHE_DIR").is_some_and(|v| !v.is_empty())
    {
        return;
    }
    match settings::move_old_cache() {
        Ok(Some((old, new))) => {
            let mut state = prebuild::State::load();
            if state.cache_moved(&old, &new) {
                let _ = state.save();
            }
        }
        Ok(None) => {}
        // Left where it is, and used there (settings::default_cache_dir).
        Err(e) => eprintln!("the cache folder stays where it was: {e}"),
    }
}

/// A double-clicked console exe gets a console window of its own: let it go
/// (the GUI does not use it). Started from a terminal, the terminal stays.
fn hide_own_console() {
    #[cfg(windows)]
    // SAFETY: plain console queries.
    unsafe {
        use windows::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
        let mut list = [0u32; 4];
        if GetConsoleProcessList(&mut list) == 1 {
            let _ = FreeConsole();
        }
    }
}

fn print_profile(o: &Overrides) -> ExitCode {
    let hw = hw::detect();
    let user = o.apply(UserSettings::load());
    let mut state = State::load();
    let mut hashes = HashCache::default();
    let d = session::derive(&hw, &user, &mut state, &mut hashes);

    println!("== Hardware");
    for (k, v) in hw::summary(&hw) {
        println!("{k:<10} {v}");
    }
    println!("\n== Paths ({})", settings::settings_path().display());
    let p = &d.facts.paths;
    let show = |o: &Option<std::path::PathBuf>| o.as_ref().map_or("(none)".into(), |p| p.display().to_string());
    println!(
        "game exe   {}  [{}]",
        show(&p.game_exe),
        settings::check_game_exe(p.game_exe.as_deref()).text()
    );
    println!(
        "runtime    {}  [{}]",
        show(&p.runtime_exe),
        settings::check_runtime_exe(p.runtime_exe.as_deref()).text()
    );
    println!(
        "fidelityfx {}  [{}]",
        show(&p.fidelityfx_dir),
        settings::check_fidelityfx(p.fidelityfx_dir.as_deref()).0.text()
    );
    let cache = p.effective_cache_dir();
    println!(
        "cache      {}  [{}]",
        cache.display(),
        settings::check_cache_dir(&cache).text()
    );
    if let Some(w) = &d.plan.workdir {
        println!(
            "workdir    {}{}",
            w.display(),
            if w.join("victory.toml").is_file() {
                "  (victory.toml found)"
            } else {
                ""
            }
        );
    }

    println!("\n== Decisions");
    for n in &d.plan.notes {
        println!("  {n}");
    }
    for w in &d.plan.warnings {
        println!("  ! {w}");
    }

    println!(
        "\n== Environment (inherited VICTORY_* cleared except {})",
        profile::KEPT_PATH_VARS.join(", ")
    );
    for r in &d.plan.rows {
        println!(
            "  {:<30} {:<12} [{}] {}{}",
            r.name,
            r.value,
            r.group,
            r.why,
            if r.pending {
                "  (pending: added on another branch)"
            } else {
                ""
            }
        );
    }
    println!("\n== Command");
    print!("  {}", d.plan.preview().lines().last().unwrap_or_default());
    println!();

    println!("\n== Add-ons (external, injected; not native, experimental)");
    let known = addon::known_dlls();
    println!(
        "  {}: {}",
        addon::ADDON_NAME,
        if user.addon_amdnr { "ON" } else { "off" }
    );
    if user.addon_amdnr || user.addon_amdnr_dir.is_some() {
        let check = addon::check_folder(user.addon_amdnr_dir.as_deref());
        println!(
            "  folder  {}  [{}]",
            user.addon_amdnr_dir
                .as_ref()
                .map_or("(none)".into(), |p| p.display().to_string()),
            check.text()
        );
        println!(
            "  proxy   {}  run folder {}",
            user.addon_proxy,
            addon::run_dir().display()
        );
    }
    println!(
        "  proxy names not blocked by KnownDLLs: {}",
        addon::available_proxies(&known).join(", ")
    );

    println!("\n== Native pre-build");
    match (&d.caps, &d.key) {
        (Some(c), Some(k)) => {
            println!(
                "  runtime {}  verify-store: {}  warm --all: {}",
                &k.runtime_hash[..16],
                if c.verify_store { "yes" } else { "no (older runtime)" },
                if c.warm_all { "yes" } else { "no (--used instead)" }
            );
            println!("  driver  {}  adapter {}", k.driver_version, k.adapter);
            for s in &d.steps {
                println!("  > victory {}", s.args.join(" "));
            }
            let status = state.status(k);
            println!("  store   {}", status.text());
            println!(
                "  launch  {}",
                if status.is_complete() {
                    "allowed"
                } else {
                    "blocked until the pre-build is complete (--force overrides)"
                }
            );
        }
        _ => println!("  (no runtime exe: nothing to check)"),
    }
    ExitCode::SUCCESS
}

fn pretranslate(rebuild: bool, o: &Overrides) -> ExitCode {
    let hw = hw::detect();
    let user = o.apply(UserSettings::load());
    let mut state = State::load();
    let mut hashes = HashCache::default();
    let d = session::derive(&hw, &user, &mut state, &mut hashes);
    let (Some(runtime), Some(key)) = (d.facts.paths.runtime_exe.clone(), d.key.clone()) else {
        eprintln!("no runtime victory.exe found");
        return ExitCode::from(2);
    };
    if d.steps.is_empty() {
        eprintln!(
            "no game exe found: set game_exe in {}",
            settings::settings_path().display()
        );
        return ExitCode::from(2);
    }
    let mut pb = Prebuild::new(
        runtime,
        d.plan.workdir.clone(),
        d.plan.prebuild_env(),
        key,
        d.steps.clone(),
        &state,
        rebuild,
        process::no_wake(),
    );
    println!("log: {}", pb.log_file.display());
    println!(
        "console profile {} (the pre-build runs with its plan's environment)",
        d.plan.console.arg()
    );
    for (s, sk) in pb.steps.iter().zip(&pb.skipped) {
        println!(
            "{} victory {}{}",
            if *sk { "skip" } else { "    " },
            s.args.join(" "),
            if *sk { "  (done before)" } else { "" }
        );
    }
    pb.start(&mut state);
    let mut last = 0usize;
    loop {
        pb.poll(&mut state);
        for l in &pb.lines[last.min(pb.lines.len())..] {
            println!("{l}");
        }
        last = pb.lines.len();
        match &pb.state {
            RunnerState::Running(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
            RunnerState::Done { complete } => {
                println!(
                    "native pre-build {}",
                    if *complete {
                        "complete"
                    } else {
                        "ran, but the store is not complete"
                    }
                );
                for (s, p) in pb.steps.iter().zip(&pb.progress) {
                    println!("  {:<40} {}", s.kind.label(), p.status);
                }
                return if *complete {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(3)
                };
            }
            RunnerState::Failed(e) => {
                eprintln!("native pre-build failed: {e}");
                return ExitCode::FAILURE;
            }
            RunnerState::Cancelled | RunnerState::Idle => return ExitCode::FAILURE,
        }
    }
}

fn launch(force: bool, o: &Overrides) -> ExitCode {
    let hw = hw::detect();
    let user = o.apply(UserSettings::load());
    let mut state = State::load();
    let mut hashes = HashCache::default();
    let d = session::derive(&hw, &user, &mut state, &mut hashes);
    let blockers = session::launch_blockers(&d);
    if !blockers.is_empty() {
        eprintln!("cannot launch: {}", blockers.join(", "));
        return ExitCode::from(2);
    }
    let complete = d.key.as_ref().is_some_and(|k| state.status(k).is_complete());
    if !complete && !force {
        eprintln!(
            "the native pre-build is not complete for this runtime + driver ({}).\nrun victoryx.exe --pretranslate first, or --launch --force",
            d.key.as_ref().map_or("unknown".into(), |k| state.status(k).text())
        );
        return ExitCode::from(4);
    }
    let (running, log, notes) = match session::start_launch(&d, &user, process::no_wake()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    state.launches += 1;
    let _ = state.save();
    println!("log: {}", log.display());
    for n in &notes {
        println!("{n}");
    }
    if !running.discarded.is_empty() {
        println!("Discarded inherited values for {}.", running.discarded.join(", "));
    }
    loop {
        match running.rx.recv() {
            Ok(process::Event::Line(l)) => println!("{l}"),
            Ok(process::Event::Exit(code)) => {
                println!("exit code: {code:?}");
                return ExitCode::from(code.map_or(1, |c| (c & 0xFF) as u8));
            }
            Err(_) => return ExitCode::FAILURE,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn console_and_cache_overrides_for_headless_commands() {
        let (flags, o) = parse_args(&args(&["--print-profile", "--console", "series-s", "--cache-dir", r"D:\s"])).unwrap();
        assert_eq!(flags, vec!["--print-profile"]);
        assert_eq!(o.console, Some(settings::ConsoleChoice::SeriesS));
        let user = o.apply(UserSettings::default());
        assert_eq!(user.console, settings::ConsoleChoice::SeriesS);
        assert_eq!(user.cache_dir.as_deref(), Some(std::path::Path::new(r"D:\s")));
        let (_, o) = parse_args(&args(&["--launch", "--console", "Series-X"])).unwrap();
        assert_eq!(o.console, Some(settings::ConsoleChoice::SeriesX));
        // Nothing asked for: the saved settings as they are.
        let (_, o) = parse_args(&args(&["--pretranslate", "--rebuild"])).unwrap();
        assert_eq!(o, Overrides::default());
        assert!(parse_args(&args(&["--console"])).unwrap_err().contains("--console needs"));
        assert!(parse_args(&args(&["--console", "series-z"])).unwrap_err().contains("series-z"));
        assert!(parse_args(&args(&["--bogus"])).unwrap_err().contains("unknown argument --bogus"));
    }
}
