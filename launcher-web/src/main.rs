//! Project ReVIve launcher with a web page for its window (Tauri 2, WebView2): `revive.exe` opens
//! it; `--play`, `--print-profile` and `--launch` run headless as the egui launcher's do.
//!
//! The logic is the egui launcher's own (launcher/src), compiled here through `#[path]`: the
//! paths, the plan, the game's settings files, saves, mods, runs, updates. This crate adds the
//! window (src/window.rs), the state behind the page (src/core.rs) and the commands the page
//! calls (src/commands/, one module per page). The page itself is frontend/ (see CONTRACT.md).

mod cli;
mod commands;
mod core;
mod window;

// The egui launcher's logic modules.
#[path = "../../launcher/src/bundle.rs"]
#[allow(dead_code)]
mod bundle;
#[path = "../../launcher/src/extra.rs"]
#[allow(dead_code)]
mod extra;
/// The runtime's settings table, compiled from its own source.
#[path = "../../runtime/crates/vx-game/src/settings.rs"]
#[allow(dead_code, clippy::all)]
mod game_settings_table;
/// The cards that start with the bounced light fix, compiled from the runtime's own list.
#[path = "../../runtime/crates/vx-shader/src/emit/bounced_light_cards.rs"]
mod bounced_light_cards;
#[path = "../../launcher/src/gamedata.rs"]
#[allow(dead_code)]
mod gamedata;
#[path = "../../launcher/src/gameinfo.rs"]
#[allow(dead_code)]
mod gameinfo;
#[path = "../../launcher/src/gamepage.rs"]
mod gamepage;
#[path = "../../launcher/src/gamesettings.rs"]
#[allow(dead_code)]
mod gamesettings;
#[path = "../../launcher/src/hud.rs"]
mod hud;
/// The runtime's performance HUD options, compiled from its own source.
#[path = "../../runtime/crates/vx-gpu/src/overlay/hud/config.rs"]
#[allow(dead_code)]
mod hud_config;
#[path = "../../launcher/src/hw.rs"]
#[allow(dead_code)]
mod hw;
#[path = "../../launcher/src/mark.rs"]
#[allow(dead_code)]
mod mark;
#[path = "../../launcher/src/mods.rs"]
#[allow(dead_code)]
mod mods;
#[path = "../../launcher/src/problems.rs"]
#[allow(dead_code)]
mod problems;
#[path = "../../launcher/src/process.rs"]
#[allow(dead_code)]
mod process;
#[path = "../../launcher/src/performance.rs"]
mod performance;
mod preparation;
#[path = "../../launcher/src/profile.rs"]
#[allow(dead_code)]
mod profile;
#[path = "../../launcher/src/recommend.rs"]
#[allow(dead_code)]
mod recommend;
#[path = "../../launcher/src/report.rs"]
#[allow(dead_code)]
mod report;
#[path = "../../launcher/src/runs.rs"]
#[allow(dead_code)]
mod runs;
#[path = "../../launcher/src/saves.rs"]
#[allow(dead_code)]
mod saves;
mod save_zip;
mod sdk_install;
#[path = "../../launcher/src/session.rs"]
#[allow(dead_code)]
mod session;
#[path = "../../launcher/src/settings.rs"]
#[allow(dead_code)]
mod settings;
#[path = "../../launcher/src/shortcut.rs"]
#[allow(dead_code)]
mod shortcut;
#[path = "../../launcher/src/shot.rs"]
#[allow(dead_code)]
mod shot;
#[path = "../../launcher/src/state.rs"]
#[allow(dead_code)]
mod state;
#[path = "../../launcher/src/update.rs"]
#[allow(dead_code)]
mod update;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (flags, overrides) = match cli::parse_args(&args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    let has = |f: &str| flags.iter().any(|a| a == f);
    if has("-h") || has("--help") {
        println!("{}", cli::USAGE);
        return ExitCode::SUCCESS;
    }
    if let Err(e) = settings::move_old_game_dir() {
        eprintln!("revive: {e}");
    }
    if has("--play") {
        return cli::play(&overrides);
    }
    if has("--print-profile") {
        return cli::print_profile(&overrides);
    }
    if has("--launch") {
        return cli::launch(&overrides);
    }
    let shot = overrides.shot.clone();
    if (cli::Overrides {
        shot: None,
        ..overrides
    }) != cli::Overrides::default()
    {
        eprintln!("--console and --cache-dir go with --play, --print-profile or --launch (the window saves its own choice)");
        return ExitCode::from(2);
    }
    if shot.is_none() {
        let _ = cli::hide_own_console();
    }
    match window::run(shot) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("GUI failed: {e}");
            ExitCode::FAILURE
        }
    }
}
