//! The headless commands (`--play`, `--print-profile`, `--launch`), as launcher/src/main.rs has
//! them: Desktop shortcuts start `revive.exe --play`, so this exe answers them the same way.
//! Copied from launcher/src/main.rs (only `main` itself differs: see src/main.rs).

use std::process::ExitCode;

use crate::session::HashCache;
use crate::settings::UserSettings;
use crate::state::State;
use crate::{gamedata, hw, process, profile, session, settings, shot};

pub const USAGE: &str = "\
revive - Project ReVIve launcher for the ReVIve runtime (revive-runtime.exe)

Usage:
  revive.exe                        open the launcher window
  revive.exe --play                 start the game directly without opening the launcher window
  revive.exe --print-profile        print detected hardware, the paths, the environment and the command
  revive.exe --launch               start the game with the plan and stream its output
Options:
  --console auto|series-x|series-s  with the commands above: this console instead of the saved choice; not saved
  --cache-dir <folder>              with the commands above: this REVIVE_CACHE_DIR instead of the saved one; not saved
  -h, --help                        this text

Settings: %LOCALAPPDATA%\\ReVIve\\launcher.toml; the game's isolated data and cache:
%LOCALAPPDATA%\\ReVIve\\{data,cache}";

/// What the command line changes of the saved settings for one headless
/// command (never saved).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overrides {
    pub console: Option<settings::ConsoleChoice>,
    pub cache_dir: Option<std::path::PathBuf>,
    /// Not in the usage: `--screenshot <png> [--tab <page>] [--dialog <what>]` opens the window on
    /// that page, saves a picture of it and exits (for checking the look; see shot.rs).
    pub shot: Option<shot::Shot>,
}

impl Overrides {
    fn apply(&self, mut user: UserSettings) -> UserSettings {
        if let Some(c) = self.console {
            user.console = c;
        }
        if let Some(d) = &self.cache_dir {
            user.game_cache_dir = Some(d.clone());
        }
        user
    }
}

/// The flags and the overrides, or what is wrong with the command line.
pub fn parse_args(args: &[String]) -> Result<(Vec<String>, Overrides), String> {
    let mut flags = Vec::new();
    let mut o = Overrides::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--print-profile" | "--launch" | "--play" | "-h" | "--help" => flags.push(a.clone()),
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
            "--screenshot" => {
                let v = it.next().ok_or("--screenshot needs a .png path")?;
                o.shot.get_or_insert_with(shot::Shot::default).path = std::path::PathBuf::from(v);
            }
            "--tab" => {
                let v = it.next().ok_or("--tab needs a page")?;
                o.shot.get_or_insert_with(shot::Shot::default).tab = v.clone();
            }
            "--dialog" => {
                let v = it.next().ok_or("--dialog needs guide, import, combo or message")?;
                o.shot.get_or_insert_with(shot::Shot::default).dialog = Some(v.clone());
            }
            "--size" => {
                let v = it.next().ok_or("--size needs WIDTHxHEIGHT")?;
                let size = v
                    .split_once('x')
                    .and_then(|(w, h)| Some([w.parse().ok()?, h.parse().ok()?]))
                    .ok_or_else(|| format!("--size {v}: expected WIDTHxHEIGHT"))?;
                o.shot.get_or_insert_with(shot::Shot::default).size = Some(size);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if o.shot.as_ref().is_some_and(|s| s.path.as_os_str().is_empty()) {
        return Err("--tab, --dialog and --size go with --screenshot".into());
    }
    Ok((flags, o))
}


/// A double-clicked console exe gets a console window of its own: let it go
/// (the GUI and `--play` do not use it). Started from a terminal, the terminal stays.
/// Returns `true` when a standalone console was detached.
///
/// The standard handles still name the console let go: a program started with them
/// inherited (`std::process::Command`'s default) is refused by Windows (error 50, the
/// request is not supported), as the installer the Update button downloads was. They
/// are set to none, which a started program inherits as none.
pub fn hide_own_console() -> bool {
    #[cfg(windows)]
    // SAFETY: plain console queries; null standard handles.
    unsafe {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Console::{
            FreeConsole, GetConsoleProcessList, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
        };
        let mut list = [0u32; 4];
        if GetConsoleProcessList(&mut list) == 1 && FreeConsole().is_ok() {
            for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                let _ = SetStdHandle(which, HANDLE::default());
            }
            return true;
        }
    }
    false
}

/// Shows a native error box when `--play` was started from a shortcut (no terminal attached).
pub fn show_error_dialog(message: &str) {
    #[cfg(windows)]
    // SAFETY: null-terminated UTF-16 strings that outlive the modal MessageBoxW call.
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        use windows::core::PCWSTR;
        let title: Vec<u16> = "ReVIve".encode_utf16().chain([0]).collect();
        let body: Vec<u16> = message.encode_utf16().chain([0]).collect();
        let _ = MessageBoxW(
            None,
            PCWSTR(body.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
    #[cfg(not(windows))]
    eprintln!("{message}");
}

pub fn print_profile(o: &Overrides) -> ExitCode {
    let hw = hw::detect();
    let user = o.apply(UserSettings::load());
    let mut state = State::load();
    let mut hashes = HashCache::default();
    let d = crate::core::derive(&hw, &user, &mut state, &mut hashes);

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
        settings::check_runtime_exe(p.runtime_exe.as_deref(), d.runtime_version.as_deref()).text()
    );
    println!(
        "fidelityfx {}  [{}]",
        show(&p.fidelityfx_dir),
        settings::check_fidelityfx(p.fidelityfx_dir.as_deref()).check.text()
    );
    println!(
        "dlss       {}  [{}]",
        show(&p.dlss_dir),
        settings::check_dlss(p.dlss_dir.as_deref()).0.text()
    );
    println!(
        "xess       {}  [{}]",
        show(&p.xess_dir),
        settings::check_xess(p.xess_dir.as_deref()).check.text()
    );
    println!(
        "data       {}  [{}]",
        p.data_dir.display(),
        settings::check_dir(&p.data_dir).text()
    );
    println!(
        "cache      {}  [{}]",
        p.cache_dir.display(),
        settings::check_dir(&p.cache_dir).text()
    );
    if let Some(w) = &d.plan.workdir {
        println!("workdir    {}", w.display());
    }
    println!(
        "saves      {}",
        if gamedata::has_saves(&p.data_dir) {
            "found"
        } else {
            "none yet"
        }
    );

    println!("\n== Decisions");
    for n in &d.plan.notes {
        println!("  {n}");
    }
    for w in &d.plan.warnings {
        println!("  ! {w}");
    }

    println!("\n== Environment (every inherited {}* cleared)", profile::PREFIX);
    for r in &d.plan.rows {
        println!("  {:<20} {:<12} [{}] {}", r.name, r.value, r.group, r.why);
    }
    println!("\n== Command");
    println!("  {}", d.plan.command());
    ExitCode::SUCCESS
}

/// A fresh shortcut uses the same policy as Play. Never save a one-off
/// command line override in the launcher settings.
fn launch_plan(o: &Overrides, state: &mut State) -> Result<session::Derived, String> {
    let hw = hw::detect();
    let mut user = o.apply(UserSettings::load());
    let mut hashes = HashCache::default();
    let d = crate::core::derive(&hw, &user, state, &mut hashes);
    let _ = crate::core::reconcile_game_settings_in(&hw, &d, &d.facts.paths.data_dir);
    if *o == Overrides::default() && session::launch_blockers(&d).is_empty()
        && let Some(pick) = crate::core::first_tune(&hw, &user, state, &d)
    {
        let console = if pick.series_s { settings::ConsoleChoice::SeriesS } else { settings::ConsoleChoice::SeriesX };
        crate::core::save_tune(&mut user, &d.facts.paths.data_dir, console, pick.fps, &pick.settings)?;
        user.save().map_err(|e| e.to_string())?;
        return Ok(crate::core::derive(&hw, &user, state, &mut hashes));
    }
    Ok(d)
}

pub fn play(o: &Overrides) -> ExitCode {
    let detached = hide_own_console();
    let fail = |msg: String, code: ExitCode| -> ExitCode {
        if detached {
            show_error_dialog(&msg);
        } else {
            eprintln!("{msg}");
        }
        code
    };
    let mut state = State::load();
    let d = match launch_plan(o, &mut state) {
        Ok(d) => d,
        Err(e) => return fail(e, ExitCode::FAILURE),
    };
    let blockers = session::launch_blockers(&d);
    if !blockers.is_empty() {
        return fail(
            format!(
                "ReVIve could not start the game:\n\n{}\n\nOpen the ReVIve launcher to check your settings.",
                blockers.join("\n")
            ),
            ExitCode::from(2),
        );
    }
    let (log, notes) = match session::start_launch_detached(&d) {
        Ok(r) => r,
        Err(e) => return fail(format!("ReVIve could not start the game:\n\n{e}"), ExitCode::FAILURE),
    };
    state.launches += 1;
    let _ = state.save();
    if !detached {
        println!("log: {}", log.display());
        for n in &notes {
            println!("{n}");
        }
    }
    ExitCode::SUCCESS
}

pub fn launch(o: &Overrides) -> ExitCode {
    let mut state = State::load();
    let d = match launch_plan(o, &mut state) {
        Ok(d) => d,
        Err(e) => { eprintln!("{e}"); return ExitCode::FAILURE; },
    };
    let blockers = session::launch_blockers(&d);
    if !blockers.is_empty() {
        eprintln!("cannot launch: {}", blockers.join(", "));
        return ExitCode::from(2);
    }
    let (running, log, notes) = match session::start_launch(&d, process::no_wake()) {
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
    finish_launch(&running.rx)
}

fn finish_launch(rx: &std::sync::mpsc::Receiver<process::Event>) -> ExitCode {
    let mut code = None;
    loop {
        match rx.recv() {
            Ok(process::Event::Line(l)) => println!("{l}"),
            Ok(process::Event::Exit(c)) => code = Some(c),
            Ok(process::Event::OutputDone) => {
                let code = code.flatten();
                println!("exit code: {code:?}");
                return ExitCode::from(code.map_or(1, |c| (c & 0xFF) as u8));
            }
            Err(_) => {
                if code.is_some() {
                    let code = code.flatten();
                    println!("exit code: {code:?}");
                    return ExitCode::from(code.map_or(1, |c| (c & 0xFF) as u8));
                }
                return ExitCode::FAILURE;
            }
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
        let (flags, o) = parse_args(&args(&[
            "--print-profile",
            "--console",
            "series-s",
            "--cache-dir",
            r"D:\s",
        ]))
        .unwrap();
        assert_eq!(flags, vec!["--print-profile"]);
        assert_eq!(o.console, Some(settings::ConsoleChoice::SeriesS));
        let user = o.apply(UserSettings::default());
        assert_eq!(user.console, settings::ConsoleChoice::SeriesS);
        assert_eq!(user.game_cache_dir.as_deref(), Some(std::path::Path::new(r"D:\s")));
        let (_, o) = parse_args(&args(&["--launch", "--console", "Series-X"])).unwrap();
        assert_eq!(o.console, Some(settings::ConsoleChoice::SeriesX));
        let (flags, o) = parse_args(&args(&["--play", "--console", "Series-S"])).unwrap();
        assert_eq!(flags, vec!["--play"]);
        assert_eq!(o.console, Some(settings::ConsoleChoice::SeriesS));
        let (_, o) = parse_args(&args(&["--launch"])).unwrap();
        assert_eq!(o, Overrides::default());
        assert!(
            parse_args(&args(&["--console"]))
                .unwrap_err()
                .contains("--console needs")
        );
        assert!(
            parse_args(&args(&["--console", "series-z"]))
                .unwrap_err()
                .contains("series-z")
        );
        // The pre-build of the earlier runtime is gone.
        assert!(
            parse_args(&args(&["--pretranslate"]))
                .unwrap_err()
                .contains("unknown argument")
        );
    }

    #[test]
    fn finish_launch_preserves_exit_code_on_output_done_or_early_disconnect() {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(process::Event::Exit(Some(7))).unwrap();
        tx.send(process::Event::OutputDone).unwrap();
        assert_eq!(finish_launch(&rx), ExitCode::from(7));

        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(process::Event::Exit(Some(0))).unwrap();
        drop(tx);
        assert_eq!(finish_launch(&rx), ExitCode::from(0));

        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(process::Event::Exit(Some(9))).unwrap();
        drop(tx);
        assert_eq!(finish_launch(&rx), ExitCode::from(9));

        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx);
        assert_eq!(finish_launch(&rx), ExitCode::FAILURE);
    }
}
