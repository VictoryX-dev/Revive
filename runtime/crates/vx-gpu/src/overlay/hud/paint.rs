//! The HUD painted from a [`Snapshot`] as its [`Config`] asks, in the look of ReVIve's launcher
//! and its Nordic Slate & Cherry palette: a see-through slate panel (#131921 down to #0B0F14) with
//! a faint sheen from its top, a thin cool-mist edge brightest along the top, a soft slate shadow
//! and a short cherry bar on its top edge at the left; a header of the emblem alone with the
//! preset's chip beside it and the badges' chips at the right, a line of warnings under it when
//! there are any; the frame rate large in Segoe UI Semibold with a small "FPS" and a square of
//! its state (mint, amber, cherry), the frame time and the generated rate as captioned stats; a
//! thin line graph of the last frames; then a grid of captions over values (tabular figures),
//! the card's memory and the PC's with slim bars, the pools each with a bar under its name.
//! Light #F0F4FA figures, muted #7E8DA3 labels and units; mint for what is good, amber for what
//! is near the limit, cherry for what is past it. The bar (minimal, compact) says the same in one
//! line.
//!
//! Laid out at a 1080-line reference and scaled; the other themes change its colours (the
//! high-contrast one keeps a flat, solid ground). The glass ground is worked out once a size and
//! kept ([`ground`]): a refresh copies it.

use super::super::brand;
use super::super::painted::canvas::{Align, Canvas, Face};
use super::config::{Config, Orientation, Palette, Preset, Theme, Widget, rate_colour};
use super::shapes::{Rect, Surface};
use super::snapshot::{HITCH, Snapshot};

fn t(key: &'static str) -> &'static str {
    vx_core::i18n::lookup(key).unwrap_or(key)
}

/// The preset's name, for the header's chip.
fn preset_word(p: Preset) -> &'static str {
    t(match p {
        Preset::Standard => "hud.preset.standard",
        Preset::Minimal => "hud.preset.minimal",
        Preset::Compact => "hud.preset.compact",
        Preset::Detailed => "hud.preset.detailed",
        Preset::Benchmark => "hud.preset.benchmark",
        Preset::Custom => "hud.preset.custom",
    })
}

const DASH: &str = "\u{2013}";

fn whole(v: Option<f32>) -> String {
    v.filter(|v| v.is_finite())
        .map_or_else(|| DASH.to_owned(), |v| format!("{v:.0}"))
}

fn tenth(v: f32) -> String {
    if v < 99.95 {
        format!("{v:.1}")
    } else {
        format!("{v:.0}")
    }
}

fn gb(bytes: u64) -> f32 {
    bytes as f32 / (1u64 << 30) as f32
}

/// A size as GB with a decimal from 1 GB on, else MB: the figure and its unit.
fn size(bytes: u64) -> (String, &'static str) {
    if bytes >= 1 << 30 {
        (format!("{:.1}", gb(bytes)), "GB")
    } else {
        ((bytes >> 20).to_string(), "MB")
    }
}

/// The name of an upscaler's mode by the part of the output it renders at.
fn mode(scale: f32) -> &'static str {
    let modes = [
        (1.0, "hud.mode.native"),
        (0.77, "hud.mode.ultra_quality"),
        (2.0 / 3.0, "hud.mode.quality"),
        (0.58, "hud.mode.balanced"),
        (0.5, "hud.mode.performance"),
        (1.0 / 3.0, "hud.mode.ultra_performance"),
    ];
    let nearest = modes
        .iter()
        .min_by(|a, b| (a.0 - scale).abs().total_cmp(&(b.0 - scale).abs()))
        .map_or("hud.mode.native", |m| m.1);
    t(nearest)
}

/// A face and its size before scaling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Font {
    face: Face,
    size: f32,
}

const fn segoe(size: f32) -> Font {
    Font {
        face: Face::Segoe,
        size,
    }
}

const fn semi(size: f32) -> Font {
    Font {
        face: Face::SegoeSemibold,
        size,
    }
}

const VALUE: Font = semi(14.0);
const UNIT: Font = segoe(11.0);
const SMALL: Font = segoe(10.0);
/// The frame rate, large, in the panel and in the bar.
const HERO: Font = semi(44.0);
const BAR_HERO: Font = semi(28.0);
/// Small headings and tags: spaced capitals ([`Pen::tracked`]).
const CAPS: Font = semi(9.5);
/// The room between the letters of [`CAPS`], in the reference's pixels.
const TRACK: f32 = 0.9;

/// The Nordic Slate & Cherry palette's cool mist (edges, tracks and lines, see-through), its
/// secondary text, and its slate (dark letters on a light chip, the shadow).
const MIST: [u8; 3] = [0xF0, 0xF4, 0xFA];
const SECONDARY: [u8; 3] = [0xB6, 0xC2, 0xD4];
const SLATE: [u8; 3] = [0x0B, 0x0F, 0x14];

/// Pieces of text drawn one after another: (text, font, colour).
type Cell = Vec<(String, Font, [u8; 3])>;

/// A thin bar: parts (share of the track, colour) from the left, and a mark across it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Meter {
    parts: Vec<(f32, [u8; 3])>,
    mark: Option<f32>,
}

/// A row of a panel (a cell of a bar).
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Item {
    /// The frame rate, large; the frame time at the right (a panel's); the rate shown with frame
    /// generation.
    Hero {
        fps: String,
        colour: [u8; 3],
        ms: Option<Cell>,
        shown: Option<Cell>,
    },
    /// The last frames' times as bars.
    Graph,
    /// A label and its values: one, or two (`a` before `b`); a bar under it. In a panel a cell
    /// of its grid, beside the next one of its `group` ([`group_of`]).
    Row {
        label: String,
        a: Option<Cell>,
        b: Cell,
        meter: Option<Meter>,
        group: u8,
    },
    /// A pool of the card's memory: its name in its colour over a bar of its share, its size.
    Pool {
        name: String,
        colour: [u8; 3],
        size: Cell,
        share: f32,
    },
    /// A thin line across.
    Rule,
}

/// A badge: its word, its colour, and whether it warns (memory near full, a low rate: a panel
/// says those on a line of their own under its header; the rest are chips in the header).
type Badge = (String, [u8; 3], bool);

/// The kind of a widget's cells, for the panel's grid: cells of one kind stand side by side
/// (the lows, the loads, the memory, the pacing, the rest).
fn group_of(w: Widget) -> u8 {
    match w {
        Widget::Low1 | Widget::Low01 | Widget::MinMaxAvg => 1,
        Widget::Gpu | Widget::Cpu => 2,
        Widget::Vram | Widget::VramPools | Widget::Ram => 3,
        Widget::Hitches | Widget::Pacing => 4,
        _ => 5,
    }
}

/// A change of memory as a sign and size, red when it grows fast; none when small.
fn delta(d: Option<i64>, p: &Palette) -> Option<(String, Font, [u8; 3])> {
    let d = d?;
    if d.unsigned_abs() < 16 << 20 {
        return None;
    }
    let arrow = if d > 0 { "+" } else { "\u{2212}" };
    let (v, unit) = size(d.unsigned_abs());
    let colour = if d > 256 << 20 {
        p.bad
    } else if d > 64 << 20 {
        p.warn
    } else {
        p.label
    };
    Some((format!("{arrow}{v} {unit}"), SMALL, colour))
}

/// The rows (or cells) `config`'s widgets make of `s`: rows that do not apply (no frame
/// generation, no upscaler, an empty pool) are left out.
pub(super) fn items(s: &Snapshot, c: &Config, p: &Palette, bar: bool) -> Vec<Item> {
    let widgets = c.widgets_now();
    let rate = |v: Option<f32>| v.map_or(p.label, |v| rate_colour(c, p, v));
    let num = |text: String, colour: [u8; 3]| (text, VALUE, colour);
    let unit = |text: &str| (text.to_owned(), UNIT, p.label);
    let row = |label: &str, a: Option<Cell>, b: Cell| Item::Row {
        label: label.to_owned(),
        a,
        b,
        meter: None,
        group: 0,
    };
    let missing = || vec![(DASH.to_owned(), VALUE, p.label)];
    let fps_and_ms = |fps: Option<f32>, ms: Option<f32>, colour: [u8; 3]| -> (Option<Cell>, Cell) {
        match (fps, ms) {
            (Some(f), Some(ms)) => (
                Some(vec![num(whole(Some(f)), colour), unit("fps")]),
                vec![num(tenth(ms), colour), unit("ms")],
            ),
            _ => (None, missing()),
        }
    };
    let r = &s.rates;
    let merged_ms = !bar && widgets.contains(&Widget::Fps);
    let mut out = Vec::new();
    for &w in widgets {
        let first = out.len();
        match w {
            Widget::Fps => {
                let shown = (s.generation.0 > 1)
                    .then_some(s.shown_fps)
                    .flatten()
                    .map(|v| {
                        vec![
                            num(whole(Some(v)), p.value),
                            unit("fps"),
                        ]
                    });
                let ms = r
                    .frame_ms
                    .filter(|_| merged_ms && widgets.contains(&Widget::FrameTime));
                out.push(Item::Hero {
                    fps: whole(r.fps),
                    colour: rate(r.fps),
                    ms: ms.map(|ms| {
                        vec![
                            (tenth(ms), semi(15.0), rate(Some(1000.0 / ms.max(0.001)))),
                            ("ms".into(), UNIT, p.label),
                        ]
                    }),
                    shown,
                });
            }
            Widget::FrameTime if merged_ms => {}
            Widget::FrameTime => out.push(row(
                t("hud.label.frametime"),
                None,
                match r.frame_ms {
                    Some(ms) => vec![
                        num(tenth(ms), rate(Some(1000.0 / ms.max(0.001)))),
                        unit("ms"),
                    ],
                    None => missing(),
                },
            )),
            Widget::Low1 | Widget::Low01 => {
                let (key, fps) = if w == Widget::Low1 {
                    ("hud.label.low1", r.low1)
                } else {
                    ("hud.label.low01", r.low01)
                };
                let (a, b) = fps_and_ms(fps, fps.map(|f| 1000.0 / f.max(0.001)), rate(fps));
                let (a, b) = if bar {
                    (None, a.unwrap_or_else(missing))
                } else {
                    (a, b)
                };
                out.push(row(t(key), a, b));
                if w == Widget::Low01 && !bar {
                    // The longest frame, dimmer, as the r6 panel had it under the lows.
                    let longest = r.longest_ms;
                    let (a, b) =
                        fps_and_ms(longest.map(|ms| 1000.0 / ms.max(0.001)), longest, p.label);
                    out.push(row(t("hud.label.longest"), a, b));
                }
            }
            Widget::MinMaxAvg => out.push(row(
                t("hud.label.minmaxavg"),
                None,
                if r.avg.is_some() {
                    vec![
                        num(whole(r.min), rate(r.min)),
                        unit("/"),
                        num(whole(r.avg), rate(r.avg)),
                        unit("/"),
                        num(whole(r.max), p.value),
                        unit("fps"),
                    ]
                } else {
                    missing()
                },
            )),
            Widget::Graph => out.push(Item::Graph),
            Widget::Hitches => {
                let colour = match r.hitches_per_min {
                    Some(h) if h >= 6.0 => p.bad,
                    Some(h) if h >= 1.0 => p.warn,
                    _ => p.good,
                };
                out.push(row(
                    t("hud.label.hitches"),
                    None,
                    match r.hitches_per_min {
                        Some(h) => {
                            vec![num(format!("{h:.0}"), colour), unit(t("hud.unit.per_min"))]
                        }
                        None => missing(),
                    },
                ));
            }
            Widget::Pacing => match (r.even_share, r.spread_ms) {
                (Some(even), Some(spread)) => {
                    let colour = if even < 0.6 {
                        p.bad
                    } else if even < 0.8 {
                        p.warn
                    } else {
                        p.good
                    };
                    out.push(row(
                        t("hud.label.pacing"),
                        Some(vec![
                            num(format!("{:.0}", even * 100.0), colour),
                            unit(t("hud.unit.even")),
                        ]),
                        vec![
                            ("\u{3c3} ".into(), UNIT, p.label),
                            num(tenth(spread), p.value),
                            unit("ms"),
                        ],
                    ));
                }
                _ => out.push(row(t("hud.label.pacing"), None, missing())),
            },
            Widget::Gpu => {
                let a = s
                    .gpu_busy
                    .map(|b| vec![num(format!("{b:.0}"), p.value), unit("%")]);
                let b = s
                    .gpu_ms
                    .map_or_else(missing, |ms| vec![num(tenth(ms), p.value), unit("ms")]);
                out.push(row(t("hud.label.gpu"), a, b));
            }
            Widget::Cpu => {
                let a = s
                    .cpu_load
                    .map(|l| vec![num(format!("{l:.0}"), p.value), unit("%")]);
                let b = s
                    .cpu_ms
                    .map_or_else(missing, |ms| vec![num(tenth(ms), p.value), unit("ms")]);
                out.push(row(t("hud.label.cpu"), a, b));
            }
            Widget::Copied => out.push(row(
                t("hud.label.copied"),
                None,
                s.copied_mb.map_or_else(missing, |mb| {
                    vec![num(tenth(mb), p.value), unit("MB/frame")]
                }),
            )),
            Widget::Vram => match s.vram {
                Some((used, budget)) => {
                    let over = used > budget;
                    let near = used as f32 >= 0.9 * budget as f32;
                    let colour = if over {
                        p.bad
                    } else if near {
                        p.warn
                    } else {
                        p.value
                    };
                    let target = s.vram_target.unwrap_or(budget);
                    let mut b = vec![
                        num(format!("{:.1}", gb(used)), colour),
                        unit(&format!("/ {:.1} / {:.1} GB", gb(target), gb(budget))),
                    ];
                    if bar {
                        b = vec![
                            num(format!("{:.1}", gb(used)), colour),
                            unit(&format!("/ {:.1} GB", gb(budget))),
                        ];
                    }
                    if let Some(d) = delta(s.vram_delta, p).filter(|_| !bar) {
                        b.insert(0, (format!("{}  ", d.0), d.1, d.2));
                    }
                    // The stacked bar: the pools in their colours when they are read, else what is
                    // in use; the rest of the card's memory grey; a mark at the budget.
                    let scale = budget.max(used).max(1) as f32;
                    let mut parts: Vec<(f32, [u8; 3])> = s
                        .pools
                        .iter()
                        .map(|pool| (pool.bytes as f32 / scale, pool.colour))
                        .collect();
                    let named: u64 = s.pools.iter().map(|pool| pool.bytes).sum();
                    let rest = used.saturating_sub(named) as f32 / scale;
                    if s.pools.is_empty() {
                        parts.push((used.min(target) as f32 / scale, p.value));
                        parts.push((used.saturating_sub(target) as f32 / scale, p.bad));
                    } else {
                        parts.push((rest, [0x3A, 0x46, 0x57]));
                    }
                    out.push(Item::Row {
                        label: t("hud.label.vram").to_owned(),
                        a: None,
                        b,
                        meter: (!bar).then(|| Meter {
                            parts,
                            mark: Some(budget as f32 / scale),
                        }),
                        group: 0,
                    });
                }
                None => out.push(row(t("hud.label.vram"), None, missing())),
            },
            Widget::VramPools if !bar => {
                let scale = s.vram.map_or(0, |(used, budget)| used.max(budget)).max(1) as f32;
                let (big, small): (Vec<_>, Vec<_>) = s
                    .pools
                    .iter()
                    .filter(|pool| pool.bytes > 0)
                    .partition(|pool| pool.bytes >= 64 << 20);
                for pool in big {
                    let (v, u) = size(pool.bytes);
                    let mut cell = Vec::new();
                    if let Some(d) = delta(pool.delta, p) {
                        cell.push((format!("{}  ", d.0), d.1, d.2));
                    }
                    cell.extend([num(v, p.value), unit(u)]);
                    out.push(Item::Pool {
                        name: pool.name.clone(),
                        colour: pool.colour,
                        size: cell,
                        share: pool.bytes as f32 / scale,
                    });
                }
                let rest: u64 = small.iter().map(|pool| pool.bytes).sum();
                if rest > 0 {
                    let (v, u) = size(rest);
                    out.push(Item::Pool {
                        name: t("hud.label.other").to_owned(),
                        colour: [0x4A, 0x56, 0x68],
                        size: vec![num(v, p.value), unit(u)],
                        share: rest as f32 / scale,
                    });
                }
            }
            Widget::VramPools => {}
            Widget::Ram => {
                let commit = s.commit.map_or_else(missing, |b| {
                    let mut cell = Vec::new();
                    if let Some(d) = delta(s.commit_delta, p).filter(|_| !bar) {
                        cell.push((format!("{}  ", d.0), d.1, d.2));
                    }
                    cell.extend([num(format!("{:.1}", gb(b)), p.value), unit("GB")]);
                    cell
                });
                out.push(row(t("hud.label.commit"), None, commit));
                if let Some((used, total)) = s.ram.filter(|_| !bar) {
                    // (With a slim bar of what is in use.)
                    out.push(Item::Row {
                        label: t("hud.label.ram").to_owned(),
                        a: None,
                        b: vec![
                            num(format!("{:.1}", gb(used)), p.value),
                            unit(&format!("/ {:.0} GB", gb(total))),
                        ],
                        meter: Some(Meter {
                            parts: vec![(used as f32 / total.max(1) as f32, SECONDARY)],
                            mark: None,
                        }),
                        group: 0,
                    });
                }
            }
            Widget::Upscaler => {
                if let Some((name, scale)) = s.upscaler {
                    out.push(row(
                        t("hud.label.upscaler"),
                        None,
                        vec![num(name.to_owned(), p.value), unit(mode(scale))],
                    ));
                }
            }
            Widget::FrameGen => {
                if s.generation.0 > 1 {
                    let a = Some(vec![
                        num(format!("{}\u{d7}", s.generation.0), p.value),
                        unit(s.generation.1),
                    ]);
                    let b = s
                        .shown_fps
                        .map_or_else(missing, |v| vec![num(whole(Some(v)), p.value), unit("fps")]);
                    out.push(row(t("hud.label.fg"), a, b));
                }
            }
            Widget::Resolution => {
                if let Some(((rw, rh), (ow, oh))) = s.render {
                    out.push(row(
                        t("hud.label.resolution"),
                        None,
                        vec![
                            num(format!("{rw}\u{d7}{rh}"), p.value),
                            unit(&format!("\u{2192} {ow}\u{d7}{oh}")),
                        ],
                    ));
                } else if s.output.0 > 0 {
                    // (No upscaler: the size drawn at.)
                    let (w, h) = s.output;
                    out.push(row(t("hud.label.resolution"), None, vec![num(format!("{w}\u{d7}{h}"), p.value)]));
                }
            }
            Widget::Pipelines => {
                let b = match s.pipelines {
                    Some((made, making, queued)) => {
                        let mut cell = Vec::new();
                        if making + queued > 0 {
                            cell.push((format!("+{}  ", making + queued), VALUE, p.accent));
                        }
                        cell.push(num(made.to_string(), p.value));
                        cell
                    }
                    None => missing(),
                };
                out.push(row(t("hud.label.pipelines"), None, b));
            }
            Widget::Clock => out.push(row(
                t("hud.label.clock"),
                None,
                s.clock.map_or_else(missing, |(h, m)| {
                    vec![num(format!("{h:02}:{m:02}"), p.value)]
                }),
            )),
        }
        // The panel's grid pairs a widget's cells with others of its kind.
        for item in &mut out[first..] {
            if let Item::Row { group, .. } = item {
                *group = group_of(w);
            }
        }
    }
    // A line between the frames (rate, graph) and the rest of the rows.
    if !bar
        && let Some(at) = out
            .iter()
            .rposition(|i| matches!(i, Item::Hero { .. } | Item::Graph))
        && at + 1 < out.len()
    {
        out.insert(at + 1, Item::Rule);
    }
    // The compact bar has a small graph of its own at its end.
    if bar && c.preset == Preset::Compact && !out.contains(&Item::Graph) {
        out.push(Item::Graph);
    }
    out
}

/// The header's warnings: the card's memory near (amber) or past (red) its budget, pipelines
/// being compiled (how many), a 1 % low under the warning's rate.
pub(super) fn badges(s: &Snapshot, c: &Config, p: &Palette) -> Vec<Badge> {
    let mut out = Vec::new();
    if let Some((used, budget)) = s.vram.filter(|v| v.1 > 0) {
        let share = used as f32 / budget as f32;
        if share >= 1.0 {
            out.push((
                format!("{} {:.0}%", t("hud.badge.vram"), share * 100.0),
                p.bad,
                true,
            ));
        } else if share >= 0.9 {
            out.push((
                format!("{} {:.0}%", t("hud.badge.vram"), share * 100.0),
                p.warn,
                true,
            ));
        }
    }
    if let Some((_, making, queued)) = s.pipelines
        && making + queued > 0
    {
        // (In the accent, or amber where the accent is too light to carry white letters.)
        let light = p.accent.iter().map(|&v| u32::from(v)).sum::<u32>() > 3 * 170;
        out.push((
            format!("{} +{}", t("hud.badge.compiling"), making + queued),
            if light { p.warn } else { p.accent },
            false,
        ));
    }
    if let Some(low) = s.rates.low1
        && c.colors
        && low + 0.5 < f32::from(c.warn_fps())
    {
        out.push((format!("{} {low:.0} {}", t("hud.badge.low"), t("hud.label.fps")), p.bad, true));
    }
    out
}

/// Sizes of the reference (1080 lines, 100 %), in its pixels.
mod px {
    /// Between the panel's sides and what is in it.
    pub const PAD: f32 = 16.0;
    /// The rows of a panel, top to bottom: the header, the line of warnings, the frame rate,
    /// the graph, a cell of the grid (a caption over a value), a row with a bar (its caption
    /// and value over the bar), a pool of the card's memory, a thin line.
    pub const TOP: f32 = 10.0;
    pub const HEADER: f32 = 30.0;
    pub const WARN: f32 = 22.0;
    pub const HERO: f32 = 56.0;
    pub const GRAPH: f32 = 50.0;
    pub const CELL: f32 = 38.0;
    pub const METER_ROW: f32 = 36.0;
    pub const METER: f32 = 4.0;
    pub const POOL: f32 = 25.0;
    pub const RULE: f32 = 12.0;
    pub const BOTTOM: f32 = 10.0;
    pub const MIN_W: f32 = 300.0;
    /// Between the grid's two columns; a value wider than `HALF_MAX` takes the whole width.
    pub const COLUMN_GAP: f32 = 16.0;
    pub const HALF_MAX: f32 = 132.0;
    /// The bar's height, a cell's room on either side, the graph's width in it.
    pub const BAR_H: f32 = 44.0;
    pub const BAR_GAP: f32 = 16.0;
    pub const SPARK_W: f32 = 76.0;
    /// A chip's height.
    pub const CHIP: f32 = 17.0;
    /// The flat ground's red slash at a panel's top left (the high-contrast theme's).
    pub const SLASH_W: f32 = 67.0;
    pub const SLASH_H: f32 = 3.0;
    /// The glass ground's red bar on its top edge: how far in from the left, how long (a
    /// panel's, a bar's) and how thick.
    pub const ACCENT_IN: f32 = 16.0;
    pub const ACCENT_W: f32 = 46.0;
    pub const BAR_ACCENT_W: f32 = 26.0;
    pub const ACCENT_H: f32 = 2.5;
    /// The room around a glass ground for its soft shadow.
    pub const SHADOW: f32 = 8.0;
}

/// The emblem's height in the panel's header, and in the bar.
const EMBLEM_H: f32 = 17.0;
const BAR_LOGO_H: f32 = 20.0;
/// How far below the text's middle the emblem's middle goes in the bar.
const BAR_LOGO_DROP: f32 = 0.5;

/// Text laid out on one canvas: measured with it, then drawn with its middle at a height.
struct Pen<'a> {
    c: &'a mut Canvas,
    k: f32,
    /// Where the panel's top left is on the picture (the room of its shadow).
    o: (f32, f32),
    /// The ground is glass: its lines and tracks are white and see-through.
    glass: bool,
}

impl Pen<'_> {
    fn width(&mut self, text: &str, f: Font) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        self.c.face = f.face;
        // (A text's picture has a little room after it: not counted, so that the right edges
        // line up.)
        (self.c.measure(f.size * self.k, 400, text) - 3.0).max(0.0)
    }

    /// `text` with its middle at `mid`; its width.
    fn draw(&mut self, x: f32, mid: f32, text: &str, f: Font, colour: [u8; 3]) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        self.c.face = f.face;
        let size = f.size * self.k;
        let top = mid - size * if f.face == Face::Impact { 0.66 } else { 0.72 };
        (self.c.text(
            x + self.o.0,
            top + self.o.1,
            size,
            400,
            colour,
            1.0,
            Align::Left,
            text,
        ) - 3.0)
            .max(0.0)
    }

    /// `text` in spaced letters (the small capitals of headings and tags): each letter drawn
    /// on its own, [`TRACK`] apart. Its width.
    fn tracked(&mut self, x: f32, mid: f32, text: &str, f: Font, colour: [u8; 3]) -> f32 {
        let mut at = x;
        let mut one = [0u8; 4];
        for (i, ch) in text.chars().enumerate() {
            if i > 0 {
                at += TRACK * self.k;
            }
            at += self.draw(at, mid, ch.encode_utf8(&mut one), f, colour);
        }
        at - x
    }

    /// The width [`Pen::tracked`] takes.
    fn tracked_width(&mut self, text: &str, f: Font) -> f32 {
        let mut one = [0u8; 4];
        let gaps = text.chars().count().saturating_sub(1) as f32 * TRACK * self.k;
        gaps + text
            .chars()
            .map(|ch| self.width(ch.encode_utf8(&mut one), f))
            .sum::<f32>()
    }

    fn cell_width(&mut self, cell: &[(String, Font, [u8; 3])]) -> f32 {
        let gaps = cell.len().saturating_sub(1) as f32 * 3.0 * self.k;
        gaps + cell
            .iter()
            .map(|(text, f, _)| self.width(text, *f))
            .sum::<f32>()
    }

    fn draw_cell(&mut self, mut x: f32, mid: f32, cell: &[(String, Font, [u8; 3])]) -> f32 {
        let start = x;
        for (i, (text, f, colour)) in cell.iter().enumerate() {
            if i > 0 {
                x += 3.0 * self.k;
            }
            // (Smaller pieces stand on the figures' baseline.)
            let drop = (VALUE.size - f.size).max(0.0) * 0.3 * self.k;
            x += self.draw(x, mid + drop, text, *f, *colour);
        }
        x - start
    }

    fn right_cell(&mut self, right: f32, mid: f32, cell: &[(String, Font, [u8; 3])]) {
        let w = self.cell_width(cell);
        self.draw_cell(right - w, mid, cell);
    }

    /// The colour and opacity of a track (a meter's, the graph's baseline).
    fn track(&self, p: &Palette) -> ([u8; 3], f32) {
        if self.glass {
            (MIST, 0.12)
        } else {
            (p.track, 1.0)
        }
    }

    /// The colour and opacity of a thin line between parts.
    fn hair(&self, p: &Palette) -> ([u8; 3], f32) {
        if self.glass {
            (MIST, 0.08)
        } else {
            (p.track, 1.0)
        }
    }

    fn surface(&mut self) -> Surface<'_> {
        Surface {
            w: self.c.w,
            h: self.c.h,
            px: &mut self.c.px,
            o: self.o,
            halo: self.c.halo,
        }
    }
}

/// The reference's pixels at an output `height` lines high and `scale` percent.
pub(super) fn scale_for(height: u32, scale: u16) -> f32 {
    ((height as f32 / 1080.0).max(0.5) * f32::from(scale) / 100.0).clamp(0.3, 6.0)
}

/// Where the rows go: each row's top (or a cell's left) and its height (width); the columns'
/// right edges.
struct Layout {
    w: f32,
    h: f32,
    /// Each item's place. In a panel: its column (0 the grid's left, 1 its right, 2 the whole
    /// width), its top and its height; in a bar: 2, its left and its width.
    at: Vec<(u8, f32, f32)>,
    /// A panel's line of warnings: its top, if it has one.
    warn_at: Option<f32>,
}

/// Whether the HUD's ground is ReVIve's glass (see-through, with a sheen, a light edge and a
/// shadow): every theme's with a ground but the high-contrast one, which stays flat and solid.
fn glass(c: &Config, p: &Palette) -> bool {
    p.ground.is_some() && c.theme != Theme::Contrast
}

/// The HUD for an output `output`: its size and straight-alpha RGBA pixels, or none when it shows
/// nothing.
pub(super) fn paint(
    s: &Snapshot,
    c: &Config,
    output: (u32, u32),
) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let p = c.palette();
    let bar = c.orientation_now() == Orientation::Horizontal;
    let items = items(s, c, &p, bar);
    if items.is_empty() {
        return None;
    }
    let badges = badges(s, c, &p);
    let glass = glass(c, &p);
    let lay = |k: f32| {
        let mut measure = Canvas::new(1, 1);
        measure.k = k;
        let mut pen = Pen {
            c: &mut measure,
            k,
            o: (0.0, 0.0),
            glass,
        };
        if bar {
            lay_bar(&mut pen, &items, &badges, c)
        } else {
            lay_panel(&mut pen, &items, &badges, c, &p)
        }
    };
    // The room of the shadow on each side, whole pixels.
    let shadow = |k: f32| if glass { (px::SHADOW * k).ceil() } else { 0.0 };
    let mut k = scale_for(output.1, c.scale);
    let mut layout = lay(k);
    // Kept on the output (the overlay draws nothing that does not fit): made smaller as needed.
    let room = (output.0 as f32 * 0.96, output.1 as f32 * 0.96);
    // (Text does not shrink quite in step with the scale: a few tries.)
    for _ in 0..4 {
        let (tw, th) = (layout.w + 2.0 * shadow(k), layout.h + 2.0 * shadow(k));
        if tw <= room.0 && th <= room.1 {
            break;
        }
        k *= (room.0 / tw).min(room.1 / th) * 0.98;
        layout = lay(k);
    }
    let sh = shadow(k);
    let (pw, ph) = (
        (layout.w.ceil() as u32).clamp(8, 4096),
        (layout.h.ceil() as u32).clamp(8, 4096),
    );
    let (w, h) = (pw + 2 * sh as u32, ph + 2 * sh as u32);
    let mut canvas = Canvas::new(w, h);
    canvas.k = k;
    canvas.halo = p.ground.is_none();
    ground(&mut canvas, (pw as f32, ph as f32), sh, c, &p, bar, glass);
    let mut pen = Pen {
        c: &mut canvas,
        k,
        o: (sh, sh),
        glass,
    };
    if bar {
        draw_bar(&mut pen, &items, &layout, &badges, s, c, &p);
    } else {
        draw_panel(&mut pen, &items, &layout, &badges, s, c, &p);
    }
    let surface = pen.surface();
    Some((w, h, surface.straight()))
}

/// What a glass ground's pixels are made from: the picture's size, the scale, the corners, the
/// opacity, the ground's colours, the accent's bar (and whether it is a bar's) and the shadow.
type GroundKey = (u32, u32, u32, u32, u32, [u8; 3], [u8; 3], Option<[u8; 3]>, bool, u32);

thread_local! {
    /// The last glass ground painted on this thread (the HUD's painting thread paints one size
    /// over and over): its pixels are copied, not painted again.
    static GROUND: std::cell::RefCell<Option<(GroundKey, Vec<u8>)>> = const { std::cell::RefCell::new(None) };
}

/// The ground under the panel `(pw, ph)` placed `sh` in from the picture's top left. Glass: a
/// see-through dark ground (its colours from the theme, as opaque as the option asks) with a
/// faint sheen down from its top, a thin light edge brightest along the top, a soft shadow
/// around it and the accent's short bar (with a little glow under it) on its top edge at the
/// left. Flat (the high-contrast theme): a solid ground, its border and a red slash (a panel's
/// top left) or stripe (a bar's left edge).
fn ground(
    canvas: &mut Canvas,
    (pw, ph): (f32, f32),
    sh: f32,
    c: &Config,
    p: &Palette,
    bar: bool,
    glass: bool,
) {
    let k = canvas.k;
    let (w, h) = (canvas.w, canvas.h);
    let Some((top, bottom)) = p.ground else {
        return;
    };
    let alpha = c.ground_opacity();
    let shape = Rect::new(sh, sh, sh + pw, sh + ph, f32::from(c.radius) * k);
    if glass {
        let key: GroundKey = (
            w,
            h,
            k.to_bits(),
            shape.radius.to_bits(),
            alpha.to_bits(),
            top,
            bottom,
            c.accent_bar.then_some(p.accent),
            bar,
            sh.to_bits(),
        );
        GROUND.with(|kept| {
            let mut kept = kept.borrow_mut();
            match kept.as_ref() {
                Some((at, px)) if *at == key => canvas.px.copy_from_slice(px),
                _ => {
                    glass_ground(canvas, shape, sh, (top, bottom), alpha, key.7, bar);
                    *kept = Some((key, canvas.px.clone()));
                }
            }
        });
        return;
    }
    let mut s = Surface {
        px: &mut canvas.px,
        w,
        h,
        o: (0.0, 0.0),
        halo: false,
    };
    if alpha > 0.0 {
        s.fill(shape, top, bottom, alpha, None);
    }
    if let Some(border) = p.border {
        s.outline(shape, k.max(1.0), border, alpha.max(0.6));
    }
    if c.accent_bar {
        if bar {
            s.fill(
                Rect::new(0.0, 0.0, 3.0 * k, h as f32, 0.0),
                p.accent,
                p.accent,
                1.0,
                Some(shape),
            );
        } else {
            let (sw, sth) = (px::SLASH_W * k, (px::SLASH_H * k).max(2.0));
            s.polygon(
                &[(0.0, 0.0), (sw, 0.0), (sw - sth, sth), (0.0, sth)],
                p.accent,
                1.0,
            );
        }
    }
}

/// [`ground`]'s glass, painted into `canvas` (cleared): each pixel worked out once, premultiplied.
fn glass_ground(
    canvas: &mut Canvas,
    shape: Rect,
    sh: f32,
    (top, bottom): ([u8; 3], [u8; 3]),
    alpha: f32,
    accent: Option<[u8; 3]>,
    bar: bool,
) {
    let k = canvas.k;
    let (w, h) = (canvas.w, canvas.h);
    let ph = (shape.y1 - shape.y0).max(1.0);
    // The shadow: a little below the ground, fading out over its room.
    let drop = 1.5 * k;
    let shade = Rect::new(shape.x0, shape.y0 + drop, shape.x1, shape.y1 + drop, shape.radius);
    let blur = sh.max(1.0);
    let edge_w = k.max(1.0);
    let accent = accent.map(|rgb| {
        let long = if bar { px::BAR_ACCENT_W } else { px::ACCENT_W } * k;
        let thick = (px::ACCENT_H * k).max(2.0);
        let x0 = shape.x0 + px::ACCENT_IN * k;
        (
            Rect::new(x0, shape.y0, x0 + long, shape.y0 + thick, thick / 2.0),
            rgb.map(|v| f32::from(v) / 255.0),
            thick,
        )
    });
    let glow = 7.0 * k;
    // `rgb` at `a` over the premultiplied `under`.
    let over = |rgb: [f32; 3], a: f32, under: [f32; 4]| -> [f32; 4] {
        let keep = 1.0 - a;
        [
            rgb[0] * a + under[0] * keep,
            rgb[1] * a + under[1] * keep,
            rgb[2] * a + under[2] * keep,
            a + under[3] * keep,
        ]
    };
    // The mist the sheen and the edge are of, and the slate the shadow is of (no black).
    let mist = MIST.map(|v| f32::from(v) / 255.0);
    let slate = SLATE.map(|v| f32::from(v) / 255.0);
    for y in 0..h {
        let fy = y as f32 + 0.5;
        let t = ((fy - shape.y0) / ph).clamp(0.0, 1.0);
        let base: [f32; 3] =
            std::array::from_fn(|n| (f32::from(top[n]) + (f32::from(bottom[n]) - f32::from(top[n])) * t) / 255.0);
        // A faint sheen down from the top, and the edge: brightest along the top, dimmer down
        // the sides and along the bottom.
        let sheen = 0.05 * (1.0 - t / 0.5).max(0.0).powi(2);
        // (The mist edge at its default 0.12, rising to its strong 0.20 along the top.)
        let edge = 0.12 + 0.08 * (1.0 - t / 0.3).max(0.0).powi(2);
        let row = (y * w) as usize * 4;
        for x in 0..w {
            let fx = x as f32 + 0.5;
            let d = shape.distance(fx, fy);
            let cover = (0.5 - d).clamp(0.0, 1.0);
            let mut px = [0.0f32; 4];
            if cover > 0.0 {
                px = [base[0] * alpha, base[1] * alpha, base[2] * alpha, alpha];
                if sheen > 0.0 {
                    px = over(mist, sheen, px);
                }
                // The edge: the part of the pixel within `edge_w` of the outline.
                let band = 1.0 - (0.5 - (d + edge_w)).clamp(0.0, 1.0);
                if band > 0.0 {
                    px = over(mist, edge * band, px);
                }
                if let Some((bar_rect, rgb, thick)) = accent {
                    let on = bar_rect.cover(fx, fy);
                    if on > 0.0 {
                        px = over(rgb, on, px);
                    }
                    // Its glow, under it and fading at its ends.
                    let below = fy - (bar_rect.y0 + thick);
                    if below > 0.0 && below < glow {
                        let beyond = (bar_rect.x0 - fx).max(fx - bar_rect.x1).max(0.0);
                        let g = 0.16 * (1.0 - below / glow).powi(2) * (1.0 - beyond / glow).max(0.0);
                        if g > 0.0 {
                            px = over(rgb, g, px);
                        }
                    }
                }
                px = px.map(|v| v * cover);
            }
            if cover < 1.0 && sh > 0.0 {
                let s = shade.distance(fx, fy);
                let a = 0.34 * (1.0 - (s / blur).clamp(0.0, 1.0)).powi(2) * (1.0 - cover);
                px = over(slate, a, px);
            }
            let i = row + x as usize * 4;
            for n in 0..4 {
                canvas.px[i + n] = (px[n] * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// The text of a chip: its words in capitals.
fn chip_text(text: &str) -> String {
    text.to_uppercase()
}

fn chip_width(pen: &mut Pen, text: &str) -> f32 {
    pen.tracked_width(&chip_text(text), CAPS) + 14.0 * pen.k
}

/// A chip (the preset's, a badge's) with its right edge at `right`, its middle at `mid`; its
/// width. A small rounded tag: see-through white with a light edge and grey capitals; one with
/// a colour of its own has its ground, edge and letters tinted with it. On a flat ground, solid.
fn draw_chip(pen: &mut Pen, right: f32, mid: f32, text: &str, colour: Option<[u8; 3]>) -> f32 {
    let k = pen.k;
    let w = chip_width(pen, text);
    let half = px::CHIP * k / 2.0;
    let r = Rect::new(right - w, mid - half, right, mid + half, 4.0 * k);
    let glass = pen.glass;
    let ink = {
        let mut s = pen.surface();
        match colour {
            Some(colour) if glass => {
                // (An accent surface: its colour at 0.12 with a 0.32 edge, the letters a lighter tint.)
                s.fill(r, colour, colour, 0.12, None);
                s.outline(r, k.max(1.0), colour, 0.32);
                std::array::from_fn(|n| (f32::from(colour[n]) + (f32::from(MIST[n]) - f32::from(colour[n])) * 0.3) as u8)
            }
            Some(colour) => {
                s.fill(r, colour, colour, 1.0, None);
                // Dark text on amber and white, white on red.
                if colour[1] > 140 { SLATE } else { MIST }
            }
            None => {
                s.fill(r, MIST, MIST, if glass { 0.06 } else { 0.12 }, None);
                s.outline(r, k.max(1.0), MIST, 0.12);
                SECONDARY
            }
        }
    };
    pen.tracked(right - w + 7.0 * k, mid, &chip_text(text), CAPS, ink);
    w
}

/// The chip of the preset and the key that shows and hides the HUD ("STANDARD · F9").
fn mode_chip(c: &Config) -> String {
    format!("{} \u{b7} F9", preset_word(c.preset))
}

/// The state a rate's colour tells, as a colour of its own: green where it is good.
fn state_colour(colour: [u8; 3], p: &Palette) -> [u8; 3] {
    if colour == p.bad || colour == p.warn {
        colour
    } else {
        p.good
    }
}

/// The width of the frame rate's "FPS" (with the square of its state before it).
fn fps_tag_width(pen: &mut Pen, c: &Config) -> f32 {
    let square = if c.colors { 9.0 * pen.k } else { 0.0 };
    square + pen.tracked_width(t("hud.label.fps"), CAPS)
}

/// The frame rate's "FPS" in spaced capitals with its middle at `mid`, after a small square in
/// the colour of the rate's state (as the launcher marks a state); its width.
fn fps_tag(pen: &mut Pen, x: f32, mid: f32, colour: [u8; 3], c: &Config, p: &Palette) -> f32 {
    let k = pen.k;
    let mut at = x;
    if c.colors {
        let q = 5.0 * k;
        let state = state_colour(colour, p);
        pen.surface().fill(
            Rect::new(at, mid - q / 2.0, at + q, mid + q / 2.0, 1.0 * k),
            state,
            state,
            1.0,
            None,
        );
        at += 9.0 * k;
    }
    at += pen.tracked(at, mid, t("hud.label.fps"), CAPS, p.label);
    at - x
}

/// A caption: a label in small spaced capitals.
fn caption(text: &str) -> String {
    text.to_uppercase()
}

/// The width of a row's values: `a`, then `b` a little apart.
fn values_width(pen: &mut Pen, a: &Option<Cell>, b: &Cell) -> f32 {
    let k = pen.k;
    match a {
        Some(a) => pen.cell_width(a) + 9.0 * k + pen.cell_width(b),
        None => pen.cell_width(b),
    }
}

/// A row's values from `x` with their middle at `mid`.
fn draw_values(pen: &mut Pen, x: f32, mid: f32, a: &Option<Cell>, b: &Cell) {
    let k = pen.k;
    let mut at = x;
    if let Some(a) = a {
        at += pen.draw_cell(at, mid, a) + 9.0 * k;
    }
    pen.draw_cell(at, mid, b);
}

/// A stat: its caption over its value, held at `x` (its left, or its right when `right`).
#[allow(clippy::too_many_arguments)]
fn draw_stat(pen: &mut Pen, x: f32, top: f32, label: &str, a: &Option<Cell>, b: &Cell, right: bool, p: &Palette) {
    let k = pen.k;
    let label = caption(label);
    let (lw, vw) = (pen.tracked_width(&label, CAPS), values_width(pen, a, b));
    let (lx, vx) = if right { (x - lw, x - vw) } else { (x, x) };
    pen.tracked(lx, top + 6.0 * k, &label, CAPS, p.label);
    draw_values(pen, vx, top + 22.0 * k, a, b);
}

/// The width [`draw_stat`] takes.
fn stat_width(pen: &mut Pen, label: &str, a: &Option<Cell>, b: &Cell) -> f32 {
    let label = caption(label);
    pen.tracked_width(&label, CAPS).max(values_width(pen, a, b))
}

/// The panel's warnings (memory near full, a low rate) as one line, and its colour: red if one
/// of them is past its limit, else amber.
fn warning_line(badges: &[Badge], p: &Palette) -> Option<(String, [u8; 3])> {
    let warns: Vec<&Badge> = badges.iter().filter(|b| b.2).collect();
    if warns.is_empty() {
        return None;
    }
    let colour = if warns.iter().any(|b| b.1 == p.bad) { p.bad } else { p.warn };
    Some((warns.iter().map(|b| b.0.as_str()).collect::<Vec<_>>().join("  \u{b7}  "), colour))
}

/// A small warning sign (a triangle with an exclamation mark) with its middle at (`x`, `mid`),
/// `h` high.
fn warn_icon(pen: &mut Pen, x: f32, mid: f32, h: f32, colour: [u8; 3]) {
    let k = pen.k;
    let mut s = pen.surface();
    let half = h * 0.58;
    s.polygon(&[(x, mid - h / 2.0), (x + half, mid + h / 2.0), (x - half, mid + h / 2.0)], colour, 1.0);
    let ink = SLATE;
    let t = (1.3 * k).max(1.0);
    s.fill(Rect::new(x - t / 2.0, mid - h * 0.18, x + t / 2.0, mid + h * 0.2, t / 2.0), ink, ink, 1.0, None);
    s.fill(Rect::new(x - t / 2.0, mid + h * 0.28, x + t / 2.0, mid + h * 0.28 + t, t / 2.0), ink, ink, 1.0, None);
}

fn lay_panel(pen: &mut Pen, items: &[Item], badges: &[Badge], c: &Config, p: &Palette) -> Layout {
    let k = pen.k;
    let mut y = px::TOP * k;
    let mut width = px::MIN_W * k;
    let pad2 = 2.0 * px::PAD * k;
    // The header: the emblem and the preset's chip, then the badges' chips at the right (the
    // ones that do not warn).
    if c.header {
        let mut need = brand::logo_width(EMBLEM_H * k) + 8.0 * k + chip_width(pen, &mode_chip(c));
        for b in badges.iter().filter(|b| !b.2) {
            need += 6.0 * k + chip_width(pen, &b.0);
        }
        width = width.max(need + pad2);
        y += px::HEADER * k;
    }
    let warn_at = warning_line(badges, p).map(|(text, _)| {
        let need = 18.0 * k + pen.width(&text, semi(12.0));
        width = width.max(need + pad2);
        let at = y;
        y += px::WARN * k;
        at
    });
    // The grid: a cell's caption over its value, two cells a line where both are of a kind and
    // narrow enough; the half's width is that of the widest half cell.
    let mut half = 0.0f32;
    let mut at = Vec::with_capacity(items.len());
    let mut open: Option<u8> = None;
    for item in items {
        let (column, h) = match item {
            Item::Row { label, a, b, group, meter: None } => {
                let w = stat_width(pen, label, a, b);
                if w > px::HALF_MAX * k {
                    width = width.max(w + pad2);
                    open = None;
                    (2, px::CELL)
                } else {
                    half = half.max(w);
                    if open == Some(*group) {
                        open = None;
                        // (Beside the cell before it, at its top.)
                        let (_, top, h) = at.last().copied().unwrap_or((0, y, px::CELL * k));
                        at.push((1, top, h));
                        continue;
                    }
                    open = Some(*group);
                    (0, px::CELL)
                }
            }
            other => {
                open = None;
                match other {
                    Item::Hero { fps, ms, shown, .. } => {
                        let mut w = pen.width(fps, HERO) + 8.0 * k + fps_tag_width(pen, c);
                        if let Some(ms) = ms {
                            w += 20.0 * k + stat_width(pen, t("hud.label.frametime"), &None, ms);
                        }
                        if let Some(shown) = shown {
                            w += 20.0 * k + stat_width(pen, t("hud.label.fg_short"), &None, shown);
                        }
                        width = width.max(w + pad2);
                        (2, px::HERO)
                    }
                    Item::Row { label, a, b, .. } => {
                        let w = pen.tracked_width(&caption(label), CAPS) + 16.0 * k + values_width(pen, a, b);
                        width = width.max(w + pad2);
                        (2, px::METER_ROW)
                    }
                    Item::Pool { name, size, .. } => {
                        let w = pen.width(name, segoe(12.0)) + 16.0 * k + pen.cell_width(size);
                        width = width.max(w + pad2);
                        (2, px::POOL)
                    }
                    Item::Graph => (2, px::GRAPH),
                    Item::Rule => (2, px::RULE),
                }
            }
        };
        at.push((column, y, h * k));
        y += h * k;
    }
    width = width.max(2.0 * half + px::COLUMN_GAP * k + pad2);
    Layout {
        w: width,
        h: y + px::BOTTOM * k,
        at,
        warn_at,
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_panel(
    pen: &mut Pen,
    items: &[Item],
    layout: &Layout,
    badges: &[Badge],
    s: &Snapshot,
    c: &Config,
    p: &Palette,
) {
    let k = pen.k;
    let width = layout.w;
    let (left, right) = (px::PAD * k, width - px::PAD * k);
    let column = left + (right - left + px::COLUMN_GAP * k) / 2.0;
    if c.header {
        let mid = px::TOP * k + px::HEADER * k / 2.0 - 2.0 * k;
        // The emblem alone, and the preset's chip beside it; the badges' chips at the right.
        let emblem = pen.surface().logo(left, mid, EMBLEM_H * k);
        let chip = mode_chip(c);
        let cw = chip_width(pen, &chip);
        draw_chip(pen, left + emblem + 8.0 * k + cw, mid, &chip, None);
        let mut at = right;
        for b in badges.iter().filter(|b| !b.2) {
            at -= draw_chip(pen, at, mid, &b.0, Some(b.1)) + 6.0 * k;
        }
    }
    if let (Some(top), Some((text, colour))) = (layout.warn_at, warning_line(badges, p)) {
        let mid = top + px::WARN * k / 2.0 - 2.0 * k;
        warn_icon(pen, left + 6.0 * k, mid, 10.0 * k, colour);
        pen.draw(left + 18.0 * k, mid, &text, semi(12.0), colour);
    }
    for (item, &(col, top, height)) in items.iter().zip(&layout.at) {
        let x = if col == 1 { column } else { left };
        match item {
            Item::Hero { fps, colour, ms, shown } => {
                let mid = top + height / 2.0;
                let at = left + pen.draw(left, mid, fps, HERO, *colour) + 8.0 * k;
                fps_tag(pen, at, mid + 10.0 * k, *colour, c, p);
                // The stats at the right: the frame time, and the rate shown with frame generation.
                let stat_top = mid - 15.0 * k;
                let mut edge = right;
                if let Some(ms) = ms {
                    let w = stat_width(pen, t("hud.label.frametime"), &None, ms);
                    draw_stat(pen, edge, stat_top, t("hud.label.frametime"), &None, ms, true, p);
                    edge -= w + 20.0 * k;
                }
                if let Some(shown) = shown {
                    draw_stat(pen, edge, stat_top, t("hud.label.fg_short"), &None, shown, true, p);
                }
            }
            Item::Graph => graph(pen, s, c, p, (left, top + 4.0 * k, right, top + height - 6.0 * k), true),
            Item::Row { label, a, b, meter: None, .. } => draw_stat(pen, x, top + 4.0 * k, label, a, b, false, p),
            Item::Row { label, a, b, meter: Some(m), .. } => {
                // The caption and the value over a slim bar.
                let mid = top + 10.0 * k;
                pen.tracked(left, mid, &caption(label), CAPS, p.label);
                let vw = values_width(pen, a, b);
                draw_values(pen, right - vw, mid, a, b);
                let y = top + 21.0 * k;
                meter_bar(pen, m, (left, y, right, y + px::METER * k), p);
            }
            Item::Pool { name, colour, size, share } => {
                let mid = top + 8.0 * k;
                pen.draw(left, mid, name, segoe(12.0), *colour);
                pen.right_cell(right, mid, size);
                let y = top + 19.0 * k;
                let end = left + share.clamp(0.0, 1.0) * (right - left);
                let (track, ta) = pen.track(p);
                let thick = (2.0 * k).max(1.0);
                let round = if pen.glass { thick / 2.0 } else { 0.0 };
                let whole = Rect::new(left, y, right, y + thick, round);
                let mut sf = pen.surface();
                sf.fill(whole, track, track, ta * 0.8, None);
                if end > left {
                    sf.fill(Rect::new(left, y, end.max(left + 1.0), y + thick, round), *colour, *colour, 1.0, None);
                }
            }
            Item::Rule => {
                let mid = top + height / 2.0;
                let (rgb, a) = pen.hair(p);
                pen.surface().fill(Rect::new(left, mid, right, mid + k.max(1.0), 0.0), rgb, rgb, a, None);
            }
        }
    }
}

/// A meter's track, its parts and its mark in `(x0, y0, x1, y1)`: on glass a rounded
/// see-through track with the parts laid in it.
fn meter_bar(pen: &mut Pen, m: &Meter, (x0, y0, x1, y1): (f32, f32, f32, f32), p: &Palette) {
    let k = pen.k;
    let (track, ta) = pen.track(p);
    let glass = pen.glass;
    let whole = Rect::new(x0, y0, x1, y1, if glass { (y1 - y0) / 2.0 } else { 0.0 });
    let mut s = pen.surface();
    s.fill(whole, track, track, ta, None);
    let mut at = x0;
    for &(share, colour) in &m.parts {
        let end = (at + share.clamp(0.0, 1.0) * (x1 - x0)).min(x1);
        if end > at {
            // (A hairline of the ground between parts: segments.)
            let gap = if end - at > 3.0 * k { k.max(1.0) } else { 0.0 };
            s.fill(Rect::new(at, y0, end - gap, y1, 0.0), colour, colour, 1.0, glass.then_some(whole));
        }
        at = end;
    }
    if let Some(mark) = m.mark {
        let x = (x0 + mark.clamp(0.0, 1.0) * (x1 - x0)).min(x1 - k.max(1.0));
        s.fill(
            Rect::new(x, y0 - 2.0 * k, x + (1.5 * k).max(1.0), y1 + 2.0 * k, 0.75 * k),
            p.value,
            p.value,
            1.0,
            None,
        );
    }
}

/// A frame this much longer than the target's frame time is drawn amber in the graph.
const SLOW: f32 = 1.15;

/// The frame-time graph in `(x0, y0, x1, y1)`: a thin smooth line through the last frames'
/// times over a faint baseline and the target's frame time as a dashed line, a faint fill under
/// it; where it passes the target's frame time it is amber, at a hitch (more than twice the
/// median) red, up to the top; the newest frame a red dot. Its top is half again the slowest
/// tenth's time (at least the target's and a half).
fn graph(
    pen: &mut Pen,
    s: &Snapshot,
    c: &Config,
    p: &Palette,
    (x0, y0, x1, y1): (f32, f32, f32, f32),
    dense: bool,
) {
    let k = pen.k;
    let target = 1000.0 / f32::from(c.fps_target.max(1));
    let times: &[f32] = if dense { &s.graph } else { &s.graph[s.graph.len().saturating_sub(48)..] };
    let mut sorted = times.to_vec();
    sorted.sort_by(f32::total_cmp);
    let at = |q: f32| sorted.get(((sorted.len() as f32 - 1.0) * q) as usize).copied().unwrap_or(0.0);
    let median = s.rates.median_ms.unwrap_or_else(|| at(0.5));
    let top = (at(0.9) * 1.5).max(target * 1.5).max(4.0);
    let base = y1 - k.max(1.0);
    let line_w = (1.5 * k).max(1.0);
    let y_of = |ms: f32| base - (ms / top).clamp(0.0, 1.0) * (base - y0 - line_w);
    let light = if p.ground.is_some() && p.value != Theme::Revive.palette().value { p.label } else { SECONDARY };
    let (track, ta) = pen.track(p);
    let mut sf = pen.surface();
    sf.fill(Rect::new(x0, base, x1, y1, 0.0), track, track, ta, None);
    sf.dashes(x0, x1, y_of(target), k.max(1.0), (3.0 * k, 3.0 * k), p.label, 0.4);
    let n = times.len();
    if n < 2 {
        return;
    }
    let step = (x1 - x0) / (n - 1) as f32;
    let pts: Vec<(f32, f32, [u8; 3])> = times
        .iter()
        .enumerate()
        .map(|(i, &ms)| {
            let hitch = median > 0.0 && ms > HITCH * median;
            let colour = if hitch {
                p.bad
            } else if ms > target * SLOW {
                p.warn
            } else {
                light
            };
            (x0 + i as f32 * step, if hitch { y0 + line_w } else { y_of(ms) }, colour)
        })
        .collect();
    // The fill under the line, fading down to the baseline.
    sf.under(&pts.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>(), base, light, 0.12, 0.0);
    for pair in pts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        // (A part touching a slow frame takes its colour: the worse of its two ends.)
        let colour = if a.2 == p.bad || b.2 == p.bad {
            p.bad
        } else if a.2 == p.warn || b.2 == p.warn {
            p.warn
        } else {
            light
        };
        sf.line((a.0, a.1), (b.0, b.1), line_w, colour, 1.0);
    }
    if let Some(&(x, y, _)) = pts.last() {
        let r = (2.2 * k).max(1.5);
        sf.fill(Rect::new(x - r, y - r, x + r, y + r, r), p.accent, p.accent, 1.0, None);
    }
}

/// Where a bar's first cell can start: after its stripe (a flat ground's).
fn bar_start(pen: &Pen, c: &Config) -> f32 {
    let stripe = c.accent_bar && !pen.glass;
    (px::PAD - 2.0 + if stripe { 3.0 } else { 0.0 }) * pen.k
}

/// Where a bar's cells go: each cell's left and width. Each cell is a caption over a value,
/// the frame rate large, the graph a short line.
fn lay_bar(pen: &mut Pen, items: &[Item], badges: &[Badge], c: &Config) -> Layout {
    let k = pen.k;
    let mut x = bar_start(pen, c);
    // The emblem first.
    x += brand::logo_width(BAR_LOGO_H * k) + 4.0 * k;
    let mut at = Vec::new();
    for item in items {
        x += px::BAR_GAP * k;
        let w = match item {
            Item::Hero { fps, shown, .. } => {
                let mut w = pen.width(fps, BAR_HERO) + 6.0 * k + fps_tag_width(pen, c);
                if let Some(shown) = shown {
                    w += 14.0 * k + stat_width(pen, t("hud.label.fg_short"), &None, shown);
                }
                w
            }
            Item::Row { label, a, b, .. } => stat_width(pen, label, a, b),
            Item::Graph => px::SPARK_W * k,
            Item::Pool { .. } | Item::Rule => 0.0,
        };
        at.push((2, x, w));
        x += w;
    }
    for b in badges {
        x += 8.0 * k + chip_width(pen, &b.0);
    }
    Layout { w: x + px::PAD * k, h: px::BAR_H * k, at, warn_at: None }
}

#[allow(clippy::too_many_arguments)]
fn draw_bar(
    pen: &mut Pen,
    items: &[Item],
    layout: &Layout,
    badges: &[Badge],
    s: &Snapshot,
    c: &Config,
    p: &Palette,
) {
    let k = pen.k;
    let mid = layout.h / 2.0;
    let left = bar_start(pen, c);
    pen.surface().logo(left, mid + BAR_LOGO_DROP * k, BAR_LOGO_H * k);
    let mut end = 0.0f32;
    for (i, (item, &(_, x, w))) in items.iter().zip(&layout.at).enumerate() {
        if w <= 0.0 {
            continue;
        }
        if i > 0 {
            let at = x - px::BAR_GAP * k / 2.0;
            let (rgb, a) = pen.hair(p);
            pen.surface().fill(Rect::new(at, mid - 12.0 * k, at + k.max(1.0), mid + 12.0 * k, 0.0), rgb, rgb, a, None);
        }
        let stat_top = mid - 15.0 * k;
        match item {
            Item::Hero { fps, colour, shown, .. } => {
                let mut at = x + pen.draw(x, mid, fps, BAR_HERO, *colour) + 6.0 * k;
                at += fps_tag(pen, at, mid + 6.0 * k, *colour, c, p);
                if let Some(shown) = shown {
                    draw_stat(pen, at + 14.0 * k, stat_top, t("hud.label.fg_short"), &None, shown, false, p);
                }
            }
            Item::Row { label, a, b, .. } => draw_stat(pen, x, stat_top, label, a, b, false, p),
            Item::Graph => graph(pen, s, c, p, (x, mid - 12.0 * k, x + w, mid + 12.0 * k), false),
            Item::Pool { .. } | Item::Rule => {}
        }
        end = x + w;
    }
    let mut at = end + 8.0 * k;
    for b in badges {
        let bw = chip_width(pen, &b.0);
        draw_chip(pen, at + bw, mid, &b.0, Some(b.1));
        at += bw + 8.0 * k;
    }
}

#[cfg(test)]
mod tests {
    use super::super::config::Accent;
    use super::super::snapshot::{Pool, Rates, Snapshot};
    use super::*;

    fn l(key: &'static str) -> &'static str {
        vx_core::i18n::lookup(key).unwrap_or(key)
    }

    fn rows(s: &Snapshot, c: &Config, p: &Palette, bar: bool) -> Vec<Item> {
        items(s, c, p, bar)
    }

    fn sample() -> Snapshot {
        Snapshot {
            rates: Rates {
                fps: Some(62.0),
                frame_ms: Some(16.1),
                low1: Some(48.0),
                low01: Some(27.0),
                min: Some(26.0),
                avg: Some(60.5),
                max: Some(71.0),
                longest_ms: Some(38.5),
                median_ms: Some(16.9),
                hitches_per_min: Some(3.0),
                even_share: Some(0.94),
                spread_ms: Some(1.8),
            },
            shown_fps: Some(124.0),
            graph: vec![16.0; 180],
            gpu_busy: Some(86.0),
            gpu_ms: Some(13.9),
            cpu_load: Some(34.0),
            cpu_ms: Some(3.1),
            vram: Some((7_400 << 20, 11_800 << 20)),
            vram_target: Some(11_200 << 20),
            vram_delta: Some(300 << 20),
            pools: [
                ("streamed textures", 3_200u64 << 20, Some(320i64 << 20)),
                ("texture objects", 2_100 << 20, None),
                ("geometry pieces", 900 << 20, Some(-40 << 20)),
                ("title memory copies", 400 << 20, None),
                ("ray tracing", 285 << 20, None),
                ("bind scratch, tables", 40 << 20, None),
                ("sharpening", 12 << 20, None),
            ]
            .into_iter()
            .enumerate()
            .map(|(rank, (name, bytes, delta))| Pool {
                name: name.into(),
                bytes,
                colour: super::super::snapshot::pool_colour(rank),
                delta,
            })
            .collect(),
            commit: Some(9_800 << 20),
            commit_delta: Some(40 << 20),
            ram: Some((21_300 << 20, 32_000 << 20)),
            upscaler: Some(("DLSS", 2.0 / 3.0)),
            generation: (2, "DLSS"),
            render: Some(((1712, 960), (2560, 1440))),
            output: (2560, 1440),
            pipelines: Some((89_215, 2, 5)),
            copied_mb: Some(0.3),
            clock: Some((21, 47)),
        }
    }

    fn empty() -> Snapshot {
        Snapshot {
            rates: Rates::default(),
            shown_fps: None,
            graph: Vec::new(),
            gpu_busy: None,
            gpu_ms: None,
            cpu_load: None,
            cpu_ms: None,
            vram: None,
            vram_target: None,
            vram_delta: None,
            pools: Vec::new(),
            commit: None,
            commit_delta: None,
            ram: None,
            upscaler: None,
            generation: (0, ""),
            render: None,
            output: (0, 0),
            pipelines: None,
            copied_mb: None,
            clock: None,
        }
    }

    fn custom(widgets: &[Widget]) -> Config {
        Config {
            preset: Preset::Custom,
            widgets: widgets.to_vec(),
            ..Config::default()
        }
    }

    fn cell(text: &str, font: Font, colour: [u8; 3]) -> (String, Font, [u8; 3]) {
        (text.to_owned(), font, colour)
    }

    fn row_parts<'a>(items: &'a [Item], label: &str) -> &'a Item {
        items
            .iter()
            .find(|i| matches!(i, Item::Row { label: l, .. } if l == label))
            .unwrap_or_else(|| panic!("no row {label}"))
    }

    #[test]
    fn items_standard_panel_builds_the_rows_in_order() {
        let s = sample();
        let c = Config::default();
        let p = Theme::Revive.palette();
        let items = rows(&s, &c, &p, false);
        // Hero, Graph, Rule, Low1, Low01, Longest, Gpu, Cpu, Vram, Commit, Ram, Upscaler, FrameGen.
        assert_eq!(items.len(), 13, "{items:#?}");
        let Item::Hero {
            fps,
            colour,
            ms,
            shown,
        } = &items[0]
        else {
            panic!("no hero");
        };
        assert_eq!(fps, "62");
        assert_eq!(*colour, p.value);
        assert_eq!(
            ms,
            &Some(vec![
                cell("16.1", semi(15.0), p.value),
                cell("ms", UNIT, p.label),
            ])
        );
        assert_eq!(
            shown,
            &Some(vec![
                cell("124", VALUE, p.value),
                cell("fps", UNIT, p.label),
            ])
        );
        assert_eq!(items[1], Item::Graph);
        assert_eq!(items[2], Item::Rule);
        let Item::Row {
            label, a, b, group, ..
        } = &items[3]
        else {
            panic!("no Low1 row");
        };
        assert_eq!(label.as_str(), l("hud.label.low1"));
        assert_eq!(*group, 1);
        assert_eq!(
            a,
            &Some(vec![cell("48", VALUE, p.warn), cell("fps", UNIT, p.label),])
        );
        assert_eq!(
            b,
            &vec![cell("20.8", VALUE, p.warn), cell("ms", UNIT, p.label),]
        );
        let Item::Row {
            label, a, b, group, ..
        } = &items[4]
        else {
            panic!("no Low01 row");
        };
        assert_eq!(label.as_str(), l("hud.label.low01"));
        assert_eq!(*group, 1);
        assert_eq!(
            a,
            &Some(vec![cell("27", VALUE, p.bad), cell("fps", UNIT, p.label),])
        );
        assert_eq!(
            b,
            &vec![cell("37.0", VALUE, p.bad), cell("ms", UNIT, p.label),]
        );
        let Item::Row { label, a, b, .. } = &items[5] else {
            panic!("no longest row");
        };
        assert_eq!(label.as_str(), l("hud.label.longest"));
        assert_eq!(
            a,
            &Some(vec![cell("26", VALUE, p.label), cell("fps", UNIT, p.label),])
        );
        assert_eq!(
            b,
            &vec![cell("38.5", VALUE, p.label), cell("ms", UNIT, p.label),]
        );
        let Item::Row {
            label, a, b, group, ..
        } = &items[6]
        else {
            panic!("no Gpu row");
        };
        assert_eq!(label.as_str(), l("hud.label.gpu"));
        assert_eq!(*group, 2);
        assert_eq!(
            a,
            &Some(vec![cell("86", VALUE, p.value), cell("%", UNIT, p.label)])
        );
        assert_eq!(
            b,
            &vec![cell("13.9", VALUE, p.value), cell("ms", UNIT, p.label)]
        );
        let Item::Row {
            label, a, b, group, ..
        } = &items[7]
        else {
            panic!("no Cpu row");
        };
        assert_eq!(label.as_str(), l("hud.label.cpu"));
        assert_eq!(*group, 2);
        assert_eq!(
            a,
            &Some(vec![cell("34", VALUE, p.value), cell("%", UNIT, p.label)])
        );
        assert_eq!(
            b,
            &vec![cell("3.1", VALUE, p.value), cell("ms", UNIT, p.label)]
        );
        let Item::Row {
            label,
            a,
            b,
            meter,
            group,
        } = &items[8]
        else {
            panic!("no Vram row");
        };
        assert_eq!(label.as_str(), l("hud.label.vram"));
        assert_eq!(*a, None);
        assert_eq!(*group, 3);
        assert_eq!(
            b,
            &vec![
                cell("+300 MB  ", SMALL, p.bad),
                cell("7.2", VALUE, p.value),
                cell("/ 10.9 / 11.5 GB", UNIT, p.label),
            ]
        );
        let meter = meter.as_ref().expect("vram meter");
        assert_eq!(meter.parts.len(), 8);
        assert_eq!(meter.parts[0], (3_200.0 / 11_800.0, s.pools[0].colour));
        let rest = ((7_400 - 6_937) << 20) as f32 / (11_800u64 << 20) as f32;
        assert_eq!(meter.parts[7], (rest, [0x3A, 0x46, 0x57]));
        assert_eq!(meter.mark, Some(1.0));
        let Item::Row {
            label, a, b, group, ..
        } = &items[9]
        else {
            panic!("no commit row");
        };
        assert_eq!(label.as_str(), l("hud.label.commit"));
        assert_eq!(*a, None);
        assert_eq!(*group, 3);
        assert_eq!(
            b,
            &vec![
                cell("+40 MB  ", SMALL, p.label),
                cell("9.6", VALUE, p.value),
                cell("GB", UNIT, p.label),
            ]
        );
        let Item::Row {
            label, a, b, meter, ..
        } = &items[10]
        else {
            panic!("no ram row");
        };
        assert_eq!(label.as_str(), l("hud.label.ram"));
        assert_eq!(*a, None);
        assert_eq!(
            b,
            &vec![cell("20.8", VALUE, p.value), cell("/ 31 GB", UNIT, p.label),]
        );
        let meter = meter.as_ref().expect("ram meter");
        assert_eq!(meter.parts, vec![(21_300.0 / 32_000.0, SECONDARY)]);
        assert_eq!(meter.mark, None);
        let Item::Row { label, a, b, .. } = &items[11] else {
            panic!("no Upscaler row");
        };
        assert_eq!(label.as_str(), l("hud.label.upscaler"));
        assert_eq!(*a, None);
        assert_eq!(
            b,
            &vec![
                cell("DLSS", VALUE, p.value),
                cell(l("hud.mode.quality"), UNIT, p.label),
            ]
        );
        let Item::Row { label, a, b, .. } = &items[12] else {
            panic!("no FrameGen row");
        };
        assert_eq!(label.as_str(), l("hud.label.fg"));
        assert_eq!(
            a,
            &Some(vec![
                cell("2\u{d7}", VALUE, p.value),
                cell("DLSS", UNIT, p.label),
            ])
        );
        assert_eq!(
            b,
            &vec![cell("124", VALUE, p.value), cell("fps", UNIT, p.label),]
        );
    }

    #[test]
    fn items_standard_bar_keeps_frame_time_and_drops_panel_only_rows() {
        let s = sample();
        let c = Config::default();
        let p = Theme::Revive.palette();
        let items = rows(&s, &c, &p, true);
        // Hero, FrameTime, Graph, Low1, Low01, Gpu, Cpu, Vram, Commit, Upscaler, FrameGen.
        assert_eq!(items.len(), 11, "{items:#?}");
        let Item::Hero { ms, shown, .. } = &items[0] else {
            panic!("no hero");
        };
        assert_eq!(*ms, None);
        assert!(shown.is_some());
        let Item::Row { label, a, b, .. } = &items[1] else {
            panic!("no FrameTime row");
        };
        assert_eq!(label.as_str(), l("hud.label.frametime"));
        assert_eq!(*a, None);
        assert_eq!(
            b,
            &vec![cell("16.1", VALUE, p.value), cell("ms", UNIT, p.label),]
        );
        assert_eq!(items[2], Item::Graph);
        // In the bar the lows show the rate only.
        let Item::Row { label, a, b, .. } = &items[3] else {
            panic!("no Low1 row");
        };
        assert_eq!(label.as_str(), l("hud.label.low1"));
        assert_eq!(*a, None);
        assert_eq!(
            b,
            &vec![cell("48", VALUE, p.warn), cell("fps", UNIT, p.label),]
        );
        let Item::Row { label, a, b, .. } = &items[4] else {
            panic!("no Low01 row");
        };
        assert_eq!(label.as_str(), l("hud.label.low01"));
        assert_eq!(*a, None);
        assert_eq!(
            b,
            &vec![cell("27", VALUE, p.bad), cell("fps", UNIT, p.label),]
        );
        assert!(!items.iter().any(
            |i| matches!(i, Item::Row { label, .. } if label.as_str() == l("hud.label.longest"))
        ));
        let Item::Row {
            label, b, meter, ..
        } = &items[7]
        else {
            panic!("no Vram row");
        };
        assert_eq!(label.as_str(), l("hud.label.vram"));
        assert_eq!(
            b,
            &vec![
                cell("7.2", VALUE, p.value),
                cell("/ 11.5 GB", UNIT, p.label),
            ]
        );
        assert_eq!(*meter, None);
        assert!(
            !items.iter().any(
                |i| matches!(i, Item::Row { label, .. } if label.as_str() == l("hud.label.ram"))
            )
        );
        assert!(!items.iter().any(|i| matches!(i, Item::Rule)));
    }

    #[test]
    fn items_compact_bar_appends_a_graph_and_minimal_bar_does_not() {
        let s = sample();
        let p = Theme::Revive.palette();
        let c = Config {
            preset: Preset::Compact,
            ..Config::default()
        };
        let items = rows(&s, &c, &p, true);
        // Hero, FrameTime, Low1, and the bar's own graph at the end.
        assert_eq!(items.len(), 4, "{items:#?}");
        assert!(matches!(items[0], Item::Hero { .. }));
        assert!(matches!(items[1], Item::Row { .. }));
        assert!(matches!(items[2], Item::Row { .. }));
        assert_eq!(items[3], Item::Graph);
        let c = Config {
            preset: Preset::Minimal,
            ..Config::default()
        };
        let items = rows(&s, &c, &p, true);
        assert_eq!(items.len(), 1);
        assert!(matches!(items[0], Item::Hero { .. }));
        // A compact panel already has the graph in its widgets.
        let items = rows(&s, &c, &p, false);
        assert_eq!(items.len(), 1);
        let c = Config {
            preset: Preset::Compact,
            ..Config::default()
        };
        // A compact panel has no graph of its own.
        let items = rows(&s, &c, &p, false);
        assert_eq!(items.len(), 3);
        assert!(!items.contains(&Item::Graph));
    }

    #[test]
    fn items_missing_values_show_dashes() {
        let s = empty();
        let p = Theme::Revive.palette();
        let c = custom(&[
            Widget::Fps,
            Widget::Low1,
            Widget::Low01,
            Widget::MinMaxAvg,
            Widget::Graph,
            Widget::Gpu,
            Widget::Cpu,
            Widget::Vram,
            Widget::VramPools,
            Widget::Ram,
            Widget::Upscaler,
            Widget::FrameGen,
            Widget::Resolution,
            Widget::Pipelines,
            Widget::Copied,
            Widget::Clock,
            Widget::Hitches,
            Widget::Pacing,
        ]);
        let items = rows(&s, &c, &p, false);
        // Hero, Low1, Low01, Longest, MinMaxAvg, Graph, Rule, Gpu, Cpu, Vram, Commit,
        // Pipelines, Copied, Clock, Hitches, Pacing. No VramPools, Ram, Upscaler, FrameGen
        // or Resolution rows without data.
        assert_eq!(items.len(), 16, "{items:#?}");
        let Item::Hero {
            fps,
            colour,
            ms,
            shown,
        } = &items[0]
        else {
            panic!("no hero");
        };
        assert_eq!(fps, DASH);
        assert_eq!(*colour, p.label);
        assert_eq!(*ms, None);
        assert_eq!(*shown, None);
        let dash = vec![cell(DASH, VALUE, p.label)];
        for label in [
            "hud.label.low1",
            "hud.label.low01",
            "hud.label.longest",
            "hud.label.minmaxavg",
            "hud.label.gpu",
            "hud.label.cpu",
            "hud.label.vram",
            "hud.label.commit",
            "hud.label.pipelines",
            "hud.label.copied",
            "hud.label.clock",
            "hud.label.hitches",
            "hud.label.pacing",
        ] {
            let Item::Row { b, .. } = row_parts(&items, l(label)) else {
                panic!("{label} is not a row");
            };
            assert_eq!(b, &dash, "{label}");
        }
        let Item::Row { a, .. } = row_parts(&items, l("hud.label.minmaxavg")) else {
            panic!()
        };
        assert_eq!(*a, None);
        let Item::Row { meter, .. } = row_parts(&items, l("hud.label.vram")) else {
            panic!()
        };
        assert_eq!(*meter, None);
    }

    #[test]
    fn items_vram_colours_and_meter_follow_budget_and_pools() {
        let p = Theme::Revive.palette();
        let c = custom(&[Widget::Vram]);
        // Under 90 %: value colour; the target mark is inside the budget.
        let mut s = empty();
        s.vram = Some((5_000 << 20, 10_000 << 20));
        s.vram_target = Some(8_000 << 20);
        let items = rows(&s, &c, &p, false);
        let Item::Row { b, meter, .. } = &items[0] else {
            panic!("no Vram row");
        };
        assert_eq!(b[0], cell("4.9", VALUE, p.value));
        assert_eq!(b[1], cell("/ 7.8 / 9.8 GB", UNIT, p.label));
        let meter = meter.as_ref().unwrap();
        // No pools: in use up to the target, then the part over it.
        assert_eq!(meter.parts, vec![(0.5, p.value), (0.0, p.bad)]);
        assert_eq!(meter.mark, Some(1.0));
        // 95 %: warn.
        s.vram = Some((9_500 << 20, 10_000 << 20));
        let items = rows(&s, &c, &p, false);
        let Item::Row { b, .. } = &items[0] else {
            panic!()
        };
        assert_eq!(b[0].2, p.warn);
        // Exactly the budget: warn (not over), and over it: bad.
        s.vram = Some((10_000 << 20, 10_000 << 20));
        let items = rows(&s, &c, &p, false);
        let Item::Row { b, .. } = &items[0] else {
            panic!()
        };
        assert_eq!(b[0].2, p.warn);
        s.vram = Some((11_000 << 20, 10_000 << 20));
        let items = rows(&s, &c, &p, false);
        let Item::Row { b, .. } = &items[0] else {
            panic!()
        };
        assert_eq!(b[0].2, p.bad);
        // Without a target, the budget is the mark.
        s.vram = Some((5_000 << 20, 10_000 << 20));
        s.vram_target = None;
        let items = rows(&s, &c, &p, false);
        let Item::Row { b, meter, .. } = &items[0] else {
            panic!()
        };
        assert_eq!(b[1], cell("/ 9.8 / 9.8 GB", UNIT, p.label));
        assert_eq!(meter.as_ref().unwrap().mark, Some(1.0));
    }

    #[test]
    fn items_pool_rows_split_big_and_small_pools() {
        let s = sample();
        let p = Theme::Revive.palette();
        let c = custom(&[Widget::VramPools]);
        let items = rows(&s, &c, &p, false);
        // Five pools of 64 MiB or more, then the rest (52 MiB) as one row.
        assert_eq!(items.len(), 6, "{items:#?}");
        let scale = 11_800.0f32;
        let Item::Pool {
            name,
            colour,
            size,
            share,
        } = &items[0]
        else {
            panic!("no pool");
        };
        assert_eq!(name, "streamed textures");
        assert_eq!(*colour, s.pools[0].colour);
        assert_eq!(
            size,
            &vec![
                cell("+320 MB  ", SMALL, p.bad),
                cell("3.1", VALUE, p.value),
                cell("GB", UNIT, p.label),
            ]
        );
        assert!((*share - 3_200.0 / scale).abs() < 1e-6);
        let Item::Pool { size, .. } = &items[2] else {
            panic!()
        };
        assert_eq!(
            size,
            &vec![
                cell("\u{2212}40 MB  ", SMALL, p.label),
                cell("900", VALUE, p.value),
                cell("MB", UNIT, p.label),
            ]
        );
        // 400 MiB and 285 MiB are still big pools; their deltas show where they have one.
        let Item::Pool { name, size, .. } = &items[3] else {
            panic!()
        };
        assert_eq!(name, "title memory copies");
        assert_eq!(
            size,
            &vec![cell("400", VALUE, p.value), cell("MB", UNIT, p.label),]
        );
        let Item::Pool { name, size, .. } = &items[4] else {
            panic!()
        };
        assert_eq!(name, "ray tracing");
        assert_eq!(
            size,
            &vec![cell("285", VALUE, p.value), cell("MB", UNIT, p.label),]
        );
        let Item::Pool {
            name, colour, size, ..
        } = &items[5]
        else {
            panic!()
        };
        assert_eq!(name.as_str(), l("hud.label.other"));
        assert_eq!(*colour, [0x4A, 0x56, 0x68]);
        assert_eq!(
            size,
            &vec![cell("52", VALUE, p.value), cell("MB", UNIT, p.label),]
        );
        // A single big pool has no rest row; no pools at all give no rows.
        let mut s = empty();
        s.vram = Some((1_000 << 20, 2_000 << 20));
        s.pools = vec![Pool {
            name: "big".into(),
            bytes: 1_000 << 20,
            colour: [1, 2, 3],
            delta: None,
        }];
        let items = rows(&s, &c, &p, false);
        assert_eq!(items.len(), 1);
        let mut s = empty();
        s.vram = Some((1_000 << 20, 2_000 << 20));
        let items = rows(&s, &c, &p, false);
        assert!(items.is_empty());
        // In the bar the pool rows are left out.
        let items = rows(&sample(), &c, &p, true);
        assert!(items.is_empty());
    }

    #[test]
    fn items_hitches_and_pacing_colours_follow_thresholds() {
        let p = Theme::Revive.palette();
        let c = custom(&[Widget::Hitches, Widget::Pacing]);
        let cases = [(6.0, p.bad), (5.9, p.warn), (1.0, p.warn), (0.9, p.good)];
        for (hitches, want) in cases {
            let mut s = empty();
            s.rates.hitches_per_min = Some(hitches);
            let items = rows(&s, &c, &p, false);
            let Item::Row { b, .. } = &items[0] else {
                panic!("no Hitches row");
            };
            assert_eq!(b[0].0, format!("{hitches:.0}"), "{hitches}");
            assert_eq!(b[0].2, want, "{hitches}");
            assert_eq!(b[1].0, l("hud.unit.per_min"));
        }
        for (even, want) in [
            (0.59, p.bad),
            (0.6, p.warn),
            (0.79, p.warn),
            (0.8, p.good),
            (0.94, p.good),
        ] {
            let mut s = empty();
            s.rates.even_share = Some(even);
            s.rates.spread_ms = Some(1.8);
            let items = rows(&s, &c, &p, false);
            let Item::Row { a, b, .. } = &items[1] else {
                panic!("no Pacing row");
            };
            let a = a.as_ref().expect("even share");
            assert_eq!(a[0].0, format!("{:.0}", even * 100.0));
            assert_eq!(a[0].2, want, "{even}");
            assert_eq!(a[1].0, l("hud.unit.even"));
            assert_eq!(
                b,
                &vec![
                    cell("\u{3c3} ", UNIT, p.label),
                    cell("1.8", VALUE, p.value),
                    cell("ms", UNIT, p.label),
                ]
            );
        }
        // A pacing row needs both figures.
        let mut s = empty();
        s.rates.even_share = Some(0.9);
        let items = rows(&s, &c, &p, false);
        let Item::Row { a, b, .. } = &items[1] else {
            panic!()
        };
        assert_eq!(*a, None);
        assert_eq!(b, &vec![cell(DASH, VALUE, p.label)]);
    }

    #[test]
    fn items_pipelines_resolution_clock_and_copied() {
        let p = Theme::Revive.palette();
        let c = custom(&[
            Widget::Pipelines,
            Widget::Resolution,
            Widget::Clock,
            Widget::Copied,
        ]);
        let s = sample();
        let items = rows(&s, &c, &p, false);
        assert_eq!(items.len(), 4, "{items:#?}");
        let Item::Row { b, .. } = &items[0] else {
            panic!("no Pipelines row");
        };
        assert_eq!(
            b,
            &vec![cell("+7  ", VALUE, p.accent), cell("89215", VALUE, p.value),]
        );
        let Item::Row { b, .. } = &items[1] else {
            panic!("no Resolution row");
        };
        assert_eq!(
            b,
            &vec![
                cell("1712\u{d7}960", VALUE, p.value),
                cell("\u{2192} 2560\u{d7}1440", UNIT, p.label),
            ]
        );
        let Item::Row { b, .. } = &items[2] else {
            panic!("no Clock row");
        };
        assert_eq!(b, &vec![cell("21:47", VALUE, p.value)]);
        let Item::Row { b, .. } = &items[3] else {
            panic!("no Copied row");
        };
        assert_eq!(
            b,
            &vec![cell("0.3", VALUE, p.value), cell("MB/frame", UNIT, p.label),]
        );
        // Pipelines with nothing being made or queued show the made count alone.
        let mut s = empty();
        s.pipelines = Some((120, 0, 0));
        s.render = None;
        s.output = (1920, 1080);
        s.clock = Some((3, 5));
        s.copied_mb = Some(2.0);
        let items = rows(&s, &c, &p, false);
        let Item::Row { b, .. } = &items[0] else {
            panic!()
        };
        assert_eq!(b, &vec![cell("120", VALUE, p.value)]);
        let Item::Row { b, .. } = &items[1] else {
            panic!()
        };
        assert_eq!(b, &vec![cell("1920\u{d7}1080", VALUE, p.value)]);
        let Item::Row { b, .. } = &items[2] else {
            panic!()
        };
        assert_eq!(b, &vec![cell("03:05", VALUE, p.value)]);
    }

    #[test]
    fn badges_report_vram_pipelines_and_a_low_rate() {
        let p = Theme::Revive.palette();
        let c = Config::default();
        // The sample: 62.7 % VRAM (no badge), 7 pipelines being made (accent chip), low1 48
        // is above the warning rate (30).
        let b = badges(&sample(), &c, &p);
        assert_eq!(
            b,
            vec![(format!("{} +7", l("hud.badge.compiling")), p.accent, false)]
        );
        // VRAM at 95 %: amber warning.
        let mut s = sample();
        s.vram = Some((950 << 20, 1_000 << 20));
        s.pipelines = None;
        s.rates.low1 = Some(48.0);
        let b = badges(&s, &c, &p);
        assert_eq!(
            b,
            vec![(format!("{} 95%", l("hud.badge.vram")), p.warn, true)]
        );
        // VRAM over the budget: red, and rounded to the whole percent.
        s.vram = Some((1_100 << 20, 1_000 << 20));
        let b = badges(&s, &c, &p);
        assert_eq!(
            b,
            vec![(format!("{} 110%", l("hud.badge.vram")), p.bad, true)]
        );
        // A zero budget says nothing.
        s.vram = Some((100 << 20, 0));
        assert!(badges(&s, &c, &p).is_empty());
        // Exactly at the budget counts as over.
        s.vram = Some((1_000 << 20, 1_000 << 20));
        let b = badges(&s, &c, &p);
        assert_eq!(
            b,
            vec![(format!("{} 100%", l("hud.badge.vram")), p.bad, true)]
        );
        // A light accent turns the compiling chip amber.
        let mut s = sample();
        s.vram = None;
        let light = Config {
            accent: Accent::Rgb([255, 255, 255]),
            ..Config::default()
        };
        let light_p = light.palette();
        let b = badges(&s, &light, &light_p);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].1, light_p.warn);
        // Nothing being compiled or queued: no chip.
        s.pipelines = Some((10, 0, 0));
        assert!(badges(&s, &c, &p).is_empty());
        // A 1 % low under half the target is a red warning; colours off hides it.
        s.pipelines = None;
        s.rates.low1 = Some(29.0);
        let b = badges(&s, &c, &p);
        assert_eq!(
            b,
            vec![(
                format!("{} 29 {}", l("hud.badge.low"), l("hud.label.fps")),
                p.bad,
                true
            )]
        );
        s.rates.low1 = Some(30.0);
        assert!(badges(&s, &c, &p).is_empty());
        s.rates.low1 = Some(10.0);
        let no_colors = Config {
            colors: false,
            ..Config::default()
        };
        assert!(badges(&s, &no_colors, &p).is_empty());
        // The warnings' own limit follows fps_warn when set.
        let warn = Config {
            fps_warn: Some(40),
            ..Config::default()
        };
        s.rates.low1 = Some(35.0);
        let b = badges(&s, &warn, &p);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].2, true);
    }

    #[test]
    fn items_upscaler_frames_and_generation_need_their_data() {
        let p = Theme::Revive.palette();
        let c = custom(&[Widget::Upscaler, Widget::FrameGen]);
        let mut s = empty();
        assert!(items(&s, &c, &p, false).is_empty());
        // Frame generation off (1 or 0 frames per title frame) shows no row; the upscaler
        // alone does.
        s.generation = (1, "DLSS");
        s.upscaler = Some(("FSR", 0.77));
        let items = rows(&s, &c, &p, false);
        assert_eq!(items.len(), 1);
        let Item::Row { label, b, .. } = &items[0] else {
            panic!()
        };
        assert_eq!(label.as_str(), l("hud.label.upscaler"));
        assert_eq!(
            b,
            &vec![
                cell("FSR", VALUE, p.value),
                cell(l("hud.mode.ultra_quality"), UNIT, p.label),
            ]
        );
        // Generation on without a shown rate: the shown side is a dash.
        s.generation = (3, "XeFG");
        s.upscaler = None;
        let items = rows(&s, &c, &p, false);
        assert_eq!(items.len(), 1);
        let Item::Row { label, a, b, .. } = &items[0] else {
            panic!()
        };
        assert_eq!(label.as_str(), l("hud.label.fg"));
        assert_eq!(
            a,
            &Some(vec![
                cell("3\u{d7}", VALUE, p.value),
                cell("XeFG", UNIT, p.label),
            ])
        );
        assert_eq!(b, &vec![cell(DASH, VALUE, p.label)]);
    }
}
