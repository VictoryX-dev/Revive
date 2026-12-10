//! The HUD painted from a [`Snapshot`] as its [`Config`] asks, in the look of ReVIve's
//! performance panel (r6's, the settings menu's faces): a near-black flat ground with a thin
//! border and a red slash at its top left; the ReVIve emblem and REVIVE over a thin red rule, with
//! the preset's name (or warning badges) at the right; the frame rate large in Impact with a red
//! "fps" and the frame time at the right; under it a bar for each of the last frames, the ones
//! past the target's frame time red and the hitches marked; then dense rows, grey labels at the
//! left and their values (tabular figures) in one or two right-aligned columns; the card's memory
//! with a stacked bar, the pools each with a bar under its name. White and grey, red for what is
//! bad, amber for what is near it. The bar (minimal, compact) says the same in one line.
//!
//! Laid out at a 1080-line reference and scaled; the other themes change its colours only.

use super::super::brand;
use super::super::painted::canvas::{Align, Canvas, Face};
use super::config::{Config, Orientation, Palette, Preset, Widget, rate_colour};
use super::shapes::{Rect, Surface};
use super::snapshot::{HITCH, Snapshot};

fn t(key: &'static str) -> &'static str {
    vx_core::i18n::lookup(key).unwrap_or(key)
}

/// The header's word at the right: PERFORMANCE for the standard preset, else the preset's name.
fn preset_word(p: Preset) -> &'static str {
    t(match p {
        Preset::Standard => "hud.label.performance",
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

const fn impact(size: f32) -> Font {
    Font {
        face: Face::Impact,
        size,
    }
}

const fn segoe(size: f32) -> Font {
    Font {
        face: Face::Segoe,
        size,
    }
}

const LABEL: Font = segoe(13.0);
const VALUE: Font = segoe(13.0);
const UNIT: Font = segoe(11.0);
const SMALL: Font = segoe(10.0);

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
    /// A label and its values: one, or two in columns (`a` left of `b`); a bar under it.
    Row {
        label: String,
        a: Option<Cell>,
        b: Cell,
        meter: Option<Meter>,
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

/// A warning in the header: its word and colour.
type Badge = (String, [u8; 3]);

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
        match w {
            Widget::Fps => {
                let shown = (s.generation.0 > 1)
                    .then_some(s.shown_fps)
                    .flatten()
                    .map(|v| {
                        vec![
                            (t("hud.label.fg_short").to_owned(), UNIT, p.label),
                            num(whole(Some(v)), p.value),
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
                            (tenth(ms), segoe(15.0), rate(Some(1000.0 / ms.max(0.001)))),
                            (" ms".into(), segoe(15.0), p.label),
                        ]
                    }),
                    shown,
                });
            }
            Widget::FrameTime if merged_ms => {}
            Widget::FrameTime => out.push(row(
                if bar { "" } else { t("hud.label.frametime") },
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
                    _ => p.value,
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
                        p.value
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
                        parts.push((rest, [96, 96, 104]));
                    }
                    out.push(Item::Row {
                        label: t("hud.label.vram").to_owned(),
                        a: None,
                        b,
                        meter: (!bar).then(|| Meter {
                            parts,
                            mark: Some(budget as f32 / scale),
                        }),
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
                        colour: [110, 110, 116],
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
                    out.push(row(
                        t("hud.label.ram"),
                        None,
                        vec![
                            num(format!("{:.1}", gb(used)), p.value),
                            unit(&format!("/ {:.0} GB", gb(total))),
                        ],
                    ));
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
            ));
        } else if share >= 0.9 {
            out.push((
                format!("{} {:.0}%", t("hud.badge.vram"), share * 100.0),
                p.warn,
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
        ));
    }
    if let Some(low) = s.rates.low1
        && c.colors
        && low + 0.5 < f32::from(c.warn_fps())
    {
        out.push((t("hud.badge.low").to_owned(), p.bad));
    }
    out
}

/// Sizes of the reference (1080 lines, 100 %), in its pixels.
mod px {
    pub const PAD: f32 = 12.0;
    pub const HEADER: f32 = 28.0;
    pub const HERO: f32 = 46.0;
    pub const GRAPH: f32 = 38.0;
    pub const ROW: f32 = 19.0;
    pub const METER: f32 = 4.0;
    pub const POOL: f32 = 20.0;
    pub const RULE: f32 = 7.0;
    pub const MIN_W: f32 = 272.0;
    pub const COLUMN_GAP: f32 = 14.0;
    pub const BAR_H: f32 = 32.0;
    pub const SPARK_W: f32 = 64.0;
    pub const SLASH_W: f32 = 67.0;
    pub const SLASH_H: f32 = 3.0;
}

/// The emblem's height in the panel's header and in the bar, in the reference's pixels.
const LOGO_H: f32 = 17.0;
const BAR_LOGO_H: f32 = 18.0;
/// How far below the text's middle the emblem's middle goes (Impact's capitals stand a little
/// below the middle the pen gives them), in the panel's header and in the bar.
const LOGO_DROP: f32 = 1.0;
const BAR_LOGO_DROP: f32 = 0.5;

/// Text laid out on one canvas: measured with it, then drawn with its middle at a height.
struct Pen<'a> {
    c: &'a mut Canvas,
    k: f32,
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
        (self
            .c
            .text(x, top, size, 400, colour, 1.0, Align::Left, text)
            - 3.0)
            .max(0.0)
    }

    /// The REVIVE wordmark with its left edge at `x`, its middle at `mid`: its V and I in the
    /// brand red, the rest in `white`. Its width.
    fn wordmark(&mut self, x: f32, mid: f32, f: Font, white: [u8; 3]) -> f32 {
        let mut at = x;
        for (text, red) in brand::WORDMARK {
            // (Each piece's width counts a pixel of room after it: the next one starts there.)
            at += self.draw(at, mid, text, f, if red { brand::RED } else { white }) - 1.0;
        }
        at - x + 1.0
    }

    /// The width [`Pen::wordmark`] takes.
    fn wordmark_width(&mut self, f: Font) -> f32 {
        brand::WORDMARK
            .iter()
            .map(|(text, _)| self.width(text, f) - 1.0)
            .sum::<f32>()
            + 1.0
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

    fn surface(&mut self) -> Surface<'_> {
        Surface {
            w: self.c.w,
            h: self.c.h,
            px: &mut self.c.px,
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
    at: Vec<(f32, f32)>,
    /// The right edge of the left value column, and the badges that fit in the header.
    column_a: f32,
    badges: usize,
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
    let lay = |k: f32| {
        let mut measure = Canvas::new(1, 1);
        measure.k = k;
        let mut pen = Pen { c: &mut measure, k };
        if bar {
            lay_bar(&mut pen, &items, &badges, c)
        } else {
            lay_panel(&mut pen, &items, &badges, c)
        }
    };
    let mut k = scale_for(output.1, c.scale);
    let mut layout = lay(k);
    // Kept on the output (the overlay draws nothing that does not fit): made smaller as needed.
    let room = (output.0 as f32 * 0.96, output.1 as f32 * 0.96);
    // (Text does not shrink quite in step with the scale: a few tries.)
    for _ in 0..4 {
        if layout.w <= room.0 && layout.h <= room.1 {
            break;
        }
        k *= (room.0 / layout.w).min(room.1 / layout.h) * 0.98;
        layout = lay(k);
    }
    let (w, h) = (
        (layout.w.ceil() as u32).clamp(8, 4096),
        (layout.h.ceil() as u32).clamp(8, 4096),
    );
    let mut canvas = Canvas::new(w, h);
    canvas.k = k;
    let mut pen = Pen { c: &mut canvas, k };
    ground(&mut pen, c, &p, bar);
    if bar {
        draw_bar(&mut pen, &items, &layout, &badges, s, c, &p);
    } else {
        draw_panel(&mut pen, &items, &layout, &badges, s, c, &p);
    }
    let surface = pen.surface();
    Some((w, h, surface.straight()))
}

/// The ground, its border and the red slash (a panel's top left, a bar's left edge).
fn ground(pen: &mut Pen, c: &Config, p: &Palette, bar: bool) {
    let k = pen.k;
    let (w, h) = (pen.c.w as f32, pen.c.h as f32);
    let shape = Rect::new(0.0, 0.0, w, h, f32::from(c.radius) * k);
    let mut s = pen.surface();
    let Some((top, bottom)) = p.ground else {
        return;
    };
    let alpha = c.ground_opacity();
    if alpha > 0.0 {
        s.fill(shape, top, bottom, alpha, None);
    }
    if let Some(border) = p.border {
        s.outline(shape, k.max(1.0), border, alpha.max(0.6));
    }
    if c.accent_bar {
        if bar {
            s.fill(
                Rect::new(0.0, 0.0, 3.0 * k, h, 0.0),
                p.accent,
                p.accent,
                1.0,
                Some(shape),
            );
        } else {
            let (sw, sh) = (px::SLASH_W * k, (px::SLASH_H * k).max(2.0));
            s.polygon(
                &[(0.0, 0.0), (sw, 0.0), (sw - sh, sh), (0.0, sh)],
                p.accent,
                1.0,
            );
        }
    }
}

fn badge_width(pen: &mut Pen, text: &str) -> f32 {
    pen.width(text, impact(11.0)) + 8.0 * pen.k
}

/// Draws a badge with its right edge at `right`, its middle at `mid`; its width.
fn draw_badge(pen: &mut Pen, right: f32, mid: f32, (text, colour): &Badge) -> f32 {
    let k = pen.k;
    let w = badge_width(pen, text);
    let r = Rect::new(right - w, mid - 7.5 * k, right, mid + 7.5 * k, 1.5 * k);
    pen.surface().fill(r, *colour, *colour, 1.0, None);
    // Dark text on amber and white, white on red.
    let ink = if colour[1] > 140 {
        [16, 16, 18]
    } else {
        [255, 255, 255]
    };
    pen.draw(right - w + 4.0 * k, mid, text, impact(11.0), ink);
    w
}

fn item_height(item: &Item) -> f32 {
    match item {
        Item::Hero { .. } => px::HERO,
        Item::Graph => px::GRAPH + 4.0,
        Item::Row { meter: Some(_), .. } => px::ROW + px::METER + 4.0,
        Item::Row { .. } => px::ROW,
        Item::Pool { .. } => px::POOL,
        Item::Rule => px::RULE,
    }
}

fn lay_panel(pen: &mut Pen, items: &[Item], badges: &[Badge], c: &Config) -> Layout {
    let k = pen.k;
    let top = (if c.accent_bar { 6.0 } else { 4.0 }) * k;
    let header = if c.header { px::HEADER * k } else { 0.0 };
    let mut y = top + header + 2.0 * k;
    // The right column: as wide as its widest value, so that the left one lines up.
    let column_b = items
        .iter()
        .filter_map(|i| match i {
            Item::Row { a: Some(_), b, .. } => Some(pen.cell_width(b)),
            _ => None,
        })
        .fold(0.0f32, f32::max);
    let mut width = px::MIN_W * k;
    let mut at = Vec::new();
    for item in items {
        let h = item_height(item) * k;
        at.push((y, h));
        y += h;
        let need = match item {
            Item::Hero { fps, ms, shown, .. } => {
                let mut w = pen.width(fps, impact(40.0)) + 6.0 * k + pen.width("fps", impact(18.0));
                let right = ms
                    .as_ref()
                    .map_or(0.0, |m| pen.cell_width(m))
                    .max(shown.as_ref().map_or(0.0, |m| pen.cell_width(m)));
                w += 24.0 * k + right;
                w
            }
            Item::Row { label, a, b, .. } => {
                let values = match a {
                    Some(a) => pen.cell_width(a) + px::COLUMN_GAP * k + column_b,
                    None => pen.cell_width(b),
                };
                pen.width(label, LABEL) + 16.0 * k + values
            }
            Item::Pool { name, size, .. } => {
                pen.width(name, segoe(12.0)) + 16.0 * k + pen.cell_width(size)
            }
            Item::Graph | Item::Rule => 0.0,
        };
        width = width.max(need + 2.0 * px::PAD * k);
    }
    // The header: mark and name, then as many badges as fit, then the preset's word if it does.
    let mut badges_fit = 0;
    if c.header {
        let head = brand::logo_width(LOGO_H * k) + 7.0 * k + pen.wordmark_width(impact(19.0));
        let mut used = head + 2.0 * px::PAD * k;
        for b in badges {
            let bw = badge_width(pen, &b.0) + 5.0 * k;
            if used + bw > width {
                break;
            }
            used += bw;
            badges_fit += 1;
        }
        if badges.is_empty() {
            width = width.max(used + 12.0 * k + pen.width(preset_word(c.preset), impact(13.0)));
        }
    }
    Layout {
        w: width,
        h: y + 6.0 * k,
        at,
        column_a: width - px::PAD * k - column_b - px::COLUMN_GAP * k,
        badges: badges_fit,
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
    if c.header {
        let top = (if c.accent_bar { 6.0 } else { 4.0 }) * k;
        let mid = top + px::HEADER * k / 2.0 - 1.0 * k;
        let logo = pen.surface().logo(left, mid + LOGO_DROP * k, LOGO_H * k);
        pen.wordmark(left + logo + 7.0 * k, mid, impact(19.0), p.value);
        if layout.badges > 0 {
            let mut at = right;
            for b in badges.iter().take(layout.badges) {
                at -= draw_badge(pen, at, mid, b) + 5.0 * k;
            }
        } else {
            let word = preset_word(c.preset).to_uppercase();
            let ww = pen.width(&word, impact(13.0));
            pen.draw(right - ww, mid + 1.0 * k, &word, impact(13.0), p.label);
        }
        let rule = top + px::HEADER * k - 1.5 * k;
        pen.surface().fill(
            Rect::new(left, rule, right, rule + (1.5 * k).max(1.0), 0.0),
            p.accent,
            p.accent,
            0.9,
            None,
        );
    }
    for (item, &(top, height)) in items.iter().zip(&layout.at) {
        match item {
            Item::Hero {
                fps,
                colour,
                ms,
                shown,
            } => {
                let mid = top + height / 2.0;
                let x = left + pen.draw(left, mid, fps, impact(40.0), *colour) + 5.0 * k;
                pen.draw(x, mid + 7.0 * k, "fps", impact(18.0), p.accent);
                if let Some(ms) = ms {
                    pen.right_cell(right, mid + 7.0 * k, ms);
                }
                if let Some(shown) = shown {
                    pen.right_cell(right, mid - 10.0 * k, shown);
                }
            }
            Item::Graph => graph(
                pen,
                s,
                c,
                p,
                (left, top + 2.0 * k, right, top + height - 2.0 * k),
                true,
            ),
            Item::Row { label, a, b, meter } => {
                let mid = top + px::ROW * k / 2.0;
                pen.draw(left, mid, label, LABEL, p.label);
                pen.right_cell(right, mid, b);
                if let Some(a) = a {
                    pen.right_cell(layout.column_a, mid, a);
                }
                if let Some(m) = meter {
                    let y = top + (px::ROW + 1.0) * k;
                    meter_bar(pen, m, (left, y, right, y + px::METER * k), p);
                }
            }
            Item::Pool {
                name,
                colour,
                size,
                share,
            } => {
                let mid = top + 7.5 * k;
                pen.draw(left, mid, name, segoe(12.0), *colour);
                pen.right_cell(right, mid, size);
                let y = top + 16.5 * k;
                let end = left + share.clamp(0.0, 1.0) * (right - left);
                let mut sf = pen.surface();
                sf.fill(
                    Rect::new(left, y, right, y + (1.5 * k).max(1.0), 0.0),
                    p.track,
                    p.track,
                    0.8,
                    None,
                );
                if end > left {
                    sf.fill(
                        Rect::new(left, y, end.max(left + 1.0), y + (1.5 * k).max(1.0), 0.0),
                        *colour,
                        *colour,
                        1.0,
                        None,
                    );
                }
            }
            Item::Rule => {
                let mid = top + height / 2.0;
                pen.surface().fill(
                    Rect::new(left, mid, right, mid + k.max(1.0), 0.0),
                    p.track,
                    p.track,
                    1.0,
                    None,
                );
            }
        }
    }
}

/// A meter's track, its parts and its mark in `(x0, y0, x1, y1)`.
fn meter_bar(pen: &mut Pen, m: &Meter, (x0, y0, x1, y1): (f32, f32, f32, f32), p: &Palette) {
    let k = pen.k;
    let mut s = pen.surface();
    s.fill(Rect::new(x0, y0, x1, y1, 0.0), p.track, p.track, 1.0, None);
    let mut at = x0;
    for &(share, colour) in &m.parts {
        let end = (at + share.clamp(0.0, 1.0) * (x1 - x0)).min(x1);
        if end > at {
            // (A hairline of the ground between parts: segments.)
            let gap = if end - at > 3.0 * k { k.max(1.0) } else { 0.0 };
            s.fill(
                Rect::new(at, y0, end - gap, y1, 0.0),
                colour,
                colour,
                1.0,
                None,
            );
        }
        at = end;
    }
    if let Some(mark) = m.mark {
        let x = (x0 + mark.clamp(0.0, 1.0) * (x1 - x0)).min(x1 - k.max(1.0));
        s.fill(
            Rect::new(x, y0 - 2.0 * k, x + (1.5 * k).max(1.0), y1 + 2.0 * k, 0.0),
            p.value,
            p.value,
            1.0,
            None,
        );
    }
}

/// A frame this much longer than the target's frame time is drawn red in the graph.
const SLOW: f32 = 1.15;

/// The frame-time graph in `(x0, y0, x1, y1)`: a thin bar for each of the last frames standing on
/// a baseline, light grey, red past the target's frame time; a hitch (more than twice the median)
/// red to the top with a mark over it; the target's frame time a faint dashed line. Its top is half
/// again the slowest tenth's time (at least the target's and a half).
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
    let times: &[f32] = if dense {
        &s.graph
    } else {
        &s.graph[s.graph.len().saturating_sub(48)..]
    };
    let mut sorted = times.to_vec();
    sorted.sort_by(f32::total_cmp);
    let at = |q: f32| {
        sorted
            .get(((sorted.len() as f32 - 1.0) * q) as usize)
            .copied()
            .unwrap_or(0.0)
    };
    let median = s.rates.median_ms.unwrap_or_else(|| at(0.5));
    let top = (at(0.9) * 1.5).max(target * 1.5).max(4.0);
    let base = y1 - k.max(1.0);
    let y_of = |ms: f32| base - (ms / top).clamp(0.0, 1.0) * (base - y0);
    let light = [206, 206, 210];
    let light = if p.ground.is_some() && p.value != [246, 246, 246] {
        p.label
    } else {
        light
    };
    let mut sf = pen.surface();
    sf.fill(
        Rect::new(x0, base, x1, y1, 0.0),
        p.track,
        p.track,
        1.0,
        None,
    );
    let fits = ((x1 - x0) / (2.5 * k).max(2.0)) as usize;
    let times = &times[times.len().saturating_sub(fits)..];
    let n = times.len();
    if n > 0 {
        let slot = (x1 - x0) / n as f32;
        let thick = (slot * 0.66).max(1.0);
        for (i, &ms) in times.iter().enumerate() {
            let x = x0 + i as f32 * slot;
            let hitch = median > 0.0 && ms > HITCH * median;
            let slow = ms > target * SLOW;
            let colour = if hitch || slow { p.accent } else { light };
            let y = if hitch { y0 + 3.0 * k } else { y_of(ms) };
            sf.fill(
                Rect::new(x, y, x + thick, base, 0.0),
                colour,
                colour,
                if slow { 1.0 } else { 0.92 },
                None,
            );
            if hitch {
                let (cx, r) = (x + thick / 2.0, (2.0 * k).max(1.5));
                sf.polygon(
                    &[(cx - r, y0), (cx + r, y0), (cx, y0 + 2.0 * r)],
                    p.bad,
                    1.0,
                );
            }
        }
    }
    sf.dashes(
        x0,
        x1,
        y_of(target),
        k.max(1.0),
        (3.0 * k, 3.0 * k),
        p.label,
        0.45,
    );
}

/// Where a bar's cells go: each cell's left and width.
fn lay_bar(pen: &mut Pen, items: &[Item], badges: &[Badge], c: &Config) -> Layout {
    let k = pen.k;
    let mut x = (px::PAD - 1.0 + if c.accent_bar { 3.0 } else { 0.0 }) * k;
    // The emblem first.
    x += brand::logo_width(BAR_LOGO_H * k) + 9.0 * k;
    let gap = 15.0 * k;
    let mut at = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            x += gap;
        }
        let w = match item {
            Item::Hero { fps, shown, .. } => {
                let mut w = pen.width(fps, impact(24.0)) + 4.0 * k + pen.width("fps", impact(13.0));
                if let Some(shown) = shown {
                    w += 9.0 * k + pen.cell_width(shown);
                }
                w
            }
            Item::Row { label, a, b, .. } => {
                let mut w = pen.width(label, UNIT) + 5.0 * k + pen.cell_width(b);
                if let Some(a) = a {
                    w += 6.0 * k + pen.cell_width(a);
                }
                w
            }
            Item::Graph => px::SPARK_W * k,
            Item::Pool { .. } | Item::Rule => 0.0,
        };
        at.push((x, w));
        x += w;
    }
    for b in badges {
        x += 8.0 * k + badge_width(pen, &b.0);
    }
    Layout {
        w: x + (px::PAD - 1.0) * k,
        h: px::BAR_H * k,
        at,
        column_a: 0.0,
        badges: badges.len(),
    }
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
    let left = (px::PAD - 1.0 + if c.accent_bar { 3.0 } else { 0.0 }) * k;
    pen.surface()
        .logo(left, mid + BAR_LOGO_DROP * k, BAR_LOGO_H * k);
    let mut end = 0.0f32;
    for (i, (item, &(x, w))) in items.iter().zip(&layout.at).enumerate() {
        if w <= 0.0 {
            continue;
        }
        if i > 0 {
            let at = x - 8.0 * k;
            pen.surface().fill(
                Rect::new(at, mid - 8.0 * k, at + k.max(1.0), mid + 8.0 * k, 0.0),
                p.track,
                p.track,
                1.0,
                None,
            );
        }
        match item {
            Item::Hero {
                fps, colour, shown, ..
            } => {
                let mut at = x + pen.draw(x, mid, fps, impact(24.0), *colour) + 4.0 * k;
                at += pen.draw(at, mid + 4.0 * k, "fps", impact(13.0), p.accent);
                if let Some(shown) = shown {
                    pen.draw_cell(at + 9.0 * k, mid + 1.0 * k, shown);
                }
            }
            Item::Row { label, a, b, .. } => {
                let mut at = x + pen.draw(x, mid + 1.0 * k, label, UNIT, p.label) + 5.0 * k;
                if let Some(a) = a {
                    at += pen.draw_cell(at, mid, a) + 6.0 * k;
                }
                pen.draw_cell(at, mid, b);
            }
            Item::Graph => graph(
                pen,
                s,
                c,
                p,
                (x, mid - 9.0 * k, x + w, mid + 9.0 * k),
                false,
            ),
            Item::Pool { .. } | Item::Rule => {}
        }
        end = x + w;
    }
    let mut at = end + 8.0 * k;
    for b in badges {
        let bw = badge_width(pen, &b.0);
        draw_badge(pen, at + bw, mid, b);
        at += bw + 8.0 * k;
    }
}
