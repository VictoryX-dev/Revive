//! The settings menu's new look, laid out as Darner's F1 menu and styled as
//! ReVIve's launcher ("liquid glass"): the whole picture on a see-through
//! slate ground (Nordic Slate & Cherry), the emblem and the tabs along the top, the rows
//! of the tab on a glass card on the left and what the row picked does on
//! one on the right. The rows, their values and what changing them does are
//! the menu's (`super::menu`); this file says which tab and section a row is
//! in and how it all looks.
//!
//! Painted on the processor with GDI (Segoe UI) into a
//! picture the size of the output only when something changes, and blended
//! over the game by each pixel's alpha (`vx_gpu::overlay`): the
//! background 20% see-through, the text and the controls solid. The layout
//! is that of a 1920 x 1080 reference, scaled and kept in a 16:9 area in
//! the middle. M switches to the classic panel; if the picture cannot be
//! painted the classic panel is shown instead.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;

use vx_game::settings::{Page, When};

use crate::modules::gameinput::mouse;

use super::State;
pub(super) mod pause;
use super::menu::{self, BACK, CONFIRM, DOWN, LEFT, NEXT_PAGE, PREV_PAGE, RESET, RESET_ALL, RIGHT, UP};

/// Where the cursor is in the new look.
#[derive(Default)]
pub(super) struct Place {
    tab: usize,
    /// Per tab: the row picked (an index into the tab's rows).
    row: Vec<usize>,
    /// Asking whether to reset the tab's options to their defaults.
    ask_reset: bool,
    /// Choosing a value of the row from its list (Enter opened it): the
    /// value the cursor is on.
    pub(super) choosing: Option<usize>,
    /// The last input came from a pad: its buttons are shown at the foot.
    pub(super) pad: bool,
}

/// A row of a tab: an option (an index into the state's) or the menu's style.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Item {
    Opt(usize),
    Style,
    Console,
    See,
    /// The size of the new look's text.
    Text,
    /// NVIDIA's shader heap.
    Heap,
    /// One of `super::extra::STARTS`.
    Start(usize),
    /// Writes every F10 setting to a shareable `.ini` (`super::share`).
    Export,
    /// Reads such a file, chosen in a dialog, and applies it.
    Import,
    /// Starts the game again (two presses).
    Restart,
    /// Keyboard driving (takes effect after a restart).
    KeyboardDriving,
}

struct Section {
    title: &'static str,
    items: Vec<Item>,
}

struct Tab {
    name: &'static str,
    sections: Vec<Section>,
}

/// The tested options' places: tab, then its sections and their keys. A
/// key that is not an option is passed over; `*style` is the menu's style.
const LAYOUT: &[(&str, &[(&str, &[&str])])] = &[
    (
        "look.tab.display",
        &[
            ("look.section.output", &["*console", "+display_mode", "resolution", "frame_rate", "sync_interval"]),
            ("look.section.image", &["gamma", "exposure"]),
            ("look.section.language", &["language"]),
            ("look.section.output", &["+stretch"]),
            ("look.section.menu", &["*style", "*see", "*text", "*export", "*import", "*restart"]),
        ],
    ),
    (
        "look.tab.controls",
        &[
            ("look.section.mouse", &["+sensitivity", "+invert_y", "+wheel_invert"]),
            ("look.section.camera", &["first_person", "+vehicle_auto_center"]),
            ("look.section.vehicle", &["*keyboard_driving"]),
            ("look.section.pad", &["+controls", "+prompts", "+ds_speaker_volume", "+ds_triggers", "+ds_trigger_strength", "+ds_lightbar", "+ds_haptics", "+haptics_gain"]),
        ],
    ),
    (
        "look.tab.hud",
        &[
            ("look.section.indicators", &["+advisor"]),
            (
                "look.section.hud",
                &["+panel_shown", "+perf_overlay", "+hud_preset", "+hud_layout", "+hud_anchor", "+hud_offset_x", "+hud_offset_y", "+hud_scale"],
            ),
            (
                "look.section.hud_look",
                &["+hud_theme", "+hud_accent", "+hud_opacity", "+hud_radius", "+hud_accent_bar", "+hud_header", "+hud_colors", "+hud_fps_target", "+hud_refresh"],
            ),
        ],
    ),
    (
        "look.tab.memory",
        &[("look.section.memory", &["+stream_budget", "+card_budget", "*heap", "nvapi_cvv"])],
    ),
    (
        "look.tab.upscaling",
        &[
            ("look.section.upscaler", &["upscaler", "scaling_mode", "upscaler_mode", "dlss_model", "upscaler_sharpening", "ray_reconstruction", "rr_model", "ray_regeneration", "+mip_bias", "+fsr_version"]),
            ("look.section.detail", &["taa", "+native_taa", "texture_detail", "heat_mirage", "bounced_light_fix", "+mesh_count", "+graphics_preset"]),
        ],
    ),
    (
        "look.tab.frames",
        &[
            ("look.section.generation", &["frame_generation", "frame_generator", "+fg_backend", "+xefg_queue"]),
            ("look.section.compat", &["+mfg_unlocker"]),
            ("look.section.latency", &["reflex", "antilag2"]),
            ("look.section.blur", &["motion_blur", "motion_blur_limit", "motion_blur_scale"]),
        ],
    ),
];

/// The untested options' tabs, by their keys.
const UNTESTED_TABS: [&str; 4] = ["look.tab.quality", "look.tab.shadows", "look.tab.textures", "look.tab.water"];

fn untested_tab(key: &str) -> usize {
    if key.contains("shadow") || key.starts_with("rt_") {
        1
    } else if key.starts_with("water") || key.starts_with("volumetrics") {
        3
    } else if key.starts_with("tex_")
        || key.contains("lod")
        || key.contains("texture")
        || key.contains("mip")
        || key.contains("cull")
        || key.contains("decoration")
        || key == "object_detail_distance"
    {
        2
    } else {
        0
    }
}

/// The tabs with the options there are, every option in one of them.
fn tabs(s: &State) -> Vec<Tab> {
    let find = |key: &str| s.opts.iter().position(|o| o.def.key == key);
    let mut placed = vec![false; s.opts.len()];
    let mut tabs: Vec<Tab> = LAYOUT
        .iter()
        .map(|(name, sections)| Tab {
            name,
            sections: sections
                .iter()
                .map(|(title, keys)| Section {
                    title,
                    items: keys
                        .iter()
                        .filter_map(|&k| {
                            if k == "*style" {
                                return Some(Item::Style);
                            }
                            if k == "*see" {
                                return Some(Item::See);
                            }
                            if k == "*text" {
                                return Some(Item::Text);
                            }
                            if k == "*heap" {
                                return Some(Item::Heap);
                            }
                            if k == "*restart" {
                                return Some(Item::Restart);
                            }
                            if k == "*export" {
                                return Some(Item::Export);
                            }
                            if k == "*import" {
                                return Some(Item::Import);
                            }
                            if k == "*keyboard_driving" {
                                return Some(Item::KeyboardDriving);
                            }
                            if let Some(key) = k.strip_prefix('+') {
                                return super::extra::start(key).map(Item::Start);
                            }
                            if k == "*console" {
                                return Some(Item::Console);
                            }
                            let o = find(k).filter(|&o| s.opts[o].def.page == Page::Picture)?;
                            placed[o] = true;
                            super::shown(s.opts[o].def).then_some(Item::Opt(o))
                        })
                        .collect(),
                })
                .collect(),
        })
        .collect();
    // Tested options this layout does not name: under "Other" in the first tab.
    let other: Vec<Item> = (0..s.opts.len())
        .filter(|&o| !placed[o] && s.opts[o].def.page == Page::Picture)
        .map(Item::Opt)
        .collect();
    tabs[0].sections.push(Section { title: "look.section.other", items: other });
    let mut untested: Vec<Vec<Item>> = vec![Vec::new(); UNTESTED_TABS.len()];
    for (o, opt) in s.opts.iter().enumerate() {
        if opt.def.page == Page::Untested {
            untested[untested_tab(opt.def.key)].push(Item::Opt(o));
        }
    }
    for (name, items) in UNTESTED_TABS.iter().zip(untested) {
        tabs.push(Tab { name, sections: vec![Section { title: "look.section.untested", items }] });
    }
    for t in &mut tabs {
        t.sections.retain(|s| !s.items.is_empty());
    }
    tabs.retain(|t| !t.sections.is_empty());
    tabs
}

fn rows(tab: &Tab) -> Vec<Item> {
    tab.sections.iter().flat_map(|s| s.items.iter().copied()).collect()
}

fn t(key: &str) -> &str {
    vx_core::i18n::text(key)
}

/// The new look's share of a press: `act`, the actions pressed or repeating.
/// How many values a row has and the index of the one it has, in the order
/// the help lists them; none for a row whose value is not chosen here.
fn values_of(s: &State, item: &Item) -> Option<(usize, usize)> {
    match *item {
        Item::Opt(o) if s.opts[o].env.is_none() => Some((s.opts[o].def.choices.len() + 1, menu::index(s.opts[o].wanted))),
        Item::Style => Some((2, usize::from(menu::classic(s)))),
        Item::Text => Some((TEXTS.len(), TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(0))),
        Item::Heap => {
            let now = super::extra::asked().or(super::extra::heap().flatten());
            Some((super::extra::HEAPS.len(), super::extra::HEAPS.iter().position(|&mb| Some(mb) == now).unwrap_or(0)))
        }
        Item::Start(i) if !super::extra::fixed(i) => Some((super::extra::STARTS[i].values.len(), super::extra::current(s, i))),
        Item::See => Some((menu::SEES.len(), menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(0))),
        Item::Console if !menu::console_fixed() => Some((2, usize::from(menu::series_s(s)))),
        Item::KeyboardDriving => Some((2, usize::from(mouse::keyboard_driving_wanted()))),
        _ => None,
    }
}

/// The row given its value `to`, an index as [`values_of`] counts.
fn set_to(s: &mut State, item: Item, to: usize) {
    match item {
        Item::Opt(o) => {
            if menu::index(s.opts[o].wanted) != to {
                menu::change(s, o, menu::pick(to));
            }
        }
        Item::Style => {
            if (to == 1) != menu::classic(s) {
                menu::switch_style(s);
            }
        }
        Item::Text => menu::set_value(s, "text", (to != 0).then_some(TEXTS[to].0)),
        Item::Heap => {
            let mb = super::extra::HEAPS[to];
            let now = super::extra::asked().or(super::extra::heap().flatten());
            if Some(mb) != now && !super::extra::set_heap(mb) {
                s.menu.note = Some(t("look.heap.refused").to_owned());
            }
        }
        Item::Start(i) => {
            if super::extra::current(s, i) != to {
                super::extra::set(s, i, to);
            }
        }
        Item::See => menu::set_see(s, menu::SEES[to]),
        Item::Console => {
            if (to == 1) != menu::series_s(s) {
                menu::switch_console(s);
            }
        }
        Item::KeyboardDriving => menu::set_keyboard_driving(s, to != 0),
        Item::Restart | Item::Export | Item::Import => {}
    }
}

/// The new look's share of a press: `act`, the actions pressed or repeating.
pub(super) fn act_on(s: &mut State, act: u32) {
    let tabs = tabs(s);
    let n = tabs.len();
    s.menu.look.row.resize(n, 0);
    s.menu.look.tab = s.menu.look.tab.min(n - 1);
    let tab = s.menu.look.tab;
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row[tab].min(list.len().saturating_sub(1));
    let armed = s.menu.note.as_deref() == Some(t("look.restart.again"));
    s.menu.note = None;
    // Reset the tab? Yes or no, nothing else.
    if s.menu.look.ask_reset {
        if act & CONFIRM != 0 {
            for item in &list {
                if let Item::Opt(o) = *item
                    && s.opts[o].env.is_none()
                {
                    menu::change(s, o, None);
                }
            }
            s.menu.look.ask_reset = false;
        } else if act & BACK != 0 {
            s.menu.look.ask_reset = false;
        }
        return;
    }
    // Choosing from the row's list: up and down move, Enter takes, back leaves.
    if let Some(k) = s.menu.look.choosing {
        let Some((n, _)) = list.get(at).and_then(|i| values_of(s, i)) else {
            s.menu.look.choosing = None;
            return;
        };
        let volume = matches!(list[at], Item::Start(i) if i == super::extra::speaker_row());
        if act & UP != 0 {
            s.menu.look.choosing = Some(if volume { k.saturating_sub(1) } else { (k + n - 1) % n });
        } else if act & DOWN != 0 {
            s.menu.look.choosing = Some(if volume { (k + 1).min(n - 1) } else { (k + 1) % n });
        } else if act & CONFIRM != 0 {
            s.menu.look.choosing = None;
            set_to(s, list[at], k);
        } else if act & BACK != 0 {
            s.menu.look.choosing = None;
        }
        return;
    }
    if act & UP != 0 {
        s.menu.look.row[tab] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.look.row[tab] = (at + 1) % list.len();
    } else if act & PREV_PAGE != 0 {
        s.menu.look.tab = (tab + n - 1) % n;
    } else if act & NEXT_PAGE != 0 {
        s.menu.look.tab = (tab + 1) % n;
    } else if act & RESET_ALL != 0 {
        s.menu.look.ask_reset = true;
    } else if act & CONFIRM != 0
        && let Some((n, now)) = list.get(at).and_then(|i| values_of(s, i))
        && n > 2
    {
        s.menu.look.choosing = Some(now);
    } else if act & (LEFT | RIGHT | CONFIRM | RESET) != 0 {
        let back = act & LEFT != 0;
        match list.get(at) {
            Some(Item::Export) => {
                if act & CONFIRM != 0 {
                    s.menu.note = Some(super::share::export(s));
                }
            }
            Some(Item::Import) => {
                if act & CONFIRM != 0 {
                    s.menu.note = Some(super::share::start_import(s));
                }
            }
            Some(Item::Restart) => {
                if act & CONFIRM != 0 {
                    if !armed {
                        s.menu.note = Some(t("look.restart.again").to_owned());
                    } else if !super::extra::restart() {
                        s.menu.note = Some(t("look.restart.failed").to_owned());
                    }
                }
            }
            Some(Item::Style) => {
                if act & RESET == 0 || menu::classic(s) {
                    menu::switch_style(s);
                }
            }
            Some(Item::Text) => {
                let now = TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(0);
                let n = TEXTS.len();
                let to = if act & RESET != 0 { 0 } else if back { (now + n - 1) % n } else { (now + 1) % n };
                menu::set_value(s, "text", (to != 0).then_some(TEXTS[to].0));
            }
            Some(Item::Heap) => {
                if act & RESET == 0 {
                    let now = super::extra::asked().or(super::extra::heap().flatten());
                    let to = match now {
                        Some(1024) if !back => 2048,
                        Some(2048) if back => 1024,
                        Some(mb @ (1024 | 2048)) => mb,
                        _ => if back { 2048 } else { 1024 },
                    };
                    if Some(to) != now && !super::extra::set_heap(to) {
                        s.menu.note = Some(t("look.heap.refused").to_owned());
                    }
                }
            }
            Some(&Item::Start(i)) if super::extra::STARTS[i].key == "graphics_preset" => {
                if act & CONFIRM != 0 {
                    super::extra::toggle_performance_preset(s);
                } else if act & RIGHT != 0 {
                    super::extra::apply_performance_preset(s);
                } else if act & (RESET | LEFT) != 0 {
                    super::extra::restore_performance_preset(s);
                }
            }
            Some(&Item::Start(i)) if super::extra::fixed(i) => {
                s.menu.note = Some(t("look.start.fixed").to_owned());
            }
            Some(&Item::Start(i)) => {
                let n = super::extra::STARTS[i].values.len();
                let now = super::extra::current(s, i);
                let to = if act & RESET != 0 {
                    super::extra::default_index(i)
                } else if i == super::extra::speaker_row() {
                    super::extra::speaker_step(now, back, crate::modules::gameinput::dualsense_speaker_volume())
                } else if back { (now + n - 1) % n } else { (now + 1) % n };
                super::extra::set(s, i, to);
            }
            Some(Item::See) => {
                let now = menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(2);
                let count = menu::SEES.len();
                let to = if act & RESET != 0 {
                    menu::SEE_DEFAULT
                } else {
                    menu::SEES[if back { (now + count - 1) % count } else { (now + 1) % count }]
                };
                menu::set_see(s, to);
            }
            Some(Item::Console) if menu::console_fixed() => {
                s.menu.note = Some(t("look.console.cli").to_owned());
            }
            Some(Item::Console) => {
                if act & RESET == 0 || menu::series_s(s) {
                    menu::switch_console(s);
                }
            }
            Some(Item::KeyboardDriving) => {
                let now = usize::from(mouse::keyboard_driving_wanted());
                let to = if act & RESET != 0 { 0 } else { 1 - now };
                if to != now {
                    menu::set_keyboard_driving(s, to != 0);
                }
            }
            Some(&Item::Opt(o)) => match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
                Some(var) => s.menu.note = Some(vx_core::i18n::format("menu.note.fixed_by_env", &[&var])),
                None if act & RESET != 0 => menu::change(s, o, None),
                None => {
                    let count = s.opts[o].def.choices.len() + 1;
                    let now = menu::index(s.opts[o].wanted);
                    let next = if back { (now + count - 1) % count } else { (now + 1) % count };
                    menu::change(s, o, menu::pick(next));
                }
            },
            None => {}
        }
    } else if act & BACK != 0 {
        menu::leave_section(s);
    }
}

/// A row's control at the right of the list.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Control {
    /// Off or on, as a switch.
    Switch(bool),
    /// One of a list: the value, its place ("2 / 5") and both arrows.
    Choice,
}

/// A line of the list as it is laid out.
#[derive(Clone)]
enum Line {
    Heading(String),
    Row { label: String, value: String, values: Vec<String>, control: Control, dim: bool, pending: bool },
}

/// What the picture shows, read from the state under its lock, so that the
/// painting (at the present) needs nothing of it.
#[derive(Clone)]
struct View {
    chinese: bool,
    title: String,
    tabs: Vec<String>,
    tab: usize,
    lines: Vec<Line>,
    picked: usize,
    help_title: String,
    help_text: String,
    options: Vec<(String, bool)>,
    /// The option the cursor is on while a value is chosen from the list.
    pub(super) choosing: Option<usize>,
    notes: Vec<String>,
    foot_note: Option<String>,
    pad: bool,
    ask_reset: bool,
    see: u8,
    /// The text's own scale (letters and button prompts, not the layout).
    text: f32,
    words: Words,
}

/// The look's own words in the language shown.
#[derive(Clone)]
struct Words {
    options: String,
    buttons: [(String, char); 5],
    reset_title: String,
    reset_text: String,
    yes: String,
    no: String,
}

fn upper(text: &str, chinese: bool) -> String {
    if chinese { text.to_owned() } else { text.to_uppercase() }
}

/// The sizes of the new look's text: kept value, message key, scale (as Darner's).
const TEXTS: [(&str, &str, f32); 4] =
    [("small", "look.text.small", 1.0), ("medium", "look.text.medium", 1.12), ("large", "look.text.large", 1.25), ("xlarge", "look.text.xlarge", 1.4)];

fn text_size(s: &State) -> (&'static str, &'static str, f32) {
    let kept = menu::value(s, "text");
    TEXTS.iter().copied().find(|t| Some(t.0) == kept.as_deref()).unwrap_or(TEXTS[0])
}

/// The text size kept in the menu's file, by its name (`small` when none).
pub(super) fn text_name(s: &State) -> &'static str {
    text_size(s).0
}

/// The names of the text sizes, the default first.
pub(super) fn text_names() -> Vec<&'static str> {
    TEXTS.iter().map(|t| t.0).collect()
}

fn heap_name(mb: Option<u32>) -> String {
    match mb {
        Some(mb) => format!("{mb} MiB"),
        None => format!("512 MiB ({})", t("look.heap.driver_default")),
    }
}

fn console_name(series_s: bool) -> &'static str {
    if series_s { "Xbox Series S" } else { "Xbox Series X" }
}

fn view(s: &State) -> View {
    let chinese = vx_core::i18n::language().starts_with("zh");
    let tabs = tabs(s);
    let tab = s.menu.look.tab.min(tabs.len() - 1);
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row.get(tab).copied().unwrap_or(0).min(list.len().saturating_sub(1));
    let style_words = [t("look.menu_style.new").to_owned(), t("look.menu_style.classic").to_owned()];
    let console_words = [console_name(false).to_owned(), console_name(true).to_owned()];
    let mut lines = Vec::new();
    let mut picked = 0;
    let mut n = 0;
    let mut pending_any = false;
    for section in &tabs[tab].sections {
        lines.push(Line::Heading(upper(t(section.title), chinese)));
        for item in &section.items {
            if n == at {
                picked = lines.len();
            }
            n += 1;
            lines.push(match *item {
                Item::Style => Line::Row {
                    label: t("look.menu_style.label").to_owned(),
                    value: style_words[usize::from(menu::classic(s))].clone(),
                    values: style_words.to_vec(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Export => Line::Row {
                    label: t("look.share.export.label").to_owned(),
                    value: t("look.share.export.value").to_owned(),
                    values: vec![t("look.share.export.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Import => Line::Row {
                    label: t("look.share.import.label").to_owned(),
                    value: t("look.share.import.value").to_owned(),
                    values: vec![t("look.share.import.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Restart => Line::Row {
                    label: t("look.restart.label").to_owned(),
                    value: t("look.restart.value").to_owned(),
                    values: vec![t("look.restart.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::KeyboardDriving => {
                    let on = mouse::keyboard_driving_wanted();
                    let pending = on != crate::vehicle::keyboard_driving();
                    pending_any |= pending;
                    Line::Row {
                        label: t("controls.keyboard_driving.label").to_owned(),
                        value: t(if on { "menu.choice.on" } else { "menu.choice.off" }).to_owned(),
                        values: vec![t("menu.choice.off").to_owned(), t("menu.choice.on").to_owned()],
                        control: Control::Switch(on),
                        dim: false,
                        pending,
                    }
                }
                Item::Text => Line::Row {
                    label: t("look.text.label").to_owned(),
                    value: t(text_size(s).1).to_owned(),
                    values: TEXTS.iter().map(|x| t(x.1).to_owned()).collect(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Heap => {
                    let read = super::extra::heap();
                    let pending = super::extra::asked().is_some_and(|a| Some(Some(a)) != read);
                    pending_any |= pending;
                    let shown = super::extra::asked().map(Some).or(read);
                    Line::Row {
                        label: t("look.heap.label").to_owned(),
                        value: shown.map_or_else(|| t("look.heap.unknown").to_owned(), heap_name),
                        values: super::extra::HEAPS.iter().map(|&mb| heap_name(Some(mb))).collect(),
                        control: Control::Choice,
                        dim: read.is_none(),
                        pending,
                    }
                }
                Item::Start(i) => {
                    let o = &super::extra::STARTS[i];
                    let at = super::extra::current(s, i);
                    let fixed = super::extra::fixed(i);
                    let values: Vec<String> = o.values.iter().map(|v| super::extra::name(v.1).to_owned()).collect();
                    let off_on = o.values.len() == 2 && o.values.iter().all(|v| v.1.starts_with("menu.choice.o"));
                    Line::Row {
                        label: t(&format!("look.start.{}.label", o.key)).to_owned(),
                        value: values[at].clone(),
                        control: if off_on { Control::Switch(o.values[at].1 == "menu.choice.on") } else { Control::Choice },
                        values,
                        dim: fixed || (o.key == "ds_speaker_volume" && !crate::modules::gameinput::dualsense_speaker_available()),
                        pending: false,
                    }
                }
                Item::See => Line::Row {
                    label: t("look.see.label").to_owned(),
                    value: format!("{} %", menu::see(s)),
                    values: menu::SEES.iter().map(|v| format!("{v} %")).collect(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Console => {
                    let chosen = menu::series_s(s);
                    let running = crate::console::current() == crate::console::Console::SeriesS;
                    let pending = !menu::console_fixed() && chosen != running;
                    pending_any |= pending;
                    Line::Row {
                        label: t("look.console.label").to_owned(),
                        value: console_words[usize::from(chosen)].clone(),
                        values: console_words.to_vec(),
                        control: Control::Choice,
                        dim: menu::console_fixed(),
                        pending,
                    }
                }
                Item::Opt(o) => {
                    let opt = &s.opts[o];
                    let label = menu::setting_label(opt.def).to_owned();
                    match &opt.env {
                        Some((text, _)) => Line::Row {
                            label,
                            value: text.clone(),
                            values: vec![text.clone()],
                            control: Control::Choice,
                            dim: true,
                            pending: false,
                        },
                        None => {
                            let values: Vec<String> = std::iter::once(opt.display_text(None))
                                .chain((0..opt.def.choices.len()).map(|i| opt.display_text(Some(i))))
                                .collect();
                            let texts: Vec<&str> = opt.def.choices.iter().map(|c| c.text).collect();
                            let control = match opt.wanted {
                                Some(i) if texts == ["off", "on"] => Control::Switch(i == 1),
                                _ => Control::Choice,
                            };
                            let pending = opt.wanted != opt.running && matches!(opt.when(s.live), When::Start(_));
                            pending_any |= pending;
                            let values: Vec<String> = values.into_iter().enumerate().map(|(j, v)| with_size(s, opt, j.checked_sub(1), v)).collect();
                            let value = with_size(s, opt, opt.wanted, opt.display_text(opt.wanted));
                            Line::Row { label, value, values, control, dim: unused(s, opt), pending }
                        }
                    }
                }
            });
        }
    }
    let (help_title, help_text, options, mut notes) = match list.get(at) {
        Some(Item::Style) => (
            t("look.menu_style.label").to_owned(),
            t("look.menu_style.about").to_owned(),
            vec![(style_words[0].clone(), !menu::classic(s)), (style_words[1].clone(), menu::classic(s))],
            Vec::new(),
        ),
        Some(Item::Export) => (
            t("look.share.export.label").to_owned(),
            vx_core::i18n::format("look.share.export.about", &[&super::share::FILE_NAME]),
            Vec::new(),
            vec![t("look.share.effect").to_owned()],
        ),
        Some(Item::Import) => (
            t("look.share.import.label").to_owned(),
            t("look.share.import.about").to_owned(),
            Vec::new(),
            vec![t("look.share.effect").to_owned()],
        ),
        Some(Item::Restart) => (
            t("look.restart.label").to_owned(),
            t("look.restart.about").to_owned(),
            Vec::new(),
            Vec::new(),
        ),
        Some(Item::KeyboardDriving) => (
            t("controls.keyboard_driving.label").to_owned(),
            t("controls.about.keyboard_driving").to_owned(),
            vec![
                (t("menu.choice.off").to_owned(), !mouse::keyboard_driving_wanted()),
                (t("menu.choice.on").to_owned(), mouse::keyboard_driving_wanted()),
            ],
            Vec::new(),
        ),
        Some(Item::Text) => (
            t("look.text.label").to_owned(),
            t("look.text.about").to_owned(),
            TEXTS.iter().map(|x| (t(x.1).to_owned(), x.0 == text_size(s).0)).collect(),
            Vec::new(),
        ),
        Some(Item::Heap) => {
            let read = super::extra::heap();
            let mut notes = vec![t("look.heap.admin").to_owned()];
            if read.is_none() {
                notes.push(t("look.heap.unknown").to_owned());
            }
            if let Some(a) = super::extra::asked() {
                notes.push(format!("\t{}", vx_core::i18n::format("look.heap.asked", &[&heap_name(Some(a))])));
            }
            (
                t("look.heap.label").to_owned(),
                t("look.heap.about").to_owned(),
                super::extra::HEAPS.iter().map(|&mb| (heap_name(Some(mb)), read == Some(Some(mb)))).collect(),
                notes,
            )
        }
        Some(&Item::Start(i)) => {
            let o = &super::extra::STARTS[i];
            let at = super::extra::current(s, i);
            let mut notes = if matches!(
                o.key,
                "display_mode"
                    | "graphics_preset"
                    | "ds_trigger_strength"
                    | "ds_lightbar"
                    | "ds_speaker_volume"
                    | "haptics_gain"
            ) || o.key.starts_with("hud_")
                || o.key == "panel_shown"
                || (o.key == "ds_haptics" && crate::modules::gameinput::dualsense_haptics_live())
            {
                Vec::new()
            } else {
                vec![t("look.console.next").to_owned()]
            };
            if o.key == "ds_speaker_volume" && !crate::modules::gameinput::dualsense_speaker_available() {
                notes.push(t("look.start.ds_speaker_volume.inactive").to_owned());
            }
            if super::extra::fixed(i) {
                notes.push(vx_core::i18n::format("look.start.fixed_by", &[&o.first.unwrap_or("")]));
            }
            (
                t(&format!("look.start.{}.label", o.key)).to_owned(),
                t(&format!("look.start.{}.about", o.key)).to_owned(),
                o.values.iter().enumerate().map(|(j, v)| (super::extra::name(v.1).to_owned(), j == at)).collect(),
                notes,
            )
        }
        Some(Item::See) => (
            t("look.see.label").to_owned(),
            t("look.see.about").to_owned(),
            menu::SEES.iter().map(|&v| (format!("{v} %"), v == menu::see(s))).collect(),
            Vec::new(),
        ),
        Some(Item::Console) => {
            let chosen = menu::series_s(s);
            let running = crate::console::current() == crate::console::Console::SeriesS;
            let mut notes = vec![t("look.console.next").to_owned()];
            if menu::console_fixed() {
                notes.push(t("look.console.cli").to_owned());
            }
            notes.push(format!("\t{}", vx_core::i18n::format("menu.status.this_run", &[&console_name(running)])));
            (
                t("look.console.label").to_owned(),
                t("look.console.about").to_owned(),
                vec![(console_words[0].clone(), !chosen), (console_words[1].clone(), chosen)],
                notes,
            )
        }
        Some(&Item::Opt(o)) => {
            let opt = &s.opts[o];
            // The default named for whose it is: the game's or the layer's.
            let layer = opt.def.target.layer_default().is_some();
            let short = vx_core::i18n::text(if layer { "menu.value.default" } else { "menu.value.title" });
            let shown = opt.display_text(None);
            let whose = t(if layer { "look.default.layer_name" } else { "look.default.title_name" });
            // "Default (ReVIve): DLSS ...", the value known after a colon.
            let detail = shown.strip_prefix(short).map(str::trim).and_then(|d| d.strip_prefix('(')).and_then(|d| d.strip_suffix(')'));
            let default_text = match detail {
                Some(d) if !d.is_empty() => format!("{whose}: {d}"),
                _ => whose.to_owned(),
            };
            let mut options = vec![(with_size(s, opt, None, default_text), opt.wanted.is_none())];
            options.extend((0..opt.def.choices.len()).map(|i| (with_size(s, opt, Some(i), opt.display_text(Some(i))), opt.wanted == Some(i))));
            let mut notes = Vec::new();
            if matches!(opt.def.key, "scaling_mode" | "upscaler_mode") {
                let (w, h) = output_size(s);
                notes.push(vx_core::i18n::format("look.res.output", &[&format!("{w} × {h}")]));
                if unused(s, opt) {
                    notes.push(t(if opt.def.key == "scaling_mode" { "look.res.unused_upscaler" } else { "look.res.needs_upscaler" }).to_owned());
                }
            }
            match (&opt.env, opt.def.env) {
                (Some((text, _)), Some(var)) => notes.push(vx_core::i18n::format("menu.effect.env", &[&var, text])),
                _ => {
                    let when = opt.when(s.live);
                    let soon = matches!(when, When::Now | When::Reset);
                    let running = if opt.wanted != opt.running && !soon {
                        vx_core::i18n::format("menu.status.this_run", &[&opt.display_text(opt.running)])
                    } else {
                        super::ours_status(opt.def.target)
                    };
                    // A line after a tab: plain help under the pink note, in white.
                    notes.push(format!("{}\t{running}", super::file::when_localized(when)));
                }
            }
            if opt.env.is_none() {
                // What the first value, the default, is.
                let key = if opt.def.target.layer_default().is_some() { "look.default.layer" } else { "look.default.title" };
                notes.push(format!("	{}", t(key)));
            }
            if s.manager.is_none() && opt.def.target.in_block() {
                notes.push(t("menu.status.no_hooks").to_owned());
            }
            (menu::setting_label(opt.def).to_owned(), menu::setting_about(opt.def).to_owned(), options, notes)
        }
        None => (String::new(), String::new(), Vec::new(), Vec::new()),
    };
    if tabs[tab].sections.iter().any(|s| s.title == "look.section.untested") {
        notes.push(format!("\t{}", t("menu.page_about.untested")));
    }
    let foot_note = match &s.menu.note {
        Some(note) => Some(note.clone()),
        None if pending_any => Some(t("look.pending_restart").to_owned()),
        None => None,
    };
    View {
        chinese,
        title: t("look.title").to_owned(),
        tabs: tabs.iter().map(|t_| upper(t(t_.name), chinese)).collect(),
        tab,
        lines,
        picked,
        help_title: upper(&help_title, chinese),
        help_text,
        options,
        choosing: s.menu.look.choosing,
        notes,
        foot_note,
        pad: s.menu.look.pad,
        ask_reset: s.menu.look.ask_reset,
        see: menu::see(s),
        text: text_size(s).2,
        words: Words {
            options: t("look.options").to_owned(),
            buttons: [
                (upper(t("look.foot.reset_all"), chinese), 'Y'),
                (upper(t("look.foot.reset_default"), chinese), 'X'),
                (upper(t("look.foot.switch_tab"), chinese), 'T'),
                (upper(t("look.foot.select"), chinese), 'A'),
                (upper(t("look.foot.back"), chinese), 'B'),
            ],
            reset_title: upper(t("look.reset.title"), chinese),
            reset_text: t("look.reset.text").to_owned(),
            yes: upper(t("look.reset.yes"), chinese),
            no: upper(t("look.reset.no"), chinese),
        },
    }
}

fn opt_of<'a>(s: &'a State, key: &str) -> Option<&'a super::Opt> {
    s.opts.iter().find(|o| o.def.key == key)
}

/// The value an option has in the file (the environment's first), if any.
fn value_of(opt: &super::Opt) -> Option<f64> {
    match &opt.env {
        Some((_, v)) => Some(*v),
        None => opt.wanted.map(|i| opt.def.choices[i].value),
    }
}

/// The output size chosen (at the next start), else the console's default.
fn output_size(s: &State) -> (u32, u32) {
    match opt_of(s, "resolution").and_then(value_of) {
        Some(v) => vx_game::settings::size_of(v),
        None if crate::console::current() == crate::console::Console::SeriesS => (1920, 1080),
        None => (3840, 2160),
    }
}

/// Whether DLSS or FSR upscales (the default is the layer's DLSS or FSR).
fn upscaler_on(s: &State) -> bool {
    opt_of(s, "upscaler").and_then(value_of).is_none_or(|v| v != 0.0)
}

/// Whether the option does nothing as the others stand.
fn unused(s: &State, opt: &super::Opt) -> bool {
    match opt.def.key {
        "scaling_mode" => upscaler_on(s),
        "upscaler_mode" => !upscaler_on(s),
        _ => false,
    }
}

/// The render size of a value of the render scale or of the upscaler's mode,
/// after its name: "2/3 · 1280 × 720".
fn with_size(s: &State, opt: &super::Opt, pick: Option<usize>, text: String) -> String {
    let (w, h) = output_size(s);
    let size = match opt.def.key {
        "scaling_mode" => {
            let i = match pick {
                Some(i) => Some(i),
                None => opt.title.map(|v| v as usize),
            };
            i.and_then(|i| opt.def.choices.get(i)).and_then(|c| {
                let (a, b) = c.text.split_once('/')?;
                let (a, b): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
                Some(((w as f64 * a / b).round() as u32, (h as f64 * a / b).round() as u32))
            })
        }
        "upscaler_mode" => {
            let r = match &opt.env {
                Some((_, v)) => *v,
                None => pick.map_or(0.5, |i| opt.def.choices[i].value),
            };
            let side = |x: u32| (((x as f64 * r) / 16.0).round() as u32 * 16).max(16);
            Some((side(w), side(h)))
        }
        _ => None,
    };
    match size {
        Some((a, b)) => format!("{text} · {a} × {b}"),
        None => text,
    }
}

/// Shows the menu as it stands in the new look, from the next present on.
/// False if it cannot be (the caller shows the classic panel).
pub(super) fn show(s: &State) -> bool {
    if s.opts.is_empty() {
        return false;
    }
    let v = view(s);
    // A first painting here, small, tells whether GDI paints at all.
    if paint(&v, 320, 180).is_none() {
        return false;
    }
    vx_gpu::overlay::show_painted(Arc::new(move |w, h| paint(&v, w, h)));
    true
}

// ---------------------------------------------------------------- painting

type Rgb = (u8, u8, u8);

// ReVIve's look, the launcher's, in its Nordic Slate & Cherry palette: "liquid glass" on slate.
// A see-through slate ground (#10151D down to #0B0F14) with a faint muted-cherry light from its
// top right corner; the list and the help on glass cards (a little lighter than the ground, a
// faint sheen from their tops, a thin cool-mist edge brightest along the top, a soft slate
// shadow and a short cherry bar on the top edge at the left); the emblem and the title in
// spaced capitals; Segoe UI, light #F0F4FA text, secondary #B6C2D4 and muted #7E8DA3 for what is
// less; the tab shown underlined in cherry; the row picked a slate glass pill with a cherry bar
// at its left; switches as the launcher's two-part buttons, the part chosen light with slate
// letters (its call to action).
// These are ReVIve Red's; the launcher's other themes have their own (`vx_gpu::overlay::brand::skin`).
fn skin() -> &'static vx_gpu::overlay::brand::Skin {
    vx_gpu::overlay::brand::skin()
}
fn rgb([r, g, b]: [u8; 3]) -> Rgb {
    (r, g, b)
}
/// The ground's colour at its top and at its bottom.
fn ground_top() -> Rgb {
    rgb(skin().ground[0])
}
fn ground_bottom() -> Rgb {
    rgb(skin().ground[1])
}
/// The light from the ground's corners (the launcher's backdrop's: its muted cherry, #C41E34,
/// deep), at its strongest.
fn glow_colour() -> Rgb {
    rgb(skin().glow)
}
/// The primary text, and the cool mist the edges, lines and see-through fills are of.
fn white() -> Rgb {
    rgb(skin().text)
}
/// Text that is less: muted (captions, units, what is off), and secondary (the help's text).
fn dim_text() -> Rgb {
    rgb(skin().dim)
}
fn soft() -> Rgb {
    rgb(skin().soft)
}
/// Slate: letters on a light part, the shadows, the darkening under the reset question.
const INK: Rgb = (0x0B, 0x0F, 0x14);
/// The row picked: a slate glass pill, rgba(26, 34, 45, 0.72).
fn pill() -> Rgb {
    rgb(skin().pill)
}
/// The theme's accent: bars, the tab shown, the row picked.
fn accent() -> Rgb {
    rgb(skin().accent)
}
/// Warnings: the same red in every theme.
const WARN: Rgb = (BRAND[0], BRAND[1], BRAND[2]);
const BRAND: [u8; 3] = vx_gpu::overlay::brand::RED;
/// The emblem's height at the top left, in the 1080-line reference's pixels.
const EMBLEM_H: f32 = 38.0;
/// The glass cards in the reference's pixels: the list's and the help's.
const LIST_CARD: (f32, f32, f32, f32) = (15.0, 140.0, 1000.0, 935.0);
const HELP_CARD: (f32, f32, f32, f32) = (1150.0, 140.0, 1900.0, 935.0);

const BODY_FACE: &str = "Segoe UI";
/// Segoe UI's semibold (asked at its own weight, 600): titles, tabs, headings, buttons, figures.
const SEMI_FACE: &str = "Segoe UI Semibold";
const CHINESE_FACE: &str = "Microsoft YaHei UI";

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct GdiSize {
    cx: i32,
    cy: i32,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(
        hdc: *mut c_void,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, count: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, count: i32, size: *mut GdiSize) -> i32;
    fn GdiFlush() -> i32;
}

const TRANSPARENT: i32 = 1;
const ANTIALIASED_QUALITY: u32 = 4;
const DEFAULT_CHARSET: u32 = 1;

type Font = (&'static str, u32, i32);

/// A DIB section to paint on: shapes into its pixels, text with GDI as it
/// comes (GDI leaves the alpha byte of the pixels it touched at 0, which
/// [`Canvas::finish`] makes solid).
struct Canvas {
    dc: *mut c_void,
    bitmap: *mut c_void,
    old: *mut c_void,
    bits: *mut u8,
    w: i32,
    h: i32,
    fonts: HashMap<Font, *mut c_void>,
    chinese: bool,
}

impl Canvas {
    fn new(w: u32, h: u32, chinese: bool) -> Option<Canvas> {
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: size_of::<BitmapInfoHeader>() as u32,
                width: w as i32,
                height: -(h as i32),
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_pels_per_meter: 0,
                y_pels_per_meter: 0,
                clr_used: 0,
                clr_important: 0,
            },
            colors: [0],
        };
        // SAFETY: a DC and a DIB section of our own, released in `drop`.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT);
            Some(Canvas { dc, bitmap, old, bits: bits.cast(), w: w as i32, h: h as i32, fonts: HashMap::new(), chinese })
        }
    }

    fn px(&mut self) -> &mut [u8] {
        // SAFETY: the DIB section's pixels, 4 bytes each, ours while the canvas lives; GDI's
        // drawing so far is finished first.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize)
        }
    }

    fn font(&mut self, (face, px, weight): Font) -> *mut c_void {
        let face = if self.chinese { CHINESE_FACE } else { face };
        *self.fonts.entry((face, px, weight)).or_insert_with(|| {
            let name: Vec<u16> = face.encode_utf16().chain([0]).collect();
            // SAFETY: a font of our own, deleted in `drop`.
            unsafe { CreateFontW(-(px as i32), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, 0, 0, ANTIALIASED_QUALITY, 0, name.as_ptr()) }
        })
    }

    fn width(&mut self, text: &str, font: Font) -> f32 {
        let f = self.font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = GdiSize { cx: 0, cy: 0 };
        // SAFETY: our DC and font; the text and size are ours.
        unsafe {
            SelectObject(self.dc, f);
            GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut size);
        }
        size.cx as f32
    }

    /// Text at `x` with its middle at `mid`.
    fn text(&mut self, x: f32, mid: f32, text: &str, font: Font, (r, g, b): Rgb) {
        let f = self.font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let top = mid - font.1 as f32 * 0.70;
        // SAFETY: our DC and font; the text is ours.
        unsafe {
            SelectObject(self.dc, f);
            SetTextColor(self.dc, u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16);
            TextOutW(self.dc, x.round() as i32, top.round() as i32, wide.as_ptr(), wide.len() as i32);
        }
    }

    fn text_right(&mut self, right: f32, mid: f32, text: &str, font: Font, rgb: Rgb) {
        let w = self.width(text, font);
        self.text(right - w, mid, text, font, rgb);
    }

    /// `text` cut with "…" to fit `room`.
    fn fitted(&mut self, text: &str, font: Font, room: f32) -> String {
        if self.width(text, font) <= room {
            return text.to_owned();
        }
        let chars: Vec<char> = text.chars().collect();
        for n in (0..chars.len()).rev() {
            let cut = chars[..n].iter().collect::<String>().trim_end().to_owned() + "…";
            if self.width(&cut, font) <= room {
                return cut;
            }
        }
        String::new()
    }

    /// `text` broken into lines no wider than `room`.
    fn wrap(&mut self, text: &str, font: Font, room: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        let cjk = text.chars().any(|c| vx_core::i18n::char_width(c) > 1);
        let pieces: Vec<String> =
            if cjk { text.chars().map(String::from).collect() } else { text.split_whitespace().map(|w| format!("{w} ")).collect() };
        for p in pieces {
            let next = format!("{line}{p}");
            if !line.is_empty() && self.width(next.trim_end(), font) > room {
                lines.push(line.trim_end().to_owned());
                line = p;
            } else {
                line = next;
            }
        }
        if !line.trim().is_empty() {
            lines.push(line.trim_end().to_owned());
        }
        lines
    }

    /// `rgb` over pixel `(x, y)` by `a`; `solid`: the pixel becomes as solid as that much of it.
    fn put(px: &mut [u8], w: i32, h: i32, x: i32, y: i32, (r, g, b): Rgb, a: f32, solid: bool) {
        if x < 0 || y < 0 || x >= w || y >= h || a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let i = (y * w + x) as usize * 4;
        let p = &mut px[i..i + 4];
        p[0] = mix(p[0], b, a);
        p[1] = mix(p[1], g, a);
        p[2] = mix(p[2], r, a);
        if solid {
            let old = if p[3] == 0 { 255.0 } else { f32::from(p[3]) };
            p[3] = (old + (255.0 - old) * a).round().clamp(1.0, 255.0) as u8;
        }
    }

    fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: Rgb, a: f32, solid: bool) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
            let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(w) {
                let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, rgb, a * cx * cy, solid);
            }
        }
    }

    /// A shape by its signed distance (negative inside) over its box, smoothed at the edge.
    fn shape(&mut self, (x0, y0, x1, y1): (f32, f32, f32, f32), rgb: Rgb, a: f32, solid: bool, d: impl Fn(f32, f32) -> f32) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        for y in (y0.floor() as i32 - 1).max(0)..(y1.ceil() as i32 + 1).min(h) {
            for x in (x0.floor() as i32 - 1).max(0)..(x1.ceil() as i32 + 1).min(w) {
                let cover = (0.5 - d(x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    Self::put(px, w, h, x, y, rgb, a * cover, solid);
                }
            }
        }
    }

    fn disc(&mut self, cx: f32, cy: f32, r: f32, rgb: Rgb) {
        self.shape((cx - r, cy - r, cx + r, cy + r), rgb, 1.0, true, |px, py| ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r);
    }

    fn ring(&mut self, cx: f32, cy: f32, r: f32, t: f32, rgb: Rgb) {
        self.shape((cx - r - t, cy - r - t, cx + r + t, cy + r + t), rgb, 1.0, true, |px, py| {
            (((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r).abs() - t / 2.0
        });
    }

    fn line(&mut self, (ax, ay): (f32, f32), (bx, by): (f32, f32), t: f32, rgb: Rgb) {
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let r = t / 2.0;
        let b = (ax.min(bx) - r, ay.min(by) - r, ax.max(bx) + r, ay.max(by) + r);
        self.shape(b, rgb, 1.0, true, |px, py| {
            let s = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
            ((px - ax - s * dx).powi(2) + (py - ay - s * dy).powi(2)).sqrt() - r
        });
    }

    /// A chevron pointing left or right, its middle at `(x, y)`, `h` high.
    fn chevron(&mut self, x: f32, y: f32, h: f32, right: bool, rgb: Rgb) {
        let w = h * 0.45 * if right { 1.0 } else { -1.0 };
        let t = (h * 0.13).max(1.4);
        self.line((x - w / 2.0, y - h / 2.0), (x + w / 2.0, y), t, rgb);
        self.line((x + w / 2.0, y), (x - w / 2.0, y + h / 2.0), t, rgb);
    }

    /// The brand's emblem (`vx_gpu::overlay::brand::paint_logo`) with its left edge at `x`, its
    /// middle at `y`, `h` high. Its width.
    fn emblem(&mut self, x: f32, y: f32, h: f32) -> f32 {
        let (w, hh) = (self.w, self.h);
        let px = self.px();
        vx_gpu::overlay::brand::paint_logo(x, y, h, |x, y, [r, g, b], a| Canvas::put(px, w, hh, x, y, (r, g, b), a, true))
    }

    /// `text` in spaced letters (the small capitals of headings, tabs and the title): each drawn
    /// on its own, `track` apart. Its width.
    fn tracked(&mut self, x: f32, mid: f32, text: &str, font: Font, rgb: Rgb, track: f32) -> f32 {
        if track <= 0.0 {
            self.text(x, mid, text, font, rgb);
            return self.width(text, font);
        }
        let mut at = x;
        let mut one = [0u8; 4];
        for (i, ch) in text.chars().enumerate() {
            if i > 0 {
                at += track;
            }
            let piece = ch.encode_utf8(&mut one);
            self.text(at, mid, piece, font, rgb);
            at += self.width(piece, font);
        }
        at - x
    }

    /// The width [`Canvas::tracked`] takes.
    fn tracked_width(&mut self, text: &str, font: Font, track: f32) -> f32 {
        if track <= 0.0 {
            return self.width(text, font);
        }
        let mut one = [0u8; 4];
        let gaps = text.chars().count().saturating_sub(1) as f32 * track;
        gaps + text.chars().map(|ch| self.width(ch.encode_utf8(&mut one), font)).sum::<f32>()
    }

    /// The distance from `(px, py)` to the edge of the box `b` with corners `r` round, negative
    /// inside.
    fn round_box((x0, y0, x1, y1): (f32, f32, f32, f32), r: f32, px: f32, py: f32) -> f32 {
        let (hw, hh) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
        if hw <= 0.0 || hh <= 0.0 {
            return f32::MAX;
        }
        let r = r.clamp(0.0, hw.min(hh));
        let (qx, qy) = ((px - x0 - hw).abs() - (hw - r), (py - y0 - hh).abs() - (hh - r));
        (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r
    }

    /// The box `b` with corners `r` round, filled with `rgb` at `a`.
    fn rounded(&mut self, b: (f32, f32, f32, f32), r: f32, rgb: Rgb, a: f32) {
        self.shape(b, rgb, a, true, |px, py| Self::round_box(b, r, px, py));
    }

    /// A line `t` wide just inside the edge of the box `b` with corners `r` round.
    fn rounded_edge(&mut self, b: (f32, f32, f32, f32), r: f32, t: f32, rgb: Rgb, a: f32) {
        self.shape(b, rgb, a, true, |px, py| {
            let d = Self::round_box(b, r, px, py);
            d.max(-(d + t))
        });
    }

    /// A glass card over the ground in the box `b` (the launcher's): a little lighter than the
    /// ground, more so in a faint sheen down from its top; a thin light edge, brightest along the
    /// top; a soft shadow around it (a little lower); a short red bar on its top edge at the left
    /// with a faint red glow under it. The inside away from the edges and corners
    /// ([`card_inside`]) is only filled here when `filled` is false (`paint` fills it with the
    /// ground, in the same pass).
    fn glass_card(&mut self, (x0, y0, x1, y1): (f32, f32, f32, f32), geo: Geo, filled: bool) {
        let (w, h) = (self.w, self.h);
        let (r, edge_w, room, drop) = card_measures(geo);
        let b = (x0, y0, x1, y1);
        let shade = (x0, y0 + drop, x1, y1 + drop);
        {
            let px = self.px();
            let (ya, yb) = (((y0 - room).floor() as i32).max(0), ((y1 + room + drop).ceil() as i32).min(h));
            let (xa, xb) = (((x0 - room).floor() as i32).max(0), ((x1 + room).ceil() as i32).min(w));
            for y in ya..yb {
                let fy = y as f32 + 0.5;
                let (fill, edge) = card_shades(b, fy);
                let inside = card_inside(b, geo, fy);
                for x in xa..xb {
                    let fx = x as f32 + 0.5;
                    if let Some((_, ia, ib)) = inside
                        && fx > ia
                        && fx < ib
                    {
                        if !filled {
                            Self::put(px, w, h, x, y, white(), fill, true);
                        }
                        continue;
                    }
                    let d = Self::round_box(b, r, fx, fy);
                    let cover = (0.5 - d).clamp(0.0, 1.0);
                    if cover < 1.0 {
                        let s = Self::round_box(shade, r, fx, fy);
                        let a = 0.32 * (1.0 - (s / room).clamp(0.0, 1.0)).powi(2) * (1.0 - cover);
                        if a > 0.003 {
                            Self::put(px, w, h, x, y, INK, a, true);
                        }
                    }
                    if cover > 0.0 {
                        let band = 1.0 - (0.5 - (d + edge_w)).clamp(0.0, 1.0);
                        Self::put(px, w, h, x, y, white(), fill * cover, true);
                        Self::put(px, w, h, x, y, white(), edge * band * cover, true);
                    }
                }
            }
        }
        // The red bar, and its glow fading down under it.
        let (bx0, bx1) = (x0 + geo.s(20.0), x0 + geo.s(106.0));
        let thick = geo.s(3.0).max(2.0);
        let glow = geo.s(10.0).ceil() as i32;
        for j in 0..glow {
            let a = 0.14 * (1.0 - j as f32 / glow as f32).powi(2);
            let yy = y0 + thick + j as f32;
            self.rect(bx0, yy, bx1, yy + 1.0, accent(), a, true);
        }
        self.rounded((bx0, y0 - geo.s(0.5), bx1, y0 - geo.s(0.5) + thick), thick / 2.0, accent(), 1.0);
    }

    /// A picture's whole ground as a glass card's (`paint_panel`'s, which has no ground under
    /// it): the box `b` with corners `r` round, near black at `alpha` with the card's sheen and
    /// edge and red bar (scaled by `u`), and its shadow in the `room` around it.
    fn glass_ground(&mut self, b: (f32, f32, f32, f32), r: f32, u: f32, alpha: f32, room: f32) {
        let (w, h) = (self.w, self.h);
        let (x0, y0, x1, y1) = b;
        let tall = (y1 - y0).max(1.0);
        let edge_w = u.max(1.0);
        let shade = (x0, y0 + 2.0 * u, x1, y1 + 2.0 * u);
        {
            let px = self.px();
            for y in 0..h {
                let fy = y as f32 + 0.5;
                let t = ((fy - y0) / tall).clamp(0.0, 1.0);
                let base = mix_rgb(ground_top(), ground_bottom(), t);
                let sheen = 0.07 * (1.0 - t / 0.5).max(0.0).powi(2);
                let edge = 0.12 + 0.08 * (1.0 - t / 0.3).max(0.0).powi(2);
                for x in 0..w {
                    let fx = x as f32 + 0.5;
                    let d = Self::round_box(b, r, fx, fy);
                    let cover = (0.5 - d).clamp(0.0, 1.0);
                    // Straight colour and alpha of the card at this pixel.
                    let band = 1.0 - (0.5 - (d + edge_w)).clamp(0.0, 1.0);
                    let lift = 1.0 - (1.0 - sheen) * (1.0 - edge * band);
                    let card_a = alpha + lift * (1.0 - alpha);
                    let colour = mix_rgb(base, white(), lift / card_a.max(1e-3));
                    let shadow = if room > 0.0 {
                        0.34 * (1.0 - (Self::round_box(shade, r, fx, fy) / room).clamp(0.0, 1.0)).powi(2)
                    } else {
                        0.0
                    };
                    let a = cover * card_a + (1.0 - cover) * shadow;
                    // (The card's colour weighed against the shadow's black at its edge.)
                    let keep = if a > 0.0 { cover * card_a / a } else { 0.0 };
                    let colour = mix_rgb(INK, colour, keep);
                    let i = ((y * w + x) * 4) as usize;
                    // At least 1: a pixel left at 0 is taken for GDI's letters by `finish`.
                    px[i..i + 4].copy_from_slice(&[colour.2, colour.1, colour.0, ((a * 255.0).round() as u8).max(1)]);
                }
            }
        }
        let (bx0, bx1) = (x0 + 14.0 * u, x0 + 60.0 * u);
        let thick = (2.5 * u).max(2.0);
        self.rounded((bx0, y0, bx1, y0 + thick), thick / 2.0, accent(), 1.0);
    }

    /// The picture as RGBA: GDI's letters (alpha left at 0) made solid.
    fn finish(mut self) -> Vec<[u8; 4]> {
        self.px().chunks_exact(4).map(|p| [p[2], p[1], p[0], if p[3] == 0 { 255 } else { p[3] }]).collect()
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: objects created by `new` and `font`, deselected before deletion.
        unsafe {
            SelectObject(self.dc, self.old);
            for &f in self.fonts.values() {
                DeleteObject(f);
            }
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

fn mix(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round().clamp(0.0, 255.0) as u8
}

fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    (mix(a.0, b.0, t), mix(a.1, b.1, t), mix(a.2, b.2, t))
}

/// The reference's measures scaled into the picture: `k` reference pixels to one, and the
/// 16:9 area's corner.
#[derive(Clone, Copy)]
struct Geo {
    k: f32,
    ox: f32,
    oy: f32,
    /// The text's own scale ([`TEXTS`]).
    text: f32,
}

impl Geo {
    fn x(&self, v: f32) -> f32 {
        self.ox + v * self.k
    }
    fn y(&self, v: f32) -> f32 {
        self.oy + v * self.k
    }
    fn s(&self, v: f32) -> f32 {
        v * self.k
    }
    fn px(&self, v: f32) -> u32 {
        (v * self.k * self.text).round().max(8.0) as u32
    }
}

/// A glass card's corners' radius, its edge's width, the room of its shadow and how far down
/// the shadow is.
fn card_measures(geo: Geo) -> (f32, f32, f32, f32) {
    (geo.s(10.0), geo.s(1.0).max(1.0), geo.s(16.0), geo.s(3.0))
}

/// How much lighter a glass card `b` is at the height `fy` (a faint sheen down from its top),
/// and how bright its edge is there (brightest along the top).
fn card_shades((_, y0, _, y1): (f32, f32, f32, f32), fy: f32) -> (f32, f32) {
    let t = ((fy - y0) / (y1 - y0).max(1.0)).clamp(0.0, 1.0);
    (0.035 + 0.05 * (1.0 - t / 0.45).max(0.0).powi(2), 0.12 + 0.08 * (1.0 - t / 0.25).max(0.0).powi(2))
}

/// The inside of a glass card `b` at the height `fy` away from its edges and corners: its fill
/// there, and the span (`a`, `b`) the middles of its pixels are in; none in its corners' rows
/// and outside it.
fn card_inside(b: (f32, f32, f32, f32), geo: Geo, fy: f32) -> Option<(f32, f32, f32)> {
    let (x0, y0, x1, y1) = b;
    let (r, edge_w, _, _) = card_measures(geo);
    (fy > y0 + r + edge_w + 1.0 && fy < y1 - r - edge_w - 1.0).then(|| (card_shades(b, fy).0, x0 + edge_w + 1.0, x1 - edge_w - 1.0))
}

/// A row's control at the right of the list, its middle at `mid`.
#[allow(clippy::too_many_arguments)]
fn draw_control(
    c: &mut Canvas,
    geo: Geo,
    control: Control,
    value: &str,
    values: &[String],
    mid: f32,
    arrow_right: f32,
    picked: bool,
    dim: bool,
    font: Font,
    label_end: f32,
    yes_no: (&str, &str),
) {
    let faded = dim && !picked;
    let ink = if faded { dim_text() } else { white() };
    let chevron_h = geo.s(15.0);
    match control {
        Control::Switch(on) => {
            // As the launcher's: two parts side by side, Off and On, the one that holds white
            // with dark letters.
            let f = (SEMI_FACE, geo.px(19.0), 600);
            let words = [yes_no.1, yes_no.0];
            let pad = geo.s(16.0);
            let part = words.iter().map(|w| c.width(w, f)).fold(0.0f32, f32::max) + 2.0 * pad;
            let part = part.max(geo.s(62.0));
            let (inset, ht) = (geo.s(3.0), geo.s(38.0));
            let right = geo.x(936.0);
            let left = right - 2.0 * part - 2.0 * inset;
            let (y0, y1) = (mid - ht / 2.0, mid + ht / 2.0);
            c.rounded((left, y0, right, y1), geo.s(7.0), white(), 0.05);
            c.rounded_edge((left, y0, right, y1), geo.s(7.0), geo.s(1.0).max(1.0), white(), 0.12);
            for (i, word) in words.iter().enumerate() {
                let x0 = left + inset + i as f32 * part;
                let chosen = (i == 1) == on;
                if chosen {
                    let fill = if faded { dim_text() } else { white() };
                    c.rounded((x0, y0 + inset, x0 + part, y1 - inset), geo.s(5.0), fill, 1.0);
                }
                let tw = c.width(word, f);
                let colour = if chosen { INK } else if faded { (0x55, 0x62, 0x77) } else { dim_text() };
                c.text(x0 + (part - tw) / 2.0, mid, word, f, colour);
            }
        }
        Control::Choice => {
            // The value, its place in the list ("1 / 4"), then both arrows at the right.
            let left = geo.x(arrow_right - 36.0);
            let right = geo.x(arrow_right);
            let at = values.iter().position(|v| v == value);
            let mut end = geo.x(855.0);
            if let (Some(i), true) = (at, values.len() > 1) {
                let count = format!("{}  /  {}", i + 1, values.len());
                c.text_right(end, mid, &count, font, dim_text());
                end -= c.width(&count, font) + geo.s(26.0);
            }
            let room = (end - label_end - geo.s(40.0)).max(geo.s(200.0));
            let shown = c.fitted(value, font, room);
            c.text_right(end, mid, &shown, font, ink);
            if values.len() > 1 {
                let arrows = if picked { white() } else { dim_text() };
                c.chevron(left, mid, chevron_h, false, arrows);
                c.chevron(right, mid, chevron_h, true, arrows);
            }
        }
    }
}

fn key_font(geo: Geo) -> Font {
    (SEMI_FACE, geo.px(16.0), 600)
}

/// The width [`keycap`] takes.
fn keycap_width(c: &mut Canvas, geo: Geo, key: &str) -> f32 {
    (c.width(key, key_font(geo)) + geo.s(18.0)).max(geo.s(30.0))
}

/// A key's cap as the launcher draws one ("Ctrl K", "F5"): a see-through rounded box with a
/// light edge and the key's name in it, its right edge at `right`. Its width.
fn keycap(c: &mut Canvas, geo: Geo, right: f32, mid: f32, key: &str) -> f32 {
    let f = key_font(geo);
    let kw = c.width(key, f);
    let (w, h) = (keycap_width(c, geo, key), geo.s(28.0) * geo.text.min(1.25));
    let b = (right - w, mid - h / 2.0, right, mid + h / 2.0);
    c.rounded(b, geo.s(5.0), white(), 0.08);
    c.rounded_edge(b, geo.s(5.0), geo.s(1.0).max(1.0), white(), 0.20);
    c.text(right - w + (w - kw) / 2.0, mid, key, f, white());
    w
}

/// A button's word and its key at the foot, ending at `right`. Where it begins.
#[allow(clippy::too_many_arguments)]
fn foot_button(c: &mut Canvas, geo: Geo, right: f32, mid: f32, word: &str, key: char, pad: bool, px: u32) -> f32 {
    let r = geo.s(15.0) * geo.text;
    let gap = geo.s(12.0) * geo.text;
    let key_w = if key == 'T' {
        keycap(c, geo, right, mid, if pad { "LB / RB" } else { "Q / E" })
    } else if pad {
        let cx = right - r;
        c.disc(cx, mid, r, pill());
        c.ring(cx, mid, r - geo.s(1.0), geo.s(1.6), soft());
        let k = key.to_string();
        let kf = (SEMI_FACE, geo.px(18.0), 600);
        let kw = c.width(&k, kf);
        c.text(cx - kw / 2.0, mid, &k, kf, white());
        2.0 * r
    } else {
        keycap(
            c,
            geo,
            right,
            mid,
            match key {
                'A' => "ENTER",
                'X' => "SPACE",
                'Y' => "F",
                _ => "ESC",
            },
        )
    };
    let font = (SEMI_FACE, px, 600);
    let ww = c.width(word, font);
    let x = right - key_w - gap - ww;
    c.text(x, mid, word, font, white());
    x
}

/// The row picked (or the value the cursor is on): a slate glass pill over the card,
/// its edge cool mist, with a short cherry bar at its left.
fn picked_pill(c: &mut Canvas, geo: Geo, (x0, y0, x1, y1): (f32, f32, f32, f32)) {
    let r = geo.s(8.0);
    c.rounded((x0, y0, x1, y1), r, pill(), 0.72);
    c.rounded_edge((x0, y0, x1, y1), r, geo.s(1.0).max(1.0), white(), 0.12);
    let inset = ((y1 - y0) * 0.24).max(geo.s(4.0));
    c.rounded((x0 + geo.s(1.0), y0 + inset, x0 + geo.s(5.0), y1 - inset), geo.s(2.0), accent(), 1.0);
}

/// The picture of `v` for an output `w` x `h`.
fn paint(v: &View, w: u32, h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    if w < 64 || h < 36 {
        return None;
    }
    let mut c = Canvas::new(w, h, v.chinese)?;
    let k = (w as f32 / 1920.0).min(h as f32 / 1080.0);
    let geo = Geo { k, ox: (w as f32 - 1920.0 * k) / 2.0, oy: (h as f32 - 1080.0 * k) / 2.0, text: v.text };
    // The ground: near black, darker down, see-through, with a faint red light from the top
    // right corner and a fainter one from the bottom left (in its colour only: the ground is as
    // see-through everywhere).
    let cards = [LIST_CARD, HELP_CARD].map(|(x0, y0, x1, y1)| (geo.x(x0), geo.y(y0), geo.x(x1), geo.y(y1)));
    {
        let alpha = (255.0 * (1.0 - f32::from(v.see) / 100.0)).round() as u8;
        let fh = (h.max(2) - 1) as f32;
        let glows = [
            (w as f32 - geo.s(140.0), -geo.s(120.0), geo.s(720.0), 0.6f32),
            (geo.s(100.0), h as f32 + geo.s(140.0), geo.s(520.0), 0.36),
        ];
        let px = c.px();
        for y in 0..h as usize {
            let col = mix_rgb(ground_top(), ground_bottom(), y as f32 / fh);
            let pixel = [col.2, col.1, col.0, alpha];
            let row = &mut px[y * w as usize * 4..(y + 1) * w as usize * 4];
            for p in row.chunks_exact_mut(4) {
                p.copy_from_slice(&pixel);
            }
            let fy = y as f32 + 0.5;
            // (In 256ths, in whole numbers: this runs over every pixel of the picture.)
            let glow = [i32::from(glow_colour().2), i32::from(glow_colour().1), i32::from(glow_colour().0)];
            for &(gx, gy, gr, strength) in &glows {
                let dy = fy - gy;
                if dy.abs() >= gr {
                    continue;
                }
                let half = (gr * gr - dy * dy).sqrt();
                let (x0, x1) = (((gx - half).max(0.0)) as usize, ((gx + half).ceil().max(0.0) as usize).min(w as usize));
                for x in x0..x1 {
                    let d = ((x as f32 + 0.5 - gx).powi(2) + dy * dy).sqrt() / gr;
                    if d < 1.0 {
                        let t = (strength * (1.0 - d).powi(2) * 256.0) as i32;
                        let p = &mut row[x * 4..x * 4 + 3];
                        for n in 0..3 {
                            p[n] = (i32::from(p[n]) + (((glow[n] - i32::from(p[n])) * t) >> 8)) as u8;
                        }
                    }
                }
            }
            // The glass cards' insides, away from their edges and corners (which
            // `Canvas::glass_card` paints): lighter by the card's fill.
            for card in cards {
                let Some((fill, ia, ib)) = card_inside(card, geo, fy) else { continue };
                let t = (fill * 256.0).round() as u32;
                // (The pixels whose middles are inside `ia..ib`.)
                let (x0, x1) = ((ia - 0.5).floor() + 1.0, (ib - 0.5).ceil());
                let (x0, x1) = ((x0.max(0.0) as usize).min(w as usize), (x1.max(0.0) as usize).min(w as usize));
                for p in row[x0 * 4..x1 * 4].chunks_exact_mut(4) {
                    for v in &mut p[..4] {
                        *v += (((255 - u32::from(*v)) * t) >> 8) as u8;
                    }
                }
            }
        }
    }
    let line_t = geo.s(1.0).max(1.0);
    let tab_font = (SEMI_FACE, geo.px(19.0), 600);
    let heading_font = (SEMI_FACE, geo.px(16.0), 600);
    let help_title_font = (SEMI_FACE, geo.px(28.0), 600);
    let label_font = (BODY_FACE, geo.px(24.0), 400);
    let help_font = (BODY_FACE, geo.px(25.0), 400);
    let help_strong = (SEMI_FACE, geo.px(25.0), 600);
    // Spaced capitals' room between letters (none between Chinese characters).
    let spaced = |n: f32| if v.chinese { 0.0 } else { geo.s(n) };

    // The emblem, then the title (without the REVIVE the launcher's mark no longer says) in
    // spaced capitals after a thin line.
    let banner_w = c.emblem(geo.x(33.0), geo.y(46.0), geo.s(EMBLEM_H));
    {
        let word = vx_gpu::overlay::brand::WORD;
        let title = match v.title.find(word) {
            Some(at) => format!("{}{}", &v.title[..at], &v.title[at + word.len()..]),
            None => v.title.clone(),
        };
        let title = title.trim();
        if !title.is_empty() {
            let x = geo.x(33.0) + banner_w + geo.s(20.0);
            c.rect(x, geo.y(31.0), x + line_t, geo.y(61.0), white(), 0.20, true);
            c.tracked(x + geo.s(20.0), geo.y(46.0), title, (SEMI_FACE, geo.px(18.0), 600), soft(), spaced(3.5));
        }
    }
    // The tab bar: a strip over the list's width, each tab its name in spaced capitals, grey; the
    // tab shown white, underlined in red.
    // What does not fit is hidden, faded out where it begins; the strip slides so the tab shown
    // is in sight. The keys that turn the tabs at both ends.
    let (ty0, ty1) = (geo.y(77.0), geo.y(112.0));
    let tmid = (ty0 + ty1) / 2.0;
    let (key_l, key_r) = if v.pad { ("LB", "RB") } else { ("Q", "E") };
    let (room0, room1) = (geo.x(76.0), geo.x(985.0));
    let (pad_x, gap, slant, fade) = (geo.s(15.0), geo.s(6.0), geo.s(6.0), geo.s(56.0));
    let tab_track = spaced(1.5);
    let widths: Vec<f32> = v.tabs.iter().map(|n| c.tracked_width(n, tab_font, tab_track) + 2.0 * pad_x).collect();
    let mut starts = Vec::with_capacity(widths.len());
    let mut x = 0.0;
    for wd in &widths {
        starts.push(x);
        x += wd + gap;
    }
    let row_len = x - gap;
    let room = room1 - room0;
    let shown_end = starts[v.tab] + widths[v.tab] + if v.tab + 1 < widths.len() { fade } else { 0.0 };
    let shift = (shown_end - room).max(0.0).min((row_len - room).max(0.0));
    // The strip's ground before the tabs: what hidden parts and the fade go back to.
    let (sx0, sx1) = (0u32, ((room1 + slant * 2.0 + geo.s(400.0)) as u32).min(w));
    let (sy0, sy1) = ((ty0.floor() as u32).saturating_sub(1), (ty1.ceil() as u32 + 1).min(h));
    let ground: Vec<[u8; 4]> = {
        let bits = c.px();
        (sy0..sy1)
            .flat_map(|y| (sx0..sx1).map(move |x| (x, y)))
            .map(|(x, y)| {
                let i = ((y * w + x) * 4) as usize;
                [bits[i], bits[i + 1], bits[i + 2], bits[i + 3]]
            })
            .collect()
    };
    for (i, name) in v.tabs.iter().enumerate() {
        let x0 = room0 + starts[i] - shift;
        let x1 = x0 + widths[i];
        if x1 <= room0 - slant || x0 >= room1 + slant {
            continue;
        }
        let active = i == v.tab;
        if active {
            c.rounded((x0 + pad_x, ty1 - geo.s(4.0), x1 - pad_x, ty1 - geo.s(1.0)), geo.s(1.5), accent(), 1.0);
        }
        let tw = c.tracked_width(name, tab_font, tab_track);
        c.tracked(x0 + (widths[i] - tw) / 2.0, tmid - geo.s(3.0), name, tab_font, if active { white() } else { dim_text() }, tab_track);
    }
    // Past the ends: the ground again; just inside an end with more hidden past it, a fade to it.
    let (hidden_l, hidden_r) = (shift > 0.5, row_len - shift > room + 0.5);
    {
        let out = c.px();
        for y in sy0..sy1 {
            for x in sx0..sx1 {
                let fx = x as f32 + 0.5;
                let back = if fx < room0 || fx > room1 {
                    1.0
                } else if hidden_r && fx > room1 - fade {
                    (fx - (room1 - fade)) / fade
                } else if hidden_l && fx < room0 + fade {
                    ((room0 + fade) - fx) / fade
                } else {
                    0.0
                };
                if back > 0.0 {
                    let g = ground[((y - sy0) * (sx1 - sx0) + (x - sx0)) as usize];
                    let (i, k) = (((y * w + x) * 4) as usize, back.min(1.0));
                    for b in 0..3 {
                        out[i + b] = (f32::from(out[i + b]) * (1.0 - k) + f32::from(g[b]) * k).round() as u8;
                    }
                    // GDI's letters leave the alpha at 0: the ground's is kept.
                    out[i + 3] = g[3].max(out[i + 3]);
                }
            }
        }
    }
    let right_key = (room0 + row_len.min(room) + geo.s(35.0)).min(room1 + geo.s(35.0));
    for (kname, kx) in [(key_l, geo.x(48.0)), (key_r, right_key)] {
        let kw = keycap_width(&mut c, geo, kname);
        keycap(&mut c, geo, kx + kw / 2.0, tmid, kname);
    }

    // The glass cards under the list and the help.
    for card in cards {
        c.glass_card(card, geo, true);
    }

    // The list: rows always 68 high (the list scrolls), a heading 68 high with 30 before it.
    let (top, bottom): (f32, f32) = (171.0, 850.0);
    let mut ys: Vec<(f32, f32)> = Vec::with_capacity(v.lines.len());
    let mut y = top;
    for (i, l) in v.lines.iter().enumerate() {
        if matches!(l, Line::Heading(_)) && i > 0 {
            y += 30.0;
        }
        ys.push((y, y + 68.0));
        y += 68.0;
    }
    let content_end = y;
    let mut scroll: f32 = 0.0;
    if let Some(&(_, end)) = ys.get(v.picked) {
        let at = v.picked;
        let first = if at > 0 && matches!(v.lines[at - 1], Line::Heading(_)) { at - 1 } else { at };
        if end > bottom {
            scroll = end - bottom;
        }
        if ys[first].0 - scroll < top {
            scroll = ys[first].0 - top;
        }
    }
    scroll = scroll.clamp(0.0, (content_end - bottom).max(0.0));
    let (lx0, lx1): (f32, f32) = (33.0, 970.0);
    let arrow_right = 925.0;
    let yes_no = (t("menu.choice.on"), t("menu.choice.off"));
    let mut counter = (0, 0);
    for (i, (l, &(y0, y1))) in v.lines.iter().zip(&ys).enumerate() {
        if matches!(l, Line::Row { .. }) {
            counter.1 += 1;
            if i == v.picked {
                counter.0 = counter.1;
            }
        }
        let (y0, y1) = (y0 - scroll, y1 - scroll);
        if y0 < top - 0.5 || y1 > bottom + 0.5 {
            continue;
        }
        // A heading is not left at the foot without its first row.
        if matches!(l, Line::Heading(_)) && ys.get(i + 1).is_some_and(|&(_, next)| next - scroll > bottom + 0.5) {
            continue;
        }
        let mid = geo.y((y0 + y1) / 2.0);
        match l {
            // A heading: small spaced capitals, grey, close over its rows.
            Line::Heading(title) => {
                c.tracked(geo.x(lx0 + 16.0), geo.y(y0 + 46.0), title, heading_font, dim_text(), spaced(2.5));
            }
            Line::Row { label, value, values, control, dim, pending } => {
                let picked = i == v.picked;
                let ink = if *dim && !picked { dim_text() } else { white() };
                if picked {
                    picked_pill(&mut c, geo, (geo.x(lx0), geo.y(y0 + 4.0), geo.x(lx1), geo.y(y1 - 4.0)));
                } else {
                    c.rect(geo.x(lx0 + 16.0), geo.y(y1) - line_t, geo.x(950.0), geo.y(y1), white(), 0.07, false);
                }
                if *pending {
                    c.disc(geo.x(lx0 + 15.0), mid, geo.s(3.5), accent());
                }
                let label = c.fitted(label, label_font, geo.s(520.0));
                c.text(geo.x(lx0 + 28.0), mid, &label, label_font, ink);
                let label_end = geo.x(lx0 + 28.0) + c.width(&label, label_font);
                draw_control(&mut c, geo, *control, value, values, mid, arrow_right, picked, *dim, label_font, label_end, yes_no);
            }
        }
    }
    // Where the row picked is in the list, under it at the left: "17 / 24".
    if counter.0 > 0 {
        let (cf, cy) = ((SEMI_FACE, geo.px(20.0), 600), geo.y(886.0));
        let here = counter.0.to_string();
        let rest = format!("  /  {}", counter.1);
        c.text(geo.x(lx0 + 16.0), cy, &here, cf, white());
        let hw = c.width(&here, cf);
        c.text(geo.x(lx0 + 16.0) + hw, cy, &rest, (BODY_FACE, geo.px(20.0), 400), dim_text());
    }
    // More above or below: a thin light bar at the list's right, as long as the part shown.
    let total = content_end - top;
    if total > bottom - top + 0.5 {
        let (bx0, bx1) = (geo.x(980.0), geo.x(984.0));
        let shown = (bottom - top) / total;
        let t0 = top + (bottom - top) * (scroll / total);
        let t1 = (t0 + (bottom - top) * shown).min(bottom);
        c.rounded((bx0, geo.y(t0), bx1, geo.y(t1)), geo.s(2.0), white(), 0.28);
    }

    // The help on the right: the title level with the first heading, a thin line under it, then
    // the text 39 a line.
    let (hx0, hx1): (f32, f32) = (1182.0, 1869.0);
    let mut hy = top;
    c.text(geo.x(hx0), geo.y(hy + 35.0), &v.help_title, help_title_font, white());
    c.rect(geo.x(hx0), geo.y(hy + 63.0), geo.x(hx1), geo.y(hy + 63.0) + line_t, white(), 0.10, true);
    hy += 109.0;
    let step = 39.0;
    for l in c.wrap(&v.help_text, help_font, geo.s(hx1 - hx0)) {
        c.text(geo.x(hx0), geo.y(hy), &l, help_font, soft());
        hy += step;
    }
    if v.options.len() > 1 {
        hy += 22.0;
        c.tracked(geo.x(hx0), geo.y(hy), &upper(&v.words.options, v.chinese), heading_font, dim_text(), spaced(2.5));
        hy += 42.0;
        for (n, (o, current)) in v.options.iter().enumerate() {
            if hy > 895.0 {
                break;
            }
            if v.choosing == Some(n) {
                picked_pill(&mut c, geo, (geo.x(hx0 - 10.0), geo.y(hy - 20.0), geo.x(hx1), geo.y(hy + 20.0)));
            }
            if *current {
                c.disc(geo.x(hx0 + 8.0), geo.y(hy), geo.s(3.5), white());
            }
            c.text(geo.x(hx0 + 26.0), geo.y(hy), o, if *current { help_strong } else { help_font }, if *current { white() } else { soft() });
            hy += 40.0;
        }
    }
    if !v.notes.is_empty() {
        hy += 18.0;
        for note in &v.notes {
            // A line after a tab: plain help under the red warning.
            let (warn, plain) = note.split_once('\t').unwrap_or((note.as_str(), ""));
            for (part, ink, f) in [(warn, WARN, (BODY_FACE, geo.px(23.0), 400)), (plain, soft(), help_font)] {
                for l in c.wrap(part, f, geo.s(hx1 - hx0)) {
                    if hy > 910.0 {
                        break;
                    }
                    c.text(geo.x(hx0), geo.y(hy), &l, f, ink);
                    hy += step;
                }
            }
        }
    }

    // The foot: what the menu says, and the buttons (the reset question's own instead while it
    // asks).
    let foot_mid = geo.y(1036.0);
    let foot_px = geo.px(20.0);
    let mut right = geo.x(1884.0);
    for (word, key) in v.words.buttons.iter().rev().filter(|_| !v.ask_reset) {
        right = foot_button(&mut c, geo, right, foot_mid, word, *key, v.pad, foot_px);
        right -= geo.s(36.0);
    }
    if let Some(note) = v.foot_note.as_ref().filter(|_| !v.ask_reset) {
        let f = (BODY_FACE, geo.px(22.0), 400);
        let beside = right - geo.x(33.0);
        let (mid, room) = if c.width(note, f) <= beside { (foot_mid, beside) } else { (geo.y(990.0), geo.s(1851.0)) };
        let note = c.fitted(note, f, room);
        c.text(geo.x(33.0), mid, &note, f, WARN);
    }

    // Reset the tab? Over all of it: the rest darkened, the question on a glass card.
    if v.ask_reset {
        c.rect(0.0, 0.0, w as f32, h as f32, INK, 0.72, true);
        let big = (SEMI_FACE, geo.px(46.0), 600);
        let (cx0, cx1, tx) = (440.0, 1480.0, 490.0);
        let titles = c.wrap(&v.words.reset_title, big, geo.s(cx1 - tx - 50.0));
        let texts = c.wrap(&v.words.reset_text, help_font, geo.s(cx1 - tx - 50.0));
        let tall = 80.0 + titles.len().saturating_sub(1) as f32 * 58.0 + 44.0 + 48.0 + texts.len().saturating_sub(1) as f32 * 39.0 + 56.0;
        let cy0 = 500.0 - tall / 2.0;
        // (Under the card, the menu darker still: the card reads on its own.)
        c.rect(geo.x(cx0), geo.y(cy0), geo.x(cx1), geo.y(cy0 + tall), INK, 0.85, true);
        c.glass_card((geo.x(cx0), geo.y(cy0), geo.x(cx1), geo.y(cy0 + tall)), geo, false);
        let mut yy = cy0 + 80.0;
        for l in &titles {
            c.text(geo.x(tx), geo.y(yy), l, big, white());
            yy += 58.0;
        }
        let ly = yy - 58.0 + 44.0;
        c.rect(geo.x(tx), geo.y(ly), geo.x(cx1 - 50.0), geo.y(ly) + line_t, white(), 0.12, true);
        let mut ty = ly + 48.0;
        for l in &texts {
            c.text(geo.x(tx), geo.y(ty), l, help_font, soft());
            ty += 39.0;
        }
        let mut right = geo.x(1884.0);
        right = foot_button(&mut c, geo, right, foot_mid, &v.words.no, 'B', v.pad, foot_px);
        right -= geo.s(36.0);
        foot_button(&mut c, geo, right, foot_mid, &v.words.yes, 'A', v.pad, foot_px);
    }
    Some((w, h, c.finish()))
}

// ------------------------------------------------------ the performance panel

/// The performance panel (`vx_gpu::overlay::perf`, F9; now the pipelines' progress at the top)
/// painted in this look, for the corner at `scale` (`vx_gpu::overlay` draws its own panels at it:
/// 3/4 at 96 DPI): a glass card as the menu's (with its shadow in a margin around it), the ReVIve
/// emblem over a thin line with what the panel is in spaced capitals at the right, a large
/// frame rate, labels and values in Segoe UI, the frame graph and the memory bars. Its size and
/// RGBA pixels, or none where GDI paints nothing (the plain panel is drawn then).
pub(super) fn paint_panel(panel: &vx_gpu::overlay::Panel, scale: f32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    use vx_gpu::overlay::{Band, Tone};
    // One at 96 DPI.
    let u = (scale / 0.75).max(0.5);
    let pad = 14.0 * u;
    // The shadow's room around the card.
    let o = (6.0 * u).ceil();
    let width = (360.0 * u).round();
    let heights: Vec<f32> = panel
        .rows
        .iter()
        .map(|r| match r.band {
            Band::Title => 34.0 * u,
            Band::Head => 50.0 * u,
            Band::Bars(_) => 44.0 * u,
            Band::Rule => 9.0 * u,
            Band::Meter { thick, .. } => (f32::from(thick) + 5.0) * u,
            Band::Plain | Band::Selected | Band::Centred => 22.0 * u,
        })
        .collect();
    let height = (heights.iter().sum::<f32>() + pad / 2.0).round();
    let (w, h) = ((width + 2.0 * o) as u32, (height + 2.0 * o) as u32);
    if w < 64 || h < 36 {
        return None;
    }
    let mut c = Canvas::new(w, h, vx_core::i18n::language().starts_with("zh"))?;
    c.glass_ground((o, o, o + width, o + height), 8.0 * u, u, 0.85, o);
    let body = |size: f32| -> Font { (BODY_FACE, (size * u).round().max(8.0) as u32, 400) };
    let semi = |size: f32| -> Font { (SEMI_FACE, (size * u).round().max(8.0) as u32, 600) };
    let columns = f32::from(panel.columns.max(1));
    let (left, right) = (o + pad, o + width - pad);
    let col_x = |col: u16| left + f32::from(col) / columns * (right - left);
    let colour = |t: Tone| -> Rgb {
        match t {
            Tone::Heading | Tone::Text => white(),
            Tone::Dim => dim_text(),
            Tone::Value => white(),
            Tone::Fixed => WARN,
            Tone::Now => (0x4E, 0xD4, 0x98),
            Tone::Later => (0xF2, 0xB2, 0x4C),
            Tone::Rgb([r, g, b]) => (r, g, b),
        }
    };
    let mut y = o;
    for (row, &rh) in panel.rows.iter().zip(&heights) {
        let mid = y + rh / 2.0;
        match &row.band {
            Band::Title => {
                c.emblem(left, mid, 18.0 * u);
                // The wordmark's spans (`vx_gpu::overlay::brand::spans`) are the emblem's; what
                // follows them (else after the first span) is held at the right.
                let wordmark = vx_gpu::overlay::brand::starts_with_wordmark(&row.spans);
                let skip = if wordmark { vx_gpu::overlay::brand::WORDMARK.len() } else { 1 };
                for s in row.spans.iter().skip(skip) {
                    let f = semi(11.0);
                    let tw = c.tracked_width(&s.text, f, 1.5 * u);
                    c.tracked(right - tw, mid, &s.text, f, dim_text(), 1.5 * u);
                }
                c.rect(left, y + rh - 1.5 * u, right, y + rh - 0.5 * u, white(), 0.10, true);
            }
            Band::Head => {
                // The rate large, what follows it smaller on its baseline, the time at the right.
                let mut x = left;
                let n = row.spans.len();
                for (i, s) in row.spans.iter().enumerate() {
                    if i == 0 {
                        let f = semi(36.0);
                        c.text(x, mid, &s.text, f, colour(s.tone));
                        x += c.width(&s.text, f) + 6.0 * u;
                    } else if i + 1 == n {
                        let f = semi(15.0);
                        let tw = c.width(&s.text, f);
                        c.text(right - tw, mid + 6.0 * u, &s.text, f, colour(s.tone));
                    } else {
                        let f = semi(12.0);
                        let text = s.text.to_uppercase();
                        x += c.tracked(x, mid + 8.0 * u, &text, f, colour(s.tone), 1.2 * u) + 5.0 * u;
                    }
                }
            }
            Band::Bars(bars) => {
                let base = y + rh - 3.0 * u;
                c.rect(left, base, right, base + 1.0 * u, white(), 0.12, true);
                if !bars.is_empty() {
                    let slot = (right - left) / bars.len() as f32;
                    for (i, &(tall, tone)) in bars.iter().enumerate() {
                        let bar = f32::from(tall) / 255.0 * (rh - 6.0 * u);
                        if bar <= 0.0 {
                            continue;
                        }
                        let x0 = left + i as f32 * slot;
                        let rgb = if tone == Tone::Fixed { WARN } else { soft() };
                        c.rect(x0, base - bar, x0 + (slot * 0.7).max(1.0), base, rgb, 0.9, true);
                    }
                }
            }
            Band::Rule => c.rect(left, mid - 0.5 * u, right, mid + 0.5 * u, white(), 0.10, true),
            Band::Meter { parts, mark, thick } => {
                let (top, bottom) = (y + 1.0 * u, y + 1.0 * u + f32::from(*thick) * u);
                let r = (bottom - top) / 2.0;
                let track = right - left;
                c.rounded((left, top, right, bottom), r, white(), 0.12);
                let mut at = 0.0f32;
                for &(len, [cr, cg, cb]) in parts {
                    let l = f32::from(len) / 65535.0 * track;
                    let x1 = (left + at + l).min(right);
                    // (Rounded at the track's ends only.)
                    let round = if at <= 0.0 || x1 >= right - 0.5 { r } else { 0.0 };
                    c.rounded((left + at, top, x1, bottom), round, (cr, cg, cb), 1.0);
                    at += l;
                }
                if let Some(m) = mark {
                    let x = left + f32::from(*m) / 65535.0 * track;
                    c.rect(x, y, x + 1.5 * u, y + rh, white(), 1.0, true);
                }
            }
            Band::Centred => {
                for s in &row.spans {
                    let f = body(14.0);
                    let tw = c.width(&s.text, f);
                    c.text((left + right - tw) / 2.0, mid, &s.text, f, colour(s.tone));
                }
            }
            Band::Plain | Band::Selected => {
                // The label at its column, the last span (a value) against the right edge.
                let n = row.spans.len();
                for (i, s) in row.spans.iter().enumerate() {
                    if i > 0 && i + 1 == n {
                        let f = semi(14.0);
                        let tw = c.width(&s.text, f);
                        c.text(right - tw, mid, &s.text, f, colour(s.tone));
                    } else {
                        let f = if s.tone == Tone::Heading { semi(14.0) } else { body(14.0) };
                        c.text(col_x(s.column), mid, &s.text, f, colour(s.tone));
                    }
                }
            }
        }
        y += rh;
    }
    Some((w, h, c.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untested_tabs() {
        assert_eq!(untested_tab("shadow_soft_shadows"), 1);
        assert_eq!(untested_tab("rt_local_shadows"), 1);
        assert_eq!(untested_tab("water_quality"), 3);
        assert_eq!(untested_tab("texture_distance_hd_models"), 2);
        assert_eq!(untested_tab("object_detail_distance"), 2);
        assert_eq!(untested_tab("lighting_quality"), 0);
    }

    #[test]
    fn controls_tab_includes_keyboard_driving_toggle() {
        let controls = LAYOUT
            .iter()
            .find(|(tab, _)| *tab == "look.tab.controls")
            .expect("controls tab");
        assert!(
            controls
                .1
                .iter()
                .any(|(_, items)| items.contains(&"*keyboard_driving"))
        );
    }

    fn sample(ask_reset: bool) -> View {
        let row = |label: &str, control| Line::Row {
            label: label.into(),
            value: "b".into(),
            values: vec!["a".into(), "b".into()],
            control,
            dim: false,
            pending: true,
        };
        View {
            chinese: false,
            title: "REVIVE SETTINGS".into(),
            tabs: (0..7).map(|i| format!("TAB NUMBER {i}")).collect(),
            tab: 5,
            lines: vec![Line::Heading("H".into()), row("one", Control::Choice), row("two", Control::Switch(true))],
            picked: 1,
            help_title: "T".into(),
            help_text: "some help text that wraps".into(),
            options: vec![("a".into(), true), ("b".into(), false)],
            choosing: None,
            notes: vec!["note\tplain".into()],
            foot_note: Some("pending".into()),
            pad: false,
            ask_reset,
            see: 20,
            text: 1.0,
            words: Words {
                options: "Options".into(),
                buttons: [('Y', "RESET ALL"), ('X', "RESET"), ('T', "TAB"), ('A', "SELECT"), ('B', "BACK")].map(|(k, w)| (w.to_owned(), k)),
                reset_title: "RESET?".into(),
                reset_text: "text".into(),
                yes: "YES".into(),
                no: "NO".into(),
            },
        }
    }

    #[test]
    fn paints() {
        for ask in [false, true] {
            let (w, h, px) = paint(&sample(ask), 1280, 720).expect("painted");
            assert_eq!(px.len(), (w * h) as usize);
            assert!(px.iter().any(|p| p[3] == 255));
        }
        // The background is see-through.
        let (_, _, px) = paint(&sample(false), 1280, 720).unwrap();
        assert!(px.iter().any(|p| p[3] == 204));
    }

    /// A menu as a game shows it: a tab of real-looking rows with the cursor on one, its help
    /// and its values; `choosing` opens the list of values (the cursor on one of them).
    fn realistic(tab: usize, picked: usize, choosing: Option<usize>, ask_reset: bool) -> View {
        let row = |label: &str, value: &str, values: &[&str], control, dim: bool, pending: bool| Line::Row {
            label: label.into(),
            value: value.into(),
            values: values.iter().map(|v| (*v).to_owned()).collect(),
            control,
            dim,
            pending,
        };
        let mut v = sample(ask_reset);
        v.title = "REVIVE SETTINGS".into();
        v.tabs = ["DISPLAY", "UPSCALING", "QUALITY", "SHADOWS", "TEXTURES", "WATER", "CONTROLS", "MENU"]
            .map(String::from)
            .to_vec();
        v.tab = tab;
        v.lines = vec![
            Line::Heading("SCREEN".into()),
            row("Window mode", "Fullscreen", &["Windowed", "Borderless", "Fullscreen"], Control::Choice, false, false),
            row("Frame-rate cap", "60 fps", &["30 fps", "60 fps", "120 fps", "Unlimited"], Control::Choice, false, false),
            row("Vertical sync", "", &[], Control::Switch(true), false, false),
            row("HDR output", "", &[], Control::Switch(false), true, false),
            Line::Heading("UPSCALING".into()),
            row("Upscaler", "DLSS", &["Off", "FSR", "XeSS", "DLSS"], Control::Choice, false, true),
            row("Quality", "Quality · 1707 × 960", &["Ultra performance", "Performance", "Balanced", "Quality", "Native"], Control::Choice, false, false),
            row("Frame generation", "", &[], Control::Switch(true), false, true),
            row("Sharpening", "0.35", &["0", "0.15", "0.35", "0.5", "0.75"], Control::Choice, false, false),
        ];
        v.picked = picked;
        v.help_title = "FRAME-RATE CAP".into();
        v.help_text = "The most frames a second the game draws. A steady cap feels smoother than a high one that \
                       comes and goes; 60 is what the console aimed for."
            .into();
        v.options = vec![("30 fps".into(), false), ("60 fps".into(), true), ("120 fps".into(), false), ("Unlimited".into(), false)];
        v.choosing = choosing;
        v.notes = if choosing.is_some() {
            vec!["Above 60 fps some scripted scenes run fast.\tThe console version never went past 60.".into()]
        } else {
            Vec::new()
        };
        v.foot_note = (tab == 1).then(|| "Changes marked with a dot take effect at the next start.".into());
        v.see = 20;
        v.words.buttons =
            [('Y', "RESET ALL"), ('X', "DEFAULT"), ('T', "SWITCH TAB"), ('A', "SELECT"), ('B', "BACK")].map(|(k, w)| (w.to_owned(), k));
        v.words.reset_title = "RESET THIS TAB?".into();
        v.words.reset_text = "Every option of this tab goes back to its default. Options that take effect at the next start \
                              wait for it."
            .into();
        v
    }

    /// A made-up game frame (as `vx_gpu`'s HUD previews): bright midday haze over sand, or a dark
    /// night street.
    fn backdrop(bright: bool, w: u32, h: u32) -> Vec<[u8; 3]> {
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
                let n = ((x * 7 + y * 13) % 23) as f32;
                let rgb: [f32; 3] = if bright {
                    if fy < 0.55 {
                        let haze = (1.0 - ((fx - 0.2).powi(2) + (fy - 0.08).powi(2)).sqrt() * 1.5).max(0.0);
                        [196.0 + 36.0 * fy, 218.0 + 24.0 * fy, 246.0].map(|v| v + (255.0 - v) * haze)
                    } else {
                        [214.0 + n, 198.0 + n, 164.0 + n * 0.5]
                    }
                } else if fy < 0.5 {
                    [10.0 + 14.0 * fy, 12.0 + 10.0 * fy, 26.0 + 30.0 * fy]
                } else if (x / 41 + y / 29) % 17 == 0 && n > 15.0 {
                    if x % 2 == 0 { [255.0, 40.0, 160.0] } else { [40.0, 220.0, 255.0] }
                } else {
                    [16.0 + n * 0.5, 16.0 + n * 0.5, 20.0 + n * 0.5]
                };
                rgb.map(|v| v.clamp(0.0, 255.0) as u8)
            })
            .collect()
    }

    /// `px` (straight RGBA, `w` wide) blended over `frame` (as wide) at `(x0, y0)`.
    fn over(frame: &mut [[u8; 3]], fw: u32, px: &[[u8; 4]], w: u32, (x0, y0): (u32, u32)) {
        for (i, p) in px.iter().enumerate() {
            let (x, y) = (x0 + i as u32 % w, y0 + i as u32 / w);
            let d = &mut frame[(y * fw + x) as usize];
            let a = u32::from(p[3]);
            *d = std::array::from_fn(|n| ((u32::from(p[n]) * a + u32::from(d[n]) * (255 - a)) / 255) as u8);
        }
    }

    /// An RGB picture as a PNG file (stored, not compressed: no dependency for a test).
    fn png(w: u32, h: u32, px: &[[u8; 3]]) -> Vec<u8> {
        fn crc(data: &[u8]) -> u32 {
            let mut c = !0u32;
            for &b in data {
                c ^= u32::from(b);
                for _ in 0..8 {
                    c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                }
            }
            !c
        }
        let chunk = |out: &mut Vec<u8>, kind: &[u8], data: &[u8]| {
            out.extend((data.len() as u32).to_be_bytes());
            let mut body = kind.to_vec();
            body.extend_from_slice(data);
            out.extend_from_slice(&body);
            out.extend(crc(&body).to_be_bytes());
        };
        let mut raw = Vec::with_capacity((w * h * 3 + h) as usize);
        for row in px.chunks_exact(w as usize) {
            raw.push(0);
            raw.extend(row.iter().flatten());
        }
        let mut z = vec![0x78, 0x01];
        let blocks = raw.chunks(65_535).count();
        for (i, block) in raw.chunks(65_535).enumerate() {
            z.push(u8::from(i + 1 == blocks));
            z.extend((block.len() as u16).to_le_bytes());
            z.extend((!(block.len() as u16)).to_le_bytes());
            z.extend_from_slice(block);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in &raw {
            a = (a + u32::from(byte)) % 65_521;
            b = (b + a) % 65_521;
        }
        z.extend((b << 16 | a).to_be_bytes());
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend(w.to_be_bytes());
        ihdr.extend(h.to_be_bytes());
        ihdr.extend([8, 2, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &z);
        chunk(&mut out, b"IEND", &[]);
        out
    }

    /// The time left stands in the middle of the progress panel, and no language's runs out of it.
    #[test]
    fn a_centred_row_is_in_the_middle() {
        use vx_gpu::overlay::{Band, Panel, Row, Span, Tone};
        for text in ["About 6 min left", "Tiempo restante: unos 100 min", "剩余不到 1 分钟"] {
            let row = |spans| Row { band: Band::Centred, spans };
            let paint = |spans| paint_panel(&Panel { columns: 40, rows: vec![row(spans)] }, 1.5).expect("painted");
            let (w, _, empty) = paint(Vec::new());
            let (_, _, full) = paint(vec![Span { column: 0, text: text.into(), tone: Tone::Dim }]);
            let inked: Vec<usize> = (0..full.len()).filter(|&i| full[i] != empty[i]).map(|i| i % w as usize).collect();
            let (first, last) = (*inked.iter().min().expect("ink"), *inked.iter().max().unwrap());
            let (left, right) = (first as i32, w as i32 - 1 - last as i32);
            assert!((left - right).abs() <= 6 && left > 20, "{text}: {left} px left of it, {right} px right");
        }
    }

    /// PNG pictures of the menu over a bright and a dark frame (a tab with a row picked, the
    /// list of a row's values open, the reset question) and of the pipelines' progress panel,
    /// written where `REVIVE_MENU_PREVIEWS` says (nothing is written without it).
    #[test]
    fn menu_previews() {
        let Some(dir) = std::env::var_os("REVIVE_MENU_PREVIEWS") else { return };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("the folder");
        let shots = [
            ("menu-main", realistic(0, 2, None, false), (1920, 1080)),
            ("menu-values-open", realistic(1, 7, Some(2), false), (1920, 1080)),
            ("menu-reset", realistic(0, 2, None, true), (1920, 1080)),
            ("menu-main-720p", realistic(0, 3, None, false), (1280, 720)),
        ];
        for (name, view, (w, h)) in shots {
            let (pw, ph, px) = paint(&view, w, h).expect("painted");
            for bright in [true, false] {
                let mut frame = backdrop(bright, w, h);
                over(&mut frame, w, &px, pw, (0, 0));
                let _ = ph;
                let bg = if bright { "bright" } else { "dark" };
                std::fs::write(dir.join(format!("{name}-{bg}.png")), png(w, h, &frame)).expect("written");
            }
        }
        // The pipelines' progress panel at the top, as `vx_gpu::pipeline` shows it.
        use vx_gpu::overlay::{Band, Panel, Row, Span, Tone};
        let span = |column: u16, text: &str, tone: Tone| Span { column, text: text.into(), tone };
        let progress = Panel {
            columns: 40,
            rows: vec![
                Row {
                    band: Band::Title,
                    spans: vx_gpu::overlay::brand::spans(0).into_iter().chain([span(21, "COMPILING PIPELINES", Tone::Dim)]).collect(),
                },
                Row { band: Band::Plain, spans: vec![span(0, "42%", Tone::Heading), span(27, "37470 / 89215", Tone::Value)] },
                Row { band: Band::Meter { parts: vec![(27525, skin().accent)], mark: None, thick: 4 }, spans: Vec::new() },
                Row { band: Band::Centred, spans: vec![span(0, "About 6 min left", Tone::Dim)] },
            ],
        };
        let (pw, ph, px) = paint_panel(&progress, 1.0).expect("painted");
        for bright in [true, false] {
            let (w, h) = (pw + 96, ph + 64);
            let mut frame = backdrop(bright, w, h);
            over(&mut frame, w, &px, pw, (48, 32));
            let bg = if bright { "bright" } else { "dark" };
            std::fs::write(dir.join(format!("progress-panel-{bg}.png")), png(w, h, &frame)).expect("written");
        }
    }

    /// How long the menu's picture takes to paint at three outputs (it is painted again at each
    /// key press, not each frame).
    #[test]
    #[ignore = "a timing; run with --ignored --nocapture in an optimised build"]
    fn menu_raster_cost() {
        for (w, h) in [(1920u32, 1080u32), (2560, 1440), (3840, 2160)] {
            for (name, view) in [("main", realistic(0, 2, None, false)), ("values-open", realistic(1, 7, Some(2), false))] {
                std::hint::black_box(paint(&view, w, h));
                let n = 12;
                let t = std::time::Instant::now();
                for _ in 0..n {
                    std::hint::black_box(paint(&view, w, h));
                }
                let ms = t.elapsed().as_secs_f64() * 1e3 / f64::from(n);
                println!("menu raster {w}x{h} {name:<12} {ms:>7.2} ms");
            }
        }
    }

    /// A picture of the look in `REVIVE_MENU_SHOT` (a .ppm file), to compare with Darner's.
    #[test]
    #[ignore = "writes a picture; run with REVIVE_MENU_SHOT"]
    fn look_picture() {
        let Some(path) = std::env::var_os("REVIVE_MENU_SHOT") else { return };
        let (w, h, px) = paint(&sample(false), 1920, 1080).unwrap();
        let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
        for p in px {
            ppm.extend_from_slice(&p[..3]);
        }
        std::fs::write(path, ppm).unwrap();
    }

    /// A picture of the performance panel in this look in `REVIVE_PERF_SHOT` (a .ppm file).
    #[test]
    #[ignore = "writes a picture; run with REVIVE_PERF_SHOT"]
    fn perf_picture() {
        use vx_gpu::overlay::{Band, Panel, Row, Span, Tone};
        let Some(path) = std::env::var_os("REVIVE_PERF_SHOT") else { return };
        let span = |column: u16, text: &str, tone: Tone| Span { column, text: text.into(), tone };
        let line = |label: &str, value: &str| Row { band: Band::Plain, spans: vec![span(0, label, Tone::Dim), span(18, value, Tone::Value)] };
        let bars = (0..120u32).map(|i| ((90 + (i * 37) % 60) as u8, if i % 29 == 0 { Tone::Fixed } else { Tone::Value })).collect();
        let panel = Panel {
            columns: 30,
            rows: vec![
                Row { band: Band::Title, spans: vx_gpu::overlay::brand::spans(0).into_iter().chain([span(19, "PERFORMANCE", Tone::Dim)]).collect() },
                Row { band: Band::Head, spans: vec![span(0, "41", Tone::Heading), span(5, "fps", Tone::Dim), span(23, "24.3 ms", Tone::Value)] },
                Row { band: Band::Bars(bars), spans: Vec::new() },
                line("1% low", " 31 fps   32.3 ms"),
                line("0.1% low", " 28 fps   35.7 ms"),
                line("longest", " 21 fps   47.6 ms"),
                Row { band: Band::Rule, spans: Vec::new() },
                line("GPU", "86%  0.3 MB/frame"),
                line("RAM", "9.8 GB"),
                line("VRAM", "11.2 / 14.8 GB"),
                Row { band: Band::Meter { parts: vec![(30000, skin().accent), (12000, [242, 242, 246]), (8000, [168, 170, 182])], mark: Some(58000), thick: 4 }, spans: Vec::new() },
                Row { band: Band::Plain, spans: vec![span(0, "Streamed", Tone::Rgb(skin().accent)), span(24, "5.2 GB", Tone::Text)] },
                Row { band: Band::Meter { parts: vec![(30000, skin().accent)], mark: None, thick: 2 }, spans: Vec::new() },
                line("Pipelines", "89215"),
            ],
        };
        let shot = |panel: &Panel, path: &std::path::Path| {
            let (w, h, px) = paint_panel(panel, 1.5).unwrap();
            let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
            for p in px {
                // Over black, as the panel's alpha would show it over a dark frame.
                let a = u16::from(p[3]);
                ppm.extend(p[..3].iter().map(|&v| (u16::from(v) * a / 255) as u8));
            }
            std::fs::write(path, ppm).unwrap();
        };
        let path = std::path::PathBuf::from(path);
        shot(&panel, &path);
        // And the pipelines' progress panel (`vx_gpu::pipeline` `progress_panel`) beside it.
        let progress = Panel {
            columns: 40,
            rows: vec![
                Row {
                    band: Band::Title,
                    spans: vx_gpu::overlay::brand::spans(0).into_iter().chain([span(21, "COMPILING PIPELINES", Tone::Dim)]).collect(),
                },
                Row { band: Band::Plain, spans: vec![span(0, "42%", Tone::Heading), span(27, "37470 / 89215", Tone::Value)] },
                Row { band: Band::Meter { parts: vec![(27525, skin().accent)], mark: None, thick: 4 }, spans: Vec::new() },
            ],
        };
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        shot(&progress, &path.with_file_name(format!("{stem}-progress.ppm")));
    }
}
