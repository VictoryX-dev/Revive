//! The Game settings page's Performance HUD view: every option of the in-game performance HUD
//! (F9), kept as `hud_*` keys in the menu's own file (`menu_style.ini`) as the F10 menu keeps
//! them, with a preview of where it sits (drag it to move it) and the editor of the custom
//! preset's widget list.
//!
//! The keys, values, defaults, presets and placement are the runtime's own: its
//! `vx-gpu/src/overlay/hud/config.rs` is compiled here as it is (`crate::hud_config`).

// The web launcher (launcher-web) compiles this file without its egui view (`--cfg revive_web`).
#![cfg_attr(revive_web, allow(dead_code, unused_imports))]

use std::collections::BTreeMap;

#[cfg(not(revive_web))]
use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, pos2, vec2};

use crate::gamesettings::Ini;
use crate::hud_config::{
    ACCENTS, Accent, Anchor, Config, Orientation, Preset, RANGES, Theme, Widget, legacy_key, place, widgets_text,
};
#[cfg(not(revive_web))]
use crate::theme::{self, FAINT, GREEN, MUTED, WHITE, YELLOW};

/// How an option is edited.
pub enum Kind {
    /// One of these values (as kept, and their names).
    Choice(&'static [(&'static str, &'static str)]),
    /// A number in its range (`hud_config::RANGES`), with its unit.
    Number(&'static str),
    Switch,
    Widgets,
    Accent,
    /// The warning's rate: auto (half the target) or a number.
    Warn,
}

/// One `hud_*` key of the menu's file.
pub struct HudOption {
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: Kind,
}

const PRESETS: &[(&str, &str)] = &[
    ("minimal", "Minimal: FPS only, small"),
    ("compact", "Compact: FPS, frame time and 1% low in one row"),
    ("standard", "Standard: key metrics and the frame-time graph"),
    ("detailed", "Detailed: everything"),
    ("benchmark", "Benchmark: FPS, lows, min/avg/max and the graph"),
    ("custom", "Custom: your own list (below)"),
];

const LAYOUTS: &[(&str, &str)] = &[
    ("auto", "the preset's own"),
    ("horizontal", "bar (across)"),
    ("vertical", "panel (down)"),
];

const ANCHORS: &[(&str, &str)] = &[
    ("top-left", "top left"),
    ("top", "top"),
    ("top-right", "top right"),
    ("left", "left"),
    ("center", "centre"),
    ("right", "right"),
    ("bottom-left", "bottom left"),
    ("bottom", "bottom"),
    ("bottom-right", "bottom right"),
];

const THEMES: &[(&str, &str)] = &[
    // The brand theme; the runtime still reads the old key `victoryx` as it.
    ("revive", "ReVIve red"),
    ("graphite", "graphite mono"),
    ("contrast", "high contrast"),
    ("text", "text only (no background)"),
    ("wine", "wine"),
    ("brown", "brown"),
];

const REFRESHES: &[(&str, &str)] = &[
    ("1", "1 a second"),
    ("2", "2 a second"),
    ("4", "4 a second"),
    ("10", "10 a second"),
];

/// Every option of the HUD, in `hud_config::KEYS`' order.
pub const OPTIONS: [HudOption; 17] = [
    HudOption {
        key: "hud_preset",
        label: "Preset",
        help: "What the HUD shows. Shift+F9 goes through the presets while playing (for that run).",
        kind: Kind::Choice(PRESETS),
    },
    HudOption {
        key: "hud_widgets",
        label: "Custom widgets",
        help: "The custom preset's metrics, top to bottom (left to right in a bar). Changing the list picks the \
               custom preset.",
        kind: Kind::Widgets,
    },
    HudOption {
        key: "hud_layout",
        label: "Layout",
        help: "A panel of rows down, or one bar across. The preset's own: minimal and compact in a bar, the others \
               in a panel.",
        kind: Kind::Choice(LAYOUTS),
    },
    HudOption {
        key: "hud_anchor",
        label: "Position",
        help: "Where the HUD is held: a corner, the middle of an edge, or the centre. Drag it in the preview to \
               move it.",
        kind: Kind::Choice(ANCHORS),
    },
    HudOption {
        key: "hud_offset_x",
        label: "Move across",
        help: "Pixels of the screen to the right of its position (left below zero).",
        kind: Kind::Number(" px"),
    },
    HudOption {
        key: "hud_offset_y",
        label: "Move down",
        help: "Pixels of the screen down from its position (up below zero).",
        kind: Kind::Number(" px"),
    },
    HudOption {
        key: "hud_scale",
        label: "Size",
        help: "How large the HUD and its letters are (100% at 1080 lines grows with the screen).",
        kind: Kind::Number("%"),
    },
    HudOption {
        key: "hud_theme",
        label: "Theme",
        help: "The HUD's colours. High contrast stays at least 95% solid; text only has no background.",
        kind: Kind::Choice(THEMES),
    },
    HudOption {
        key: "hud_accent",
        label: "Accent colour",
        help: "The accent bar, the header and the graph's target line: the theme's own, a named colour, or any \
               #RRGGBB.",
        kind: Kind::Accent,
    },
    HudOption {
        key: "hud_opacity",
        label: "Background opacity",
        help: "How solid the HUD's background is.",
        kind: Kind::Number("%"),
    },
    HudOption {
        key: "hud_radius",
        label: "Corner radius",
        help: "How round the HUD's corners are, in pixels at 1080 lines.",
        kind: Kind::Number(" px"),
    },
    HudOption {
        key: "hud_accent_bar",
        label: "Accent bar",
        help: "A thin bar of the accent colour along the top of the panel (the left of a bar).",
        kind: Kind::Switch,
    },
    HudOption {
        key: "hud_header",
        label: "Header",
        help: "The REVIVE header with the preset's name over the panel.",
        kind: Kind::Switch,
    },
    HudOption {
        key: "hud_colors",
        label: "Colour by target",
        help: "Figures white; amber more than a tenth under the target, red under the warning's rate (and for VRAM near or past its budget).",
        kind: Kind::Switch,
    },
    HudOption {
        key: "hud_fps_target",
        label: "Target frame rate",
        help: "The rate the HUD reads as good; the graph draws its frame time as a dashed line.",
        kind: Kind::Number(" FPS"),
    },
    HudOption {
        key: "hud_fps_warn",
        label: "Warning frame rate",
        help: "Under this rate figures read red (auto: half the target).",
        kind: Kind::Warn,
    },
    HudOption {
        key: "hud_refresh",
        label: "Refresh",
        help: "How often the figures and the graph are made anew. More often costs a little more processor time \
               (never the card's).",
        kind: Kind::Choice(REFRESHES),
    },
];

/// The option of `key` (`hud_preset`, ...).
pub fn option(key: &str) -> Option<&'static HudOption> {
    OPTIONS.iter().find(|o| o.key == key)
}

/// The HUD's options as a menu file stands for them: r6's panel keys (`panel_corner` and the
/// like) first, then the HUD's own, as the runtime reads them.
pub fn from_ini(ini: &Ini) -> Config {
    let mut c = Config::default();
    for old in ["panel_corner", "panel_scale", "panel_opacity", "panel_color"] {
        if let Some(v) = ini.get(old) {
            c.legacy(old, v);
        }
    }
    for o in &OPTIONS {
        if let Some(v) = ini.get(o.key) {
            c.set(o.key, v);
        }
    }
    c
}

/// `key = value` in the menu's file, as the F10 menu writes it: the default takes the key out,
/// and the r6 key it took over goes.
pub fn set_in(ini: &mut Ini, key: &str, value: &str) {
    if let Some(old) = legacy_key(key) {
        ini.remove(old);
    }
    if value.trim().is_empty() || Config::default().get(key).as_deref() == Some(value) {
        ini.remove(key);
    } else {
        ini.set(key, value, None);
    }
}

/// Core HUD keys shown directly in the main card.
pub(crate) const HUD_CORE: &[&str] = &["hud_preset", "hud_layout", "hud_anchor", "hud_scale", "hud_theme"];

/// The view: live preview + core HUD controls, with appearance & metrics fine-tuning folded cleanly.
#[cfg(not(revive_web))]
pub fn page(ui: &mut egui::Ui, menu: &Ini, pending: &mut BTreeMap<&'static str, String>, path: &str) {
    let saved = from_ini(menu);
    let mut now = saved.clone();
    for (k, v) in pending.iter().filter(|(k, _)| k.starts_with("hud_")) {
        now.set(k, v);
    }
    let mut changes: Vec<(&'static str, String)> = Vec::new();
    theme::card(ui, |ui| {
        theme::heading(ui, "Performance HUD");
        ui.add(
            egui::Label::new(
                RichText::new(
                    "In-game performance overlay (F9 toggles, Shift+F9 cycles presets). Drag the HUD in the preview to reposition.",
                )
                .size(12.5)
                .color(MUTED),
            )
            .wrap(),
        );
        ui.add_space(10.0);
        preview(ui, &now, &mut changes);
        ui.add_space(12.0);
        let core: Vec<&'static HudOption> = OPTIONS.iter().filter(|o| HUD_CORE.contains(&o.key)).collect();
        for (idx, o) in core.iter().enumerate() {
            row(
                ui,
                o,
                &now,
                pending.contains_key(o.key),
                &mut changes,
                idx + 1 < core.len(),
            );
        }
    });

    let extra: Vec<&'static HudOption> = OPTIONS.iter().filter(|o| !HUD_CORE.contains(&o.key)).collect();
    let extra_pending = extra.iter().filter(|o| pending.contains_key(o.key)).count();
    let default_open = now.preset == Preset::Custom || extra_pending > 0;
    let summary = if now.preset == Preset::Custom {
        format!("Custom preset · {} widgets", now.widgets.len())
    } else {
        "Offsets, opacity, accent, FPS targets, widgets".to_owned()
    };
    crate::gamepage::collapsible_card(
        ui,
        "hud-customize",
        "Customize Appearance & Metrics",
        &summary,
        default_open,
        |ui| {
            ui.label(
                RichText::new(format!("Menu file: {path}"))
                    .small()
                    .monospace()
                    .color(FAINT),
            );
            ui.add_space(8.0);
            for (idx, o) in extra.iter().enumerate() {
                row(
                    ui,
                    o,
                    &now,
                    pending.contains_key(o.key),
                    &mut changes,
                    idx + 1 < extra.len(),
                );
            }
        },
    );

    for (key, value) in changes {
        if !now.set(key, &value) {
            continue;
        }
        let Some(canonical) = now.get(key) else { continue };
        if saved.get(key).as_deref() == Some(canonical.as_str()) {
            pending.remove(key);
        } else {
            pending.insert(key, canonical);
        }
    }
}

#[cfg(not(revive_web))]
fn row(
    ui: &mut egui::Ui,
    o: &'static HudOption,
    now: &Config,
    pending: bool,
    changes: &mut Vec<(&'static str, String)>,
    divider: bool,
) {
    let value = now.get(o.key).unwrap_or_default();
    let id = ui.make_persistent_id(("hud-row", o.key));
    let badge = pending.then_some(("Unsaved", YELLOW));
    crate::gamepage::menu_row(ui, id, o.label, o.help, badge, pending, |ui, _hot| match &o.kind {
        Kind::Choice(values) => {
            let name = |v: &str| {
                values
                    .iter()
                    .find(|(x, _)| *x == v)
                    .map_or(v.to_owned(), |(_, n)| (*n).to_owned())
            };
            egui::ComboBox::from_id_salt(("hud", o.key))
                .selected_text(name(&value))
                .width(220.0)
                .show_ui(ui, |ui| {
                    for (v, n) in *values {
                        let default = Config::default().get(o.key).as_deref() == Some(*v);
                        let label = if default {
                            format!("{n} (default)")
                        } else {
                            (*n).to_owned()
                        };
                        if theme::option(ui, value == *v, label).clicked() {
                            changes.push((o.key, (*v).to_owned()));
                        }
                    }
                });
        }
        Kind::Number(unit) => {
            let (_, least, most) = RANGES
                .iter()
                .find(|r| o.key.ends_with(r.0))
                .copied()
                .unwrap_or(("", 0, 100));
            let mut v: i32 = value.parse().unwrap_or(0);
            let speed = if most - least > 1000 { 2.0 } else { 0.5 };
            let default = Config::default().get(o.key).unwrap_or_default();
            if value != default && ui.add(theme::small("Reset")).clicked() {
                changes.push((o.key, default));
            }
            let r = ui.add(
                egui::DragValue::new(&mut v)
                    .range(least..=most)
                    .speed(speed)
                    .suffix(*unit),
            );
            if r.changed() {
                changes.push((o.key, v.to_string()));
            }
        }
        Kind::Switch => {
            let mut on = value == "1";
            let word = if on { "On" } else { "Off" };
            if ui.checkbox(&mut on, word).changed() {
                changes.push((o.key, if on { "1" } else { "0" }.to_owned()));
            }
        }
        Kind::Warn => {
            if let Some(mut v) = now.fps_warn
                && ui
                    .add(egui::DragValue::new(&mut v).range(5..=1000).speed(0.5).suffix(" FPS"))
                    .changed()
            {
                changes.push((o.key, v.to_string()));
            }
            let mut auto = now.fps_warn.is_none();
            if ui.checkbox(&mut auto, "Auto").changed() {
                let v = if auto {
                    "auto".to_owned()
                } else {
                    now.warn_fps().max(5).to_string()
                };
                changes.push((o.key, v));
            }
        }
        Kind::Accent => accent(ui, o.key, now, changes),
        Kind::Widgets => {
            let shown = if now.preset == Preset::Custom {
                "active"
            } else {
                "custom preset"
            };
            ui.label(
                RichText::new(format!("{} widgets ({shown})", now.widgets.len()))
                    .size(12.5)
                    .color(MUTED),
            );
        }
    })
    .on_hover_text(format!("{} in menu_style.ini", o.key));
    if matches!(o.kind, Kind::Widgets) {
        ui.add_space(4.0);
        widgets(ui, now, changes);
        ui.add_space(4.0);
    }
    let _ = divider;
}

/// The accent: the theme's, a named colour, or `#RRGGBB` typed in.
#[cfg(not(revive_web))]
fn accent(ui: &mut egui::Ui, key: &'static str, now: &Config, changes: &mut Vec<(&'static str, String)>) {
    let current = now.accent.key();
    egui::ComboBox::from_id_salt(("hud", key))
        .selected_text(&current)
        .width(140.0)
        .show_ui(ui, |ui| {
            if theme::option(ui, now.accent == Accent::Theme, "the theme's own (default)").clicked() {
                changes.push((key, "auto".into()));
            }
            for (name, _) in ACCENTS {
                if theme::option(ui, current == name, name).clicked() {
                    changes.push((key, name.to_owned()));
                }
            }
        });
    let colour = now.palette().accent;
    let (swatch, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
    ui.painter().rect_filled(swatch, CornerRadius::same(3), rgb(colour));
    let id = ui.make_persistent_id("hud-accent-hex");
    let mut text: String = ui
        .data(|d| d.get_temp(id))
        .unwrap_or_else(|| format!("#{:02x}{:02x}{:02x}", colour[0], colour[1], colour[2]));
    let r = ui.add(
        egui::TextEdit::singleline(&mut text)
            .desired_width(80.0)
            .hint_text("#RRGGBB"),
    );
    if r.changed() {
        ui.data_mut(|d| d.insert_temp(id, text.clone()));
    }
    if r.lost_focus() {
        if Accent::parse(&text).is_some() {
            changes.push((key, text.trim().to_owned()));
        }
        ui.data_mut(|d| d.remove::<String>(id));
    }
}

/// The custom list: the widgets shown in their order (up, down, out), then the others to add.
#[cfg(not(revive_web))]
fn widgets(ui: &mut egui::Ui, now: &Config, changes: &mut Vec<(&'static str, String)>) {
    let mut list = now.widgets.clone();
    let mut changed = false;
    let open = now.preset == Preset::Custom;
    let header = egui::CollapsingHeader::new(RichText::new("Edit the custom list").color(WHITE))
        .id_salt("hud-widgets")
        .open(open.then_some(true))
        .default_open(open);
    header.show(ui, |ui| {
        let n = list.len();
        let mut action: Option<(usize, i32)> = None;
        for (i, w) in list.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{:>2}.", i + 1)).monospace().color(FAINT));
                ui.allocate_ui_with_layout(
                    vec2(230.0, 20.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_width(230.0);
                        ui.label(RichText::new(w.name()).color(WHITE));
                    },
                );
                if ui.add_enabled(i > 0, theme::small("up")).clicked() {
                    action = Some((i, -1));
                }
                if ui.add_enabled(i + 1 < n, theme::small("down")).clicked() {
                    action = Some((i, 1));
                }
                if ui.add_enabled(n > 1, theme::small("remove")).clicked() {
                    action = Some((i, 0));
                }
            });
        }
        if let Some((i, step)) = action {
            match step {
                0 => {
                    list.remove(i);
                }
                s => list.swap(i, (i as i32 + s) as usize),
            }
            changed = true;
        }
        let missing: Vec<Widget> = Widget::ALL.into_iter().filter(|w| !list.contains(w)).collect();
        if !missing.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Add:").color(MUTED));
                for w in missing {
                    if ui.add(theme::small(w.name())).clicked() {
                        list.push(w);
                        changed = true;
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            for p in [Preset::Compact, Preset::Standard, Preset::Detailed, Preset::Benchmark] {
                if ui.add(theme::small(&format!("start from {}", p.name()))).clicked() {
                    list = p.widgets().to_vec();
                    changed = true;
                }
            }
        });
    });
    if changed {
        changes.push(("hud_widgets", widgets_text(&list)));
        if now.preset != Preset::Custom {
            changes.push(("hud_preset", "custom".into()));
        }
    }
}

#[cfg(not(revive_web))]
fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// The HUD's size on a 1080-line screen at 100 %, about (the runtime measures its text).
pub(crate) fn size_at_1080(c: &Config) -> (f32, f32) {
    let widgets = c.widgets_now();
    if c.orientation_now() == Orientation::Horizontal {
        let cell = |w: &Widget| match w {
            Widget::Fps => 96.0,
            Widget::MinMaxAvg => 170.0,
            Widget::Resolution => 170.0,
            Widget::Graph => 64.0,
            Widget::FrameTime => 60.0,
            Widget::Upscaler | Widget::Vram => 120.0,
            Widget::VramPools => 0.0,
            _ => 95.0,
        };
        let spark = if c.preset == Preset::Compact { 64.0 + 15.0 } else { 0.0 };
        let cells: f32 = widgets.iter().map(cell).sum();
        (
            cells + 15.0 * widgets.len().saturating_sub(1) as f32 + 52.0 + spark,
            32.0,
        )
    } else {
        // As the runtime lays it out (`paint.rs`, `px`): the frame time beside the rate, the
        // longest frame under the 0.1 % low, a line under the graph, about six pools.
        let row = |w: &Widget| match w {
            Widget::Fps => 46.0,
            Widget::FrameTime if widgets.contains(&Widget::Fps) => 0.0,
            Widget::Graph => 42.0,
            Widget::Vram => 27.0,
            Widget::Ram | Widget::Low01 => 38.0,
            Widget::VramPools => 120.0,
            _ => 19.0,
        };
        let header = if c.header { 28.0 } else { 0.0 };
        (272.0, 20.0 + header + 7.0 + widgets.iter().map(row).sum::<f32>())
    }
}

/// A picture of a 16:9 screen with the HUD where it goes, roughly as it looks; dragging it moves
/// it, and dropped it is held at the nearest of the nine places.
#[cfg(not(revive_web))]
fn preview(ui: &mut egui::Ui, c: &Config, changes: &mut Vec<(&'static str, String)>) {
    let w = ui.available_width().min(560.0);
    let h = w * 9.0 / 16.0;
    let (screen, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let painter = ui.painter_at(screen);
    // A made-up game: sky over ground.
    let horizon = screen.top() + h * 0.55;
    theme::gradient_v(
        &painter,
        egui::Rect::from_min_max(screen.min, pos2(screen.right(), horizon)),
        rgb([86, 128, 186]),
        rgb([196, 210, 230]),
    );
    painter.rect_filled(
        egui::Rect::from_min_max(pos2(screen.left(), horizon), screen.max),
        CornerRadius::ZERO,
        rgb([84, 96, 62]),
    );
    painter.rect_stroke(
        screen,
        CornerRadius::ZERO,
        Stroke::new(1.0, theme::LINE),
        egui::StrokeKind::Inside,
    );
    // The output as the runtime places it: 1920 x 1080 pixels, this many of ours each.
    let s = h / 1080.0;
    let k = f32::from(c.scale) / 100.0;
    let (bw, bh) = size_at_1080(c);
    let size = ((bw * k).round() as u32, (bh * k).round() as u32);
    // (The runtime holds it this far in from the edges: `vx-gpu` `overlay.rs`, `blended`.)
    let margin = (14 * 1080u32).div_ceil(941);
    let (x, y) = place(c.anchor, c.offset, size, (1920, 1080), margin);
    let hud = egui::Rect::from_min_size(
        pos2(screen.left() + x as f32 * s, screen.top() + y as f32 * s),
        vec2(size.0 as f32 * s, size.1 as f32 * s),
    );
    let drag = ui.interact(hud, ui.make_persistent_id("hud-preview-drag"), Sense::drag());
    let p = c.palette();
    let radius = CornerRadius::same((f32::from(c.radius) * k * s).round().clamp(0.0, 255.0) as u8);
    let u = k * s;
    let bar = c.orientation_now() == Orientation::Horizontal;
    let fill = |r: egui::Rect, colour: [u8; 3]| painter.rect_filled(r, CornerRadius::ZERO, rgb(colour));
    let block = |x: f32, mid: f32, w: f32, h: f32, colour: [u8; 3]| {
        fill(
            egui::Rect::from_min_size(pos2(x, mid - h * u / 2.0), vec2((w * u).max(1.0), (h * u).max(1.0))),
            colour,
        )
    };
    if let Some((top, _)) = p.ground {
        let a = (c.ground_opacity() * 255.0).round() as u8;
        painter.rect_filled(hud, radius, Color32::from_rgba_unmultiplied(top[0], top[1], top[2], a));
        if let Some(b) = p.border {
            painter.rect_stroke(hud, radius, Stroke::new(1.0, rgb(b)), egui::StrokeKind::Inside);
        }
        if c.accent_bar {
            let edge = if bar {
                egui::Rect::from_min_size(hud.min, vec2((3.0 * u).max(1.0), hud.height()))
            } else {
                egui::Rect::from_min_size(hud.min, vec2(67.0 * u, (3.0 * u).max(1.0)))
            };
            fill(edge, p.accent);
        }
    }
    // The look as strokes (the letters are too small to read at this size): the mark and the
    // name, the rate large with its red unit, the frames' bars, the rows' grey labels and white
    // figures in their columns.
    let bars = |x0: f32, x1: f32, base: f32, tall: f32| {
        let n = ((x1 - x0) / 2.0).max(1.0) as usize;
        for i in 0..n {
            let x = x0 + i as f32 * (x1 - x0) / n as f32;
            let hitch = i % 37 == 23;
            let h = if hitch {
                tall
            } else {
                tall * (0.55 + 0.1 * ((i * 7 % 5) as f32 / 4.0))
            };
            let colour = if hitch { p.accent } else { [206, 206, 210] };
            fill(egui::Rect::from_min_max(pos2(x, base - h), pos2(x + 1.0, base)), colour);
        }
    };
    if bar {
        let mid = hud.center().y;
        let mut at = hud.left() + (12.0 + if c.accent_bar { 3.0 } else { 0.0 }) * u;
        block(at, mid, 22.0, 9.0, p.value);
        at += 31.0 * u;
        for wdg in c.widgets_now() {
            match wdg {
                Widget::Fps => {
                    block(at, mid, 26.0, 18.0, p.value);
                    block(at + 30.0 * u, mid + 3.0 * u, 14.0, 8.0, p.accent);
                    at += 59.0 * u;
                }
                Widget::Graph => {
                    bars(at, at + 64.0 * u, mid + 9.0 * u, 18.0 * u);
                    at += 79.0 * u;
                }
                Widget::VramPools => {}
                _ => {
                    block(at, mid, 34.0, 6.0, p.label);
                    block(at + 38.0 * u, mid, 30.0, 9.0, p.value);
                    at += 83.0 * u;
                }
            }
        }
        if c.preset == Preset::Compact && !c.widgets_now().contains(&Widget::Graph) {
            bars(at, at + 64.0 * u, mid + 9.0 * u, 18.0 * u);
        }
    } else {
        let (l, r) = (hud.left() + 12.0 * u, hud.right() - 12.0 * u);
        let mut at = hud.top() + 6.0 * u;
        if c.header {
            let mid = at + 13.0 * u;
            block(l, mid, 26.0, 13.0, p.value);
            block(l + 33.0 * u, mid, 66.0, 15.0, p.value);
            block(r - 74.0 * u, mid, 74.0, 9.0, p.label);
            fill(
                egui::Rect::from_min_max(pos2(l, at + 26.5 * u), pos2(r, at + 28.0 * u)),
                p.accent,
            );
            at += 28.0 * u;
        }
        at += 2.0 * u;
        for wdg in c.widgets_now() {
            match wdg {
                Widget::Fps => {
                    let mid = at + 23.0 * u;
                    block(l, mid, 44.0, 30.0, p.value);
                    block(l + 49.0 * u, mid + 7.0 * u, 22.0, 12.0, p.accent);
                    block(r - 46.0 * u, mid + 7.0 * u, 46.0, 11.0, p.value);
                    at += 46.0 * u;
                }
                Widget::FrameTime if c.widgets_now().contains(&Widget::Fps) => {}
                Widget::Graph => {
                    bars(l, r, at + 38.0 * u, 34.0 * u);
                    fill(
                        egui::Rect::from_min_max(pos2(l, at + 45.0 * u), pos2(r, at + 46.0 * u)),
                        p.track,
                    );
                    at += 49.0 * u;
                }
                Widget::VramPools => {
                    for i in 0..6 {
                        let mid = at + (7.5 + 20.0 * i as f32) * u;
                        let colour = if i < 2 { p.accent } else { p.value };
                        block(l, mid, 70.0 - 8.0 * i as f32, 8.0, colour);
                        block(r - 36.0 * u, mid, 36.0, 9.0, p.value);
                        fill(
                            egui::Rect::from_min_size(
                                pos2(l, mid + 9.0 * u),
                                vec2((150.0 - 22.0 * i as f32) * u, (1.5 * u).max(1.0)),
                            ),
                            colour,
                        );
                    }
                    at += 120.0 * u;
                }
                _ => {
                    let rows = match wdg {
                        Widget::Ram | Widget::Low01 => 2,
                        _ => 1,
                    };
                    for _ in 0..rows {
                        let mid = at + 9.5 * u;
                        block(l, mid, 56.0, 8.0, p.label);
                        block(r - 40.0 * u, mid, 40.0, 9.0, p.value);
                        if matches!(wdg, Widget::Low1 | Widget::Low01 | Widget::Gpu | Widget::Cpu) {
                            block(r - 100.0 * u, mid, 36.0, 9.0, p.value);
                        }
                        at += 19.0 * u;
                    }
                    if *wdg == Widget::Vram {
                        let y = at + 1.0 * u;
                        fill(egui::Rect::from_min_max(pos2(l, y), pos2(r, y + 4.0 * u)), p.track);
                        fill(
                            egui::Rect::from_min_max(pos2(l, y), pos2(l + (r - l) * 0.45, y + 4.0 * u)),
                            p.accent,
                        );
                        fill(
                            egui::Rect::from_min_max(
                                pos2(l + (r - l) * 0.45, y),
                                pos2(l + (r - l) * 0.62, y + 4.0 * u),
                            ),
                            p.value,
                        );
                        at += 8.0 * u;
                    }
                }
            }
        }
    }
    if drag.hovered() || drag.dragged() {
        painter.rect_stroke(
            hud.expand(2.0),
            radius,
            Stroke::new(1.0, WHITE),
            egui::StrokeKind::Outside,
        );
    }
    if drag.dragged() {
        let d = drag.drag_delta() / s;
        if d.x != 0.0 || d.y != 0.0 {
            let id = ui.make_persistent_id("hud-preview-at");
            let mut off: (f32, f32) = ui
                .data(|m| m.get_temp(id))
                .unwrap_or((c.offset.0 as f32, c.offset.1 as f32));
            off = (off.0 + d.x, off.1 + d.y);
            ui.data_mut(|m| m.insert_temp(id, off));
            changes.push(("hud_offset_x", (off.0.round() as i32).to_string()));
            changes.push(("hud_offset_y", (off.1.round() as i32).to_string()));
        }
    }
    if drag.drag_stopped() {
        ui.data_mut(|m| m.remove::<(f32, f32)>(ui.make_persistent_id("hud-preview-at")));
        // Held at the third of the screen its middle is in, the rest its offset.
        let (cx, cy) = (x as f32 + size.0 as f32 / 2.0, y as f32 + size.1 as f32 / 2.0);
        let anchor = Anchor::from_cell((cx / 640.0).clamp(0.0, 2.0) as u8, (cy / 360.0).clamp(0.0, 2.0) as u8);
        let (bx, by) = place(anchor, (0, 0), size, (1920, 1080), margin);
        changes.push(("hud_anchor", anchor.key().into()));
        changes.push(("hud_offset_x", (x as i32 - bx as i32).to_string()));
        changes.push(("hud_offset_y", (y as i32 - by as i32).to_string()));
    }
    drag.on_hover_text(
        "Drag to move the HUD: dropped, it is held at the nearest of the nine places, moved by the rest.",
    );
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!(
                "{} \u{00b7} {} \u{00b7} {}%",
                c.preset.name(),
                // The name the Colours choice shows (the runtime's own as a fallback).
                THEMES
                    .iter()
                    .find(|(k, _)| *k == Theme::key(c.theme))
                    .map_or(Theme::name(c.theme), |(_, n)| *n),
                c.scale
            ))
            .color(GREEN),
        );
        if c.offset != (0, 0) && ui.add(theme::small("centre on its place")).clicked() {
            changes.push(("hud_offset_x", "0".into()));
            changes.push(("hud_offset_y", "0".into()));
        }
        ui.label(
            RichText::new("a sketch: the game draws the real thing")
                .small()
                .color(YELLOW),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud_config::KEYS;

    #[test]
    fn every_option_of_the_hud_has_a_row_in_its_order() {
        assert_eq!(OPTIONS.len(), KEYS.len());
        for (o, key) in OPTIONS.iter().zip(KEYS) {
            assert_eq!(o.key, format!("hud_{key}"));
            if let Kind::Choice(values) = &o.kind {
                for (v, _) in *values {
                    assert!(Config::default().set(o.key, v), "{}: {v}", o.key);
                }
                let default = Config::default().get(o.key).unwrap();
                assert!(
                    values.iter().any(|(v, _)| *v == default),
                    "{}: the default {default} is offered",
                    o.key
                );
            }
            if let Kind::Number(_) = o.kind {
                assert!(RANGES.iter().any(|r| o.key.ends_with(r.0)), "{}: a range", o.key);
            }
        }
    }

    #[test]
    fn the_file_reads_old_panel_keys_and_writes_like_the_menu() {
        let mut ini = Ini::parse("style = new\npanel_corner = bottom-right\npanel_scale = 80\nhud_theme = contrast\n");
        let c = from_ini(&ini);
        assert_eq!(c.anchor, Anchor::BottomRight);
        assert_eq!(c.scale, 80);
        assert_eq!(c.theme, Theme::Contrast);
        // Set back to the default, the HUD key goes, and so does the r6 key, which would
        // otherwise come back at the next start.
        set_in(&mut ini, "hud_anchor", "top-left");
        set_in(&mut ini, "hud_preset", "benchmark");
        set_in(&mut ini, "hud_widgets", "fps,graph");
        assert_eq!(
            ini.text(),
            "style = new\npanel_scale = 80\nhud_theme = contrast\nhud_preset = benchmark\nhud_widgets = fps,graph\n"
        );
        let c = from_ini(&ini);
        assert_eq!(
            (c.anchor, c.preset, c.widgets.len()),
            (Anchor::TopLeft, Preset::Benchmark, 2)
        );
    }

    #[test]
    fn pending_changes_are_kept_canonical_and_dropped_when_back_to_the_file() {
        let ini = Ini::parse("hud_scale = 120\n");
        let saved = from_ini(&ini);
        let mut pending: BTreeMap<&'static str, String> = BTreeMap::new();
        let mut now = saved.clone();
        // As `page` takes a change.
        let mut take = |key: &'static str, value: &str, pending: &mut BTreeMap<&'static str, String>| {
            assert!(now.set(key, value));
            let canonical = now.get(key).unwrap();
            if saved.get(key).as_deref() == Some(canonical.as_str()) {
                pending.remove(key);
            } else {
                pending.insert(key, canonical);
            }
        };
        take("hud_scale", "150 %", &mut pending);
        assert_eq!(pending.get("hud_scale").map(String::as_str), Some("150"));
        take("hud_scale", "120", &mut pending);
        assert!(pending.is_empty());
    }

    #[test]
    fn size_at_1080_sizes_minimal_and_compact_horizontal_bars() {
        let mut c = Config {
            preset: Preset::Minimal,
            ..Default::default()
        };
        assert_eq!(size_at_1080(&c), (148.0, 32.0));
        c.preset = Preset::Compact;
        assert_eq!(size_at_1080(&c), (412.0, 32.0));
        // A custom bar drops the zero-width VramPools cell but keeps the standard cells.
        c.preset = Preset::Custom;
        c.widgets = vec![Widget::VramPools, Widget::Resolution];
        c.layout = Orientation::Horizontal;
        assert_eq!(size_at_1080(&c), (237.0, 32.0));
    }

    #[test]
    fn size_at_1080_adds_vertical_rows_for_beside_fps_and_a_header() {
        let mut c = Config {
            preset: Preset::Custom,
            widgets: vec![Widget::FrameTime, Widget::Vram],
            layout: Orientation::Vertical,
            header: false,
            ..Default::default()
        };
        assert_eq!(size_at_1080(&c), (272.0, 73.0));
        c.header = true;
        assert_eq!(size_at_1080(&c), (272.0, 101.0));
        // Beside the FPS widget, the frame time shares its row; VramPools is the tall row.
        c.widgets = vec![Widget::Fps, Widget::FrameTime, Widget::VramPools];
        assert_eq!(size_at_1080(&c), (272.0, 221.0));
    }
}
