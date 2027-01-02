//! Settings (app/settings_page.rs): the two profiles, one category at a time with its everyday
//! rows and "More options", and the performance HUD (hud.rs). Rows come from three places, as in
//! the egui launcher: the launcher's own options (saved at once to launcher.toml), the game's
//! settings file and the menu's start options and HUD (kept as unsaved until Save or Play, then
//! written by gamepage.rs). Each row is described here exactly as the egui row decides it (which
//! control, which choices, the marks, the value recommended for this PC); a change goes through
//! the same GamePage calls.

use serde_json::{Value, json};
use tauri::{AppHandle, State};

use super::{App, with};
use crate::core::{Core, Profile};
use crate::gamepage::{GamePage, auto_label, plain_help, plain_label, pretty_choice, setting, start_option};
use crate::gamesettings::{self, Page as SettingsPage, SETTINGS, When, default_meaning, parse_value};
use crate::hud_config::{ACCENTS, Config, Preset, RANGES, Widget, place, widgets_text};
use crate::settings::{BudgetChoice, ConsoleChoice, DisplayChoice, Pick, PromptsChoice, UserSettings};

/// A launcher option shown among the game's settings.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Own {
    Console,
    FrameRate,
    Window,
    StreamBudget,
    Prompts,
    DsTriggers,
    PerfOverlay,
    Intro,
    Trainer,
    AllCards,
    PlainBackground,
}

const OWNS: [Own; 11] = [
    Own::Console,
    Own::FrameRate,
    Own::Window,
    Own::StreamBudget,
    Own::Prompts,
    Own::DsTriggers,
    Own::PerfOverlay,
    Own::Intro,
    Own::Trainer,
    Own::AllCards,
    Own::PlainBackground,
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    Game(&'static str),
    Start(&'static str),
    Own(Own),
}

use Item::{Game as G, Own as L, Start as S};

struct Category {
    name: &'static str,
    icon: &'static str,
    about: &'static str,
    main: &'static [Item],
    more: &'static [Item],
}

/// The performance overlay's category (it shows the HUD).
const HUD_CATEGORY: usize = 4;

/// The mission fixes' category (it shows the warning and the save backup).
const FIXES_CATEGORY: usize = 7;

static CATEGORIES: [Category; 9] = [
    Category {
        name: "Display",
        icon: "monitor",
        about: "The window, the size the game draws at, and the frame-rate cap.",
        main: &[L(Own::Window), S("display_mode"), G("resolution"), L(Own::FrameRate), G("frame_rate"), S("stretch")],
        more: &[
            G("exposure"),
            G("gamma"),
            G("sync_interval"),
            G("scaling_mode"),
            G("hud_scale"),
            G("hud_placement"),
            G("first_person"),
        ],
    },
    Category {
        name: "Upscaling & frames",
        icon: "spark",
        about: "How the picture is drawn and scaled up, and frames made between real ones.",
        main: &[
            G("upscaler"),
            G("upscaler_mode"),
            G("dlss_model"),
            G("upscaler_sharpening"),
            G("ray_reconstruction"),
            G("rr_model"),
            G("ray_regeneration"),
            S("mip_bias"),
            G("frame_generation"),
            G("frame_generator"),
            G("antilag2"),
            G("reflex"),
        ],
        more: &[
            G("taa"),
            S("native_taa"),
            G("motion_blur"),
            G("motion_blur_limit"),
            G("motion_blur_scale"),
            S("fsr_version"),
            S("fg_backend"),
            S("xefg_queue"),
            S("mfg_unlocker"),
            G("nvapi_cvv"),
        ],
    },
    Category {
        name: "World & detail",
        icon: "layers",
        about: "What the game draws: the console it targets and its textures.",
        main: &[L(Own::Console), S("console"), G("texture_detail"), G("heat_mirage"), G("bounced_light_fix")],
        more: &[],
    },
    Category {
        name: "Performance",
        icon: "gauge",
        about: "Memory budgets, mesh draws and checks at startup.",
        main: &[L(Own::StreamBudget), S("stream_budget"), S("card_budget"), S("advisor")],
        more: &[S("mesh_count")],
    },
    Category {
        name: "Performance overlay",
        icon: "chart",
        about: "The FPS and frame-time overlay (F9 in the game).",
        main: &[L(Own::PerfOverlay), S("perf_overlay")],
        more: &[],
    },
    Category {
        name: "Controls",
        icon: "pad",
        about: "Pads, button pictures and the DualSense's extras.",
        main: &[
            S("controls"),
            L(Own::Prompts),
            S("prompts"),
            L(Own::DsTriggers),
            S("ds_triggers"),
            S("ds_trigger_strength"),
            S("ds_haptics"),
            S("ds_speaker_volume"),
        ],
        more: &[S("ds_lightbar"), S("haptics_gain")],
    },
    Category {
        name: "In-game menu",
        icon: "menu",
        about: "The menu over the game (F10): its look and language.",
        main: &[S("style"), S("see"), S("text"), G("language")],
        more: &[],
    },
    Category {
        name: "Fixes & tweaks",
        icon: "bandage",
        about: "Corrects mistakes in the game's own missions. Each one is optional and off at first.",
        main: &[
            S("fix_lost_lines"),
            S("fix_mission_mixups"),
            S("fix_stuck_moments"),
            S("fix_stunt_jumps"),
            S("fix_script_time"),
            S("fix_full_picks"),
            S("fix_minigame_controls"),
        ],
        more: &[
            S("fix_hideout_talks"),
            S("fix_wanted_limit"),
            S("fix_unsure_timing"),
            S("fix_second_group"),
            S("fix_own_dispute"),
            S("fix_sleep_scene"),
            S("fix_soft_triggers"),
            S("fix_tiring_prompt"),
            S("fix_tv_call"),
            S("fix_water_level"),
            S("fix_third_mood"),
            S("fix_hideout_remark"),
            S("fix_moved_furniture"),
            S("fix_middle_lift"),
        ],
    },
    Category {
        name: "Launcher & look",
        icon: "window",
        about: "What this launcher does at the start of the game, and how it looks.",
        main: &[L(Own::Intro), L(Own::Trainer), L(Own::AllCards), L(Own::PlainBackground)],
        more: &[],
    },
];

fn leftovers(untested: bool) -> Vec<&'static str> {
    let named = |k: &str| {
        CATEGORIES
            .iter()
            .flat_map(|c| c.main.iter().chain(c.more))
            .any(|i| matches!(i, G(x) if *x == k))
    };
    SETTINGS
        .iter()
        .filter(|s| (s.page == SettingsPage::Untested) == untested && !named(s.key))
        .map(|s| s.key)
        .collect()
}

fn category_items(i: usize) -> (Vec<Item>, Vec<Item>) {
    let c = &CATEGORIES[i];
    let mut more: Vec<Item> = c.more.to_vec();
    match i {
        0 => more.extend(leftovers(false).into_iter().map(G)),
        2 => more.extend(leftovers(true).into_iter().map(G)),
        _ => {}
    }
    (c.main.to_vec(), more)
}

impl Own {
    fn word(self) -> &'static str {
        match self {
            Own::Console => "console",
            Own::FrameRate => "frame_rate",
            Own::Window => "window",
            Own::StreamBudget => "stream_budget",
            Own::Prompts => "prompts",
            Own::DsTriggers => "ds_triggers",
            Own::PerfOverlay => "perf_overlay",
            Own::Intro => "intro",
            Own::Trainer => "trainer",
            Own::AllCards => "all_cards",
            Own::PlainBackground => "plain_background",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Own::Console => "Console",
            Own::FrameRate => "Frame-rate cap",
            Own::Window => "Window at the start",
            Own::StreamBudget => "Stream budget",
            Own::Prompts => "Button prompts",
            Own::DsTriggers => "DualSense triggers",
            Own::PerfOverlay => "FPS overlay at start",
            Own::Intro => "Play the intro video",
            Own::Trainer => "Controller in mod menus",
            Own::AllCards => "Show every card maker's options",
            Own::PlainBackground => "Plain background",
        }
    }

    fn help(self) -> &'static str {
        match self {
            Own::Console => "Which console the game thinks it runs on. Auto picks by your card's memory.",
            Own::FrameRate => "Highest frames per second. A steady cap feels smoother than a high one.",
            Own::Window => "A window, borderless or fullscreen. Alt+Enter switches it in the game.",
            Own::StreamBudget => "Memory for streamed textures. Auto suits your card; lower only if textures stall.",
            Own::Prompts => "Which button pictures the game shows. Auto follows the pad you use.",
            Own::DsTriggers => "Trigger resistance and rumble on a DualSense, over USB and Bluetooth.",
            Own::PerfOverlay => "Shows FPS and frame times from the start. F9 shows or hides it in the game.",
            Own::Intro => "Off goes straight to the game.",
            Own::Trainer => "Mod menus get controller support. On by default.",
            Own::AllCards => "Also shows options only other makers' cards use (DLSS, Reflex, Anti-Lag 2).",
            Own::PlainBackground => "A plain dark window instead of the picture and the glass panels.",
        }
    }

    fn changed(self, u: &UserSettings, all_cards: bool) -> bool {
        let d = UserSettings::default();
        match self {
            Own::Console => u.console != d.console,
            Own::FrameRate => u.frame_rate != d.frame_rate,
            Own::Window => u.display_mode != d.display_mode,
            Own::StreamBudget => u.stream_budget != d.stream_budget,
            Own::Prompts => u.prompts != d.prompts,
            Own::DsTriggers => u.ds_triggers != d.ds_triggers,
            Own::PerfOverlay => u.perf_overlay != d.perf_overlay,
            Own::Intro => u.intro_video != d.intro_video,
            Own::Trainer => u.trainer != d.trainer,
            Own::AllCards => all_cards,
            Own::PlainBackground => u.plain_background != d.plain_background,
        }
    }
}

fn item_key(item: Item) -> String {
    match item {
        G(k) => format!("g:{k}"),
        S(k) => format!("s:{k}"),
        L(o) => format!("o:{}", o.word()),
    }
}

/// A category's rows, as this card has them: the frame generation unlock comes first on the cards
/// that need its download, which is just above it, and stays among the others elsewhere.
fn card_items(c: &Core, i: usize) -> (Vec<Item>, Vec<Item>) {
    let (mut main, mut more) = category_items(i);
    if crate::sdk_install::needs_fg_unlock(c.hw.gpu()) {
        let unlock = more.extract_if(.., |it| matches!(it, S("mfg_unlocker")));
        main.splice(0..0, unlock);
    }
    (main, more)
}

fn item_shown(c: &Core, item: Item) -> bool {
    let fixed = crate::gamepage::Fixed {
        env: &c.d.plan.env,
        args: &c.d.plan.args,
    };
    match item {
        G(k) => {
            c.game_page.game_visible(k)
                && !GamePage::game_overridden(k, &fixed)
                && c.game_page.model_visible(k, c.hw.gpu().is_some_and(crate::hw::GpuInfo::is_rtx), &fixed, |dll| {
                    c.d.facts.paths.has_dlss_file(fixed.env, dll)
                })
        }
        S(k) => c.game_page.start_visible(k) && !GamePage::start_overridden(k, &fixed),
        L(_) => true,
    }
}

fn item_changed(c: &Core, item: Item) -> bool {
    match item {
        G(k) => c.game_page.game_changed(k),
        S(k) => c.game_page.start_changed(k),
        L(o) => o.changed(&c.user, c.game_page.all_cards),
    }
}

fn item_text(item: Item) -> String {
    match item {
        G(k) | S(k) => GamePage::search_text(k),
        L(o) => format!("{} {} launcher", o.title(), o.help()).to_lowercase(),
    }
}

fn item_title(item: Item) -> String {
    match item {
        G(k) => setting(k).map_or(k.to_owned(), |s| plain_label(k).unwrap_or(s.label).to_owned()),
        S(k) => start_option(k).map_or(k.to_owned(), |o| plain_label(k).unwrap_or(o.label).to_owned()),
        L(o) => o.title().to_owned(),
    }
}

fn item_help(item: Item) -> String {
    match item {
        G(k) => setting(k).map_or(String::new(), |s| plain_help(k).unwrap_or(s.about).to_owned()),
        S(k) => start_option(k).map_or(String::new(), |o| plain_help(k).unwrap_or(o.help).to_owned()),
        L(o) => o.help().to_owned(),
    }
}

fn category_changes(c: &Core, i: usize) -> usize {
    let (main, more) = card_items(c, i);
    let n = main
        .iter()
        .chain(&more)
        .filter(|it| item_shown(c, **it) && item_changed(c, **it))
        .count();
    if i == HUD_CATEGORY { n + c.game_page.hud_changes() } else { n }
}

fn opt(v: impl Into<String>, label: impl Into<String>) -> Value {
    json!({"v": v.into(), "label": label.into()})
}

/// Links vendor ML ray-denoising rows to their 1-click SDK bundle readiness check.
fn row_sdk_readiness(c: &Core, key: &str) -> Value {
    let env = &c.d.plan.env;
    let path = |var: &str| {
        env.get(var)
            .or_else(|| var.strip_prefix("REVIVE_").and_then(|r| env.get(&format!("VICTORYX_{r}"))))
            .map(std::path::Path::new)
    };
    match key {
        "ray_regeneration" => {
            let ready = path("REVIVE_FSR_PATH")
                .or(c.d.facts.paths.fidelityfx_dir.as_deref())
                .is_some_and(|p| p.join(crate::settings::FSR_DENOISER_DLL).is_file());
            json!({
                "kind": "fidelityfx",
                "name": "FidelityFX 2.4.0",
                "dll": crate::settings::FSR_DENOISER_DLL,
                "ready": ready,
            })
        }
        "ray_reconstruction" => {
            let ready = path("REVIVE_DLSS_PATH")
                .or(c.d.facts.paths.dlss_dir.as_deref())
                .is_some_and(|p| p.join(crate::settings::DLSS_RR_DLL).is_file());
            json!({
                "kind": "dlss",
                "name": "DLSS 4",
                "dll": crate::settings::DLSS_RR_DLL,
                "ready": ready,
            })
        }
        _ => Value::Null,
    }
}

/// A game setting's row, as `GamePage::game_row` decides it.
fn game_row(c: &Core, k: &str, rec: Option<&str>) -> Option<Value> {
    let s = setting(k)?;
    let gp = &c.game_page;
    let in_file = gp.settings.get(s.key).unwrap_or("default").to_owned();
    let shown = gp.pending.get(s.key).cloned().unwrap_or_else(|| in_file.clone());
    let pick = parse_value(s, &shown);
    let offered: Vec<(usize, &'static str)> = s
        .choices
        .iter()
        .enumerate()
        .filter(|(i, ch)| gp.offered(s.key, ch.text) || pick == Some(Some(*i)))
        .map(|(i, ch)| (i, ch.text))
        .collect();
    let use_slider = crate::gamepage::SLIDER_KEYS.contains(&s.key) && offered.len() >= 4;
    let total: usize = offered.iter().map(|(_, t)| t.len()).sum();
    let use_pills = !use_slider && !offered.is_empty() && offered.len() <= 4 && total <= 30;
    // The value the control holds: `default`, a choice's text, or the file's unknown text.
    let value = match pick {
        Some(None) => "default".to_owned(),
        Some(Some(i)) => s.choices[i].text.to_owned(),
        None => shown.clone(),
    };
    let control = if let Some(d) = gp.card_default(s.key) {
        // No Auto: the switch starts where the card's default is.
        let options: Vec<Value> = offered.iter().map(|(_, t)| opt(*t, pretty_choice(t))).collect();
        json!({"type": "seg", "options": options, "value": if pick == Some(None) { d } else { value.as_str() }})
    } else if use_slider {
        let mut options = vec![opt("default", "Auto")];
        options.extend(offered.iter().map(|(_, t)| opt(*t, pretty_choice(t))));
        json!({"type": "slider", "options": options, "value": value})
    } else if use_pills {
        let mut options = vec![json!({"v": "default", "label": "Auto", "title": format!("Auto: {}", default_meaning(s))})];
        options.extend(offered.iter().map(|(_, t)| opt(*t, pretty_choice(t))));
        json!({"type": "seg", "options": options, "value": value})
    } else {
        let mut options = vec![opt("default", auto_label(s))];
        options.extend(offered.iter().map(|(_, t)| opt(*t, pretty_choice(t))));
        let label = (pick.is_none()).then(|| format!("{shown} (not used)"));
        json!({"type": "select", "options": options, "value": value, "label": label})
    };
    let rec = rec.and_then(|r| {
        let rp = parse_value(s, r)?;
        (Some(rp) != pick).then(|| {
            json!({"label": match rp { None => auto_label(s), Some(i) => pretty_choice(s.choices[i].text) }, "value": r})
        })
    });
    Some(json!({
        "key": format!("g:{}", s.key),
        "title": plain_label(s.key).unwrap_or(s.label),
        "help": plain_help(s.key).unwrap_or(s.about),
        "tip": format!("{}\n{}", s.about, gamesettings::when(s.when)),
        "marks": {"changed": pick != Some(None), "unsaved": gp.pending.contains_key(s.key), "restart": matches!(s.when, When::Start(_))},
        "control": control,
        "rec": rec,
        "sdk": row_sdk_readiness(c, s.key),
        "warn": gp.card_warning(s.key),
    }))
}

/// A start option's row, as `GamePage::start_row` decides it.
fn start_row(c: &Core, k: &str) -> Option<Value> {
    let o = start_option(k)?;
    let gp = &c.game_page;
    let shown = gp.start_now(o);
    let speaker = o.key == "ds_speaker_volume";
    let use_slider = o.key == "see";
    let total: usize = o.values.iter().map(|(_, n)| n.len()).sum();
    let use_pills = !use_slider && o.values.len() <= 4 && total <= 34;
    let control = if speaker {
        speaker_control(o, &shown)
    } else if o.key.starts_with("fix_") {
        json!({"type": "toggle", "value": shown == "1"})
    } else if use_slider {
        json!({"type": "slider", "options": o.values.iter().map(|(v, n)| opt(*v, *n)).collect::<Vec<_>>(), "value": shown})
    } else if use_pills {
        json!({"type": "seg", "options": o.values.iter().map(|(v, n)| opt(*v, pretty_choice(n))).collect::<Vec<_>>(), "value": shown})
    } else {
        let options: Vec<Value> = o
            .values
            .iter()
            .map(|(v, n)| {
                opt(*v, if *v == o.default { format!("{} (default)", pretty_choice(n)) } else { pretty_choice(n) })
            })
            .collect();
        let known = o.values.iter().any(|(v, _)| *v == shown);
        let label = (!known).then(|| format!("{shown} (not offered)"));
        json!({"type": "select", "options": options, "value": shown, "label": label})
    };
    Some(json!({
        "key": format!("s:{}", o.key),
        "title": plain_label(o.key).unwrap_or(o.label),
        "help": plain_help(o.key).unwrap_or(o.help),
        "tip": o.help,
        "marks": {"changed": shown != o.default, "unsaved": gp.pending_start.contains_key(o.key), "restart": !matches!(o.key, "style" | "see" | "text")},
        "control": control,
        "rec": if speaker && shown != "auto" { json!({"label": "Auto", "value": "auto"}) } else { Value::Null },
    }))
}

/// Auto depends on the connection. A menu keeps it separate from every
/// percentage and prevents a slider step past Mute from restoring sound.
fn speaker_control(o: &gamesettings::StartOption, shown: &str) -> Value {
    let value = if o.values.iter().any(|(v, _)| *v == shown) { shown } else { o.default };
    let options = o.values.iter().map(|(v, n)| opt(*v, *n)).collect::<Vec<_>>();
    json!({"type": "select", "options": options, "value": value})
}

fn pick_word(p: Pick) -> &'static str {
    match p {
        Pick::Game => "game",
        Pick::On => "on",
        Pick::Off => "off",
    }
}

fn prompts_word(p: PromptsChoice) -> &'static str {
    match p {
        PromptsChoice::Game => "game",
        PromptsChoice::Auto => "auto",
        PromptsChoice::Xbox => "xbox",
        PromptsChoice::PlayStation => "playstation",
        PromptsChoice::Keys => "keys",
    }
}

fn prompts_name(p: PromptsChoice) -> &'static str {
    match p {
        PromptsChoice::Game => "Game menu (F10)",
        PromptsChoice::Auto => "Auto (recommended)",
        PromptsChoice::Xbox => "Xbox",
        PromptsChoice::PlayStation => "PlayStation",
        PromptsChoice::Keys => "Keyboard keys",
    }
}

/// A launcher option's row, as `own_row` decides it.
fn own_row(c: &Core, o: Own, tuning: &crate::recommend::AutoTune) -> Value {
    let console = if tuning.series_s { ConsoleChoice::SeriesS } else { ConsoleChoice::SeriesX };
    let u = &c.user;
    let d = UserSettings::default();
    let picks = || vec![opt("game", "Game menu"), opt("on", "On"), opt("off", "Off")];
    let (control, rec) = match o {
        Own::Console => (
            json!({"type": "seg", "options": [opt("auto", "Auto"), opt("series-x", "Series X"), opt("series-s", "Series S")], "value": super::play::console_word(u.console)}),
            (u.console != console).then(|| json!({"label": if tuning.series_s { "Series S" } else { "Series X" }, "value": super::play::console_word(console)})),
        ),
        Own::FrameRate => (
            json!({"type": "select", "options": crate::settings::FRAME_RATES.iter().map(|&r| opt(r.to_string(), match r { 0 => "Game menu (F10)".to_owned(), n if n == tuning.fps => format!("{n} fps (recommended)"), n => format!("{n} fps") })).collect::<Vec<_>>(), "value": u.frame_rate.to_string()}),
            (u.frame_rate != tuning.fps).then(|| json!({"label": format!("{} fps", tuning.fps), "value": tuning.fps.to_string()})),
        ),
        Own::Window => (
            json!({"type": "select", "options": DisplayChoice::ALL.iter().map(|&w| opt(super::play::display_word(w), super::play::display_name(w))).collect::<Vec<_>>(), "value": super::play::display_word(u.display_mode)}),
            None,
        ),
        Own::StreamBudget => (
            json!({"type": "budget", "options": [opt("auto", "Auto"), opt("custom", "Custom")],
                "value": if u.stream_budget == BudgetChoice::Custom { "custom" } else { "auto" },
                "mb": u.stream_budget_mb, "min": 500, "max": 6236}),
            (u.stream_budget != d.stream_budget).then(|| json!({"label": "Auto", "value": "auto"})),
        ),
        Own::Prompts => (
            json!({"type": "select", "options": PromptsChoice::ALL.iter().map(|&p| opt(prompts_word(p), prompts_name(p))).collect::<Vec<_>>(), "value": prompts_word(u.prompts)}),
            (u.prompts != d.prompts).then(|| json!({"label": "Auto", "value": "auto"})),
        ),
        Own::DsTriggers => (
            json!({"type": "seg", "options": picks(), "value": pick_word(u.ds_triggers)}),
            (u.ds_triggers != d.ds_triggers).then(|| json!({"label": "On", "value": "on"})),
        ),
        Own::PerfOverlay => (json!({"type": "seg", "options": picks(), "value": pick_word(u.perf_overlay)}), None),
        Own::Intro => (json!({"type": "toggle", "value": u.intro_video}), None),
        Own::Trainer => (json!({"type": "toggle", "value": u.trainer}), None),
        Own::AllCards => (json!({"type": "toggle", "value": c.game_page.all_cards}), None),
        Own::PlainBackground => (json!({"type": "toggle", "value": u.plain_background}), None),
    };
    json!({
        "key": format!("o:{}", o.word()),
        "title": o.title(),
        "help": o.help(),
        "marks": {"changed": o.changed(u, c.game_page.all_cards), "unsaved": false, "restart": !matches!(o, Own::AllCards | Own::PlainBackground)},
        "control": control,
        "rec": rec,
    })
}

fn row(c: &Core, item: Item, rec: &crate::recommend::AutoTune) -> Option<Value> {
    if !item_shown(c, item) {
        return None;
    }
    match item {
        G(k) => game_row(c, k, rec.settings.iter().find(|(x, _)| *x == k).map(|(_, v)| *v)),
        S(k) => start_row(c, k),
        L(o) => Some(own_row(c, o, rec)),
    }
}

/// The performance HUD (hud.rs): its rows, the custom list and a preview of where it sits.
fn hud(c: &Core) -> Value {
    let gp = &c.game_page;
    let saved = crate::hud::from_ini(&gp.menu);
    let mut now = saved.clone();
    for (k, v) in gp.pending_start.iter().filter(|(k, _)| k.starts_with("hud_")) {
        now.set(k, v);
    }
    let default = Config::default();
    let rows: Vec<Value> = crate::hud::OPTIONS
        .iter()
        .map(|o| {
            let value = now.get(o.key).unwrap_or_default();
            let mut r = json!({
                "key": format!("h:{}", o.key), "title": o.label, "help": o.help, "tip": format!("{} in menu_style.ini", o.key),
                "marks": {"unsaved": gp.pending_start.contains_key(o.key)},
                "core": crate::hud::HUD_CORE.contains(&o.key),
                "value": value,
                "default": default.get(o.key).unwrap_or_default(),
            });
            match &o.kind {
                crate::hud::Kind::Choice(values) => {
                    let d = default.get(o.key).unwrap_or_default();
                    r["kind"] = "choice".into();
                    r["options"] = values
                        .iter()
                        .map(|(v, n)| opt(*v, if *v == d { format!("{n} (default)") } else { (*n).to_owned() }))
                        .collect();
                }
                crate::hud::Kind::Number(unit) => {
                    let (_, least, most) = RANGES.iter().find(|r| o.key.ends_with(r.0)).copied().unwrap_or(("", 0, 100));
                    r["kind"] = "number".into();
                    r["unit"] = unit.trim().into();
                    r["min"] = least.into();
                    r["max"] = most.into();
                }
                crate::hud::Kind::Switch => r["kind"] = "switch".into(),
                crate::hud::Kind::Warn => {
                    r["kind"] = "warn".into();
                    r["auto"] = now.fps_warn.is_none().into();
                    r["number"] = now.warn_fps().into();
                }
                crate::hud::Kind::Accent => {
                    let p = now.palette().accent;
                    r["kind"] = "accent".into();
                    r["options"] = std::iter::once(opt("auto", "the theme's own (default)"))
                        .chain(ACCENTS.iter().map(|(n, _)| opt(*n, *n)))
                        .collect();
                    r["value"] = now.accent.key().into();
                    r["color"] = format!("#{:02x}{:02x}{:02x}", p[0], p[1], p[2]).into();
                }
                crate::hud::Kind::Widgets => {
                    r["kind"] = "widgets".into();
                    r["list"] = now.widgets.iter().map(|w| json!({"key": w.key(), "name": w.name()})).collect();
                    r["missing"] = Widget::ALL
                        .iter()
                        .filter(|w| !now.widgets.contains(w))
                        .map(|w| json!({"key": w.key(), "name": w.name()}))
                        .collect();
                    r["custom"] = (now.preset == Preset::Custom).into();
                    r["presets"] = [Preset::Compact, Preset::Standard, Preset::Detailed, Preset::Benchmark]
                        .iter()
                        .map(|p| json!({"key": p.key(), "name": p.name(), "list": widgets_text(p.widgets())}))
                        .collect();
                }
            }
            r
        })
        .collect();
    // Where the runtime puts it on a 1920 x 1080 output (as hud.rs's preview places it).
    let k = f32::from(now.scale) / 100.0;
    let (bw, bh) = crate::hud::size_at_1080(&now);
    let size = ((bw * k).round() as u32, (bh * k).round() as u32);
    let margin = (14 * 1080u32).div_ceil(941);
    let (x, y) = place(now.anchor, now.offset, size, (1920, 1080), margin);
    let p = now.palette();
    json!({
        "rows": rows,
        "path": gamesettings::menu_path(&c.data_dir()).display().to_string(),
        "preview": {
            "x": x, "y": y, "w": size.0, "h": size.1,
            "accent": format!("#{:02x}{:02x}{:02x}", p.accent[0], p.accent[1], p.accent[2]),
            "opacity": now.ground_opacity(),
            "bar": now.orientation_now() == crate::hud_config::Orientation::Horizontal,
            "anchor": now.anchor.key(),
            "header": now.header && now.orientation_now() != crate::hud_config::Orientation::Horizontal,
            "accent_bar": now.accent_bar,
            "widgets": now.widgets_now().iter().map(|w| w.name()).collect::<Vec<_>>(),
        },
        "custom": now.preset == Preset::Custom,
    })
}

// An imported pick can remain in the menu even when the vendor or the
// installed DLLs make it unusable. The title's fallback renders at 2/3.
fn native_provider_ready(c: &Core) -> bool {
    let up = c.game_page.value("upscaler");
    let env = &c.d.plan.env;
    let facts = &c.d.facts;
    let path = |key: &str| {
        env.get(key)
            .or_else(|| key.strip_prefix("REVIVE_").and_then(|r| env.get(&format!("VICTORYX_{r}"))))
            .map(std::path::Path::new)
    };
    if !c.game_page.offered("upscaler", &up) {
        return false;
    }
    match up.as_str() {
        "fsr" => path("REVIVE_FSR_PATH").map_or(facts.fsr_loader && facts.fsr_upscaler, |p| {
            p.join(crate::settings::FSR_LOADER_DLL).is_file() && p.join(crate::settings::FSR_UPSCALER_DLL).is_file()
        }),
        "dlss" => c.game_page.vendor == crate::hw::VENDOR_NVIDIA
            && path("REVIVE_DLSS_PATH").map_or(facts.dlss, |p| p.join(crate::settings::DLSS_DLL).is_file()),
        "xess" => path("REVIVE_XESS_PATH").map_or(facts.xess, |p| p.join(crate::settings::XESS_DLL).is_file()),
        "dittosr" => path("REVIVE_DITTOSR_PATH")
            .map(std::path::Path::to_path_buf)
            .or_else(|| Some(facts.paths.runtime_exe.as_ref()?.parent()?.join("dittosr")))
            .is_some_and(|p| p.join("amd_fidelityfx_dx12.dll").is_file()),
        _ => false,
    }
}

fn native_controls_available(c: &Core) -> bool {
    ["resolution", "upscaler", "upscaler_mode", "frame_generation"]
        .into_iter()
        .all(|k| item_shown(c, G(k)))
}

/// Titles of the tuned settings that have a different unsaved value: the user's edit wins.
fn tune_conflicts(
    pending: &std::collections::BTreeMap<&'static str, String>,
    tuned: &[(&'static str, &'static str)],
) -> Vec<String> {
    tuned
        .iter()
        .filter(|(k, v)| {
            pending.get(k).is_some_and(|p| {
                setting(k).map_or(!p.eq_ignore_ascii_case(v), |s| parse_value(s, p) != parse_value(s, v))
            })
        })
        .map(|(k, _)| item_title(G(*k)))
        .collect()
}

/// "Tune for this PC", checked against what is set now. Nothing is changed here.
struct Tune {
    /// The game settings to propose, only those this card shows.
    game: Vec<(&'static str, &'static str)>,
    console: ConsoleChoice,
    fps: u32,
    reasons: Vec<String>,
    /// Why it cannot be applied now.
    blocked: Option<String>,
}

fn tune(c: &Core) -> Tune {
    let auto = crate::recommend::auto_tune(&c.hw, &c.d.facts);
    let fixed = crate::gamepage::Fixed {
        env: &c.d.plan.env,
        args: &c.d.plan.args,
    };
    let overridden: Vec<String> = auto
        .settings
        .iter()
        .filter(|(k, _)| GamePage::game_overridden(k, &fixed))
        .map(|(k, _)| item_title(G(*k)))
        .chain(
            c.user
                .extra_env
                .keys()
                .any(|k| {
                    k.eq_ignore_ascii_case("REVIVE_FRAME_RATE")
                        || k.eq_ignore_ascii_case("VICTORYX_FRAME_RATE")
                })
                .then(|| Own::FrameRate.title().to_owned()),
        )
        .collect();
    let game: Vec<_> = auto
        .settings
        .into_iter()
        .filter(|(k, _)| setting(k).is_none() || c.game_page.game_visible(k))
        .collect();
    let invalid = !crate::settings::FRAME_RATES.contains(&auto.fps)
        || game
            .iter()
            .any(|(k, v)| setting(k).and_then(|s| parse_value(s, v)).is_none() || !c.game_page.offered(k, v));
    let conflicts = tune_conflicts(&c.game_page.pending, &game);
    let blocked = if c.running() {
        Some("Close the game first.".to_owned())
    } else if c.copying() {
        Some("Wait for the copy to finish.".to_owned())
    } else if c.preparing() {
        Some("Wait until preparing the game has finished.".to_owned())
    } else if c.hw.gpu().is_none() {
        Some("No supported graphics card was found.".to_owned())
    } else if !overridden.is_empty() {
        Some(format!("A launch override controls: {}. Remove it first.", overridden.join(", ")))
    } else if invalid {
        Some("The suggested settings are not available on this PC.".to_owned())
    } else if !conflicts.is_empty() {
        Some(format!("Save or revert your unsaved changes first: {}.", conflicts.join(", ")))
    } else {
        None
    };
    Tune {
        game,
        console: if auto.series_s { ConsoleChoice::SeriesS } else { ConsoleChoice::SeriesX },
        fps: auto.fps,
        reasons: auto.reasons,
        blocked,
    }
}

fn tune_view(c: &Core) -> Value {
    let t = tune(c);
    let console = |v| match v {
        ConsoleChoice::Auto => "Auto",
        ConsoleChoice::SeriesX => "Series X",
        ConsoleChoice::SeriesS => "Series S",
    };
    let fps = |n: u32| if n == 0 { "Game menu (F10)".to_owned() } else { format!("{n} fps") };
    let mut changes = Vec::new();
    if c.user.console != t.console {
        changes.push(json!({"key": "o:console", "title": Own::Console.title(), "instant": true,
            "from": console(c.user.console), "to": console(t.console)}));
    }
    if c.user.frame_rate != t.fps {
        changes.push(json!({"key": "o:frame_rate", "title": Own::FrameRate.title(), "instant": true,
            "from": fps(c.user.frame_rate), "to": fps(t.fps)}));
    }
    for (k, v) in &t.game {
        let Some(s) = setting(k) else { continue };
        let now = c.game_page.value(k);
        if parse_value(s, &now) == parse_value(s, v) {
            continue;
        }
        let label = |v: &str| match parse_value(s, v) {
            Some(None) => auto_label(s),
            Some(Some(i)) => pretty_choice(s.choices[i].text),
            None => v.to_owned(),
        };
        changes.push(json!({"key": format!("g:{k}"), "title": item_title(G(*k)), "instant": false,
            "from": label(&now), "to": label(v)}));
    }
    let value = |key| t.game.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    let lower_output = value("resolution")
        .and_then(|v| v.split_once('x'))
        .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
        .zip(c.hw.monitor.as_ref())
        .is_some_and(|((w, h), m)| w.max(h) < m.width.max(m.height) || w.min(h) < m.width.min(m.height));
    json!({
        "gpu": c.hw.gpu().map(|g| g.name.as_str()),
        "blocked": t.blocked,
        "changes": changes,
        "reasons": t.reasons,
        // With the upscaler off the title's own draws at two thirds.
        "lower_scale": value("upscaler") == Some("off") || value("upscaler_mode").is_some_and(|v| v != "native"),
        "lower_output": lower_output,
    })
}

/// Checks again from the files on disk, then applies everything or nothing.
pub(crate) fn apply_tune(c: &mut Core) -> Result<(), String> {
    c.rederive();
    let data = c.data_dir();
    c.game_page.refresh(&data);
    let t = tune(c);
    if let Some(why) = t.blocked {
        return Err(why);
    }
    let saved = crate::core::save_tune(&mut c.user, &data, t.console, t.fps, &t.game)
        .map_err(|why| format!("Could not save tuned settings. {why}"))?;
    c.game_page.settings = saved.settings;
    for (key, _) in t.game {
        c.game_page.pending.remove(key);
    }
    c.persist();
    c.say("Saved the settings for this PC. Recorded pipelines can now be prepared in Warm-up.", "ok");
    Ok(())
}

pub fn view(c: &mut Core) -> Value {
    c.poll_sdk_install();
    if !c.running() && !c.copying() && !c.preparing() && !c.game_page.dirty() {
        c.reconcile_game_settings();
    }
    let data = c.data_dir();
    c.game_page.refresh(&data);
    let rec_p = c.recommended_profile();
    let rec = crate::recommend::auto_tune(&c.hw, &c.d.facts);
    let differ = |c: &mut Core, p: Profile| {
        c.profile_values(p)
            .into_iter()
            .filter(|(k, v)| c.game_page.current(&data, k) != v.to_ascii_lowercase())
            .count()
    };
    let dq = differ(c, Profile::Quality);
    let dp = differ(c, Profile::Performance);
    let matching = if dq == 0 {
        Some(Profile::Quality)
    } else if dp == 0 {
        Some(Profile::Performance)
    } else {
        None
    };
    let base = matching.unwrap_or(rec_p);
    let categories: Vec<Value> = CATEGORIES
        .iter()
        .enumerate()
        .map(|(i, cat)| {
            let (main, more) = card_items(c, i);
            let main: Vec<Value> = main.into_iter().filter_map(|it| row(c, it, &rec)).collect();
            let shown_more: Vec<Item> = more.into_iter().filter(|it| item_shown(c, *it)).collect();
            let more_changed = shown_more.iter().filter(|it| item_changed(c, **it)).count();
            let more: Vec<Value> = shown_more.into_iter().filter_map(|it| row(c, it, &rec)).collect();
            json!({
                "name": cat.name, "icon": cat.icon, "about": cat.about,
                "changes": category_changes(c, i),
                "main": main, "more": more, "more_changed": more_changed,
                "untested": i == 2,
                "hud": i == HUD_CATEGORY,
                "saves": i == FIXES_CATEGORY,
            })
        })
        .collect();
    let total: usize = (0..CATEGORIES.len()).map(|i| category_changes(c, i)).sum();
    let sdk_downloads = c.sdk_bundles_view();
    json!({
        "dirty": c.game_page.dirty(),
        "running": c.running(),
        "native_controls": native_controls_available(c),
        "provider_ready": native_provider_ready(c),
        "sdk_downloads": sdk_downloads,
        "tune": tune_view(c),
        "profiles": {
            "recommended": null,
            "matching": matching.map(Profile::name),
            "base": base.name(),
            "differ": if base == Profile::Quality { dq } else { dp },
            "items": [
                {"name": "Quality", "desc": "The best picture with a good frame rate: Ultra Quality upscaling, light sharpening, no frame generation."},
                {"name": "Performance", "desc": "More frames per second: upscaling quality by your card and screen, console and memory on auto, 60 fps."},
            ],
        },
        "categories": categories,
        "total_changes": total,
        "hud": hud(c),
    })
}

/// Every setting for the search (Ctrl+K): where it is and the words it is found by.
pub fn index(c: &mut Core) -> Value {
    let data = c.data_dir();
    c.game_page.refresh(&data);
    let mut out = Vec::new();
    for (i, cat) in CATEGORIES.iter().enumerate() {
        let (main, more) = card_items(c, i);
        let n_main = main.len();
        for (j, it) in main.into_iter().chain(more).enumerate() {
            if !item_shown(c, it) {
                continue;
            }
            out.push(json!({
                "key": item_key(it), "cat": i, "where": cat.name, "more": j >= n_main,
                "title": item_title(it), "help": item_help(it), "words": item_text(it),
            }));
        }
    }
    for o in &crate::hud::OPTIONS {
        out.push(json!({
            "key": format!("h:{}", o.key), "cat": HUD_CATEGORY, "where": "Performance overlay",
            "more": !crate::hud::HUD_CORE.contains(&o.key), "title": format!("HUD: {}", o.label), "help": o.help, "words": o.key,
        }));
    }
    Value::Array(out)
}

/// Applies one change: `g:<key>` a game setting, `s:<key>` a start option, `h:<key>` a HUD
/// option, `o:<word>` a launcher option (as the egui rows apply them).
pub fn set(c: &mut Core, key: &str, value: &str) -> Result<(), String> {
    let (kind, k) = key.split_once(':').ok_or("bad key")?;
    match kind {
        "g" => {
            let s = setting(k).ok_or("unknown setting")?;
            if !value.eq_ignore_ascii_case("default") && parse_value(s, value).is_none() {
                return Err(format!("{value} is not a value of {k}"));
            }
            c.game_page.set_pending(s.key, value);
            if let Some(n) = c.game_page.agree(s.key) {
                c.say(n, "warn");
            }
            if let Some(n) = c.game_page.card_warning(s.key) {
                c.say(n, "warn");
            }
        }
        "s" => {
            let o = start_option(k).ok_or("unknown start option")?;
            if !o.values.iter().any(|(v, _)| *v == value) {
                return Err(format!("{value} is not a value of {k}"));
            }
            let in_file = gamesettings::start_value(&c.game_page.menu, o).to_owned();
            if value == in_file {
                c.game_page.pending_start.remove(o.key);
            } else {
                c.game_page.pending_start.insert(o.key, value.to_owned());
            }
        }
        "h" => {
            let o = crate::hud::option(k).ok_or("unknown HUD option")?;
            let gp = &mut c.game_page;
            let saved = crate::hud::from_ini(&gp.menu);
            let mut now = saved.clone();
            for (pk, pv) in gp.pending_start.iter().filter(|(k, _)| k.starts_with("hud_")) {
                now.set(pk, pv);
            }
            let mut changes = vec![(o.key, value.to_owned())];
            // As hud.rs: changing the custom list picks the custom preset.
            if o.key == "hud_widgets" && now.preset != Preset::Custom {
                changes.push(("hud_preset", "custom".to_owned()));
            }
            for (key, value) in changes {
                if !now.set(key, &value) {
                    return Err(format!("{value} is not a value of {key}"));
                }
                let Some(canonical) = now.get(key) else { continue };
                if saved.get(key).as_deref() == Some(canonical.as_str()) {
                    gp.pending_start.remove(key);
                } else {
                    gp.pending_start.insert(key, canonical);
                }
            }
        }
        "o" => {
            let o = OWNS.iter().copied().find(|o| o.word() == k).ok_or("unknown launcher option")?;
            let on = || value == "true" || value == "on" || value == "1";
            let pick = |v: &str| match v {
                "game" => Ok(Pick::Game),
                "on" => Ok(Pick::On),
                "off" => Ok(Pick::Off),
                _ => Err(format!("{v}: game, on or off")),
            };
            let u = &mut c.user;
            match o {
                Own::Console => u.console = ConsoleChoice::parse(value).ok_or("unknown console")?,
                Own::FrameRate | Own::Window => super::play::set_launch(c, k, value)?,
                Own::StreamBudget => {
                    if let Ok(mb) = value.parse::<u32>() {
                        u.stream_budget_mb = mb.clamp(500, 6236);
                    } else {
                        u.stream_budget = match value {
                            "auto" => BudgetChoice::Auto,
                            "custom" => BudgetChoice::Custom,
                            _ => return Err("auto, custom or a number of MB".into()),
                        };
                    }
                }
                Own::Prompts => {
                    u.prompts = *PromptsChoice::ALL
                        .iter()
                        .find(|p| prompts_word(**p) == value)
                        .ok_or("unknown prompts")?
                }
                Own::DsTriggers => u.ds_triggers = pick(value)?,
                Own::PerfOverlay => u.perf_overlay = pick(value)?,
                Own::Intro => u.intro_video = on(),
                Own::Trainer => u.trainer = on(),
                Own::AllCards => c.game_page.all_cards = on(),
                Own::PlainBackground => u.plain_background = on(),
            }
        }
        "sdk" => match k {
            "install" => c.start_sdk_install(value)?,
            "cancel" => c.cancel_sdk_install(),
            _ => return Err("unknown sdk action".into()),
        },
        _ => return Err("bad key".into()),
    }
    Ok(())
}

#[tauri::command(async)]
pub fn settings_install_sdk(app: State<App>, h: AppHandle, kind: String) -> Result<Value, String> {
    with(&app, &h, |c| {
        c.start_sdk_install(&kind)?;
        Ok(view(c))
    })
}

#[tauri::command(async)]
pub fn settings_cancel_sdk(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        c.cancel_sdk_install();
        view(c)
    })
}

#[tauri::command(async)]
pub fn settings_view(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, view)
}

#[tauri::command(async)]
pub fn search_index(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, index)
}

#[tauri::command(async)]
pub fn set_setting(app: State<App>, h: AppHandle, key: String, value: String) -> Result<Value, String> {
    with(&app, &h, |c| {
        set(c, &key, &value)?;
        c.persist();
        Ok(view(c))
    })
}

#[tauri::command(async)]
pub fn apply_profile(app: State<App>, h: AppHandle, name: String) -> Result<Value, String> {
    with(&app, &h, |c| {
        if matches!(name.as_str(), "native-1440p" | "native-2160p") {
            if c.running() {
                return Err("Close the game before changing resolution.".into());
            }
            let data = c.data_dir();
            c.game_page.refresh(&data);
            // The title's own AA renders at two thirds. Require an explicit
            // provider and preserve it, the frame cap and all unrelated edits.
            if !native_controls_available(c) {
                return Err("A launch override controls resolution, upscaling or frame generation.".into());
            }
            if !native_provider_ready(c) {
                return Err("Choose an installed upscaler supported by your GPU first.".into());
            }
            let size = if name == "native-1440p" { "2560x1440" } else { "3840x2160" };
            c.game_page.set_pending("resolution", size);
            c.game_page.set_pending("upscaler_mode", "native");
            c.game_page.set_pending("frame_generation", "off");
            return Ok(view(c));
        }
        if name == "auto-tune" {
            apply_tune(c)?;
            return Ok(view(c));
        }
        let p = Profile::parse(&name).ok_or("unknown profile")?;
        if c.running() {
            return Err("Close the game first.".into());
        }
        c.apply_profile(p);
        Ok(view(c))
    })
}

#[tauri::command(async)]
pub fn revert_settings(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        c.game_page.revert();
        view(c)
    })
}

/// Reset all (asked first on the page): the game settings as unsaved defaults, the launcher's
/// choices back to theirs (paths and test switches stay).
#[tauri::command(async)]
pub fn reset_all_settings(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        c.game_page.reset_to_defaults();
        let d = UserSettings::default();
        crate::bundle::Choices::of(&d).apply(&mut c.user);
        c.user.skip_first_tune = true;
        c.say("Every setting is back to its default. Press Save to write the game settings.", "ok");
        c.persist();
        view(c)
    })
}

#[tauri::command(async)]
pub fn export_settings(app: State<App>, h: AppHandle) -> Value {
    let path = rfd::FileDialog::new()
        .set_title("Export settings")
        .set_file_name("revive-settings.toml")
        .add_filter("ReVIve settings", &["toml"])
        .save_file();
    with(&app, &h, |c| {
        if let Some(path) = path {
            let b = crate::bundle::Bundle::gather(&c.user, &c.d.facts.paths.data_dir);
            match b.write(&path) {
                Ok(()) => {
                    let note = if c.game_page.dirty() {
                        " Unsaved changes are not in it: Save first to include them."
                    } else {
                        ""
                    };
                    c.say(format!("Settings exported to {}.{note}", path.display()), "ok");
                }
                Err(e) => c.say(format!("Not exported: {e}"), "err"),
            }
        }
        view(c)
    })
}

#[tauri::command(async)]
pub fn import_settings(app: State<App>, h: AppHandle) -> Value {
    let path = rfd::FileDialog::new()
        .set_title("Import settings")
        .add_filter("ReVIve settings", &["toml"])
        .pick_file();
    with(&app, &h, |c| {
        if let Some(path) = path {
            match crate::bundle::Bundle::read(&path) {
                Ok(b) => {
                    b.launcher.apply(&mut c.user);
                    c.user.skip_first_tune = true;
                    let data = c.data_dir();
                    let n = c.game_page.import(&data, &b.game_settings, &b.menu_style);
                    c.say(
                        format!(
                            "Settings imported: {n} game setting{} changed. Press Save to keep them.",
                            if n == 1 { "" } else { "s" }
                        ),
                        "ok",
                    );
                }
                Err(e) => c.say(e, "err"),
            }
        }
        c.persist();
        view(c)
    })
}

/// Backup saves…: the saves as one zip, where the player wants it.
#[tauri::command(async)]
pub fn saves_backup_zip(app: State<App>, h: AppHandle) {
    if with(&app, &h, |c| {
        let playing = c.game.is_some();
        if playing {
            c.say("Close the game first: it may be writing a save.", "attn");
        }
        playing
    }) {
        return;
    }
    let path = rfd::FileDialog::new()
        .set_title("Back up the saves")
        .set_file_name(crate::save_zip::file_name())
        .add_filter("Save backup", &["zip"])
        .save_file();
    let Some(path) = path else { return };
    with(&app, &h, |c| {
        if c.game.is_some() {
            return c.say("Close the game first: it may be writing a save.", "attn");
        }
        match crate::save_zip::write(&c.data_dir(), &path) {
            Ok(Some(_)) => c.say(format!("Saves backed up to {}.", path.display()), "ok"),
            Ok(None) => c.say("There are no saves to back up yet.", "warn"),
            Err(e) => c.say(format!("No backup made: {e}."), "err"),
        }
    })
}

/// Restore saves…: picks a zip and checks it whole. Nothing is changed: the page asks with what
/// this returns, then calls [`saves_restore_zip`]. Null: nothing picked.
#[tauri::command(async)]
pub fn saves_pick_zip() -> Result<Value, String> {
    let path = rfd::FileDialog::new()
        .set_title("Choose a save backup")
        .add_filter("Save backup", &["zip"])
        .pick_file();
    let Some(path) = path else { return Ok(Value::Null) };
    let found = crate::save_zip::check(&path).map_err(|e| format!("This file cannot be restored: {e}."))?;
    Ok(json!({
        "path": path.display().to_string(),
        "name": path.file_name().map(|n| n.to_string_lossy()),
        "files": found.files,
        "size": crate::saves::size_text(found.size),
    }))
}

/// Puts a zip's saves back (the page asked first). The saves there now are backed up first.
#[tauri::command(async)]
pub fn saves_restore_zip(app: State<App>, h: AppHandle, path: String) {
    with(&app, &h, |c| {
        if c.game.is_some() {
            return c.say("Close the game first, then restore.", "attn");
        }
        match crate::save_zip::restore(&c.data_dir(), std::path::Path::new(&path)) {
            Ok(()) => c.say("Saves restored. The ones they replaced are in Tools, under the save backups.", "ok"),
            Err(e) => c.say(format!("Not restored: {e}."), "err"),
        }
        c.saves.at = None;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_category_item_has_a_title_and_a_unique_key() {
        let mut keys = std::collections::BTreeSet::new();
        for i in 0..CATEGORIES.len() {
            let (main, more) = category_items(i);
            for it in main.into_iter().chain(more) {
                assert!(!item_title(it).is_empty(), "{it:?}");
                assert!(keys.insert(item_key(it)), "{it:?} twice");
                if let G(k) = it {
                    assert!(setting(k).is_some(), "{k}");
                }
                if let S(k) = it {
                    assert!(start_option(k).is_some(), "{k}");
                }
            }
        }
        for o in OWNS {
            assert!(keys.contains(&item_key(L(o))), "{o:?} in no category");
        }
        for o in gamesettings::START_OPTIONS {
            assert!(keys.contains(&item_key(S(o.key))), "{} in no category", o.key);
        }
    }

    #[test]
    fn speaker_auto_is_distinct_from_mute_and_every_manual_level() {
        let o = start_option("ds_speaker_volume").unwrap();
        let auto = speaker_control(o, "auto");
        assert_eq!(auto["type"], "select");
        assert_eq!(auto["options"].as_array().unwrap().len(), 12);
        assert_eq!(auto["options"][0], opt("auto", "Auto"));
        assert_eq!(auto["options"][1], opt("0", "Mute"));
        assert_eq!(auto["options"][6], opt("50", "50%"));
        for &(value, _) in o.values {
            let control = speaker_control(o, value);
            assert_eq!(control["value"], value);
            assert_eq!(control["options"], auto["options"]);
        }
        for invalid in ["55", "loud"] {
            assert_eq!(speaker_control(o, invalid), auto);
        }
    }

    #[test]
    fn tuning_conflicts_only_with_a_different_unsaved_value_of_the_same_setting() {
        let tuned = [("upscaler_mode", "balanced"), ("frame_generation", "off")];
        let pending = |k, v: &str| std::collections::BTreeMap::from([(k, v.to_owned())]);
        assert!(tune_conflicts(&pending("upscaler_mode", "Balanced"), &tuned).is_empty());
        assert!(tune_conflicts(&pending("texture_detail", "full"), &tuned).is_empty());
        assert_eq!(
            tune_conflicts(&pending("upscaler_mode", "native"), &tuned),
            [item_title(G("upscaler_mode"))]
        );
    }

    #[test]
    fn launcher_option_words_set_the_same_fields_as_the_egui_rows() {
        // The values a row sends, read back the way launcher.toml is written.
        let u = UserSettings::default();
        assert_eq!(pick_word(u.ds_triggers), "on");
        assert_eq!(prompts_word(u.prompts), "auto");
        for p in PromptsChoice::ALL {
            assert_eq!(PromptsChoice::ALL.iter().find(|x| prompts_word(**x) == prompts_word(p)), Some(&p));
        }
        assert_eq!(DisplayChoice::ALL.len(), 4);
    }

    #[test]
    fn settings_view_includes_sdk_downloads_schema_and_sdk_commands() {
        let root = std::env::temp_dir().join(format!("revive-settings-sdk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let appdata = root.join("appdata");
        std::fs::create_dir_all(&appdata).unwrap();

        let user = UserSettings {
            game_data_dir: Some(root.join("data")),
            game_cache_dir: Some(root.join("cache")),
            ..Default::default()
        };
        let mut c = Core::for_test(crate::hw::tests::owner_pc(), user, &appdata);
        let v = view(&mut c);
        let sdks = &v["sdk_downloads"];
        assert_eq!(sdks["gpu_vendor"], "amd");
        assert_eq!(sdks["running"], false);
        assert_eq!(sdks["busy"], false);
        assert_eq!(sdks["job"]["active"], false);
        assert_eq!(sdks["job"]["phase"], "idle");
        assert!(sdks["job"]["bytes_done"].is_u64());
        assert!(sdks["job"]["bytes_total"].is_u64());
        assert!(sdks["job"]["step_label"].is_string());

        let bundles = sdks["bundles"].as_array().unwrap();
        assert_eq!(bundles.len(), 5);
        let by_kind = |k: &str| bundles.iter().find(|b| b["kind"] == k).unwrap();

        // On AMD (owner_pc), FidelityFX & XeSS are relevant; FidelityFX is recommended; DLSS is hidden until all_cards.
        assert_eq!(by_kind("dlss")["relevant"], false);
        assert_eq!(by_kind("dlss")["install_label"], "Install DLSS 4");
        assert!(
            by_kind("dlss")["features"]
                .as_str()
                .is_some_and(|f| f.contains("Transformer Ray Reconstruction"))
        );
        assert_eq!(by_kind("xess")["relevant"], true);
        assert_eq!(by_kind("xess")["install_label"], "Install XeSS 3");
        assert_eq!(by_kind("fidelityfx")["relevant"], true);
        assert_eq!(by_kind("fidelityfx")["recommended"], true);
        assert_eq!(by_kind("fidelityfx")["install_label"], "Install FidelityFX");
        assert_eq!(
            by_kind("fidelityfx")["features"],
            "FSR 4 / 3.1 + Frame Generation + Ray Regeneration"
        );
        assert_eq!(by_kind("agility")["upscaler"], false);
        assert_eq!(by_kind("sdl3")["upscaler"], false);

        // On AMD (owner_pc), Upscaling & frames shows FSR Ray Regeneration linked to FidelityFX 2.4.0
        // and hides DLSS Ray Reconstruction until `o:all_cards` is enabled.
        let upscaling_rows = v["categories"][1]["main"].as_array().unwrap();
        let ffx_rr_row = upscaling_rows
            .iter()
            .find(|r| r["key"] == "g:ray_regeneration")
            .expect("g:ray_regeneration shown on AMD");
        assert_eq!(ffx_rr_row["title"], "FSR Ray Regeneration");
        assert_eq!(ffx_rr_row["sdk"]["kind"], "fidelityfx");
        assert_eq!(ffx_rr_row["sdk"]["dll"], "amd_fidelityfx_denoiser_dx12.dll");
        assert!(
            !upscaling_rows.iter().any(|r| r["key"] == "g:ray_reconstruction"),
            "g:ray_reconstruction hidden on AMD by default"
        );

        // On NVIDIA RTX, Upscaling & frames shows DLSS Ray Reconstruction (with DLSS 4 Transformer description)
        // linked to DLSS 4 and hides FSR Ray Regeneration.
        let mut nv_hw = crate::hw::tests::owner_pc();
        nv_hw.gpus = vec![crate::hw::tests::gpu(
            0,
            "NVIDIA GeForce RTX 4080",
            crate::hw::VENDOR_NVIDIA,
            0x2704,
            16.0,
            Some(0),
        )];
        nv_hw.selected_gpu = crate::hw::select_gpu(&nv_hw.gpus);
        let nv_user = UserSettings {
            game_data_dir: Some(root.join("nv-data")),
            game_cache_dir: Some(root.join("nv-cache")),
            ..Default::default()
        };
        let mut nv_c = Core::for_test(nv_hw, nv_user, &appdata);
        // (The first view reads the settings file, and drops what was chosen before it.)
        let _ = view(&mut nv_c);
        assert!(!item_shown(&nv_c, G("ray_reconstruction")), "FSR was written while there was no DLSS");
        nv_c.game_page.set_pending("upscaler", "dlss");
        let nv_v = view(&mut nv_c);
        nv_c.game_page.revert();
        let nv_rows = nv_v["categories"][1]["main"].as_array().unwrap();
        let dlss_rr_row = nv_rows
            .iter()
            .find(|r| r["key"] == "g:ray_reconstruction")
            .expect("g:ray_reconstruction shown on NVIDIA");
        assert_eq!(dlss_rr_row["title"], "DLSS Ray Reconstruction");

        // A DLSS model's row comes and goes with what it is for, unsaved changes counted.
        let dlss_dir = root.join("nv-dlss");
        std::fs::create_dir_all(&dlss_dir).unwrap();
        for dll in [crate::settings::DLSS_DLL, crate::settings::DLSS_RR_DLL] {
            std::fs::write(dlss_dir.join(dll), b"dll").unwrap();
        }
        let models = |c: &Core| ["dlss_model", "rr_model"].map(|k| item_shown(c, G(k)));
        assert_eq!(models(&nv_c), [false, false], "no DLSS folder");
        nv_c.d.facts.paths.dlss_dir = Some(dlss_dir);
        assert_eq!(models(&nv_c), [false, false], "FSR was written while there was no DLSS");
        nv_c.game_page.set_pending("upscaler", "default");
        assert_eq!(models(&nv_c), [true, false], "Auto is DLSS");
        nv_c.game_page.set_pending("ray_reconstruction", "on");
        assert_eq!(models(&nv_c), [true, true]);
        nv_c.game_page.set_pending("upscaler", "fsr");
        assert_eq!(models(&nv_c), [false, false]);
        nv_c.game_page.revert();

        // The bounced light fix is a plain On/Off: it starts where the card's default is, and
        // turning it off warns only on a card known to need it.
        nv_c.game_page.device = 0x2208; // RTX 3080 Ti
        let row = game_row(&nv_c, "bounced_light_fix", None).unwrap();
        let shown: Vec<&str> = row["control"]["options"].as_array().unwrap().iter().filter_map(|o| o["v"].as_str()).collect();
        assert_eq!(shown, ["off", "on"]);
        assert_eq!(row["control"]["value"], "on");
        assert!(row["warn"].is_null());
        nv_c.game_page.set_pending("bounced_light_fix", "off");
        let row = game_row(&nv_c, "bounced_light_fix", None).unwrap();
        assert_eq!(row["control"]["value"], "off");
        assert!(row["warn"].as_str().is_some_and(|w| w.contains("known to need this fix")));
        nv_c.game_page.revert();
        nv_c.game_page.device = 0x2204; // RTX 3090
        let row = game_row(&nv_c, "bounced_light_fix", None).unwrap();
        assert_eq!(row["control"]["value"], "off");
        assert!(row["warn"].is_null());
        assert!(
            dlss_rr_row["help"]
                .as_str()
                .is_some_and(|h| h.contains("DLSS 4 Transformer Ray Reconstruction"))
        );
        assert_eq!(dlss_rr_row["sdk"]["kind"], "dlss");
        assert_eq!(dlss_rr_row["sdk"]["dll"], "nvngx_dlssd.dll");
        assert!(
            !nv_rows.iter().any(|r| r["key"] == "g:ray_regeneration"),
            "g:ray_regeneration hidden on NVIDIA by default"
        );

        // The frame generation unlock: first on a card that needs its download, else where it was.
        let place = |c: &mut Core, list: &str| {
            let rows = view(c)["categories"][1][list].clone();
            rows.as_array().unwrap().iter().position(|r| r["key"] == "s:mfg_unlocker")
        };
        let offered = |c: &mut Core| {
            let bundles = view(c)["sdk_downloads"]["bundles"].clone();
            bundles.as_array().unwrap().iter().any(|b| b["kind"] == crate::sdk_install::FG_ID)
        };
        assert_eq!(place(&mut nv_c, "main"), None);
        assert!(place(&mut nv_c, "more").is_some());
        assert!(!offered(&mut nv_c));
        nv_c.hw.gpus[0].name = "NVIDIA GeForce RTX 3080 Ti".into();
        nv_c.hw.gpus[0].family = crate::hw::gpu_family(crate::hw::VENDOR_NVIDIA, 0x2208, "NVIDIA GeForce RTX 3080 Ti");
        assert_eq!(place(&mut nv_c, "main"), Some(0));
        assert_eq!(place(&mut nv_c, "more"), None);
        assert!(offered(&mut nv_c));
        assert_eq!((place(&mut c, "main"), place(&mut c, "more"), offered(&mut c)), (None, None, false), "AMD");

        // Enabling `o:all_cards` makes DLSS relevant in `settings_view`.
        set(&mut c, "o:all_cards", "true").unwrap();
        let v2 = view(&mut c);
        assert_eq!(
            v2["sdk_downloads"]["bundles"]
                .as_array()
                .unwrap()
                .iter()
                .find(|b| b["kind"] == "dlss")
                .unwrap()["relevant"],
            true
        );

        // `sdk:cancel` is a valid no-op when idle; unknown sdk keys/bundles return errors.
        set(&mut c, "sdk:cancel", "").unwrap();
        assert!(set(&mut c, "sdk:install", "unknown-sdk").is_err());
        assert!(set(&mut c, "sdk:install", crate::sdk_install::FG_ID).is_err(), "not on AMD");
        assert!(set(&mut c, "sdk:bogus", "").is_err());

        let _ = std::fs::remove_dir_all(&root);
    }
}
