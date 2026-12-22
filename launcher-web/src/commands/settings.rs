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

static CATEGORIES: [Category; 8] = [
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
            G("upscaler_sharpening"),
            G("ray_reconstruction"),
            S("mip_bias"),
            G("frame_generation"),
            G("frame_generator"),
            G("antilag2"),
            G("reflex"),
        ],
        more: &[
            G("taa"),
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
        main: &[L(Own::Console), S("console"), G("texture_detail")],
        more: &[],
    },
    Category {
        name: "Performance",
        icon: "gauge",
        about: "Memory budgets and the checks at the start.",
        main: &[L(Own::StreamBudget), S("stream_budget"), S("card_budget"), S("advisor")],
        more: &[],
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

fn item_shown(c: &Core, item: Item) -> bool {
    let fixed = crate::gamepage::Fixed {
        env: &c.d.plan.env,
        args: &c.d.plan.args,
    };
    match item {
        G(k) => c.game_page.game_visible(k) && !GamePage::game_overridden(k, &fixed),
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
    let (main, more) = category_items(i);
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
    let control = if use_slider {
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
    }))
}

/// A start option's row, as `GamePage::start_row` decides it.
fn start_row(c: &Core, k: &str) -> Option<Value> {
    let o = start_option(k)?;
    let gp = &c.game_page;
    let shown = gp.start_now(o);
    let use_slider = o.key == "see";
    let total: usize = o.values.iter().map(|(_, n)| n.len()).sum();
    let use_pills = !use_slider && o.values.len() <= 4 && total <= 34;
    let control = if use_slider {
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
        "rec": null,
    }))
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
fn own_row(c: &Core, o: Own) -> Value {
    let u = &c.user;
    let d = UserSettings::default();
    let picks = || vec![opt("game", "Game menu"), opt("on", "On"), opt("off", "Off")];
    let (control, rec) = match o {
        Own::Console => (
            json!({"type": "seg", "options": [opt("auto", "Auto"), opt("series-x", "Series X"), opt("series-s", "Series S")], "value": super::play::console_word(u.console)}),
            (u.console != d.console).then(|| json!({"label": "Auto", "value": "auto"})),
        ),
        Own::FrameRate => (
            json!({"type": "select", "options": crate::settings::FRAME_RATES.iter().map(|&r| opt(r.to_string(), match r { 0 => "Game menu (F10)".to_owned(), 60 => "60 fps (recommended)".to_owned(), n => format!("{n} fps") })).collect::<Vec<_>>(), "value": u.frame_rate.to_string()}),
            (u.frame_rate != 60).then(|| json!({"label": "60 fps", "value": "60"})),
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

fn row(c: &Core, item: Item, rec: &[(&'static str, &'static str)]) -> Option<Value> {
    if !item_shown(c, item) {
        return None;
    }
    match item {
        G(k) => game_row(c, k, rec.iter().find(|(x, _)| *x == k).map(|(_, v)| *v)),
        S(k) => start_row(c, k),
        L(o) => Some(own_row(c, o)),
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

pub fn view(c: &mut Core) -> Value {
    let data = c.data_dir();
    c.game_page.refresh(&data);
    let rec_p = c.recommended_profile();
    let rec = c.profile_values(rec_p);
    let differ = |c: &mut Core, p: Profile| {
        c.profile_values(p)
            .into_iter()
            .filter(|(k, v)| c.game_page.current(&data, k) != v.to_ascii_lowercase())
            .count()
    };
    let dq = differ(c, Profile::Quality);
    let dp = differ(c, Profile::Performance);
    let dpro = differ(c, Profile::Ps5Pro);
    let matching = if dpro == 0 && c.user.console == ConsoleChoice::SeriesX {
        Some(Profile::Ps5Pro)
    } else if dq == 0 {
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
            let (main, more) = category_items(i);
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
            })
        })
        .collect();
    let total: usize = (0..CATEGORIES.len()).map(|i| category_changes(c, i)).sum();
    json!({
        "dirty": c.game_page.dirty(),
        "running": c.running(),
        "profiles": {
            "recommended": rec_p.name(),
            "matching": matching.map(Profile::name),
            "base": base.name(),
            "differ": match base {
                Profile::Quality => dq,
                Profile::Performance => dp,
                Profile::Ps5Pro => dpro,
            },
            "items": [
                {"name": "Quality", "desc": "The best picture with a good frame rate: Ultra Quality upscaling, light sharpening, no frame generation."},
                {"name": "Performance", "desc": "More frames per second: upscaling quality by your card and screen, console and memory on auto, 60 fps."},
                {"name": "PS5 Pro", "desc": "High visual preset on the Series X 6,236 MiB texture pool: ultra RT structures, distant RT shadows, long shadows; keeps HDR/display."},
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
        let (main, more) = category_items(i);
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
        _ => return Err("bad key".into()),
    }
    Ok(())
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
        let p = Profile::parse(&name).ok_or("unknown profile")?;
        c.apply_profile(p);
        c.persist();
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
    fn ps5_pro_profile_name_and_parse() {
        assert_eq!(Profile::parse("PS5 Pro"), Some(Profile::Ps5Pro));
        assert_eq!(Profile::Ps5Pro.name(), "PS5 Pro");
    }
}
